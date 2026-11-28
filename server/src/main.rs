//! Usage:
//!   localbeat-server [config.toml]   (default: ./localbeat-server.toml)
//!   localbeat-server retag <MUSIC>   (reads JSONL tag updates on stdin)
//!   localbeat-server remove <MUSIC>  (reads song paths on stdin)
//!   localbeat-server people …        (devices: sudo localbeat-people …)

use anyhow::Result;
use localbeat_server::{AppState, config, rescan, router};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("retag") {
        return localbeat_server::retag::cli(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("people") {
        std::process::exit(localbeat_server::people::cli(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("remove") {
        return localbeat_server::remove::cli(&args[1..]);
    }
    serve(args.first().cloned().unwrap_or_else(|| "localbeat-server.toml".into()))
}

#[tokio::main]
async fn serve(path: String) -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,lofty=error".into()),
    ).init();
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
