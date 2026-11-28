//! The OpenSubsonic calls LocalBeat uses, with JSON responses shaped like
//! Navidrome's (so the same client code works with both).
//! Spec: https://opensubsonic.netlify.app/

// Checks return the error reply itself (`Result<_, Response>`); it is big,
// but only made on the way out.
#![allow(clippy::result_large_err)]

use crate::AppState;
use crate::library::{Album, Catalogue, Song, cover_bytes, fold, iso8601};
use crate::playlists::{Entry, Lookup, Playlist};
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

/// Subsonic auth: `t = md5(password + s)`, or `p` (plain, or `enc:` + hex).
pub fn authenticate(state: &AppState, p: &Params) -> Result<(), Response> {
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
    let (req, p) = match read_params(req).await {
        Ok(x) => x,
        Err(r) => return r,
    };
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
            let full = matches!(p.get("full").map(String::as_str), Some("true" | "1"));
            tokio::spawn(async move { crate::rescan_with(&state, full).await });
            ok(json!({ "scanStatus": scan_status(true, cat.songs.len(), None) }))
        }
        "getScanStatus" => ok(json!({
            "scanStatus": scan_status(state.is_scanning(), cat.songs.len(), state.last_scan())
        })),
        "getLicense" => ok(json!({ "license": { "valid": true } })),
        "getOpenSubsonicExtensions" => ok(json!({ "openSubsonicExtensions": [
            { "name": "formPost", "versions": [1] },
            { "name": PLAYLIST_SHARING, "versions": [1] },
            { "name": AI_TAGS, "versions": [1] },
            { "name": crate::status::EXTENSION, "versions": [1] },
            { "name": crate::fmp4::EXTENSION, "versions": [1] },
        ] })),
        // The server computer, its disks and the library's size (LocalBeat
        // Studio's "Server status" window). Any login: system facts only.
        "getServerStatus" => ok(json!({ "serverStatus": crate::status::status(&state).await })),
        "getPlaylists" | "getPlaylist" | "createPlaylist" | "updatePlaylist" | "deletePlaylist" => {
            playlist_call(&state, &cat, &method, &p)
        }
        // The users, for sharing a playlist (any login; names only).
        "getUsers" => {
            let users: Vec<Value> = state.user_names().into_iter().map(|u| json!({ "username": u })).collect();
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

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn playlist_call(state: &AppState, cat: &Catalogue, method: &str, p: &Params) -> Response {
    let Some(mut lists) = state.playlists.lock() else {
        return error(code::GENERIC, "Playlists are not set up on this server");
    };
    let me = state.user_of(p.get("u").map(String::as_str).unwrap_or_default());
    let lookup = Lookup::new(cat);
    let saved = |r: std::io::Result<()>| {
        r.map_err(|e| {
            tracing::warn!("saving a playlist: {e}");
            error(code::GENERIC, "Couldn't save the playlist")
        })
    };
    match method {
        "getPlaylists" => {
            let mut shown: Vec<&Playlist> = lists.map.values().filter(|pl| pl.visible_to(&me)).collect();
            // Mine first, then others', each by name.
            shown.sort_by_cached_key(|pl| (pl.owner != me, crate::library::sort_key(&pl.name), pl.id.clone()));
            let list: Vec<Value> = shown.into_iter().map(|pl| playlist_json(pl, &me, &lookup, false)).collect();
            ok(json!({ "playlists": { "playlist": list } }))
        }
        "getPlaylist" => match p.get("id").and_then(|id| lists.map.get(id)).filter(|pl| pl.visible_to(&me)) {
            Some(pl) => ok(json!({ "playlist": playlist_json(pl, &me, &lookup, true) })),
            None => error(code::NOT_FOUND, "Playlist not found"),
        },
        "createPlaylist" => {
            let entries = match songs_for(&p.all("songId"), cat) {
                Ok(e) => e,
                Err(r) => return r,
            };
            let shared = match shared_with(state, p, &me) {
                Ok(s) => s,
                Err(r) => return r,
            };
            let name = p.get("name").map(|n| n.trim()).filter(|n| !n.is_empty());
            let mut pl = match p.get("playlistId") {
                // An existing one: its songs replaced (how clients reorder).
                Some(id) => match editable(&lists.map, id, &me) {
                    Ok(pl) => pl.clone(),
                    Err(r) => return r,
                },
                None => {
                    let Some(name) = name else { return error(code::MISSING_PARAM, "Missing parameter: name or playlistId") };
                    let t = now();
                    Playlist {
                        id: lists.new_id(),
                        name: name.to_string(),
                        comment: String::new(),
                        owner: me.clone(),
                        public: false,
                        shared_with: Vec::new(),
                        created: t,
                        changed: t,
                        entries: Vec::new(),
                    }
                }
            };
            if let Some(name) = name {
                pl.name = name.to_string();
            }
            if let Some(s) = shared {
                pl.shared_with = s;
            }
            pl.entries = entries;
            pl.changed = now();
            if let Err(r) = saved(lists.put(pl.clone())) {
                return r;
            }
            ok(json!({ "playlist": playlist_json(&pl, &me, &lookup, true) }))
        }
        "updatePlaylist" => {
            let Some(id) = p.get("playlistId") else { return error(code::MISSING_PARAM, "Missing parameter: playlistId") };
            let mut pl = match editable(&lists.map, id, &me) {
                Ok(pl) => pl.clone(),
                Err(r) => return r,
            };
            let adds = match songs_for(&p.all("songIdToAdd"), cat) {
                Ok(e) => e,
                Err(r) => return r,
            };
            let shared = match shared_with(state, p, &me) {
                Ok(s) => s,
                Err(r) => return r,
            };
            // Indices count the songs shown (found), not the missing ones.
            let shown: Vec<usize> =
                pl.entries.iter().enumerate().filter(|(_, e)| lookup.find(e).is_some()).map(|(i, _)| i).collect();
            let mut removed = std::collections::HashSet::new();
            for i in p.all("songIndexToRemove") {
                match i.trim().parse::<usize>().ok().and_then(|i| shown.get(i)) {
                    Some(&stored) => {
                        removed.insert(stored);
                    }
                    None => return error(code::GENERIC, &format!("No song at index {i}")),
                }
            }
            let public = match p.get("public").map(String::as_str) {
                None => None,
                Some("true") => Some(true),
                Some("false") => Some(false),
                Some(other) => return error(code::GENERIC, &format!("public must be true or false, not {other}")),
            };
            pl.entries = pl.entries.into_iter().enumerate().filter(|(i, _)| !removed.contains(i)).map(|(_, e)| e).collect();
            pl.entries.extend(adds);
            if let Some(name) = p.get("name").map(|n| n.trim()).filter(|n| !n.is_empty()) {
                pl.name = name.to_string();
            }
            if let Some(comment) = p.get("comment") {
                pl.comment = comment.trim().to_string();
            }
            if let Some(public) = public {
                pl.public = public;
            }
            if let Some(s) = shared {
                pl.shared_with = s;
            }
            pl.changed = now();
            match saved(lists.put(pl)) {
                Ok(()) => ok(json!({})),
                Err(r) => r,
            }
        }
        "deletePlaylist" => {
            let Some(id) = p.get("id").cloned() else { return error(code::MISSING_PARAM, "Missing parameter: id") };
            if let Err(r) = editable(&lists.map, &id, &me) {
                return r;
            }
            match saved(lists.remove(&id)) {
                Ok(()) => ok(json!({})),
                Err(r) => r,
            }
        }
        _ => error(code::GENERIC, &format!("Not implemented: {method}")),
    }
}

/// A playlist `me` may change: not found (or not visible) is 70, someone
/// else's is 50.
fn editable<'a>(map: &'a HashMap<String, Playlist>, id: &str, me: &str) -> Result<&'a Playlist, Response> {
    match map.get(id).filter(|pl| pl.visible_to(me)) {
        None => Err(error(code::NOT_FOUND, "Playlist not found")),
        Some(pl) if !pl.editable_by(me) => Err(error(code::NOT_AUTHORIZED, "Only its owner can change this playlist")),
        Some(pl) => Ok(pl),
    }
}

/// Song IDs to entries; an unknown ID refuses the whole call (a silently
/// shorter playlist would mislead).
fn songs_for(ids: &[&str], cat: &Catalogue) -> Result<Vec<Entry>, Response> {
    ids.iter()
        .filter(|id| !id.is_empty())
        .map(|id| cat.songs.get(*id).map(Entry::of).ok_or_else(|| error(code::NOT_FOUND, &format!("Song not found: {id}"))))
        .collect()
}

/// `sharedWith` (repeated, or comma-separated): None when not given; given
/// empty, nobody. Unknown users refuse the call; the owner is left out.
fn shared_with(state: &AppState, p: &Params, me: &str) -> Result<Option<Vec<String>>, Response> {
    let given = p.all("sharedWith");
    if given.is_empty() {
        return Ok(None);
    }
    let users = state.user_names();
    let mut out: Vec<String> = Vec::new();
    for u in given.iter().flat_map(|v| v.split(',')).map(str::trim).filter(|u| !u.is_empty() && *u != me) {
        if !users.iter().any(|x| x == u) {
            return Err(error(code::NOT_FOUND, &format!("No such user: {u}")));
        }
        if !out.iter().any(|x| x == u) {
            out.push(u.to_string());
        }
    }
    Ok(Some(out))
}

fn playlist_json(pl: &Playlist, me: &str, lookup: &Lookup, with_songs: bool) -> Value {
    let found: Vec<&Song> = pl.entries.iter().filter_map(|e| lookup.find(e)).collect();
    let mut v = json!({
        "id": pl.id,
        "name": pl.name,
        "comment": pl.comment,
        "owner": pl.owner,
        "public": pl.public,
        "songCount": found.len(),
        "duration": found.iter().map(|s| s.duration_secs).sum::<u64>(),
        "created": iso8601(pl.created),
        "changed": iso8601(pl.changed),
        "readonly": !pl.editable_by(me),
        "missing": pl.entries.len() - found.len(),
    });
    if pl.editable_by(me) {
        v["sharedWith"] = json!(pl.shared_with);
    }
    if let Some(a) = found.iter().filter_map(|s| lookup.cat.albums.get(&s.album_id)).find(|a| a.cover.is_some()) {
        v["coverArt"] = json!(a.id);
    }
    if with_songs {
        v["entry"] = Value::Array(
            found.iter().filter_map(|s| lookup.cat.albums.get(&s.album_id).map(|a| song_json(s, a))).collect(),
        );
    }
    v
}
