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
    /// A local command, spoken to over stdin and stdout. The "endpoint" is a
    /// program on this host rather than a URL: `claude -p`, `codex exec`,
    /// `ollama run`, a shell wrapper of your own.
    ///
    /// This exists for the credentials, not the transport. A CLI that is
    /// already signed in — a Claude subscription, a Codex login — can answer
    /// without an API key in Quarry's environment at all, which is the one
    /// thing the HTTP protocols cannot do.
    ///
    /// What it costs: no token streaming (a `-p` run returns once, at the
    /// end), no native tool calling, and a process spawn per call. See
    /// `CliConfig` for how the process is confined.
    Cli,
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
    /// Where the HTTP protocols send their request. Empty and unused when
    /// `protocol` is `cli`, which talks to a process instead.
    #[serde(default)]
    pub base_url: String,
    /// How to run the command, when `protocol` is `cli`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<CliConfig>,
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

/// What the gateway reads out of the command's stdout.
///
/// Only formats that can be checked against a real program are here. A
/// parser written from a blog post about a tool nobody ran is a liability
/// dressed as a feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliFormat {
    /// Claude Code's `--output-format json`: one object carrying `result`,
    /// `usage`, `total_cost_usd`, `stop_reason` and `is_error`.
    ClaudeJson,
    /// Everything stdout produced is the answer. Works with any program,
    /// `codex exec` included — without `--json` it prints progress to stderr
    /// and only the final message to stdout. The cost of being universal is
    /// that nothing reports tokens, so usage comes out estimated.
    #[default]
    Text,
}

/// How the gateway confines the command.
///
/// None of this is optional-feeling defence. A model backend that spawns a
/// process is the most dangerous thing in this codebase: the prompt carries
/// the user's business data, the server's environment carries the database
/// password and the signing key, and the command itself may be a coding
/// agent with a network connection. Each field below closes one of those.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliConfig {
    /// The program. Run directly — never through a shell, so nothing in a
    /// prompt can become a command.
    pub command: String,
    /// Fixed arguments. `{model}` is replaced with this model's `model`
    /// field; nothing else is interpolated, and never anything the user or
    /// the model wrote.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub format: CliFormat,
    /// Environment variables to pass through, by name. Everything else is
    /// cleared: the server's environment holds `DATABASE_URL`,
    /// `QUARRY_JWT_SECRET` and `QUARRY_ENCRYPTION_KEY`, and a subprocess
    /// that talks to a remote API has no business seeing any of them.
    ///
    /// `PATH` and `HOME` are passed unless you name your own list — a CLI
    /// that cannot find its own credentials file is no use.
    #[serde(default = "default_cli_env")]
    pub env: Vec<String>,
    /// Where the process runs. Defaults to a temporary directory, not the
    /// server's: point a coding agent at the deployment's own checkout and
    /// it can edit the thing running it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// Hard cap on stdout. A program that never stops printing must not take
    /// the server's memory with it.
    #[serde(default = "default_cli_output_cap")]
    pub max_output_bytes: usize,
    /// Declares that this command answers on this host and sends nothing
    /// off it — `ollama run`, say. `offline_only` trusts this, so it is
    /// false by default: `claude -p` reaches an API, and a promise about
    /// where data goes must not be broken by a subprocess.
    #[serde(default)]
    pub local: bool,
    /// Run inside a container instead of directly on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<DockerConfig>,
}

/// When a guardrail hook runs.
///
/// Each stage sees a different thing and is useful for a different reason,
/// so they are opt-in one at a time: a hook is a process spawn, and paying
/// for one on every SQL statement to check something only the question
/// needed is waste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookStage {
    /// Before the run starts, on the user's question. For policy a model
    /// should never be asked to apply — a topic the deployment will not
    /// answer, a request that must go to a person.
    Question,
    /// Before a statement executes, after the AST guardrails have already
    /// passed it. For rules those cannot express: a column no one may
    /// read, a join the data agreement forbids, a cost ceiling.
    Sql,
    /// Before the answer reaches the user. The last place to catch
    /// something that should not leave the building.
    Answer,
}

impl HookStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Sql => "sql",
            Self::Answer => "answer",
        }
    }
}

/// What a hook does when it cannot reach a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnHookError {
    /// Refuse the run. The default, because this is the whole point: a
    /// guardrail that stops guarding when its script has a syntax error is
    /// not a guardrail, it is a comment. A deployment that would rather
    /// answer than be certain has to say so.
    #[default]
    Deny,
    /// Let the run continue, and log it. For an advisory hook — something
    /// that annotates or counts — where a failure is not a safety event.
    Allow,
}

/// An operator's own guardrail, run as a program.
///
/// The AST guardrails and the prompt cover what Quarry can know about. A
/// deployment knows things Quarry cannot: which columns its data agreement
/// forbids joining, which questions must go to a person, what must never
/// appear in an answer. This is where those go, in whatever language the
/// operator already writes.
///
/// It is confined exactly as a CLI-backed model is — no shell, cleared
/// environment, stdin only, killed on timeout — through the same code. One
/// thing to be aware of: the payload carries the user's data (the question,
/// the SQL, the answer), so a hook with network access can send it
/// somewhere. It is the operator's own script, but it is worth knowing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookConfig {
    /// Named in logs and in the error a refusal produces, so a denial can
    /// be traced to the rule that made it.
    pub name: String,
    /// Which stages it runs at. Empty means it never runs, which the
    /// config refuses rather than quietly accepting a hook that does
    /// nothing.
    pub stages: Vec<HookStage>,
    /// How to run it. The same shape, and the same confinement, as a
    /// CLI-backed model.
    #[serde(flatten)]
    pub run: CliConfig,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub on_error: OnHookError,
}

fn default_hook_timeout_ms() -> u64 {
    // A guardrail sits in the path of every answer. Seconds here are
    // seconds the user waits, so the default is short enough to notice and
    // long enough for a script that opens a file.
    2_000
}

fn default_cli_env() -> Vec<String> {
    vec!["PATH".into(), "HOME".into()]
}
fn default_cli_output_cap() -> usize {
    4 * 1024 * 1024
}

/// Running the command in a container.
///
/// Worth knowing before reaching for it: isolation and the reason to use a
/// CLI at all pull against each other. The point of `protocol: cli` is
/// usually a credential that lives in `~/.claude` rather than in an
/// environment variable — and mounting that into a container hands the
/// container your login. If all you have is an API key, the `openai` or
/// `anthropic` protocol is simpler and safer than this.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockerConfig {
    pub image: String,
    /// `none` cuts the container off from the network, which stops any CLI
    /// that calls a hosted API. Left unset, Docker's default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// Passed to `--memory`, e.g. `512m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Passed to `--cpus`, e.g. `1.5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<String>,
    /// Bind mounts, each `host:container[:ro]`. Prefer `:ro`.
    #[serde(default)]
    pub mounts: Vec<String>,
    /// Root filesystem read-only. On by default, because a model backend has
    /// no reason to write anywhere.
    #[serde(default = "default_true")]
    pub read_only: bool,
}

fn default_true() -> bool {
    true
}

/// Environment variables that are never handed to a subprocess, whatever
/// the config says. These are the keys to the database, the session tokens
/// and the stored source credentials; a model backend needs none of them,
/// and a typo in an allowlist should not be enough to leak one.
pub const NEVER_PASS_ENV: &[&str] = &[
    "DATABASE_URL",
    "QUARRY_DATABASE_URL",
    "QUARRY_TEST_DATABASE_URL",
    "QUARRY_JWT_SECRET",
    "QUARRY_ENCRYPTION_KEY",
];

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

    /// The rules that only apply to a command-backed model. Checked at load
    /// time, because every one of these is a thing you want to hear about
    /// before the deployment starts answering questions.
    pub fn validate_cli(&self, offline_only: bool) -> Result<()> {
        let bad = |d: String| {
            Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .param("model", &self.name)
                .detail(d))
        };
        let Some(cli) = &self.cli else {
            return bad("protocol is `cli` but no `cli` block was given".into());
        };
        if cli.command.trim().is_empty() {
            return bad("cli.command is empty".into());
        }
        if !self.base_url.is_empty() {
            return bad("base_url is set but protocol is `cli`, which has no URL".into());
        }
        // No CLI returns tool calls in the shape the agent consumes, so
        // `native` here would fail on the first step of every run with
        // something far less obvious than this line.
        if self.tool_support == ToolSupport::Native {
            return bad(
                "protocol `cli` cannot do native tool calling; use tool_support: json_prompt"
                    .into(),
            );
        }
        for name in &cli.env {
            if NEVER_PASS_ENV.iter().any(|d| d.eq_ignore_ascii_case(name)) {
                return bad(format!(
                    "cli.env lists {name}, which holds a secret this process must never see"
                ));
            }
        }
        if cli.max_output_bytes == 0 {
            return bad("cli.max_output_bytes must be at least 1".into());
        }
        // `offline_only` says data stays on this host. A command is on this
        // host; what it does with the prompt afterwards is not visible from
        // here, so it has to say so itself.
        if offline_only && !cli.local {
            return bad(
                "offline_only is set; mark this command `cli.local: true` only if it \
                 answers on this host and sends nothing off it"
                    .into(),
            );
        }
        Ok(())
    }

    pub fn chat_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        match self.protocol {
            Protocol::Openai => format!("{base}/chat/completions"),
            Protocol::Anthropic => format!("{base}/v1/messages"),
            // There is no URL: the gateway runs a process for this one and
            // never asks for an address.
            Protocol::Cli => String::new(),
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
    /// Operator-supplied guardrails, run as programs. See `HookConfig`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookConfig>,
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
            hooks: vec![],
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
    #[serde(default)]
    pub outputs: OutputConfig,
}

/// Where an approved write may land.
///
/// Empty by default, and that is the whole safety story: with no target
/// named, no write tool is registered, so the model is not offered one and
/// nothing can be proposed. Turning this on is an operator's deliberate act,
/// and even then the write stops for a person.
///
/// A target is a name, not a table. Rows land in Quarry's own
/// `agent_outputs`, never in the source being read — the Postgres connector
/// holds every connection read-only at the server and that does not change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// The most rows one approval may carry. A person asked to approve forty
    /// thousand rows is not reviewing anything.
    #[serde(default = "default_max_rows_per_action")]
    pub max_rows_per_action: usize,
}

fn default_max_rows_per_action() -> usize {
    500
}

// Written out rather than derived: `#[derive(Default)]` ignores serde's
// `default = ...`, so a derived one would hand back a cap of zero and refuse
// every write, which is the sort of thing that looks like a feature not
// working rather than a bug.
impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            max_rows_per_action: default_max_rows_per_action(),
        }
    }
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
            if m.protocol == Protocol::Cli {
                m.validate_cli(self.guardrails.offline_only)?;
                continue;
            }
            if m.cli.is_some() {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("model", &m.name)
                    .detail("`cli` is set but protocol is not `cli`"));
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

        let mut hook_names = std::collections::HashSet::new();
        for h in &self.guardrails.hooks {
            let bad = |d: String| {
                Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("hook", &h.name)
                    .detail(d))
            };
            if h.name.trim().is_empty() {
                return bad("a hook needs a name; it is what a refusal is traced to".into());
            }
            if !hook_names.insert(&h.name) {
                return bad("duplicate hook name".into());
            }
            if h.stages.is_empty() {
                return bad(
                    "no stages, so this hook would never run; give it question, sql \
                     and/or answer, or take it out"
                        .into(),
                );
            }
            if h.run.command.trim().is_empty() {
                return bad("command is empty".into());
            }
            for name in &h.run.env {
                if NEVER_PASS_ENV.iter().any(|d| d.eq_ignore_ascii_case(name)) {
                    return bad(format!(
                        "env lists {name}, which holds a secret this process must never see"
                    ));
                }
            }
            if h.timeout_ms == 0 {
                return bad("timeout_ms must be at least 1".into());
            }
            if h.run.max_output_bytes == 0 {
                return bad("max_output_bytes must be at least 1".into());
            }
        }

        for origin in &self.server.cors_origins {
            // `*` is refused rather than honoured. Someone writing it almost
            // always means "I could not get CORS working", and the result is
            // every site on the internet being able to call the public
            // endpoints from a visitor's browser.
            if origin.trim() == "*" {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid).detail(
                    "server.cors_origins cannot be \"*\"; name the origins that may \
                     call this deployment, or leave the list empty to allow none",
                ));
            }
            // An origin is a scheme and a host, with no path. A value with a
            // trailing slash or a path never matches what a browser sends, so
            // it would look configured and do nothing.
            let rest = origin
                .strip_prefix("https://")
                .or_else(|| origin.strip_prefix("http://"));
            let Some(host) = rest else {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("origin", origin.clone())
                    .detail("server.cors_origins entries must start with http:// or https://"));
            };
            if host.is_empty() || host.contains('/') {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("origin", origin.clone())
                    .detail(
                        "an origin is a scheme and a host with no path and no trailing \
                         slash, because that is what a browser sends",
                    ));
            }
            // It has to survive being sent back as a header value, and
            // `HeaderValue::from_str` would reject anything outside visible
            // ASCII. Checked here rather than in the router, where a rejected
            // value would be dropped and the operator would never find out.
            if origin
                .bytes()
                .any(|b| !(0x20..=0x7e).contains(&b) || b == b'"')
            {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("origin", origin.clone())
                    .detail(
                        "server.cors_origins entry has characters that cannot be sent \
                         in a header",
                    ));
            }
        }

        if !self.outputs.targets.is_empty() {
            if self.outputs.max_rows_per_action == 0 {
                return Err(QuarryError::new(ErrorCode::ConfigInvalid).detail(
                    "outputs.max_rows_per_action is 0, which would refuse every write; \
                     remove outputs.targets instead if that is what you meant",
                ));
            }
            for target in &self.outputs.targets {
                if target.trim().is_empty() {
                    return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                        .detail("an output target cannot be an empty name"));
                }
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

    /// `LOCAL_ONLY` with a `server:` block appended.
    fn with_server(server: &str) -> Result<Config> {
        Config::from_yaml(&format!("{LOCAL_ONLY}server:\n{server}"))
    }

    #[test]
    fn no_cors_origins_is_valid_and_means_none() {
        // The default, and the state a same-origin deployment wants.
        let cfg = Config::from_yaml(LOCAL_ONLY).unwrap();
        assert!(cfg.server.cors_origins.is_empty());
    }

    #[test]
    fn a_star_cors_origin_is_refused_rather_than_honoured() {
        let err = with_server("  cors_origins: ['*']\n").unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(
            err.detail
                .as_deref()
                .unwrap_or_default()
                .contains("cannot be"),
            "{err:?}"
        );
    }

    #[test]
    fn a_cors_origin_with_a_path_is_refused_because_a_browser_never_sends_one() {
        // This is the one that would look configured and silently match
        // nothing, which is the whole failure being fixed here.
        for bad in [
            "  cors_origins: ['https://app.example.com/']\n",
            "  cors_origins: ['https://app.example.com/dashboard']\n",
            "  cors_origins: ['app.example.com']\n",
            "  cors_origins: ['https://']\n",
        ] {
            let err = with_server(bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid, "{bad}");
        }
    }

    #[test]
    fn a_real_pair_of_origins_is_accepted() {
        let cfg =
            with_server("  cors_origins: ['https://app.example.com', 'http://localhost:5173']\n")
                .unwrap();
        assert_eq!(cfg.server.cors_origins.len(), 2);
    }

    #[test]
    fn the_rate_limit_and_daily_cap_have_the_defaults_the_comments_claim() {
        // Both were read by nothing until they were wired up; this pins the
        // numbers an operator sees in config.yaml to the ones in the code.
        let cfg = Config::from_yaml(LOCAL_ONLY).unwrap();
        assert_eq!(cfg.server.rate_limit_rpm, 60);
        assert_eq!(cfg.server.daily_question_cap, 0, "off unless asked for");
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
