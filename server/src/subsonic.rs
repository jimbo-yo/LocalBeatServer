//! The OpenSubsonic calls LocalBeat uses, with JSON responses shaped like
//! Navidrome's (so the same client code works with both).
//! Spec: https://opensubsonic.netlify.app/

use crate::AppState;
use crate::library::{Album, Song, cover_bytes, fold, iso8601};
use crate::opus::{self, Opus};
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;
use tower_http::services::ServeFile;

pub const API_VERSION: &str = "1.16.1";

/// Subsonic error codes.
mod code {
    pub const MISSING_PARAM: u32 = 10;
    pub const WRONG_AUTH: u32 = 40;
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

/// Query string and (for formPost) form body parameters.
fn params(req: &Request) -> HashMap<String, String> {
    req.uri()
        .query()
        .map(|q| url_decode_pairs(q))
        .unwrap_or_default()
}

fn url_decode_pairs(q: &str) -> HashMap<String, String> {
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

/// Subsonic auth: `t = md5(password + s)`, or `p` (plain, or `enc:` + hex).
pub fn authenticate(state: &AppState, p: &HashMap<String, String>) -> Result<(), Response> {
    let Some(user) = p.get("u") else { return Err(error(code::MISSING_PARAM, "Missing parameter: u")) };
    let logins = state.logins.read().unwrap().clone();
    let Some(account) = logins.iter().find(|a| &a.name == user) else {
        return Err(error(code::WRONG_AUTH, "Wrong username or password"));
    };
    let good = if let (Some(t), Some(s)) = (p.get("t"), p.get("s")) {
        let expected = hex::encode(Md5::digest(format!("{}{}", account.password, s).as_bytes()));
        constant_time_eq(t.to_lowercase().as_bytes(), expected.as_bytes())
    } else if let Some(pw) = p.get("p") {
        let pw = match pw.strip_prefix("enc:") {
            Some(h) => String::from_utf8(hex::decode(h).unwrap_or_default()).unwrap_or_default(),
            None => pw.clone(),
        };
        constant_time_eq(pw.as_bytes(), account.password.as_bytes())
    } else {
        return Err(error(code::MISSING_PARAM, "Missing parameter: t and s, or p"));
    };
    if good { Ok(()) } else { Err(error(code::WRONG_AUTH, "Wrong username or password")) }
}

fn scan_status(scanning: bool, count: usize, last: Option<std::time::SystemTime>) -> Value {
    let mut v = json!({ "scanning": scanning, "count": count });
    if let Some(t) = last {
        let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        v["lastScan"] = json!(iso8601(secs));
    }
    v
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `/rest/<method>` and `/rest/<method>.view`.
pub async fn handle(State(state): State<Arc<AppState>>, Path(method): Path<String>, req: Request) -> Response {
    let method = method.strip_suffix(".view").unwrap_or(&method).to_string();
    let p = params(&req);
    if let Err(r) = authenticate(&state, &p) {
        return r;
    }
    let cat = state.catalogue.read().unwrap().clone();
    let int = |k: &str, default: usize| p.get(k).and_then(|v| v.parse().ok()).unwrap_or(default);
    match method.as_str() {
        "ping" => ok(json!({})),
        // A new album was pushed (LocalBeat Studio): scan now rather than at
        // the next periodic rescan. Any login may ask; a scan only reads.
        "startScan" => {
            let state = state.clone();
            tokio::spawn(async move { crate::rescan(&state).await });
            ok(json!({ "scanStatus": scan_status(true, cat.songs.len(), None) }))
        }
        "getScanStatus" => ok(json!({
            "scanStatus": scan_status(state.is_scanning(), cat.songs.len(), state.last_scan())
        })),
        "getLicense" => ok(json!({ "license": { "valid": true } })),
        "getOpenSubsonicExtensions" => ok(json!({ "openSubsonicExtensions": [] })),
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
            let raw = method == "download" || matches!(p.get("format").map(String::as_str), Some("raw"));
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
        "opus" | "ogg" => "audio/ogg",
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
        "musicBrainzId": a.musicbrainz_id,
    });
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
    if album.cover.is_some() { v["coverArt"] = json!(album.id); }
    v
}
