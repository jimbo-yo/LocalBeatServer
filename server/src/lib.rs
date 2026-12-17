//! LocalBeat's own music server: the OpenSubsonic subset LocalBeat uses, for a
//! Raspberry Pi or a desktop computer, serving a FLAC library as 160 kbps Opus.
//! See ../CLAUDE.md. The binary (`main.rs`) only loads the settings and serves;
//! everything else is here so the tests can drive it.

pub mod clock;
pub mod config;
pub mod fmp4;
pub mod fs_store;
pub mod index;
pub mod kept;
pub mod layout;
pub mod library;
pub mod logins;
pub mod lyrics;
pub mod opus;
pub mod people;
pub mod playlists;
pub mod remove;
pub mod retag;
pub mod soundfonts;
pub mod stamp;
pub mod status;
pub mod subsonic;
pub mod tags;
pub mod wav;

use anyhow::Result;
use axum::Router;
use axum::extract::State;
use axum::routing::get;
use library::Catalogue;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

pub struct AppState {
    pub config: config::Config,
    /// The music folder and its library folders.
    pub layout: layout::Layout,
    /// Who can log in and whose devices they are; replaced as a whole by
    /// [AppState::reload_logins].
    logins: RwLock<Arc<logins::Logins>>,
    pub playlists: playlists::Store,
    pub kept: kept::Store,
    pub soundfonts: soundfonts::Store,
    pub catalogue: RwLock<Arc<Catalogue>>,
    pub converter: Arc<opus::Converter>,
    converting: AtomicBool,
    /// A scan is running ([rescan]).
    scanning: AtomicBool,
    /// Someone asked for a scan while one was running: run another after it,
    /// so files that arrived mid-scan (a pushed album) aren't missed.
    scan_again: AtomicBool,
    /// Force re-reading every file's tags on the next scan (`startScan?full=true`).
    scan_full: AtomicBool,
    /// When the last scan finished.
    last_scan: RwLock<Option<std::time::SystemTime>>,
    /// When the server started (getServerStatus).
    pub started: std::time::Instant,
}

impl AppState {
    /// An empty catalogue until the first [rescan].
    pub fn new(config: config::Config) -> Result<Arc<AppState>> {
        let layout = config.layout()?;
        let converter = Arc::new(opus::Converter::with_options(
            &config.cache,
            config.workers(),
            config.prune_cache,
            Duration::from_secs(config.cache_prune_grace_secs),
        )?);
        let logins = logins::Logins::new(config.logins(), config.users());
        tracing::info!("logins: {}", names(&logins));
        let ro = config.read_only_state;
        let playlists = playlists::Store::open_mode(config.playlists_dir().as_deref(), ro)?;
        let kept = kept::Store::open_mode(config.kept_dir().as_deref(), ro)?;
        let soundfonts = soundfonts::Store::open_mode(config.soundfonts_dir().as_deref(), ro)?;
        Ok(Arc::new(AppState {
            layout,
            logins: RwLock::new(Arc::new(logins)),
            playlists,
            kept,
            soundfonts,
            catalogue: RwLock::new(Arc::new(Catalogue::default())),
            converter,
            converting: AtomicBool::new(false),
            scanning: AtomicBool::new(false),
            scan_again: AtomicBool::new(false),
            scan_full: AtomicBool::new(false),
            last_scan: RwLock::new(None),
            started: std::time::Instant::now(),
            config,
        }))
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning.load(Ordering::SeqCst)
    }

    pub fn last_scan(&self) -> Option<std::time::SystemTime> {
        *self.last_scan.read().unwrap()
    }

    /// Reads the logins and the users file again (the people folder or the
    /// users file may have changed), and swaps them in together.
    pub fn reload_logins(&self) {
        let logins = logins::Logins::new(self.config.logins(), self.config.users());
        tracing::info!("logins reloaded: {}", names(&logins));
        *self.logins.write().unwrap() = Arc::new(logins);
    }

    /// The logins now: one snapshot, so a request sees one version of them.
    pub fn logins(&self) -> Arc<logins::Logins> {
        self.logins.read().unwrap().clone()
    }
}

fn names(logins: &logins::Logins) -> String {
    let devices = logins.devices();
    if devices.is_empty() { "none".into() } else { devices.join(", ") }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/rest/{method}", get(subsonic::handle).post(subsonic::handle))
        // Endpoints enforce their own body caps (read_params MAX_FORM, saveAmbientMix 128 KiB,
        // and uploadSoundFont MAX_SF2_BYTES = 512 MiB), so disable Axum's 2 MiB default limit.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(axum::middleware::from_fn(log_request))
        .with_state(state)
}

async fn healthz(State(state): State<Arc<AppState>>) -> axum::Json<serde_json::Value> {
    let cat = state.catalogue.read().unwrap();
    axum::Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "scanning": state.is_scanning(),
        "songs": cat.songs.len(),
        "albums": cat.albums.len(),
        "readOnlyState": state.config.read_only_state,
    }))
}

/// One log line per request: method, a few harmless parameters, status and
/// time to the response headers (not the whole download). Never the whole
/// query: Subsonic logins travel in it (`t`/`s`, or even `p`, the password).
/// Covers and healthz at debug level: browsing asks for hundreds.
async fn log_request(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    const SHOWN: [&str; 6] = ["u", "id", "type", "format", "maxBitRate", "query"];
    let started = std::time::Instant::now();
    let path = req.uri().path().to_string();
    let method = path.trim_start_matches("/rest/").trim_end_matches(".view").to_string();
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
    if method == "getCoverArt" || path == "/healthz" {
        tracing::debug!(target: "localbeat_server::http", "{line}");
    } else {
        tracing::info!(target: "localbeat_server::http", "{line}");
    }
    response
}

/// Scans the library folders (reusing unchanged songs unless [full] is true) and,
/// if anything changed, drops stale Opus copies and converts what's new in the
/// background. One scan at a time: asked for while one runs, another follows it.
pub async fn rescan(state: &Arc<AppState>) {
    rescan_with(state, false).await;
}

pub async fn rescan_with(state: &Arc<AppState>, full: bool) {
    if full {
        state.scan_full.store(true, Ordering::SeqCst);
    }
    loop {
        if state.scanning.swap(true, Ordering::SeqCst) {
            // The running scan will go round again.
            state.scan_again.store(true, Ordering::SeqCst);
            return;
        }
        loop {
            state.scan_again.store(false, Ordering::SeqCst);
            let do_full = state.scan_full.swap(false, Ordering::SeqCst);
            scan_once(state, do_full).await;
            *state.last_scan.write().unwrap() = Some(std::time::SystemTime::now());
            if !state.scan_again.load(Ordering::SeqCst) {
                break;
            }
        }
        state.scanning.store(false, Ordering::SeqCst);
        // Asked for between the last check and here: take it on.
        if !state.scan_again.load(Ordering::SeqCst) {
            return;
        }
    }
}

async fn scan_once(state: &Arc<AppState>, full: bool) {
    let started = std::time::Instant::now();
    let previous = state.catalogue.read().unwrap().clone();
    let layout = state.layout.clone();
    let Ok(cat) = tokio::task::spawn_blocking(move || library::scan(&layout, if full { None } else { Some(&previous) })).await else { return };
    let changed = full || cat.differs_from(&state.catalogue.read().unwrap());
    let cat = Arc::new(cat);
    *state.catalogue.write().unwrap() = cat.clone();
    if !changed {
        return;
    }
    // Songs renamed or replaced (a re-rip, a FLAC rip of a Misc album): keep
    // playlists pointing at them.
    {
        let state = state.clone();
        let cat = cat.clone();
        let _ = tokio::task::spawn_blocking(move || state.playlists.refresh(&cat)).await;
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
