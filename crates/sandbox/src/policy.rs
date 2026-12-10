//! What the sandbox is configured to allow.

use serde::{Deserialize, Serialize};
use sqlparser::dialect::{DuckDbDialect, GenericDialect, PostgreSqlDialect};

/// SQL dialect to parse as. Chosen by the connector, because the model is told
/// which dialect to write for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    Postgres,
    Duckdb,
    Generic,
}

impl Dialect {
    pub fn from_name(name: &str) -> Self {
        match name {
            "duckdb" => Self::Duckdb,
            "postgres" | "postgresql" => Self::Postgres,
            _ => Self::Generic,
        }
    }

    pub(crate) fn parser(self) -> Box<dyn sqlparser::dialect::Dialect> {
        match self {
            Self::Postgres => Box::new(PostgreSqlDialect {}),
            Self::Duckdb => Box::new(DuckDbDialect {}),
            Self::Generic => Box::new(GenericDialect {}),
        }
    }
}

/// Functions that read the filesystem, reach the network, sleep, or run code.
/// A read-only role blocks most of these too, but blocking them here gives the
/// model a specific, fixable error instead of a database permission failure.
pub const BLOCKED_FUNCTIONS: &[&str] = &[
    // filesystem / large objects
    "pg_read_file",
    "pg_read_binary_file",
    "pg_ls_dir",
    "pg_stat_file",
    "lo_import",
    "lo_export",
    "read_csv",
    "read_csv_auto",
    "read_parquet",
    "read_json",
    "read_json_auto",
    "read_text",
    "read_blob",
    "glob",
    // network
    "dblink",
    "dblink_exec",
    "postgres_scan",
    "httpfs",
    "http_get",
    "http_post",
    // denial of service
    "pg_sleep",
    "pg_sleep_for",
    "pg_sleep_until",
    // code execution / privilege
    "pg_execute_server_program",
    "pg_reload_conf",
    "pg_terminate_backend",
    "pg_cancel_backend",
    "set_config",
    "shell",
    "install",
    "load",
    // duckdb escapes
    "duckdb_settings",
    "sniff_csv",
];

#[derive(Debug, Clone)]
pub struct SqlPolicy {
    pub dialect: Dialect,
    /// Reject anything that is not a single read. Off only for a trusted
    /// internal caller; never for model-written SQL.
    pub enforce_select_only: bool,
    /// Add `LIMIT` when the query has none.
    pub auto_limit: bool,
    pub row_limit: usize,
    pub timeout_ms: u64,
    /// Which tables the workspace may read. Empty means "no allowlist
    /// configured", which allows everything the database role can see.
    pub allowlist: crate::Allowlist,
}

impl SqlPolicy {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            enforce_select_only: true,
            auto_limit: true,
            row_limit: 5_000,
            timeout_ms: 15_000,
            allowlist: crate::Allowlist::unrestricted(),
        }
    }

    pub fn from_config(
        dialect: &str,
        guardrails: &quarry_core::config::GuardrailConfig,
        limits: &quarry_core::config::LimitsConfig,
    ) -> Self {
        Self {
            dialect: Dialect::from_name(dialect),
            enforce_select_only: guardrails.enforce_select_only,
            auto_limit: guardrails.auto_limit,
            row_limit: limits.sql_row_limit,
            timeout_ms: limits.sql_timeout_ms,
            allowlist: crate::Allowlist::unrestricted(),
        }
    }

    pub fn with_allowlist(mut self, allowlist: crate::Allowlist) -> Self {
        self.allowlist = allowlist;
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_row_limit(mut self, limit: usize) -> Self {
        self.row_limit = limit;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_names_match_what_connectors_report() {
        assert_eq!(Dialect::from_name("postgres"), Dialect::Postgres);
        assert_eq!(Dialect::from_name("duckdb"), Dialect::Duckdb);
        assert_eq!(Dialect::from_name("sheets"), Dialect::Generic);
    }

    #[test]
    fn the_blocked_list_covers_both_engines_escape_hatches() {
        // Postgres file reads and DuckDB's file-reading table functions are
        // both ways to turn a SELECT into arbitrary file access.
        assert!(BLOCKED_FUNCTIONS.contains(&"pg_read_file"));
        assert!(BLOCKED_FUNCTIONS.contains(&"read_csv_auto"));
        assert!(BLOCKED_FUNCTIONS.contains(&"dblink"));
        assert!(BLOCKED_FUNCTIONS.contains(&"pg_sleep"));
    }
}
