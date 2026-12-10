//! Errors carry a stable machine code so the API can hand the frontend
//! `{ code, params }` and let it localise the sentence. The backend never
//! builds a user-facing sentence itself — that rule is what makes en-US and
//! vi-VN stay in step.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

pub type Result<T, E = QuarryError> = std::result::Result<T, E>;

/// Stable identifiers for everything that can go wrong. Never renamed once
/// shipped: the frontend's locale files key off these strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    // --- configuration ---
    ConfigInvalid,
    ModelNotConfigured,
    MissingApiKey,

    // --- model gateway ---
    ProviderUnavailable,
    ProviderRateLimited,
    ProviderBadResponse,
    ContextWindowExceeded,
    TokenBudgetExceeded,
    /// The model stopped without text and without calling a tool.
    ///
    /// Usually the output budget running out before any prose was produced —
    /// on a reasoning model, spent inside the reasoning, which never reaches
    /// `content`. Distinct from a bad response because the reply was
    /// well-formed; it just said nothing.
    ModelSaidNothing,
    /// An operator's own guardrail refused this. Its `hook` and `reason`
    /// params say which rule and why — the backend never writes the
    /// sentence, and a refusal nobody can trace to a rule is useless.
    BlockedByHook,
    /// A guardrail could not reach a verdict — it crashed, timed out, or
    /// said something unreadable — and is configured to deny when that
    /// happens. Distinct from `BlockedByHook`: nothing was decided about
    /// the request, so this is an operator's problem, not the user's.
    HookFailed,

    // --- sql guardrails ---
    SqlParseFailed,
    SqlMultipleStatements,
    SqlWriteBlocked,
    SqlFunctionBlocked,
    SqlTableNotAllowed,
    SqlColumnSensitive,
    SqlTimeout,
    SqlRowLimitExceeded,

    // --- connectors ---
    SourceNotFound,
    SourceUnreachable,
    SourceAuthFailed,
    QueryFailed,
    FileNotFound,
    FileFormatUnsupported,

    // --- agent ---
    StepLimitReached,
    ToolNotFound,
    ToolInputInvalid,
    ToolDenied,
    ApprovalRequired,
    ApprovalRejected,
    ApprovalExpired,
    RunCancelled,
    WallClockExceeded,
    /// The model asked to write somewhere no one configured as writable.
    WriteTargetNotAllowed,
    /// Too many rows for a person to meaningfully review before approving.
    WriteTooLarge,
    /// This connector cannot write at all.
    WriteNotSupported,
    /// Retrieval found nothing to put in the prompt.
    NoSchemaIndexed,

    // --- api ---
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    ValidationFailed,
    RateLimited,
    Internal,
}

impl ErrorCode {
    /// HTTP status to answer with. Kept next to the code so the API layer has
    /// no second mapping table to drift from.
    pub fn http_status(self) -> u16 {
        use ErrorCode::*;
        match self {
            Unauthorized => 401,
            Forbidden
            | SqlTableNotAllowed
            | SqlColumnSensitive
            | ToolDenied
            | WriteTargetNotAllowed
            | WriteNotSupported => 403,
            NotFound | SourceNotFound | FileNotFound | ToolNotFound | NoSchemaIndexed => 404,
            Conflict | ApprovalRejected | ApprovalExpired | ApprovalRequired | RunCancelled => {
                409
            }
            ValidationFailed
            | ToolInputInvalid
            | SqlParseFailed
            | SqlMultipleStatements
            | SqlWriteBlocked
            | SqlFunctionBlocked
            | FileFormatUnsupported
            | ConfigInvalid
            | ModelNotConfigured
            | MissingApiKey
            | WriteTooLarge
            // The query was wrong, not the server. Classifying this as a 500
            // would also hide the driver's message, which is the one thing
            // that lets the caller or the agent fix it.
            | QueryFailed
            | SqlRowLimitExceeded => 422,
            // A deployment's own rule said no. The request was understood
            // and refused, which is what 403 means.
            BlockedByHook => 403,
            // Nothing was decided: the guardrail itself is broken, and that
            // is the operator's fault, not the caller's.
            HookFailed => 500,
            RateLimited | ProviderRateLimited => 429,
            // The prompt did not fit. A payload problem, not a fault.
            ContextWindowExceeded => 413,
            // We are the client of the model; a bad reply from it is a
            // gateway error, not ours.
            ProviderBadResponse | ModelSaidNothing => 502,
            SqlTimeout | WallClockExceeded => 504,
            ProviderUnavailable | SourceUnreachable | SourceAuthFailed => 502,
            _ => 500,
        }
    }

    pub fn as_str(self) -> &'static str {
        // Round-trips through the serde rename so there is one spelling only.
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(s)) => Box::leak(s.into_boxed_str()),
            _ => "INTERNAL",
        }
    }

    /// `true` when retrying the same request might succeed.
    pub fn is_transient(self) -> bool {
        use ErrorCode::*;
        matches!(
            self,
            ProviderUnavailable
                | ProviderRateLimited
                | SourceUnreachable
                | RateLimited
                | SqlTimeout
        )
    }
}

/// The one error type crossing crate boundaries.
///
/// `params` holds the values the frontend interpolates into its translated
/// string (table name, limit, elapsed ms…). `detail` is for logs and for
/// handing a query error back to the model so it can fix its own SQL — it is
/// never shown raw to an end user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarryError {
    pub code: ErrorCode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl QuarryError {
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code,
            params: BTreeMap::new(),
            detail: None,
        }
    }

    /// Add a value the localised message can interpolate.
    pub fn param(mut self, key: impl Into<String>, value: impl fmt::Display) -> Self {
        self.params.insert(key.into(), value.to_string());
        self
    }

    /// Add developer-facing detail. Shown in logs, traces, and to the model
    /// during self-repair — not in the UI.
    pub fn detail(mut self, detail: impl fmt::Display) -> Self {
        self.detail = Some(detail.to_string());
        self
    }

    pub fn http_status(&self) -> u16 {
        self.code.http_status()
    }

    pub fn is_transient(&self) -> bool {
        self.code.is_transient()
    }

    /// What the model is allowed to see when we ask it to repair a failed call.
    /// What the agent hands back to the model so it can repair its own call.
    ///
    /// Params are included, not just the code: `SQL_TABLE_NOT_ALLOWED` alone
    /// tells the model nothing, while `allowed=orders, products` tells it what
    /// to write instead. The same goes for an invented tool name — without the
    /// real list, the model can only guess again.
    pub fn for_model(&self) -> String {
        let mut s = self.code.as_str().to_string();
        if !self.params.is_empty() {
            let joined = self
                .params
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            s.push_str(&format!(" ({joined})"));
        }
        if let Some(d) = &self.detail {
            s.push_str(": ");
            s.push_str(d);
        }
        s
    }
}

impl fmt::Display for QuarryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code.as_str())?;
        if !self.params.is_empty() {
            let joined = self
                .params
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            write!(f, " ({joined})")?;
        }
        if let Some(d) = &self.detail {
            write!(f, ": {d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for QuarryError {}

impl From<ErrorCode> for QuarryError {
    fn from(code: ErrorCode) -> Self {
        Self::new(code)
    }
}

impl From<serde_json::Error> for QuarryError {
    fn from(e: serde_json::Error) -> Self {
        QuarryError::new(ErrorCode::ValidationFailed).detail(e)
    }
}

/// Shorthand: `err!(SqlWriteBlocked, statement = "DELETE")`.
#[macro_export]
macro_rules! err {
    ($code:ident) => { $crate::QuarryError::new($crate::ErrorCode::$code) };
    ($code:ident, $($k:ident = $v:expr),+ $(,)?) => {{
        let e = $crate::QuarryError::new($crate::ErrorCode::$code);
        $(let e = e.param(stringify!($k), $v);)+
        e
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_serialises_as_screaming_snake() {
        assert_eq!(ErrorCode::SqlWriteBlocked.as_str(), "SQL_WRITE_BLOCKED");
        assert_eq!(ErrorCode::ApprovalRequired.as_str(), "APPROVAL_REQUIRED");
    }

    #[test]
    fn nothing_the_caller_did_wrong_is_reported_as_our_fault() {
        // A 500 is logged as a fault and has its detail withheld, so a code
        // that lands there by accident both misleads and hides the one
        // message that would have helped.
        for code in [
            ErrorCode::QueryFailed,
            ErrorCode::SqlRowLimitExceeded,
            ErrorCode::ContextWindowExceeded,
            ErrorCode::ProviderBadResponse,
            ErrorCode::ApprovalRequired,
            ErrorCode::RunCancelled,
            ErrorCode::NoSchemaIndexed,
            ErrorCode::WriteTargetNotAllowed,
            ErrorCode::WriteNotSupported,
            ErrorCode::WriteTooLarge,
        ] {
            assert!(
                code.http_status() < 500 || code.http_status() == 502,
                "{code:?} answers {}",
                code.http_status()
            );
        }
    }

    #[test]
    fn guardrail_errors_are_not_server_faults() {
        // A blocked write is the user's or model's doing, never a 500.
        assert_eq!(ErrorCode::SqlWriteBlocked.http_status(), 422);
        assert_eq!(ErrorCode::SqlTableNotAllowed.http_status(), 403);
        assert_eq!(ErrorCode::Internal.http_status(), 500);
    }

    #[test]
    fn params_reach_the_frontend_not_a_sentence() {
        let e = err!(SqlRowLimitExceeded, limit = 1000, got = 5000);
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["code"], "SQL_ROW_LIMIT_EXCEEDED");
        assert_eq!(json["params"]["limit"], "1000");
        // No human-readable sentence is serialised: the UI owns the wording.
        assert!(json.get("message").is_none());
    }

    #[test]
    fn transient_codes_are_the_retryable_ones() {
        assert!(ErrorCode::ProviderRateLimited.is_transient());
        assert!(!ErrorCode::SqlWriteBlocked.is_transient());
    }
}
