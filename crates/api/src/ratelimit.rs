//! Requests per minute, per user.
//!
//! `server.rate_limit_rpm` has been in the config, with a default of 60 and a
//! comment describing exactly this, since the first commit. Nothing read it.
//! An operator who set it got no limit and no warning, which is worse than
//! having no such setting at all: a control that silently does nothing is one
//! people rely on.
//!
//! Keyed on the authenticated user, not the IP. A shared office NAT would
//! otherwise make one person's work throttle everybody else's, and an IP is
//! not who this limit is about. The public routes — login and register — are
//! deliberately not covered here; see the note at the bottom.

use std::num::NonZeroU32;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use governor::clock::DefaultClock;
use governor::state::keyed::DefaultKeyedStateStore;
use governor::{Quota, RateLimiter};
use quarry_core::{ErrorCode, QuarryError, UserId};

use crate::auth::Identity;
use crate::error::ApiError;
use crate::state::AppState;

type Keyed = RateLimiter<UserId, DefaultKeyedStateStore<UserId>, DefaultClock>;

/// The limiter, or nothing when the operator turned it off.
#[derive(Clone)]
pub struct Limiter(Option<Arc<Keyed>>);

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(_) => f.write_str("Limiter(on)"),
            None => f.write_str("Limiter(off)"),
        }
    }
}

impl Limiter {
    /// `rpm` of 0 disables the limit, which is the one way to turn it off.
    /// There is no separate `enabled` flag, because two settings that have to
    /// agree is how a deployment ends up unlimited by accident.
    pub fn new(rpm: u32) -> Self {
        match NonZeroU32::new(rpm) {
            None => Self(None),
            // A burst equal to the per-minute rate: governor refills
            // continuously, so a user who has been idle may spend the whole
            // minute's budget at once and then waits. That suits a person
            // loading a page that fires several requests, and still bounds
            // the minute.
            Some(n) => Self(Some(Arc::new(RateLimiter::keyed(Quota::per_minute(n))))),
        }
    }

    /// Is this request within the user's budget?
    pub fn check(&self, user: UserId) -> Result<(), QuarryError> {
        let Some(limiter) = &self.0 else {
            return Ok(());
        };
        limiter.check_key(&user).map_err(|_| {
            // No retry-after detail: the caller gets a stable code and the
            // number it was measured against, and a transient code already
            // tells the frontend to try again.
            QuarryError::new(ErrorCode::RateLimited)
        })
    }

    /// Forget users who have not been seen in a while.
    ///
    /// The keyed store holds an entry per user id, so without this a
    /// long-running server keeps one small cell for every account that ever
    /// made a request. Bounded by the number of accounts, which on a
    /// self-hosted box is small — but unbounded growth that happens to be
    /// slow is still unbounded.
    pub fn shrink(&self) {
        if let Some(limiter) = &self.0 {
            limiter.retain_recent();
        }
    }
}

/// Refuse a request that is over the caller's budget.
///
/// Applied inside the authentication layer, so `Identity` is already there. A
/// request that somehow arrives without one is passed through rather than
/// refused: this middleware's job is to limit, and inventing an authentication
/// failure here would hide the real one.
pub async fn enforce(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(identity) = request.extensions().get::<Identity>() {
        state.limiter.check(identity.user_id)?;
    }
    Ok(next.run(request).await)
}

// Login and register are not rate-limited here, and that is a real gap rather
// than a decision: this limiter keys on a user id, and an unauthenticated
// request does not have one. Limiting those endpoints needs a different key —
// the IP, or the email being tried — and belongs with the brute-force
// protection they also do not have. Said plainly here so nobody reads
// `rate_limit_rpm: 60` and concludes the login endpoint is covered.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_rate_turns_the_limit_off() {
        let l = Limiter::new(0);
        let user = UserId::new();
        for _ in 0..1_000 {
            l.check(user).expect("no limit");
        }
    }

    #[test]
    fn a_user_over_the_minute_is_refused_with_a_429_code() {
        let l = Limiter::new(3);
        let user = UserId::new();
        for i in 0..3 {
            l.check(user)
                .unwrap_or_else(|e| panic!("request {i}: {e:?}"));
        }
        let err = l.check(user).expect_err("the fourth is over budget");
        assert_eq!(err.code, ErrorCode::RateLimited);
        assert_eq!(err.code.http_status(), 429);
    }

    #[test]
    fn one_users_budget_is_not_anothers() {
        // The point of keying on the user rather than the address.
        let l = Limiter::new(2);
        let a = UserId::new();
        let b = UserId::new();
        l.check(a).expect("a's first");
        l.check(a).expect("a's second");
        assert!(l.check(a).is_err(), "a is spent");
        l.check(b).expect("b is untouched");
        l.check(b).expect("b's second");
    }

    #[test]
    fn shrinking_does_not_hand_back_a_spent_budget() {
        // `retain_recent` keeps anything still rate-limited, so calling it
        // must not become a way to reset the counter.
        let l = Limiter::new(1);
        let user = UserId::new();
        l.check(user).expect("first");
        l.shrink();
        assert!(l.check(user).is_err(), "still spent after a shrink");
    }
}
