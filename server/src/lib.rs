//! LocalBeat's own music server: the OpenSubsonic subset LocalBeat uses, for a
//! Raspberry Pi or a desktop computer, serving a FLAC library as 160 kbps Opus.
//! See ../CLAUDE.md. The binary (`main.rs`) only loads the settings and serves;
//! everything else is here so the tests can drive it.

pub mod config;
pub mod library;
pub mod opus;
pub mod subsonic;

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

impl AppState {
    /// An empty catalogue until the first [rescan].
    pub fn new(config: config::Config) -> Result<Arc<AppState>> {
        let converter = Arc::new(opus::Converter::new(&config.cache, config.workers())?);
        Ok(Arc::new(AppState {
            catalogue: RwLock::new(Arc::new(Catalogue::default())),
            converter,
            converting: AtomicBool::new(false),
            config,
        }))
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/rest/{method}", get(subsonic::handle).post(subsonic::handle))
        .with_state(state)
}

/// Scans the libraries (reusing unchanged songs) and, if anything changed,
/// drops stale Opus copies and converts what's new in the background.
pub async fn rescan(state: &Arc<AppState>) {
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
