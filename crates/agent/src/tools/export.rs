//! `export_csv`: hand the last result to the user as a file.
//!
//! Writes nothing outside Quarry and needs no approval: the user already saw
//! these rows on screen. The CSV is returned as bytes in the tool's metadata
//! and the API serves it; the model is told the link exists but never the
//! contents, so a large export costs no tokens.

use std::sync::Arc;

use async_trait::async_trait;
use quarry_core::{ErrorCode, QuarryError, Result, Tool, ToolContext, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::sql::SqlToolContext;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExportArgs {
    /// File name offered to the user, without the extension.
    #[serde(default = "default_name")]
    pub filename: String,
}

fn default_name() -> String {
    "quarry-export".into()
}

#[derive(Debug)]
pub struct ExportCsv {
    ctx: Arc<SqlToolContext>,
}

impl ExportCsv {
    pub fn new(ctx: Arc<SqlToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for ExportCsv {
    fn name(&self) -> &str {
        "export_csv"
    }

    fn description(&self) -> String {
        "Offer the result of the last run_sql call to the user as a CSV \
         download. Use it when they ask for a file or for data to take away."
            .into()
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(ExportArgs)).unwrap_or_default()
    }

    async fn call(&self, args: serde_json::Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let args: ExportArgs = serde_json::from_value(args).unwrap_or(ExportArgs {
            filename: default_name(),
        });
        let Some(result) = self.ctx.last_result().await else {
            return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                .detail("there is no query result to export yet; call run_sql first"));
        };

        let csv = result.to_csv();
        // Sanitised: a model-supplied name must not become a path.
        let filename = sanitise(&args.filename);

        Ok(ToolOutput {
            // Deliberately not the CSV itself: a 5000-row export would cost
            // tens of thousands of tokens for no benefit.
            content: format!(
                "A CSV with {} row(s) is ready for the user to download as \
                 {filename}.csv. Do not repeat the rows in your answer.",
                result.row_count()
            ),
            result: None,
            chart: None,
            meta: Some(serde_json::json!({
                "download": { "filename": format!("{filename}.csv"), "bytes": csv.len() },
                "csv": csv,
            })),
        })
    }
}

/// Keep letters, digits, dash and underscore. Everything else becomes `-`, so
/// `../../etc/passwd` cannot escape.
fn sanitise(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-').to_string();
    if trimmed.is_empty() {
        default_name()
    } else {
        trimmed.chars().take(64).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_supplied_filename_cannot_become_a_path() {
        assert_eq!(sanitise("../../etc/passwd"), "etc-passwd");
        assert_eq!(sanitise("revenue 2026/Q1"), "revenue-2026-Q1");
        assert_eq!(sanitise("....."), "quarry-export");
        assert_eq!(sanitise(""), "quarry-export");
        assert!(!sanitise(&"a".repeat(500)).len().gt(&64));
    }

    #[tokio::test]
    async fn the_csv_is_not_fed_back_into_the_prompt() {
        use quarry_core::QueryResult;
        use quarry_core::result::{Column, ColumnKind, Value};
        use quarry_sandbox::{Dialect, SqlPolicy};

        let ctx = Arc::new(SqlToolContext::new(
            Arc::new(super::super::sql::tests_support::NullConnector),
            SqlPolicy::new(Dialect::Postgres),
            50,
        ));
        ctx.set_last_result(QueryResult {
            columns: vec![Column::new("city", ColumnKind::Text)],
            rows: (0..200)
                .map(|i| vec![Value::Text(format!("city-{i}"))])
                .collect(),
            truncated: false,
            elapsed_ms: 1,
            sql: None,
        })
        .await;

        let out = ExportCsv::new(ctx)
            .call(
                serde_json::json!({"filename": "cities"}),
                &ToolContext {
                    workspace_id: quarry_core::WorkspaceId::new(),
                    run_id: quarry_core::RunId::new(),
                    locale: "en-US".into(),
                    row_limit: 1000,
                    timeout_ms: 5000,
                },
            )
            .await
            .expect("export");

        assert!(out.content.contains("200 row(s)"));
        assert!(
            !out.content.contains("city-150"),
            "the rows must not re-enter the prompt"
        );
        let meta = out.meta.expect("meta carries the file");
        assert_eq!(meta["download"]["filename"], "cities.csv");
        assert!(meta["csv"].as_str().unwrap().contains("city-150"));
    }
}
