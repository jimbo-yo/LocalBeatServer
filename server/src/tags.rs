//! LocalBeat tags: the genres, moods and AI-enriched marker LocalBeat Studio
//! writes into songs on the server (and the front cover), read and written
//! here only. Each format's own tag is edited, so tags this server doesn't know
//! (ACCURATERIP, CDTOC, ...) are kept.
//!
//! Stored as: FLAC, Opus, Ogg Vorbis one GENRE / MOOD field per value; MP3
//! TCON / TMOO with NUL between values; M4A `©gen` and a `MOOD` freeform atom
//! with "; " between. The marker: a `LOCALBEAT_AI_ENRICHED` field, ID3 TXXX
//! frame or freeform atom. lofty's generic tag drops it, so [`open`] reads
//! each format's own tag and turns that same read into the generic one.

use anyhow::{Context, Result, anyhow, bail};
use lofty::TextEncoding;
use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::{FileType, TaggedFile};
use lofty::flac::FlacFile;
use lofty::id3::v2::{ExtendedTextFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::tag::VorbisComments;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::ItemKey;
use std::borrow::Cow;
use std::path::Path;

pub const AI_ENRICHED_KEY: &str = "LOCALBEAT_AI_ENRICHED";

/// A song's LocalBeat tags.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Tags {
    pub genres: Vec<String>,
    pub moods: Vec<String>,
    /// The AI-enriched marker (e.g. "v1").
    pub ai_enriched: Option<String>,
}

/// What [`write`] changes; `None` leaves a part as it is. An empty list
/// removes genres or moods; `Some(None)` removes the marker.
#[derive(Debug, Default, Clone, Copy)]
pub struct Change<'a> {
    pub genres: Option<&'a [String]>,
    pub moods: Option<&'a [String]>,
    pub ai_enriched: Option<Option<&'a str>>,
    /// A new front cover (image bytes and type).
    pub cover: Option<(&'a [u8], &'a MimeType)>,
}

/// Reads a song file once: lofty's file (properties and generic tag, for the
/// scanner) and its LocalBeat tags. A damaged tag (an ID3 year "19__") is read
/// again skipping what can't be read, rather than leave the song out.
pub fn open(path: &Path) -> Result<(TaggedFile, Tags)> {
    let (file, ai_enriched) = match read(path, ParseOptions::new()) {
        Ok(r) => r,
        Err(e) => {
            let r = read(path, parse_relaxed()).map_err(|_| e)?;
            tracing::warn!("{}: damaged tags, read what could be read", path.display());
            r
        }
    };
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let get = |k: ItemKey| tag.map(|t| values(t.get_strings(k))).unwrap_or_default();
    let tags = Tags { genres: get(ItemKey::Genre), moods: get(ItemKey::Mood), ai_enriched };
    Ok((file, tags))
}

fn read(path: &Path, opts: ParseOptions) -> Result<(TaggedFile, Option<String>)> {
    let probe = lofty::probe::Probe::open(path)?.guess_file_type()?;
    let mut f = std::fs::File::open(path)?;
    Ok(match probe.file_type() {
        Some(FileType::Flac) => {
            let x = FlacFile::read_from(&mut f, opts)?;
            let m = x.vorbis_comments().and_then(marker_vorbis);
            (x.into(), m)
        }
        Some(FileType::Vorbis) => {
            let x = VorbisFile::read_from(&mut f, opts)?;
            let m = marker_vorbis(x.vorbis_comments());
            (x.into(), m)
        }
        Some(FileType::Opus) => {
            let x = OpusFile::read_from(&mut f, opts)?;
            let m = marker_vorbis(x.vorbis_comments());
            (x.into(), m)
        }
        Some(FileType::Mpeg) => {
            let x = MpegFile::read_from(&mut f, opts)?;
            let m = x.id3v2().and_then(marker_id3);
            (x.into(), m)
        }
        Some(FileType::Mp4) => {
            let x = Mp4File::read_from(&mut f, opts)?;
            let m = x.ilst().and_then(marker_mp4);
            (x.into(), m)
        }
        _ => (probe.options(opts).read()?, None),
    })
}

fn nonempty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn marker_vorbis(vc: &VorbisComments) -> Option<String> {
    vc.get(AI_ENRICHED_KEY).and_then(nonempty)
}

fn marker_id3(id3: &Id3v2Tag) -> Option<String> {
    id3.iter().find_map(|frame| match frame {
        Frame::UserText(u) if u.description.eq_ignore_ascii_case(AI_ENRICHED_KEY) => nonempty(&u.content),
        _ => None,
    })
}

fn marker_mp4(ilst: &Ilst) -> Option<String> {
    ilst.get(&mp4_freeform(AI_ENRICHED_KEY))?.data().find_map(|d| match d {
        AtomData::UTF8(s) | AtomData::UTF16(s) => nonempty(s),
        _ => None,
    })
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

/// Genres or moods as LocalBeat reads and writes them: split on `;` and NUL
/// (one value may hold several), trimmed, empty ones and repeats (ignoring
/// case) dropped. Applied before writing too, so what's written reads back.
pub fn values<S: AsRef<str>>(raw: impl IntoIterator<Item = S>) -> Vec<String> {
    let mut out = Vec::new();
    for s in raw {
        for part in s.as_ref().split([';', '\0']) {
            let p = part.trim();
            if !p.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(p)) {
                out.push(p.to_string());
            }
        }
    }
    out
}

fn make_front_picture(bytes: &[u8], mime: &MimeType) -> Picture {
    Picture::unchecked(bytes.to_vec())
        .pic_type(PictureType::CoverFront)
        .mime_type(mime.clone())
        .build()
}

/// Writes the change into `path`'s own tag (other tags kept), keeping its
/// modified second but moving it a millisecond (`crate::stamp::nudged`).
pub fn write(path: &Path, change: &Change) -> Result<()> {
    let Change { genres, moods, ai_enriched, cover } = *change;
    let orig_mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let probe = lofty::probe::Probe::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .guess_file_type()
        .with_context(|| format!("detecting format of {}", path.display()))?;
    let ft = probe.file_type().ok_or_else(|| anyhow!("unsupported audio format: {}", path.display()))?;

    let clean = |xs: Option<&[String]>| xs.map(values);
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
        // Keep the modified second ("Recently added"), moved a millisecond so the
        // song's stamp changes even with no ctime (crate::stamp).
        let _ = std::fs::File::options().write(true).open(path).and_then(|f| f.set_modified(crate::stamp::nudged(mtime)));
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_split_trim_and_drop_repeats() {
        assert_eq!(values(["Rock; Pop", " rock ", "", "Jazz\0Pop", ";"]), ["Rock", "Pop", "Jazz"]);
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
        write(&mp3, &Change { genres: Some(&genres), moods: Some(&moods), ai_enriched: Some(Some("v1")), cover: None }).unwrap();

        let after = std::fs::read(&mp3).unwrap();
        assert!(after.ends_with(&audio), "audio bytes preserved verbatim");
        let mut f = std::fs::File::open(&mp3).unwrap();
        assert_eq!(MpegFile::read_from(&mut f, parse_relaxed()).unwrap().id3v2().and_then(marker_id3).as_deref(), Some("v1"));
        let mut f = std::fs::File::open(&mp3).unwrap();
        let parsed = MpegFile::read_from(&mut f, parse_relaxed()).unwrap();
        let id3 = parsed.id3v2().unwrap();
        assert_eq!(
            id3.get_text(&FrameId::Valid(Cow::Borrowed("TIT2"))).as_deref(),
            Some("Going Through the Motions")
        );
    }

}
