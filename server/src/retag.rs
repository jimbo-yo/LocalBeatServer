//! In-place tag and cover art updates for `localbeat-server retag <LIBRARY>`
//! (called by `localbeat-writer-session` on `localbeat-retag` from LocalBeat Studio).
//!
//! Reads JSON lines on stdin:
//!   {"path":"Artist/Album/01. Song.flac","genres":["Rock","Hard Rock"],"moods":["Energetic"],"ai_enriched":"v1"}
//! or a batch of paths with the same tags and/or cover image:
//!   {"paths":["Artist/Album/01. Song.flac",...],"genres":[...],"moods":[...],"ai_enriched":"v1","cover_b64":"...","cover_mime":"image/jpeg"}
//!
//! Writes GENRE, MOOD, LOCALBEAT_AI_ENRICHED and/or front cover art using the
//! format's native tag (so custom tags like ACCURATERIP/CDTOC are never lost)
//! while preserving file modification time (`mtime`), so "Recently added" stays
//! intact; the server's scanner detects the change via `ctime` (inode change time).

use anyhow::{Context, Result, anyhow, bail};
use lofty::TextEncoding;
use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::FileType;
use lofty::id3::v2::{ExtendedTextFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::tag::VorbisComments;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag};
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

pub const AI_ENRICHED_KEY: &str = "LOCALBEAT_AI_ENRICHED";

const FOLDERS: &[&str] = &["FLAC", "Miscellaneous"];
const AUDIO_EXTS: &[&str] = &["flac", "mp3", "m4a", "ogg", "oga", "opus"];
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
    /// `Some(Some("v1"))` sets it, `Some(None)` removes it, `None` leaves it alone.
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

fn parse_relaxed() -> ParseOptions {
    ParseOptions::new().parsing_mode(ParsingMode::Relaxed)
}

fn mp4_freeform(name: &'static str) -> AtomIdent<'static> {
    AtomIdent::Freeform {
        mean: Cow::Borrowed("com.apple.iTunes"),
        name: Cow::Borrowed(name),
    }
}

fn split_multi(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for s in raw {
        for part in s.split([';', '\0']) {
            let p = part.trim();
            if !p.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(p)) {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// Validates a library-relative audio path (same rules as `localbeat-remove`).
pub fn valid_rel(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains("//") {
        return false;
    }
    let wrapped = format!("/{rel}/");
    if wrapped.contains("/../") || wrapped.contains("/./") {
        return false;
    }
    Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| AUDIO_EXTS.iter().any(|a| ext.eq_ignore_ascii_case(a)))
}

/// Resolves `rel` under `library/FLAC` and/or `library/Miscellaneous`, refusing
/// symlinks or anything that resolves outside the library folder.
fn resolve_targets(library: &Path, rel: &str) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    for &folder in FOLDERS {
        let root = library.join(folder);
        let Ok(canon_root) = std::fs::canonicalize(&root) else { continue };
        let candidate = root.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&candidate) else { continue };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(canon_file) = std::fs::canonicalize(&candidate) else { continue };
        if canon_file == canon_root.join(rel) {
            out.push((folder, canon_file));
        }
    }
    out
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

fn make_front_picture(bytes: &[u8], mime: &MimeType) -> Picture {
    Picture::unchecked(bytes.to_vec())
        .pic_type(PictureType::CoverFront)
        .mime_type(mime.clone())
        .build()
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

/// Reads multi-value `MOOD` from any tag type lofty supports.
pub fn read_moods(tag: &Tag) -> Vec<String> {
    split_multi(tag.get_strings(ItemKey::Mood).map(str::to_string))
}

/// Reads `LOCALBEAT_AI_ENRICHED` directly from the format's native tag.
pub fn read_ai_enriched_path(path: &Path, file_type: FileType) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let opts = parse_relaxed();
    match file_type {
        FileType::Flac => {
            let flac = lofty::flac::FlacFile::read_from(&mut f, opts).ok()?;
            flac.vorbis_comments()?.get(AI_ENRICHED_KEY).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        }
        FileType::Vorbis => {
            let v = VorbisFile::read_from(&mut f, opts).ok()?;
            v.vorbis_comments().get(AI_ENRICHED_KEY).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        }
        FileType::Opus => {
            let o = OpusFile::read_from(&mut f, opts).ok()?;
            o.vorbis_comments().get(AI_ENRICHED_KEY).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        }
        FileType::Mpeg => {
            let m = MpegFile::read_from(&mut f, opts).ok()?;
            let id3 = m.id3v2()?;
            id3.iter().find_map(|frame| match frame {
                Frame::UserText(u) if u.description.eq_ignore_ascii_case(AI_ENRICHED_KEY) => {
                    let t = u.content.trim();
                    (!t.is_empty()).then(|| t.to_string())
                }
                _ => None,
            })
        }
        FileType::Mp4 => {
            let m = Mp4File::read_from(&mut f, opts).ok()?;
            let ilst = m.ilst()?;
            let atom = ilst.get(&mp4_freeform(AI_ENRICHED_KEY))?;
            atom.data().find_map(|d| match d {
                AtomData::UTF8(s) | AtomData::UTF16(s) => {
                    let t = s.trim();
                    (!t.is_empty()).then(|| t.to_string())
                }
                _ => None,
            })
        }
        _ => None,
    }
}

/// Writes genres, moods, and/or the AI-enriched marker into `path`, preserving
/// its modification time (`mtime`).
pub fn write_tags(
    path: &Path,
    genres: Option<&[String]>,
    moods: Option<&[String]>,
    ai_enriched: Option<Option<&str>>,
) -> Result<()> {
    write_tags_and_cover(path, genres, moods, ai_enriched, None)
}

/// Writes genres, moods, AI-enriched marker, and/or front cover art into `path`,
/// preserving its modification time (`mtime`).
pub fn write_tags_and_cover(
    path: &Path,
    genres: Option<&[String]>,
    moods: Option<&[String]>,
    ai_enriched: Option<Option<&str>>,
    cover: Option<(&[u8], &MimeType)>,
) -> Result<()> {
    let orig_mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let probe = lofty::probe::Probe::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .guess_file_type()
        .with_context(|| format!("detecting format of {}", path.display()))?;
    let ft = probe.file_type().ok_or_else(|| anyhow!("unsupported audio format: {}", path.display()))?;

    let clean = |xs: Option<&[String]>| -> Option<Vec<String>> {
        xs.map(|v| v.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
    };
    let gs = clean(genres);
    let ms = clean(moods);
    let marker = ai_enriched.map(|o| o.map(str::trim).filter(|s| !s.is_empty()));

    match ft {
        FileType::Flac => {
            let mut flac = {
                let mut f = std::fs::File::open(path)?;
                lofty::flac::FlacFile::read_from(&mut f, parse_relaxed())
                    .with_context(|| format!("reading FLAC {}", path.display()))?
            };
            if gs.is_some() || ms.is_some() || marker.is_some() {
                if flac.vorbis_comments().is_none() {
                    flac.set_vorbis_comments(VorbisComments::new());
                }
                edit_vorbis(flac.vorbis_comments_mut().unwrap(), gs.as_deref(), ms.as_deref(), marker);
            }
            if let Some((bytes, mime)) = cover {
                let pic = make_front_picture(bytes, mime);
                let _ = flac.remove_picture_type(PictureType::CoverFront);
                flac.insert_picture(pic, None)
                    .with_context(|| format!("embedding cover in FLAC {}", path.display()))?;
            }
            flac.save_to_path(path, WriteOptions::default())
                .with_context(|| format!("saving FLAC {}", path.display()))?;
        }
        FileType::Vorbis => {
            let mut v = {
                let mut f = std::fs::File::open(path)?;
                VorbisFile::read_from(&mut f, parse_relaxed())
                    .with_context(|| format!("reading Ogg Vorbis {}", path.display()))?
            };
            edit_vorbis(v.vorbis_comments_mut(), gs.as_deref(), ms.as_deref(), marker);
            if let Some((bytes, mime)) = cover {
                let pic = make_front_picture(bytes, mime);
                let _ = v.vorbis_comments_mut().remove_picture_type(PictureType::CoverFront);
                v.vorbis_comments_mut()
                    .insert_picture(pic, None)
                    .with_context(|| format!("embedding cover in Ogg Vorbis {}", path.display()))?;
            }
            v.save_to_path(path, WriteOptions::default())
                .with_context(|| format!("saving Ogg Vorbis {}", path.display()))?;
        }
        FileType::Opus => {
            let mut o = {
                let mut f = std::fs::File::open(path)?;
                OpusFile::read_from(&mut f, parse_relaxed())
                    .with_context(|| format!("reading Opus {}", path.display()))?
            };
            edit_vorbis(o.vorbis_comments_mut(), gs.as_deref(), ms.as_deref(), marker);
            if let Some((bytes, mime)) = cover {
                let pic = make_front_picture(bytes, mime);
                let _ = o.vorbis_comments_mut().remove_picture_type(PictureType::CoverFront);
                o.vorbis_comments_mut()
                    .insert_picture(pic, None)
                    .with_context(|| format!("embedding cover in Opus {}", path.display()))?;
            }
            o.save_to_path(path, WriteOptions::default())
                .with_context(|| format!("saving Opus {}", path.display()))?;
        }
        FileType::Mpeg => {
            let mut mpeg = {
                let mut f = std::fs::File::open(path)?;
                MpegFile::read_from(&mut f, parse_relaxed())
                    .with_context(|| format!("reading MP3 {}", path.display()))?
            };
            if mpeg.id3v2().is_none() {
                mpeg.set_id3v2(Id3v2Tag::new());
            }
            let id3 = mpeg.id3v2_mut().unwrap();
            fix_id3_languages_in_place(id3);
            edit_id3(id3, gs.as_deref(), ms.as_deref(), marker);
            if let Some((bytes, mime)) = cover {
                let pic = make_front_picture(bytes, mime);
                id3.retain(|f| !matches!(f, Frame::Picture(p) if p.picture.pic_type() == PictureType::CoverFront));
                id3.insert(Frame::Picture(lofty::id3::v2::AttachedPictureFrame::new(
                    TextEncoding::UTF8,
                    pic,
                )));
            }
            save_id3_mp3(id3, path)
                .with_context(|| format!("saving MP3 {}", path.display()))?;
        }
        FileType::Mp4 => {
            let mut mp4 = {
                let mut f = std::fs::File::open(path)?;
                Mp4File::read_from(&mut f, parse_relaxed())
                    .with_context(|| format!("reading MP4 {}", path.display()))?
            };
            if mp4.ilst().is_none() {
                mp4.set_ilst(Ilst::new());
            }
            let ilst = mp4.ilst_mut().unwrap();
            edit_mp4(ilst, gs.as_deref(), ms.as_deref(), marker);
            if let Some((bytes, mime)) = cover {
                let pic = make_front_picture(bytes, mime);
                let covr = AtomIdent::Fourcc(*b"covr");
                let _ = ilst.remove(&covr);
                ilst.replace_atom(Atom::new(covr, AtomData::Picture(pic)));
            }
            mp4.ilst().unwrap().save_to_path(path, WriteOptions::default())
                .with_context(|| format!("saving MP4 {}", path.display()))?;
        }
        other => bail!("retagging {other:?} is not supported ({})", path.display()),
    }

    if let Some(mtime) = orig_mtime {
        // Restore mtime so "Recently added" isn't scrambled; ctime still updates on Unix.
        let _ = std::fs::File::options().write(true).open(path).and_then(|f| f.set_modified(mtime));
    }
    Ok(())
}

fn edit_vorbis(vc: &mut VorbisComments, genres: Option<&[String]>, moods: Option<&[String]>, marker: Option<Option<&str>>) {
    if let Some(gs) = genres {
        let _ = vc.remove("GENRE");
        for g in gs {
            vc.push("GENRE".to_string(), g.clone());
        }
    }
    if let Some(ms) = moods {
        let _ = vc.remove("MOOD");
        for m in ms {
            vc.push("MOOD".to_string(), m.clone());
        }
    }
    if let Some(m) = marker {
        let _ = vc.remove(AI_ENRICHED_KEY);
        if let Some(val) = m {
            vc.insert(AI_ENRICHED_KEY.to_string(), val.to_string());
        }
    }
}

fn edit_id3(id3: &mut Id3v2Tag, genres: Option<&[String]>, moods: Option<&[String]>, marker: Option<Option<&str>>) {
    if let Some(gs) = genres {
        let genre_id = FrameId::Valid(Cow::Borrowed("TCON"));
        let _ = id3.remove(&genre_id);
        if !gs.is_empty() {
            id3.insert(Frame::Text(TextInformationFrame::new(genre_id, TextEncoding::UTF8, gs.join("\0"))));
        }
    }
    if let Some(ms) = moods {
        let mood_id = FrameId::Valid(Cow::Borrowed("TMOO"));
        let _ = id3.remove(&mood_id);
        if !ms.is_empty() {
            id3.insert(Frame::Text(TextInformationFrame::new(mood_id, TextEncoding::UTF8, ms.join("\0"))));
        }
    }
    if let Some(m) = marker {
        id3.retain(|f| !matches!(f, Frame::UserText(u) if u.description.eq_ignore_ascii_case(AI_ENRICHED_KEY)));
        if let Some(val) = m {
            id3.insert(Frame::UserText(ExtendedTextFrame::new(
                TextEncoding::UTF8,
                AI_ENRICHED_KEY.to_string(),
                val.to_string(),
            )));
        }
    }
}

fn edit_mp4(ilst: &mut Ilst, genres: Option<&[String]>, moods: Option<&[String]>, marker: Option<Option<&str>>) {
    if let Some(gs) = genres {
        if gs.is_empty() {
            ilst.remove_genre();
        } else {
            ilst.set_genre(gs.join("; "));
        }
    }
    if let Some(ms) = moods {
        let mood_ident = mp4_freeform("MOOD");
        let _ = ilst.remove(&mood_ident);
        if !ms.is_empty() {
            ilst.replace_atom(Atom::new(mood_ident, AtomData::UTF8(ms.join("; "))));
        }
    }
    if let Some(m) = marker {
        let ai_ident = mp4_freeform(AI_ENRICHED_KEY);
        let _ = ilst.remove(&ai_ident);
        if let Some(val) = m {
            ilst.replace_atom(Atom::new(ai_ident, AtomData::UTF8(val.to_string())));
        }
    }
}

fn fix_id3_languages_in_place(id3: &mut Id3v2Tag) {
    let valid = |l: &[u8; 3]| l.iter().all(|b| b.is_ascii_alphabetic());
    id3.retain_mut(|frame| {
        match frame {
            Frame::Comment(c) if !valid(&c.language) => c.language = lofty::tag::items::UNKNOWN_LANGUAGE,
            Frame::UnsynchronizedText(u) if !valid(&u.language) => u.language = lofty::tag::items::UNKNOWN_LANGUAGE,
            _ => {}
        }
        true
    });
}

/// Saves an ID3v2 tag to an MP3 file. Uses lofty's `save_to_path` first; if
/// lofty's content-only format sniffer fails (e.g. old MP3s with zero padding
/// between the ID3v2 tag and the first MPEG frame), rewrites the leading ID3v2
/// block atomically via `dump_to` while keeping every audio byte intact.
fn save_id3_mp3(id3: &Id3v2Tag, path: &Path) -> Result<()> {
    if id3.save_to_path(path, WriteOptions::default()).is_ok() {
        return Ok(());
    }
    let orig = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut off = 0usize;
    while off + 10 <= orig.len() && &orig[off..off + 3] == b"ID3" {
        let ver = orig[off + 3];
        let flags = orig[off + 5];
        let b = &orig[off + 6..off + 10];
        if b.iter().any(|&x| x & 0x80 != 0) {
            break;
        }
        let body = ((b[0] as usize) << 21)
            | ((b[1] as usize) << 14)
            | ((b[2] as usize) << 7)
            | (b[3] as usize);
        let footer = if ver >= 4 && (flags & 0x10 != 0) { 10 } else { 0 };
        let next = off.saturating_add(10).saturating_add(body).saturating_add(footer);
        if next > orig.len() {
            break;
        }
        off = next;
    }
    let mut out = Vec::with_capacity(orig.len() + 4096);
    id3.dump_to(&mut out, WriteOptions::default())
        .with_context(|| format!("encoding ID3v2 tag for {}", path.display()))?;
    out.extend_from_slice(&orig[off..]);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("track.mp3");
    let tmp = parent.join(format!(".{name}.retag.tmp"));
    let orig_perms = std::fs::metadata(path).map(|m| m.permissions()).ok();
    std::fs::write(&tmp, &out).with_context(|| format!("writing {}", tmp.display()))?;
    if let Some(perms) = orig_perms {
        let _ = std::fs::set_permissions(&tmp, perms);
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Processes JSONL requests from `reader` against `library` and writes status
/// lines to `writer`.
pub fn process_stream(library: &Path, reader: impl BufRead, mut writer: impl Write) -> Result<()> {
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
        let marker = req.ai_enriched.as_ref().map(|o| o.as_deref());
        let mut cover_dirs_done: HashSet<PathBuf> = HashSet::new();
        for rel in paths {
            let rel = rel.trim_end_matches('\r');
            if !valid_rel(rel) {
                writeln!(writer, "refused {rel}")?;
                continue;
            }
            let targets = resolve_targets(library, rel);
            if targets.is_empty() {
                writeln!(writer, "missing {rel}")?;
                continue;
            }
            for (folder, full) in targets {
                match write_tags_and_cover(&full, req.genres.as_deref(), req.moods.as_deref(), marker, cover_ref) {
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

/// CLI entrypoint: `localbeat-server retag <LIBRARY>`.
pub fn cli(args: &[String]) -> Result<()> {
    let Some(lib) = args.first() else {
        bail!("usage: localbeat-server retag <LIBRARY>");
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    process_stream(Path::new(lib), stdin.lock(), stdout.lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_rel_checks() {
        assert!(valid_rel("Artist/Album/01. Song.flac"));
        assert!(valid_rel("Artist/Album/01. Song.MP3"));
        assert!(valid_rel("Artist/Album/01. Song.m4a"));
        assert!(!valid_rel(""));
        assert!(!valid_rel("/etc/passwd.flac"));
        assert!(!valid_rel("../secret.flac"));
        assert!(!valid_rel("Artist/../secret.flac"));
        assert!(!valid_rel("Artist/./Song.flac"));
        assert!(!valid_rel("Artist//Song.flac"));
        assert!(!valid_rel("Artist/Album/cover.jpg"));
        assert!(!valid_rel("Artist\\Album\\01.flac"));
    }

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
    fn retag_handles_zero_padded_mp3() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = dir.path().join("padded.mp3");
        // Build an ID3v2.4 header + 512 bytes of zero padding + fake MPEG audio bytes
        // (reproduces old MP3s where lofty's content-only sniffer fails on save_to_path).
        let mut init_tag = Id3v2Tag::new();
        init_tag.insert(Frame::Text(TextInformationFrame::new(
            FrameId::Valid(Cow::Borrowed("TIT2")),
            TextEncoding::UTF8,
            "Going Through the Motions".to_string(),
        )));
        let mut bytes = Vec::new();
        init_tag.dump_to(&mut bytes, WriteOptions::default()).unwrap();
        // Valid 128 kbps / 44.1 kHz MPEG1 Layer 3 frame is 417 bytes; put 512 bytes of
        // zero padding ahead of it so lofty's content-only sniffer fails on save_to_path.
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0xAA);
        let audio = [vec![0u8; 512], frame.clone(), frame].concat();
        bytes.extend_from_slice(&audio);
        std::fs::write(&mp3, &bytes).unwrap();

        let genres = vec!["Soundtrack & Stage".to_string(), "Musical Theatre".to_string()];
        let moods = vec!["Playful".to_string(), "Upbeat".to_string()];
        write_tags(&mp3, Some(&genres), Some(&moods), Some(Some("v1"))).unwrap();

        let after = std::fs::read(&mp3).unwrap();
        assert!(after.ends_with(&audio), "audio bytes preserved verbatim");
        assert_eq!(read_ai_enriched_path(&mp3, FileType::Mpeg).as_deref(), Some("v1"));
        let mut f = std::fs::File::open(&mp3).unwrap();
        let parsed = MpegFile::read_from(&mut f, parse_relaxed()).unwrap();
        let id3 = parsed.id3v2().unwrap();
        assert_eq!(
            id3.get_text(&FrameId::Valid(Cow::Borrowed("TIT2"))).as_deref(),
            Some("Going Through the Motions")
        );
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
        process_stream(dir.path(), input.as_bytes(), &mut out).unwrap();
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
}
