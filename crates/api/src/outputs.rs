//! Where an approved write lands: Quarry's own `agent_outputs`.
//!
//! Deliberately not the source being read. The Postgres connector holds every
//! connection read-only at the server, and that stays true — the promise that
//! Quarry never writes to the data it reads is the one this project is
//! actually arguing, and a second writable pool into a customer's warehouse
//! would have traded it for a better demo.
//!
//! What this makes reachable is the approval path itself. Before it, a write
//! tool could propose and a person could approve, and then `execute` returned
//! `WRITE_NOT_SUPPORTED` because nothing in the build could write anywhere.
//! The path was built, tested and had no destination.

use std::sync::Arc;

use async_trait::async_trait;
use quarry_core::{ErrorCode, OutputAppend, OutputStore, QuarryError, Result};
use sqlx::PgPool;

/// The trait returns a `quarry_core::Result`, so a driver error has to become
/// one here. `Internal`, with the driver's message in `detail`, which the API
/// logs and withholds from the caller.
fn db(e: sqlx::Error) -> QuarryError {
    QuarryError::new(ErrorCode::Internal).detail(e)
}

#[derive(Debug)]
pub struct PgOutputStore {
    db: PgPool,
}

impl PgOutputStore {
    pub fn new(db: PgPool) -> Arc<Self> {
        Arc::new(Self { db })
    }
}

#[async_trait]
impl OutputStore for PgOutputStore {
    async fn append(&self, append: OutputAppend) -> Result<u64> {
        if append.rows.is_empty() {
            return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                .detail("an approved append carried no rows"));
        }

        // One transaction: an approval that half-writes is worse than one
        // that fails, because the operator reading `agent_outputs` has no way
        // to tell a partial write from a complete one.
        let mut tx = self.db.begin().await.map_err(db)?;
        for row in &append.rows {
            sqlx::query(
                "INSERT INTO agent_outputs \
                   (id, workspace_id, run_id, action_id, target, row_data) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(append.workspace_id.as_uuid())
            .bind(append.run_id.as_uuid())
            .bind(append.action_id.as_uuid())
            .bind(&append.target)
            // Bound as a parameter, never formatted into the statement. The
            // row's keys come from a model, so they are data here and the
            // column list is fixed above.
            .bind(serde_json::Value::Object(row.clone()))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;

        Ok(append.rows.len() as u64)
    }
}
