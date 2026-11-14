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
    /// Who can log in; replaced by [AppState::reload_logins].
    pub logins: RwLock<Arc<Vec<config::User>>>,
    pub catalogue: RwLock<Arc<Catalogue>>,
    pub converter: Arc<opus::Converter>,
    converting: AtomicBool,
}

impl AppState {
    /// An empty catalogue until the first [rescan].
    pub fn new(config: config::Config) -> Result<Arc<AppState>> {
        let converter = Arc::new(opus::Converter::new(&config.cache, config.workers())?);
        let logins = config.logins();
        tracing::info!("logins: {}", names(&logins));
        Ok(Arc::new(AppState {
            logins: RwLock::new(Arc::new(logins)),
            catalogue: RwLock::new(Arc::new(Catalogue::default())),
            converter,
            converting: AtomicBool::new(false),
            config,
        }))
    }

    /// Reads the logins again (the people folder may have changed).
    pub fn reload_logins(&self) {
        let logins = self.config.logins();
        tracing::info!("logins reloaded: {}", names(&logins));
        *self.logins.write().unwrap() = Arc::new(logins);
    }
}

fn names(logins: &[config::User]) -> String {
    if logins.is_empty() {
        return "none".into();
    }
    logins.iter().map(|u| u.name.as_str()).collect::<Vec<_>>().join(", ")
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/rest/{method}", get(subsonic::handle).post(subsonic::handle))
        .layer(axum::middleware::from_fn(log_request))
        .with_state(state)
}

/// One log line per request: method, a few harmless parameters, status and
/// time to the response headers (not the whole download). Never the whole
/// query: Subsonic logins travel in it (`t`/`s`, or even `p`, the password).
/// Covers at debug level: browsing asks for hundreds.
async fn log_request(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    const SHOWN: [&str; 6] = ["u", "id", "type", "format", "maxBitRate", "query"];
    let started = std::time::Instant::now();
    let method = req.uri().path().trim_start_matches("/rest/").trim_end_matches(".view").to_string();
    let query: Vec<&str> = req.uri().query().unwrap_or("").split('&').collect();
    let params: Vec<String> = SHOWN
        .iter()
        .filter_map(|k| query.iter().find(|kv| kv.split('=').next() == Some(*k)))
        .map(|kv| kv.to_string())
        .collect();
    let range = req.headers().get(axum::http::header::RANGE).and_then(|v| v.to_str().ok()).map(|r| format!(" range={r}"));
    let response = next.run(req).await;
    let line = format!(
        "{method} {} -> {} {}ms{}",
        params.join(" "),
        response.status().as_u16(),
        started.elapsed().as_millis(),
        range.unwrap_or_default()
    );
    if method == "getCoverArt" {
        tracing::debug!(target: "localbeat_server::http", "{line}");
    } else {
        tracing::info!(target: "localbeat_server::http", "{line}");
    }
    response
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
