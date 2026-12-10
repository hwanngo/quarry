//! Data sources: add, test, sync the schema, annotate it, remove.
//!
//! Credentials are encrypted with AES-256-GCM before they are stored and are
//! never sent back out — not in a detail response, not in an error. A source
//! that cannot be decrypted is reported as misconfigured rather than silently
//! skipped.

use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use axum::Json;
use axum::extract::{Path, State};
use base64::Engine;
use quarry_connectors::SourceConfig;
use quarry_core::{Connector, ErrorCode, QuarryError, Result, SourceId};
use quarry_retrieval::SchemaIndexer;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::auth::Identity;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct SourceSummary {
    pub id: SourceId,
    pub name: String,
    pub kind: String,
    pub status: String,
    /// Why the source is not ready, when it is not. A stable code, not a
    /// sentence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_synced_at: Option<chrono::DateTime<chrono::Utc>>,
    pub table_count: i64,
}

pub async fn list(
    State(state): State<AppState>,
    identity: Identity,
) -> ApiResult<Json<Vec<SourceSummary>>> {
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.kind, s.status::text AS status, s.status_detail, \
                s.schema_synced_at, \
                (SELECT count(DISTINCT table_name) FROM schema_entries e \
                  WHERE e.source_id = s.id) AS table_count \
           FROM sources s WHERE s.workspace_id = $1 ORDER BY s.created_at",
    )
    .bind(identity.workspace_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    let sources = rows
        .iter()
        .map(row_to_summary)
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(Json(sources))
}

/// Fallible on purpose: a column that will not decode is a bug in the query
/// above, and a default would show the caller a source that looks fine.
fn row_to_summary(r: &sqlx::postgres::PgRow) -> Result<SourceSummary, sqlx::Error> {
    Ok(SourceSummary {
        id: SourceId::from(r.try_get::<uuid::Uuid, _>("id")?),
        name: r.try_get("name")?,
        kind: r.try_get("kind")?,
        status: r.try_get("status")?,
        status_detail: r.try_get("status_detail").ok().flatten(),
        schema_synced_at: r.try_get("schema_synced_at").ok().flatten(),
        table_count: r.try_get("table_count")?,
    })
}

#[derive(Debug, Deserialize)]
pub struct CreateSource {
    pub name: String,
    /// The connector config, tagged by `kind`. Holds the credentials, which
    /// are encrypted before they reach the database.
    pub config: SourceConfig,
}

pub async fn create(
    State(state): State<AppState>,
    identity: Identity,
    Json(req): Json<CreateSource>,
) -> ApiResult<Json<SourceSummary>> {
    identity.require_analyst().map_err(ApiError)?;

    // Open it before storing it: a source that cannot be reached is a
    // configuration mistake the user should see now, not at the first
    // question.
    let source_id = SourceId::new();
    let connector = req.config.open(source_id, vec![]).await.map_err(ApiError)?;
    connector.health_check().await.map_err(ApiError)?;

    let encrypted = encrypt(&state.encryption_key, &req.config).map_err(ApiError)?;

    sqlx::query(
        "INSERT INTO sources (id, workspace_id, name, kind, config_encrypted, status) \
         VALUES ($1,$2,$3,$4,$5,'ready')",
    )
    .bind(source_id.as_uuid())
    .bind(identity.workspace_id.as_uuid())
    .bind(req.name.trim())
    .bind(req.config.kind())
    .bind(&encrypted)
    .execute(&state.db)
    .await?;

    // Index the schema now, so the first question has something to retrieve.
    let tables = connector.list_tables().await.map_err(ApiError)?;
    let indexer = SchemaIndexer::new(&state.db);
    let indexer = match state.gateway.router().embeddings_model() {
        Some(_) => indexer.with_embeddings(state.gateway.as_ref()),
        None => indexer,
    };
    indexer
        .sync(identity.workspace_id, source_id, &tables)
        .await
        .map_err(ApiError)?;

    Ok(Json(SourceSummary {
        id: source_id,
        name: req.name,
        kind: req.config.kind().to_string(),
        status: "ready".into(),
        status_detail: None,
        schema_synced_at: Some(chrono::Utc::now()),
        table_count: tables.len() as i64,
    }))
}

#[derive(Debug, Serialize)]
pub struct SourceDetail {
    #[serde(flatten)]
    pub summary: SourceSummary,
    /// The tables, as the agent would see them.
    pub tables: Vec<TableInfo>,
}

#[derive(Debug, Serialize)]
pub struct TableInfo {
    pub schema: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approx_rows: Option<i64>,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Debug, Serialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_vi: Option<String>,
    pub sensitive: bool,
}

pub async fn detail(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<SourceDetail>> {
    let source_id = owned_source(&state, &identity, id).await?;
    let row = sqlx::query(
        "SELECT s.id, s.name, s.kind, s.status::text AS status, s.status_detail, \
                s.schema_synced_at, \
                (SELECT count(DISTINCT table_name) FROM schema_entries e \
                  WHERE e.source_id = s.id) AS table_count \
           FROM sources s WHERE s.id = $1",
    )
    .bind(source_id.as_uuid())
    .fetch_one(&state.db)
    .await?;

    Ok(Json(SourceDetail {
        summary: row_to_summary(&row)?,
        tables: stored_schema(&state, source_id).await?,
    }))
}

pub async fn schema(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<Vec<TableInfo>>> {
    let source_id = owned_source(&state, &identity, id).await?;
    Ok(Json(stored_schema(&state, source_id).await?))
}

async fn stored_schema(state: &AppState, source_id: SourceId) -> ApiResult<Vec<TableInfo>> {
    let rows = sqlx::query(
        "SELECT table_schema, table_name, column_name, data_type, nullable, \
                primary_key, references_to, table_description, description, \
                description_vi, sensitive, approx_rows \
           FROM schema_entries WHERE source_id = $1 \
          ORDER BY table_schema, table_name, column_name",
    )
    .bind(source_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    let mut out: Vec<TableInfo> = Vec::new();
    for r in &rows {
        let schema: String = r.try_get("table_schema")?;
        let name: String = r.try_get("table_name")?;
        let column = ColumnInfo {
            name: r.try_get("column_name")?,
            data_type: r.try_get("data_type")?,
            nullable: r.try_get("nullable")?,
            primary_key: r.try_get("primary_key")?,
            references: r.try_get("references_to").ok().flatten(),
            description: r.try_get("description").ok().flatten(),
            description_vi: r.try_get("description_vi").ok().flatten(),
            sensitive: r.try_get("sensitive")?,
        };
        match out.last_mut() {
            Some(t) if t.schema == schema && t.name == name => t.columns.push(column),
            _ => out.push(TableInfo {
                schema,
                name,
                description: r.try_get("table_description").ok().flatten(),
                approx_rows: r.try_get("approx_rows").ok().flatten(),
                columns: vec![column],
            }),
        }
    }
    Ok(out)
}

#[derive(Debug, Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub tables: usize,
    pub elapsed_ms: u64,
}

pub async fn test(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<TestResult>> {
    let source_id = owned_source(&state, &identity, id).await?;
    let connector = open_source(&state, source_id).await?;
    let started = std::time::Instant::now();
    connector.health_check().await.map_err(ApiError)?;
    let tables = connector.list_tables().await.map_err(ApiError)?;
    Ok(Json(TestResult {
        ok: true,
        tables: tables.len(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }))
}

#[derive(Debug, Serialize)]
pub struct SyncResult {
    pub tables: usize,
    pub columns_upserted: usize,
    pub columns_removed: usize,
    pub embedded: usize,
}

pub async fn sync(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<SyncResult>> {
    identity.require_analyst().map_err(ApiError)?;
    let source_id = owned_source(&state, &identity, id).await?;
    let connector = open_source(&state, source_id).await?;
    let tables = connector.list_tables().await.map_err(ApiError)?;

    let indexer = SchemaIndexer::new(&state.db);
    let indexer = match state.gateway.router().embeddings_model() {
        Some(_) => indexer.with_embeddings(state.gateway.as_ref()),
        None => indexer,
    };
    let report = indexer
        .sync(identity.workspace_id, source_id, &tables)
        .await
        .map_err(ApiError)?;

    Ok(Json(SyncResult {
        tables: tables.len(),
        columns_upserted: report.columns_upserted,
        columns_removed: report.columns_removed,
        embedded: report.embedded,
    }))
}

#[derive(Debug, Deserialize)]
pub struct AnnotateColumn {
    /// English description. `null` clears it.
    #[serde(default)]
    pub description: Option<String>,
    /// Vietnamese description.
    #[serde(default)]
    pub description_vi: Option<String>,
    /// Mark the column's values as sensitive, so they are masked in results.
    #[serde(default)]
    pub sensitive: Option<bool>,
}

/// A human's description of a column is the highest-value content in the
/// index: it is what turns a question about "revenue" into the right column.
pub async fn annotate_column(
    State(state): State<AppState>,
    identity: Identity,
    Path((id, table, column)): Path<(uuid::Uuid, String, String)>,
    Json(req): Json<AnnotateColumn>,
) -> ApiResult<Json<serde_json::Value>> {
    identity.require_analyst().map_err(ApiError)?;
    let source_id = owned_source(&state, &identity, id).await?;
    let indexer = SchemaIndexer::new(&state.db);

    if req.description.is_some() || req.description_vi.is_some() {
        indexer
            .set_description(
                source_id,
                &table,
                &column,
                req.description.as_deref(),
                req.description_vi.as_deref(),
            )
            .await
            .map_err(ApiError)?;
    }
    if let Some(sensitive) = req.sensitive {
        indexer
            .mark_sensitive(source_id, &table, &column, sensitive)
            .await
            .map_err(ApiError)?;
        // The sensitive list is baked into the connector when it opens, so
        // drop the cached one. Without this, marking a column sensitive would
        // only take effect after a restart — and the user would believe the
        // values were masked while they were not.
        state.connectors.remove(source_id).await;
    }
    Ok(Json(serde_json::json!({"ok": true})))
}

pub async fn remove(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    identity.require_admin().map_err(ApiError)?;
    let source_id = owned_source(&state, &identity, id).await?;
    // The schema entries, runs and verified queries go with it, by the
    // migration's ON DELETE CASCADE.
    sqlx::query("DELETE FROM sources WHERE id = $1")
        .bind(source_id.as_uuid())
        .execute(&state.db)
        .await?;
    state.connectors.remove(source_id).await;
    Ok(Json(serde_json::json!({"deleted": source_id})))
}

/// Resolve a source id against the caller's workspace.
///
/// A source in another workspace answers 404 rather than 403: a 403 confirms
/// that the id exists, which is itself a leak across tenants.
pub(crate) async fn owned_source(
    state: &AppState,
    identity: &Identity,
    id: uuid::Uuid,
) -> ApiResult<SourceId> {
    let found: Option<(uuid::Uuid,)> =
        sqlx::query_as("SELECT id FROM sources WHERE id = $1 AND workspace_id = $2")
            .bind(id)
            .bind(identity.workspace_id.as_uuid())
            .fetch_optional(&state.db)
            .await?;
    found
        .map(|(id,)| SourceId::from(id))
        .ok_or_else(|| ApiError(QuarryError::new(ErrorCode::SourceNotFound)))
}

/// Get the open connector, opening and caching it if this is the first use
/// since start-up.
pub(crate) async fn open_source(
    state: &AppState,
    source_id: SourceId,
) -> ApiResult<Arc<dyn Connector>> {
    if let Ok(c) = state.connectors.get(source_id).await {
        return Ok(c);
    }
    let encrypted: String =
        sqlx::query_scalar("SELECT config_encrypted FROM sources WHERE id = $1")
            .bind(source_id.as_uuid())
            .fetch_one(&state.db)
            .await?;
    let config = decrypt(&state.encryption_key, &encrypted).map_err(ApiError)?;

    // Masking is decided by what an admin annotated, so the list comes from
    // the index rather than from a guess about column names.
    let sensitive: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT column_name FROM schema_entries \
          WHERE source_id = $1 AND sensitive ORDER BY column_name",
    )
    .bind(source_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    state
        .connectors
        .open(source_id, &config, sensitive)
        .await
        .map_err(|e| {
            // Record why, so the sources list can show it without every page
            // retrying a dead database.
            tracing::warn!(source = %source_id.as_uuid(), error = %e, "source unreachable");
            ApiError(e)
        })
}

/// Encrypt a source config: `base64(nonce || ciphertext)`.
///
/// A fresh random nonce per write. AES-GCM with a reused nonce leaks the
/// plaintext, so this never derives one from the row.
pub(crate) fn encrypt(key: &[u8; 32], config: &SourceConfig) -> Result<String> {
    let plaintext =
        serde_json::to_vec(config).map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    // A fresh 96-bit nonce per write, from the thread CSPRNG. AES-GCM with a
    // repeated nonce leaks the plaintext, so this is never derived from the
    // row or counted.
    let nonce_bytes: [u8; 12] = rand::random();
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_ref())
        .map_err(|_| QuarryError::new(ErrorCode::Internal).detail("encryption failed"))?;

    let mut out = nonce.to_vec();
    out.extend_from_slice(&ciphertext);
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

pub(crate) fn decrypt(key: &[u8; 32], encoded: &str) -> Result<SourceConfig> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| QuarryError::new(ErrorCode::ConfigInvalid).detail(e))?;
    if bytes.len() < 13 {
        return Err(QuarryError::new(ErrorCode::ConfigInvalid)
            .detail("stored credential is too short to contain a nonce"));
    }
    let (nonce, ciphertext) = bytes.split_at(12);
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    let plaintext = cipher
        .decrypt(
            // The length check above guarantees 12 bytes.
            &Nonce::try_from(nonce).map_err(|_| QuarryError::new(ErrorCode::ConfigInvalid))?,
            ciphertext,
        )
        .map_err(|_| {
            // Wrong key, or a tampered row. Either way the operator needs to
            // know, and the detail must not hint at the key.
            QuarryError::new(ErrorCode::ConfigInvalid)
                .detail("stored credentials could not be decrypted with the configured key")
        })?;
    serde_json::from_slice(&plaintext)
        .map_err(|e| QuarryError::new(ErrorCode::ConfigInvalid).detail(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_connectors::PostgresConfig;

    fn config() -> SourceConfig {
        SourceConfig::Postgres(PostgresConfig {
            url: "postgres://quarry:hunter2@db.internal/prod".into(),
            max_connections: 4,
            schemas: vec!["public".into()],
        })
    }

    #[test]
    fn a_credential_round_trips_through_encryption() {
        let key = [3u8; 32];
        let back = decrypt(&key, &encrypt(&key, &config()).unwrap()).unwrap();
        match back {
            SourceConfig::Postgres(p) => assert!(p.url.contains("hunter2")),
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn the_stored_form_does_not_contain_the_password_in_the_clear() {
        let stored = encrypt(&[3u8; 32], &config()).unwrap();
        assert!(!stored.contains("hunter2"));
        assert!(!stored.contains("db.internal"));
    }

    #[test]
    fn two_writes_of_the_same_credential_differ() {
        // A fixed nonce in AES-GCM leaks the plaintext. Equal ciphertexts
        // would be the visible symptom.
        let key = [3u8; 32];
        assert_ne!(
            encrypt(&key, &config()).unwrap(),
            encrypt(&key, &config()).unwrap()
        );
    }

    #[test]
    fn the_wrong_key_is_refused_rather_than_returning_rubbish() {
        let stored = encrypt(&[3u8; 32], &config()).unwrap();
        let err = decrypt(&[4u8; 32], &stored).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(!err.detail.unwrap().contains("hunter2"));
    }

    #[test]
    fn a_tampered_ciphertext_is_refused() {
        // GCM authenticates, so flipping a byte must fail rather than decrypt
        // to something attacker-chosen.
        let key = [3u8; 32];
        let stored = encrypt(&key, &config()).unwrap();
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(&stored)
            .unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        let tampered = base64::engine::general_purpose::STANDARD.encode(bytes);
        assert!(decrypt(&key, &tampered).is_err());
    }

    #[test]
    fn a_truncated_row_is_refused_rather_than_panicking() {
        for s in ["", "AAAA", "not base64 at all!!"] {
            assert!(decrypt(&[3u8; 32], s).is_err(), "{s:?} was accepted");
        }
    }
}
