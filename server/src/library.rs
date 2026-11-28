//! Scanning the music folders and the catalogue built from them.
//!
//! Tags are read with lofty (Vorbis comments are UTF-8; no guessing). Albums are
//! grouped by MusicBrainz release when tagged, else by album artist + title,
//! folding case and curly/straight quotes, like LocalBeat. LocalBeat regroups
//! songs itself; the server's albums are for other Subsonic apps and covers.

use lofty::prelude::*;
use lofty::picture::PictureType;
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;
use crate::layout::{self, Layout, LibraryFolder};

#[derive(Debug, Clone)]
pub struct Song {
    pub id: String,
    pub path: PathBuf,
    /// Its library folder.
    pub folder: LibraryFolder,
    /// Its song path: relative to its library folder, `/` between parts
    /// ("Artist/Album/01. Artist - Title.flac").
    pub rel: String,
    pub suffix: String,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: u64,
    /// Inode change time (Unix): detects in-place tag edits that preserve `modified`.
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub duration_secs: u64,
    pub bitrate_kbps: u32,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub track: u32,
    pub disc: u32,
    /// The CD's release year (DATE).
    pub year: u32,
    /// ORIGINALDATE / ORIGINALYEAR: the album's first release.
    pub original_date: Option<(u32, u32, u32)>,
    pub genres: Vec<String>,
    pub moods: Vec<String>,
    /// `LOCALBEAT_AI_ENRICHED` marker (e.g. `"v1"`), if AI-enriched.
    pub ai_enriched: Option<String>,
    pub musicbrainz_album_id: String,
    /// MUSICBRAINZ_TRACKID in Vorbis comments (Picard, whipper, cyanrip): the recording.
    pub musicbrainz_recording_id: String,
    pub has_picture: bool,
    pub album_id: String,
}

impl Song {
    pub fn filed_under(&self) -> &str {
        if self.album_artist.is_empty() { &self.artist } else { &self.album_artist }
    }
}

#[derive(Debug, Clone)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub year: u32,
    pub original_date: Option<(u32, u32, u32)>,
    pub musicbrainz_id: String,
    pub genres: Vec<String>,
    pub moods: Vec<String>,
    /// Set when every song on the album carries a `LOCALBEAT_AI_ENRICHED` marker.
    pub ai_enriched: Option<String>,
    /// Sorted by disc, then track.
    pub songs: Vec<String>,
    pub duration_secs: u64,
    /// When its newest file arrived (seconds since 1970).
    pub created: u64,
    /// A song with an embedded cover, else the folder's cover.jpg.
    pub cover: Option<Cover>,
}

#[derive(Debug, Clone)]
pub enum Cover {
    Embedded(PathBuf),
    File(PathBuf),
}

#[derive(Default)]
pub struct Catalogue {
    pub songs: HashMap<String, Song>,
    pub albums: HashMap<String, Album>,
    /// Album IDs sorted by name.
    pub albums_by_name: Vec<String>,
    /// Song IDs sorted by title.
    pub songs_by_title: Vec<String>,
}

/// Folds a name for grouping: case, curly vs straight quotes, runs of spaces.
pub fn fold(s: &str) -> String {
    let s: String = s
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            '’' | '‘' => '\'',
            '“' | '”' => '"',
            c => c,
        })
        .collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sort key: folded, without a leading "The " or quotes/brackets.
pub fn sort_key(s: &str) -> String {
    let f = fold(s);
    let f = f.strip_prefix("the ").unwrap_or(&f);
    f.trim_start_matches(['\'', '"', '(', '[']).to_string()
}

pub fn short_hash(s: &str) -> String {
    hex::encode(&Md5::digest(s.as_bytes())[..8])
}

#[cfg(unix)]
fn file_ctime(meta: &std::fs::Metadata) -> (i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
fn file_ctime(_meta: &std::fs::Metadata) -> (i64, i64) {
    (0, 0)
}

/// Scans the library folders. Songs unchanged since [previous] (same path, size,
/// modified time and ctime) are reused, so a rescan only reads new or changed files.
pub fn scan(layout: &Layout, previous: Option<&Catalogue>) -> Catalogue {
    let known: HashMap<&Path, &Song> = previous
        .map(|c| c.songs.values().map(|s| (s.path.as_path(), s)).collect())
        .unwrap_or_default();
    let mut songs = Vec::new();
    let mut covers: HashMap<PathBuf, PathBuf> = HashMap::new();
    for folder in LibraryFolder::ALL {
        let lib = layout.folder(folder);
        for entry in WalkDir::new(&lib).follow_links(true).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_lowercase();
            if name == "cover.jpg" || name == "folder.jpg" || name == "cover.png" {
                if let Some(dir) = path.parent() {
                    covers.entry(dir.to_path_buf()).or_insert_with(|| path.to_path_buf());
                }
                continue;
            }
            if !layout::is_playable(path) {
                continue;
            }
            let suffix = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let (ctime, ctime_nsec) = file_ctime(&meta);
            if let Some(old) = known.get(path) {
                if old.size == meta.len() && old.modified == modified && old.ctime == ctime && old.ctime_nsec == ctime_nsec {
                    songs.push((*old).clone());
                    continue;
                }
            }
            let Some(rel) = layout.song_path(folder, path) else { continue };
            match read_song(path, folder, &rel, &suffix, meta.len(), modified, ctime, ctime_nsec) {
                Ok(s) => songs.push(s),
                Err(e) => tracing::warn!("can't read {}: {e}", path.display()),
            }
        }
    }
    // Ids last: a Miscellaneous song's id depends on whether FLAC has its song path.
    let in_flac: std::collections::HashSet<String> =
        songs.iter().filter(|s| s.folder == LibraryFolder::Flac).map(|s| s.rel.clone()).collect();
    for s in &mut songs {
        s.id = layout::song_id(s.folder, &s.rel, in_flac.contains(&s.rel));
    }
    build(songs, &covers)
}

fn read_song(path: &Path, folder: LibraryFolder, rel: &str, suffix: &str, size: u64, modified: u64, ctime: i64, ctime_nsec: i64) -> anyhow::Result<Song> {
    // A damaged tag (an ID3 year "19__" in one old MP3) makes the normal read
    // refuse the whole file; read it again skipping what can't be read, rather
    // than leave the song out. Nothing is guessed: broken items are dropped.
    let file = match lofty::read_from_path(path) {
        Ok(f) => f,
        Err(e) => {
            let relaxed = lofty::config::ParseOptions::new().parsing_mode(lofty::config::ParsingMode::Relaxed);
            let f = lofty::probe::Probe::open(path)?.options(relaxed).read().map_err(|_| e)?;
            tracing::warn!("{}: damaged tags, read what could be read", path.display());
            f
        }
    };
    let props = file.properties();
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let get = |k: ItemKey| tag.and_then(|t| t.get_string(k)).map(|s| s.trim().to_string()).unwrap_or_default();
    let all = |k: ItemKey| -> Vec<String> {
        tag.map(|t| t.get_strings(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
    };
    let title = {
        let t = get(ItemKey::TrackTitle);
        if t.is_empty() { path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { t }
    };
    // Several ARTIST values (cyanrip writes one per artist) read as "A, B".
    let artist = all(ItemKey::TrackArtist).join(", ");
    // GENRE may hold up to three values, or one "a; b" value.
    let genres = all(ItemKey::Genre)
        .iter()
        .flat_map(|g| g.split([';', '\0']).map(|x| x.trim().to_string()).collect::<Vec<_>>())
        .filter(|g| !g.is_empty())
        .collect();
    let moods = tag.map(crate::retag::read_moods).unwrap_or_default();
    let ai_enriched = crate::retag::read_ai_enriched_path(path, file.file_type());
    let pictures = tag.map(|t| t.pictures()).unwrap_or_default();
    Ok(Song {
        id: String::new(),
        path: path.to_path_buf(),
        folder,
        rel: rel.to_string(),
        suffix: suffix.to_string(),
        size,
        modified,
        ctime,
        ctime_nsec,
        duration_secs: props.duration().as_secs(),
        bitrate_kbps: props.audio_bitrate().unwrap_or(0),
        title,
        artist,
        album_artist: get(ItemKey::AlbumArtist),
        album: get(ItemKey::AlbumTitle),
        track: leading_int(&get(ItemKey::TrackNumber)),
        disc: leading_int(&get(ItemKey::DiscNumber)).max(1),
        year: parse_date(&get(ItemKey::RecordingDate)).map_or(0, |d| d.0),
        original_date: parse_date(&get(ItemKey::OriginalReleaseDate)),
        genres,
        moods,
        ai_enriched,
        musicbrainz_album_id: get(ItemKey::MusicBrainzReleaseId).to_lowercase(),
        musicbrainz_recording_id: get(ItemKey::MusicBrainzRecordingId),
        has_picture: !pictures.is_empty(),
        album_id: String::new(),
    })
}

fn leading_int(s: &str) -> u32 {
    s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)
}

/// "1975-08-25", "1975-08", "1975" -> (year, month, day); month/day 0 if missing.
pub fn parse_date(s: &str) -> Option<(u32, u32, u32)> {
    let mut parts = s.trim().splitn(3, '-').map(|p| p.trim().get(..p.len().min(4)).unwrap_or("").parse::<u32>().ok());
    let year = parts.next()??;
    if !(1000..=9999).contains(&year) {
        return None;
    }
    Some((year, parts.next().flatten().unwrap_or(0), parts.next().flatten().unwrap_or(0)))
}

fn album_key(s: &Song) -> String {
    if !s.musicbrainz_album_id.is_empty() {
        format!("mb:{}", s.musicbrainz_album_id)
    } else {
        format!("tag:{}\0{}", fold(s.filed_under()), fold(&s.album))
    }
}

fn tag_key(s: &Song) -> String {
    format!("{}\0{}", fold(s.filed_under()), fold(&s.album))
}

/// The most common value; on a tie, the one seen first (track order).
fn most_common<'a>(values: impl Iterator<Item = &'a str>) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut order = Vec::new();
    for v in values {
        let c = counts.entry(v).or_insert(0);
        if *c == 0 {
            order.push(v);
        }
        *c += 1;
    }
    order.iter().rev().max_by_key(|v| counts[*v]).copied().unwrap_or_default().to_string()
}

/// An album that is both a FLAC rip and an older lossy copy (in Miscellaneous)
/// is served from the FLAC only: lossy songs in a group that has FLAC go, and
/// so do lossy-only albums with the same MusicBrainz release or the same album
/// artist and title (folded) as a FLAC album.
fn drop_lossy_duplicates(songs: &[Song], groups: &mut HashMap<String, Vec<usize>>) {
    let is_flac = |i: &usize| songs[*i].suffix == "flac";
    let mut flac_albums = std::collections::HashSet::new();
    for (key, members) in groups.iter() {
        if !key.starts_with("loose:") && members.iter().any(is_flac) {
            for &i in members.iter() {
                flac_albums.insert(tag_key(&songs[i]));
                if !songs[i].musicbrainz_album_id.is_empty() {
                    flac_albums.insert(format!("mb:{}", songs[i].musicbrainz_album_id));
                }
            }
        }
    }
    groups.retain(|key, members| {
        if key.starts_with("loose:") {
            return true;
        }
        if members.iter().any(is_flac) {
            members.retain(is_flac);
            return true;
        }
        !members.iter().any(|&i| {
            flac_albums.contains(&tag_key(&songs[i]))
                || flac_albums.contains(&format!("mb:{}", songs[i].musicbrainz_album_id))
        })
    });
}

fn build(mut songs: Vec<Song>, covers: &HashMap<PathBuf, PathBuf>) -> Catalogue {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, s) in songs.iter().enumerate() {
        let key = if s.album.is_empty() { format!("loose:{}", s.id) } else { album_key(s) };
        groups.entry(key).or_default().push(i);
    }
    drop_lossy_duplicates(&songs, &mut groups);
    let kept: std::collections::HashSet<usize> = groups.values().flatten().copied().collect();
    let mut albums = HashMap::new();
    for (key, mut members) in groups {
        let id = format!("a{}", short_hash(&key));
        members.sort_by_key(|&i| (songs[i].disc, songs[i].track, sort_key(&songs[i].title)));
        let group: Vec<&Song> = members.iter().map(|&i| &songs[i]).collect();
        let cover = group
            .iter()
            .find(|s| s.has_picture)
            .map(|s| Cover::Embedded(s.path.clone()))
            .or_else(|| group.iter().find_map(|s| s.path.parent().and_then(|d| covers.get(d)).map(|c| Cover::File(c.clone()))));
        let mut genres: Vec<String> = Vec::new();
        for g in group.iter().flat_map(|s| s.genres.iter()) {
            if !genres.iter().any(|x| fold(x) == fold(g)) {
                genres.push(g.clone());
            }
        }
        let mut moods: Vec<String> = Vec::new();
        for m in group.iter().flat_map(|s| s.moods.iter()) {
            if !moods.iter().any(|x| fold(x) == fold(m)) {
                moods.push(m.clone());
            }
        }
        let ai_enriched = if group.iter().all(|s| s.ai_enriched.is_some()) {
            group.iter().filter_map(|s| s.ai_enriched.as_deref()).min().map(str::to_string)
        } else {
            None
        };
        let album = Album {
            id: id.clone(),
            name: if group[0].album.is_empty() { group[0].title.clone() } else { most_common(group.iter().map(|s| s.album.as_str())) },
            artist: most_common(group.iter().map(|s| s.filed_under())),
            year: group.iter().map(|s| s.year).max().unwrap_or(0),
            original_date: group.iter().filter_map(|s| s.original_date).min(),
            musicbrainz_id: group[0].musicbrainz_album_id.clone(),
            genres,
            moods,
            ai_enriched,
            songs: group.iter().map(|s| s.id.clone()).collect(),
            duration_secs: group.iter().map(|s| s.duration_secs).sum(),
            created: group.iter().map(|s| s.modified).max().unwrap_or(0),
            cover,
        };
        for &i in &members {
            songs[i].album_id = id.clone();
        }
        albums.insert(id, album);
    }
    let mut albums_by_name: Vec<String> = albums.keys().cloned().collect();
    albums_by_name.sort_by_cached_key(|id| (sort_key(&albums[id].name), sort_key(&albums[id].artist)));
    let songs: HashMap<String, Song> =
        songs.into_iter().enumerate().filter(|(i, _)| kept.contains(i)).map(|(_, s)| (s.id.clone(), s)).collect();
    let mut songs_by_title: Vec<String> = songs.keys().cloned().collect();
    songs_by_title.sort_by_cached_key(|id| sort_key(&songs[id].title));
    Catalogue { songs, albums, albums_by_name, songs_by_title }
}

/// A cover image: (bytes, MIME type).
pub fn cover_bytes(cover: &Cover) -> Option<(Vec<u8>, String)> {
    match cover {
        Cover::File(p) => {
            let bytes = std::fs::read(p).ok()?;
            let mime = if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) { "image/png" } else { "image/jpeg" };
            Some((bytes, mime.to_string()))
        }
        Cover::Embedded(p) => {
            let file = lofty::read_from_path(p).ok()?;
            let tag = file.primary_tag().or_else(|| file.first_tag())?;
            let pics = tag.pictures();
            let pic = pics.iter().find(|p| p.pic_type() == PictureType::CoverFront).or_else(|| pics.first())?;
            let mime = pic.mime_type().map(|m| m.as_str().to_string()).unwrap_or_else(|| "image/jpeg".into());
            Some((pic.data().to_vec(), mime))
        }
    }
}

/// ISO 8601 UTC ("2026-11-09T14:00:08Z") for Subsonic's `created`.
pub fn iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_and_sorting() {
        assert_eq!(fold("  (What’s The  Story) "), "(what's the story)");
        assert_eq!(sort_key("The Beatles"), "beatles");
        assert_eq!(sort_key("(What’s the Story) Morning Glory?"), "what's the story) morning glory?");
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("1975-08-25"), Some((1975, 8, 25)));
        assert_eq!(parse_date("1972"), Some((1972, 0, 0)));
        assert_eq!(parse_date(""), None);
        assert_eq!(parse_date("19"), None);
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_794_232_808), "2026-11-09T14:00:08Z");
    }
}
