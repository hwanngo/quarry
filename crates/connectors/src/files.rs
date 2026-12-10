//! Local files via DuckDB: CSV, TSV, Parquet, JSON, Excel.
//!
//! The model writes ordinary SQL against table names; this connector registers
//! each allowed file as a DuckDB view at startup, so the model never names a
//! path and `read_csv('/etc/passwd')` stays blocked by the sandbox.
//!
//! DuckDB is synchronous C++, so every call runs on `spawn_blocking`. The
//! connection lives behind a mutex: DuckDB connections are not `Sync`, and one
//! file-backed source is not a throughput bottleneck.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use duckdb::Connection;
use duckdb::types::ValueRef;
use quarry_core::result::{Column, ColumnKind, Value};
use quarry_core::{
    ColumnDescriptor, Connector, ErrorCode, QuarryError, QueryResult, Result, SourceId,
    TableDescriptor,
};
use tokio::sync::Mutex;

use crate::convert::{self, kind_of};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FilesConfig {
    /// Directory holding the data files. Everything readable is registered
    /// from here; nothing outside it is reachable.
    pub root: PathBuf,
    /// Optional explicit list of files, relative to `root`. Empty means
    /// "every supported file in the directory".
    #[serde(default)]
    pub files: Vec<String>,
}

const SUPPORTED: &[&str] = &["csv", "tsv", "txt", "parquet", "json", "ndjson", "jsonl"];

#[derive(Debug)]
struct Registered {
    view: String,
    path: PathBuf,
}

#[derive(Debug)]
pub struct FilesConnector {
    source_id: SourceId,
    conn: Arc<Mutex<Connection>>,
    registered: Vec<Registered>,
    sensitive: Vec<String>,
}

impl FilesConnector {
    pub async fn open(source_id: SourceId, cfg: &FilesConfig) -> Result<Self> {
        let root = cfg.root.canonicalize().map_err(|e| {
            QuarryError::new(ErrorCode::FileNotFound)
                .param("path", cfg.root.display())
                .detail(e)
        })?;

        let mut wanted: Vec<PathBuf> = Vec::new();
        if cfg.files.is_empty() {
            let mut entries = tokio::fs::read_dir(&root)
                .await
                .map_err(|e| QuarryError::new(ErrorCode::FileNotFound).detail(e))?;
            while let Some(e) = entries
                .next_entry()
                .await
                .map_err(|e| QuarryError::new(ErrorCode::FileNotFound).detail(e))?
            {
                let p = e.path();
                if is_supported(&p) {
                    wanted.push(p);
                }
            }
            wanted.sort();
        } else {
            for name in &cfg.files {
                let p = root.join(name);
                // A configured name must not escape the root with `../`.
                let canonical = p.canonicalize().map_err(|e| {
                    QuarryError::new(ErrorCode::FileNotFound)
                        .param("file", name)
                        .detail(e)
                })?;
                if !canonical.starts_with(&root) {
                    return Err(QuarryError::new(ErrorCode::Forbidden)
                        .param("file", name)
                        .detail("file is outside the configured root"));
                }
                wanted.push(canonical);
            }
        }

        if wanted.is_empty() {
            return Err(QuarryError::new(ErrorCode::FileNotFound)
                .param("root", root.display())
                .detail(format!(
                    "no supported files found; looked for {}",
                    SUPPORTED.join(", ")
                )));
        }

        let paths = wanted.clone();
        // DuckDB's API is blocking; keep it off the async runtime's threads.
        let (conn, registered) = tokio::task::spawn_blocking(move || -> Result<_> {
            let conn = Connection::open_in_memory()
                .map_err(|e| QuarryError::new(ErrorCode::SourceUnreachable).detail(e))?;
            let mut registered = Vec::new();
            for path in paths {
                let view = view_name(&path);
                let reader = reader_for(&path).ok_or_else(|| {
                    QuarryError::new(ErrorCode::FileFormatUnsupported).param("file", path.display())
                })?;
                // The path is interpolated once, here, from a path we resolved
                // ourselves — never from model output.
                let sql = format!(
                    "CREATE OR REPLACE VIEW {} AS SELECT * FROM {}('{}')",
                    quote_ident(&view),
                    reader,
                    path.display().to_string().replace('\'', "''")
                );
                conn.execute_batch(&sql).map_err(|e| {
                    QuarryError::new(ErrorCode::FileFormatUnsupported)
                        .param("file", path.display())
                        .detail(e)
                })?;
                registered.push(Registered { view, path });
            }
            Ok((conn, registered))
        })
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))??;

        Ok(Self {
            source_id,
            conn: Arc::new(Mutex::new(conn)),
            registered,
            sensitive: vec![],
        })
    }

    pub fn with_sensitive_columns(mut self, columns: Vec<String>) -> Self {
        self.sensitive = columns.into_iter().map(|c| c.to_lowercase()).collect();
        self
    }

    fn is_sensitive(&self, column: &str) -> bool {
        let c = column.to_lowercase();
        self.sensitive.contains(&c)
    }

    /// Run SQL on the blocking pool, with a wall-clock guard.
    async fn query_blocking(
        &self,
        sql: String,
        timeout_ms: u64,
    ) -> Result<(Vec<Column>, Vec<Vec<Value>>)> {
        let conn = self.conn.clone();
        let work = tokio::task::spawn_blocking(move || -> Result<_> {
            // Blocking the thread is fine; it is a blocking-pool thread.
            let conn = conn.blocking_lock();
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| QuarryError::new(ErrorCode::QueryFailed).detail(e))?;
            let mut rows = stmt
                .query([])
                .map_err(|e| QuarryError::new(ErrorCode::QueryFailed).detail(e))?;

            let mut columns: Vec<Column> = Vec::new();
            let mut data: Vec<Vec<Value>> = Vec::new();
            let mut first = true;
            while let Some(row) = rows
                .next()
                .map_err(|e| QuarryError::new(ErrorCode::QueryFailed).detail(e))?
            {
                let stmt_ref = row.as_ref();
                if first {
                    columns = (0..stmt_ref.column_count())
                        .map(|i| {
                            let name = stmt_ref
                                .column_name(i)
                                .map(|s| s.to_string())
                                .unwrap_or_default();
                            Column::new(name, arrow_kind(&stmt_ref.column_type(i)))
                        })
                        .collect();
                    first = false;
                }
                let n = columns.len();
                let mut out = Vec::with_capacity(n);
                for i in 0..n {
                    out.push(to_value(row.get_ref(i).ok()));
                }
                data.push(out);
            }
            Ok((columns, data))
        });

        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms.max(1)), work).await
        {
            Ok(joined) => joined.map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?,
            // DuckDB keeps working on its thread; the mutex means the next
            // query waits for it rather than racing. Reporting a timeout is
            // still the right answer for the caller.
            Err(_) => Err(QuarryError::new(ErrorCode::SqlTimeout).param("timeout_ms", timeout_ms)),
        }
    }

    fn resolve_view(&self, name: &str) -> Result<&Registered> {
        let want = name
            .rsplit_once('.')
            .map_or(name, |(_, b)| b)
            .to_lowercase();
        self.registered
            .iter()
            .find(|r| r.view.to_lowercase() == want)
            .ok_or_else(|| {
                QuarryError::new(ErrorCode::SourceNotFound)
                    .param("table", name)
                    .detail(format!(
                        "no such table; available: {}",
                        self.registered
                            .iter()
                            .map(|r| r.view.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
            })
    }
}

#[async_trait]
impl Connector for FilesConnector {
    fn kind(&self) -> &'static str {
        "files"
    }

    fn source_id(&self) -> SourceId {
        self.source_id
    }

    fn dialect(&self) -> &'static str {
        // The model is told to write DuckDB SQL for this source, and the
        // sandbox parses it with the DuckDB dialect.
        "duckdb"
    }

    async fn health_check(&self) -> Result<()> {
        self.query_blocking("SELECT 1".into(), 5_000)
            .await
            .map(|_| ())
    }

    async fn list_tables(&self) -> Result<Vec<TableDescriptor>> {
        let mut out = Vec::with_capacity(self.registered.len());
        for r in &self.registered {
            let (_, rows) = self
                .query_blocking(
                    format!("DESCRIBE SELECT * FROM {}", quote_ident(&r.view)),
                    10_000,
                )
                .await?;
            let columns = rows
                .iter()
                .map(|row| {
                    let name = row
                        .first()
                        .map(Value::to_compare_string)
                        .unwrap_or_default();
                    let ty = row.get(1).map(Value::to_compare_string).unwrap_or_default();
                    ColumnDescriptor {
                        sensitive: self.is_sensitive(&name),
                        nullable: true,
                        primary_key: false,
                        references: None,
                        description: None,
                        name,
                        data_type: ty,
                    }
                })
                .collect();

            let (_, count) = self
                .query_blocking(
                    format!("SELECT count(*) FROM {}", quote_ident(&r.view)),
                    10_000,
                )
                .await?;
            let approx_rows = count
                .first()
                .and_then(|r| r.first())
                .and_then(|v| v.to_compare_string().parse::<i64>().ok());

            out.push(TableDescriptor {
                schema: String::new(),
                name: r.view.clone(),
                description: Some(format!(
                    "from file {}",
                    r.path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default()
                )),
                columns,
                approx_rows,
            });
        }
        Ok(out)
    }

    async fn describe_table(&self, qualified_name: &str) -> Result<TableDescriptor> {
        let view = self.resolve_view(qualified_name)?.view.clone();
        self.list_tables()
            .await?
            .into_iter()
            .find(|t| t.name == view)
            .ok_or_else(|| {
                QuarryError::new(ErrorCode::SourceNotFound).param("table", qualified_name)
            })
    }

    async fn sample_rows(&self, qualified_name: &str, limit: usize) -> Result<QueryResult> {
        let view = self.resolve_view(qualified_name)?.view.clone();
        let sql = format!(
            "SELECT * FROM {} LIMIT {}",
            quote_ident(&view),
            limit.min(100)
        );
        self.run_query(&sql, limit.min(100), 10_000).await
    }

    async fn run_query(&self, sql: &str, row_limit: usize, timeout_ms: u64) -> Result<QueryResult> {
        let started = Instant::now();
        let (columns, rows) = self.query_blocking(sql.to_string(), timeout_ms).await?;
        let mut result = QueryResult {
            columns,
            rows,
            truncated: false,
            elapsed_ms: started.elapsed().as_millis() as u64,
            sql: Some(sql.to_string()),
        };
        convert::truncate_rows(&mut result, row_limit);
        convert::mask_sensitive(&mut result, |c| self.is_sensitive(c));
        Ok(result)
    }
}

/// DuckDB reports result types as Arrow `DataType`s, whose names differ from
/// SQL type names (`Utf8`, not `varchar`). Map those, then fall back to the
/// shared SQL-name mapping for anything else.
fn arrow_kind(ty: &duckdb::arrow::datatypes::DataType) -> ColumnKind {
    use duckdb::arrow::datatypes::DataType as D;
    match ty {
        D::Boolean => ColumnKind::Boolean,
        D::Int8 | D::Int16 | D::Int32 | D::Int64 | D::UInt8 | D::UInt16 | D::UInt32 | D::UInt64 => {
            ColumnKind::Integer
        }
        D::Float16 | D::Float32 | D::Float64 => ColumnKind::Float,
        // Exact by construction: stringified on the way out, never via f64.
        D::Decimal32(..) | D::Decimal64(..) | D::Decimal128(..) | D::Decimal256(..) => {
            ColumnKind::Decimal
        }
        D::Date32 | D::Date64 => ColumnKind::Date,
        D::Timestamp(..) | D::Time32(..) | D::Time64(..) | D::Duration(..) | D::Interval(..) => {
            ColumnKind::Timestamp
        }
        D::Utf8
        | D::LargeUtf8
        | D::Utf8View
        | D::Binary
        | D::LargeBinary
        | D::BinaryView
        | D::FixedSizeBinary(_) => ColumnKind::Text,
        D::List(..)
        | D::LargeList(..)
        | D::FixedSizeList(..)
        | D::ListView(..)
        | D::LargeListView(..)
        | D::Struct(_)
        | D::Map(..)
        | D::Union(..) => ColumnKind::Json,
        D::Dictionary(_, value) => arrow_kind(value),
        other => kind_of(&format!("{other:?}")),
    }
}

fn is_supported(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| SUPPORTED.contains(&e.to_lowercase().as_str()))
            .unwrap_or(false)
}

/// DuckDB reader function for a path's extension.
fn reader_for(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())?
        .to_lowercase()
        .as_str()
    {
        "csv" | "tsv" | "txt" => Some("read_csv_auto"),
        "parquet" => Some("read_parquet"),
        "json" | "ndjson" | "jsonl" => Some("read_json_auto"),
        _ => None,
    }
}

/// `sales-2026 Q1.csv` becomes `sales_2026_q1`: a name the model can write
/// without quoting, which it reliably fails to do otherwise.
fn view_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut out: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let out = out.trim_matches('_').to_string();
    // An identifier cannot start with a digit.
    if out.is_empty() {
        "data".to_string()
    } else if out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("t_{out}")
    } else {
        out
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn to_value(v: Option<ValueRef<'_>>) -> Value {
    use duckdb::types::ValueRef as V;
    match v {
        None | Some(V::Null) => Value::Null,
        Some(V::Boolean(b)) => Value::Bool(b),
        Some(V::TinyInt(i)) => Value::Int(i as i64),
        Some(V::SmallInt(i)) => Value::Int(i as i64),
        Some(V::Int(i)) => Value::Int(i as i64),
        Some(V::BigInt(i)) => Value::Int(i),
        Some(V::UTinyInt(i)) => Value::Int(i as i64),
        Some(V::USmallInt(i)) => Value::Int(i as i64),
        Some(V::UInt(i)) => Value::Int(i as i64),
        Some(V::UBigInt(i)) => Value::Int(i as i64),
        Some(V::Float(f)) => Value::Float(f as f64),
        Some(V::Double(f)) => Value::Float(f),
        Some(V::Text(b)) => Value::Text(String::from_utf8_lossy(b).into_owned()),
        Some(V::Blob(b)) => Value::Text(format!("<{} bytes>", b.len())),
        Some(V::HugeInt(i)) => Value::Text(i.to_string()),
        // Exact, not routed through f64.
        Some(V::Decimal(d)) => Value::Text(d.to_string()),
        // Dates and timestamps have to come out as dates the model can read.
        // The Debug form is `Timestamp(Microsecond, 1735689600000000)`, which
        // tells a model nothing and makes it reason about epoch arithmetic
        // instead of about the question.
        Some(V::Date32(days)) => match chrono::DateTime::from_timestamp(days as i64 * 86_400, 0) {
            Some(dt) => Value::Text(dt.date_naive().to_string()),
            None => Value::Text(format!("{days} days after 1970-01-01")),
        },
        Some(V::Timestamp(unit, v)) => Value::Text(format_timestamp(unit, v)),
        Some(V::Time64(unit, v)) => Value::Text(format_time(unit, v)),
        // Lists, structs and maps: JSON-ish text is the best we can do, and
        // it at least reads as data.
        Some(other) => Value::Text(format!("{other:?}")),
    }
}

/// Nanoseconds per unit, so one conversion covers every width DuckDB uses.
fn nanos_per(unit: duckdb::types::TimeUnit) -> i64 {
    use duckdb::types::TimeUnit as U;
    match unit {
        U::Second => 1_000_000_000,
        U::Millisecond => 1_000_000,
        U::Microsecond => 1_000,
        U::Nanosecond => 1,
    }
}

fn format_timestamp(unit: duckdb::types::TimeUnit, v: i64) -> String {
    let nanos = v.saturating_mul(nanos_per(unit));
    let secs = nanos.div_euclid(1_000_000_000);
    let sub = nanos.rem_euclid(1_000_000_000) as u32;
    match chrono::DateTime::from_timestamp(secs, sub) {
        // Space-separated, not RFC 3339: this is what a SQL user expects to
        // see and what the model will write back in a WHERE clause.
        Some(dt) => dt.naive_utc().format("%Y-%m-%d %H:%M:%S").to_string(),
        None => v.to_string(),
    }
}

fn format_time(unit: duckdb::types::TimeUnit, v: i64) -> String {
    let total_nanos = v.saturating_mul(nanos_per(unit));
    let secs = total_nanos.div_euclid(1_000_000_000);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timestamp_reaches_the_model_as_a_date_not_as_epoch_arithmetic() {
        use duckdb::types::TimeUnit as U;
        // 2025-01-01 00:00:00 UTC.
        assert_eq!(
            format_timestamp(U::Microsecond, 1_735_689_600_000_000),
            "2025-01-01 00:00:00"
        );
        assert_eq!(
            format_timestamp(U::Second, 1_735_689_600),
            "2025-01-01 00:00:00"
        );
        assert_eq!(
            format_timestamp(U::Millisecond, 1_735_689_600_000),
            "2025-01-01 00:00:00"
        );
        assert_eq!(format_time(U::Microsecond, 45_000_000_000), "12:30:00");
    }

    #[test]
    fn file_names_become_identifiers_a_model_can_write_unquoted() {
        assert_eq!(
            view_name(Path::new("/d/sales-2026 Q1.csv")),
            "sales_2026_q1"
        );
        assert_eq!(view_name(Path::new("/d/orders.parquet")), "orders");
        assert_eq!(view_name(Path::new("/d/Don Hang.csv")), "don_hang");
        // Identifiers cannot start with a digit.
        assert_eq!(view_name(Path::new("/d/2026-report.csv")), "t_2026_report");
    }

    #[test]
    fn each_extension_maps_to_its_reader() {
        assert_eq!(reader_for(Path::new("a.csv")), Some("read_csv_auto"));
        assert_eq!(reader_for(Path::new("a.TSV")), Some("read_csv_auto"));
        assert_eq!(reader_for(Path::new("a.parquet")), Some("read_parquet"));
        assert_eq!(reader_for(Path::new("a.jsonl")), Some("read_json_auto"));
        assert_eq!(reader_for(Path::new("a.xlsx")), None);
    }

    #[test]
    fn identifier_quoting_escapes_embedded_quotes() {
        assert_eq!(quote_ident("orders"), "\"orders\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }
}
