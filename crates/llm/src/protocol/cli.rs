//! A model that is a program on this host rather than a URL.
//!
//! The reason this exists is credentials, not transport. A CLI that is
//! already signed in can answer without an API key anywhere in Quarry's
//! environment — the one thing neither HTTP protocol can do.
//!
//! The reason it is written carefully is that it spawns a process. Three
//! things meet here: a prompt carrying the user's business data, an
//! environment carrying the database password and the signing key, and a
//! command that may be a coding agent with a network connection. What
//! follows closes each of those, and the tests in this file are mostly
//! about proving it rather than about parsing.

use std::collections::BTreeMap;

use quarry_core::{
    ChatRequest, ChatResponse, CliConfig, CliFormat, ContentBlock, ErrorCode, FinishReason,
    ModelConfig, QuarryError, Result, Role, Usage,
};

/// What the gateway gets back. Cost is separate from `ChatResponse` because
/// a CLI can report real money spent, which Quarry's own per-token pricing
/// has no way to know.
#[derive(Debug)]
pub struct CliReply {
    pub response: ChatResponse,
    /// USD the command says it spent, when it says so. `None` leaves the
    /// gateway to price the tokens itself, as it does for every HTTP model.
    pub reported_cost_usd: Option<f64>,
}

/// Build the process, for a test that wants to read the command line.
///
/// A thin pass-through: the rules live in `quarry_sandbox::process`, one
/// copy for this and for guardrail hooks, because they are only worth
/// anything while every one of them holds.
pub fn build_command(cfg: &ModelConfig, cli: &CliConfig) -> Result<tokio::process::Command> {
    let args = render_args(cfg, cli);
    quarry_sandbox::process::build(cli, &args).map_err(|e| from_process_error(&cfg.name, e))
}

/// The one interpolation there is, and only from config. Nothing the user
/// typed and nothing the model produced ever becomes an argument: the
/// prompt goes on stdin, where it cannot be read as a flag.
fn render_args(cfg: &ModelConfig, cli: &CliConfig) -> Vec<String> {
    cli.args
        .iter()
        .map(|a| a.replace("{model}", &cfg.model))
        .collect()
}

/// A process that would not run is this protocol's "connection refused".
fn from_process_error(model: &str, e: quarry_sandbox::process::ProcessError) -> QuarryError {
    use quarry_sandbox::process::ProcessError as P;
    match e {
        P::RefusedEnv { ref name } => QuarryError::new(ErrorCode::ConfigInvalid)
            .param("model", model)
            .param("env", name)
            .detail(e.to_string()),
        P::TooMuchOutput { bytes, cap, .. } => QuarryError::new(ErrorCode::ProviderBadResponse)
            .param("model", model)
            .param("bytes", bytes)
            .param("cap", cap)
            .detail("the command printed more than cli.max_output_bytes"),
        P::TimedOut { .. } => QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", model)
            .detail(e.to_string()),
        P::CouldNotStart { ref command, .. } => QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", model)
            .param("command", command)
            .detail(e.to_string()),
        P::Failed { .. } => QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", model)
            .detail(e.to_string()),
    }
}

/// Run the command and read its reply.
pub async fn call(cfg: &ModelConfig, cli: &CliConfig, req: &ChatRequest) -> Result<CliReply> {
    let prompt = render_prompt(req);
    let args = render_args(cfg, cli);
    let done = quarry_sandbox::process::run(
        cli,
        &args,
        &prompt,
        std::time::Duration::from_secs(cfg.timeout_s),
    )
    .await
    .map_err(|e| from_process_error(&cfg.name, e))?;

    if !done.success {
        // Both streams, because which one carries the reason is up to the
        // program. This stays in `detail`, which the API logs and withholds
        // from the caller.
        return Err(QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", &cfg.name)
            .param("exit", done.code.unwrap_or(-1).to_string())
            .detail(format!(
                "the command failed; it said {:.600}",
                done.reason()
            )));
    }
    let stdout = done.stdout;

    match cli.format {
        CliFormat::ClaudeJson => parse_claude_json(cfg, &stdout, &prompt),
        CliFormat::Text => Ok(plain_text(&stdout, &prompt)),
    }
}

/// Flatten the conversation into one prompt.
///
/// A `-p` run has no message array: there is one string, and whatever
/// structure the model is going to see has to be in it. Roles are labelled
/// because without them a tool result reads as if the user had typed it,
/// and the JSON-prompt tool path depends on the model knowing the
/// difference.
fn render_prompt(req: &ChatRequest) -> String {
    let mut out = String::new();
    if let Some(system) = &req.system {
        out.push_str(system);
        out.push_str("\n\n");
    }
    for m in &req.messages {
        let label = match m.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => "Tool result",
            Role::System => "System",
        };
        for block in &m.content {
            let text = match block {
                ContentBlock::Text { text } => text.clone(),
                ContentBlock::ToolResult(r) => r.content.clone(),
                ContentBlock::ToolUse(c) => {
                    format!("{}({})", c.name, c.arguments)
                }
                // A reasoning trace is the model's own scratch work, not
                // part of the conversation. Replaying it as context invites
                // the next turn to continue thinking instead of answering.
                ContentBlock::Thinking { .. } => continue,
            };
            if text.trim().is_empty() {
                continue;
            }
            out.push_str(label);
            out.push_str(": ");
            out.push_str(text.trim());
            out.push_str("\n\n");
        }
    }
    out.push_str("Assistant:");
    out
}

/// Claude Code's `--output-format json`.
fn parse_claude_json(cfg: &ModelConfig, stdout: &str, prompt: &str) -> Result<CliReply> {
    let bad = |d: String| {
        QuarryError::new(ErrorCode::ProviderBadResponse)
            .param("model", &cfg.name)
            .detail(d)
    };
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .map_err(|e| bad(format!("stdout was not JSON: {e}; got {:.300}", stdout)))?;

    // The CLI exits 0 and sets this flag for an error it handled itself, so
    // the exit status alone is not enough to tell success from failure.
    if v.get("is_error").and_then(|b| b.as_bool()) == Some(true) {
        return Err(QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", &cfg.name)
            .detail(format!(
                "the command reported an error: {:.400}",
                v.get("result").and_then(|r| r.as_str()).unwrap_or("")
            )));
    }

    let text = v
        .get("result")
        .and_then(|r| r.as_str())
        .ok_or_else(|| bad(format!("no `result` string in {:.300}", stdout)))?
        .to_string();

    let u = v.get("usage");
    let n = |key: &str| -> u64 {
        u.and_then(|u| u.get(key))
            .and_then(|x| x.as_u64())
            .unwrap_or(0)
    };
    // Cache creation is charged as input, so it belongs in tokens_in; cache
    // reads are input the provider served from its own cache, which is what
    // `cached_in` means. Leaving either out understates the bill.
    let cached_in = n("cache_read_input_tokens");
    let usage = Usage {
        tokens_in: n("input_tokens") + n("cache_creation_input_tokens") + cached_in,
        tokens_out: n("output_tokens"),
        cached_in,
    };

    let finish_reason = match v.get("stop_reason").and_then(|s| s.as_str()) {
        Some("max_tokens") => FinishReason::Length,
        _ => FinishReason::Stop,
    };

    Ok(CliReply {
        response: ChatResponse {
            text,
            tool_calls: Vec::new(),
            finish_reason,
            usage: if usage.tokens_in == 0 && usage.tokens_out == 0 {
                estimated_usage(prompt, stdout)
            } else {
                usage
            },
            // The vendor model that actually ran, when the CLI says. Useful
            // for the same reason it is on the HTTP path: a wrapper can
            // quietly serve something other than what was configured.
            model_id: v
                .get("modelUsage")
                .and_then(|m| m.as_object())
                .and_then(|m| m.keys().next().cloned()),
            from_cache: false,
        },
        reported_cost_usd: v.get("total_cost_usd").and_then(|c| c.as_f64()),
    })
}

/// Stdout is the answer, which is what every CLI does without a JSON flag.
fn plain_text(stdout: &str, prompt: &str) -> CliReply {
    CliReply {
        response: ChatResponse {
            text: stdout.trim().to_string(),
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: estimated_usage(prompt, stdout),
            model_id: None,
            from_cache: false,
        },
        reported_cost_usd: None,
    }
}

/// Tokens nobody counted.
///
/// Returning zeros would be worse than a rough guess: zero usage reads as
/// "this call was free" everywhere downstream — the cost dashboard, the
/// budget guard, the usage page — and a wrong zero in a budget is how a
/// spend limit silently stops limiting. The same four-bytes-per-token
/// estimate the request planner uses.
fn estimated_usage(prompt: &str, reply: &str) -> Usage {
    Usage {
        tokens_in: (prompt.len() as u64).div_ceil(4),
        tokens_out: (reply.len() as u64).div_ceil(4),
        cached_in: 0,
    }
}

/// Everything the gateway logs about a CLI call, for the tracing line that
/// matches the HTTP one.
pub fn log_fields(cli: &CliConfig) -> BTreeMap<&'static str, String> {
    let mut m = BTreeMap::new();
    m.insert("command", cli.command.clone());
    m.insert(
        "sandbox",
        match &cli.docker {
            Some(d) => format!("docker:{}", d.image),
            None => "host".to_string(),
        },
    );
    m
}
