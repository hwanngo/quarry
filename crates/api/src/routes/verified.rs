//! Verified queries: the question/SQL pairs a human has confirmed.
//!
//! These are the strongest signal available to retrieval, which is why they
//! are managed deliberately rather than accumulated silently.

use axum::Json;
use axum::extract::{Path, State};
use quarry_core::{ErrorCode, QuarryError, SourceId};
use quarry_retrieval::Retriever;
use quarry_sandbox::{Dialect, SqlPolicy, validate};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::auth::Identity;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct VerifiedQuery {
    pub id: uuid::Uuid,
    pub source_id: SourceId,
    pub question: String,
    pub sql: String,
    pub locale: String,
    pub use_count: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn list(
    State(state): State<AppState>,
    identity: Identity,
) -> ApiResult<Json<Vec<VerifiedQuery>>> {
    let rows = sqlx::query(
        "SELECT id, source_id, question, sql, locale, use_count, created_at \
           FROM verified_queries WHERE workspace_id = $1 \
          ORDER BY use_count DESC, created_at DESC LIMIT 500",
    )
    .bind(identity.workspace_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    Ok(Json(
        rows.iter()
            .map(|r| VerifiedQuery {
                id: r.try_get("id").unwrap_or_default(),
                source_id: SourceId::from(
                    r.try_get::<uuid::Uuid, _>("source_id").unwrap_or_default(),
                ),
                question: r.try_get("question").unwrap_or_default(),
                sql: r.try_get("sql").unwrap_or_default(),
                locale: r.try_get("locale").unwrap_or_else(|_| "en-US".into()),
                use_count: r.try_get("use_count").unwrap_or(0),
                created_at: r
                    .try_get("created_at")
                    .unwrap_or_else(|_| chrono::Utc::now()),
            })
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateVerified {
    pub source_id: uuid::Uuid,
    pub question: String,
    pub sql: String,
    #[serde(default = "d_locale")]
    pub locale: String,
}

fn d_locale() -> String {
    "en-US".into()
}

pub async fn create(
    State(state): State<AppState>,
    identity: Identity,
    Json(req): Json<CreateVerified>,
) -> ApiResult<Json<serde_json::Value>> {
    identity.require_analyst().map_err(ApiError)?;
    let source_id = super::sources::owned_source(&state, &identity, req.source_id).await?;
    let connector = super::sources::open_source(&state, source_id).await?;

    // A verified example is put in front of the model as something to
    // imitate. Storing one that the guardrails would refuse teaches it to
    // write SQL that cannot run.
    let policy = SqlPolicy::new(Dialect::from_name(connector.dialect()))
        .with_row_limit(state.config.limits.sql_row_limit);
    validate(&req.sql, &policy).map_err(ApiError)?;

    if req.question.trim().is_empty() {
        return Err(ApiError(
            QuarryError::new(ErrorCode::ValidationFailed).param("field", "question"),
        ));
    }

    let retriever = Retriever::new(&state.db);
    let retriever = match state.gateway.router().embeddings_model() {
        Some(_) => retriever.with_embeddings(state.gateway.as_ref()),
        None => retriever,
    };
    retriever
        .save_verified(
            identity.workspace_id,
            source_id,
            req.question.trim(),
            req.sql.trim(),
            &req.locale,
            Some(identity.user_id.as_uuid()),
        )
        .await
        .map_err(ApiError)?;

    Ok(Json(serde_json::json!({"ok": true})))
}

pub async fn remove(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    identity.require_analyst().map_err(ApiError)?;
    let deleted = sqlx::query("DELETE FROM verified_queries WHERE id = $1 AND workspace_id = $2")
        .bind(id)
        .bind(identity.workspace_id.as_uuid())
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError(QuarryError::new(ErrorCode::NotFound)));
    }
    Ok(Json(serde_json::json!({"deleted": id})))
}
