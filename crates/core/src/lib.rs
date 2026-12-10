//! Shared vocabulary for every Quarry crate: errors with stable codes, config,
//! the three extension traits (`LlmProvider`, `Tool`, `Connector`) and the
//! wire types that travel between them.
//!
//! Nothing here performs IO. Keeping this crate IO-free is what lets `sandbox`,
//! `llm` and `connectors` be unit-tested without a database or a model server.

pub mod chart;
pub mod config;
pub mod error;
pub mod ids;
pub mod llm;
pub mod mask;
pub mod message;
pub mod result;
pub mod traits;

pub use chart::{ChartKind, ChartSpec};
pub use config::{
    CliConfig, CliFormat, Config, DockerConfig, HookConfig, HookStage, ModelConfig, NEVER_PASS_ENV,
    OnHookError, Protocol, ToolSupport,
};
pub use error::{ErrorCode, QuarryError, Result};
pub use ids::*;
pub use llm::{ChatRequest, ChatResponse, FinishReason, StreamEvent, ToolChoice, Usage};
pub use message::{ContentBlock, Message, Role, ToolCall, ToolResult};
pub use result::{Column, ColumnKind, QueryResult, Value};
pub use traits::{
    ColumnDescriptor, Connector, LlmProvider, OutputAppend, OutputStore, TableDescriptor, Tool,
    ToolContext, ToolDecl, ToolOutput,
};
