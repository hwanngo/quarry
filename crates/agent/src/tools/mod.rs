//! The tools the agent may call.
//!
//! Each is a `quarry_core::Tool`: a name, a description the model reads, a
//! JSON schema generated from the Rust argument struct by `schemars`, and a
//! flag saying whether a human must approve it. Generating the schema from the
//! struct that parses the arguments means the two can never drift.
//!
//! The same objects are re-exported by the MCP server, so Claude Desktop gets
//! exactly the tools — and exactly the guardrails — that Quarry's own agent has.

pub mod chart;
pub mod export;
pub mod schema;
pub mod sql;
pub mod write;

use std::sync::Arc;

use quarry_core::Tool;

/// Build the read-only tool set for one source.
pub fn read_tools(ctx: Arc<sql::SqlToolContext>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(schema::ListSources::new(ctx.clone())),
        Arc::new(schema::DescribeTable::new(ctx.clone())),
        Arc::new(schema::SampleRows::new(ctx.clone())),
        Arc::new(sql::RunSql::new(ctx.clone())),
        Arc::new(chart::MakeChart::new(ctx.clone())),
        Arc::new(export::ExportCsv::new(ctx)),
    ]
}
