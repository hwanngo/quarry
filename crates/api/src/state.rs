//! What every handler shares.
//!
//! Open connectors live here for the life of the process: opening a Postgres
//! pool or a DuckDB database per request would dominate the latency of a
//! question and exhaust the server's file descriptors under any load.

use std::sync::Arc;

use quarry_connectors::ConnectorRegistry;
use quarry_core::{Config, ErrorCode, QuarryError, Result};
use quarry_llm::Gateway;
use serde::Deserialize;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::auth::TokenSigner;

/// Server settings that are not model settings.
#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "d_bind")]
    pub bind: String,
    /// Where Quarry's own tables live.
    pub database_url: String,
    /// Signing key for session tokens. From the environment, never a file.
    pub jwt_secret: String,
    #[serde(default = "d_ttl")]
    pub token_ttl_hours: i64,
    /// Key for encrypting stored source credentials, base64, 32 bytes.
    pub encryption_key: String,
    #[serde(default)]
    pub allow_registration: bool,
}

fn d_bind() -> String {
    "0.0.0.0:8080".into()
}
fn d_ttl() -> i64 {
    24
}

impl ServerConfig {
    /// Read from the environment. Secrets are never read from `config.yaml`,
    /// so a committed config file cannot contain one.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// The reading itself, with the environment passed in, so it can be
    /// tested without mutating the process's real environment — which is
    /// shared by every test in the binary.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let required = |key: &str| -> Result<String> {
            get(key).filter(|v| !v.trim().is_empty()).ok_or_else(|| {
                QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("env", key)
                    .detail("this environment variable is required")
            })
        };
        Ok(Self {
            bind: get("QUARRY_BIND").unwrap_or_else(d_bind),
            database_url: required("DATABASE_URL")?,
            jwt_secret: required("QUARRY_JWT_SECRET")?,
            token_ttl_hours: get("QUARRY_TOKEN_TTL_HOURS")
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(d_ttl),
            encryption_key: required("QUARRY_ENCRYPTION_KEY")?,
            // Opt-in, because an open registration endpoint on a self-hosted
            // box is a way in.
            allow_registration: get("QUARRY_ALLOW_REGISTRATION")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        })
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub config: Arc<Config>,
    pub gateway: Arc<Gateway>,
    pub connectors: Arc<ConnectorRegistry>,
    pub tokens: TokenSigner,
    pub encryption_key: Arc<[u8; 32]>,
    pub allow_registration: bool,
    /// Runs in flight, so a cancel request can reach one.
    pub running: Arc<crate::routes::runs::RunRegistry>,
    /// Requests per minute, per user.
    pub limiter: crate::ratelimit::Limiter,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("allow_registration", &self.allow_registration)
            .finish_non_exhaustive()
    }
}

impl AppState {
    pub async fn new(server: ServerConfig, config: Arc<Config>) -> Result<Self> {
        let db = PgPoolOptions::new()
            .max_connections(16)
            .connect(&server.database_url)
            .await
            .map_err(|e| {
                QuarryError::new(ErrorCode::SourceUnreachable)
                    .param("target", "quarry database")
                    .detail(e)
            })?;

        let limiter = crate::ratelimit::Limiter::new(config.server.rate_limit_rpm);
        let gateway = Arc::new(Gateway::new(config.clone())?);
        let tokens = TokenSigner::new(server.jwt_secret.as_bytes(), server.token_ttl_hours)?;
        let encryption_key = Arc::new(decode_key(&server.encryption_key)?);

        Ok(Self {
            db,
            config,
            gateway,
            connectors: Arc::new(ConnectorRegistry::new()),
            tokens,
            encryption_key,
            allow_registration: server.allow_registration,
            running: Arc::new(crate::routes::runs::RunRegistry::default()),
            limiter,
        })
    }
}

/// Decode the 32-byte AES key. Wrong length is a startup failure, not a
/// runtime one: a half-length key would silently weaken every stored
/// credential.
fn decode_key(encoded: &str) -> Result<[u8; 32]> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|e| {
            QuarryError::new(ErrorCode::ConfigInvalid)
                .param("env", "QUARRY_ENCRYPTION_KEY")
                .detail(e)
        })?;
    bytes.try_into().map_err(|v: Vec<u8>| {
        QuarryError::new(ErrorCode::ConfigInvalid)
            .param("env", "QUARRY_ENCRYPTION_KEY")
            .param("bytes", v.len().to_string())
            .detail("expected 32 bytes of base64 for AES-256")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_length_encryption_key_fails_at_startup() {
        use base64::Engine;
        let short = base64::engine::general_purpose::STANDARD.encode([1u8; 16]);
        let err = decode_key(&short).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert_eq!(err.params.get("bytes").map(String::as_str), Some("16"));

        let ok = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        assert_eq!(decode_key(&ok).unwrap(), [1u8; 32]);
    }

    #[test]
    fn whitespace_around_the_key_is_tolerated() {
        // Shell heredocs and Kubernetes secrets both add newlines.
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode([2u8; 32]);
        assert_eq!(decode_key(&format!("  {encoded}\n")).unwrap(), [2u8; 32]);
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    const FULL: &[(&str, &str)] = &[
        ("DATABASE_URL", "postgres://localhost/quarry"),
        ("QUARRY_JWT_SECRET", "0123456789012345678901234567890123"),
        (
            "QUARRY_ENCRYPTION_KEY",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        ),
    ];

    #[test]
    fn a_missing_required_variable_names_itself() {
        let err = ServerConfig::from_lookup(env(&[])).unwrap_err();
        assert_eq!(
            err.params.get("env").map(String::as_str),
            Some("DATABASE_URL")
        );

        let err = ServerConfig::from_lookup(env(&FULL[..1])).unwrap_err();
        assert_eq!(
            err.params.get("env").map(String::as_str),
            Some("QUARRY_JWT_SECRET")
        );
    }

    #[test]
    fn an_empty_variable_counts_as_missing() {
        // An unset shell variable expands to the empty string, so this is
        // how a misconfigured container actually arrives.
        let pairs: Vec<(&str, &str)> = FULL
            .iter()
            .map(|(k, v)| {
                if *k == "DATABASE_URL" {
                    (*k, "  ")
                } else {
                    (*k, *v)
                }
            })
            .collect();
        let err = ServerConfig::from_lookup(env(&pairs)).unwrap_err();
        assert_eq!(
            err.params.get("env").map(String::as_str),
            Some("DATABASE_URL")
        );
    }

    #[test]
    fn registration_is_closed_unless_switched_on() {
        assert!(
            !ServerConfig::from_lookup(env(FULL))
                .unwrap()
                .allow_registration
        );

        for on in ["1", "true", "TRUE"] {
            let mut pairs = FULL.to_vec();
            pairs.push(("QUARRY_ALLOW_REGISTRATION", on));
            assert!(
                ServerConfig::from_lookup(env(&pairs))
                    .unwrap()
                    .allow_registration,
                "{on:?} should open registration"
            );
        }
        for off in ["0", "false", "yes", ""] {
            let mut pairs = FULL.to_vec();
            pairs.push(("QUARRY_ALLOW_REGISTRATION", off));
            assert!(
                !ServerConfig::from_lookup(env(&pairs))
                    .unwrap()
                    .allow_registration,
                "{off:?} should leave it closed"
            );
        }
    }

    #[test]
    fn the_defaults_are_the_ones_the_container_expects() {
        let c = ServerConfig::from_lookup(env(FULL)).unwrap();
        assert_eq!(c.bind, "0.0.0.0:8080");
        assert_eq!(c.token_ttl_hours, 24);
    }
}
