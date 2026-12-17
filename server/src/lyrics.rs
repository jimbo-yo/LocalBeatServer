//! Song lyrics (LocalBeat Studio ADR-0002): the FLAC's `LYRICS` tag, LRC text
//! when synced, else plain. Studio fetches them from LRCLIB and writes them
//! here through `localbeat-retag` ([`write`]); clients read them with
//! OpenSubsonic `getLyricsBySongId` ([`structured`]).

use std::path::Path;

use anyhow::{Context, Result, bail};
use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::AudioFile;
use lofty::ogg::tag::VorbisComments;
use md5::{Digest, Md5};
use serde_json::{Value, json};

/// The OpenSubsonic extension (`getLyricsBySongId`).
pub const EXTENSION: &str = "songLyrics";
const TAG: &str = "LYRICS";
/// Read as lyrics too (Picard and others), never written.
const OTHER_TAG: &str = "UNSYNCEDLYRICS";

fn is_flac(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("flac"))
}

fn parse_relaxed() -> ParseOptions {
    ParseOptions::new().parsing_mode(ParsingMode::Relaxed)
}

fn lyrics_in(vc: &VorbisComments) -> Option<String> {
    [TAG, OTHER_TAG]
        .iter()
        .filter_map(|k| vc.get(k))
        .map(str::trim)
        .find(|t| !t.is_empty())
        .map(str::to_string)
}

/// The fingerprint Studio keeps of lyrics it wrote (MD5 of the trimmed text,
/// hex; the same as Studio's `lyrics::md5_hex`).
pub fn md5_hex(text: &str) -> String {
    hex::encode(Md5::digest(text.trim().as_bytes()))
}

/// The lyrics in a FLAC, if any (other formats: none).
pub fn read(path: &Path) -> Result<Option<String>> {
    if !is_flac(path) {
        return Ok(None);
    }
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let flac = lofty::flac::FlacFile::read_from(&mut f, parse_relaxed())
        .with_context(|| format!("reading FLAC {}", path.display()))?;
    Ok(flac.vorbis_comments().and_then(lyrics_in))
}

/// Writes `text` as the FLAC's `LYRICS` (None removes it), keeping the
/// modified time, only if the file has no lyrics or has the ones Studio wrote
/// (`ours_md5`). Returns false, changing nothing, when other lyrics are there.
pub fn write(path: &Path, text: Option<&str>, ours_md5: Option<&str>) -> Result<bool> {
    if !is_flac(path) {
        bail!("lyrics are only kept in FLAC files");
    }
    let orig_mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut flac = {
        let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        lofty::flac::FlacFile::read_from(&mut f, parse_relaxed())
            .with_context(|| format!("reading FLAC {}", path.display()))?
    };
    if flac.vorbis_comments().is_none() {
        flac.set_vorbis_comments(VorbisComments::new());
    }
    let vc = flac.vorbis_comments_mut().unwrap();
    let existing = lyrics_in(vc);
    if let Some(e) = &existing
        && ours_md5 != Some(md5_hex(e).as_str())
    {
        return Ok(false);
    }
    if text.is_none() && existing.is_none() {
        return Ok(true);
    }
    let _ = vc.remove(TAG);
    if let Some(t) = text.map(str::trim).filter(|t| !t.is_empty()) {
        vc.insert(TAG.to_string(), t.to_string());
    }
    flac.save_to_path(path, WriteOptions::default())
        .with_context(|| format!("saving FLAC {}", path.display()))?;
    if let Some(mtime) = orig_mtime {
        let _ = std::fs::File::options().write(true).open(path).and_then(|f| f.set_modified(mtime));
    }
    Ok(true)
}

/// The leading `[mm:ss(.xx)]` times of a line (in ms) and the text after them.
fn line_times(mut l: &str) -> (Vec<i64>, &str) {
    let mut times = Vec::new();
    while let Some(rest) = l.strip_prefix('[') {
        let Some(end) = rest.find(']') else { break };
        let Some(t) = parse_time(&rest[..end]) else { break };
        times.push(t);
        l = &rest[end + 1..];
    }
    (times, l)
}

fn parse_time(s: &str) -> Option<i64> {
    let (m, sec) = s.split_once(':')?;
    if m.is_empty() || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sec = sec.replace(':', ".");
    if sec.is_empty() || !sec.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let secs: f64 = sec.parse().ok()?;
    Some(((m.parse::<f64>().ok()? * 60.0 + secs) * 1000.0).round() as i64)
}

/// `getLyricsBySongId`'s `lyricsList` for a song's lyrics: one
/// `structuredLyrics` set, synced (lines with `start` in ms) if the text is
/// LRC, else plain lines. No lyrics = an empty list.
pub fn structured(text: Option<&str>, artist: &str, title: &str) -> Value {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return json!({ "structuredLyrics": [] });
    };
    let mut timed: Vec<(i64, String)> = Vec::new();
    for l in text.lines() {
        let (times, rest) = line_times(l.trim());
        for t in times {
            timed.push((t, rest.trim().to_string()));
        }
    }
    let (synced, lines): (bool, Vec<Value>) = if timed.is_empty() {
        (false, text.lines().map(|l| json!({ "value": l.trim_end() })).collect())
    } else {
        timed.sort_by_key(|(t, _)| *t);
        (true, timed.into_iter().map(|(t, v)| json!({ "start": t, "value": v })).collect())
    };
    json!({ "structuredLyrics": [{
        "displayArtist": artist,
        "displayTitle": title,
        "lang": "xxx",
        "offset": 0,
        "synced": synced,
        "line": lines,
    }] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_studio() {
        // Studio: format!("{:x}", md5::compute(text.trim())).
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex("  abc\n"), md5_hex("abc"));
    }

    #[test]
    fn structured_synced_and_plain() {
        let v = structured(Some("[ar:x]\n[00:01.50]One\n[01:02.00][00:30]Two\n"), "A", "T");
        let set = &v["structuredLyrics"][0];
        assert_eq!(set["synced"], true);
        assert_eq!(set["displayTitle"], "T");
        let starts: Vec<i64> = set["line"].as_array().unwrap().iter().map(|l| l["start"].as_i64().unwrap()).collect();
        assert_eq!(starts, [1500, 30_000, 62_000]);
        assert_eq!(set["line"][1]["value"], "Two");

        let v = structured(Some("a\n[Chorus]\nb"), "A", "T");
        let set = &v["structuredLyrics"][0];
        assert_eq!(set["synced"], false);
        assert_eq!(set["line"].as_array().unwrap().len(), 3);
        assert!(set["line"][0].get("start").is_none());

        assert_eq!(structured(None, "A", "T")["structuredLyrics"], json!([]));
        assert_eq!(structured(Some("  "), "A", "T")["structuredLyrics"], json!([]));
    }
}
