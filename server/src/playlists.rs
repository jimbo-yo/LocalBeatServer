//! Playlists: each user's own (a user = several devices/logins, the users
//! file), shared with named users or with everyone, one JSON file each.
//! Design: LocalBeat `docs/control.md`, "Playlists on the server".
//!
//! Songs are kept by their path in the library plus what's needed to find
//! them again when the path changes (a re-rip with a new name, a
//! Miscellaneous album replaced by a FLAC rip): the MusicBrainz recording,
//! else artist + title. Entries not found stay in the file (the album may
//! come back) and are left out of replies.

use crate::layout::{LibraryFolder, song_id};
use crate::library::{Catalogue, Song, fold};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Inside its library folder, like a song's `path` in the API.
    pub path: String,
    /// MUSICBRAINZ_TRACKID.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recording: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub album: String,
    /// Seconds.
    #[serde(default)]
    pub duration: u64,
}

impl Entry {
    pub fn of(s: &Song) -> Entry {
        Entry {
            path: s.rel.clone(),
            recording: s.musicbrainz_recording_id.clone(),
            artist: s.artist.clone(),
            title: s.title.clone(),
            album: s.album.clone(),
            duration: s.duration_secs,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub comment: String,
    /// The user (not the device) it belongs to.
    pub owner: String,
    /// Everyone can see and play it.
    #[serde(default)]
    pub public: bool,
    /// These users can see and play it.
    #[serde(default)]
    pub shared_with: Vec<String>,
    /// Seconds since 1970.
    pub created: u64,
    pub changed: u64,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Playlist {
    pub fn visible_to(&self, user: &str) -> bool {
        self.owner == user || self.public || self.shared_with.iter().any(|u| u == user)
    }

    /// Only the owner changes, shares or deletes it (from any of their devices).
    pub fn editable_by(&self, user: &str) -> bool {
        self.owner == user
    }
}

/// Finds entries' songs in a catalogue.
pub struct Lookup<'a> {
    pub cat: &'a Catalogue,
    by_recording: HashMap<&'a str, Vec<&'a Song>>,
    by_name: HashMap<(String, String), Vec<&'a Song>>,
}

impl<'a> Lookup<'a> {
    pub fn new(cat: &'a Catalogue) -> Lookup<'a> {
        let mut by_recording: HashMap<&str, Vec<&Song>> = HashMap::new();
        let mut by_name: HashMap<(String, String), Vec<&Song>> = HashMap::new();
        for s in cat.songs.values() {
            if !s.musicbrainz_recording_id.is_empty() {
                by_recording.entry(s.musicbrainz_recording_id.as_str()).or_default().push(s);
            }
            by_name.entry((fold(&s.artist), fold(&s.title))).or_default().push(s);
        }
        Lookup { cat, by_recording, by_name }
    }

    /// The entry's song: by path, else by recording, else by artist + title.
    pub fn find(&self, e: &Entry) -> Option<&'a Song> {
        // The plain id: the FLAC song at that path, or the Miscellaneous one
        // when FLAC has none.
        if let Some(s) = self.cat.songs.get(&song_id(LibraryFolder::Flac, &e.path, false)) {
            return Some(s);
        }
        let candidates = (!e.recording.is_empty())
            .then(|| self.by_recording.get(e.recording.as_str()))
            .flatten()
            .or_else(|| {
                (!e.title.is_empty()).then(|| self.by_name.get(&(fold(&e.artist), fold(&e.title)))).flatten()
            })?;
        // The FLAC first, then the same album, then the closest length.
        let album = fold(&e.album);
        candidates.iter().copied().min_by_key(|s| {
            (s.suffix != "flac", fold(&s.album) != album, s.duration_secs.abs_diff(e.duration), s.rel.clone())
        })
    }
}

/// The playlists folder and what's in it.
pub struct Lists {
    dir: PathBuf,
    pub map: HashMap<String, Playlist>,
}

impl Lists {
    /// Writes the playlist's file (whole or not at all), then keeps it.
    pub fn put(&mut self, p: Playlist) -> std::io::Result<()> {
        let file = self.dir.join(format!("{}.json", p.id));
        let tmp = self.dir.join(format!("{}.json.tmp", p.id));
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(&p).map_err(std::io::Error::other)?)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &file)?;
        self.map.insert(p.id.clone(), p);
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(format!("{id}.json"))) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        self.map.remove(id);
        Ok(())
    }

    /// `p` + 12 random hex digits, not used yet.
    pub fn new_id(&self) -> String {
        use std::hash::{BuildHasher, Hasher};
        loop {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            let id = format!("p{:012x}", h.finish() & 0xffff_ffff_ffff);
            if !self.map.contains_key(&id) && !self.dir.join(format!("{id}.json")).exists() {
                return id;
            }
        }
    }
}

/// All playlists, behind one lock (changes are rare and small).
pub struct Store {
    lists: Option<Mutex<Lists>>,
}

impl Store {
    /// No folder: playlists aren't set up (the calls say so).
    pub fn open(dir: Option<&Path>) -> anyhow::Result<Store> {
        let Some(dir) = dir else { return Ok(Store { lists: None }) };
        std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("playlists folder {}: {e}", dir.display()))?;
        let mut map = HashMap::new();
        for entry in std::fs::read_dir(dir)?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let read = std::fs::read(&path).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<Playlist>(&b)?));
            match read {
                Ok(p) if path.file_stem().and_then(|s| s.to_str()) == Some(p.id.as_str()) => {
                    map.insert(p.id.clone(), p);
                }
                Ok(_) => tracing::warn!("{}: its id doesn't match the file name; skipped", path.display()),
                Err(e) => tracing::warn!("{}: {e}; skipped", path.display()),
            }
        }
        tracing::info!("playlists: {} in {}", map.len(), dir.display());
        Ok(Store { lists: Some(Mutex::new(Lists { dir: dir.to_path_buf(), map })) })
    }

    pub fn lock(&self) -> Option<MutexGuard<'_, Lists>> {
        self.lists.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// After a scan: entries found again under another path (by recording or
    /// name) get that path, so they're exact again.
    pub fn refresh(&self, cat: &Catalogue) {
        let Some(mut lists) = self.lock() else { return };
        let lookup = Lookup::new(cat);
        let mut changed = Vec::new();
        for p in lists.map.values() {
            let mut q = p.clone();
            let mut moved = 0;
            for e in q.entries.iter_mut() {
                if let Some(s) = lookup.find(e).filter(|s| s.rel != e.path) {
                    *e = Entry::of(s);
                    moved += 1;
                }
            }
            if moved > 0 {
                tracing::info!("playlist {} ({}): {moved} songs found under a new path", q.id, q.name);
                changed.push(q);
            }
        }
        for q in changed {
            if let Err(e) = lists.put(q) {
                tracing::warn!("saving a playlist: {e}");
            }
        }
    }
}
