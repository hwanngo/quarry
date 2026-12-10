//! `quarry-mcp` — the MCP server binary.
//!
//! Points at one data source and speaks MCP on stdio, so a client's config is
//! a command and a path rather than a URL and a token:
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "quarry": {
//!       "command": "quarry-mcp",
//!       "args": ["--files", "/data/retail"]
//!     }
//!   }
//! }
//! ```
//!
//! Logging goes to stderr, never stdout: stdout is the protocol channel, and
//! one stray log line there corrupts the stream.

use std::sync::Arc;

use quarry_agent::tools::sql::SqlToolContext;
use quarry_connectors::{FilesConfig, PostgresConfig, SourceConfig};
use quarry_core::SourceId;
use quarry_mcp::McpServer;
use quarry_mcp::server::serve_stdio;
use quarry_sandbox::{Allowlist, Dialect, SqlPolicy};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
quarry-mcp — Quarry's tools and guardrails over MCP (stdio)

USAGE:
    quarry-mcp --files <DIR>
    quarry-mcp --postgres <URL> [--schema <NAME>]

OPTIONS:
    --files <DIR>        Serve the CSV, Parquet and JSON files in DIR
    --postgres <URL>     Serve a Postgres database (read-only)
    --schema <NAME>      Restrict Postgres to one schema (default: public)
    --row-limit <N>      Maximum rows per query (default: 1000)
    --timeout-ms <N>     Statement timeout (default: 15000)
    --locale <TAG>       en-US or vi-VN (default: en-US)
    -h, --help           Print this help

The connection string is read from the command line, so prefer an environment
variable expanded by your MCP client's config over writing it in a file.
";

struct Args {
    source: SourceConfig,
    row_limit: usize,
    timeout_ms: u64,
    locale: String,
}

fn parse_args() -> Result<Args, String> {
    let mut source: Option<SourceConfig> = None;
    let mut schema = "public".to_string();
    let mut row_limit = 1000usize;
    let mut timeout_ms = 15_000u64;
    let mut locale = "en-US".to_string();
    let mut postgres_url: Option<String> = None;

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        let next = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            argv.get(*i)
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--files" => {
                let dir = next(&mut i)?;
                source = Some(SourceConfig::Files(FilesConfig {
                    root: std::path::PathBuf::from(dir),
                    files: vec![],
                }));
            }
            "--postgres" => postgres_url = Some(next(&mut i)?),
            "--schema" => schema = next(&mut i)?,
            "--row-limit" => {
                row_limit = next(&mut i)?
                    .parse()
                    .map_err(|_| "--row-limit must be a number")?;
            }
            "--timeout-ms" => {
                timeout_ms = next(&mut i)?
                    .parse()
                    .map_err(|_| "--timeout-ms must be a number")?;
            }
            "--locale" => locale = next(&mut i)?,
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }

    if let Some(url) = postgres_url {
        source = Some(SourceConfig::Postgres(PostgresConfig {
            url,
            max_connections: 4,
            schemas: vec![schema],
        }));
    }

    Ok(Args {
        source: source.ok_or("give either --files or --postgres; see --help")?,
        row_limit,
        timeout_ms,
        locale,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // stderr, always: stdout is the protocol channel.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_env("QUARRY_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("quarry-mcp: {e}");
            std::process::exit(2);
        }
    };

    let source_id = SourceId::new();
    let connector = args.source.open(source_id, vec![]).await?;
    connector.health_check().await?;

    let tables = connector.list_tables().await?;
    tracing::info!(
        kind = connector.kind(),
        tables = tables.len(),
        "quarry-mcp is serving on stdio"
    );

    // The allowlist is the tables this source actually has, so a question
    // about a table that is not here is refused by the parser rather than by
    // the database.
    let policy = SqlPolicy::new(Dialect::from_name(connector.dialect()))
        .with_row_limit(args.row_limit)
        .with_timeout_ms(args.timeout_ms)
        .with_allowlist(Allowlist::from_tables(
            tables.iter().map(|t| t.qualified_name()),
        ));

    let sql_ctx = Arc::new(SqlToolContext::new(connector, policy, 50));
    let server = McpServer::new(sql_ctx, args.row_limit, args.timeout_ms).with_locale(args.locale);

    serve_stdio(&server).await?;
    Ok(())
}
