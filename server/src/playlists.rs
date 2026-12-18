//! Playlists: each user's own (a user = several devices/logins, the users
//! file), shared with named users or with everyone, one JSON file each.
//! Design: LocalBeat `docs/control.md`, "Playlists on the server".
//!
//! Songs are kept by their path in the library plus what's needed to find
//! them again when the path changes (a re-rip with a new name, a
//! Miscellaneous album replaced by a FLAC rip): the MusicBrainz recording,
//! else artist + title. Entries not found stay in the file (the album may
//! come back) and are left out of replies.
//!
//! The rules live here, behind [`Store::session`]: who sees and changes what,
//! all-or-nothing on unknown songs and users, indexes that count the songs
//! shown. The Subsonic handler only reads parameters and writes JSON.

use crate::fs_store::{self, DirLock, FileStamp};
use crate::layout::{LibraryFolder, song_id};
use crate::library::{Catalogue, Song, fold};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
struct Lookup<'a> {
    cat: &'a Catalogue,
    by_recording: HashMap<&'a str, Vec<&'a Song>>,
    by_name: HashMap<(String, String), Vec<&'a Song>>,
}

impl<'a> Lookup<'a> {
    fn new(cat: &'a Catalogue) -> Lookup<'a> {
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
    fn find(&self, e: &Entry) -> Option<&'a Song> {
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
struct Lists {
    dir: PathBuf,
    read_only: bool,
    map: HashMap<String, Playlist>,
    stamps: HashMap<String, FileStamp>,
}

impl Lists {
    fn sync_from_disk(&mut self) {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if self.read_only && e.kind() == std::io::ErrorKind::NotFound => {
                self.map.clear();
                self.stamps.clear();
                return;
            }
            Err(e) => {
                tracing::warn!("reading playlists folder {}: {e}", self.dir.display());
                return;
            }
        };
        let mut seen = HashSet::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let stamp = fs_store::file_stamp(&meta);
            if self.stamps.get(&stem) == Some(&stamp) && self.map.contains_key(&stem) {
                seen.insert(stem);
                continue;
            }
            let read = std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|b| Ok(serde_json::from_slice::<Playlist>(&b)?));
            match read {
                Ok(p) if p.id == stem => {
                    self.map.insert(p.id.clone(), p);
                    self.stamps.insert(stem.clone(), stamp);
                    seen.insert(stem);
                }
                Ok(_) => tracing::warn!("{}: its id doesn't match the file name; skipped", path.display()),
                Err(e) => tracing::warn!("{}: {e}; skipped", path.display()),
            }
        }
        self.map.retain(|k, _| seen.contains(k));
        self.stamps.retain(|k, _| seen.contains(k));
    }

    /// Writes the playlist's file (whole or not at all), then keeps it.
    fn put(&mut self, p: Playlist) -> std::io::Result<()> {
        let file = self.dir.join(format!("{}.json", p.id));
        let bytes = serde_json::to_vec_pretty(&p).map_err(std::io::Error::other)?;
        fs_store::atomic_write(&file, &bytes)?;
        if let Ok(meta) = std::fs::metadata(&file) {
            self.stamps.insert(p.id.clone(), fs_store::file_stamp(&meta));
        }
        self.map.insert(p.id.clone(), p);
        Ok(())
    }

    fn remove(&mut self, id: &str) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(format!("{id}.json"))) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        self.map.remove(id);
        self.stamps.remove(id);
        Ok(())
    }

    /// `p` + 12 random hex digits, not used yet.
    fn new_id(&self) -> String {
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
        Self::open_mode(dir, false)
    }

    pub fn open_mode(dir: Option<&Path>, read_only: bool) -> anyhow::Result<Store> {
        let Some(dir) = dir else { return Ok(Store { lists: None }) };
        if !read_only {
            std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("playlists folder {}: {e}", dir.display()))?;
        }
        let mut lists = Lists {
            dir: dir.to_path_buf(),
            read_only,
            map: HashMap::new(),
            stamps: HashMap::new(),
        };
        lists.sync_from_disk();
        tracing::info!("playlists: {} in {}{}", lists.map.len(), dir.display(), if read_only { " (read-only)" } else { "" });
        Ok(Store { lists: Some(Mutex::new(lists)) })
    }

    fn lock(&self) -> Option<MutexGuard<'_, Lists>> {
        self.lists.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The playlists as [`me`] (a user) sees them, songs from [`cat`],
    /// sharing with [`users`] (the server's user names). Holds the lock
    /// until dropped: one session at a time (a second one waits for it).
    pub fn session<'s, 'c>(&'s self, me: &str, cat: &'c Catalogue, users: Vec<String>) -> Result<Session<'s, 'c>, Error> {
        let mut lists = self.lock().ok_or(Error::NotSetUp)?;
        let dir_lock = if lists.read_only {
            DirLock::shared(&lists.dir, "playlists")
        } else {
            DirLock::exclusive(&lists.dir, "playlists")
        }
        .map_err(Error::Save)?;
        lists.sync_from_disk();
        Ok(Session { lists, _dir_lock: dir_lock, me: me.to_string(), cat, lookup: Lookup::new(cat), users })
    }

    /// After a scan: entries found again under another path (by recording or
    /// name) get that path, so they're exact again.
    pub fn refresh(&self, cat: &Catalogue) {
        let Some(mut lists) = self.lock() else { return };
        if lists.read_only {
            return;
        }
        let Ok(_dir_lock) = DirLock::exclusive(&lists.dir, "playlists") else { return };
        lists.sync_from_disk();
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

/// Why a playlist call was refused; nothing was changed.
#[derive(Debug)]
pub enum Error {
    /// No playlists folder in the settings.
    NotSetUp,
    /// Server is configured with read-only state.
    ReadOnly,
    /// No such playlist, or not one this user may see.
    NotFound,
    /// Someone else's: only its owner changes it.
    NotOwner,
    UnknownSong(String),
    UnknownUser(String),
    /// No song shown at this index.
    BadIndex(usize),
    /// A new playlist needs a name.
    NoName,
    Save(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotSetUp => write!(f, "Playlists are not set up on this server"),
            Error::ReadOnly => write!(f, "This server instance has read-only state"),
            Error::NotFound => write!(f, "Playlist not found"),
            Error::NotOwner => write!(f, "Only its owner can change this playlist"),
            Error::UnknownSong(id) => write!(f, "Song not found: {id}"),
            Error::UnknownUser(u) => write!(f, "No such user: {u}"),
            Error::BadIndex(i) => write!(f, "No song at index {i}"),
            Error::NoName => write!(f, "Missing parameter: name or playlistId"),
            Error::Save(_) => write!(f, "Couldn't save the playlist"),
        }
    }
}

/// A playlist as one user sees it.
pub struct View<'c> {
    pub playlist: Playlist,
    /// Its songs found in the library, in order.
    pub songs: Vec<&'c Song>,
    /// Entries not found (left out of `songs`).
    pub missing: usize,
    /// Not this user's: they can play it, not change it.
    pub readonly: bool,
}

/// Changes for [`Session::edit`]; `None` / empty leaves a part as it is.
#[derive(Default)]
pub struct Edit {
    pub name: Option<String>,
    pub comment: Option<String>,
    pub public: Option<bool>,
    /// Song ids, added at the end.
    pub add: Vec<String>,
    /// Indexes among the songs shown (missing ones don't count).
    pub remove: Vec<usize>,
    /// Who it's shared with: replaces the list (empty: nobody).
    pub shared_with: Option<Vec<String>>,
}

/// One call's view of the playlists: see [`Store::session`].
pub struct Session<'s, 'c> {
    lists: MutexGuard<'s, Lists>,
    _dir_lock: DirLock,
    me: String,
    cat: &'c Catalogue,
    lookup: Lookup<'c>,
    users: Vec<String>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A blank name counts as none.
fn name_of(name: Option<&str>) -> Option<String> {
    name.map(str::trim).filter(|n| !n.is_empty()).map(String::from)
}

impl<'c> Session<'_, 'c> {
    /// What this user sees: theirs first, then others', each by name.
    pub fn list(&self) -> Vec<View<'c>> {
        let mut shown: Vec<&Playlist> = self.lists.map.values().filter(|pl| pl.visible_to(&self.me)).collect();
        shown.sort_by_cached_key(|pl| (pl.owner != self.me, crate::library::sort_key(&pl.name), pl.id.clone()));
        shown.into_iter().map(|pl| self.view(pl)).collect()
    }

    pub fn get(&self, id: &str) -> Result<View<'c>, Error> {
        self.visible(id).map(|pl| self.view(pl))
    }

    /// A new playlist of this user's.
    pub fn create(&mut self, name: Option<&str>, songs: &[&str], shared_with: Option<Vec<String>>) -> Result<View<'c>, Error> {
        if self.lists.read_only {
            return Err(Error::ReadOnly);
        }
        let entries = self.entries(songs)?;
        let shared = self.sharing(shared_with)?;
        let name = name_of(name).ok_or(Error::NoName)?;
        let t = now();
        let pl = Playlist {
            id: self.lists.new_id(),
            name,
            comment: String::new(),
            owner: self.me.clone(),
            public: false,
            shared_with: shared.unwrap_or_default(),
            created: t,
            changed: t,
            entries,
        };
        self.save(pl)
    }

    /// Its songs replaced (how clients reorder); name and sharing too when given.
    pub fn replace(&mut self, id: &str, name: Option<&str>, songs: &[&str], shared_with: Option<Vec<String>>) -> Result<View<'c>, Error> {
        if self.lists.read_only {
            return Err(Error::ReadOnly);
        }
        let mut pl = self.editable(id)?.clone();
        pl.entries = self.entries(songs)?;
        if let Some(s) = self.sharing(shared_with)? {
            pl.shared_with = s;
        }
        if let Some(name) = name_of(name) {
            pl.name = name;
        }
        pl.changed = now();
        self.save(pl)
    }

    pub fn edit(&mut self, id: &str, edit: Edit) -> Result<View<'c>, Error> {
        if self.lists.read_only {
            return Err(Error::ReadOnly);
        }
        let mut pl = self.editable(id)?.clone();
        let adds = self.entries(&edit.add.iter().map(String::as_str).collect::<Vec<_>>())?;
        let shared = self.sharing(edit.shared_with)?;
        // Indexes count the songs shown (found), not the missing ones.
        let shown: Vec<usize> =
            pl.entries.iter().enumerate().filter(|(_, e)| self.lookup.find(e).is_some()).map(|(i, _)| i).collect();
        let mut removed = std::collections::HashSet::new();
        for i in edit.remove {
            removed.insert(*shown.get(i).ok_or(Error::BadIndex(i))?);
        }
        pl.entries = pl.entries.into_iter().enumerate().filter(|(i, _)| !removed.contains(i)).map(|(_, e)| e).collect();
        pl.entries.extend(adds);
        if let Some(name) = name_of(edit.name.as_deref()) {
            pl.name = name;
        }
        if let Some(comment) = edit.comment {
            pl.comment = comment.trim().to_string();
        }
        if let Some(public) = edit.public {
            pl.public = public;
        }
        if let Some(s) = shared {
            pl.shared_with = s;
        }
        pl.changed = now();
        self.save(pl)
    }

    pub fn delete(&mut self, id: &str) -> Result<(), Error> {
        if self.lists.read_only {
            return Err(Error::ReadOnly);
        }
        self.editable(id)?;
        self.lists.remove(id).map_err(Error::Save)
    }

    fn visible(&self, id: &str) -> Result<&Playlist, Error> {
        self.lists.map.get(id).filter(|pl| pl.visible_to(&self.me)).ok_or(Error::NotFound)
    }

    fn editable(&self, id: &str) -> Result<&Playlist, Error> {
        let pl = self.visible(id)?;
        if pl.editable_by(&self.me) { Ok(pl) } else { Err(Error::NotOwner) }
    }

    /// Song ids to entries; an unknown id refuses the whole call (a silently
    /// shorter playlist would mislead).
    fn entries(&self, ids: &[&str]) -> Result<Vec<Entry>, Error> {
        ids.iter()
            .filter(|id| !id.is_empty())
            .map(|id| self.cat.songs.get(*id).map(Entry::of).ok_or_else(|| Error::UnknownSong(id.to_string())))
            .collect()
    }

    /// Users to share with: the owner and repeats left out, unknown users refused.
    fn sharing(&self, given: Option<Vec<String>>) -> Result<Option<Vec<String>>, Error> {
        let Some(given) = given else { return Ok(None) };
        let mut out: Vec<String> = Vec::new();
        for u in given.iter().map(|u| u.trim()).filter(|u| !u.is_empty() && *u != self.me) {
            if !self.users.iter().any(|x| x == u) {
                return Err(Error::UnknownUser(u.to_string()));
            }
            if !out.iter().any(|x| x == u) {
                out.push(u.to_string());
            }
        }
        Ok(Some(out))
    }

    fn save(&mut self, pl: Playlist) -> Result<View<'c>, Error> {
        self.lists.put(pl.clone()).map_err(|e| {
            tracing::warn!("saving a playlist: {e}");
            Error::Save(e)
        })?;
        Ok(self.view(&pl))
    }

    fn view(&self, pl: &Playlist) -> View<'c> {
        let songs: Vec<&'c Song> = pl.entries.iter().filter_map(|e| self.lookup.find(e)).collect();
        View { missing: pl.entries.len() - songs.len(), readonly: !pl.editable_by(&self.me), songs, playlist: pl.clone() }
    }
}
