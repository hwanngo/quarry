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
use std::process::Stdio;
use std::time::Duration;

use quarry_core::{
    ChatRequest, ChatResponse, CliConfig, CliFormat, ContentBlock, DockerConfig, ErrorCode,
    FinishReason, ModelConfig, QuarryError, Result, Role, Usage,
};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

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

/// Build the process. Separate from running it so a test can read the
/// command line without executing anything.
pub fn build_command(cfg: &ModelConfig, cli: &CliConfig) -> Result<Command> {
    let args: Vec<String> = cli
        .args
        .iter()
        // The only interpolation there is. Nothing the user typed and
        // nothing the model produced ever reaches an argument: the prompt
        // goes on stdin, where it cannot be read as a flag.
        .map(|a| a.replace("{model}", &cfg.model))
        .collect();

    let mut command = match &cli.docker {
        None => {
            let mut c = Command::new(&cli.command);
            c.args(&args);
            c
        }
        Some(d) => docker_command(cli, d, &args),
    };

    // Everything is cleared, then named variables are put back one at a
    // time. The denylist in core is checked again here: config validation
    // already refuses these, and this is the line that holds if someone
    // builds a ModelConfig in code and skips validation.
    command.env_clear();
    for name in &cli.env {
        if quarry_core::NEVER_PASS_ENV
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
        {
            return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .param("model", &cfg.name)
                .param("env", name)
                .detail("refused to pass a secret-bearing variable to a subprocess"));
        }
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }

    // Not the server's working directory. A coding agent started in the
    // deployment's own checkout can edit the thing that started it.
    match &cli.workdir {
        Some(dir) => command.current_dir(dir),
        None => command.current_dir(std::env::temp_dir()),
    };

    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(command)
}

/// `docker run` wrapping the configured command.
fn docker_command(cli: &CliConfig, d: &DockerConfig, args: &[String]) -> Command {
    let mut c = Command::new("docker");
    // --rm so a run leaves nothing behind; -i because the prompt arrives on
    // stdin and the container must keep it open.
    c.args(["run", "--rm", "-i"]);
    if d.read_only {
        c.arg("--read-only");
    }
    if let Some(n) = &d.network {
        c.arg(format!("--network={n}"));
    }
    if let Some(m) = &d.memory {
        c.arg(format!("--memory={m}"));
    }
    if let Some(cpus) = &d.cpus {
        c.arg(format!("--cpus={cpus}"));
    }
    for m in &d.mounts {
        c.arg("-v").arg(m);
    }
    // The allowlisted variables are named, not valued, on the command line:
    // `docker run -e NAME` forwards it from our own environment, so no
    // secret is ever written where `ps` can read it.
    for name in &cli.env {
        c.arg("-e").arg(name);
    }
    c.arg(&d.image);
    c.arg(&cli.command).args(args);
    c
}

/// Run the command and read its reply.
pub async fn call(cfg: &ModelConfig, cli: &CliConfig, req: &ChatRequest) -> Result<CliReply> {
    let prompt = render_prompt(req);
    let mut child = build_command(cfg, cli)?.spawn().map_err(|e| {
        // A missing program is this protocol's "connection refused", and it
        // is worth naming the command: the usual cause is a PATH that the
        // service does not share with the operator's shell.
        QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", &cfg.name)
            .param("command", &cli.command)
            .detail(e)
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        // A CLI that stops reading early (it has what it needs, or it is
        // about to fail) closes the pipe. That is EPIPE here, and it is not
        // an error: let the exit status and stdout speak instead.
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let timeout = Duration::from_secs(cfg.timeout_s);
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return Err(QuarryError::new(ErrorCode::ProviderUnavailable)
                .param("model", &cfg.name)
                .detail(e));
        }
        // `kill_on_drop` kills the child as `child` is dropped on the way
        // out of this function, so a wedged CLI does not outlive the run.
        Err(_) => {
            return Err(QuarryError::new(ErrorCode::ProviderUnavailable)
                .param("model", &cfg.name)
                .param("timeout_s", cfg.timeout_s)
                .detail("the command did not finish in time"));
        }
    };

    if output.stdout.len() > cli.max_output_bytes {
        return Err(QuarryError::new(ErrorCode::ProviderBadResponse)
            .param("model", &cfg.name)
            .param("bytes", output.stdout.len())
            .param("cap", cli.max_output_bytes)
            .detail("the command printed more than cli.max_output_bytes"));
    }

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        // Both streams, because which one carries the reason is up to the
        // program. `claude -p` exits 1 with an empty stderr and puts "Not
        // logged in · Please run claude login" in its stdout JSON — the one
        // thing an operator needs, and reporting stderr alone loses it.
        //
        // This stays in `detail`, which the API logs and withholds from the
        // caller.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = [stderr.trim(), stdout.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" / ");
        return Err(QuarryError::new(ErrorCode::ProviderUnavailable)
            .param("model", &cfg.name)
            .param("exit", output.status.code().unwrap_or(-1).to_string())
            .detail(format!(
                "the command failed; it said {:.600}",
                if reason.is_empty() {
                    "nothing"
                } else {
                    &reason
                }
            )));
    }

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
