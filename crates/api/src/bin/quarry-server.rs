//! The server binary.
//!
//! Reads `config.yaml` for models and limits, and the environment for secrets.
//! Migrations run at start-up, so a fresh container with an empty database
//! comes up ready rather than needing a separate step nobody remembers.

use std::sync::Arc;

use quarry_api::{AppState, ServerConfig, app, app_with_web};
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

    // Two structs are called `ServerConfig`: this one, read from the
    // environment because it holds secrets, and `config.server`, read from
    // the file. Both declared `bind`, and only the environment's was ever
    // used — so `bind:` in config.yaml parsed, validated and did nothing.
    // The file owns it now, since a listen address is not a secret, and the
    // variable stays as the override a container needs.
    let bind = std::env::var("QUARRY_BIND").unwrap_or_else(|_| config.server.bind.clone());
    // Read here too: `config` is moved into the state below.
    let web_dir = std::env::var("QUARRY_WEB_DIR").unwrap_or_else(|_| config.server.web_dir.clone());
    let state = AppState::new(server, config).await?;

    // Idempotent, and it means `docker compose up` on an empty volume works.
    sqlx::migrate!("../../migrations").run(&state.db).await?;
    tracing::info!("migrations are up to date");

    // The rate limiter keeps a cell per user id it has seen. Sweeping it is
    // what makes that bounded over a server's whole life rather than over a
    // deployment's. Here and not in `AppState::new`, so a test building a
    // state does not leave a timer behind.
    {
        let limiter = state.limiter.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                tick.tick().await;
                limiter.shrink();
            }
        });
    }

    // Serves the built frontend when it is there, which is how the Docker
    // image ships: one process, one port, and no reverse proxy to configure
    // for an on-premise install.
    // Same again: `web_dir:` in config.yaml had no reader at all.
    let router = if std::path::Path::new(&web_dir).join("index.html").is_file() {
        tracing::info!(dir = %web_dir, "serving the web bundle");
        app_with_web(state, &web_dir)
    } else {
        tracing::info!(dir = %web_dir, "no web bundle there; serving the API alone");
        app(state)
    };

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, "quarry is listening");

    axum::serve(listener, router)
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
