//! Opening a configured source, and holding the open ones.
//!
//! `SourceConfig` is what `sources.config_encrypted` decrypts to. The tagged
//! representation means adding a connector kind is one variant plus one match
//! arm, and an unknown kind in the database is a clear error rather than a
//! panic.

use std::collections::HashMap;
use std::sync::Arc;

use quarry_core::{Connector, ErrorCode, QuarryError, Result, SourceId};
use tokio::sync::RwLock;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceConfig {
    Postgres(crate::postgres::PostgresConfig),
    #[cfg(feature = "files")]
    Files(crate::files::FilesConfig),
    #[cfg(feature = "files")]
    Sheets(crate::sheets::SheetsConfig),
    Rest(crate::rest::RestConfig),
}

impl SourceConfig {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Postgres(_) => "postgres",
            #[cfg(feature = "files")]
            Self::Files(_) => "files",
            #[cfg(feature = "files")]
            Self::Sheets(_) => "sheets",
            Self::Rest(_) => "rest",
        }
    }

    /// Open a connector for this config.
    ///
    /// `sensitive_columns` comes from `schema_entries` and is pushed into the
    /// connector so masking happens at the lowest possible layer.
    pub async fn open(
        &self,
        source_id: SourceId,
        sensitive_columns: Vec<String>,
    ) -> Result<Arc<dyn Connector>> {
        Ok(match self {
            Self::Postgres(cfg) => Arc::new(
                crate::postgres::PostgresConnector::connect(source_id, cfg)
                    .await?
                    .with_sensitive_columns(sensitive_columns),
            ),
            #[cfg(feature = "files")]
            Self::Files(cfg) => Arc::new(
                crate::files::FilesConnector::open(source_id, cfg)
                    .await?
                    .with_sensitive_columns(sensitive_columns),
            ),
            #[cfg(feature = "files")]
            Self::Sheets(cfg) => {
                Arc::new(crate::sheets::SheetsConnector::open(source_id, cfg.clone()).await?)
            }
            Self::Rest(cfg) => Arc::new(
                crate::rest::RestConnector::new(source_id, cfg.clone())?
                    .with_sensitive_columns(sensitive_columns),
            ),
        })
    }
}

/// Open connectors, keyed by source. Connecting is expensive — a Postgres pool,
/// a DuckDB instance with views built over files — so the API keeps one of
/// these for the process lifetime rather than reconnecting per question.
#[derive(Debug, Default)]
pub struct ConnectorRegistry {
    open: RwLock<HashMap<SourceId, Arc<dyn Connector>>>,
}

impl ConnectorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get(&self, id: SourceId) -> Result<Arc<dyn Connector>> {
        self.open
            .read()
            .await
            .get(&id)
            .cloned()
            .ok_or_else(|| QuarryError::new(ErrorCode::SourceNotFound).param("source_id", id))
    }

    /// Open and register. Replacing an existing entry drops the old connector,
    /// which is how "edit a source" takes effect without a restart.
    pub async fn open(
        &self,
        id: SourceId,
        config: &SourceConfig,
        sensitive_columns: Vec<String>,
    ) -> Result<Arc<dyn Connector>> {
        let connector = config.open(id, sensitive_columns).await?;
        self.open.write().await.insert(id, connector.clone());
        Ok(connector)
    }

    pub async fn remove(&self, id: SourceId) {
        self.open.write().await.remove(&id);
    }

    pub async fn ids(&self) -> Vec<SourceId> {
        self.open.read().await.keys().copied().collect()
    }

    pub async fn len(&self) -> usize {
        self.open.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tagged_shape_is_what_the_sources_table_stores() {
        let json = serde_json::json!({
            "kind": "postgres",
            "url": "postgres://u:p@localhost:5432/shop",
            "schemas": ["public", "sales"]
        });
        let cfg: SourceConfig = serde_json::from_value(json).expect("postgres config");
        assert_eq!(cfg.kind(), "postgres");
        let SourceConfig::Postgres(pg) = &cfg else {
            panic!("wrong variant")
        };
        assert_eq!(pg.schemas, vec!["public", "sales"]);
    }

    #[test]
    fn an_unknown_kind_is_a_clear_error() {
        let json = serde_json::json!({"kind": "snowflake", "account": "x"});
        let err = serde_json::from_value::<SourceConfig>(json).unwrap_err();
        assert!(err.to_string().contains("snowflake"), "got {err}");
    }

    #[tokio::test]
    async fn asking_for_an_unopened_source_is_source_not_found() {
        let reg = ConnectorRegistry::new();
        let err = reg.get(SourceId::new()).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceNotFound);
        assert!(reg.is_empty().await);
    }
}
