//! The three seams of the system.
//!
//! `LlmProvider` is how the agent talks to any model; `Connector` is how it
//! reaches any data source; `Tool` is what it is allowed to do. Each is an
//! object-safe async trait so the agent holds a `Vec<Arc<dyn Tool>>` and the
//! MCP server can re-export the very same objects.

use async_trait::async_trait;
use futures::stream::BoxStream;

use crate::error::Result;
use crate::ids::{ActionId, RunId, SourceId, WorkspaceId};
use crate::llm::{ChatRequest, ChatResponse, StreamEvent};
use crate::result::QueryResult;

pub use crate::llm::ToolDecl;

#[async_trait]
pub trait LlmProvider: Send + Sync + std::fmt::Debug {
    /// One non-streaming call.
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse>;

    /// Same call, streamed. Ends with exactly one `StreamEvent::Done`.
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<StreamEvent>>>;

    /// Embeddings for retrieval. Providers without an embeddings endpoint
    /// return `ProviderUnavailable` and retrieval falls back to lexical search.
    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Err(crate::err!(ProviderUnavailable).detail("provider has no embeddings endpoint"))
    }
}

/// One table or view as the retrieval index and the allowlist see it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TableDescriptor {
    pub schema: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub columns: Vec<ColumnDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_rows: Option<i64>,
}

impl TableDescriptor {
    pub fn qualified_name(&self) -> String {
        if self.schema.is_empty() || self.schema == "public" {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    /// Compact DDL-like text for the model's context. Cheaper in tokens than
    /// JSON and closer to what the model saw during training.
    pub fn to_prompt(&self) -> String {
        let mut s = format!("TABLE {}", self.qualified_name());
        if let Some(n) = self.approx_rows {
            s.push_str(&format!(" (~{n} rows)"));
        }
        if let Some(d) = &self.description {
            s.push_str(&format!("  -- {d}"));
        }
        s.push('\n');
        for c in &self.columns {
            s.push_str(&format!("  {} {}", c.name, c.data_type));
            if c.primary_key {
                s.push_str(" PK");
            }
            if let Some(fk) = &c.references {
                s.push_str(&format!(" -> {fk}"));
            }
            if c.sensitive {
                s.push_str(" [sensitive: values are masked]");
            }
            if let Some(d) = &c.description {
                s.push_str(&format!("  -- {d}"));
            }
            s.push('\n');
        }
        s
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ColumnDescriptor {
    pub name: String,
    pub data_type: String,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub primary_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Values of a sensitive column are masked before they reach the model or
    /// the browser.
    #[serde(default)]
    pub sensitive: bool,
}

impl ColumnDescriptor {
    pub fn new(name: impl Into<String>, data_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            primary_key: false,
            references: None,
            description: None,
            sensitive: false,
        }
    }
}

#[async_trait]
pub trait Connector: Send + Sync + std::fmt::Debug {
    /// Stable kind string: `postgres`, `files`, `sheets`, `rest`.
    fn kind(&self) -> &'static str;

    fn source_id(&self) -> SourceId;

    /// Does this source answer SQL? `false` for REST, which only lists
    /// endpoints — the agent must not try to write SQL against it.
    fn supports_sql(&self) -> bool {
        true
    }

    /// SQL dialect name passed to the parser and named in the prompt, so the
    /// model writes DuckDB syntax for files and Postgres syntax for Postgres.
    fn dialect(&self) -> &'static str {
        "postgres"
    }

    async fn health_check(&self) -> Result<()>;

    async fn list_tables(&self) -> Result<Vec<TableDescriptor>>;

    async fn describe_table(&self, qualified_name: &str) -> Result<TableDescriptor>;

    /// A few rows so the model can see real value shapes. Masked columns come
    /// back masked.
    async fn sample_rows(&self, qualified_name: &str, limit: usize) -> Result<QueryResult>;

    /// Run an already-validated statement. Implementations must still apply
    /// their own timeout and row cap: the sandbox is the first line of
    /// defence, not the only one.
    async fn run_query(&self, sql: &str, row_limit: usize, timeout_ms: u64) -> Result<QueryResult>;
}

/// What a tool is allowed to know about the run invoking it.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub locale: String,
    pub row_limit: usize,
    pub timeout_ms: u64,
}

/// Where an approved write lands.
///
/// Separate from `Connector` on purpose. A connector reads a customer's data
/// and the Postgres one holds every connection read-only at the server; giving
/// that trait a write method would put the two capabilities behind one object
/// and invite exactly the mistake this design is avoiding. Rows go to
/// Quarry's own store instead.
#[async_trait]
pub trait OutputStore: Send + Sync + std::fmt::Debug {
    /// Append rows to an allowlisted destination. Returns how many landed.
    ///
    /// Called only after a person approved, with the payload that was stored
    /// when the action was proposed — so what is written is what was shown.
    async fn append(&self, append: OutputAppend) -> Result<u64>;
}

/// One approved append.
///
/// Owned rather than borrowed: it is built once, at the moment of approval,
/// and the rows are cloned on their way into the store anyway. Borrowing here
/// bought nothing and made the trait awkward to implement.
#[derive(Debug)]
pub struct OutputAppend {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub action_id: ActionId,
    /// The allowlisted destination name. Not a table name: nothing a model or
    /// an approver sends chooses where this is written.
    pub target: String,
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

#[async_trait]
pub trait Tool: Send + Sync + std::fmt::Debug {
    fn name(&self) -> &str;

    /// Shown to the model. Worth writing carefully: it is the only
    /// instruction the model gets about when to reach for this tool.
    fn description(&self) -> String;

    /// JSON schema for the arguments, normally from `schemars`.
    fn input_schema(&self) -> serde_json::Value;

    /// Tools that change something outside Quarry return `true`: the agent
    /// parks the call as a pending action and waits for a human.
    fn requires_approval(&self) -> bool {
        false
    }

    fn declaration(&self) -> ToolDecl {
        ToolDecl {
            name: self.name().to_string(),
            description: self.description(),
            input_schema: self.input_schema(),
        }
    }

    /// Run the tool. Arguments have already been checked against the schema.
    async fn call(&self, args: serde_json::Value, ctx: &ToolContext) -> Result<ToolOutput>;
}

/// What a tool hands back: prose for the model, plus optional structured data
/// the UI renders directly without sending it through the model again.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ToolOutput {
    /// Fed back into the conversation.
    pub content: String,
    /// Rendered as a table in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<QueryResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::chart::ChartSpec>,
    /// Arbitrary extra payload for the UI (download links, action ids).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
}

impl ToolOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Default::default()
        }
    }

    pub fn with_result(mut self, result: QueryResult) -> Self {
        self.result = Some(result);
        self
    }

    pub fn with_chart(mut self, chart: crate::chart::ChartSpec) -> Self {
        self.chart = Some(chart);
        self
    }

    pub fn with_meta(mut self, meta: serde_json::Value) -> Self {
        self.meta = Some(meta);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_prompt_warns_the_model_about_masked_columns() {
        let t = TableDescriptor {
            schema: "public".into(),
            name: "customers".into(),
            description: Some("retail customers".into()),
            approx_rows: Some(1200),
            columns: vec![
                ColumnDescriptor {
                    primary_key: true,
                    ..ColumnDescriptor::new("id", "bigint")
                },
                ColumnDescriptor {
                    sensitive: true,
                    ..ColumnDescriptor::new("email", "text")
                },
            ],
        };
        let p = t.to_prompt();
        assert!(p.contains("TABLE customers (~1200 rows)"));
        assert!(p.contains("id bigint PK"));
        assert!(p.contains("[sensitive: values are masked]"));
    }

    #[test]
    fn non_public_schemas_stay_qualified() {
        let t = TableDescriptor {
            schema: "sales".into(),
            name: "orders".into(),
            description: None,
            approx_rows: None,
            columns: vec![],
        };
        assert_eq!(t.qualified_name(), "sales.orders");
    }
}
