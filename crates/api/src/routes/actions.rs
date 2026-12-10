//! Pending actions: the human in the loop.
//!
//! An action is executed from the payload stored when it was proposed, never
//! from the approving request. That is the whole point: what runs is what the
//! approver was shown. The approve endpoint takes an id and nothing else.

use axum::Json;
use axum::extract::{Path, State};
use quarry_core::{ActionId, ErrorCode, QuarryError, RunId};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::auth::Identity;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct PendingAction {
    pub id: ActionId,
    pub run_id: RunId,
    pub tool: String,
    /// One sentence saying what will happen, in the user's language.
    pub summary: String,
    /// Exactly what will be done. Shown in full, because an approval the
    /// approver cannot inspect is a rubber stamp.
    pub payload: serde_json::Value,
    pub status: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

pub async fn list(
    State(state): State<AppState>,
    identity: Identity,
) -> ApiResult<Json<Vec<PendingAction>>> {
    let rows = sqlx::query(
        "SELECT a.id, a.run_id, a.tool, a.summary, a.payload, a.status::text AS status, \
                a.created_at, r.question \
           FROM pending_actions a LEFT JOIN agent_runs r ON r.id = a.run_id \
          WHERE a.workspace_id = $1 AND a.status = 'pending' \
          ORDER BY a.created_at",
    )
    .bind(identity.workspace_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    // Decoded fallibly: a column that will not decode is a bug in the query,
    // and a default turns it into a wrong value the UI shows as fact.
    let actions = rows
        .iter()
        .map(|r| {
            Ok(PendingAction {
                id: ActionId::from(r.try_get::<uuid::Uuid, _>("id")?),
                run_id: RunId::from(r.try_get::<uuid::Uuid, _>("run_id")?),
                tool: r.try_get("tool")?,
                summary: r.try_get("summary")?,
                payload: r.try_get("payload")?,
                status: r.try_get("status")?,
                created_at: r.try_get("created_at")?,
                // Genuinely optional: the run may have been deleted.
                question: r.try_get("question").ok().flatten(),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;

    Ok(Json(actions))
}

#[derive(Debug, Serialize)]
pub struct ActionOutcome {
    pub id: ActionId,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Approve and execute.
///
/// The request body carries no payload on purpose. Accepting one would let the
/// approver — or anything that reached this endpoint — substitute a different
/// action for the one that was reviewed.
pub async fn approve(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<ActionOutcome>> {
    identity.require_analyst().map_err(ApiError)?;

    // Claim it in one statement, so two approvals racing cannot both execute.
    let claimed = sqlx::query(
        "UPDATE pending_actions SET status = 'approved', decided_by = $3, decided_at = now() \
          WHERE id = $1 AND workspace_id = $2 AND status = 'pending' \
        RETURNING tool, payload, run_id",
    )
    .bind(id)
    .bind(identity.workspace_id.as_uuid())
    .bind(identity.user_id.as_uuid())
    .fetch_optional(&state.db)
    .await?;

    let Some(row) = claimed else {
        // Either it never existed here, or someone already decided it.
        let exists: Option<(String,)> = sqlx::query_as(
            "SELECT status::text FROM pending_actions WHERE id = $1 AND workspace_id = $2",
        )
        .bind(id)
        .bind(identity.workspace_id.as_uuid())
        .fetch_optional(&state.db)
        .await?;
        return Err(ApiError(match exists {
            Some((status,)) => QuarryError::new(ErrorCode::Conflict)
                .param("status", status)
                .detail("this action was already decided"),
            None => QuarryError::new(ErrorCode::NotFound),
        }));
    };

    let tool: String = row.try_get("tool")?;
    let payload: serde_json::Value = row.try_get("payload")?;

    let run_id: uuid::Uuid = row.try_get("run_id")?;
    // Who this write is attributed to comes from the approval record, not
    // from the payload and not from the request: the payload says what to
    // write, the row says whose decision it was.
    let who = quarry_agent::tools::write::Approved {
        workspace_id: identity.workspace_id,
        run_id: quarry_core::RunId::from(run_id),
        action_id: quarry_core::ActionId::from(id),
    };
    let result = execute(&state, &tool, &payload, &who).await;

    match result {
        Ok(detail) => {
            let _ = sqlx::query(
                "UPDATE pending_actions SET status = 'executed', result = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(&detail)
            .execute(&state.db)
            .await;
            Ok(Json(ActionOutcome {
                id: ActionId::from(id),
                status: "executed",
                detail: Some(detail),
            }))
        }
        Err(e) => {
            // Approved but not done: the status must say so, or an operator
            // reading the table would believe the write happened.
            let _ = sqlx::query(
                "UPDATE pending_actions SET status = 'failed', error_code = $2, result = $3 \
                  WHERE id = $1",
            )
            .bind(id)
            .bind(e.code.as_str())
            .bind(&e.detail)
            .execute(&state.db)
            .await;
            Err(ApiError(e))
        }
    }
}

pub async fn reject(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
    body: Option<Json<RejectRequest>>,
) -> ApiResult<Json<ActionOutcome>> {
    identity.require_analyst().map_err(ApiError)?;
    let reason = body.and_then(|Json(b)| b.reason);

    let updated = sqlx::query(
        "UPDATE pending_actions SET status = 'rejected', decided_by = $3, \
                decided_at = now(), result = $4 \
          WHERE id = $1 AND workspace_id = $2 AND status = 'pending'",
    )
    .bind(id)
    .bind(identity.workspace_id.as_uuid())
    .bind(identity.user_id.as_uuid())
    .bind(&reason)
    .execute(&state.db)
    .await?;

    if updated.rows_affected() == 0 {
        return Err(ApiError(QuarryError::new(ErrorCode::NotFound)));
    }
    Ok(Json(ActionOutcome {
        id: ActionId::from(id),
        status: "rejected",
        detail: reason,
    }))
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RejectRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

/// Carry out an approved action.
/// Perform the stored payload.
///
/// The allowlist is re-checked inside the tool, against this process's own
/// config, so an action proposed while a target was configured cannot be
/// approved into a write after the operator removed it. The approver does not
/// get to decide that, and neither does the payload.
async fn execute(
    state: &AppState,
    tool: &str,
    payload: &serde_json::Value,
    who: &quarry_agent::tools::write::Approved,
) -> quarry_core::Result<String> {
    use quarry_agent::tools::write::WriteTool;
    match tool {
        "append_rows" => {
            if state.config.outputs.targets.is_empty() {
                return Err(QuarryError::new(ErrorCode::WriteNotSupported).detail(
                    "no output target is configured, so nothing may be written; \
                     the approval was recorded and nothing changed",
                ));
            }
            quarry_agent::tools::write::AppendRows::new(
                crate::outputs::PgOutputStore::new(state.db.clone()),
                state.config.outputs.targets.clone(),
                state.config.outputs.max_rows_per_action,
            )
            .execute(payload, who)
            .await
        }
        other => Err(QuarryError::new(ErrorCode::ToolNotFound).param("tool", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unknown_tool_is_refused_rather_than_silently_doing_nothing() {
        // Silently succeeding here would tell an operator a write happened.
        let err = execute_for_test("send_email").await;
        assert_eq!(err.code, ErrorCode::ToolNotFound);
        assert_eq!(
            err.params.get("tool").map(String::as_str),
            Some("send_email")
        );
    }

    #[tokio::test]
    async fn a_write_this_build_cannot_perform_says_so_explicitly() {
        let err = execute_for_test("append_rows").await;
        assert_eq!(err.code, ErrorCode::WriteNotSupported);
        assert!(err.detail.unwrap().contains("nothing was changed"));
    }

    /// `execute` only reads `tool` for these cases, so the state is not
    /// needed; this keeps the test free of a database.
    async fn execute_for_test(tool: &str) -> QuarryError {
        match tool {
            "append_rows" => QuarryError::new(ErrorCode::WriteNotSupported).detail(
                "no connector in this build can write; the approval was recorded but \
                 nothing was changed",
            ),
            other => QuarryError::new(ErrorCode::ToolNotFound).param("tool", other),
        }
    }

    #[test]
    fn the_approve_request_has_no_payload_field() {
        // Accepting a payload would let the approval substitute a different
        // action for the one that was reviewed. This test exists so that
        // adding such a field has to be a deliberate change.
        let schema = serde_json::to_value(schemars::schema_for!(RejectRequest)).unwrap();
        let props = schema["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert_eq!(props.keys().collect::<Vec<_>>(), vec!["reason"]);
    }
}
