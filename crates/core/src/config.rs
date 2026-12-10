//! Config is protocol-first: a model is a protocol plus a `base_url`, never a
//! vendor name. Swapping Anthropic for a llama.cpp server on localhost is a
//! config edit, not a code change — which is what makes the offline mode in
//! the Helm chart a values file rather than a build flag.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, QuarryError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// OpenAI-compatible `/v1/chat/completions`. Covers OpenAI, Ollama,
    /// llama.cpp server, vLLM, LM Studio, OpenRouter, Groq…
    Openai,
    /// Anthropic-compatible `/v1/messages`.
    Anthropic,
}

/// What a given model can actually do. Local GGUF builds vary wildly: some
/// expose native tool calling, some only follow a "reply with JSON" prompt.
/// The gateway reads this to pick a strategy instead of failing at runtime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSupport {
    /// Server accepts `tools` and returns structured tool calls.
    #[default]
    Native,
    /// No `tools` field: ask for a JSON object in the prompt and parse it.
    JsonPrompt,
    /// Model is for prose only; the agent will not give it tools.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    /// Logical name used by routing, e.g. `fast`, `smart`, `local`.
    pub name: String,
    pub protocol: Protocol,
    pub base_url: String,
    /// Model identifier the server expects.
    pub model: String,
    /// Environment variable holding the key. The key itself is never in config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub tool_support: ToolSupport,
    #[serde(default = "default_ctx")]
    pub context_window: usize,
    #[serde(default = "default_max_output")]
    pub max_output_tokens: u32,
    /// USD per million tokens. Zero for a local model — which is how the cost
    /// dashboard shows "free" without a special case.
    #[serde(default)]
    pub price_in_per_mtok: f64,
    #[serde(default)]
    pub price_out_per_mtok: f64,
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
    /// Extra body fields passed straight through, for server-specific knobs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_body: BTreeMap<String, serde_json::Value>,
}

fn default_ctx() -> usize {
    128_000
}
fn default_max_output() -> u32 {
    4096
}
fn default_timeout_s() -> u64 {
    120
}

impl ModelConfig {
    pub fn cost_usd(&self, tokens_in: u64, tokens_out: u64) -> f64 {
        (tokens_in as f64 / 1e6) * self.price_in_per_mtok
            + (tokens_out as f64 / 1e6) * self.price_out_per_mtok
    }

    /// Resolve the key from the environment at call time, so rotating a key
    /// does not need a config reload.
    pub fn api_key(&self) -> Option<String> {
        self.api_key_env
            .as_deref()
            .and_then(|k| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn chat_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        match self.protocol {
            Protocol::Openai => format!("{base}/chat/completions"),
            Protocol::Anthropic => format!("{base}/v1/messages"),
        }
    }

    pub fn embeddings_url(&self) -> String {
        format!("{}/embeddings", self.base_url.trim_end_matches('/'))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingConfig {
    /// Model used unless something upgrades the question.
    pub default: String,
    /// Model for questions the router judges hard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_questions: Option<String>,
    /// Model for embeddings. Must be a model whose server exposes
    /// `/embeddings`; retrieval falls back to lexical search without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeddings: Option<String>,
    /// Escalate to `hard_questions` when the retrieval step returns at least
    /// this many candidate tables — a sign the question spans a JOIN.
    #[serde(default = "default_escalate_tables")]
    pub escalate_above_tables: usize,
    /// Escalate when the question is longer than this many characters.
    #[serde(default = "default_escalate_chars")]
    pub escalate_above_chars: usize,
}

fn default_escalate_tables() -> usize {
    3
}
fn default_escalate_chars() -> usize {
    280
}

/// Hard ceilings per question. Every one of these exists because without it a
/// single bad question can cost real money or hang a connector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitsConfig {
    #[serde(default = "d_max_steps")]
    pub max_steps: u32,
    #[serde(default = "d_token_budget")]
    pub token_budget: u64,
    #[serde(default = "d_wall_clock")]
    pub wall_clock_s: u64,
    #[serde(default = "d_row_limit")]
    pub sql_row_limit: usize,
    #[serde(default = "d_stmt_timeout")]
    pub sql_timeout_ms: u64,
    /// Same tool failing the same way: allowed repair attempts before we stop.
    #[serde(default = "d_repair")]
    pub max_repairs_per_error: u32,
    /// Rows of a result fed into the model's context.
    #[serde(default = "d_model_rows")]
    pub model_preview_rows: usize,
}

fn d_max_steps() -> u32 {
    8
}
fn d_token_budget() -> u64 {
    60_000
}
fn d_wall_clock() -> u64 {
    120
}
fn d_row_limit() -> usize {
    5_000
}
fn d_stmt_timeout() -> u64 {
    15_000
}
fn d_repair() -> u32 {
    2
}
fn d_model_rows() -> usize {
    50
}

impl Default for LimitsConfig {
    fn default() -> Self {
        serde_json::from_value(serde_json::json!({})).expect("all limits have defaults")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailConfig {
    /// Mask e-mail/phone/card-shaped strings before text leaves for the model.
    #[serde(default)]
    pub mask_pii: bool,
    /// Refuse to call any model whose `base_url` is not loopback or a private
    /// address. This is the switch behind the Helm chart's offline values.
    #[serde(default)]
    pub offline_only: bool,
    /// Tools that always need a human decision, on top of the ones marked
    /// `requires_approval` in code.
    #[serde(default)]
    pub always_approve: Vec<String>,
    #[serde(default = "d_true")]
    pub enforce_select_only: bool,
    #[serde(default = "d_true")]
    pub auto_limit: bool,
}

fn d_true() -> bool {
    true
}

impl Default for GuardrailConfig {
    fn default() -> Self {
        Self {
            mask_pii: false,
            offline_only: false,
            always_approve: vec![],
            enforce_select_only: true,
            auto_limit: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheConfig {
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(default = "d_cache_ttl")]
    pub ttl_s: u64,
}

fn d_cache_ttl() -> u64 {
    86_400
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ttl_s: d_cache_ttl(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "d_bind")]
    pub bind: String,
    /// Directory of the built React app, served by axum so the whole system is
    /// one container.
    #[serde(default = "d_web_dir")]
    pub web_dir: String,
    #[serde(default)]
    pub cors_origins: Vec<String>,
    #[serde(default = "d_default_locale")]
    pub default_locale: String,
    /// Requests per minute per user.
    #[serde(default = "d_rpm")]
    pub rate_limit_rpm: u32,
    /// Questions per day per workspace; `0` disables. Used by the public demo.
    #[serde(default)]
    pub daily_question_cap: u32,
}

fn d_bind() -> String {
    "0.0.0.0:8080".into()
}
fn d_web_dir() -> String {
    "web/dist".into()
}
fn d_default_locale() -> String {
    "en-US".into()
}
fn d_rpm() -> u32 {
    60
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: d_bind(),
            web_dir: d_web_dir(),
            cors_origins: vec![],
            default_locale: d_default_locale(),
            rate_limit_rpm: d_rpm(),
            daily_question_cap: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub models: Vec<ModelConfig>,
    pub routing: RoutingConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub guardrails: GuardrailConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub server: ServerConfig,
}

impl Config {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let cfg: Self = serde_yaml_ng::from_str(yaml)
            .map_err(|e| QuarryError::new(ErrorCode::ConfigInvalid).detail(e))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|e| {
            QuarryError::new(ErrorCode::ConfigInvalid)
                .param("path", path.display())
                .detail(e)
        })?;
        Self::from_yaml(&text)
    }

    /// Catch a broken config at startup rather than on the first question.
    pub fn validate(&self) -> Result<()> {
        if self.models.is_empty() {
            return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .detail("`models` is empty; at least one model is required"));
        }

        let known = |name: &str| self.models.iter().any(|m| m.name == name);

        if !known(&self.routing.default) {
            return Err(QuarryError::new(ErrorCode::ModelNotConfigured)
                .param("model", &self.routing.default)
                .detail("routing.default does not name a configured model"));
        }
        for (field, value) in [
            ("routing.hard_questions", &self.routing.hard_questions),
            ("routing.embeddings", &self.routing.embeddings),
        ] {
            if let Some(name) = value
                && !known(name)
            {
                return Err(QuarryError::new(ErrorCode::ModelNotConfigured)
                    .param("model", name)
                    .detail(format!("{field} does not name a configured model")));
            }
        }

        let mut seen = std::collections::HashSet::new();
        for m in &self.models {
            if !seen.insert(&m.name) {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("model", &m.name)
                    .detail("duplicate model name"));
            }
            if !m.base_url.starts_with("http://") && !m.base_url.starts_with("https://") {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("model", &m.name)
                    .detail("base_url must start with http:// or https://"));
            }
            // Offline mode is a promise we check, not a comment in a values file.
            if self.guardrails.offline_only && !is_local_url(&m.base_url) {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("model", &m.name)
                    .param("base_url", &m.base_url)
                    .detail("offline_only is set but this model points off-host"));
            }
        }

        if self.limits.max_steps == 0 {
            return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .detail("limits.max_steps must be at least 1"));
        }
        Ok(())
    }

    pub fn model(&self, name: &str) -> Result<&ModelConfig> {
        self.models
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| QuarryError::new(ErrorCode::ModelNotConfigured).param("model", name))
    }

    pub fn default_model(&self) -> &ModelConfig {
        self.model(&self.routing.default)
            .expect("validated at load")
    }
}

/// Loopback and RFC1918 ranges count as on-host for the offline check.
pub fn is_local_url(url: &str) -> bool {
    let host = url
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    if matches!(host, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0") {
        return true;
    }
    if host.ends_with(".local") || host.ends_with(".internal") || !host.contains('.') {
        // Bare hostnames are docker-compose service names such as `llama`.
        return true;
    }
    let octets: Vec<u8> = host.split('.').filter_map(|p| p.parse().ok()).collect();
    if octets.len() != 4 {
        return false;
    }
    matches!(octets[0], 10)
        || (octets[0] == 192 && octets[1] == 168)
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL_ONLY: &str = r#"
models:
  - name: local
    protocol: openai
    base_url: http://localhost:11435/v1
    model: qwen-local
routing:
  default: local
"#;

    #[test]
    fn a_local_only_config_loads_with_every_default_filled_in() {
        let cfg = Config::from_yaml(LOCAL_ONLY).unwrap();
        assert_eq!(cfg.limits.max_steps, 8);
        assert!(cfg.guardrails.enforce_select_only);
        assert_eq!(cfg.models[0].tool_support, ToolSupport::Native);
    }

    #[test]
    fn routing_at_a_model_that_does_not_exist_fails_at_startup() {
        let yaml = LOCAL_ONLY.replace("default: local", "default: smart");
        let err = Config::from_yaml(&yaml).unwrap_err();
        assert_eq!(err.code, ErrorCode::ModelNotConfigured);
    }

    #[test]
    fn offline_only_rejects_a_cloud_endpoint() {
        let yaml = r#"
models:
  - name: smart
    protocol: anthropic
    base_url: https://api.anthropic.com
    model: some-model
    api_key_env: ANTHROPIC_API_KEY
routing:
  default: smart
guardrails:
  offline_only: true
"#;
        let err = Config::from_yaml(yaml).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(err.detail.unwrap().contains("off-host"));
    }

    #[test]
    fn local_url_detection_covers_compose_service_names() {
        assert!(is_local_url("http://localhost:11435/v1"));
        assert!(is_local_url("http://llama:8080/v1"));
        assert!(is_local_url("http://192.168.1.50:11434/v1"));
        assert!(is_local_url("http://10.0.0.4/v1"));
        assert!(!is_local_url("https://api.anthropic.com"));
        assert!(!is_local_url("https://api.openai.com/v1"));
    }

    #[test]
    fn chat_url_follows_the_protocol_not_the_vendor() {
        let cfg = Config::from_yaml(LOCAL_ONLY).unwrap();
        assert_eq!(
            cfg.models[0].chat_url(),
            "http://localhost:11435/v1/chat/completions"
        );
    }

    #[test]
    fn a_local_model_costs_nothing() {
        let cfg = Config::from_yaml(LOCAL_ONLY).unwrap();
        assert_eq!(cfg.models[0].cost_usd(10_000, 2_000), 0.0);
    }

    #[test]
    fn duplicate_model_names_are_rejected() {
        let yaml = LOCAL_ONLY.replace(
            "routing:",
            "  - name: local\n    protocol: openai\n    base_url: http://localhost:1/v1\n    model: x\nrouting:",
        );
        assert_eq!(
            Config::from_yaml(&yaml).unwrap_err().code,
            ErrorCode::ConfigInvalid
        );
    }
}
