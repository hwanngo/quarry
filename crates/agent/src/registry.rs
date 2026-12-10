//! The tool registry.
//!
//! Holds the tools for one run, hands the model their declarations, and
//! dispatches a call by name. Dispatch is the only place a tool is invoked,
//! so the approval check cannot be bypassed by adding a tool.

use std::collections::BTreeMap;
use std::sync::Arc;

use quarry_core::llm::ToolDecl;
use quarry_core::{Result, Tool, ToolContext, ToolOutput, err};

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.names())
            .finish()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        for t in tools {
            self.tools.insert(t.name().to_string(), t);
        }
        self
    }

    pub fn add(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    /// `true` when any tool needs a human, which changes the system prompt.
    pub fn has_write_tools(&self) -> bool {
        self.tools.values().any(|t| t.requires_approval())
    }

    /// What the model is told it can call.
    pub fn declarations(&self) -> Vec<ToolDecl> {
        self.tools
            .values()
            .map(|t| ToolDecl {
                name: t.name().to_string(),
                description: t.description(),
                input_schema: t.input_schema(),
            })
            .collect()
    }

    /// Run a tool by name.
    ///
    /// An unknown name comes back naming the tools that do exist — a model
    /// that invented a name can then correct itself instead of repeating it.
    pub async fn call(
        &self,
        name: &str,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput> {
        let Some(tool) = self.tools.get(name) else {
            return Err(err!(
                ToolNotFound,
                tool = name,
                available = self.names().join(", ")
            ));
        };
        tool.call(args, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::sql::{SqlToolContext, tests_support::NullConnector};
    use quarry_core::ErrorCode;
    use quarry_sandbox::{Dialect, SqlPolicy};

    fn registry() -> ToolRegistry {
        let ctx = Arc::new(SqlToolContext::new(
            Arc::new(NullConnector),
            SqlPolicy::new(Dialect::Postgres),
            50,
        ));
        ToolRegistry::new().with(crate::tools::read_tools(ctx))
    }

    fn tool_ctx() -> ToolContext {
        ToolContext {
            workspace_id: quarry_core::WorkspaceId::new(),
            run_id: quarry_core::RunId::new(),
            locale: "en-US".into(),
            row_limit: 1000,
            timeout_ms: 5000,
        }
    }

    #[test]
    fn the_read_only_set_has_no_tool_that_needs_a_human() {
        let r = registry();
        assert!(!r.has_write_tools());
        assert_eq!(
            r.names(),
            vec![
                "describe_table",
                "export_csv",
                "list_sources",
                "make_chart",
                "run_sql",
                "sample_rows"
            ]
        );
    }

    #[test]
    fn every_declaration_carries_an_object_schema() {
        // A declaration without a schema makes the provider reject the whole
        // request, which looks like a model failure rather than a config bug.
        for d in registry().declarations() {
            assert!(!d.description.is_empty(), "{} has no description", d.name);
            assert_eq!(d.input_schema["type"], "object", "{} schema", d.name);
        }
    }

    #[tokio::test]
    async fn an_invented_tool_name_comes_back_with_the_real_list() {
        let err = registry()
            .call("run_query", serde_json::json!({}), &tool_ctx())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ToolNotFound);
        assert!(err.params["available"].contains("run_sql"));
    }

    #[test]
    fn adding_a_write_tool_changes_what_the_prompt_must_explain() {
        let mut r = registry();
        r.add(Arc::new(crate::tools::write::AppendRows::new(
            Arc::new(crate::tools::sql::tests_support::RecordingStore::default()),
            vec!["forecast".into()],
            500,
        )));
        assert!(r.has_write_tools());
    }

    #[test]
    fn a_tool_added_twice_does_not_appear_twice_to_the_model() {
        let ctx = Arc::new(SqlToolContext::new(
            Arc::new(NullConnector),
            SqlPolicy::new(Dialect::Postgres),
            50,
        ));
        let mut r = registry();
        r.add(Arc::new(crate::tools::sql::RunSql::new(ctx)));
        assert_eq!(r.names().iter().filter(|n| **n == "run_sql").count(), 1);
    }
}
