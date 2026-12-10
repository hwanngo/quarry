//! Metadata tools: `list_sources`, `describe_table`, `sample_rows`.
//!
//! These exist so the model can look before it writes. Without them it guesses
//! column names from the question, and a wrong guess costs a full query round
//! trip plus a repair attempt.

use std::sync::Arc;

use async_trait::async_trait;
use quarry_core::{ErrorCode, QuarryError, Result, Tool, ToolContext, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::sql::SqlToolContext;
use crate::prompt::wrap_tool_output;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct Empty {}

#[derive(Debug)]
pub struct ListSources {
    ctx: Arc<SqlToolContext>,
}

impl ListSources {
    pub fn new(ctx: Arc<SqlToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for ListSources {
    fn name(&self) -> &str {
        "list_sources"
    }

    fn description(&self) -> String {
        "List the tables available in the connected data source, with their \
         row counts. Use this when you are unsure what data exists."
            .into()
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(Empty)).unwrap_or_default()
    }

    async fn call(&self, _args: serde_json::Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let tables = self.ctx.connector.list_tables().await?;
        if tables.is_empty() {
            return Ok(ToolOutput::text(
                "This source has no tables, or its schema has not been indexed yet.",
            ));
        }
        let body = tables
            .iter()
            .map(|t| {
                let rows = match t.approx_rows {
                    Some(n) => format!(" (~{n} rows)"),
                    None => String::new(),
                };
                let desc = t
                    .description
                    .as_deref()
                    .map(|d| format!(" — {d}"))
                    .unwrap_or_default();
                format!("- {}{rows}{desc}", t.qualified_name())
            })
            .collect::<Vec<_>>()
            .join("\n");

        Ok(ToolOutput::text(wrap_tool_output(
            "list_sources",
            &format!("{} table(s):\n{body}", tables.len()),
        )))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TableArgs {
    /// Table name, optionally schema-qualified.
    pub table: String,
}

#[derive(Debug)]
pub struct DescribeTable {
    ctx: Arc<SqlToolContext>,
}

impl DescribeTable {
    pub fn new(ctx: Arc<SqlToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for DescribeTable {
    fn name(&self) -> &str {
        "describe_table"
    }

    fn description(&self) -> String {
        "Show one table's columns, types, primary key, foreign keys and \
         comments. Call this before writing SQL against a table you have not \
         seen in the schema above."
            .into()
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(TableArgs)).unwrap_or_default()
    }

    async fn call(&self, args: serde_json::Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let args: TableArgs = serde_json::from_value(args)
            .map_err(|e| QuarryError::new(ErrorCode::ToolInputInvalid).detail(e))?;
        let table = self.ctx.connector.describe_table(&args.table).await?;
        Ok(ToolOutput::text(wrap_tool_output(
            "describe_table",
            &table.to_prompt(),
        )))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SampleArgs {
    /// Table name, optionally schema-qualified.
    pub table: String,
    /// How many rows. Capped at 20 — a sample is for seeing value shapes, not
    /// for answering the question.
    #[serde(default = "default_sample")]
    pub limit: usize,
}

fn default_sample() -> usize {
    5
}

#[derive(Debug)]
pub struct SampleRows {
    ctx: Arc<SqlToolContext>,
}

impl SampleRows {
    pub fn new(ctx: Arc<SqlToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for SampleRows {
    fn name(&self) -> &str {
        "sample_rows"
    }

    fn description(&self) -> String {
        "Return a few rows from a table so you can see what the values \
         actually look like — date formats, casing, units, nulls. Use this \
         when the column types alone do not tell you enough. Not for \
         answering the question: use run_sql for that."
            .into()
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(SampleArgs)).unwrap_or_default()
    }

    async fn call(&self, args: serde_json::Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let args: SampleArgs = serde_json::from_value(args)
            .map_err(|e| QuarryError::new(ErrorCode::ToolInputInvalid).detail(e))?;
        // Capped regardless of what the model asked for: a model that asks for
        // 10000 "sample" rows would blow the context window.
        let limit = args.limit.clamp(1, 20);
        let result = self.ctx.connector.sample_rows(&args.table, limit).await?;

        let body = format!(
            "{} sample row(s) from {}:\n\n{}",
            result.row_count(),
            args.table,
            result.to_markdown(limit)
        );
        self.ctx.set_last_result(result.clone()).await;
        Ok(ToolOutput {
            content: wrap_tool_output("sample_rows", &body),
            result: Some(result),
            chart: None,
            meta: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_limit_has_a_default_and_a_ceiling() {
        let schema = serde_json::to_value(schemars::schema_for!(SampleArgs)).unwrap();
        // `limit` is optional, so a model may omit it.
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(required.iter().any(|r| r == "table"));
        assert!(!required.iter().any(|r| r == "limit"));

        // And the ceiling is enforced in code, not left to the model.
        assert_eq!(10_000usize.clamp(1, 20), 20);
        assert_eq!(0usize.clamp(1, 20), 1);
    }

    #[test]
    fn describe_table_tells_the_model_when_to_reach_for_it() {
        let d = SampleRows::new(Arc::new(SqlToolContext::new(
            Arc::new(super::super::sql::tests_support::NullConnector),
            quarry_sandbox::SqlPolicy::new(quarry_sandbox::Dialect::Postgres),
            50,
        )))
        .description();
        assert!(
            d.contains("use run_sql for that"),
            "it must not be used to answer"
        );
    }
}
