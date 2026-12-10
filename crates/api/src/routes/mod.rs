//! Request handlers, one module per resource.

pub mod actions;
pub mod auth;
pub mod health;
pub mod outputs;
pub mod runs;
pub mod sources;
pub mod usage;
pub mod verified;
pub mod workspaces;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use quarry_core::{ErrorCode, QuarryError};

use crate::auth::Identity;
use crate::error::ApiError;

/// Extractor for the caller's identity.
///
/// `require_auth` put it in the extensions, so reaching a handler without one
/// means the route was mounted outside the authenticated layer — a wiring bug,
/// not a request problem.
impl<S: Send + Sync> FromRequestParts<S> for Identity {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<Identity>().cloned().ok_or_else(|| {
            ApiError(
                QuarryError::new(ErrorCode::Internal)
                    .detail("this route is mounted outside the authenticated layer"),
            )
        })
    }
}
