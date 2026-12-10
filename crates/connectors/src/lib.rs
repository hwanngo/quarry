//! Data source connectors.
//!
//! Each implements `quarry_core::Connector`, so the agent, the MCP server and
//! the eval runner all reach every source the same way. Guardrails live above
//! this layer (`quarry-sandbox`) and below it (a read-only database role), and
//! value masking happens here, in `convert`, before a sensitive value can
//! reach a model's context.

pub mod convert;
pub mod postgres;
pub mod registry;
pub mod rest;

#[cfg(feature = "files")]
pub mod files;
#[cfg(feature = "files")]
pub mod sheets;

pub use postgres::{PostgresConfig, PostgresConnector};
pub use registry::{ConnectorRegistry, SourceConfig};
pub use rest::{RestConfig, RestConnector, RestEndpoint};

#[cfg(feature = "files")]
pub use files::{FilesConfig, FilesConnector};
#[cfg(feature = "files")]
pub use sheets::{SheetsConfig, SheetsConnector};
