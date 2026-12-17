//! Per-device Kept music: which albums and playlists each device wants stored
//! offline, plus the device's latest storage/sync status snapshot.
//! Design: LocalBeat `docs/adr/0002-retire-phone-sync-for-kept.md`.
//!
//! Stored as one `<device>.json` file per device (written atomically), behind
//! one lock. A user can view and edit the Kept list of any of their own devices
//! (so LocalBeat Studio on a desktop can manage a phone's Kept list), while
//! only a device itself can report its own storage/download status.

use crate::config::valid_name;
use crate::fs_store::{self, DirLock, FileStamp};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Maximum length of a single album or playlist key accepted from a client.
pub const MAX_KEY_LEN: usize = 512;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatus {
    pub free_bytes: u64,
    pub kept_bytes: u64,
    pub ready_songs: u64,
    pub total_songs: u64,
    /// Seconds since 1970 when the device reported this snapshot.
    pub reported: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceKept {
    pub device: String,
    /// Shared album identities (sorted, unique).
    #[serde(default)]
    pub albums: Vec<String>,
    /// Server playlist IDs (sorted, unique).
    #[serde(default)]
    pub playlists: Vec<String>,
    /// Seconds since 1970 of the last edit to `albums` or `playlists`.
    #[serde(default)]
    pub changed: u64,
    /// Latest status snapshot reported by the device itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<DeviceStatus>,
}

/// One item-level change to a device's Kept list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    AddAlbum(String),
    RemoveAlbum(String),
    AddPlaylist(String),
    RemovePlaylist(String),
}

#[derive(Debug)]
pub enum Error {
    NotSetUp,
    ReadOnly,
    NotFound,
    NotAuthorized,
    InvalidKey(String),
    Save(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotSetUp => write!(f, "Kept storage is not configured on this server"),
            Error::ReadOnly => write!(f, "This server instance has read-only state"),
            Error::NotFound => write!(f, "Device not found"),
            Error::NotAuthorized => write!(f, "That device belongs to another user"),
            Error::InvalidKey(k) => write!(f, "Invalid key: {k}"),
            Error::Save(e) => write!(f, "Could not save kept list: {e}"),
        }
    }
}

struct Files {
    dir: PathBuf,
    read_only: bool,
    map: HashMap<String, DeviceKept>,
    stamps: HashMap<String, FileStamp>,
}

impl Files {
    fn sync_device(&mut self, device: &str) {
        if !valid_name(device) {
            return;
        }
        let file = self.dir.join(format!("{device}.json"));
        let Ok(meta) = std::fs::metadata(&file) else {
            self.map.remove(device);
            self.stamps.remove(device);
            return;
        };
        let stamp = fs_store::file_stamp(&meta);
        if self.stamps.get(device) == Some(&stamp) && self.map.contains_key(device) {
            return;
        }
        match std::fs::read(&file)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice::<DeviceKept>(&b)?))
        {
            Ok(mut r) if r.device == device => {
                normalize(&mut r.albums);
                normalize(&mut r.playlists);
                self.map.insert(device.to_string(), r);
                self.stamps.insert(device.to_string(), stamp);
            }
            Ok(_) => tracing::warn!("{}: its device name doesn't match the file name; skipped", file.display()),
            Err(e) => tracing::warn!("{}: {e}; skipped", file.display()),
        }
    }

    fn get_or_empty(&self, device: &str) -> DeviceKept {
        self.map.get(device).cloned().unwrap_or_else(|| DeviceKept {
            device: device.to_string(),
            ..Default::default()
        })
    }

    fn write(&mut self, record: DeviceKept) -> std::io::Result<()> {
        let file = self.dir.join(format!("{}.json", record.device));
        let bytes = serde_json::to_vec_pretty(&record).map_err(std::io::Error::other)?;
        fs_store::atomic_write(&file, &bytes)?;
        if let Ok(meta) = std::fs::metadata(&file) {
            self.stamps.insert(record.device.clone(), fs_store::file_stamp(&meta));
        }
        self.map.insert(record.device.clone(), record);
        Ok(())
    }
}

/// All devices' Kept lists, behind one lock.
pub struct Store {
    files: Option<Mutex<Files>>,
}

impl Store {
    /// No folder: Kept storage isn't set up.
    pub fn open(dir: Option<&Path>) -> anyhow::Result<Store> {
        Self::open_mode(dir, false)
    }

    pub fn open_mode(dir: Option<&Path>, read_only: bool) -> anyhow::Result<Store> {
        let Some(dir) = dir else { return Ok(Store { files: None }) };
        if !read_only {
            std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("kept folder {}: {e}", dir.display()))?;
        }
        let mut map = HashMap::new();
        let mut stamps = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                if !valid_name(stem) {
                    tracing::warn!("{}: not a device name; skipped", path.display());
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let stamp = fs_store::file_stamp(&meta);
                let read = std::fs::read(&path)
                    .map_err(anyhow::Error::from)
                    .and_then(|b| Ok(serde_json::from_slice::<DeviceKept>(&b)?));
                match read {
                    Ok(mut r) if r.device == stem => {
                        normalize(&mut r.albums);
                        normalize(&mut r.playlists);
                        stamps.insert(r.device.clone(), stamp);
                        map.insert(r.device.clone(), r);
                    }
                    Ok(_) => tracing::warn!("{}: its device name doesn't match the file name; skipped", path.display()),
                    Err(e) => tracing::warn!("{}: {e}; skipped", path.display()),
                }
            }
        }
        tracing::info!("kept: {} device(s) in {}{}", map.len(), dir.display(), if read_only { " (read-only)" } else { "" });
        Ok(Store { files: Some(Mutex::new(Files { dir: dir.to_path_buf(), read_only, map, stamps })) })
    }

    pub fn is_configured(&self) -> bool {
        self.files.is_some()
    }

    fn lock(&self) -> Result<MutexGuard<'_, Files>, Error> {
        self.files
            .as_ref()
            .ok_or(Error::NotSetUp)
            .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Reads a device's Kept record (empty if the device hasn't kept anything yet).
    pub fn get(&self, device: &str) -> Result<DeviceKept, Error> {
        let mut files = self.lock()?;
        let _dir_lock = DirLock::shared(&files.dir, "kept").map_err(Error::Save)?;
        files.sync_device(device);
        Ok(files.get_or_empty(device))
    }

    /// Applies item-level delta operations in order, bumping `changed` if the sets changed.
    pub fn update(&self, device: &str, ops: &[Op]) -> Result<DeviceKept, Error> {
        if !valid_name(device) {
            return Err(Error::NotFound);
        }
        for op in ops {
            let key = match op {
                Op::AddAlbum(k) | Op::RemoveAlbum(k) | Op::AddPlaylist(k) | Op::RemovePlaylist(k) => k,
            };
            if key.trim().is_empty() || key.len() > MAX_KEY_LEN {
                return Err(Error::InvalidKey(key.chars().take(32).collect()));
            }
        }
        let mut files = self.lock()?;
        if files.read_only {
            return Err(Error::ReadOnly);
        }
        let _dir_lock = DirLock::exclusive(&files.dir, "kept").map_err(Error::Save)?;
        files.sync_device(device);
        let mut record = files.get_or_empty(device);
        let mut albums: BTreeSet<String> = record.albums.iter().cloned().collect();
        let mut playlists: BTreeSet<String> = record.playlists.iter().cloned().collect();
        let mut dirty = false;
        for op in ops {
            match op {
                Op::AddAlbum(k) => dirty |= albums.insert(k.trim().to_string()),
                Op::RemoveAlbum(k) => dirty |= albums.remove(k.trim()),
                Op::AddPlaylist(k) => dirty |= playlists.insert(k.trim().to_string()),
                Op::RemovePlaylist(k) => dirty |= playlists.remove(k.trim()),
            }
        }
        if dirty {
            record.albums = albums.into_iter().collect();
            record.playlists = playlists.into_iter().collect();
            record.changed = now_secs();
            files.write(record.clone()).map_err(Error::Save)?;
        }
        Ok(record)
    }

    /// Saves a device's latest storage and download progress snapshot without bumping `changed`.
    pub fn report_status(&self, device: &str, mut status: DeviceStatus) -> Result<DeviceKept, Error> {
        if !valid_name(device) {
            return Err(Error::NotFound);
        }
        status.reported = now_secs();
        let mut files = self.lock()?;
        if files.read_only {
            return Err(Error::ReadOnly);
        }
        let _dir_lock = DirLock::exclusive(&files.dir, "kept").map_err(Error::Save)?;
        files.sync_device(device);
        let mut record = files.get_or_empty(device);
        record.status = Some(status);
        files.write(record.clone()).map_err(Error::Save)?;
        Ok(record)
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn normalize(items: &mut Vec<String>) {
    let set: BTreeSet<String> = items.drain(..).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    *items = set.into_iter().collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("localbeat-kept-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn delta_ops_persist_and_preserve_order() {
        let dir = temp_dir("delta");
        let store = Store::open(Some(&dir)).unwrap();
        let empty = store.get("my-phone").unwrap();
        assert_eq!(empty.device, "my-phone");
        assert!(empty.albums.is_empty());
        assert_eq!(empty.changed, 0);

        let r = store.update("my-phone", &[
            Op::AddAlbum("a2".into()),
            Op::AddAlbum("a1".into()),
            Op::AddPlaylist("p1".into()),
            Op::RemoveAlbum("a2".into()),
        ]).unwrap();
        assert_eq!(r.albums, ["a1"]);
        assert_eq!(r.playlists, ["p1"]);
        assert!(r.changed > 0);
        let first_changed = r.changed;

        // No-op update does not fail or lose data.
        let r2 = store.update("my-phone", &[Op::AddAlbum("a1".into()), Op::RemovePlaylist("p9".into())]).unwrap();
        assert_eq!(r2.changed, first_changed);

        // Status update does not bump `changed`.
        let r3 = store.report_status("my-phone", DeviceStatus {
            free_bytes: 10_000,
            kept_bytes: 2_000,
            ready_songs: 10,
            total_songs: 12,
            reported: 0,
        }).unwrap();
        assert_eq!(r3.changed, first_changed);
        assert_eq!(r3.status.as_ref().unwrap().free_bytes, 10_000);
        assert!(r3.status.as_ref().unwrap().reported > 0);

        // Reload from disk.
        let reloaded = Store::open(Some(&dir)).unwrap().get("my-phone").unwrap();
        assert_eq!(reloaded, r3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
