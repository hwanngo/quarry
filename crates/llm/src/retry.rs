//! Retry with full-jitter exponential backoff.
//!
//! Only transient codes are retried; a blocked SQL statement or a bad schema
//! would fail identically every time and retrying it would just burn tokens.
//! Jitter matters because the eval runner fires dozens of questions at once —
//! without it, a rate limit would make them all retry in lockstep.

use std::time::Duration;

use quarry_core::{ErrorCode, QuarryError, Result};

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 400,
            max_delay_ms: 8_000,
        }
    }
}

impl RetryPolicy {
    pub fn none() -> Self {
        Self {
            max_attempts: 1,
            base_delay_ms: 0,
            max_delay_ms: 0,
        }
    }

    /// Delay before `attempt` (1-based). Full jitter: a uniform draw from
    /// `[0, exp_backoff]` rather than the backoff itself.
    pub fn delay_for(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        // A provider that tells us when to come back is always obeyed.
        if let Some(after) = retry_after {
            return after.min(Duration::from_millis(self.max_delay_ms * 4));
        }
        let exp = self
            .base_delay_ms
            .saturating_mul(1u64 << attempt.saturating_sub(1).min(16))
            .min(self.max_delay_ms);
        let jittered: u64 = rand::random_range(0..=exp.max(1));
        Duration::from_millis(jittered)
    }

    pub fn should_retry(&self, attempt: u32, err: &QuarryError) -> bool {
        attempt < self.max_attempts && err.is_transient()
    }
}

/// Run `op` under this policy. `op` is a closure so each attempt builds a
/// fresh future — a `Future` cannot be polled twice.
pub async fn with_retry<T, F, Fut>(policy: RetryPolicy, what: &str, mut op: F) -> Result<T>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 1;
    loop {
        match op(attempt).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                if !policy.should_retry(attempt, &e) {
                    return Err(e);
                }
                let retry_after = e
                    .params
                    .get("retry_after_s")
                    .and_then(|s| s.parse::<u64>().ok())
                    .map(Duration::from_secs);
                let delay = policy.delay_for(attempt, retry_after);
                tracing::warn!(
                    what,
                    attempt,
                    delay_ms = delay.as_millis() as u64,
                    code = e.code.as_str(),
                    "transient failure, retrying"
                );
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
        }
    }
}

/// Map an HTTP status onto a Quarry code, keeping `Retry-After` if present.
pub fn classify_status(status: u16, retry_after_s: Option<u64>, body: &str) -> QuarryError {
    let code = match status {
        401 | 403 => ErrorCode::MissingApiKey,
        408 | 502 | 503 | 504 => ErrorCode::ProviderUnavailable,
        429 => ErrorCode::ProviderRateLimited,
        // 413 and some 400s mean the prompt did not fit.
        413 => ErrorCode::ContextWindowExceeded,
        400 if body.contains("context")
            || body.contains("too long")
            || body.contains("max_tokens") =>
        {
            ErrorCode::ContextWindowExceeded
        }
        s if s >= 500 => ErrorCode::ProviderUnavailable,
        _ => ErrorCode::ProviderBadResponse,
    };
    let mut err = QuarryError::new(code)
        .param("status", status)
        .detail(body.chars().take(500).collect::<String>());
    if let Some(s) = retry_after_s {
        err = err.param("retry_after_s", s);
    }
    err
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[tokio::test]
    async fn a_transient_failure_is_retried_until_it_succeeds() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let policy = RetryPolicy {
            max_attempts: 4,
            base_delay_ms: 1,
            max_delay_ms: 2,
        };
        let out: Result<&str> = with_retry(policy, "test", move |_| {
            let c = c.clone();
            async move {
                if c.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(QuarryError::new(ErrorCode::ProviderRateLimited))
                } else {
                    Ok("ok")
                }
            }
        })
        .await;
        assert_eq!(out.unwrap(), "ok");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_permanent_failure_is_not_retried() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let out: Result<()> = with_retry(RetryPolicy::default(), "test", move |_| {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                // Retrying blocked SQL would fail the same way and cost tokens.
                Err(QuarryError::new(ErrorCode::SqlWriteBlocked))
            }
        })
        .await;
        assert!(out.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn backoff_is_jittered_and_capped() {
        let p = RetryPolicy {
            max_attempts: 9,
            base_delay_ms: 100,
            max_delay_ms: 1_000,
        };
        for attempt in 1..=8 {
            let d = p.delay_for(attempt, None).as_millis() as u64;
            assert!(d <= 1_000, "attempt {attempt} slept {d}ms, above the cap");
        }
        // Jitter means repeated draws are not all identical.
        let draws: std::collections::HashSet<u64> = (0..40)
            .map(|_| p.delay_for(5, None).as_millis() as u64)
            .collect();
        assert!(
            draws.len() > 1,
            "full jitter must vary, or evals retry in lockstep"
        );
    }

    #[test]
    fn retry_after_from_the_provider_wins() {
        let p = RetryPolicy::default();
        let d = p.delay_for(1, Some(Duration::from_secs(7)));
        assert_eq!(d, Duration::from_secs(7));
    }

    #[test]
    fn statuses_map_to_the_right_codes() {
        assert_eq!(
            classify_status(429, Some(3), "slow down").code,
            ErrorCode::ProviderRateLimited
        );
        assert_eq!(
            classify_status(429, Some(3), "").params["retry_after_s"],
            "3"
        );
        assert_eq!(
            classify_status(503, None, "").code,
            ErrorCode::ProviderUnavailable
        );
        assert_eq!(
            classify_status(401, None, "").code,
            ErrorCode::MissingApiKey
        );
        assert_eq!(
            classify_status(400, None, "this model's maximum context length is 4096").code,
            ErrorCode::ContextWindowExceeded
        );
        assert!(classify_status(503, None, "").is_transient());
        assert!(!classify_status(401, None, "").is_transient());
    }
}
