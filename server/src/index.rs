//! Pre-built catalogue index (`localbeatIndex` OpenSubsonic extension).
//!
//! Built once per library scan in Rust and cached as ready-to-serve JSON bytes
//! with an ETag. Clients (TV, phone) fetch the entire catalogue in one HTTP
//! request instead of paging `getAlbumList2` + `search3`, and warm launches get
//! a `304 Not Modified` in milliseconds via `If-None-Match`.

use bytes::Bytes;
use md5::{Digest, Md5};
use serde::Serialize;
use std::collections::HashMap;
use crate::library::{Album, Song};

/// OpenSubsonic extension name advertised by `getOpenSubsonicExtensions`.
pub const EXTENSION: &str = "localbeatIndex";

#[derive(Debug, Clone)]
pub struct PrebuiltIndex {
    /// Quoted HTTP ETag (`"<md5-hex>"`).
    pub etag: String,
    /// Unquoted revision hash (`<md5-hex>`).
    pub revision: String,
    /// Complete JSON response body for `/rest/getLocalBeatIndex`.
    pub json: Bytes,
}

impl Default for PrebuiltIndex {
    fn default() -> Self {
        build(&HashMap::new(), &HashMap::new(), &[])
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexTrack<'a> {
    id: &'a str,
    path: &'a str,
    size: u64,
    duration_ms: u64,
    date_added: u64,
    title: &'a str,
    artist: &'a str,
    album_artist: &'a str,
    album: &'a str,
    track: u32,
    disc: u32,
    year: u32,
    genre: String,
    mood: String,
    mb_album_id: &'a str,
    cover_art: &'a str,
    suffix: &'a str,
    cd_rip: bool,
}

#[derive(Serialize)]
struct Envelope<'a> {
    #[serde(rename = "subsonic-response")]
    response: ResponseBody<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResponseBody<'a> {
    status: &'static str,
    version: &'static str,
    #[serde(rename = "type")]
    server_type: &'static str,
    server_version: &'static str,
    open_subsonic: bool,
    localbeat_index: IndexBody<'a>,
}

#[derive(Serialize)]
struct IndexBody<'a> {
    version: u32,
    revision: &'a str,
    tracks: &'a [IndexTrack<'a>],
}

/// Builds the pre-serialized index and ETag from a finished scan's songs/albums.
pub fn build(songs: &HashMap<String, Song>, albums: &HashMap<String, Album>, songs_by_title: &[String]) -> PrebuiltIndex {
    let mut tracks = Vec::with_capacity(songs_by_title.len());
    for id in songs_by_title {
        let Some(s) = songs.get(id) else { continue };
        let album = albums.get(&s.album_id);
        let album_artist = if !s.album_artist.is_empty() {
            s.album_artist.as_str()
        } else {
            album.map(|a| a.artist.as_str()).unwrap_or("")
        };
        let year = album
            .and_then(|a| a.original_date.map(|d| d.0))
            .filter(|&y| y > 0)
            .or_else(|| (s.year > 0).then_some(s.year))
            .or_else(|| album.map(|a| a.year).filter(|&y| y > 0))
            .unwrap_or(0);
        let mb_album_id = album
            .map(|a| a.musicbrainz_id.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or(s.musicbrainz_album_id.as_str());
        let cover_art = album
            .filter(|a| a.cover.is_some())
            .map(|a| a.id.as_str())
            .unwrap_or("");
        tracks.push(IndexTrack {
            id: &s.id,
            path: &s.rel,
            size: s.size,
            duration_ms: s.duration_secs * 1000,
            date_added: s.modified,
            title: &s.title,
            artist: &s.artist,
            album_artist,
            album: &s.album,
            track: s.track,
            disc: s.disc.max(1),
            year,
            genre: s.genres.join("; "),
            mood: s.moods.join("; "),
            mb_album_id,
            cover_art,
            suffix: &s.suffix,
            cd_rip: s.suffix.eq_ignore_ascii_case("flac"),
        });
    }

    // Hash the tracks JSON so the revision changes iff any track metadata changed.
    let tracks_bytes = serde_json::to_vec(&tracks).expect("index tracks serialize");
    let revision = hex::encode(Md5::digest(&tracks_bytes));
    let etag = format!("\"{revision}\"");

    let env = Envelope {
        response: ResponseBody {
            status: "ok",
            version: "1.16.1",
            server_type: "LocalBeatServer",
            server_version: env!("CARGO_PKG_VERSION"),
            open_subsonic: true,
            localbeat_index: IndexBody {
                version: 1,
                revision: &revision,
                tracks: &tracks,
            },
        },
    };
    let json = Bytes::from(serde_json::to_vec(&env).expect("index envelope serialize"));
    PrebuiltIndex { etag, revision, json }
}

/// True if an `If-None-Match` header value matches `etag` (handles `*`, weak `W/`, and comma lists).
pub fn etag_matches(header_value: &str, etag: &str) -> bool {
    let target = strip_weak(etag);
    header_value.split(',').any(|part| {
        let p = part.trim();
        p == "*" || strip_weak(p) == target
    })
}

fn strip_weak(s: &str) -> &str {
    s.trim().strip_prefix("W/").unwrap_or(s.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_matching_handles_exact_weak_lists_and_wildcard() {
        let etag = "\"abc123\"";
        assert!(etag_matches("\"abc123\"", etag));
        assert!(etag_matches("W/\"abc123\"", etag));
        assert!(etag_matches("\"other\", \"abc123\"", etag));
        assert!(etag_matches("*", etag));
        assert!(!etag_matches("\"def456\"", etag));
    }

    #[test]
    fn empty_index_serializes_valid_subsonic_envelope() {
        let idx = PrebuiltIndex::default();
        assert!(idx.etag.starts_with('"') && idx.etag.ends_with('"'));
        let v: serde_json::Value = serde_json::from_slice(&idx.json).unwrap();
        assert_eq!(v["subsonic-response"]["status"], "ok");
        assert_eq!(v["subsonic-response"]["localbeatIndex"]["version"], 1);
        assert_eq!(v["subsonic-response"]["localbeatIndex"]["revision"], idx.revision);
        assert_eq!(v["subsonic-response"]["localbeatIndex"]["tracks"].as_array().unwrap().len(), 0);
    }
}
