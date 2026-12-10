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
pub mod outputs;
pub mod ratelimit;
pub mod routes;
pub mod sse;
pub mod state;

pub use state::{AppState, ServerConfig};

use axum::Router;
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use quarry_core::{ErrorCode, QuarryError};
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::error::ApiError;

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
        .route("/api/runs", get(routes::runs::list))
        .route("/api/runs/{id}", get(routes::runs::detail))
        .route("/api/runs/{id}/cancel", post(routes::runs::cancel))
        .route("/api/runs/{id}/export", get(routes::runs::export))
        .route("/api/runs/{id}/feedback", post(routes::runs::feedback))
        .route("/api/actions", get(routes::actions::list))
        .route("/api/outputs", get(routes::outputs::list))
        .route("/api/actions/{id}/approve", post(routes::actions::approve))
        .route("/api/actions/{id}/reject", post(routes::actions::reject))
        .route(
            "/api/verified",
            get(routes::verified::list).post(routes::verified::create),
        )
        .route("/api/verified/{id}", delete(routes::verified::remove))
        .route("/api/usage", get(routes::usage::usage))
        // Inner, so it runs after `require_auth` has put the `Identity` in
        // place: a per-user limit needs to know which user.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            ratelimit::enforce,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ));

    Router::new()
        .merge(public)
        .merge(private)
        .layer(CompressionLayer::new())
        .layer(cors(&state.config.server.cors_origins))
        // A question is a few hundred bytes; a CSV upload is the only large
        // body, and it has its own cap.
        .layer(RequestBodyLimitLayer::new(32 * 1024 * 1024))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Cross-origin access, limited to the origins an operator named.
///
/// With none named — the default — this allows nothing: no
/// `Access-Control-Allow-Origin` header is sent, so a browser refuses to hand
/// any response to another site. That is the right default because the bundle
/// is served from this same origin in production, so the app itself never
/// makes a cross-origin request.
///
/// This used to be `CorsLayer::permissive()`, which reflected the same
/// reasoning — nobody needs CORS, so allowing everyone is harmless — and the
/// reasoning was close enough to be worth stating precisely. Tokens live in
/// `localStorage`, which is per-origin, so another site could not read one and
/// could not make an authenticated request. What it could do is reach the
/// public endpoints from a visitor's browser and read the responses: login
/// and register, from any number of residential IPs. That is worth closing,
/// and `cors_origins` promised it was closed.
fn cors(origins: &[String]) -> CorsLayer {
    let allowed: Vec<axum::http::HeaderValue> = origins
        .iter()
        // Already rejected by `Config::validate`; a value that still fails to
        // parse here is dropped rather than silently widening anything.
        .filter_map(|o| axum::http::HeaderValue::from_str(o).ok())
        .collect();

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
        ])
}

/// Build the router and serve the web bundle from `dir`.
///
/// Same origin as the API, which is what lets the frontend use relative paths
/// and means there is no CORS configuration to get wrong on an on-premise
/// deployment.
///
/// Unmatched paths fall back to `index.html` rather than 404, because the
/// router is client-side: a user who reloads on `/runs` must get the app, not
/// a not-found page. Paths under `/api` are already matched above, so this
/// cannot swallow a real 404 from the API.
pub fn app_with_web(state: AppState, dir: impl AsRef<std::path::Path>) -> Router {
    let dir = dir.as_ref();
    let index = dir.join("index.html");
    let spa = ServeDir::new(dir).fallback(ServeFile::new(index));

    app(state).fallback(move |req: axum::extract::Request| {
        let spa = spa.clone();
        async move {
            // An unmatched path under /api is a missing route, NOT a page the
            // client router should handle. Without this, a call to an
            // endpoint that does not exist gets index.html with a 200, the
            // client tries to parse HTML as JSON, and the screen sits on its
            // loading skeleton forever with nothing in the console.
            //
            // That is not hypothetical: it is how a missing `GET /api/runs`
            // reached a browser looking like a successful request.
            if req.uri().path().starts_with("/api/") {
                return ApiError(
                    QuarryError::new(ErrorCode::NotFound).param("path", req.uri().path()),
                )
                .into_response();
            }
            match tower::ServiceExt::oneshot(spa, req).await {
                Ok(response) => response.into_response(),
                // `ServeDir`'s error type is `Infallible`, so there is no
                // value `e` could hold and this arm cannot be entered.
                // `match e {}` says that, where building an error response
                // claimed the opposite — rustc 1.100 reports the dead
                // construction as `unreachable_code`, which CI turns into an
                // error through `RUSTFLAGS: -D warnings`.
                Err(e) => match e {},
            }
        }
    })
}
