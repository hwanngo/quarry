//! The server binary.
//!
//! Reads `config.yaml` for models and limits, and the environment for secrets.
//! Migrations run at start-up, so a fresh container with an empty database
//! comes up ready rather than needing a separate step nobody remembers.

use std::sync::Arc;

use quarry_api::{AppState, ServerConfig, app};
use quarry_core::Config;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("QUARRY_LOG")
                .unwrap_or_else(|_| EnvFilter::new("info,quarry=debug,sqlx=warn")),
        )
        .with_target(true)
        .init();

    let config_path = std::env::var("QUARRY_CONFIG").unwrap_or_else(|_| "config.yaml".to_string());
    let config = Arc::new(Config::load(&config_path)?);
    tracing::info!(
        config = %config_path,
        models = config.models.len(),
        offline_only = config.guardrails.offline_only,
        "loaded configuration"
    );

    let server = ServerConfig::from_env()?;
    let bind = server.bind.clone();
    let state = AppState::new(server, config).await?;

    // Idempotent, and it means `docker compose up` on an empty volume works.
    sqlx::migrate!("../../migrations").run(&state.db).await?;
    tracing::info!("migrations are up to date");

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, "quarry is listening");

    axum::serve(listener, app(state))
        // Finish in-flight requests on SIGTERM rather than cutting a user's
        // answer off mid-stream during a rolling deploy.
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!("received Ctrl+C, shutting down"),
        () = terminate => tracing::info!("received SIGTERM, shutting down"),
    }
}
