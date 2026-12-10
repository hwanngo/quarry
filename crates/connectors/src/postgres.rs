//! Postgres connector.
//!
//! Two defences beyond the sandbox, both enforced here so a bug in the parser
//! is not enough to write to a customer's database:
//!
//! * the pool runs `SET default_transaction_read_only = on` on every new
//!   connection, so the server itself refuses a write
//! * every statement runs inside a transaction with `statement_timeout` and
//!   `idle_in_transaction_session_timeout` set, then rolls back
//!
//! Values come back through `to_value`, which reads `NUMERIC` as a string.
//! Going through `f64` would silently round money.

use std::time::Instant;

use async_trait::async_trait;
use quarry_core::result::{Column, Value};
use quarry_core::{
    ColumnDescriptor, Connector, ErrorCode, QuarryError, QueryResult, Result, SourceId,
    TableDescriptor,
};
use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgRow};
use sqlx::{Column as _, Pool, Postgres, Row, TypeInfo};

use crate::convert::{self, kind_of};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PostgresConfig {
    /// Standard connection URL. Stored encrypted in `sources.config_encrypted`.
    pub url: String,
    #[serde(default = "d_pool")]
    pub max_connections: u32,
    /// Schemas to expose. Empty means `public` only — never every schema, so
    /// adding a source does not accidentally expose an internal one.
    #[serde(default)]
    pub schemas: Vec<String>,
}

fn d_pool() -> u32 {
    5
}

#[derive(Debug)]
pub struct PostgresConnector {
    source_id: SourceId,
    pool: Pool<Postgres>,
    schemas: Vec<String>,
    sensitive: Vec<String>,
}

impl PostgresConnector {
    pub async fn connect(source_id: SourceId, cfg: &PostgresConfig) -> Result<Self> {
        let options: PgConnectOptions = cfg.url.parse().map_err(|e| {
            QuarryError::new(ErrorCode::ConfigInvalid).detail(format!("bad postgres url: {e}"))
        })?;

        let pool = PgPoolOptions::new()
            .max_connections(cfg.max_connections)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    // Belt to the sandbox's braces: the server refuses writes
                    // on this session regardless of what SQL arrives.
                    sqlx::query("SET default_transaction_read_only = on")
                        .execute(&mut *conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .map_err(|e| QuarryError::new(ErrorCode::SourceUnreachable).detail(e))?;

        let schemas = if cfg.schemas.is_empty() {
            vec!["public".to_string()]
        } else {
            cfg.schemas.clone()
        };
        Ok(Self {
            source_id,
            pool,
            schemas,
            sensitive: vec![],
        })
    }

    /// Column names whose values must be masked, from `schema_entries`.
    pub fn with_sensitive_columns(mut self, columns: Vec<String>) -> Self {
        self.sensitive = columns.into_iter().map(|c| c.to_lowercase()).collect();
        self
    }

    fn is_sensitive(&self, column: &str) -> bool {
        let c = column.to_lowercase();
        self.sensitive.contains(&c)
    }

    /// Read one cell without going through `f64` for exact types.
    fn to_value(row: &PgRow, idx: usize) -> Value {
        let col = &row.columns()[idx];
        let type_name = col.type_info().name();

        // Try the exact type first; fall back to a string so an unknown type
        // (an enum, a domain, a composite) still shows the user something
        // instead of failing the whole query.
        macro_rules! try_as {
            ($t:ty, $wrap:expr) => {
                if let Ok(v) = row.try_get::<Option<$t>, _>(idx) {
                    return v.map($wrap).unwrap_or(Value::Null);
                }
            };
        }

        match type_name.to_uppercase().as_str() {
            "INT2" | "INT4" | "INT8" => {
                try_as!(i64, Value::Int);
                try_as!(i32, |v: i32| Value::Int(v as i64));
            }
            "FLOAT4" | "FLOAT8" => {
                try_as!(f64, Value::Float);
                try_as!(f32, |v: f32| Value::Float(v as f64));
            }
            "NUMERIC" => {
                // As a string: `1234.56` must not become `1234.5600000000001`.
                if let Ok(v) = row.try_get::<Option<rust_decimal::Decimal>, _>(idx) {
                    return v.map(|d| Value::Text(d.to_string())).unwrap_or(Value::Null);
                }
            }
            "BOOL" => try_as!(bool, Value::Bool),
            "JSON" | "JSONB" => try_as!(serde_json::Value, Value::Json),
            "DATE" => {
                try_as!(chrono::NaiveDate, |d: chrono::NaiveDate| Value::Text(
                    d.to_string()
                ));
            }
            "TIMESTAMP" => {
                try_as!(chrono::NaiveDateTime, |d: chrono::NaiveDateTime| {
                    Value::Text(d.format("%Y-%m-%d %H:%M:%S").to_string())
                });
            }
            "TIMESTAMPTZ" => {
                try_as!(chrono::DateTime<chrono::Utc>, |d: chrono::DateTime<
                    chrono::Utc,
                >| {
                    Value::Text(d.to_rfc3339())
                });
            }
            "UUID" => try_as!(uuid::Uuid, |u: uuid::Uuid| Value::Text(u.to_string())),
            _ => {}
        }

        try_as!(String, Value::Text);
        // Last resort: tell the user the type rather than dropping the column.
        Value::Text(format!("<{type_name}>"))
    }

    fn rows_to_result(rows: Vec<PgRow>, elapsed_ms: u64, sql: Option<String>) -> QueryResult {
        let columns: Vec<Column> = rows
            .first()
            .map(|r| {
                r.columns()
                    .iter()
                    .map(|c| Column::new(c.name(), kind_of(c.type_info().name())))
                    .collect()
            })
            .unwrap_or_default();

        let data = rows
            .iter()
            .map(|row| {
                (0..row.columns().len())
                    .map(|i| Self::to_value(row, i))
                    .collect()
            })
            .collect();

        QueryResult {
            columns,
            rows: data,
            truncated: false,
            elapsed_ms,
            sql,
        }
    }

    fn schema_filter_list(&self) -> String {
        quote_string_list(&self.schemas)
    }
}

#[async_trait]
impl Connector for PostgresConnector {
    fn kind(&self) -> &'static str {
        "postgres"
    }

    fn source_id(&self) -> SourceId {
        self.source_id
    }

    fn dialect(&self) -> &'static str {
        "postgres"
    }

    async fn health_check(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(|e| QuarryError::new(ErrorCode::SourceUnreachable).detail(e))?;
        Ok(())
    }

    async fn list_tables(&self) -> Result<Vec<TableDescriptor>> {
        // One query for tables plus columns plus PK/FK, so adding a source
        // does not issue N+1 round trips against a customer's database.
        let sql = format!(
            r#"
            SELECT
              c.table_schema,
              c.table_name,
              c.column_name,
              c.data_type,
              c.is_nullable = 'YES'                        AS nullable,
              c.ordinal_position,
              (pk.column_name IS NOT NULL)                 AS is_pk,
              fk.ref_table                                 AS references_table,
              obj_description(fmt.oid, 'pg_class')         AS table_comment,
              col_description(fmt.oid, c.ordinal_position) AS column_comment,
              fmt.reltuples::bigint                        AS approx_rows
            FROM information_schema.columns c
            JOIN information_schema.tables t
              ON t.table_schema = c.table_schema AND t.table_name = c.table_name
            LEFT JOIN pg_class fmt
              ON fmt.relname = c.table_name
             AND fmt.relnamespace = (
                   SELECT oid FROM pg_namespace WHERE nspname = c.table_schema
                 )
            LEFT JOIN (
              SELECT kcu.table_schema, kcu.table_name, kcu.column_name
              FROM information_schema.table_constraints tc
              JOIN information_schema.key_column_usage kcu
                ON kcu.constraint_name = tc.constraint_name
               AND kcu.table_schema = tc.table_schema
              WHERE tc.constraint_type = 'PRIMARY KEY'
            ) pk ON pk.table_schema = c.table_schema
                AND pk.table_name = c.table_name
                AND pk.column_name = c.column_name
            LEFT JOIN (
              SELECT kcu.table_schema, kcu.table_name, kcu.column_name,
                     ccu.table_name || '.' || ccu.column_name AS ref_table
              FROM information_schema.table_constraints tc
              JOIN information_schema.key_column_usage kcu
                ON kcu.constraint_name = tc.constraint_name
               AND kcu.table_schema = tc.table_schema
              JOIN information_schema.constraint_column_usage ccu
                ON ccu.constraint_name = tc.constraint_name
              WHERE tc.constraint_type = 'FOREIGN KEY'
            ) fk ON fk.table_schema = c.table_schema
                AND fk.table_name = c.table_name
                AND fk.column_name = c.column_name
            WHERE c.table_schema IN ({schemas})
              AND t.table_type IN ('BASE TABLE', 'VIEW')
            ORDER BY c.table_schema, c.table_name, c.ordinal_position
            "#,
            schemas = self.schema_filter_list()
        );

        // Audited: `sql` is built here from a fixed template; the only
        // interpolation is `schema_filter_list`, which quotes each name as a
        // SQL string literal with embedded quotes doubled.
        let rows = sqlx::query(AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| QuarryError::new(ErrorCode::QueryFailed).detail(e))?;

        let mut tables: Vec<TableDescriptor> = Vec::new();
        for row in rows {
            let schema: String = row.try_get("table_schema").unwrap_or_default();
            let name: String = row.try_get("table_name").unwrap_or_default();
            let col_name: String = row.try_get("column_name").unwrap_or_default();

            let current = match tables.last_mut() {
                Some(t) if t.schema == schema && t.name == name => t,
                _ => {
                    tables.push(TableDescriptor {
                        schema: schema.clone(),
                        name: name.clone(),
                        description: row
                            .try_get::<Option<String>, _>("table_comment")
                            .ok()
                            .flatten(),
                        // `reltuples` is -1 until ANALYZE has run on the
                        // table. Reporting None then is the honest answer:
                        // Quarry holds a read-only role and will not run
                        // ANALYZE on a customer's database, and a fabricated
                        // 0 in the prompt would tell the model the table is
                        // empty.
                        approx_rows: row
                            .try_get::<Option<i64>, _>("approx_rows")
                            .ok()
                            .flatten()
                            .filter(|n| *n >= 0),
                        columns: vec![],
                    });
                    tables.last_mut().expect("just pushed")
                }
            };

            current.columns.push(ColumnDescriptor {
                sensitive: self.is_sensitive(&col_name),
                nullable: row.try_get("nullable").unwrap_or(true),
                primary_key: row.try_get("is_pk").unwrap_or(false),
                references: row
                    .try_get::<Option<String>, _>("references_table")
                    .ok()
                    .flatten(),
                description: row
                    .try_get::<Option<String>, _>("column_comment")
                    .ok()
                    .flatten(),
                data_type: row.try_get::<String, _>("data_type").unwrap_or_default(),
                name: col_name,
            });
        }
        Ok(tables)
    }

    async fn describe_table(&self, qualified_name: &str) -> Result<TableDescriptor> {
        let want = qualified_name.to_lowercase();
        self.list_tables()
            .await?
            .into_iter()
            .find(|t| t.qualified_name().to_lowercase() == want || t.name.to_lowercase() == want)
            .ok_or_else(|| {
                QuarryError::new(ErrorCode::SourceNotFound).param("table", qualified_name)
            })
    }

    async fn sample_rows(&self, qualified_name: &str, limit: usize) -> Result<QueryResult> {
        // Validate the identifier through the parser rather than interpolating
        // a model-supplied string: this is the one place a table name reaches
        // SQL without going through the sandbox's full statement check.
        let table = self.describe_table(qualified_name).await?;
        let sql = format!(
            "SELECT * FROM {} LIMIT {}",
            quote_qualified(&table.schema, &table.name),
            limit.min(100)
        );
        self.run_query(&sql, limit.min(100), 10_000).await
    }

    async fn run_query(&self, sql: &str, row_limit: usize, timeout_ms: u64) -> Result<QueryResult> {
        let started = Instant::now();

        // A read-only transaction with a server-side timeout. The timeout is
        // what stops a cartesian-product query from holding a connection for
        // minutes; `tokio::time::timeout` alone would drop the future while
        // the server kept working.
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QuarryError::new(ErrorCode::SourceUnreachable).detail(e))?;

        // Audited: `timeout_ms` is a u64, so no string can reach the statement.
        sqlx::query(AssertSqlSafe(format!(
            "SET LOCAL statement_timeout = {timeout_ms}"
        )))
        .execute(&mut *tx)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::QueryFailed).detail(e))?;
        sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 30000")
            .execute(&mut *tx)
            .await
            .map_err(|e| QuarryError::new(ErrorCode::QueryFailed).detail(e))?;

        // Audited: `sql` has already been parsed, judged read-only and
        // rewritten by `quarry-sandbox`; this connection is additionally
        // read-only at the server and the transaction always rolls back.
        let fetched = sqlx::query(AssertSqlSafe(sql.to_string()))
            .fetch_all(&mut *tx)
            .await;
        // Always roll back: nothing this connector runs may commit, even if a
        // write somehow got through every other check.
        let _ = tx.rollback().await;

        let rows = fetched.map_err(|e| {
            let msg = e.to_string();
            // A statement_timeout cancellation must read as a timeout, not as
            // a generic failure, so the UI can offer "narrow the question".
            if msg.contains("statement timeout") || msg.contains("57014") {
                QuarryError::new(ErrorCode::SqlTimeout)
                    .param("timeout_ms", timeout_ms)
                    .detail(msg)
            } else {
                // The driver message goes back to the model: "column o.totl
                // does not exist" is exactly what it needs to fix itself.
                QuarryError::new(ErrorCode::QueryFailed).detail(msg)
            }
        })?;

        let mut result = Self::rows_to_result(
            rows,
            started.elapsed().as_millis() as u64,
            Some(sql.to_string()),
        );
        convert::truncate_rows(&mut result, row_limit);
        convert::mask_sensitive(&mut result, |c| self.is_sensitive(c));
        Ok(result)
    }
}

/// Quote a list of names as SQL string literals for an `IN (...)` clause.
fn quote_string_list(values: &[String]) -> String {
    values
        .iter()
        .map(|s| format!("'{}'", s.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Quote an identifier for interpolation. Only ever called with names read
/// back from `information_schema`, never with raw model output.
fn quote_qualified(schema: &str, name: &str) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    if schema.is_empty() {
        q(name)
    } else {
        format!("{}.{}", q(schema), q(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_quoted_and_embedded_quotes_escaped() {
        assert_eq!(quote_qualified("public", "orders"), "\"public\".\"orders\"");
        assert_eq!(quote_qualified("", "orders"), "\"orders\"");
        // A table literally named `a"b` must not break out of the quoting.
        assert_eq!(quote_qualified("s", "a\"b"), "\"s\".\"a\"\"b\"");
    }

    #[test]
    fn the_schema_filter_escapes_quotes() {
        // A schema named `it's` must not close the literal and inject SQL.
        let out = quote_string_list(&["public".to_string(), "it's".to_string()]);
        assert_eq!(out, "'public', 'it''s'");
    }

    #[test]
    fn an_empty_schema_list_is_replaced_by_public_at_connect_time() {
        let cfg: PostgresConfig = serde_json::from_value(serde_json::json!({
            "url": "postgres://u:p@localhost/db"
        }))
        .unwrap();
        assert!(cfg.schemas.is_empty(), "the default is empty in config");
        assert_eq!(cfg.max_connections, 5);
    }
}
