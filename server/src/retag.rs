//! In-place tag and cover art updates for `localbeat-server retag <MUSIC>`
//! (called by `localbeat-writer-session` on `localbeat-retag` from LocalBeat Studio).
//!
//! Reads JSON lines on stdin:
//!   {"path":"Artist/Album/01. Song.flac","genres":["Rock","Hard Rock"],"moods":["Energetic"],"ai_enriched":"v1"}
//! or a batch of paths with the same tags and/or cover image:
//!   {"paths":["Artist/Album/01. Song.flac",...],"genres":[...],"moods":[...],"ai_enriched":"v1","cover_b64":"...","cover_mime":"image/jpeg"}
//!
//! The tags are written by [`crate::tags::write`] (each format's own tag, the
//! modified second kept); this module reads the requests, checks the paths and
//! writes the album folder's cover file.

use anyhow::{Context, Result, bail};
use lofty::picture::MimeType;
use serde::Deserialize;
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use crate::layout::{self, Layout};
use crate::tags;

const MAX_COVER_BYTES: usize = 15 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct RetagRequest {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub genres: Option<Vec<String>>,
    #[serde(default)]
    pub moods: Option<Vec<String>>,
    /// `Some(Some("High"))` sets it, `Some(None)` removes it, `None` leaves it alone.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub energy: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub tempo: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub vocal: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub familiarity: Option<Option<String>>,
    #[serde(default)]
    pub occasions: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option_u16")]
    pub song_year: Option<Option<u16>>,
    /// `Some(Some("v2"))` sets it, `Some(None)` removes it, `None` leaves it alone.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub ai_enriched: Option<Option<String>>,
    /// Optional front cover image (base64-encoded JPEG/PNG/WebP/GIF).
    #[serde(default)]
    pub cover_b64: Option<String>,
    /// Optional MIME type hint for `cover_b64` (sniffed from magic bytes if omitted).
    #[serde(default)]
    pub cover_mime: Option<String>,
}

fn deserialize_double_option<'de, D>(d: D) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(d)?))
}

fn deserialize_double_option_u16<'de, D>(d: D) -> std::result::Result<Option<Option<u16>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<u16>::deserialize(d)?))
}

/// Decodes standard base64 (ignoring ASCII whitespace) up to `MAX_COVER_BYTES`.
pub fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => 255,
            _ => bail!("invalid base64 byte"),
        };
        vals.push(v);
    }
    if vals.len() % 4 != 0 {
        bail!("truncated base64 input");
    }
    let est = (vals.len() / 4) * 3;
    if est > MAX_COVER_BYTES + 3 {
        bail!("cover image exceeds {} MiB limit", MAX_COVER_BYTES / (1024 * 1024));
    }
    let mut out = Vec::with_capacity(est);
    for chunk in vals.chunks_exact(4) {
        let (a, b, c, d) = (chunk[0], chunk[1], chunk[2], chunk[3]);
        if a == 255 || b == 255 {
            bail!("invalid base64 padding");
        }
        out.push((a << 2) | (b >> 4));
        if c != 255 {
            out.push((b << 4) | (c >> 2));
            if d != 255 {
                out.push((c << 6) | d);
            }
        } else if d != 255 {
            bail!("invalid base64 padding");
        }
    }
    if out.len() > MAX_COVER_BYTES {
        bail!("cover image exceeds {} MiB limit", MAX_COVER_BYTES / (1024 * 1024));
    }
    Ok(out)
}

fn detect_mime(bytes: &[u8], hint: Option<&str>) -> Result<MimeType> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(MimeType::Jpeg);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Ok(MimeType::Png);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok(MimeType::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok(MimeType::Unknown("image/webp".to_string()));
    }
    if let Some(h) = hint {
        match h.trim().to_ascii_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => return Ok(MimeType::Jpeg),
            "image/png" => return Ok(MimeType::Png),
            "image/gif" => return Ok(MimeType::Gif),
            _ => {}
        }
    }
    bail!("unrecognized cover image format")
}

fn cover_file_name(mime: &MimeType) -> &'static str {
    match mime {
        MimeType::Png => "cover.png",
        _ => "cover.jpg",
    }
}

/// Writes `cover.jpg` or `cover.png` atomically in `dir`.
fn write_folder_cover(dir: &Path, bytes: &[u8], mime: &MimeType) -> Result<()> {
    let name = cover_file_name(mime);
    let dest = dir.join(name);
    let tmp = dir.join(format!(".{name}.part"));
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &dest).with_context(|| format!("renaming {}", dest.display()))?;
    // Remove stale alternate extension so server's cover lookup always picks the new one.
    let alt = if name == "cover.png" { "cover.jpg" } else { "cover.png" };
    let _ = std::fs::remove_file(dir.join(alt));
    Ok(())
}

/// Processes JSONL requests from `reader` against the library and writes status
/// lines to `writer`. Only playable files are retagged.
pub fn process_stream(layout: &Layout, reader: impl BufRead, mut writer: impl Write) -> Result<()> {
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: RetagRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                writeln!(writer, "error <json>: {e}")?;
                continue;
            }
        };
        let cover_decoded = match &req.cover_b64 {
            Some(b64) => match decode_base64(b64).and_then(|bytes| {
                let mime = detect_mime(&bytes, req.cover_mime.as_deref())?;
                Ok((bytes, mime))
            }) {
                Ok(c) => Some(c),
                Err(e) => {
                    writeln!(writer, "error <cover>: {e:#}")?;
                    continue;
                }
            },
            None => None,
        };
        let cover_ref = cover_decoded.as_ref().map(|(b, m)| (b.as_slice(), m));
        let mut paths = req.paths;
        if let Some(p) = req.path {
            paths.push(p);
        }
        let energy = req.energy.as_ref().map(|o| o.as_deref());
        let tempo = req.tempo.as_ref().map(|o| o.as_deref());
        let vocal = req.vocal.as_ref().map(|o| o.as_deref());
        let familiarity = req.familiarity.as_ref().map(|o| o.as_deref());
        let marker = req.ai_enriched.as_ref().map(|o| o.as_deref());
        let mut cover_dirs_done: HashSet<PathBuf> = HashSet::new();
        for rel in paths {
            let rel = rel.trim_end_matches('\r');
            if !layout::valid_song_path(rel) || !layout::is_playable(rel) {
                writeln!(writer, "refused {rel}")?;
                continue;
            }
            let targets = layout.find(rel);
            if targets.is_empty() {
                writeln!(writer, "missing {rel}")?;
                continue;
            }
            for (folder, full) in targets {
                let change = tags::Change {
                    genres: req.genres.as_deref(),
                    moods: req.moods.as_deref(),
                    energy,
                    tempo,
                    vocal,
                    familiarity,
                    occasions: req.occasions.as_deref(),
                    song_year: req.song_year,
                    ai_enriched: marker,
                    cover: cover_ref,
                };
                match tags::write(&full, &change) {
                    Ok(()) => {
                        if let Some((bytes, mime)) = cover_ref {
                            if let Some(dir) = full.parent() {
                                if cover_dirs_done.insert(dir.to_path_buf()) {
                                    let _ = write_folder_cover(dir, bytes, mime);
                                }
                            }
                        }
                        writeln!(writer, "updated {folder}/{rel}")?;
                    }
                    Err(e) => writeln!(writer, "error {folder}/{rel}: {e:#}")?,
                }
            }
        }
    }
    writer.flush()?;
    Ok(())
}

/// CLI entrypoint: `localbeat-server retag <MUSIC>`.
pub fn cli(args: &[String]) -> Result<()> {
    let Some(lib) = args.first() else {
        bail!("usage: localbeat-server retag <MUSIC>");
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    process_stream(&Layout::new(lib), stdin.lock(), stdout.lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_mime_detection() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let b64 = "/9j/4AAQ";
        assert_eq!(decode_base64(b64).unwrap(), jpeg);
        assert_eq!(detect_mime(&jpeg, None).unwrap(), MimeType::Jpeg);
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(detect_mime(&png, None).unwrap(), MimeType::Png);
        assert!(detect_mime(b"not an image", None).is_err());
    }

    #[test]
    fn process_stream_refuses_bad_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("FLAC")).unwrap();
        let input = concat!(
            "{\"path\":\"../escape.flac\",\"genres\":[\"Rock\"]}\n",
            "{\"path\":\"/abs.flac\",\"genres\":[\"Rock\"]}\n",
            "{\"path\":\"Artist/Album/cover.jpg\",\"genres\":[\"Rock\"]}\n",
            "{\"path\":\"Artist/Album/01. Missing.flac\",\"genres\":[\"Rock\"]}\n",
        );
        let mut out = Vec::new();
        process_stream(&Layout::new(dir.path()), input.as_bytes(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "refused ../escape.flac",
                "refused /abs.flac",
                "refused Artist/Album/cover.jpg",
                "missing Artist/Album/01. Missing.flac",
            ]
        );
    }

    #[test]
    fn retag_request_distinguishes_omitted_vs_null_vs_value() {
        let v1: RetagRequest = serde_json::from_str(r#"{"path":"A/B/01.flac","genres":["Rock"]}"#).unwrap();
        assert_eq!(v1.energy, None);
        assert_eq!(v1.song_year, None);
        assert_eq!(v1.occasions, None);

        let clear: RetagRequest = serde_json::from_str(
            r#"{"path":"A/B/01.flac","energy":null,"tempo":null,"vocal":null,"familiarity":null,"occasions":[],"song_year":null,"ai_enriched":null}"#
        ).unwrap();
        assert_eq!(clear.energy, Some(None));
        assert_eq!(clear.tempo, Some(None));
        assert_eq!(clear.vocal, Some(None));
        assert_eq!(clear.familiarity, Some(None));
        assert_eq!(clear.occasions, Some(vec![]));
        assert_eq!(clear.song_year, Some(None));
        assert_eq!(clear.ai_enriched, Some(None));

        let v2: RetagRequest = serde_json::from_str(
            r#"{"path":"A/B/01.flac","energy":"Medium","tempo":"Mid","vocal":"Instrumental","familiarity":"Deep cut","occasions":["Studying","Rainy Day"],"song_year":1977,"ai_enriched":"v2"}"#
        ).unwrap();
        assert_eq!(v2.energy, Some(Some("Medium".into())));
        assert_eq!(v2.song_year, Some(Some(1977)));
        assert_eq!(v2.occasions, Some(vec!["Studying".into(), "Rainy Day".into()]));
    }
}
