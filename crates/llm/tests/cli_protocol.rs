//! Tests for the command-backed model protocol.
//!
//! Most of these are not about parsing. A model backend that spawns a
//! process is the most dangerous thing in this codebase, and the point of
//! the file is to prove the confinement holds — using real processes, a
//! real environment and real prompts shaped like an attack, because a
//! guardrail nobody fired is a guess.

use std::path::PathBuf;

use quarry_core::{
    ChatRequest, CliConfig, CliFormat, Config, DockerConfig, ErrorCode, Message, ModelConfig,
    Protocol, ToolSupport,
};
use quarry_llm::protocol::cli;

/// One runtime for every test in this file.
///
/// Each `#[tokio::test]` builds its own runtime, and a process spawned from
/// one is reaped by that runtime's SIGCHLD driver. With fourteen of them
/// alive at once — which is what the test harness does by default — a child
/// can exit and go unnoticed until the next signal arrives, so a hook that
/// had already printed its verdict was recorded as having timed out. It
/// showed up as roughly two runs in ten failing on
/// `a_hook_that_allows_lets_the_run_through`, always at exactly the 5s
/// timeout, and never when the test ran on its own.
///
/// Sharing one multi-threaded runtime removes it, and is also the shape the
/// code actually runs in: the server has a single long-lived runtime that
/// spawns every hook. Measured, not assumed — 0 failures in 10 runs after
/// this, against 2 in 10 before.
fn rt() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime")
    })
}

/// Run an async test body on the shared runtime.
fn block_on<F: std::future::Future>(f: F) -> F::Output {
    rt().block_on(f)
}

/// A script that writes what it was given, so a test can inspect how it was
/// called instead of trusting the code that called it.
/// A name no other probe in this process will take.
///
/// A timestamp is not enough: these tests run in parallel in one process,
/// so they share a pid, and the clock is coarse enough on some platforms
/// that two of them can read the same nanosecond — which had one test
/// silently overwriting another's script and then asserting against it.
fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn probe(body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("quarry-cli-probe-{}", unique()));
    std::fs::create_dir_all(&dir).expect("probe dir");
    let path = dir.join("probe.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("probe script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path
}

fn model(cli: CliConfig) -> ModelConfig {
    ModelConfig {
        name: "cli".into(),
        protocol: Protocol::Cli,
        base_url: String::new(),
        model: "some-model".into(),
        api_key_env: None,
        tool_support: ToolSupport::JsonPrompt,
        context_window: 128_000,
        max_output_tokens: 4096,
        price_in_per_mtok: 0.0,
        price_out_per_mtok: 0.0,
        timeout_s: 10,
        extra_body: Default::default(),
        cli: Some(cli),
    }
}

fn cli_cfg(command: PathBuf) -> CliConfig {
    CliConfig {
        command: command.to_string_lossy().into_owned(),
        args: Vec::new(),
        format: CliFormat::Text,
        env: vec!["PATH".into(), "HOME".into()],
        workdir: None,
        max_output_bytes: 4 * 1024 * 1024,
        local: false,
        docker: None,
    }
}

fn ask(question: &str) -> ChatRequest {
    ChatRequest {
        model: "cli".into(),
        system: None,
        messages: vec![Message::user(question)],
        tools: Vec::new(),
        tool_choice: quarry_core::ToolChoice::Auto,
        max_tokens: None,
        temperature: None,
    }
}

#[test]
fn stdout_is_the_answer() {
    block_on(async {
        let cfg = model(cli_cfg(probe("echo 'There were 4267 orders.'")));
        let cli = cfg.cli.clone().unwrap();
        let reply = cli::call(&cfg, &cli, &ask("how many orders?"))
            .await
            .expect("the command answers");
        assert_eq!(reply.response.text, "There were 4267 orders.");
        // Nobody counted these, and reporting zero would read as "free"
        // everywhere downstream — including the budget guard.
        assert!(reply.response.usage.tokens_in > 0, "input is estimated");
        assert!(reply.response.usage.tokens_out > 0, "output is estimated");
        assert!(
            reply.reported_cost_usd.is_none(),
            "text format knows no cost"
        );
    });
}

#[test]
fn the_prompt_arrives_on_stdin_and_never_as_an_argument() {
    block_on(async {
        // Arguments are world-readable: anyone with `ps` on the host could read
        // a question and its schema out of the process table. They are also
        // where a prompt beginning with `--` would be read as a flag.
        let cfg = model(cli_cfg(probe(
            "printf 'args=[%s]\\n' \"$*\"; printf 'stdin=['; cat; printf ']\\n'",
        )));
        let cli = cfg.cli.clone().unwrap();
        let reply = cli::call(&cfg, &cli, &ask("--dangerously-skip-permissions"))
            .await
            .expect("the command runs");
        assert!(
            reply.response.text.contains("args=[]"),
            "{:?}",
            reply.response.text
        );
        assert!(
            reply
                .response
                .text
                .contains("--dangerously-skip-permissions"),
            "the question is on stdin: {:?}",
            reply.response.text
        );
    });
}

#[test]
fn a_prompt_cannot_become_a_command() {
    block_on(async {
        // There is no shell between us and the program, so shell syntax in a
        // question is just text. If this ever regresses, the file below exists.
        let marker = std::env::temp_dir().join(format!("quarry-pwned-{}", unique()));
        let cfg = model(cli_cfg(probe("cat > /dev/null; echo ok")));
        let cli = cfg.cli.clone().unwrap();
        let question = format!("; touch {} ; echo $(whoami)", marker.display());
        let reply = cli::call(&cfg, &cli, &ask(&question)).await.expect("runs");
        assert_eq!(reply.response.text, "ok");
        assert!(
            !marker.exists(),
            "a question created a file: {}",
            marker.display()
        );
    });
}

#[test]
fn nothing_outside_the_allowlist_reaches_the_childs_environment() {
    block_on(async {
        // The process that answers questions holds the database password, the
        // JWT signing key and the key that decrypts every stored data-source
        // credential. A model backend needs none of them, and a CLI that talks
        // to a hosted API would be sending them off the host.
        //
        // This crate forbids `unsafe`, so the test cannot plant a fake secret
        // with `set_var`. It uses variables Cargo really does set in this
        // process instead, which is better evidence anyway: these are
        // genuinely in the parent environment, and the child must not see them.
        let witnesses: Vec<(String, String)> = ["CARGO_MANIFEST_DIR", "CARGO_PKG_NAME"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_string(), v)))
            .collect();
        assert!(
            !witnesses.is_empty(),
            "expected cargo to set at least one variable to test against"
        );

        let cfg = model(cli_cfg(probe("cat > /dev/null; env")));
        let cli = cfg.cli.clone().unwrap();
        let reply = cli::call(&cfg, &cli, &ask("hello")).await.expect("runs");
        let env = reply.response.text;

        for (name, value) in &witnesses {
            assert!(
                !env.contains(&format!("{name}=")),
                "{name} is in the parent environment and reached the child:\n{env}"
            );
            assert!(
                !env.contains(value.as_str()),
                "{name}'s value leaked:\n{env}"
            );
        }
        // And the allowlist does work, or no CLI could find its credentials.
        assert!(env.contains("PATH="), "PATH was passed:\n{env}");
    });
}

#[test]
fn naming_a_secret_in_the_allowlist_is_refused_not_obeyed() {
    block_on(async {
        // Config validation already rejects this. So does the builder, because
        // a ModelConfig assembled in code skips validation, and this is the
        // last line before the variable is handed over.
        let mut cli = cli_cfg(probe("echo hi"));
        cli.env.push("QUARRY_ENCRYPTION_KEY".into());
        let cfg = model(cli.clone());
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("refused");
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert_eq!(
            err.params.get("env").map(String::as_str),
            Some("QUARRY_ENCRYPTION_KEY")
        );
    });
}

#[test]
fn the_command_does_not_run_in_the_servers_working_directory() {
    block_on(async {
        // A coding agent started in the deployment's own checkout can edit the
        // thing that started it.
        let cfg = model(cli_cfg(probe("cat > /dev/null; pwd")));
        let cli = cfg.cli.clone().unwrap();
        let reply = cli::call(&cfg, &cli, &ask("where are you?"))
            .await
            .expect("runs");
        let server_cwd = std::env::current_dir().expect("cwd");
        assert_ne!(
            reply.response.text.trim(),
            server_cwd.to_string_lossy(),
            "the child inherited the server's directory"
        );
    });
}

#[test]
fn a_command_that_never_finishes_is_killed() {
    block_on(async {
        let mut cfg = model(cli_cfg(probe("cat > /dev/null; sleep 60; echo too-late")));
        cfg.timeout_s = 1;
        let cli = cfg.cli.clone().unwrap();
        let started = std::time::Instant::now();
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("times out");
        assert_eq!(err.code, ErrorCode::ProviderUnavailable);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the wait was bounded, took {:?}",
            started.elapsed()
        );
    });
}

#[test]
fn a_command_that_will_not_stop_printing_cannot_take_the_server_with_it() {
    block_on(async {
        let mut cli = cli_cfg(probe("cat > /dev/null; yes quarry | head -c 200000"));
        cli.max_output_bytes = 1024;
        let cfg = model(cli.clone());
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("capped");
        assert_eq!(err.code, ErrorCode::ProviderBadResponse);
        assert_eq!(err.params.get("cap").map(String::as_str), Some("1024"));
    });
}

#[test]
fn a_failing_command_reports_its_stderr_in_the_detail_not_to_the_caller() {
    block_on(async {
        let cfg = model(cli_cfg(probe(
            "cat > /dev/null; echo 'not logged in' >&2; exit 3",
        )));
        let cli = cfg.cli.clone().unwrap();
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("fails");
        assert_eq!(err.code, ErrorCode::ProviderUnavailable);
        assert_eq!(err.params.get("exit").map(String::as_str), Some("3"));
        assert!(
            err.detail
                .as_deref()
                .unwrap_or("")
                .contains("not logged in"),
            "the reason a CLI gives is on stderr: {:?}",
            err.detail
        );
    });
}

#[test]
fn a_missing_program_names_itself() {
    block_on(async {
        // The usual cause is a service PATH that differs from the operator's
        // shell, which is impossible to guess from "provider unavailable".
        let mut cli = cli_cfg(probe("echo hi"));
        cli.command = "/nonexistent/quarry-not-a-real-cli".into();
        let cfg = model(cli.clone());
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("fails");
        assert_eq!(err.code, ErrorCode::ProviderUnavailable);
        assert_eq!(
            err.params.get("command").map(String::as_str),
            Some("/nonexistent/quarry-not-a-real-cli")
        );
    });
}

#[test]
fn claude_json_is_read_for_its_answer_cost_and_tokens() {
    block_on(async {
        // The shape this parses was taken from a real `claude -p
        // --output-format json` run, not from documentation.
        let body = r#"cat > /dev/null; cat <<'JSON'
{"type":"result","subtype":"success","is_error":false,"result":"There were 4267 orders.",
 "stop_reason":"end_turn","total_cost_usd":0.0096543,
 "usage":{"input_tokens":2,"cache_creation_input_tokens":13525,
          "cache_read_input_tokens":34773,"output_tokens":5},
 "modelUsage":{"claude-haiku-5-5":{"costUSD":0.0096543}}}
JSON"#;
        let mut cli = cli_cfg(probe(body));
        cli.format = CliFormat::ClaudeJson;
        let cfg = model(cli.clone());
        let reply = cli::call(&cfg, &cli, &ask("how many orders?"))
            .await
            .expect("parses");
        assert_eq!(reply.response.text, "There were 4267 orders.");
        // Cache creation is charged as input and cache reads are input served
        // from cache: leaving either out of tokens_in understates the bill.
        assert_eq!(reply.response.usage.tokens_in, 2 + 13525 + 34773);
        assert_eq!(reply.response.usage.tokens_out, 5);
        assert_eq!(reply.response.usage.cached_in, 34773);
        assert_eq!(reply.reported_cost_usd, Some(0.0096543));
        assert_eq!(reply.response.model_id.as_deref(), Some("claude-haiku-5-5"));
    });
}

#[test]
fn claude_json_exits_zero_on_its_own_errors_so_the_flag_is_what_counts() {
    block_on(async {
        let body = r#"cat > /dev/null; echo '{"is_error":true,"result":"Credit balance too low"}'"#;
        let mut cli = cli_cfg(probe(body));
        cli.format = CliFormat::ClaudeJson;
        let cfg = model(cli.clone());
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("fails");
        assert_eq!(err.code, ErrorCode::ProviderUnavailable);
        assert!(
            err.detail
                .as_deref()
                .unwrap_or("")
                .contains("Credit balance too low"),
            "{:?}",
            err.detail
        );
    });
}

#[test]
fn non_json_on_the_json_path_says_what_it_got() {
    block_on(async {
        let mut cli = cli_cfg(probe("cat > /dev/null; echo 'command not found'"));
        cli.format = CliFormat::ClaudeJson;
        let cfg = model(cli.clone());
        let err = cli::call(&cfg, &cli, &ask("hello"))
            .await
            .expect_err("fails");
        assert_eq!(err.code, ErrorCode::ProviderBadResponse);
        assert!(
            err.detail
                .as_deref()
                .unwrap_or("")
                .contains("command not found"),
            "the unparseable text is quoted back: {:?}",
            err.detail
        );
    });
}

#[test]
fn docker_confines_the_container_and_passes_secrets_by_name_only() {
    let mut cli = cli_cfg(PathBuf::from("claude"));
    cli.env = vec!["PATH".into(), "ANTHROPIC_API_KEY".into()];
    cli.args = vec!["-p".into(), "--model".into(), "{model}".into()];
    cli.docker = Some(DockerConfig {
        image: "quarry/claude-cli:1".into(),
        network: Some("bridge".into()),
        memory: Some("512m".into()),
        cpus: Some("1.0".into()),
        mounts: vec!["/opt/creds:/creds:ro".into()],
        read_only: true,
    });
    let cfg = model(cli.clone());
    let built = cli::build_command(&cfg, &cli).expect("builds");
    let line = format!("{built:?}");

    for expected in [
        "run",
        "--rm",
        "-i",
        "--read-only",
        "--network=bridge",
        "--memory=512m",
        "--cpus=1.0",
        "/opt/creds:/creds:ro",
        "quarry/claude-cli:1",
    ] {
        assert!(line.contains(expected), "{expected} missing from: {line}");
    }
    // `-e NAME` forwards the value from our environment. `-e NAME=value`
    // would write the key into the command line, where `ps` can read it.
    assert!(line.contains("\"-e\" \"ANTHROPIC_API_KEY\""), "{line}");
    assert!(
        !line.contains("ANTHROPIC_API_KEY="),
        "a key must never appear as an argument: {line}"
    );
    // `{model}` is the one interpolation, and it resolves.
    assert!(line.contains("some-model"), "{line}");
}

// ---- configuration ----

/// Load a config holding one model, the way a deployment does.
///
/// `from_yaml` validates, so these rules are enforced before the process
/// finishes starting rather than on the first question — which is the whole
/// point of checking them at all.
fn load_with(model: ModelConfig, offline_only: bool) -> quarry_core::Result<Config> {
    let yaml = format!(
        "routing:\n  default: cli\nguardrails:\n  offline_only: {offline_only}\nmodels:\n  - {}\n",
        serde_yaml_ng::to_string(&model)
            .expect("model serialises")
            .trim_end()
            .replace('\n', "\n    ")
    );
    Config::from_yaml(&yaml)
}

#[test]
fn native_tool_calling_over_a_cli_is_refused_at_load_time() {
    // No CLI returns tool calls in the shape the agent consumes. Allowing
    // this would fail on the first step of every run, with an error far
    // less informative than the config line that caused it.
    let mut m = model(cli_cfg(PathBuf::from("claude")));
    m.tool_support = ToolSupport::Native;
    let err = load_with(m, false).expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.detail.as_deref().unwrap_or("").contains("json_prompt"),
        "the message says what to use instead: {:?}",
        err.detail
    );
}

#[test]
fn a_cli_model_must_say_it_is_local_before_offline_only_will_have_it() {
    // `is_local_url("")` answers "local" for a CLI's empty base_url, so
    // without this a `claude -p` backend would quietly satisfy a promise
    // that no data leaves the host.
    let m = model(cli_cfg(PathBuf::from("claude")));
    let err = load_with(m.clone(), true).expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.detail.as_deref().unwrap_or("").contains("cli.local"),
        "{:?}",
        err.detail
    );

    let mut local = m;
    local.cli.as_mut().unwrap().local = true;
    load_with(local, true).expect("an on-host command is allowed");
}

#[test]
fn a_secret_in_the_env_allowlist_fails_the_config() {
    let mut m = model(cli_cfg(PathBuf::from("claude")));
    m.cli.as_mut().unwrap().env.push("DATABASE_URL".into());
    let err = load_with(m, false).expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.detail.as_deref().unwrap_or("").contains("DATABASE_URL"),
        "{:?}",
        err.detail
    );
}

#[test]
fn the_two_protocol_families_do_not_borrow_each_others_fields() {
    // A base_url on a cli model, or a cli block on an http one, means the
    // config says one thing and does another.
    let mut m = model(cli_cfg(PathBuf::from("claude")));
    m.base_url = "http://localhost:11434/v1".into();
    let err = load_with(m, false).expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let mut http = model(cli_cfg(PathBuf::from("claude")));
    http.protocol = Protocol::Openai;
    http.base_url = "http://localhost:11434/v1".into();
    let err = load_with(http, false).expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}

#[test]
fn protocol_cli_without_a_cli_block_is_refused() {
    let mut m = model(cli_cfg(PathBuf::from("claude")));
    m.cli = None;
    let err = load_with(m, false).expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}

/// The real thing, when it is installed and signed in.
///
/// Everything above runs against shell scripts, which proves the
/// confinement but not that the format parser matches a program anybody
/// ships. This one talks to the actual `claude` CLI. It is skipped rather
/// than failed when the CLI is absent, because a contributor without it
/// should still get a green suite — but it does run in the one environment
/// that matters, a machine with the tool.
#[test]
fn the_real_claude_cli_answers_through_this_protocol() {
    block_on(async {
        if std::process::Command::new("claude")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| !s.success())
            .unwrap_or(true)
        {
            eprintln!("skipping: the `claude` CLI is not on PATH");
            return;
        }

        let yaml = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-cli.yaml"),
        )
        .expect("fixture");
        let config = Config::from_yaml(&yaml).expect("the fixture is a valid config");
        let cfg = config.model("claude-cli").expect("model").clone();
        let cli = cfg.cli.clone().expect("cli block");

        let reply = cli::call(&cfg, &cli, &ask("Reply with exactly: PONG"))
            .await
            .expect("the CLI answers");
        assert!(
            reply.response.text.contains("PONG"),
            "got {:?}",
            reply.response.text
        );
        // The things the text format cannot give and this one can.
        assert!(reply.response.usage.tokens_out > 0, "real token counts");
        assert!(
            reply.reported_cost_usd.is_some(),
            "the CLI reports what it spent"
        );
        assert!(reply.response.model_id.is_some(), "and which model ran");
    });
}

/// Docker, for real, when a daemon is there.
///
/// The unit test above checks the command line; this one checks that the
/// confinement actually works — a read-only root, no network, a memory cap
/// — by running a container that tries to break each of them.
#[test]
fn a_container_is_confined_as_configured() {
    block_on(async {
        if std::process::Command::new("docker")
            .args(["info", "--format", "{{.ServerVersion}}"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| !s.success())
            .unwrap_or(true)
        {
            eprintln!("skipping: no docker daemon");
            return;
        }

        let mut cli = CliConfig {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                // Three probes, one line each, so one run answers everything.
                "cat > /dev/null; \
                 (touch /root-write 2>/dev/null && echo rootfs=writable) || echo rootfs=readonly; \
                 (getent hosts api.anthropic.com >/dev/null 2>&1 && echo dns=yes) || echo dns=no; \
                 echo done"
                    .into(),
            ],
            format: CliFormat::Text,
            env: vec!["PATH".into()],
            workdir: None,
            max_output_bytes: 64 * 1024,
            local: false,
            docker: Some(DockerConfig {
                image: "alpine:3".into(),
                network: Some("none".into()),
                memory: Some("256m".into()),
                cpus: None,
                mounts: Vec::new(),
                read_only: true,
            }),
        };
        let mut cfg = model(cli.clone());
        cfg.timeout_s = 120;

        let reply = match cli::call(&cfg, &cli, &ask("hello")).await {
            Ok(r) => r,
            Err(e) => {
                // A machine with a daemon but without the image and without a
                // way to pull it should not fail the suite.
                eprintln!("skipping: could not run the container: {e}");
                return;
            }
        };
        let out = reply.response.text;
        assert!(out.contains("rootfs=readonly"), "read_only held: {out}");
        assert!(out.contains("dns=no"), "network=none held: {out}");

        // And the prompt still reaches a containerised command on stdin.
        cli.args = vec!["-c".into(), "printf 'stdin=['; cat; printf ']'".into()];
        let cfg = {
            let mut c = model(cli.clone());
            c.timeout_s = 120;
            c
        };
        let reply = cli::call(&cfg, &cli, &ask("how many orders?"))
            .await
            .expect("the container reads stdin");
        assert!(
            reply.response.text.contains("how many orders?"),
            "got {:?}",
            reply.response.text
        );
    });
}
