//! An operator's own guardrail, run as a program.
//!
//! Quarry's own guardrails cover what Quarry can know about: that a
//! statement writes, that a table is not on the allowlist, that a function
//! reads files. A deployment knows things Quarry cannot — which columns its
//! data agreement forbids joining, which questions must reach a person,
//! what must never appear in an answer. A hook is where those go.
//!
//! Three decisions shape this file, and all three are about failure:
//!
//! **A hook cannot say yes by accident.** Allowing requires a readable
//! verdict that says `allow`. Anything else — a crash, a timeout, empty
//! output, JSON that does not parse, a verdict spelled wrong — is a hook
//! that reached no decision, and is handled by `on_error`, which denies
//! unless the operator chose otherwise. A guardrail that stops guarding
//! when its script has a syntax error is a comment, not a guardrail.
//!
//! **A hook cannot rewrite anything.** It allows or it denies. A hook that
//! could rewrite SQL would be a way around the AST checks that are the
//! real guardrail — the rewritten statement would never see them — and a
//! hook that could rewrite an answer would be editing what the user is
//! told, from a config file, invisibly.
//!
//! **A denial names its rule.** `BlockedByHook` carries the hook's name
//! and its reason, because "blocked" with nothing attached cannot be acted
//! on by the person who hit it or the one who wrote the rule.

use std::time::Duration;

use quarry_core::{ErrorCode, HookConfig, HookStage, OnHookError, QuarryError, Result};
use serde::{Deserialize, Serialize};

use crate::process;

/// What the hook is being asked about.
///
/// Serialised to its stdin as one JSON object and nothing else, so a hook
/// can be three lines of Python. `stage` is included even though a hook
/// configured for one stage could assume it: one script usually handles
/// several, and guessing from which field is present is how a hook ends up
/// applying the answer rule to a question.
#[derive(Debug, Clone, Serialize)]
pub struct HookInput<'a> {
    pub stage: &'static str,
    /// The question that started the run, at every stage — an answer is
    /// hard to judge without knowing what was asked.
    pub question: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<&'a str>,
    /// Which workspace, so a hook can hold different rules for different
    /// tenants without Quarry having to model that.
    pub workspace_id: String,
    pub locale: &'a str,
}

/// What the hook says back.
#[derive(Debug, Clone, Deserialize)]
pub struct HookVerdict {
    /// `true` to allow. Absent or false denies: a hook that prints
    /// something unexpected has not allowed anything.
    #[serde(default)]
    pub allow: bool,
    /// Why, when denying. Reaches the user through the error's params, so
    /// it is for them, not for a log.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Run every hook configured for this stage, in order, and stop at the
/// first that refuses.
///
/// In order, not in parallel: a hook may be expensive, the common case is
/// one, and an operator who lists a cheap rule before a costly one should
/// get the cheap one's refusal without paying for the other.
pub async fn check(hooks: &[HookConfig], stage: HookStage, input: &HookInput<'_>) -> Result<()> {
    for hook in hooks.iter().filter(|h| h.stages.contains(&stage)) {
        run_one(hook, stage, input).await?;
    }
    Ok(())
}

async fn run_one(hook: &HookConfig, stage: HookStage, input: &HookInput<'_>) -> Result<()> {
    let payload = serde_json::to_string(input).map_err(|e| {
        QuarryError::new(ErrorCode::Internal)
            .param("hook", &hook.name)
            .detail(e)
    })?;

    let done = match process::run(
        &hook.run,
        &hook.run.args,
        &payload,
        Duration::from_millis(hook.timeout_ms),
    )
    .await
    {
        Ok(done) => done,
        Err(e) => return undecided(hook, stage, e.to_string()),
    };

    if !done.success {
        // An exit code is not a verdict. A script that means "deny" has to
        // say so in its output, because a non-zero exit is just as likely
        // to be a missing import.
        return undecided(
            hook,
            stage,
            format!(
                "exited {} saying {:.300}",
                done.code.unwrap_or(-1),
                done.reason()
            ),
        );
    }

    let verdict: HookVerdict = match serde_json::from_str(done.stdout.trim()) {
        Ok(v) => v,
        Err(e) => {
            return undecided(
                hook,
                stage,
                format!("printed {:.300}, which is not a verdict: {e}", done.stdout),
            );
        }
    };

    if verdict.allow {
        tracing::debug!(hook = %hook.name, stage = stage.as_str(), "hook allowed");
        return Ok(());
    }

    tracing::info!(
        hook = %hook.name,
        stage = stage.as_str(),
        reason = verdict.reason.as_deref().unwrap_or(""),
        "hook denied"
    );
    let mut err = QuarryError::new(ErrorCode::BlockedByHook)
        .param("hook", &hook.name)
        .param("stage", stage.as_str());
    if let Some(reason) = verdict.reason.filter(|r| !r.trim().is_empty()) {
        err = err.param("reason", reason);
    }
    Err(err)
}

/// The hook reached no verdict. `on_error` decides what that means.
fn undecided(hook: &HookConfig, stage: HookStage, what: String) -> Result<()> {
    match hook.on_error {
        OnHookError::Deny => {
            tracing::warn!(
                hook = %hook.name,
                stage = stage.as_str(),
                detail = %what,
                "hook reached no verdict; denying"
            );
            Err(QuarryError::new(ErrorCode::HookFailed)
                .param("hook", &hook.name)
                .param("stage", stage.as_str())
                .detail(what))
        }
        OnHookError::Allow => {
            // Logged at warn, not debug: a hook that has quietly stopped
            // working for a month is the failure this level exists for.
            tracing::warn!(
                hook = %hook.name,
                stage = stage.as_str(),
                detail = %what,
                "hook reached no verdict; allowing because on_error is allow"
            );
            Ok(())
        }
    }
}
