//! `stream?format=fmp4`: the song's own audio repacked into fragmented MP4,
//! for players that only take MP4 through MediaSource (LocalBeat TV on Vega
//! OS: its player refuses `http://` URLs and raw `.flac` / `.mp3` bytes).
//!
//! A container change only, never a re-encode: ffmpeg copies the audio
//! packets bit for bit (`-c:a copy`). FLAC stays FLAC (`codecs="flac"`),
//! AAC/ALAC stay as they are, MP3 goes in as MP3 (`mp4a.40.34`).
//!
//! - `frag_duration` 1 s: without it ffmpeg puts a whole audio-only song in
//!   one fragment, so nothing could be played until the end.
//! - `delay_moov` rather than `empty_moov`: the moov still comes first (an
//!   init segment, then moof + mdat pairs), but written once the first
//!   fragment is known, so it carries the edit list that trims AAC's
//!   encoder priming (decoded AAC equals the source's). MP3's LAME gapless
//!   header is not carried over: ~1105 samples of priming and the end
//!   padding play as silence, as they do in players that ignore that header.

use crate::library::Song;
use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use bytes::Bytes;
use std::process::Stdio;
use tokio::io::AsyncReadExt;

/// The `format` value, and the OpenSubsonic extension that declares it.
pub const FORMAT: &str = "fmp4";
pub const EXTENSION: &str = "localbeatFmp4";

/// Sources that copy into MP4 as they are. (Opus/Vorbis would too, or not at
/// all; the library has none and LocalBeat TV never plays Opus.)
pub fn can_repack(song: &Song) -> bool {
    matches!(song.suffix.as_str(), "flac" | "m4a" | "mp3")
}

/// ffmpeg's arguments for one file, output on stdout.
pub fn ffmpeg_args(path: &std::path::Path) -> Vec<std::ffi::OsString> {
    let os = |args: &[&str]| args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let mut a = os(&["-nostdin", "-hide_banner", "-loglevel", "error", "-i"]);
    a.push(path.into());
    a.extend(os(&[
        "-map", "0:a:0", // the audio only (not the embedded cover)
        "-map_metadata", "-1", "-c:a", "copy",
        "-frag_duration", "1000000",
        "-f", "mp4", "-movflags", "frag_keyframe+delay_moov+default_base_moof",
        "pipe:1",
    ]));
    a
}

/// The repacked song, sent as ffmpeg writes it (no length, no seeking).
/// ffmpeg stops if the player hangs up.
pub fn stream(song: &Song) -> std::io::Result<Response> {
    let mut child = tokio::process::Command::new("ffmpeg")
        .args(ffmpeg_args(&song.path))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let id = song.id.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        let errors = tokio::spawn(async move {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s).await;
            s
        });
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match out.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        return; // the player hung up: dropping `child` stops ffmpeg
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
        }
        let status = child.wait().await;
        if !matches!(status, Ok(s) if s.success()) {
            let msg = errors.await.unwrap_or_default();
            tracing::warn!("fmp4 of song {id} failed ({status:?}): {}", msg.trim());
            // Cut the reply short so the player sees an error, not a whole song.
            let _ = tx.send(Err(std::io::Error::other("ffmpeg failed"))).await;
        }
    });
    let mut r = Response::new(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mp4"));
    r.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
    Ok(r)
}
