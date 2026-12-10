//! The HTTP API.
//!
//! Three things shape every handler here:
//!
//! * **the tenant comes from the token, never from the request body** — a
//!   workspace id in a path or payload is checked against the caller's
//!   membership, so one workspace cannot name another's
//! * **errors go out as `{ code, params }`** — the backend never builds a
//!   user-facing sentence, which is what keeps en-US and vi-VN in step
//! * **a run streams** — the agent's event stream is forwarded as SSE
//!   unchanged, so the browser, the trace and the eval runner all read the
//!   same events

pub mod auth;
pub mod error;
pub mod routes;
pub mod sse;
pub mod state;

pub use state::{AppState, ServerConfig};

use axum::Router;
use axum::routing::{delete, get, post};
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;

/// Build the router. Split out so tests can mount it on an ephemeral port.
pub fn app(state: AppState) -> Router {
    let public = Router::new()
        .route("/health", get(routes::health::health))
        .route("/api/auth/login", post(routes::auth::login))
        .route("/api/auth/register", post(routes::auth::register));

    let private = Router::new()
        .route("/api/me", get(routes::auth::me))
        .route("/api/workspaces", get(routes::workspaces::list))
        .route(
            "/api/sources",
            get(routes::sources::list).post(routes::sources::create),
        )
        .route(
            "/api/sources/{id}",
            get(routes::sources::detail).delete(routes::sources::remove),
        )
        .route("/api/sources/{id}/test", post(routes::sources::test))
        .route("/api/sources/{id}/sync", post(routes::sources::sync))
        .route("/api/sources/{id}/schema", get(routes::sources::schema))
        .route(
            "/api/sources/{id}/schema/{table}/{column}",
            post(routes::sources::annotate_column),
        )
        .route("/api/conversations", get(routes::runs::conversations))
        .route("/api/ask", post(routes::runs::ask))
        .route("/api/runs/{id}", get(routes::runs::detail))
        .route("/api/runs/{id}/cancel", post(routes::runs::cancel))
        .route("/api/runs/{id}/export", get(routes::runs::export))
        .route("/api/runs/{id}/feedback", post(routes::runs::feedback))
        .route("/api/actions", get(routes::actions::list))
        .route("/api/actions/{id}/approve", post(routes::actions::approve))
        .route("/api/actions/{id}/reject", post(routes::actions::reject))
        .route(
            "/api/verified",
            get(routes::verified::list).post(routes::verified::create),
        )
        .route("/api/verified/{id}", delete(routes::verified::remove))
        .route("/api/usage", get(routes::usage::usage))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ));

    Router::new()
        .merge(public)
        .merge(private)
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        // A question is a few hundred bytes; a CSV upload is the only large
        // body, and it has its own cap.
        .layer(RequestBodyLimitLayer::new(32 * 1024 * 1024))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
