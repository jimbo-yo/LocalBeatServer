//! Usage: localbeat-server [config.toml]   (default: ./localbeat-server.toml)

use anyhow::Result;
use localbeat_server::{AppState, config, rescan, router};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,lofty=error".into()),
    ).init();
    let path = std::env::args().nth(1).unwrap_or_else(|| "localbeat-server.toml".into());
    let state = AppState::new(config::Config::load(path.as_ref())?)?;

    // Scan, then keep rescanning; convert whatever is new each time.
    tokio::spawn({
        let state = state.clone();
        async move {
            loop {
                rescan(&state).await;
                tokio::time::sleep(std::time::Duration::from_secs(state.config.rescan_minutes.max(1) * 60)).await;
            }
        }
    });

    // SIGHUP (systemctl reload): read the logins again.
    tokio::spawn({
        let state = state.clone();
        async move {
            let Ok(mut hangup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) else { return };
            while hangup.recv().await.is_some() {
                state.reload_logins();
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(state.config.listen).await?;
    tracing::info!("listening on http://{}", state.config.listen);
    axum::serve(listener, router(state)).await?;
    Ok(())
}
