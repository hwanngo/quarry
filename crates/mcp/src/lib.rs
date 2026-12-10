//! An MCP server over stdio.
//!
//! The point is that Claude Desktop, Cursor or any other MCP client gets
//! *Quarry's* tools — the same `run_sql` behind the same AST guardrails, the
//! same masking, the same row caps. A client cannot reach the database
//! directly; it asks Quarry, and Quarry decides.
//!
//! The protocol is small enough to implement directly: JSON-RPC 2.0 over
//! newline-delimited JSON on stdin/stdout, three methods that matter
//! (`initialize`, `tools/list`, `tools/call`) and a notification to ignore.
//! A dependency for that would be more code, not less.

pub mod protocol;
pub mod server;

pub use protocol::{Request, Response, RpcError};
pub use server::McpServer;

/// The MCP revision this server speaks.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
