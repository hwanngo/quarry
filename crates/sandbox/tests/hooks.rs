//! Tests for operator-supplied guardrails.
//!
//! Mostly about what happens when a hook does NOT work. A guardrail is
//! only worth something if it cannot be removed by accident, and the ways
//! it gets removed by accident are a crash, a timeout, a typo in the
//! output and a script that was never executable. Each has a test, and
//! each one denies.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use quarry_core::{CliConfig, CliFormat, Config, ErrorCode, HookConfig, HookStage, OnHookError};
use quarry_sandbox::hook::{HookInput, check};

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

fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A hook script, written to a temporary file and made executable.
fn script(body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("quarry-hook-{}", unique()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("hook.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path
}

fn hook(command: PathBuf, stages: Vec<HookStage>) -> HookConfig {
    HookConfig {
        name: "house-rules".into(),
        stages,
        run: CliConfig {
            command: command.to_string_lossy().into_owned(),
            args: Vec::new(),
            format: CliFormat::Text,
            env: vec!["PATH".into()],
            workdir: None,
            max_output_bytes: 64 * 1024,
            local: true,
            docker: None,
        },
        timeout_ms: 5_000,
        on_error: OnHookError::Deny,
    }
}

fn input<'a>(question: &'a str, sql: Option<&'a str>) -> HookInput<'a> {
    HookInput {
        stage: "sql",
        question,
        sql,
        answer: None,
        workspace_id: "01a25e56-2009-77ce-9fd1-4b6192fac0ad".into(),
        locale: "en-US",
    }
}

#[test]
fn a_hook_that_allows_lets_the_run_through() {
    block_on(async {
        let h = hook(
            script("cat > /dev/null; echo '{\"allow\": true}'"),
            vec![HookStage::Sql],
        );
        check(
            &[h],
            HookStage::Sql,
            &input("how many orders?", Some("SELECT 1")),
        )
        .await
        .expect("allowed");
    });
}

#[test]
fn a_hook_that_denies_says_which_rule_and_why() {
    block_on(async {
        // A refusal with nothing attached cannot be acted on by the person who
        // hit it or by whoever wrote the rule.
        let h = hook(
            script(
                "cat > /dev/null; echo '{\"allow\": false, \
                 \"reason\": \"salary columns are off limits under the data agreement\"}'",
            ),
            vec![HookStage::Sql],
        );
        let err = check(
            &[h],
            HookStage::Sql,
            &input("what does everyone earn?", Some("SELECT salary FROM staff")),
        )
        .await
        .expect_err("denied");
        assert_eq!(err.code, ErrorCode::BlockedByHook, "{err:?}");
        assert_eq!(
            err.params.get("hook").map(String::as_str),
            Some("house-rules")
        );
        assert_eq!(err.params.get("stage").map(String::as_str), Some("sql"));
        assert!(
            err.params
                .get("reason")
                .is_some_and(|r| r.contains("data agreement")),
            "{:?}",
            err.params
        );
    });
}

#[test]
fn a_hook_only_runs_at_the_stages_it_is_configured_for() {
    block_on(async {
        // Spawning a process on every statement to check something only the
        // question needed is waste, so a hook that names one stage must not
        // fire at the others.
        let h = hook(
            script("cat > /dev/null; echo '{\"allow\": false, \"reason\": \"no\"}'"),
            vec![HookStage::Question],
        );
        check(
            std::slice::from_ref(&h),
            HookStage::Sql,
            &input("q", Some("SELECT 1")),
        )
        .await
        .expect("the sql stage does not run a question hook");
        check(&[h], HookStage::Question, &input("q", None))
            .await
            .expect_err("but the question stage does");
    });
}

// ---- the ways a guardrail is removed by accident ----

#[test]
fn a_hook_that_crashes_denies() {
    block_on(async {
        let h = hook(
            script("cat > /dev/null; echo 'Traceback: NameError' >&2; exit 1"),
            vec![HookStage::Sql],
        );
        let err = check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect_err("denied");
        assert_eq!(err.code, ErrorCode::HookFailed, "{err:?}");
        assert!(
            err.detail.as_deref().unwrap_or("").contains("NameError"),
            "the script's own output is the diagnosis: {:?}",
            err.detail
        );
    });
}

#[test]
fn a_hook_that_was_never_executable_denies() {
    block_on(async {
        let h = hook(
            PathBuf::from("/nonexistent/quarry-hook"),
            vec![HookStage::Sql],
        );
        let err = check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect_err("denied");
        assert_eq!(err.code, ErrorCode::HookFailed, "{err:?}");
    });
}

#[test]
fn a_hook_that_hangs_denies_and_does_not_hang_the_run() {
    block_on(async {
        let mut h = hook(
            script("cat > /dev/null; sleep 60; echo '{\"allow\": true}'"),
            vec![HookStage::Sql],
        );
        h.timeout_ms = 300;
        let started = std::time::Instant::now();
        let err = check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect_err("denied");
        assert_eq!(err.code, ErrorCode::HookFailed, "{err:?}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the wait is bounded, took {:?}",
            started.elapsed()
        );
    });
}

#[test]
fn a_hook_that_prints_nothing_denies() {
    block_on(async {
        // Silence is not consent. This is the one that matters most: a script
        // whose print statement was removed must not become a no-op guardrail.
        let h = hook(script("cat > /dev/null; exit 0"), vec![HookStage::Sql]);
        let err = check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect_err("denied");
        assert_eq!(err.code, ErrorCode::HookFailed, "{err:?}");
    });
}

#[test]
fn a_hook_that_misspells_its_verdict_denies() {
    block_on(async {
        // `{"allowed": true}` is not `{"allow": true}`. Parsing leniently here
        // would mean a typo silently turns the guardrail off.
        let h = hook(
            script("cat > /dev/null; echo '{\"allowed\": true}'"),
            vec![HookStage::Sql],
        );
        let err = check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect_err("denied");
        // Parses as a verdict with `allow` defaulting to false, so this is a
        // denial rather than a failure — either way the run stops.
        assert_eq!(err.code, ErrorCode::BlockedByHook, "{err:?}");
    });
}

#[test]
fn a_hook_that_prints_prose_denies() {
    block_on(async {
        let h = hook(
            script("cat > /dev/null; echo 'looks fine to me'"),
            vec![HookStage::Sql],
        );
        let err = check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect_err("denied");
        assert_eq!(err.code, ErrorCode::HookFailed, "{err:?}");
        assert!(
            err.detail
                .as_deref()
                .unwrap_or("")
                .contains("looks fine to me"),
            "what it printed is quoted back: {:?}",
            err.detail
        );
    });
}

#[test]
fn an_advisory_hook_may_be_configured_to_allow_on_failure() {
    block_on(async {
        // For a hook that counts or annotates, where a failure is not a safety
        // event. Opt-in, and never the default.
        let mut h = hook(script("cat > /dev/null; exit 1"), vec![HookStage::Sql]);
        h.on_error = OnHookError::Allow;
        check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect("allowed, because the operator asked for that");
    });
}

// ---- what the hook is given ----

#[test]
fn the_hook_reads_the_request_as_json_on_stdin() {
    block_on(async {
        // One JSON object and nothing else, so a hook can be three lines.
        // Written to a file rather than echoed back through the verdict: the
        // payload contains quotes, and a test that has to escape them is
        // testing its own string handling.
        let seen = std::env::temp_dir().join(format!("quarry-hook-payload-{}", unique()));
        let h = hook(
            script(&format!(
                "cat > {}; echo '{{\"allow\": true}}'",
                seen.display()
            )),
            vec![HookStage::Sql],
        );
        check(
            &[h],
            HookStage::Sql,
            &input("how much is overdue?", Some("SELECT sum(x) FROM y")),
        )
        .await
        .expect("allowed");

        let payload = std::fs::read_to_string(&seen).expect("the hook received something");
        let parsed: serde_json::Value =
            serde_json::from_str(&payload).unwrap_or_else(|e| panic!("not JSON: {e}\n{payload}"));
        assert_eq!(parsed["stage"], "sql");
        assert_eq!(parsed["question"], "how much is overdue?");
        assert_eq!(parsed["sql"], "SELECT sum(x) FROM y");
        assert_eq!(parsed["locale"], "en-US");
        assert_eq!(
            parsed["workspace_id"],
            "01a25e56-2009-77ce-9fd1-4b6192fac0ad"
        );
        // Absent rather than null, so a hook can test for presence.
        assert!(parsed.get("answer").is_none(), "{payload}");
    });
}

#[test]
fn a_query_cannot_make_the_hook_run_a_command() {
    block_on(async {
        // There is no shell between Quarry and the hook, so SQL that looks
        // like shell syntax is text.
        let marker = std::env::temp_dir().join(format!("quarry-hook-pwned-{}", unique()));
        let h = hook(
            script("cat > /dev/null; echo '{\"allow\": true}'"),
            vec![HookStage::Sql],
        );
        let sql = format!("SELECT 1; touch {}", marker.display());
        check(&[h], HookStage::Sql, &input("q", Some(&sql)))
            .await
            .expect("allowed");
        assert!(
            !marker.exists(),
            "a query created a file: {}",
            marker.display()
        );
    });
}

#[test]
fn the_hook_does_not_get_the_servers_environment() {
    block_on(async {
        // A hook is the operator's own script, but it may have network access,
        // and the process that runs it holds the database password, the signing
        // key and the key to every stored source credential.
        let witness = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets this");
        let seen = std::env::temp_dir().join(format!("quarry-hook-env-{}", unique()));
        let h = hook(
            script(&format!(
                "cat > /dev/null; env > {}; echo '{{\"allow\": true}}'",
                seen.display()
            )),
            vec![HookStage::Sql],
        );
        check(&[h], HookStage::Sql, &input("q", Some("SELECT 1")))
            .await
            .expect("allowed");

        let env = std::fs::read_to_string(&seen).expect("the hook ran");
        assert!(
            !env.contains("CARGO_MANIFEST_DIR="),
            "a variable from the parent environment reached the hook:\n{env}"
        );
        assert!(!env.contains(&witness), "its value leaked:\n{env}");
        assert!(env.contains("PATH="), "the allowlist works:\n{env}");
    });
}

#[test]
fn hooks_run_in_order_and_stop_at_the_first_refusal() {
    block_on(async {
        // So an operator can put a cheap rule before a costly one and get the
        // cheap refusal without paying for the other.
        let marker = std::env::temp_dir().join(format!("quarry-hook-second-{}", unique()));
        let first = hook(
            script("cat > /dev/null; echo '{\"allow\": false, \"reason\": \"the first rule\"}'"),
            vec![HookStage::Sql],
        );
        let mut second = hook(
            script(&format!(
                "cat > /dev/null; touch {}; echo '{{\"allow\": true}}'",
                marker.display()
            )),
            vec![HookStage::Sql],
        );
        second.name = "second-rule".into();

        let err = check(
            &[first, second],
            HookStage::Sql,
            &input("q", Some("SELECT 1")),
        )
        .await
        .expect_err("denied");
        assert_eq!(
            err.params.get("hook").map(String::as_str),
            Some("house-rules")
        );
        assert!(!marker.exists(), "the second hook ran anyway");
    });
}

// ---- configuration ----

fn load(yaml: &str) -> quarry_core::Result<Config> {
    Config::from_yaml(&format!(
        "routing:\n  default: m\nmodels:\n  - name: m\n    protocol: openai\n    \
         base_url: http://localhost:11434/v1\n    model: x\n{yaml}"
    ))
}

#[test]
fn a_hook_with_no_stages_is_refused_rather_than_silently_doing_nothing() {
    let err = load(
        "guardrails:\n  hooks:\n    - name: house\n      stages: []\n      command: /bin/true\n",
    )
    .expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid, "{err:?}");
    assert!(
        err.detail.as_deref().unwrap_or("").contains("never run"),
        "{:?}",
        err.detail
    );
}

#[test]
fn a_hook_may_not_be_handed_a_secret() {
    let err = load(
        "guardrails:\n  hooks:\n    - name: house\n      stages: [sql]\n      \
         command: /bin/true\n      env: [PATH, QUARRY_ENCRYPTION_KEY]\n",
    )
    .expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid, "{err:?}");
    assert!(
        err.detail
            .as_deref()
            .unwrap_or("")
            .contains("QUARRY_ENCRYPTION_KEY"),
        "{:?}",
        err.detail
    );
}

#[test]
fn two_hooks_may_not_share_a_name() {
    // The name is what a refusal is traced to, so it has to identify one.
    let err = load(
        "guardrails:\n  hooks:\n    - name: house\n      stages: [sql]\n      \
         command: /bin/true\n    - name: house\n      stages: [answer]\n      \
         command: /bin/true\n",
    )
    .expect_err("refused");
    assert_eq!(err.code, ErrorCode::ConfigInvalid, "{err:?}");
}

#[test]
fn a_hook_defaults_to_denying_when_it_cannot_decide() {
    let cfg = load(
        "guardrails:\n  hooks:\n    - name: house\n      stages: [sql, answer]\n      \
         command: /usr/local/bin/house-rules\n",
    )
    .expect("valid");
    let h = &cfg.guardrails.hooks[0];
    assert_eq!(h.on_error, OnHookError::Deny, "deny is the default");
    assert_eq!(h.stages, vec![HookStage::Sql, HookStage::Answer]);
    assert_eq!(h.run.env, vec!["PATH".to_string(), "HOME".to_string()]);
    assert!(h.timeout_ms > 0 && h.timeout_ms <= 5_000, "a short default");
}
