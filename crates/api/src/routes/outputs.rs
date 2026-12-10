//! What approved writes produced.
//!
//! A write that lands where nobody can read it is not a feature, it is a
//! black hole: this is how an operator checks that an approval did what the
//! summary said, and how a row is traced back to the decision that allowed
//! it. Read-only — rows are created by the approval endpoint and by nothing
//! else.

use axum::Json;
use axum::extract::{Query, State};
use quarry_core::{ActionId, RunId, WorkspaceId};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::auth::Identity;
use crate::error::ApiResult;
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct Output {
    pub id: uuid::Uuid,
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    /// Which approval let this row exist. The first question anyone asks of a
    /// row here is who allowed it.
    pub action_id: ActionId,
    pub target: String,
    pub row_data: serde_json::Value,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Deserialize)]
pub struct ListParams {
    /// Narrow to one destination.
    pub target: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_limit() -> i64 {
    200
}

pub async fn list(
    State(state): State<AppState>,
    identity: Identity,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Vec<Output>>> {
    let limit = params.limit.clamp(1, 1_000);
    // `target` is a bound parameter and the filter is written once, with the
    // predicate decided by whether it was supplied — not by string-building a
    // WHERE clause.
    let rows = sqlx::query(
        "SELECT id, workspace_id, run_id, action_id, target, row_data, created_at \
           FROM agent_outputs \
          WHERE workspace_id = $1 AND ($2::text IS NULL OR target = $2) \
       ORDER BY created_at DESC, id DESC \
          LIMIT $3",
    )
    .bind(identity.workspace_id.as_uuid())
    .bind(params.target.as_deref())
    .bind(limit)
    .fetch_all(&state.db)
    .await?;

    let outputs = rows
        .into_iter()
        .map(|r| {
            Ok(Output {
                id: r.try_get("id")?,
                workspace_id: WorkspaceId::from(r.try_get::<uuid::Uuid, _>("workspace_id")?),
                run_id: RunId::from(r.try_get::<uuid::Uuid, _>("run_id")?),
                action_id: ActionId::from(r.try_get::<uuid::Uuid, _>("action_id")?),
                target: r.try_get("target")?,
                row_data: r.try_get("row_data")?,
                created_at: r.try_get("created_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;

    Ok(Json(outputs))
}
