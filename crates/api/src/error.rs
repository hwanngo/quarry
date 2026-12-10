//! Turning a `QuarryError` into an HTTP response.
//!
//! The status and the body both come from the error's own code, so there is no
//! second mapping table to drift from. The body is `{ code, params, detail? }`
//! — the frontend renders the sentence, in whichever language it is in.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use quarry_core::{ErrorCode, QuarryError};
use serde::Serialize;

/// Wrapper so `QuarryError` can be a handler's error type.
#[derive(Debug)]
pub struct ApiError(pub QuarryError);

impl From<QuarryError> for ApiError {
    fn from(e: QuarryError) -> Self {
        Self(e)
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        Self(match e {
            sqlx::Error::RowNotFound => QuarryError::new(ErrorCode::NotFound),
            other => QuarryError::new(ErrorCode::Internal).detail(other),
        })
    }
}

#[derive(Debug, Serialize)]
struct Body {
    code: &'static str,
    params: std::collections::BTreeMap<String, String>,
    /// Technical text for the developer console and the trace. Not shown to
    /// the user as the error message.
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

        // A 500 means we broke something: log it with the detail, and do not
        // hand the detail to the caller, which can leak a connection string.
        let detail = if status.is_server_error() {
            tracing::error!(code = %self.0.code.as_str(), detail = ?self.0.detail, "request failed");
            None
        } else {
            self.0.detail.clone()
        };

        (
            status,
            Json(Body {
                code: self.0.code.as_str(),
                params: self.0.params.clone(),
                detail,
            }),
        )
            .into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::err;

    fn body_of(e: ApiError) -> (StatusCode, serde_json::Value) {
        let r = e.into_response();
        let status = r.status();
        let bytes = futures::executor::block_on(async {
            axum::body::to_bytes(r.into_body(), 64 * 1024)
                .await
                .unwrap()
        });
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[test]
    fn the_frontend_gets_a_code_and_params_not_a_sentence() {
        let (status, body) = body_of(ApiError(err!(
            SqlTableNotAllowed,
            table = "payroll",
            allowed = "orders"
        )));
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "SQL_TABLE_NOT_ALLOWED");
        assert_eq!(body["params"]["table"], "payroll");
        // No `message`: a sentence here would be English-only.
        assert!(body.get("message").is_none());
    }

    #[test]
    fn a_guardrail_refusal_is_never_a_500() {
        for code in [
            ErrorCode::SqlWriteBlocked,
            ErrorCode::SqlFunctionBlocked,
            ErrorCode::SqlTableNotAllowed,
            ErrorCode::ApprovalRequired,
            ErrorCode::WriteTargetNotAllowed,
        ] {
            let (status, _) = body_of(ApiError(QuarryError::new(code)));
            assert!(!status.is_server_error(), "{code:?} answered {status}");
        }
    }

    #[test]
    fn a_server_fault_does_not_hand_its_detail_to_the_caller() {
        // The detail of a 500 is usually a driver message, which can carry a
        // connection string.
        let (status, body) = body_of(ApiError(
            QuarryError::new(ErrorCode::Internal)
                .detail("postgres://quarry:hunter2@db.internal:5432/prod"),
        ));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.get("detail").is_none(), "{body}");
    }

    #[test]
    fn a_missing_row_is_a_404_rather_than_a_crash() {
        let (status, body) = body_of(ApiError::from(sqlx::Error::RowNotFound));
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["code"], "NOT_FOUND");
    }

    #[test]
    fn a_failed_query_keeps_the_message_that_would_let_someone_fix_it() {
        let (status, body) = body_of(ApiError(
            QuarryError::new(ErrorCode::QueryFailed).detail("column \"totl\" does not exist"),
        ));
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "the query was wrong, not the server"
        );
        assert_eq!(body["detail"], "column \"totl\" does not exist");
    }
}
