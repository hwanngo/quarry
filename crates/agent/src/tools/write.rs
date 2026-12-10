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
use quarry_core::{Connector, ErrorCode, QuarryError, Result, Tool, ToolContext, ToolOutput, err};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
    async fn execute(&self, payload: &serde_json::Value) -> Result<String>;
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
#[derive(Debug)]
pub struct AppendRows {
    connector: Arc<dyn Connector>,
    /// Destinations this tool may write to. Anything else is refused before a
    /// human is ever asked, so the approval dialog is never the first line of
    /// defence.
    allowed_targets: Vec<String>,
}

impl AppendRows {
    pub fn new(connector: Arc<dyn Connector>, allowed_targets: Vec<String>) -> Self {
        Self {
            connector,
            allowed_targets,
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
        if args.rows.len() > 500 {
            return Err(err!(
                WriteTooLarge,
                rows = args.rows.len().to_string(),
                max = "500"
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
            // Stored verbatim: what gets executed is what was shown.
            payload: serde_json::json!({
                "target": args.target,
                "rows": args.rows,
                "source_id": self.connector.source_id(),
            }),
        })
    }

    async fn execute(&self, _payload: &serde_json::Value) -> Result<String> {
        // Writing is per-connector and only Sheets supports it so far; the
        // read-only connectors refuse here rather than pretending to succeed.
        Err(
            QuarryError::new(ErrorCode::WriteNotSupported).detail(format!(
                "the '{}' connector is read-only",
                self.connector.kind()
            )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::sql::tests_support::NullConnector;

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
        AppendRows::new(Arc::new(NullConnector), vec!["forecast_2027".into()])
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
    async fn a_read_only_connector_refuses_at_execution_rather_than_claiming_success() {
        let err = tool().execute(&serde_json::json!({})).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteNotSupported);
    }

    #[test]
    fn the_description_tells_the_model_the_call_does_not_write() {
        assert!(tool().description().contains("does NOT write anything"));
        assert!(tool().requires_approval());
    }
}
