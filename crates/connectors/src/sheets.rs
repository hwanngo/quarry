//! Google Sheets.
//!
//! Each tab is fetched as CSV and handed to the files connector, so a Sheet
//! gets full SQL — JOINs against other tabs included — instead of a
//! second, weaker query path. Refreshing is re-fetching and rebuilding the
//! DuckDB views.
//!
//! Auth: a published-to-web Sheet needs none; a private one needs an API key
//! in the environment. Service-account JWT signing is deliberately left out —
//! it is a lot of surface for an on-prem deployment whose usual answer is
//! "publish the tab read-only".

use std::path::PathBuf;

use async_trait::async_trait;
use quarry_core::{
    Connector, ErrorCode, QuarryError, QueryResult, Result, SourceId, TableDescriptor,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SheetsConfig {
    /// The long id from the Sheet's URL.
    pub spreadsheet_id: String,
    /// Tabs to expose, by name. Each becomes one SQL table.
    pub tabs: Vec<String>,
    /// Environment variable holding a Google API key, for a Sheet that is not
    /// published to the web.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

#[derive(Debug)]
pub struct SheetsConnector {
    source_id: SourceId,
    config: SheetsConfig,
    /// Kept alive: dropping it deletes the downloaded CSVs out from under
    /// DuckDB's views.
    _dir: tempfile::TempDir,
    #[cfg(feature = "files")]
    inner: crate::files::FilesConnector,
}

impl SheetsConnector {
    pub async fn open(source_id: SourceId, cfg: SheetsConfig) -> Result<Self> {
        if cfg.tabs.is_empty() {
            return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .detail("a sheets source must name at least one tab"));
        }
        let dir =
            tempfile::tempdir().map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        let api_key = cfg
            .api_key_env
            .as_deref()
            .and_then(|k| std::env::var(k).ok());

        for tab in &cfg.tabs {
            let csv = fetch_tab_csv(&http, &cfg.spreadsheet_id, tab, api_key.as_deref()).await?;
            // The file name becomes the SQL table name, so normalise it the
            // same way the files connector does.
            let path: PathBuf = dir.path().join(format!("{}.csv", slug(tab)));
            tokio::fs::write(&path, csv)
                .await
                .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        }

        #[cfg(feature = "files")]
        let inner = crate::files::FilesConnector::open(
            source_id,
            &crate::files::FilesConfig {
                root: dir.path().to_path_buf(),
                files: vec![],
            },
        )
        .await?;

        Ok(Self {
            source_id,
            config: cfg,
            _dir: dir,
            #[cfg(feature = "files")]
            inner,
        })
    }

    pub fn config(&self) -> &SheetsConfig {
        &self.config
    }
}

/// Fetch one tab as CSV.
///
/// `gviz/tq?tqx=out:csv` works for a published Sheet and respects the tab
/// name; the Sheets v4 API path is used when a key is configured.
async fn fetch_tab_csv(
    http: &reqwest::Client,
    spreadsheet_id: &str,
    tab: &str,
    api_key: Option<&str>,
) -> Result<String> {
    let url = match api_key {
        Some(_) => format!(
            "https://sheets.googleapis.com/v4/spreadsheets/{}/values/{}",
            urlencoding::encode(spreadsheet_id),
            urlencoding::encode(tab)
        ),
        None => format!(
            "https://docs.google.com/spreadsheets/d/{}/gviz/tq?tqx=out:csv&sheet={}",
            urlencoding::encode(spreadsheet_id),
            urlencoding::encode(tab)
        ),
    };

    let mut rb = http.get(&url);
    if let Some(k) = api_key {
        rb = rb.query(&[("key", k)]);
    }
    let resp = rb.send().await.map_err(|e| {
        QuarryError::new(ErrorCode::SourceUnreachable)
            .param("tab", tab)
            .detail(e)
    })?;

    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    if status == 401 || status == 403 {
        return Err(QuarryError::new(ErrorCode::SourceAuthFailed)
            .param("tab", tab)
            .detail("the Sheet is not public and no usable API key was supplied"));
    }
    if !(200..300).contains(&status) {
        return Err(QuarryError::new(ErrorCode::SourceUnreachable)
            .param("tab", tab)
            .param("status", status)
            .detail(body.chars().take(300).collect::<String>()));
    }

    match api_key {
        // The v4 API answers JSON `{values: [[...]]}`; convert to CSV so both
        // paths feed the same loader.
        Some(_) => values_json_to_csv(&body, tab),
        None => Ok(body),
    }
}

fn values_json_to_csv(body: &str, tab: &str) -> Result<String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| {
        QuarryError::new(ErrorCode::ProviderBadResponse)
            .param("tab", tab)
            .detail(e)
    })?;
    let rows = v["values"].as_array().ok_or_else(|| {
        QuarryError::new(ErrorCode::ProviderBadResponse)
            .param("tab", tab)
            .detail("reply has no `values`")
    })?;
    let mut out = String::new();
    for row in rows {
        let cells: Vec<String> = row
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| {
                        let s = match c {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        if s.contains([',', '"', '\n']) {
                            format!("\"{}\"", s.replace('"', "\"\""))
                        } else {
                            s
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.push_str(&cells.join(","));
        out.push('\n');
    }
    Ok(out)
}

/// Tab name to a file-safe, SQL-safe stem.
fn slug(tab: &str) -> String {
    let mut s: String = tab
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let s = s.trim_matches('_').to_string();
    if s.is_empty() { "sheet".into() } else { s }
}

#[cfg(feature = "files")]
#[async_trait]
impl Connector for SheetsConnector {
    fn kind(&self) -> &'static str {
        "sheets"
    }

    fn source_id(&self) -> SourceId {
        self.source_id
    }

    fn dialect(&self) -> &'static str {
        "duckdb"
    }

    async fn health_check(&self) -> Result<()> {
        self.inner.health_check().await
    }

    async fn list_tables(&self) -> Result<Vec<TableDescriptor>> {
        let mut tables = self.inner.list_tables().await?;
        for t in &mut tables {
            t.description = Some(format!(
                "Google Sheets tab in {}",
                self.config.spreadsheet_id
            ));
        }
        Ok(tables)
    }

    async fn describe_table(&self, qualified_name: &str) -> Result<TableDescriptor> {
        self.inner.describe_table(qualified_name).await
    }

    async fn sample_rows(&self, qualified_name: &str, limit: usize) -> Result<QueryResult> {
        self.inner.sample_rows(qualified_name, limit).await
    }

    async fn run_query(&self, sql: &str, row_limit: usize, timeout_ms: u64) -> Result<QueryResult> {
        self.inner.run_query(sql, row_limit, timeout_ms).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_names_become_safe_table_names() {
        assert_eq!(slug("Đơn hàng 2026"), "n_h_ng_2026");
        assert_eq!(slug("Sheet 1"), "sheet_1");
        assert_eq!(slug("   "), "sheet");
    }

    #[test]
    fn the_v4_json_shape_is_converted_to_csv() {
        let body = r#"{"values": [["city","n"],["Ha Noi, VN","2"],["Hue","1"]]}"#;
        let csv = values_json_to_csv(body, "t").unwrap();
        assert_eq!(csv, "city,n\n\"Ha Noi, VN\",2\nHue,1\n");
    }

    #[test]
    fn a_reply_without_values_is_an_error_not_an_empty_table() {
        // An empty table would read as "the Sheet has no rows", which is a
        // different and wrong answer.
        assert!(values_json_to_csv(r#"{"error":{"code":403}}"#, "t").is_err());
    }
}
