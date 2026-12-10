//! `stream?format=wav`: decodes a FLAC song on the fly into lossless RIFF WAV
//! using the system `flac` CLI (`flac -d -c --silent`).
//!
//! Used by Fire OS 6 (Android 7.1 / API 25) clients, which lack a platform
//! `MediaCodec` FLAC decoder but play uncompressed PCM WAV natively with zero
//! codec overhead on the TV.

use crate::library::Song;
use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use bytes::Bytes;
use std::io;
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// The `format` value, and the OpenSubsonic extension that declares it.
pub const FORMAT: &str = "wav";
pub const EXTENSION: &str = "localbeatWav";

/// Only FLAC needs on-the-fly WAV decoding (MP3/AAC play natively via `format=raw`).
pub fn can_decode(song: &Song) -> bool {
    song.suffix.eq_ignore_ascii_case("flac")
}

/// Streams the decoded WAV straight from `flac -d -c --silent`.
pub async fn stream(song: &Song) -> io::Result<Response> {
    if !can_decode(song) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("format=wav is only supported for .flac files (got .{})", song.suffix),
        ));
    }
    let mut child = Command::new("flac")
        .arg("-d")
        .arg("-c")
        .arg("--silent")
        .arg("--")
        .arg(&song.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("flac stdout unavailable"))?;
    let id = song.id.clone();

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(8);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdout.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        // Client disconnected (e.g. skipped track): kill_on_drop cleans up `child`.
                        return;
                    }
                }
                Err(e) => {
                    tracing::warn!("wav decode of song {id} failed: {e}");
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
        }
        if let Ok(status) = child.wait().await {
            if !status.success() {
                tracing::warn!("flac exited with {status} for song {id}");
            }
        }
    });

    let mut r = Response::new(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    r.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LibraryFolder;
    use crate::stamp::Stamp;
    use std::path::PathBuf;

    fn dummy_song(suffix: &str) -> Song {
        Song {
            id: "s1".into(),
            path: PathBuf::from("test.flac"),
            folder: LibraryFolder::Flac,
            rel: "test.flac".into(),
            suffix: suffix.into(),
            size: 0,
            modified: 0,
            stamp: Stamp::default(),
            duration_secs: 0,
            bitrate_kbps: 0,
            title: String::new(),
            artist: String::new(),
            album_artist: String::new(),
            album: String::new(),
            track: 0,
            disc: 1,
            year: 0,
            original_date: None,
            genres: Vec::new(),
            moods: Vec::new(),
            energy: None,
            tempo: None,
            vocal: None,
            familiarity: None,
            occasions: Vec::new(),
            song_year: None,
            ai_enriched: None,
            musicbrainz_album_id: String::new(),
            musicbrainz_recording_id: String::new(),
            has_picture: false,
            album_id: String::new(),
        }
    }

    #[test]
    fn can_decode_accepts_flac_only() {
        assert!(can_decode(&dummy_song("flac")));
        assert!(can_decode(&dummy_song("FLAC")));
        assert!(!can_decode(&dummy_song("mp3")));
        assert!(!can_decode(&dummy_song("m4a")));
    }
}
