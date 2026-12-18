//! Usage:
//!   localbeat-server [config.toml]       (default: ./localbeat-server.toml, or LOCALBEAT_* env vars)
//!   localbeat-server healthcheck [URL]   (exits 0 when /healthz answers 200 OK)
//!   localbeat-server retag <MUSIC>       (reads JSONL tag updates on stdin)
//!   localbeat-server remove <MUSIC>      (reads song paths on stdin)
//!   localbeat-server people …            (devices: sudo localbeat-people …)
//!   localbeat-server fmp4 <FILE>         (the file as stream?format=fmp4 sends it, on stdout)

use anyhow::Result;
use localbeat_server::{AppState, config, rescan, router};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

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
    if args.first().map(String::as_str) == Some("fmp4") {
        return localbeat_server::fmp4::cli(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("healthcheck") {
        let url = args
            .get(1)
            .cloned()
            .or_else(|| std::env::var("LOCALBEAT_HEALTH_URL").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "http://127.0.0.1:4533/healthz".to_string());
        std::process::exit(if run_healthcheck(&url) { 0 } else { 1 });
    }
    serve(args.first().map(String::as_str))
}

fn run_healthcheck(url: &str) -> bool {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, format!("/{p}")),
        None => (rest, "/healthz".to_string()),
    };
    let timeout = Duration::from_secs(3);
    let Ok(mut stream) = TcpStream::connect(host_port) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 256];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines().next().is_some_and(|l| l.contains(" 200 "))
}

#[tokio::main]
async fn serve(path: Option<&str>) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,lofty=error".into()),
        )
        .init();
    let cfg = config::Config::load_with_env(path.map(Path::new))?;
    let state = AppState::new(cfg)?;

    // Scan, then keep rescanning; convert whatever is new each time.
    tokio::spawn({
        let state = state.clone();
        async move {
            loop {
                rescan(&state).await;
                tokio::time::sleep(Duration::from_secs(state.config.rescan_minutes.max(1) * 60)).await;
            }
        }
    });

    // Cross-platform live login/users reload so multiple replicas and Windows
    // desktop servers pick up added/revoked devices without SIGHUP.
    tokio::spawn({
        let state = state.clone();
        async move {
            let mut last = state.config.logins_fingerprint();
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let cur = state.config.logins_fingerprint();
                if cur != last {
                    last = cur;
                    state.reload_logins();
                }
            }
        }
    });

    // SIGHUP (systemctl reload): read the logins again immediately.
    #[cfg(unix)]
    tokio::spawn({
        let state = state.clone();
        async move {
            let Ok(mut hangup) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
            else {
                return;
            };
            while hangup.recv().await.is_some() {
                state.reload_logins();
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(state.config.listen).await?;
    tracing::info!("listening on http://{}", state.config.listen);
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutting down");
}
