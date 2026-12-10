//! Tools that change something outside Quarry.
//!
//! Calling one of these never performs it. It records a `pending_actions` row
//! and the agent loop stops, returning `ApprovalRequired`. A human decides,
//! and only then does `execute` run. The model cannot approve its own action,
//! and neither can a cell in the database that tells it to.
//!
//! The payload is built and stored by Quarry, not by the approving request, so
//! the thing executed is exactly the thing that was shown.

use std::sync::Arc;

use async_trait::async_trait;
use quarry_core::{
    ActionId, ErrorCode, OutputAppend, OutputStore, QuarryError, Result, RunId, Tool, ToolContext,
    ToolOutput, WorkspaceId, err,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The decision that lets a write happen, read from `pending_actions`.
#[derive(Debug, Clone, Copy)]
pub struct Approved {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub action_id: ActionId,
}

/// A write that has been described but not performed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposedAction {
    pub tool: String,
    /// One sentence, in the user's language, saying what will happen. This is
    /// what the approval dialog shows.
    pub summary: String,
    /// Exactly what `execute` will act on. Stored, so approving cannot change
    /// it.
    pub payload: serde_json::Value,
}

/// A tool that proposes rather than performs.
#[async_trait]
pub trait WriteTool: Tool {
    /// Validate the arguments and describe what would happen.
    async fn propose(&self, args: serde_json::Value, ctx: &ToolContext) -> Result<ProposedAction>;

    /// Perform the stored payload. Called only after a human approved it.
    ///
    /// `who` is read from the approval record, not from the payload: what is
    /// written comes from the proposal, and who it is attributed to comes
    /// from the decision.
    async fn execute(&self, payload: &serde_json::Value, who: &Approved) -> Result<String>;
}

/// The stored payload, as `execute` reads it back.
///
/// A type rather than `payload["target"]` indexing: a silent `null` here would
/// mean writing somewhere nobody approved.
///
/// Note what is *not* in here — which workspace, run and approval this
/// belongs to. Those come from the `pending_actions` row at approval time,
/// so the request that approves cannot attribute a row to a different run,
/// and neither can a payload written when the action was proposed.
#[derive(Debug, Deserialize)]
struct StoredAppend {
    target: String,
    rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AppendRowsArgs {
    /// Target table or sheet tab.
    pub target: String,
    /// Rows as objects keyed by column name.
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
    /// Why this is being written. Shown to the approver.
    pub reason: String,
}

/// `append_rows`: add rows to a writable destination, with approval.
///
/// Holds an `OutputStore`, not a `Connector`: rows land in Quarry's own store
/// and never in the source being read, whose every connection stays read-only
/// at the server.
#[derive(Debug)]
pub struct AppendRows {
    store: Arc<dyn OutputStore>,
    /// Destinations this tool may write to. Anything else is refused before a
    /// human is ever asked, so the approval dialog is never the first line of
    /// defence.
    allowed_targets: Vec<String>,
    max_rows: usize,
}

impl AppendRows {
    pub fn new(store: Arc<dyn OutputStore>, allowed_targets: Vec<String>, max_rows: usize) -> Self {
        Self {
            store,
            allowed_targets,
            max_rows,
        }
    }
}

#[async_trait]
impl Tool for AppendRows {
    fn name(&self) -> &str {
        "append_rows"
    }

    fn description(&self) -> String {
        format!(
            "Propose adding rows to one of: {}. This does NOT write anything: \
             it creates a request a person must approve. Say clearly in your \
             answer what you are asking them to approve.",
            if self.allowed_targets.is_empty() {
                "(no writable destination is configured)".to_string()
            } else {
                self.allowed_targets.join(", ")
            }
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(AppendRowsArgs)).unwrap_or_default()
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn call(&self, args: serde_json::Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let action = self.propose(args, ctx).await?;
        // Returning the proposal rather than a result: the loop turns this
        // into ApprovalRequired and stops.
        Ok(ToolOutput {
            content: format!(
                "Waiting for a person to approve: {}. Nothing has been written.",
                action.summary
            ),
            result: None,
            chart: None,
            meta: Some(serde_json::to_value(&action).unwrap_or_default()),
        })
    }
}

#[async_trait]
impl WriteTool for AppendRows {
    async fn propose(&self, args: serde_json::Value, _ctx: &ToolContext) -> Result<ProposedAction> {
        let args: AppendRowsArgs = serde_json::from_value(args)
            .map_err(|e| QuarryError::new(ErrorCode::ToolInputInvalid).detail(e))?;

        if !self.allowed_targets.iter().any(|t| t == &args.target) {
            return Err(err!(
                WriteTargetNotAllowed,
                target = args.target.clone(),
                allowed = self.allowed_targets.join(", ")
            ));
        }
        if args.rows.is_empty() {
            return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                .detail("no rows were given to append"));
        }
        // A bound here, not in the approval dialog: a human asked to approve
        // "write 40000 rows" cannot meaningfully review it.
        if args.rows.len() > self.max_rows {
            return Err(err!(
                WriteTooLarge,
                rows = args.rows.len().to_string(),
                max = self.max_rows.to_string()
            ));
        }

        Ok(ProposedAction {
            tool: "append_rows".into(),
            summary: format!(
                "Append {} row(s) to {} — {}",
                args.rows.len(),
                args.target,
                args.reason
            ),
            // Stored verbatim: what gets executed is what was shown. Only
            // what to write — which run and whose approval come from the
            // `pending_actions` row, and the source through that run.
            payload: serde_json::json!({
                "target": args.target,
                "rows": args.rows,
            }),
        })
    }

    async fn execute(&self, payload: &serde_json::Value, who: &Approved) -> Result<String> {
        let stored: StoredAppend = serde_json::from_value(payload.clone()).map_err(|e| {
            QuarryError::new(ErrorCode::Internal)
                .detail(format!("the stored payload is not an append: {e}"))
        })?;

        // Checked again, against the payload rather than the arguments. The
        // allowlist is read from this process's config, so an action stored
        // before a target was removed cannot be approved into a write after
        // it. The approver is not the one who gets to decide this.
        if !self.allowed_targets.iter().any(|t| t == &stored.target) {
            return Err(err!(
                WriteTargetNotAllowed,
                target = stored.target.clone(),
                allowed = self.allowed_targets.join(", ")
            ));
        }
        if stored.rows.len() > self.max_rows {
            return Err(err!(
                WriteTooLarge,
                rows = stored.rows.len().to_string(),
                max = self.max_rows.to_string()
            ));
        }

        let written = self
            .store
            .append(OutputAppend {
                workspace_id: who.workspace_id,
                run_id: who.run_id,
                action_id: who.action_id,
                target: stored.target.clone(),
                rows: stored.rows,
            })
            .await?;
        Ok(format!("appended {written} row(s) to {}", stored.target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::sql::tests_support::RecordingStore;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_id: quarry_core::WorkspaceId::new(),
            run_id: quarry_core::RunId::new(),
            locale: "en-US".into(),
            row_limit: 1000,
            timeout_ms: 5000,
        }
    }

    fn tool() -> AppendRows {
        AppendRows::new(
            Arc::new(RecordingStore::default()),
            vec!["forecast_2027".into()],
            500,
        )
    }

    /// The same tool, keeping the store so a test can read what landed.
    fn tool_with_store() -> (AppendRows, Arc<RecordingStore>) {
        let store = Arc::new(RecordingStore::default());
        (
            AppendRows::new(store.clone(), vec!["forecast_2027".into()], 500),
            store,
        )
    }

    fn approved() -> Approved {
        Approved {
            workspace_id: quarry_core::WorkspaceId::new(),
            run_id: quarry_core::RunId::new(),
            action_id: quarry_core::ActionId::new(),
        }
    }

    #[tokio::test]
    async fn calling_a_write_tool_writes_nothing() {
        let out = tool()
            .call(
                serde_json::json!({
                    "target": "forecast_2027",
                    "rows": [{"month": "2027-01", "units": 120}],
                    "reason": "the plan the user dictated"
                }),
                &ctx(),
            )
            .await
            .expect("proposal accepted");

        assert!(out.content.contains("Nothing has been written"));
        let action: ProposedAction = serde_json::from_value(out.meta.unwrap()).unwrap();
        assert_eq!(action.tool, "append_rows");
        assert!(action.summary.contains("Append 1 row(s) to forecast_2027"));
    }

    #[tokio::test]
    async fn a_destination_outside_the_allowlist_is_refused_before_a_human_is_asked() {
        // The approval dialog must never be the only thing standing between a
        // model and an arbitrary table.
        let err = tool()
            .propose(
                serde_json::json!({
                    "target": "payroll", "rows": [{"x": 1}], "reason": "because"
                }),
                &ctx(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteTargetNotAllowed);
        assert_eq!(
            err.params.get("allowed").map(String::as_str),
            Some("forecast_2027")
        );
    }

    #[tokio::test]
    async fn a_write_too_large_to_review_is_refused() {
        let rows: Vec<_> = (0..501)
            .map(|i| {
                let mut m = serde_json::Map::new();
                m.insert("i".into(), serde_json::json!(i));
                m
            })
            .collect();
        let err = tool()
            .propose(
                serde_json::json!({"target": "forecast_2027", "rows": rows, "reason": "bulk"}),
                &ctx(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteTooLarge);
    }

    #[tokio::test]
    async fn the_stored_payload_is_what_executes_not_the_approving_request() {
        let action = tool()
            .propose(
                serde_json::json!({
                    "target": "forecast_2027",
                    "rows": [{"month": "2027-01"}],
                    "reason": "r"
                }),
                &ctx(),
            )
            .await
            .expect("proposal");
        assert_eq!(action.payload["target"], "forecast_2027");
        assert_eq!(action.payload["rows"][0]["month"], "2027-01");
    }

    #[tokio::test]
    async fn an_approved_append_lands_attributed_to_the_approval() {
        let (tool, store) = tool_with_store();
        let who = approved();
        let out = tool
            .execute(
                &serde_json::json!({
                    "target": "forecast_2027",
                    "rows": [{"month": "2027-01", "units": 120}],
                }),
                &who,
            )
            .await
            .expect("written");
        assert!(out.contains("1 row"), "{out}");

        let appends = store.appends.lock().expect("not poisoned");
        assert_eq!(appends.len(), 1);
        assert_eq!(appends[0].target, "forecast_2027");
        assert_eq!(appends[0].rows.len(), 1);
        // From the decision, not from the payload: a payload that named a
        // different run would not change this.
        assert_eq!(appends[0].run_id, who.run_id);
        assert_eq!(appends[0].action_id, who.action_id);
        assert_eq!(appends[0].workspace_id, who.workspace_id);
    }

    #[tokio::test]
    async fn a_target_removed_from_the_config_cannot_be_approved_into_a_write() {
        // The allowlist is read at execution from this process's config, so
        // an action proposed while a destination was configured is refused
        // once the operator takes it away. Approving is not the thing that
        // decides this.
        let store = Arc::new(RecordingStore::default());
        let tool = AppendRows::new(store.clone(), vec!["something_else".into()], 500);
        let err = tool
            .execute(
                &serde_json::json!({
                    "target": "forecast_2027",
                    "rows": [{"month": "2027-01"}],
                }),
                &approved(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteTargetNotAllowed);
        assert!(
            store.appends.lock().expect("not poisoned").is_empty(),
            "nothing may reach the store"
        );
    }

    #[tokio::test]
    async fn a_payload_that_is_not_an_append_is_refused_rather_than_written_as_nothing() {
        let (tool, store) = tool_with_store();
        let err = tool
            .execute(&serde_json::json!({"nonsense": true}), &approved())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(store.appends.lock().expect("not poisoned").is_empty());
    }

    #[tokio::test]
    async fn the_row_cap_is_enforced_again_at_execution() {
        // Checked twice on purpose. The proposal bound stops a model asking
        // for forty thousand rows; this one stops a stored payload that was
        // accepted under a larger cap from being approved after it shrank.
        let store = Arc::new(RecordingStore::default());
        let tool = AppendRows::new(store.clone(), vec!["forecast_2027".into()], 2);
        let rows: Vec<_> = (0..3).map(|i| serde_json::json!({"n": i})).collect();
        let err = tool
            .execute(
                &serde_json::json!({"target": "forecast_2027", "rows": rows}),
                &approved(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteTooLarge);
        assert!(store.appends.lock().expect("not poisoned").is_empty());
    }

    #[test]
    fn the_description_tells_the_model_the_call_does_not_write() {
        assert!(tool().description().contains("does NOT write anything"));
        assert!(tool().requires_approval());
    }
}
