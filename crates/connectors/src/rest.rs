//! REST connector.
//!
//! A configured endpoint becomes one read-only "table": Quarry fetches it,
//! walks to a JSON path, and flattens the array it finds into rows. It reports
//! `supports_sql() == false`, so the agent is told to fetch and reason rather
//! than to write SQL it cannot run — a connector that accepted SQL and then
//! failed would waste a step and a repair attempt on every question.
//!
//! Endpoints are fixed in config. The model picks which one to read; it never
//! supplies a URL, so this cannot be turned into a request forgery primitive.

use std::collections::BTreeMap;
use std::time::Instant;

use async_trait::async_trait;
use quarry_core::result::{Column, ColumnKind, Value};
use quarry_core::{
    ColumnDescriptor, Connector, ErrorCode, QuarryError, QueryResult, Result, SourceId,
    TableDescriptor,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RestEndpoint {
    /// SQL-ish table name the model refers to.
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Dotted path to the array of records, e.g. `data.items`. Empty means the
    /// body is itself the array.
    #[serde(default)]
    pub records_path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Environment variable holding a bearer token.
    #[serde(default)]
    pub bearer_env: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RestConfig {
    pub endpoints: Vec<RestEndpoint>,
    #[serde(default = "d_timeout")]
    pub timeout_s: u64,
}

fn d_timeout() -> u64 {
    30
}

#[derive(Debug)]
pub struct RestConnector {
    source_id: SourceId,
    config: RestConfig,
    http: reqwest::Client,
    sensitive: Vec<String>,
}

impl RestConnector {
    pub fn new(source_id: SourceId, config: RestConfig) -> Result<Self> {
        if config.endpoints.is_empty() {
            return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .detail("a rest source must configure at least one endpoint"));
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_s))
            .build()
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        Ok(Self {
            source_id,
            config,
            http,
            sensitive: vec![],
        })
    }

    pub fn with_sensitive_columns(mut self, columns: Vec<String>) -> Self {
        self.sensitive = columns.into_iter().map(|c| c.to_lowercase()).collect();
        self
    }

    fn endpoint(&self, name: &str) -> Result<&RestEndpoint> {
        let want = name
            .rsplit_once('.')
            .map_or(name, |(_, b)| b)
            .to_lowercase();
        self.config
            .endpoints
            .iter()
            .find(|e| e.name.to_lowercase() == want)
            .ok_or_else(|| {
                QuarryError::new(ErrorCode::SourceNotFound)
                    .param("endpoint", name)
                    .detail(format!(
                        "no such endpoint; available: {}",
                        self.config
                            .endpoints
                            .iter()
                            .map(|e| e.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
            })
    }

    async fn fetch(&self, ep: &RestEndpoint) -> Result<Vec<serde_json::Value>> {
        let mut rb = self.http.get(&ep.url);
        for (k, v) in &ep.headers {
            rb = rb.header(k, v);
        }
        if let Some(env) = &ep.bearer_env {
            let token = std::env::var(env).map_err(|_| {
                QuarryError::new(ErrorCode::SourceAuthFailed)
                    .param("env", env)
                    .detail("bearer token environment variable is not set")
            })?;
            rb = rb.bearer_auth(token);
        }

        let resp = rb.send().await.map_err(|e| {
            QuarryError::new(ErrorCode::SourceUnreachable)
                .param("endpoint", &ep.name)
                .detail(e)
        })?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        if status == 401 || status == 403 {
            return Err(QuarryError::new(ErrorCode::SourceAuthFailed)
                .param("endpoint", &ep.name)
                .param("status", status));
        }
        if !(200..300).contains(&status) {
            return Err(QuarryError::new(ErrorCode::SourceUnreachable)
                .param("endpoint", &ep.name)
                .param("status", status)
                .detail(body.chars().take(300).collect::<String>()));
        }

        let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| {
            QuarryError::new(ErrorCode::ProviderBadResponse)
                .param("endpoint", &ep.name)
                .detail(e)
        })?;
        Ok(records_at(&json, &ep.records_path))
    }
}

/// Walk a dotted path, then return the array found there. A single object is
/// treated as a one-row table, which is what an API returning a summary gives.
fn records_at(json: &serde_json::Value, path: &str) -> Vec<serde_json::Value> {
    let mut cursor = json;
    for part in path.split('.').filter(|p| !p.is_empty()) {
        match cursor.get(part) {
            Some(next) => cursor = next,
            None => return vec![],
        }
    }
    match cursor {
        serde_json::Value::Array(a) => a.clone(),
        serde_json::Value::Null => vec![],
        other => vec![other.clone()],
    }
}

/// Flatten records to a table. The column set is the union of the keys across
/// records, in first-seen order, because APIs omit null fields and a
/// first-record-only column list would silently drop data.
fn records_to_result(records: &[serde_json::Value], elapsed_ms: u64) -> QueryResult {
    let mut names: Vec<String> = Vec::new();
    for r in records {
        if let Some(obj) = r.as_object() {
            for k in obj.keys() {
                if !names.iter().any(|n| n == k) {
                    names.push(k.clone());
                }
            }
        }
    }
    // A list of scalars (`["a","b"]`) has no keys; give it one column.
    if names.is_empty() && !records.is_empty() {
        names.push("value".to_string());
    }

    let columns: Vec<Column> = names
        .iter()
        .map(|n| {
            let kind = records
                .iter()
                .filter_map(|r| r.get(n.as_str()))
                .find(|v| !v.is_null())
                .map(json_kind)
                .unwrap_or(ColumnKind::Unknown);
            Column::new(n.clone(), kind)
        })
        .collect();

    let rows = records
        .iter()
        .map(|r| {
            names
                .iter()
                .map(|n| match r.as_object() {
                    Some(obj) => to_value(obj.get(n.as_str())),
                    None if n == "value" => to_value(Some(r)),
                    None => Value::Null,
                })
                .collect()
        })
        .collect();

    QueryResult {
        columns,
        rows,
        truncated: false,
        elapsed_ms,
        sql: None,
    }
}

fn json_kind(v: &serde_json::Value) -> ColumnKind {
    match v {
        serde_json::Value::Bool(_) => ColumnKind::Boolean,
        serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => ColumnKind::Integer,
        serde_json::Value::Number(_) => ColumnKind::Float,
        serde_json::Value::String(_) => ColumnKind::Text,
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => ColumnKind::Json,
        serde_json::Value::Null => ColumnKind::Unknown,
    }
}

fn to_value(v: Option<&serde_json::Value>) -> Value {
    match v {
        None | Some(serde_json::Value::Null) => Value::Null,
        Some(serde_json::Value::Bool(b)) => Value::Bool(*b),
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .map(Value::Int)
            .or_else(|| n.as_f64().map(Value::Float))
            .unwrap_or(Value::Null),
        Some(serde_json::Value::String(s)) => Value::Text(s.clone()),
        Some(other) => Value::Json(other.clone()),
    }
}

#[async_trait]
impl Connector for RestConnector {
    fn kind(&self) -> &'static str {
        "rest"
    }

    fn source_id(&self) -> SourceId {
        self.source_id
    }

    fn supports_sql(&self) -> bool {
        // Telling the truth here is what stops the agent wasting a step
        // writing SQL this source cannot run.
        false
    }

    async fn health_check(&self) -> Result<()> {
        let ep = &self.config.endpoints[0];
        self.fetch(ep).await.map(|_| ())
    }

    async fn list_tables(&self) -> Result<Vec<TableDescriptor>> {
        let mut out = Vec::with_capacity(self.config.endpoints.len());
        for ep in &self.config.endpoints {
            // One sample fetch, so the model sees real column names rather
            // than a bare endpoint name it has to guess the shape of.
            let columns = match self.fetch(ep).await {
                Ok(records) => records_to_result(&records, 0)
                    .columns
                    .into_iter()
                    .map(|c| ColumnDescriptor {
                        sensitive: self.sensitive.contains(&c.name.to_lowercase()),
                        data_type: format!("{:?}", c.kind).to_lowercase(),
                        name: c.name,
                        nullable: true,
                        primary_key: false,
                        references: None,
                        description: None,
                    })
                    .collect(),
                // An endpoint that is down must not hide the others.
                Err(e) => {
                    tracing::warn!(endpoint = %ep.name, error = %e, "could not sample endpoint");
                    vec![]
                }
            };
            out.push(TableDescriptor {
                schema: String::new(),
                name: ep.name.clone(),
                description: ep
                    .description
                    .clone()
                    .or_else(|| Some(format!("REST endpoint {}", ep.url))),
                columns,
                approx_rows: None,
            });
        }
        Ok(out)
    }

    async fn describe_table(&self, qualified_name: &str) -> Result<TableDescriptor> {
        let ep = self.endpoint(qualified_name)?.clone();
        let records = self.fetch(&ep).await?;
        Ok(TableDescriptor {
            schema: String::new(),
            name: ep.name.clone(),
            description: ep.description.clone(),
            approx_rows: Some(records.len() as i64),
            columns: records_to_result(&records, 0)
                .columns
                .into_iter()
                .map(|c| ColumnDescriptor {
                    sensitive: self.sensitive.contains(&c.name.to_lowercase()),
                    data_type: format!("{:?}", c.kind).to_lowercase(),
                    name: c.name,
                    nullable: true,
                    primary_key: false,
                    references: None,
                    description: None,
                })
                .collect(),
        })
    }

    async fn sample_rows(&self, qualified_name: &str, limit: usize) -> Result<QueryResult> {
        let started = Instant::now();
        let ep = self.endpoint(qualified_name)?.clone();
        let records = self.fetch(&ep).await?;
        let mut result = records_to_result(&records, started.elapsed().as_millis() as u64);
        crate::convert::truncate_rows(&mut result, limit);
        crate::convert::mask_sensitive(&mut result, |c| self.sensitive.contains(&c.to_lowercase()));
        Ok(result)
    }

    async fn run_query(
        &self,
        _sql: &str,
        _row_limit: usize,
        _timeout_ms: u64,
    ) -> Result<QueryResult> {
        Err(QuarryError::new(ErrorCode::QueryFailed).detail(
            "this source is a REST API and does not run SQL; \
             use sample_rows on one of its endpoints instead",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_dotted_path_finds_the_record_array() {
        let body = json!({"data": {"items": [{"a": 1}, {"a": 2}]}});
        assert_eq!(records_at(&body, "data.items").len(), 2);
        assert_eq!(records_at(&body, "data.missing").len(), 0);
    }

    #[test]
    fn an_empty_path_means_the_body_is_the_array() {
        let body = json!([{"a": 1}]);
        assert_eq!(records_at(&body, "").len(), 1);
    }

    #[test]
    fn a_single_object_is_a_one_row_table() {
        let body = json!({"total": 42});
        let r = records_to_result(&records_at(&body, ""), 0);
        assert_eq!(r.row_count(), 1);
        assert_eq!(r.columns[0].name, "total");
    }

    #[test]
    fn the_column_set_is_the_union_across_records() {
        // APIs omit null fields; taking columns from the first record only
        // would drop `discount` entirely.
        let records = records_at(
            &json!([{"id": 1, "total": 10}, {"id": 2, "total": 20, "discount": 5}]),
            "",
        );
        let r = records_to_result(&records, 0);
        let names: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["id", "total", "discount"]);
        assert!(r.rows[0][2].is_null(), "the missing field reads as NULL");
        assert_eq!(r.rows[1][2], Value::Int(5));
    }

    #[test]
    fn column_kinds_skip_nulls_when_guessing() {
        let records = records_at(&json!([{"n": null}, {"n": 3}]), "");
        let r = records_to_result(&records, 0);
        assert_eq!(r.columns[0].kind, ColumnKind::Integer);
    }

    #[test]
    fn a_list_of_scalars_becomes_one_column() {
        let r = records_to_result(&records_at(&json!(["a", "b"]), ""), 0);
        assert_eq!(r.columns.len(), 1);
        assert_eq!(r.columns[0].name, "value");
        assert_eq!(r.rows[1][0], Value::Text("b".into()));
    }

    #[test]
    fn a_rest_source_says_it_cannot_run_sql() {
        let c = RestConnector::new(
            SourceId::new(),
            RestConfig {
                endpoints: vec![RestEndpoint {
                    name: "orders".into(),
                    url: "http://localhost/orders".into(),
                    description: None,
                    records_path: String::new(),
                    headers: BTreeMap::new(),
                    bearer_env: None,
                }],
                timeout_s: 5,
            },
        )
        .unwrap();
        assert!(
            !c.supports_sql(),
            "the agent must not be told to write SQL for this"
        );
    }

    #[test]
    fn a_source_with_no_endpoints_is_rejected_at_construction() {
        let err = RestConnector::new(
            SourceId::new(),
            RestConfig {
                endpoints: vec![],
                timeout_s: 5,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
    }
}
