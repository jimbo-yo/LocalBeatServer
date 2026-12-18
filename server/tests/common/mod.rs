//! Shared test helpers: the fixture library, a server over it, HTTP calls and
//! a small Ogg/Opus reader for checking converted files.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use localbeat_server::config::{Config, User};
use localbeat_server::{AppState, library, router};
use md5::{Digest, Md5};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use tower::ServiceExt;

pub const USER: &str = "test";
pub const PASSWORD: &str = "sesame ünïcode";

/// The fixture library (tests/make-fixtures.sh), made once per test run. Read only.
pub fn fixtures() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fixtures");
        make_fixtures(&dir);
        dir
    })
}

pub fn make_fixtures(dir: &Path) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/make-fixtures.sh");
    let status = Command::new(script).arg(dir).status().expect("running tests/make-fixtures.sh");
    assert!(status.success(), "tests/make-fixtures.sh failed (needs sox, flac, metaflac, ffmpeg, magick)");
}

/// A fresh folder under the target dir, emptied first.
pub fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scratch").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub struct Server {
    pub state: Arc<AppState>,
    pub app: Router,
    pub root: PathBuf,
}

/// A server over the libraries under `root` (FLAC, Miscellaneous), scanned,
/// with an empty cache of its own and no background conversion.
pub fn server_over(root: &Path, name: &str) -> Server {
    server_with(root, name, |_| {})
}

/// Like [server_over], with the settings changed first (more logins, a users
/// file, a playlists folder to reuse). Playlists go to a fresh folder unless
/// `change` sets one.
pub fn server_with(root: &Path, name: &str, change: impl FnOnce(&mut Config)) -> Server {
    let _ = tracing_subscriber::fmt().with_test_writer().with_env_filter("info,lofty=error").try_init();
    let mut config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        music: Some(root.to_path_buf()),
        cache: scratch(&format!("{name}-cache")),
        workers: Some(2),
        users: vec![User { name: USER.into(), password: PASSWORD.into() }],
        cache_prune_grace_secs: 0,
        ..Config::default()
    };
    change(&mut config);
    if config.playlists.is_none() {
        config.playlists = Some(scratch(&format!("{name}-playlists")));
    }
    if config.kept.is_none() {
        config.kept = Some(scratch(&format!("{name}-kept")));
    }
    if config.soundfonts.is_none() {
        config.soundfonts = Some(scratch(&format!("{name}-soundfonts")));
    }
    let state = AppState::new(config).unwrap();
    let cat = library::scan(&state.layout, None);
    *state.catalogue.write().unwrap() = Arc::new(cat);
    Server { app: router(state.clone()), state, root: root.to_path_buf() }
}

/// A server over the shared fixtures.
pub fn server(name: &str) -> Server {
    server_over(fixtures(), name)
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    /// The `subsonic-response` object.
    pub fn json(&self) -> Value {
        let v: Value = serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&self.body)));
        v["subsonic-response"].clone()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Subsonic token auth as LocalBeat does it: t = md5(password + salt).
pub fn auth() -> String {
    let salt = "c0ffee42";
    let token = hex::encode(Md5::digest(format!("{PASSWORD}{salt}").as_bytes()));
    format!("u={USER}&t={token}&s={salt}&v=1.16.1&c=tests&f=json")
}

impl Server {
    /// `path` like "getAlbum?id=x" (no auth: added here).
    pub async fn call(&self, path: &str) -> Reply {
        let sep = if path.contains('?') { "&" } else { "?" };
        self.raw(&format!("/rest/{path}{sep}{}", auth()), &[]).await
    }

    /// As another login (plain password; `path` like "getPlaylists?x=y").
    pub async fn call_as(&self, user: &str, password: &str, path: &str) -> Reply {
        let sep = if path.contains('?') { "&" } else { "?" };
        self.raw(&format!("/rest/{path}{sep}u={user}&p={}&v=1.16.1&c=tests&f=json", encode(password)), &[]).await
    }

    /// A form POST (OpenSubsonic formPost): everything, the login too, in the body.
    pub async fn post_form(&self, method: &str, body: &str) -> Reply {
        let req = Request::post(format!("/rest/{method}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("{body}&{}", auth())))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec();
        Reply { status, headers, body }
    }

    pub async fn raw(&self, uri: &str, headers: &[(&str, &str)]) -> Reply {
        let mut req = Request::get(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = self.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec();
        Reply { status, headers, body }
    }

    pub fn song_id(&self, title: &str) -> String {
        let cat = self.state.catalogue.read().unwrap();
        let found: Vec<_> = cat.songs.values().filter(|s| s.title == title).collect();
        assert_eq!(found.len(), 1, "songs titled {title}");
        found[0].id.clone()
    }

    pub fn album_id(&self, name: &str) -> String {
        let cat = self.state.catalogue.read().unwrap();
        let found: Vec<_> = cat.albums.values().filter(|a| a.name == name).collect();
        assert_eq!(found.len(), 1, "albums named {name}");
        found[0].id.clone()
    }
}

// ---- Ogg / Opus ----

/// The logical packets of an Ogg stream (one stream; no CRC check).
pub fn ogg_packets(data: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut pos = 0;
    while pos + 27 <= data.len() {
        assert_eq!(&data[pos..pos + 4], b"OggS", "Ogg page at {pos}");
        let segments = data[pos + 26] as usize;
        let table = &data[pos + 27..pos + 27 + segments];
        let mut body = pos + 27 + segments;
        for &len in table {
            current.extend_from_slice(&data[body..body + len as usize]);
            body += len as usize;
            if len < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        pos = body;
    }
    assert_eq!(pos, data.len(), "trailing bytes after the last Ogg page");
    packets
}

pub struct OpusInfo {
    /// Q7.8 dB in the OpusHead header; must be 0.
    pub output_gain: i16,
    pub channels: u8,
    /// "KEY=value", keys as written.
    pub comments: Vec<String>,
}

impl OpusInfo {
    pub fn get(&self, key: &str) -> Vec<&str> {
        self.comments
            .iter()
            .filter_map(|c| c.split_once('='))
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
            .collect()
    }
}

pub fn opus_info(data: &[u8]) -> OpusInfo {
    let packets = ogg_packets(data);
    let head = &packets[0];
    assert_eq!(&head[..8], b"OpusHead");
    let tags = &packets[1];
    assert_eq!(&tags[..8], b"OpusTags");
    let u32_at = |p: usize| u32::from_le_bytes(tags[p..p + 4].try_into().unwrap()) as usize;
    let mut p = 8;
    p += 4 + u32_at(p); // vendor
    let count = u32_at(p);
    p += 4;
    let mut comments = Vec::new();
    for _ in 0..count {
        let len = u32_at(p);
        comments.push(String::from_utf8(tags[p + 4..p + 4 + len].to_vec()).expect("UTF-8 comment"));
        p += 4 + len;
    }
    OpusInfo { output_gain: i16::from_le_bytes([head[16], head[17]]), channels: head[9], comments }
}

/// Re-tags a FLAC as a re-rip would: a new TITLE, and a later modified time
/// (a re-tag can keep the same size and land in the same second).
pub fn retag(path: &Path, title: &str) {
    let status = Command::new("metaflac")
        .args(["--remove-tag=TITLE", &format!("--set-tag=TITLE={title}")])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120)).unwrap();
}
