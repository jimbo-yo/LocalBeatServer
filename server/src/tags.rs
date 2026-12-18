//! LocalBeat tags: the genres, moods, v2 song-level attributes (energy, tempo,
//! vocal, familiarity, occasions, song year), AI-enriched marker and front
//! cover LocalBeat Studio writes into songs on the server, read and written
//! here only. Each format's own tag is edited, so tags this server doesn't know
//! (ACCURATERIP, CDTOC, ORIGINALDATE, ...) are kept.
//!
//! Stored as:
//! - FLAC, Opus, Ogg Vorbis: one GENRE / MOOD / LOCALBEAT_OCCASION field per
//!   value; single Vorbis comments for LOCALBEAT_ENERGY, LOCALBEAT_TEMPO,
//!   LOCALBEAT_VOCAL, LOCALBEAT_FAMILIARITY, LOCALBEAT_SONG_YEAR,
//!   LOCALBEAT_AI_ENRICHED.
//! - MP3 (ID3v2): TCON / TMOO (NUL-separated); TXXX frames for LOCALBEAT_*
//!   (LOCALBEAT_OCCASION `; `-separated).
//! - M4A (MP4): `©gen` (`; `-separated) and `com.apple.iTunes` freeform atoms
//!   for MOOD and LOCALBEAT_* (multi-value `; `-separated).
//!
//! lofty's generic tag drops custom keys, so [`open`] reads each format's own
//! tag and turns that same read into the generic one.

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
pub const ENERGY_KEY: &str = "LOCALBEAT_ENERGY";
pub const TEMPO_KEY: &str = "LOCALBEAT_TEMPO";
pub const VOCAL_KEY: &str = "LOCALBEAT_VOCAL";
pub const FAMILIARITY_KEY: &str = "LOCALBEAT_FAMILIARITY";
pub const OCCASION_KEY: &str = "LOCALBEAT_OCCASION";
pub const SONG_YEAR_KEY: &str = "LOCALBEAT_SONG_YEAR";

/// A song's LocalBeat tags (v1 & v2).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tags {
    pub genres: Vec<String>,
    pub moods: Vec<String>,
    pub energy: Option<String>,
    pub tempo: Option<String>,
    pub vocal: Option<String>,
    pub familiarity: Option<String>,
    pub occasions: Vec<String>,
    pub song_year: Option<u16>,
    /// The AI-enriched marker (e.g. "v1", "v2").
    pub ai_enriched: Option<String>,
}

/// Custom `LOCALBEAT_*` fields extracted from each format's native tag.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct CustomTags {
    energy: Option<String>,
    tempo: Option<String>,
    vocal: Option<String>,
    familiarity: Option<String>,
    occasions: Vec<String>,
    song_year: Option<u16>,
    ai_enriched: Option<String>,
}

/// What [`write`] changes; `None` leaves a part as it is. An empty list
/// removes genres, moods, or occasions; `Some(None)` removes an optional field.
#[derive(Debug, Default, Clone, Copy)]
pub struct Change<'a> {
    pub genres: Option<&'a [String]>,
    pub moods: Option<&'a [String]>,
    pub energy: Option<Option<&'a str>>,
    pub tempo: Option<Option<&'a str>>,
    pub vocal: Option<Option<&'a str>>,
    pub familiarity: Option<Option<&'a str>>,
    pub occasions: Option<&'a [String]>,
    pub song_year: Option<Option<u16>>,
    pub ai_enriched: Option<Option<&'a str>>,
    /// A new front cover (image bytes and type).
    pub cover: Option<(&'a [u8], &'a MimeType)>,
}

impl Change<'_> {
    pub fn has_tag_edits(&self) -> bool {
        self.genres.is_some()
            || self.moods.is_some()
            || self.energy.is_some()
            || self.tempo.is_some()
            || self.vocal.is_some()
            || self.familiarity.is_some()
            || self.occasions.is_some()
            || self.song_year.is_some()
            || self.ai_enriched.is_some()
    }
}

struct CleanChange {
    genres: Option<Vec<String>>,
    moods: Option<Vec<String>>,
    energy: Option<Option<String>>,
    tempo: Option<Option<String>>,
    vocal: Option<Option<String>>,
    familiarity: Option<Option<String>>,
    occasions: Option<Vec<String>>,
    song_year: Option<Option<u16>>,
    ai_enriched: Option<Option<String>>,
}

impl CleanChange {
    fn from(c: &Change<'_>) -> Self {
        let opt_str = |o: Option<Option<&str>>| o.map(|inner| inner.and_then(nonempty));
        CleanChange {
            genres: c.genres.map(values),
            moods: c.moods.map(values),
            energy: opt_str(c.energy),
            tempo: opt_str(c.tempo),
            vocal: opt_str(c.vocal),
            familiarity: opt_str(c.familiarity),
            occasions: c.occasions.map(values),
            song_year: c.song_year.map(|inner| inner.filter(|&y| (1000..=9999).contains(&y))),
            ai_enriched: opt_str(c.ai_enriched),
        }
    }
}

/// Reads a song file once: lofty's file (properties and generic tag, for the
/// scanner) and its LocalBeat tags. A damaged tag (an ID3 year "19__") is read
/// again skipping what can't be read, rather than leave the song out.
pub fn open(path: &Path) -> Result<(TaggedFile, Tags)> {
    let (file, custom) = match read(path, ParseOptions::new()) {
        Ok(r) => r,
        Err(e) => {
            let r = read(path, parse_relaxed()).map_err(|_| e)?;
            tracing::warn!("{}: damaged tags, read what could be read", path.display());
            r
        }
    };
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let get = |k: ItemKey| tag.map(|t| values(t.get_strings(k))).unwrap_or_default();
    let tags = Tags {
        genres: get(ItemKey::Genre),
        moods: get(ItemKey::Mood),
        energy: custom.energy,
        tempo: custom.tempo,
        vocal: custom.vocal,
        familiarity: custom.familiarity,
        occasions: custom.occasions,
        song_year: custom.song_year,
        ai_enriched: custom.ai_enriched,
    };
    Ok((file, tags))
}

fn read(path: &Path, opts: ParseOptions) -> Result<(TaggedFile, CustomTags)> {
    let probe = lofty::probe::Probe::open(path)?.guess_file_type()?;
    let mut f = std::fs::File::open(path)?;
    Ok(match probe.file_type() {
        Some(FileType::Flac) => {
            let x = FlacFile::read_from(&mut f, opts)?;
            let c = x.vorbis_comments().map(custom_vorbis).unwrap_or_default();
            (x.into(), c)
        }
        Some(FileType::Vorbis) => {
            let x = VorbisFile::read_from(&mut f, opts)?;
            let c = custom_vorbis(x.vorbis_comments());
            (x.into(), c)
        }
        Some(FileType::Opus) => {
            let x = OpusFile::read_from(&mut f, opts)?;
            let c = custom_vorbis(x.vorbis_comments());
            (x.into(), c)
        }
        Some(FileType::Mpeg) => {
            let x = MpegFile::read_from(&mut f, opts)?;
            let c = x.id3v2().map(custom_id3).unwrap_or_default();
            (x.into(), c)
        }
        Some(FileType::Mp4) => {
            let x = Mp4File::read_from(&mut f, opts)?;
            let c = x.ilst().map(custom_mp4).unwrap_or_default();
            (x.into(), c)
        }
        _ => (probe.options(opts).read()?, CustomTags::default()),
    })
}

fn nonempty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn parse_song_year(s: &str) -> Option<u16> {
    s.trim().parse::<u16>().ok().filter(|&y| (1000..=9999).contains(&y))
}

fn custom_vorbis(vc: &VorbisComments) -> CustomTags {
    CustomTags {
        energy: vc.get(ENERGY_KEY).and_then(nonempty),
        tempo: vc.get(TEMPO_KEY).and_then(nonempty),
        vocal: vc.get(VOCAL_KEY).and_then(nonempty),
        familiarity: vc.get(FAMILIARITY_KEY).and_then(nonempty),
        occasions: values(vc.get_all(OCCASION_KEY)),
        song_year: vc.get(SONG_YEAR_KEY).and_then(parse_song_year),
        ai_enriched: vc.get(AI_ENRICHED_KEY).and_then(nonempty),
    }
}

fn id3_user_text(id3: &Id3v2Tag, key: &str) -> Vec<String> {
    id3.iter()
        .filter_map(|frame| match frame {
            Frame::UserText(u) if u.description.eq_ignore_ascii_case(key) => nonempty(&u.content),
            _ => None,
        })
        .collect()
}

fn custom_id3(id3: &Id3v2Tag) -> CustomTags {
    let first = |k: &str| id3_user_text(id3, k).into_iter().next();
    CustomTags {
        energy: first(ENERGY_KEY),
        tempo: first(TEMPO_KEY),
        vocal: first(VOCAL_KEY),
        familiarity: first(FAMILIARITY_KEY),
        occasions: values(id3_user_text(id3, OCCASION_KEY)),
        song_year: first(SONG_YEAR_KEY).as_deref().and_then(parse_song_year),
        ai_enriched: first(AI_ENRICHED_KEY),
    }
}

fn mp4_atom_strings(ilst: &Ilst, key: &'static str) -> Vec<String> {
    ilst.get(&mp4_freeform(key))
        .map(|a| {
            a.data()
                .filter_map(|d| match d {
                    AtomData::UTF8(s) | AtomData::UTF16(s) => nonempty(s),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn custom_mp4(ilst: &Ilst) -> CustomTags {
    let first = |k: &'static str| mp4_atom_strings(ilst, k).into_iter().next();
    CustomTags {
        energy: first(ENERGY_KEY),
        tempo: first(TEMPO_KEY),
        vocal: first(VOCAL_KEY),
        familiarity: first(FAMILIARITY_KEY),
        occasions: values(mp4_atom_strings(ilst, OCCASION_KEY)),
        song_year: first(SONG_YEAR_KEY).as_deref().and_then(parse_song_year),
        ai_enriched: first(AI_ENRICHED_KEY),
    }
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

/// Genres, moods, or occasions as LocalBeat reads and writes them: split on `;`
/// and NUL (one value may hold several), trimmed, empty ones and repeats
/// (ignoring case) dropped. Applied before writing too, so what's written reads back.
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
    let orig_mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let probe = lofty::probe::Probe::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .guess_file_type()
        .with_context(|| format!("detecting format of {}", path.display()))?;
    let ft = probe.file_type().ok_or_else(|| anyhow!("unsupported audio format: {}", path.display()))?;

    let clean = CleanChange::from(change);
    let cover = change.cover;

    match ft {
        FileType::Flac => {
            let mut flac = {
                let mut f = std::fs::File::open(path)?;
                lofty::flac::FlacFile::read_from(&mut f, parse_relaxed())
                    .with_context(|| format!("reading FLAC {}", path.display()))?
            };
            if change.has_tag_edits() {
                if flac.vorbis_comments().is_none() {
                    flac.set_vorbis_comments(VorbisComments::new());
                }
                edit_vorbis(flac.vorbis_comments_mut().unwrap(), &clean);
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
            edit_vorbis(v.vorbis_comments_mut(), &clean);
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
            edit_vorbis(o.vorbis_comments_mut(), &clean);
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
            edit_id3(id3, &clean);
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
            edit_mp4(ilst, &clean);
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

fn set_vorbis_opt(vc: &mut VorbisComments, key: &str, val: Option<&Option<String>>) {
    if let Some(opt) = val {
        let _ = vc.remove(key);
        if let Some(v) = opt {
            vc.insert(key.to_string(), v.clone());
        }
    }
}

fn edit_vorbis(vc: &mut VorbisComments, c: &CleanChange) {
    if let Some(gs) = &c.genres {
        let _ = vc.remove("GENRE");
        for g in gs {
            vc.push("GENRE".to_string(), g.clone());
        }
    }
    if let Some(ms) = &c.moods {
        let _ = vc.remove("MOOD");
        for m in ms {
            vc.push("MOOD".to_string(), m.clone());
        }
    }
    set_vorbis_opt(vc, ENERGY_KEY, c.energy.as_ref());
    set_vorbis_opt(vc, TEMPO_KEY, c.tempo.as_ref());
    set_vorbis_opt(vc, VOCAL_KEY, c.vocal.as_ref());
    set_vorbis_opt(vc, FAMILIARITY_KEY, c.familiarity.as_ref());
    if let Some(os) = &c.occasions {
        let _ = vc.remove(OCCASION_KEY);
        for o in os {
            vc.push(OCCASION_KEY.to_string(), o.clone());
        }
    }
    let year_opt = c.song_year.map(|o| o.map(|y| y.to_string()));
    set_vorbis_opt(vc, SONG_YEAR_KEY, year_opt.as_ref());
    set_vorbis_opt(vc, AI_ENRICHED_KEY, c.ai_enriched.as_ref());
}

fn set_id3_user_text(id3: &mut Id3v2Tag, key: &str, val: Option<&Option<String>>) {
    if let Some(opt) = val {
        id3.retain(|f| !matches!(f, Frame::UserText(u) if u.description.eq_ignore_ascii_case(key)));
        if let Some(v) = opt {
            id3.insert(Frame::UserText(ExtendedTextFrame::new(
                TextEncoding::UTF8,
                key.to_string(),
                v.clone(),
            )));
        }
    }
}

fn edit_id3(id3: &mut Id3v2Tag, c: &CleanChange) {
    if let Some(gs) = &c.genres {
        let genre_id = FrameId::Valid(Cow::Borrowed("TCON"));
        let _ = id3.remove(&genre_id);
        if !gs.is_empty() {
            id3.insert(Frame::Text(TextInformationFrame::new(genre_id, TextEncoding::UTF8, gs.join("\0"))));
        }
    }
    if let Some(ms) = &c.moods {
        let mood_id = FrameId::Valid(Cow::Borrowed("TMOO"));
        let _ = id3.remove(&mood_id);
        if !ms.is_empty() {
            id3.insert(Frame::Text(TextInformationFrame::new(mood_id, TextEncoding::UTF8, ms.join("\0"))));
        }
    }
    set_id3_user_text(id3, ENERGY_KEY, c.energy.as_ref());
    set_id3_user_text(id3, TEMPO_KEY, c.tempo.as_ref());
    set_id3_user_text(id3, VOCAL_KEY, c.vocal.as_ref());
    set_id3_user_text(id3, FAMILIARITY_KEY, c.familiarity.as_ref());
    let occ_opt = c.occasions.as_ref().map(|os| (!os.is_empty()).then(|| os.join("; ")));
    set_id3_user_text(id3, OCCASION_KEY, occ_opt.as_ref());
    let year_opt = c.song_year.map(|o| o.map(|y| y.to_string()));
    set_id3_user_text(id3, SONG_YEAR_KEY, year_opt.as_ref());
    set_id3_user_text(id3, AI_ENRICHED_KEY, c.ai_enriched.as_ref());
}

fn set_mp4_opt(ilst: &mut Ilst, key: &'static str, val: Option<&Option<String>>) {
    if let Some(opt) = val {
        let ident = mp4_freeform(key);
        let _ = ilst.remove(&ident);
        if let Some(v) = opt {
            ilst.replace_atom(Atom::new(ident, AtomData::UTF8(v.clone())));
        }
    }
}

fn edit_mp4(ilst: &mut Ilst, c: &CleanChange) {
    if let Some(gs) = &c.genres {
        if gs.is_empty() {
            ilst.remove_genre();
        } else {
            ilst.set_genre(gs.join("; "));
        }
    }
    let mood_opt = c.moods.as_ref().map(|ms| (!ms.is_empty()).then(|| ms.join("; ")));
    set_mp4_opt(ilst, "MOOD", mood_opt.as_ref());
    set_mp4_opt(ilst, ENERGY_KEY, c.energy.as_ref());
    set_mp4_opt(ilst, TEMPO_KEY, c.tempo.as_ref());
    set_mp4_opt(ilst, VOCAL_KEY, c.vocal.as_ref());
    set_mp4_opt(ilst, FAMILIARITY_KEY, c.familiarity.as_ref());
    let occ_opt = c.occasions.as_ref().map(|os| (!os.is_empty()).then(|| os.join("; ")));
    set_mp4_opt(ilst, OCCASION_KEY, occ_opt.as_ref());
    let year_opt = c.song_year.map(|o| o.map(|y| y.to_string()));
    set_mp4_opt(ilst, SONG_YEAR_KEY, year_opt.as_ref());
    set_mp4_opt(ilst, AI_ENRICHED_KEY, c.ai_enriched.as_ref());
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
        let mut init_tag = Id3v2Tag::new();
        init_tag.insert(Frame::Text(TextInformationFrame::new(
            FrameId::Valid(Cow::Borrowed("TIT2")),
            TextEncoding::UTF8,
            "Going Through the Motions".to_string(),
        )));
        let mut bytes = Vec::new();
        init_tag.dump_to(&mut bytes, WriteOptions::default()).unwrap();
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0xAA);
        let audio = [vec![0u8; 512], frame.clone(), frame].concat();
        bytes.extend_from_slice(&audio);
        std::fs::write(&mp3, &bytes).unwrap();

        let genres = vec!["Soundtracks & Stage".to_string(), "Musical Theatre".to_string()];
        let moods = vec!["Playful".to_string(), "Upbeat".to_string()];
        let occasions = vec!["Children's Gathering".to_string(), "Road Trip".to_string()];
        write(
            &mp3,
            &Change {
                genres: Some(&genres),
                moods: Some(&moods),
                energy: Some(Some("High")),
                tempo: Some(Some("Fast")),
                vocal: Some(Some("Vocal")),
                familiarity: Some(Some("Album cut")),
                occasions: Some(&occasions),
                song_year: Some(Some(2001)),
                ai_enriched: Some(Some("v2")),
                cover: None,
            },
        )
        .unwrap();

        let after = std::fs::read(&mp3).unwrap();
        assert!(after.ends_with(&audio), "audio bytes preserved verbatim");
        let (_, got) = open(&mp3).unwrap();
        assert_eq!(got.genres, genres);
        assert_eq!(got.moods, moods);
        assert_eq!(got.energy.as_deref(), Some("High"));
        assert_eq!(got.tempo.as_deref(), Some("Fast"));
        assert_eq!(got.vocal.as_deref(), Some("Vocal"));
        assert_eq!(got.familiarity.as_deref(), Some("Album cut"));
        assert_eq!(got.occasions, occasions);
        assert_eq!(got.song_year, Some(2001));
        assert_eq!(got.ai_enriched.as_deref(), Some("v2"));

        let mut f = std::fs::File::open(&mp3).unwrap();
        let parsed = MpegFile::read_from(&mut f, parse_relaxed()).unwrap();
        let id3 = parsed.id3v2().unwrap();
        assert_eq!(
            id3.get_text(&FrameId::Valid(Cow::Borrowed("TIT2"))).as_deref(),
            Some("Going Through the Motions")
        );
    }
}
