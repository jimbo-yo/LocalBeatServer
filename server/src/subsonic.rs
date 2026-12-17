//! The OpenSubsonic calls LocalBeat uses, with JSON responses shaped like
//! Navidrome's (so the same client code works with both).
//! Spec: https://opensubsonic.netlify.app/

// Checks return the error reply itself (`Result<_, Response>`); it is big,
// but only made on the way out.
#![allow(clippy::result_large_err)]

use crate::AppState;
use crate::kept;
use crate::library::{Album, Catalogue, Song, cover_bytes, fold, iso8601};
use crate::opus::{self, Opus};
use crate::playlists;
use crate::soundfonts;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;
use tower_http::services::ServeFile;

pub const API_VERSION: &str = "1.16.1";

/// Subsonic error codes.
mod code {
    pub const MISSING_PARAM: u32 = 10;
    pub const WRONG_AUTH: u32 = 40;
    pub const NOT_AUTHORIZED: u32 = 50;
    pub const NOT_FOUND: u32 = 70;
    pub const GENERIC: u32 = 0;
}

fn envelope(status: &str) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("status".into(), json!(status));
    m.insert("version".into(), json!(API_VERSION));
    m.insert("type".into(), json!("localbeat"));
    m.insert("serverVersion".into(), json!(env!("CARGO_PKG_VERSION")));
    m.insert("openSubsonic".into(), json!(true));
    m
}

fn ok(fields: Value) -> Response {
    let mut m = envelope("ok");
    if let Value::Object(f) = fields {
        m.extend(f);
    }
    axum::Json(json!({ "subsonic-response": m })).into_response()
}

fn error(code: u32, message: &str) -> Response {
    let mut m = envelope("failed");
    m.insert("error".into(), json!({ "code": code, "message": message }));
    axum::Json(json!({ "subsonic-response": m })).into_response()
}

/// A call's parameters, in order; names may repeat (`songId=a&songId=b`).
#[derive(Default, Debug)]
pub struct Params(Vec<(String, String)>);

impl Params {
    /// The last value given.
    pub fn get(&self, key: &str) -> Option<&String> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Every value given, in order.
    pub fn all(&self, key: &str) -> Vec<&str> {
        self.0.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    }

    /// All `(key, value)` pairs in the order received.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// Largest form body accepted (a few thousand song IDs).
const MAX_FORM: usize = 1 << 20;

/// Query string, plus a form body (OpenSubsonic `formPost`: any parameter,
/// the login too, may come in an `application/x-www-form-urlencoded` POST).
/// The request comes back without its body.
async fn read_params(req: Request) -> Result<(Request, Params), Response> {
    let mut pairs = req.uri().query().map(url_decode_pairs).unwrap_or_default();
    let form = req.method() == axum::http::Method::POST
        && req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded"));
    if !form {
        return Ok((req, Params(pairs)));
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_FORM).await else {
        return Err(error(code::GENERIC, "Form too large"));
    };
    pairs.extend(url_decode_pairs(&String::from_utf8_lossy(&bytes)));
    Ok((Request::from_parts(parts, Body::empty()), Params(pairs)))
}

fn url_decode_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn scan_status(scanning: bool, count: usize, last: Option<std::time::SystemTime>) -> Value {
    let mut v = json!({ "scanning": scanning, "count": count });
    if let Some(t) = last {
        let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        v["lastScan"] = json!(iso8601(secs));
    }
    v
}

/// `/rest/<method>` and `/rest/<method>.view`.
pub async fn handle(State(state): State<Arc<AppState>>, Path(method): Path<String>, req: Request) -> Response {
    let method = method.strip_suffix(".view").unwrap_or(&method).to_string();
    let (req, p) = match read_params(req).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    // One snapshot of the logins for the whole call: the caller's user and the
    // users to share with come from the same users file.
    let logins = state.logins();
    let caller = match logins.authenticate(p.get("u").map(String::as_str), p.get("t").map(String::as_str), p.get("s").map(String::as_str), p.get("p").map(String::as_str)) {
        Ok(c) => c,
        Err(crate::logins::Refused::Missing(what)) => return error(code::MISSING_PARAM, &format!("Missing parameter: {what}")),
        Err(crate::logins::Refused::Wrong) => return error(code::WRONG_AUTH, "Wrong username or password"),
    };
    let cat = state.catalogue.read().unwrap().clone();
    let int = |k: &str, default: usize| p.get(k).and_then(|v| v.parse().ok()).unwrap_or(default);
    match method.as_str() {
        "ping" => ok(json!({})),
        // A new album was pushed (LocalBeat Studio): scan now rather than at
        // the next periodic rescan. Any login may ask; a scan only reads.
        "startScan" => {
            let state = state.clone();
            let full = matches!(p.get("full").map(String::as_str), Some("true" | "1"));
            tokio::spawn(async move { crate::rescan_with(&state, full).await });
            ok(json!({ "scanStatus": scan_status(true, cat.songs.len(), None) }))
        }
        "getScanStatus" => ok(json!({
            "scanStatus": scan_status(state.is_scanning(), cat.songs.len(), state.last_scan())
        })),
        "getLicense" => ok(json!({ "license": { "valid": true } })),
        "getOpenSubsonicExtensions" => {
            let mut exts = vec![
                json!({ "name": "formPost", "versions": [1] }),
                json!({ "name": PLAYLIST_SHARING, "versions": [1] }),
                json!({ "name": AI_TAGS, "versions": [1, 2] }),
                json!({ "name": crate::status::EXTENSION, "versions": [1] }),
                json!({ "name": crate::fmp4::EXTENSION, "versions": [1] }),
                json!({ "name": crate::index::EXTENSION, "versions": [1] }),
                json!({ "name": crate::wav::EXTENSION, "versions": [1] }),
                json!({ "name": crate::lyrics::EXTENSION, "versions": [1] }),
            ];
            if state.kept.is_configured() {
                exts.push(json!({ "name": KEPT_EXTENSION, "versions": [1] }));
            }
            if state.soundfonts.is_configured() {
                exts.push(json!({ "name": soundfonts::EXTENSION, "versions": [1] }));
            }
            ok(json!({ "openSubsonicExtensions": exts }))
        }
        // The server computer, its disks and the library's size (LocalBeat
        // Studio's "Server status" window). Any login: system facts only.
        "getServerStatus" => ok(json!({ "serverStatus": crate::status::status(&state).await })),
        // Pre-built catalogue index for fast TV / client startup, with ETag / 304 support.
        "getLocalBeatIndex" => {
            let etag = HeaderValue::from_str(&cat.index.etag).unwrap_or_else(|_| HeaderValue::from_static("\"\""));
            let cache_ctrl = HeaderValue::from_static("no-cache");
            if let Some(inm) = req.headers().get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
                if crate::index::etag_matches(inm, &cat.index.etag) {
                    let mut r = Response::new(Body::empty());
                    *r.status_mut() = StatusCode::NOT_MODIFIED;
                    r.headers_mut().insert(header::ETAG, etag);
                    r.headers_mut().insert(header::CACHE_CONTROL, cache_ctrl);
                    return r;
                }
            }
            let mut r = Response::new(Body::from(cat.index.json.clone()));
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            r.headers_mut().insert(header::ETAG, etag);
            r.headers_mut().insert(header::CACHE_CONTROL, cache_ctrl);
            r
        }
        "getPlaylists" | "getPlaylist" | "createPlaylist" | "updatePlaylist" | "deletePlaylist" => {
            playlist_call(&state, &logins, &caller, &cat, &method, &p)
        }
        "getDevices" | "getKept" | "updateKept" | "reportDeviceStatus" => {
            kept_call(&state, &logins, &caller, &method, &p)
        }
        "getSoundFonts" | "downloadSoundFont" | "uploadSoundFont" | "deleteSoundFont" | "saveAmbientMix" => {
            soundfont_call(&state, &caller, &method, &p, req).await
        }
        // The users, for sharing a playlist (any login; names only).
        "getUsers" => {
            let users: Vec<Value> = logins.user_names().into_iter().map(|u| json!({ "username": u })).collect();
            ok(json!({ "users": { "user": users } }))
        }
        "getMusicFolders" => ok(json!({ "musicFolders": { "musicFolder": [{ "id": 1, "name": "Music" }] } })),
        "getAlbumList2" => {
            let size = int("size", 10).min(500);
            let offset = int("offset", 0);
            let mut ids: Vec<&String> = cat.albums_by_name.iter().collect();
            match p.get("type").map(String::as_str) {
                Some("newest") | Some("recent") => ids.sort_by_key(|id| std::cmp::Reverse(cat.albums[*id].created)),
                Some("alphabeticalByArtist") => ids.sort_by_cached_key(|id| crate::library::sort_key(&cat.albums[*id].artist)),
                _ => {}
            }
            let list: Vec<Value> = ids.into_iter().skip(offset).take(size).map(|id| album_json(&cat.albums[id])).collect();
            ok(json!({ "albumList2": { "album": list } }))
        }
        "getAlbum" => match p.get("id").and_then(|id| cat.albums.get(id)) {
            Some(a) => {
                let mut v = album_json(a);
                v["song"] = Value::Array(a.songs.iter().filter_map(|id| cat.songs.get(id)).map(|s| song_json(s, a)).collect());
                ok(json!({ "album": v }))
            }
            None => error(code::NOT_FOUND, "Album not found"),
        },
        "getSong" => match p.get("id").and_then(|id| cat.songs.get(id)) {
            Some(s) => ok(json!({ "song": song_json(s, &cat.albums[&s.album_id]) })),
            None => error(code::NOT_FOUND, "Song not found"),
        },
        // OpenSubsonic songLyrics: the FLAC's LYRICS tag (Studio ADR-0002).
        "getLyricsBySongId" => match p.get("id").and_then(|id| cat.songs.get(id)).cloned() {
            Some(song) => {
                let text = tokio::task::spawn_blocking(move || crate::lyrics::read(&song.path).ok().flatten().map(|t| (t, song)))
                    .await
                    .ok()
                    .flatten();
                let list = match &text {
                    Some((t, song)) => crate::lyrics::structured(Some(t), &song.artist, &song.title),
                    None => crate::lyrics::structured(None, "", ""),
                };
                ok(json!({ "lyricsList": list }))
            }
            None => error(code::NOT_FOUND, "Song not found"),
        },
        "search3" => {
            let q = fold(p.get("query").map(String::as_str).unwrap_or("").trim_matches('"'));
            let matches = |text: &str| q.is_empty() || fold(text).contains(&q);
            let albums: Vec<Value> = cat
                .albums_by_name
                .iter()
                .map(|id| &cat.albums[id])
                .filter(|a| matches(&a.name) || matches(&a.artist))
                .skip(int("albumOffset", 0))
                .take(int("albumCount", 20).min(500))
                .map(album_json)
                .collect();
            let songs: Vec<Value> = cat
                .songs_by_title
                .iter()
                .map(|id| &cat.songs[id])
                .filter(|s| matches(&s.title) || matches(&s.artist) || matches(&s.album))
                .skip(int("songOffset", 0))
                .take(int("songCount", 20).min(500))
                .map(|s| song_json(s, &cat.albums[&s.album_id]))
                .collect();
            ok(json!({ "searchResult3": { "artist": [], "album": albums, "song": songs } }))
        }
        "getCoverArt" => {
            let id = p.get("id").cloned().unwrap_or_default();
            // Album IDs ("a…"), or a song's ID for its album's cover.
            let album = cat.albums.get(&id).or_else(|| cat.songs.get(&id).and_then(|s| cat.albums.get(&s.album_id)));
            let bytes = match album.and_then(|a| a.cover.clone()) {
                Some(c) => tokio::task::spawn_blocking(move || cover_bytes(&c)).await.ok().flatten(),
                None => None,
            };
            match bytes {
                Some((bytes, mime)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
                None => error(code::NOT_FOUND, "No cover"),
            }
        }
        "stream" | "download" => {
            let Some(song) = p.get("id").and_then(|id| cat.songs.get(id)).cloned() else {
                return error(code::NOT_FOUND, "Song not found");
            };
            let format = p.get("format").map(String::as_str);
            // The same audio repacked into fragmented MP4 (LocalBeat TV).
            if method == "stream" && format == Some(crate::fmp4::FORMAT) {
                if !crate::fmp4::can_repack(&song) {
                    return error(code::GENERIC, &format!("format=fmp4 is not available for .{} files", song.suffix));
                }
                if req.method() == axum::http::Method::HEAD {
                    let mut r = Response::new(Body::empty());
                    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mp4"));
                    r.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
                    return r;
                }
                return match crate::fmp4::stream(&song).await {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!("fmp4 of song {}: {e}", song.id);
                        error(code::GENERIC, &format!("format=fmp4: can't repack this song ({e})"))
                    }
                };
            }
            // Lossless WAV decoded on the fly from FLAC (Fire OS 6 / API 25 lacks a FLAC decoder).
            if method == "stream" && format == Some(crate::wav::FORMAT) {
                if !crate::wav::can_decode(&song) {
                    return serve_file(&song.path, mime(&song.suffix), req).await;
                }
                if req.method() == axum::http::Method::HEAD {
                    let mut r = Response::new(Body::empty());
                    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
                    r.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
                    return r;
                }
                return match crate::wav::stream(&song).await {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!("wav of song {}: {e}", song.id);
                        error(code::GENERIC, &format!("format=wav: can't decode this song ({e})"))
                    }
                };
            }
            let raw = method == "download" || format == Some("raw");
            if raw || !opus::needs_conversion(&song) {
                return serve_file(&song.path, mime(&song.suffix), req).await;
            }
            match state.converter.get(&song) {
                Opus::Ready(path) => serve_file(&path, "audio/ogg", req).await,
                Opus::Converting(job) => stream_growing(job),
            }
        }
        _ => error(code::GENERIC, &format!("Not implemented: {method}")),
    }
}

/// A finished file, with Range support (seeking) and HEAD.
async fn serve_file(path: &std::path::Path, mime: &'static str, req: Request) -> Response {
    match ServeFile::new(path).oneshot(req).await {
        Ok(r) => {
            let mut r = r.map(Body::new).into_response();
            if r.status().is_success() {
                r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            }
            r
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A song still converting: send the file as it grows, without a length (no
/// seeking until it's finished; LocalBeat reloads it then).
fn stream_growing(job: Arc<opus::Job>) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut done = job.done.clone();
        let mut file = None;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // Note whether it had finished *before* reading: then a read of 0 really is the end.
            let finished = *done.borrow();
            if file.is_none() {
                file = tokio::fs::File::open(&job.part).await.ok();
                // Finished before we got here: the part file is now the finished one.
                if file.is_none() && finished == Some(true) {
                    file = tokio::fs::File::open(&job.out).await.ok();
                }
            }
            if let Some(f) = file.as_mut() {
                match f.read(&mut buf).await {
                    Ok(0) => {}
                    Ok(n) => {
                        if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                            return; // the player hung up
                        }
                        continue;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
            match finished {
                // Read to the end (the open file survives its rename to the finished name).
                Some(_) => return,
                None => {
                    // Wait for more output, or for the end.
                    let _ = tokio::time::timeout(std::time::Duration::from_millis(100), done.changed()).await;
                }
            }
        }
    });
    let mut r = Response::new(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/ogg"));
    r.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    r
}

fn mime(suffix: &str) -> &'static str {
    match suffix {
        "flac" => "audio/flac",
        "opus" | "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn date_json(d: Option<(u32, u32, u32)>) -> Value {
    match d {
        Some((y, m, day)) => {
            let mut o = json!({ "year": y });
            if m > 0 { o["month"] = json!(m); }
            if day > 0 { o["day"] = json!(day); }
            o
        }
        None => Value::Null,
    }
}

pub fn album_json(a: &Album) -> Value {
    let mut v = json!({
        "id": a.id,
        "name": a.name,
        "artist": a.artist,
        "songCount": a.songs.len(),
        "duration": a.duration_secs,
        "created": iso8601(a.created),
        "year": a.original_date.map_or(a.year, |d| d.0),
        "genre": a.genres.first().cloned().unwrap_or_default(),
        "genres": a.genres.iter().map(|g| json!({ "name": g })).collect::<Vec<_>>(),
        "moods": a.moods,
        "musicBrainzId": a.musicbrainz_id,
    });
    if let Some(ref v_ai) = a.ai_enriched { v["aiEnriched"] = json!(v_ai); }
    if a.cover.is_some() { v["coverArt"] = json!(a.id); }
    if a.original_date.is_some() { v["originalReleaseDate"] = date_json(a.original_date); }
    v
}

pub fn song_json(s: &Song, album: &Album) -> Value {
    let converted = opus::needs_conversion(s);
    let mut v = json!({
        "id": s.id,
        "parent": s.album_id,
        "isDir": false,
        "title": s.title,
        "album": s.album,
        "albumId": s.album_id,
        "artist": s.artist,
        "displayAlbumArtist": s.filed_under(),
        "track": s.track,
        "discNumber": s.disc,
        "year": s.year,
        "genre": s.genres.first().cloned().unwrap_or_default(),
        "genres": s.genres.iter().map(|g| json!({ "name": g })).collect::<Vec<_>>(),
        "moods": s.moods,
        "size": s.size,
        "suffix": s.suffix,
        "contentType": mime(&s.suffix),
        "duration": s.duration_secs,
        "bitRate": s.bitrate_kbps,
        "path": s.rel,
        "created": iso8601(s.modified),
        "type": "music",
        "isVideo": false,
        "musicBrainzId": s.musicbrainz_recording_id,
    });
    if converted {
        v["transcodedSuffix"] = json!("opus");
        v["transcodedContentType"] = json!("audio/ogg");
    }
    if let Some(ref e) = s.energy { v["energy"] = json!(e); }
    if let Some(ref t) = s.tempo { v["tempo"] = json!(t); }
    if let Some(ref vo) = s.vocal { v["vocal"] = json!(vo); }
    if let Some(ref f) = s.familiarity { v["familiarity"] = json!(f); }
    if !s.occasions.is_empty() { v["occasions"] = json!(s.occasions); }
    if let Some(y) = s.song_year { v["songYear"] = json!(y); }
    if let Some(ref v_ai) = s.ai_enriched { v["aiEnriched"] = json!(v_ai); }
    if album.cover.is_some() { v["coverArt"] = json!(album.id); }
    v
}

// ---- Playlists (design: LocalBeat docs/control.md) ----

/// Our OpenSubsonic extension: playlists shared with named users
/// (`sharedWith` on create/update and in replies; `getUsers` for any login).
pub const PLAYLIST_SHARING: &str = "localbeatPlaylistSharing";
/// Our OpenSubsonic extension: `aiEnriched` marker on songs and albums.
pub const AI_TAGS: &str = "localbeatAiTags";
/// Our OpenSubsonic extension: per-device Kept albums & playlists plus device status.
pub const KEPT_EXTENSION: &str = "localbeatKept";

fn playlist_call(state: &AppState, logins: &crate::logins::Logins, caller: &crate::logins::Caller, cat: &Catalogue, method: &str, p: &Params) -> Response {
    match playlist_reply(state, logins, caller, cat, method, p) {
        Ok(r) => r,
        Err(e) => {
            let c = match e {
                playlists::Error::NotFound | playlists::Error::UnknownSong(_) | playlists::Error::UnknownUser(_) => code::NOT_FOUND,
                playlists::Error::NotOwner | playlists::Error::ReadOnly => code::NOT_AUTHORIZED,
                playlists::Error::NoName => code::MISSING_PARAM,
                playlists::Error::NotSetUp | playlists::Error::BadIndex(_) | playlists::Error::Save(_) => code::GENERIC,
            };
            error(c, &e.to_string())
        }
    }
}

/// Parameters in, JSON out; the rules are in [`playlists::Session`].
fn playlist_reply(state: &AppState, logins: &crate::logins::Logins, caller: &crate::logins::Caller, cat: &Catalogue, method: &str, p: &Params) -> Result<Response, playlists::Error> {
    let mut s = state.playlists.session(&caller.user, cat, logins.user_names())?;
    // `sharedWith` repeated, or comma-separated; given empty, nobody.
    let given = p.all("sharedWith");
    let shared = (!given.is_empty()).then(|| given.iter().flat_map(|v| v.split(',')).map(String::from).collect::<Vec<_>>());
    let name = p.get("name").map(String::as_str);
    Ok(match method {
        "getPlaylists" => {
            let list: Vec<Value> = s.list().iter().map(|v| playlist_json(v, cat, false)).collect();
            ok(json!({ "playlists": { "playlist": list } }))
        }
        "getPlaylist" => {
            let Some(id) = p.get("id") else { return Err(playlists::Error::NotFound) };
            ok(json!({ "playlist": playlist_json(&s.get(id)?, cat, true) }))
        }
        "createPlaylist" => {
            let songs = p.all("songId");
            let v = match p.get("playlistId") {
                // An existing one: its songs replaced (how clients reorder).
                Some(id) => s.replace(id, name, &songs, shared)?,
                None => s.create(name, &songs, shared)?,
            };
            ok(json!({ "playlist": playlist_json(&v, cat, true) }))
        }
        "updatePlaylist" => {
            let Some(id) = p.get("playlistId") else { return Ok(error(code::MISSING_PARAM, "Missing parameter: playlistId")) };
            let public = match p.get("public").map(String::as_str) {
                None => None,
                Some("true") => Some(true),
                Some("false") => Some(false),
                Some(other) => return Ok(error(code::GENERIC, &format!("public must be true or false, not {other}"))),
            };
            let mut remove = Vec::new();
            for i in p.all("songIndexToRemove") {
                match i.trim().parse::<usize>() {
                    Ok(n) => remove.push(n),
                    Err(_) => return Ok(error(code::GENERIC, &format!("No song at index {i}"))),
                }
            }
            let edit = playlists::Edit {
                name: name.map(String::from),
                comment: p.get("comment").cloned(),
                public,
                add: p.all("songIdToAdd").into_iter().map(String::from).collect(),
                remove,
                shared_with: shared,
            };
            s.edit(id, edit)?;
            ok(json!({}))
        }
        "deletePlaylist" => {
            let Some(id) = p.get("id") else { return Ok(error(code::MISSING_PARAM, "Missing parameter: id")) };
            s.delete(id)?;
            ok(json!({}))
        }
        _ => error(code::GENERIC, &format!("Not implemented: {method}")),
    })
}

fn playlist_json(v: &playlists::View, cat: &Catalogue, with_songs: bool) -> Value {
    let pl = &v.playlist;
    let mut j = json!({
        "id": pl.id,
        "name": pl.name,
        "comment": pl.comment,
        "owner": pl.owner,
        "public": pl.public,
        "songCount": v.songs.len(),
        "duration": v.songs.iter().map(|s| s.duration_secs).sum::<u64>(),
        "created": iso8601(pl.created),
        "changed": iso8601(pl.changed),
        "readonly": v.readonly,
        "missing": v.missing,
    });
    if !v.readonly {
        j["sharedWith"] = json!(pl.shared_with);
    }
    if let Some(a) = v.songs.iter().filter_map(|s| cat.albums.get(&s.album_id)).find(|a| a.cover.is_some()) {
        j["coverArt"] = json!(a.id);
    }
    if with_songs {
        j["entry"] = Value::Array(v.songs.iter().filter_map(|s| cat.albums.get(&s.album_id).map(|a| song_json(s, a))).collect());
    }
    j
}

// ---- Per-device Kept music (design: LocalBeat docs/adr/0002-retire-phone-sync-for-kept.md) ----

fn kept_call(
    state: &AppState,
    logins: &crate::logins::Logins,
    caller: &crate::logins::Caller,
    method: &str,
    p: &Params,
) -> Response {
    match kept_reply(state, logins, caller, method, p) {
        Ok(r) => r,
        Err(e) => {
            let c = match e {
                kept::Error::NotFound => code::NOT_FOUND,
                kept::Error::NotAuthorized | kept::Error::ReadOnly => code::NOT_AUTHORIZED,
                kept::Error::NotSetUp | kept::Error::InvalidKey(_) | kept::Error::Save(_) => code::GENERIC,
            };
            error(c, &e.to_string())
        }
    }
}

/// Resolves the target device (defaulting to `caller.device`) and checks that it
/// exists and belongs to `caller.user`.
fn target_device<'a>(
    logins: &crate::logins::Logins,
    caller: &'a crate::logins::Caller,
    p: &'a Params,
) -> Result<&'a str, kept::Error> {
    let device = match p.get("device").map(String::as_str) {
        Some(d) if !d.is_empty() => d,
        _ => return Ok(&caller.device),
    };
    if !logins.has_device(device) {
        return Err(kept::Error::NotFound);
    }
    if logins.user_of(device) != caller.user {
        return Err(kept::Error::NotAuthorized);
    }
    Ok(device)
}

fn kept_reply(
    state: &AppState,
    logins: &crate::logins::Logins,
    caller: &crate::logins::Caller,
    method: &str,
    p: &Params,
) -> Result<Response, kept::Error> {
    Ok(match method {
        "getDevices" => {
            let mut list = Vec::new();
            for dev in logins.devices_of(&caller.user) {
                let rec = state.kept.get(dev)?;
                let mut d = json!({
                    "name": dev,
                    "self": dev == caller.device,
                    "albumCount": rec.albums.len(),
                    "playlistCount": rec.playlists.len(),
                });
                if rec.changed > 0 {
                    d["changed"] = json!(iso8601(rec.changed));
                }
                if let Some(ref st) = rec.status {
                    d["status"] = device_status_json(st);
                }
                list.push(d);
            }
            ok(json!({ "devices": { "device": list } }))
        }
        "getKept" => {
            let device = target_device(logins, caller, p)?;
            let rec = state.kept.get(device)?;
            ok(json!({ "kept": kept_json(&rec) }))
        }
        "updateKept" => {
            let device = target_device(logins, caller, p)?;
            let ops: Vec<kept::Op> = p
                .iter()
                .filter_map(|(k, v)| match k {
                    "addAlbum" => Some(kept::Op::AddAlbum(v.to_string())),
                    "removeAlbum" => Some(kept::Op::RemoveAlbum(v.to_string())),
                    "addPlaylist" => Some(kept::Op::AddPlaylist(v.to_string())),
                    "removePlaylist" => Some(kept::Op::RemovePlaylist(v.to_string())),
                    _ => None,
                })
                .collect();
            let rec = state.kept.update(device, &ops)?;
            ok(json!({ "kept": kept_json(&rec) }))
        }
        "reportDeviceStatus" => {
            if let Some(d) = p.get("device").map(String::as_str).filter(|d| !d.is_empty()) {
                if d != caller.device {
                    return Err(kept::Error::NotAuthorized);
                }
            }
            let parse_u64 = |k: &str| -> Result<u64, Response> {
                match p.get(k) {
                    Some(v) => v.parse::<u64>().map_err(|_| error(code::GENERIC, &format!("{k} must be a non-negative integer"))),
                    None => Err(error(code::MISSING_PARAM, &format!("Missing parameter: {k}"))),
                }
            };
            let free_bytes = match parse_u64("freeBytes") { Ok(v) => v, Err(r) => return Ok(r) };
            let kept_bytes = match parse_u64("keptBytes") { Ok(v) => v, Err(r) => return Ok(r) };
            let ready_songs = match parse_u64("readySongs") { Ok(v) => v, Err(r) => return Ok(r) };
            let total_songs = match parse_u64("totalSongs") { Ok(v) => v, Err(r) => return Ok(r) };
            let rec = state.kept.report_status(
                &caller.device,
                kept::DeviceStatus { free_bytes, kept_bytes, ready_songs, total_songs, reported: 0 },
            )?;
            ok(json!({ "kept": kept_json(&rec) }))
        }
        _ => error(code::GENERIC, &format!("Not implemented: {method}")),
    })
}

fn kept_json(rec: &kept::DeviceKept) -> Value {
    let mut j = json!({
        "device": rec.device,
        "albums": rec.albums,
        "playlists": rec.playlists,
    });
    if rec.changed > 0 {
        j["changed"] = json!(iso8601(rec.changed));
    }
    if let Some(ref st) = rec.status {
        j["status"] = device_status_json(st);
    }
    j
}

fn device_status_json(st: &kept::DeviceStatus) -> Value {
    json!({
        "freeBytes": st.free_bytes,
        "keptBytes": st.kept_bytes,
        "readySongs": st.ready_songs,
        "totalSongs": st.total_songs,
        "reported": iso8601(st.reported),
    })
}

// ---- Shared SoundFonts & per-user ambient mix (localbeatSoundFonts) ----

fn sf_error(e: soundfonts::Error) -> Response {
    let c = match e {
        soundfonts::Error::NotFound => code::NOT_FOUND,
        soundfonts::Error::ReadOnly => code::NOT_AUTHORIZED,
        soundfonts::Error::NotSetUp
        | soundfonts::Error::InvalidPack(_)
        | soundfonts::Error::InvalidMix(_)
        | soundfonts::Error::TooLarge
        | soundfonts::Error::Io(_) => code::GENERIC,
    };
    error(c, &e.to_string())
}

async fn soundfont_call(
    state: &AppState,
    caller: &crate::logins::Caller,
    method: &str,
    p: &Params,
    req: Request,
) -> Response {
    use md5::{Digest, Md5};
    use tokio::io::AsyncWriteExt;
    use tokio_stream::StreamExt;

    match method {
        "getSoundFonts" => {
            let packs = match state.soundfonts.list_packs() {
                Ok(list) => list,
                Err(e) => return sf_error(e),
            };
            let mix = match state.soundfonts.get_mix(&caller.user) {
                Ok(m) => m,
                Err(e) => return sf_error(e),
            };
            ok(json!({ "soundFonts": { "pack": packs, "mix": mix } }))
        }
        "downloadSoundFont" => {
            let Some(name) = p.get("name").filter(|s| !s.is_empty()) else {
                return error(code::MISSING_PARAM, "Missing parameter: name");
            };
            let path = match state.soundfonts.pack_path(name) {
                Ok(p) => p,
                Err(e) => return sf_error(e),
            };
            serve_file(&path, "application/octet-stream", req).await
        }
        "uploadSoundFont" => {
            let Some(name) = p.get("name").filter(|s| !s.is_empty()).cloned() else {
                return error(code::MISSING_PARAM, "Missing parameter: name");
            };
            let (tmp, final_path) = match state.soundfonts.prepare_upload(&name) {
                Ok(paths) => paths,
                Err(e) => return sf_error(e),
            };
            let mut file = match tokio::fs::File::create(&tmp).await {
                Ok(f) => f,
                Err(e) => return sf_error(soundfonts::Error::Io(e)),
            };
            let mut stream = req.into_body().into_data_stream();
            let mut hasher = Md5::new();
            let mut total: u64 = 0;
            let mut header = [0u8; 12];
            let mut header_len: usize = 0;
            let mut checked_header = false;

            while let Some(chunk_res) = stream.next().await {
                let chunk = match chunk_res {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tokio::fs::remove_file(&tmp).await;
                        return error(code::GENERIC, &format!("Upload read failed: {e}"));
                    }
                };
                if total + chunk.len() as u64 > soundfonts::MAX_SF2_BYTES {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return sf_error(soundfonts::Error::TooLarge);
                }
                if !checked_header {
                    let take = (12 - header_len).min(chunk.len());
                    header[header_len..header_len + take].copy_from_slice(&chunk[..take]);
                    header_len += take;
                    if header_len == 12 {
                        checked_header = true;
                        if &header[0..4] != b"RIFF" || &header[8..12] != b"sfbk" {
                            let _ = tokio::fs::remove_file(&tmp).await;
                            return sf_error(soundfonts::Error::InvalidPack(
                                "Not a valid SoundFont (.sf2) file".into(),
                            ));
                        }
                    }
                }
                if let Err(e) = file.write_all(&chunk).await {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return sf_error(soundfonts::Error::Io(e));
                }
                hasher.update(&chunk);
                total += chunk.len() as u64;
            }
            if !checked_header {
                let _ = tokio::fs::remove_file(&tmp).await;
                return sf_error(soundfonts::Error::InvalidPack(
                    "SoundFont file is too short".into(),
                ));
            }
            if let Err(e) = file.sync_all().await {
                let _ = tokio::fs::remove_file(&tmp).await;
                return sf_error(soundfonts::Error::Io(e));
            }
            drop(file);

            let md5 = hex::encode(hasher.finalize());
            match state.soundfonts.finalize_upload(&name, &tmp, &final_path, total, md5) {
                Ok(info) => ok(json!({ "pack": info })),
                Err(e) => {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    sf_error(e)
                }
            }
        }
        "deleteSoundFont" => {
            let Some(name) = p.get("name").filter(|s| !s.is_empty()) else {
                return error(code::MISSING_PARAM, "Missing parameter: name");
            };
            match state.soundfonts.delete_pack(name) {
                Ok(()) => ok(json!({})),
                Err(e) => sf_error(e),
            }
        }
        "saveAmbientMix" => {
            let raw_json = if let Some(m) = p.get("mix") {
                m.clone()
            } else {
                let Ok(bytes) = axum::body::to_bytes(req.into_body(), 128 * 1024).await else {
                    return error(code::GENERIC, "Mix payload too large");
                };
                if bytes.is_empty() {
                    return error(code::MISSING_PARAM, "Missing parameter: mix");
                }
                String::from_utf8_lossy(&bytes).into_owned()
            };
            let mix: soundfonts::AmbientMix = match serde_json::from_str(&raw_json) {
                Ok(m) => m,
                Err(e) => return error(code::GENERIC, &format!("Invalid mix JSON: {e}")),
            };
            match state.soundfonts.save_mix(&caller.user, mix) {
                Ok(saved) => ok(json!({ "mix": saved })),
                Err(e) => sf_error(e),
            }
        }
        _ => error(code::GENERIC, &format!("Not implemented: {method}")),
    }
}
