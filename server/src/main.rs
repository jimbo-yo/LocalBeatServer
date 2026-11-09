//! LocalBeat's own music server: the OpenSubsonic subset LocalBeat uses, for a
//! Raspberry Pi or a desktop computer, serving a FLAC library as 160 kbps Opus.
//! See ../CLAUDE.md.
//!
//! Usage: localbeat-server [config.toml]   (default: ./localbeat-server.toml)

mod config;
mod library;
mod opus;
mod subsonic;

use anyhow::Result;
use axum::Router;
use axum::routing::get;
use library::Catalogue;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

pub struct AppState {
    pub config: config::Config,
    pub catalogue: RwLock<Arc<Catalogue>>,
    pub converter: Arc<opus::Converter>,
    converting: AtomicBool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,lofty=error".into()),
    ).init();
    let path = std::env::args().nth(1).unwrap_or_else(|| "localbeat-server.toml".into());
    let config = config::Config::load(path.as_ref())?;
    let converter = Arc::new(opus::Converter::new(&config.cache, config.workers())?);
    let state = Arc::new(AppState {
        catalogue: RwLock::new(Arc::new(Catalogue::default())),
        converter,
        converting: AtomicBool::new(false),
        config,
    });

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

    let app = Router::new()
        .route("/rest/{method}", get(subsonic::handle).post(subsonic::handle))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(state.config.listen).await?;
    tracing::info!("listening on http://{}", state.config.listen);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn rescan(state: &Arc<AppState>) {
    let started = std::time::Instant::now();
    let previous = state.catalogue.read().unwrap().clone();
    let libraries = state.config.libraries.clone();
    let Ok(cat) = tokio::task::spawn_blocking(move || library::scan(&libraries, Some(&previous))).await else { return };
    let changed = {
        let old = state.catalogue.read().unwrap();
        old.songs.len() != cat.songs.len()
            || cat.songs.values().any(|s| old.songs.get(&s.id).is_none_or(|o| o.modified != s.modified || o.size != s.size))
    };
    let cat = Arc::new(cat);
    *state.catalogue.write().unwrap() = cat.clone();
    if !changed {
        return;
    }
    tracing::info!(
        "library: {} albums, {} songs ({:.1}s)",
        cat.albums.len(), cat.songs.len(), started.elapsed().as_secs_f32()
    );
    state.converter.prune(&cat);
    if !state.converting.swap(true, Ordering::SeqCst) {
        let state = state.clone();
        tokio::spawn(async move {
            state.converter.clone().convert_library(cat).await;
            state.converting.store(false, Ordering::SeqCst);
        });
    }
}
