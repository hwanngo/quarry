//! `run_sql`: the tool that does the actual work.
//!
//! Everything a model writes passes through `quarry_sandbox::validate` before
//! it reaches a connector. The tool keeps the last result in the shared
//! context, so `make_chart` and `export_csv` can act on it without the model
//! having to repeat the rows back — which would cost tokens and invite
//! transcription errors.

use std::sync::Arc;

use async_trait::async_trait;
use quarry_core::{
    Connector, ErrorCode, QuarryError, QueryResult, Result, Tool, ToolContext, ToolOutput,
};
use quarry_sandbox::{SqlPolicy, validate};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::sync::Mutex;

/// Shared state for the tools of one run.
#[derive(Debug)]
pub struct SqlToolContext {
    pub connector: Arc<dyn Connector>,
    pub policy: SqlPolicy,
    /// Rows the model last saw, for the tools that act on a result rather
    /// than on the database.
    last_result: Mutex<Option<QueryResult>>,
    /// Statements actually executed, in order, for the run record and for the
    /// "show me the SQL" panel.
    executed: Mutex<Vec<String>>,
    /// How many rows of a result go into the model's context.
    pub preview_rows: usize,
}

impl SqlToolContext {
    pub fn new(connector: Arc<dyn Connector>, policy: SqlPolicy, preview_rows: usize) -> Self {
        Self {
            connector,
            policy,
            last_result: Mutex::new(None),
            executed: Mutex::new(Vec::new()),
            preview_rows,
        }
    }

    pub async fn last_result(&self) -> Option<QueryResult> {
        self.last_result.lock().await.clone()
    }

    pub async fn set_last_result(&self, result: QueryResult) {
        *self.last_result.lock().await = Some(result);
    }

    pub async fn executed_sql(&self) -> Vec<String> {
        self.executed.lock().await.clone()
    }

    async fn record_executed(&self, sql: &str) {
        self.executed.lock().await.push(sql.to_string());
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunSqlArgs {
    /// One read-only SELECT statement.
    pub sql: String,
}

#[derive(Debug)]
pub struct RunSql {
    ctx: Arc<SqlToolContext>,
}

impl RunSql {
    pub fn new(ctx: Arc<SqlToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for RunSql {
    fn name(&self) -> &str {
        "run_sql"
    }

    fn description(&self) -> String {
        format!(
            "Run one read-only SELECT against the connected {} source and \
             return the rows. {} dialect. Writes, multiple statements and \
             system catalogs are refused. A row limit is applied \
             automatically; you will be told when it truncates a result.",
            self.ctx.connector.kind(),
            self.ctx.connector.dialect()
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(RunSqlArgs)).unwrap_or_default()
    }

    async fn call(&self, args: serde_json::Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let args: RunSqlArgs = serde_json::from_value(args)
            .map_err(|e| QuarryError::new(ErrorCode::ToolInputInvalid).detail(e))?;

        if !self.ctx.connector.supports_sql() {
            return Err(QuarryError::new(ErrorCode::QueryFailed).detail(format!(
                "the '{}' source does not run SQL; use sample_rows instead",
                self.ctx.connector.kind()
            )));
        }

        // The guardrail. Parse, judge, rewrite — then run only what came back.
        let mut policy = self.ctx.policy.clone();
        policy.row_limit = ctx.row_limit.min(policy.row_limit);
        policy.timeout_ms = ctx.timeout_ms.min(policy.timeout_ms);
        let validated = validate(&args.sql, &policy)?;

        let result = self
            .ctx
            .connector
            .run_query(&validated.sql, validated.row_limit, validated.timeout_ms)
            .await?;

        self.ctx.record_executed(&validated.sql).await;

        let mut summary = format!(
            "{} row{} in {} ms",
            result.row_count(),
            if result.row_count() == 1 { "" } else { "s" },
            result.elapsed_ms
        );
        if validated.limit_added {
            summary.push_str(&format!(
                "; a LIMIT {} was added because the query had none",
                validated.row_limit
            ));
        }
        // Two ways a result can be short of the truth, and the model must be
        // told about both, or it will present a capped table as a complete
        // answer — the most misleading failure mode here. The connector knows
        // when it cut rows off; only this layer knows that the LIMIT was ours
        // rather than the model's, and a borrowed LIMIT filled to the row is
        // almost always hiding more rows.
        if result.truncated || (validated.limit_added && result.row_count() >= validated.row_limit)
        {
            summary.push_str(&format!(
                "; the result was TRUNCATED at {} rows, so these are not all \
                 the rows and any total computed from them is incomplete",
                validated.row_limit
            ));
        }

        let body = format!(
            "SQL run:\n{}\n\n{}\n\n{}",
            validated.sql,
            summary,
            result.to_markdown(self.ctx.preview_rows)
        );

        self.ctx.set_last_result(result.clone()).await;

        Ok(ToolOutput {
            content: crate::prompt::wrap_tool_output("run_sql", &body),
            result: Some(result),
            chart: None,
            meta: Some(serde_json::json!({
                "tables": validated.tables,
                "limit_added": validated.limit_added,
            })),
        })
    }
}

/// A connector that answers nothing, for unit tests of tool metadata.
#[cfg(test)]
pub mod tests_support {
    use super::*;

    /// A store that remembers what it was asked to write, so a test can
    /// assert that nothing reached it as well as that something did.
    #[derive(Debug, Default)]
    pub struct RecordingStore {
        pub appends: std::sync::Mutex<Vec<quarry_core::OutputAppend>>,
    }

    #[async_trait::async_trait]
    impl quarry_core::OutputStore for RecordingStore {
        async fn append(&self, append: quarry_core::OutputAppend) -> quarry_core::Result<u64> {
            let n = append.rows.len() as u64;
            self.appends.lock().expect("not poisoned").push(append);
            Ok(n)
        }
    }

    #[derive(Debug)]
    pub struct NullConnector;

    #[async_trait]
    impl Connector for NullConnector {
        fn kind(&self) -> &'static str {
            "postgres"
        }
        fn source_id(&self) -> quarry_core::SourceId {
            quarry_core::SourceId::new()
        }
        async fn health_check(&self) -> Result<()> {
            Ok(())
        }
        async fn list_tables(&self) -> Result<Vec<quarry_core::TableDescriptor>> {
            Ok(vec![])
        }
        async fn describe_table(&self, _: &str) -> Result<quarry_core::TableDescriptor> {
            Err(QuarryError::new(ErrorCode::NotFound))
        }
        async fn sample_rows(&self, _: &str, _: usize) -> Result<QueryResult> {
            Ok(QueryResult::empty())
        }
        async fn run_query(&self, _: &str, _: usize, _: u64) -> Result<QueryResult> {
            Ok(QueryResult::empty())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::NullConnector;
    use super::*;

    #[test]
    fn the_schema_comes_from_the_struct_that_parses_the_arguments() {
        // Hand-writing the schema is how it drifts from the parser.
        let schema = RunSql::new(Arc::new(SqlToolContext::new(
            Arc::new(NullConnector),
            SqlPolicy::new(quarry_sandbox::Dialect::Postgres),
            50,
        )))
        .input_schema();
        assert_eq!(schema["properties"]["sql"]["type"], "string");
        assert_eq!(schema["required"][0], "sql");
    }

    #[test]
    fn the_description_names_the_dialect_the_model_must_write() {
        let t = RunSql::new(Arc::new(SqlToolContext::new(
            Arc::new(NullConnector),
            SqlPolicy::new(quarry_sandbox::Dialect::Postgres),
            50,
        )));
        assert!(t.description().contains("postgres dialect"));
        assert!(!t.requires_approval(), "a read needs no human");
    }
}
