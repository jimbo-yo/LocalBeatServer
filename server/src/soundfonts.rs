//! SoundFont (`.sf2`) pack library and per-user ambient mix presets (`localbeatSoundFonts`).
//!
//! Stored under `<soundfonts_dir>` (`<name>.sf2` files plus `mixes/<user>.json`),
//! outside the FLAC music libraries.

use crate::config::valid_name;
use crate::fs_store::{self, DirLock};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static UPLOAD_SEQ: AtomicU64 = AtomicU64::new(0);

pub const EXTENSION: &str = "localbeatSoundFonts";
pub const MAX_SF2_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_MIX_ENTRIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackInfo {
    pub name: String,
    pub size: u64,
    pub md5: String,
    pub changed: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmbientMix {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_sound_font: Option<String>,
    #[serde(default)]
    pub routes: BTreeMap<String, String>,
    #[serde(default)]
    pub presets: BTreeMap<String, [i32; 2]>,
    #[serde(default)]
    pub changed: u64,
}

#[derive(Debug)]
pub enum Error {
    NotSetUp,
    ReadOnly,
    NotFound,
    InvalidPack(String),
    InvalidMix(String),
    TooLarge,
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotSetUp => write!(f, "SoundFont storage is not configured on this server"),
            Error::ReadOnly => write!(f, "This server instance has read-only state"),
            Error::NotFound => write!(f, "SoundFont pack not found"),
            Error::InvalidPack(msg) => write!(f, "{msg}"),
            Error::InvalidMix(msg) => write!(f, "{msg}"),
            Error::TooLarge => write!(f, "SoundFont pack exceeds {MAX_SF2_BYTES} bytes limit"),
            Error::Io(e) => write!(f, "SoundFont storage error: {e}"),
        }
    }
}

pub fn valid_pack_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 160 || name.starts_with('.') {
        return false;
    }
    if !name.to_ascii_lowercase().ends_with(".sf2") {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return false;
    }
    name.chars().all(|c| !c.is_control() && c != ':')
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn modified_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn compute_md5_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

struct Inner {
    dir: PathBuf,
    mixes_dir: PathBuf,
    read_only: bool,
    /// Filename -> `(size, mtime_secs, md5_hex)`.
    md5_cache: HashMap<String, (u64, u64, String)>,
}

/// Manages shared `.sf2` files and per-user ambient mix files.
pub struct Store {
    inner: Option<Mutex<Inner>>,
}

impl Store {
    pub fn open(dir: Option<&Path>) -> anyhow::Result<Self> {
        Self::open_mode(dir, false)
    }

    pub fn open_mode(dir: Option<&Path>, read_only: bool) -> anyhow::Result<Self> {
        let Some(dir) = dir else {
            return Ok(Store { inner: None });
        };
        let mixes_dir = dir.join("mixes");
        if !read_only {
            std::fs::create_dir_all(&mixes_dir)
                .map_err(|e| anyhow::anyhow!("soundfonts folder {}: {e}", dir.display()))?;
        }
        Ok(Store {
            inner: Some(Mutex::new(Inner {
                dir: dir.to_path_buf(),
                mixes_dir,
                read_only,
                md5_cache: HashMap::new(),
            })),
        })
    }

    pub fn is_configured(&self) -> bool {
        self.inner.is_some()
    }

    pub fn list_packs(&self) -> Result<Vec<PackInfo>, Error> {
        let mut g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        let entries = match std::fs::read_dir(&g.dir) {
            Ok(e) => e,
            Err(e) if g.read_only && e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Io(e)),
        };
        let mut packs = Vec::new();
        let mut present = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
                continue;
            };
            if !valid_pack_name(&name) {
                continue;
            }
            let meta = std::fs::metadata(&path).map_err(Error::Io)?;
            let size = meta.len();
            let changed = modified_secs(&meta);
            let md5 = match g.md5_cache.get(&name) {
                Some(&(cs, cm, ref hash)) if cs == size && cm == changed => hash.clone(),
                _ => {
                    let hash = compute_md5_file(&path).map_err(Error::Io)?;
                    g.md5_cache.insert(name.clone(), (size, changed, hash.clone()));
                    hash
                }
            };
            present.push(name.clone());
            packs.push(PackInfo { name, size, md5, changed });
        }
        g.md5_cache.retain(|k, _| present.contains(k));
        packs.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
        Ok(packs)
    }

    pub fn pack_path(&self, name: &str) -> Result<PathBuf, Error> {
        if !valid_pack_name(name) {
            return Err(Error::InvalidPack("Invalid SoundFont filename".into()));
        }
        let g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        let p = g.dir.join(name);
        if p.is_file() { Ok(p) } else { Err(Error::NotFound) }
    }

    /// Reserves a temporary `.part` path and target path for a validated upload filename.
    pub fn prepare_upload(&self, name: &str) -> Result<(PathBuf, PathBuf), Error> {
        if !valid_pack_name(name) {
            return Err(Error::InvalidPack("Invalid SoundFont filename (must end with .sf2)".into()));
        }
        let g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        if g.read_only {
            return Err(Error::ReadOnly);
        }
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = g.dir.join(format!(".{name}.{}.{seq}.{nonce}.part", std::process::id()));
        let final_path = g.dir.join(name);
        Ok((tmp, final_path))
    }

    pub fn finalize_upload(
        &self,
        name: &str,
        tmp: &Path,
        final_path: &Path,
        size: u64,
        md5: String,
    ) -> Result<PackInfo, Error> {
        let mut g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        if g.read_only {
            return Err(Error::ReadOnly);
        }
        let _dir_lock = DirLock::exclusive(&g.dir, "soundfonts").map_err(Error::Io)?;
        fs_store::rename_replace(tmp, final_path).map_err(Error::Io)?;
        let changed = std::fs::metadata(final_path).map(|m| modified_secs(&m)).unwrap_or_else(|_| unix_now());
        g.md5_cache.insert(name.to_string(), (size, changed, md5.clone()));
        Ok(PackInfo { name: name.to_string(), size, md5, changed })
    }

    pub fn delete_pack(&self, name: &str) -> Result<(), Error> {
        if !valid_pack_name(name) {
            return Err(Error::InvalidPack("Invalid SoundFont filename".into()));
        }
        let mut g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        if g.read_only {
            return Err(Error::ReadOnly);
        }
        let _dir_lock = DirLock::exclusive(&g.dir, "soundfonts").map_err(Error::Io)?;
        let p = g.dir.join(name);
        if !p.is_file() {
            return Err(Error::NotFound);
        }
        std::fs::remove_file(&p).map_err(Error::Io)?;
        g.md5_cache.remove(name);
        Ok(())
    }

    pub fn get_mix(&self, user: &str) -> Result<Option<AmbientMix>, Error> {
        if !valid_name(user) {
            return Err(Error::InvalidMix("Invalid username".into()));
        }
        let g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        let _dir_lock = DirLock::shared(&g.mixes_dir, "mixes").map_err(Error::Io)?;
        let path = g.mixes_dir.join(format!("{user}.json"));
        match std::fs::read(&path) {
            Ok(bytes) => {
                let mix: AmbientMix = serde_json::from_slice(&bytes)
                    .map_err(|e| Error::InvalidMix(format!("Corrupt mix JSON: {e}")))?;
                Ok(Some(mix))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Io(e)),
        }
    }

    pub fn save_mix(&self, user: &str, mut mix: AmbientMix) -> Result<AmbientMix, Error> {
        if !valid_name(user) {
            return Err(Error::InvalidMix("Invalid username".into()));
        }
        if mix.routes.len() > MAX_MIX_ENTRIES || mix.presets.len() > MAX_MIX_ENTRIES {
            return Err(Error::InvalidMix("Too many instrument mix entries".into()));
        }
        if let Some(ref sf) = mix.default_sound_font
            && !valid_pack_name(sf)
        {
            return Err(Error::InvalidMix("Invalid defaultSoundFont filename".into()));
        }
        for (k, v) in &mix.routes {
            if k.is_empty() || k.len() > 64 || (v != "builtin" && !valid_pack_name(v)) {
                return Err(Error::InvalidMix(format!("Invalid route entry for {k}")));
            }
        }
        for k in mix.presets.keys() {
            if k.is_empty() || k.len() > 64 {
                return Err(Error::InvalidMix(format!("Invalid preset key {k}")));
            }
        }

        mix.changed = unix_now();
        let g = self.inner.as_ref().ok_or(Error::NotSetUp)?.lock().unwrap();
        if g.read_only {
            return Err(Error::ReadOnly);
        }
        let _dir_lock = DirLock::exclusive(&g.mixes_dir, "mixes").map_err(Error::Io)?;
        let path = g.mixes_dir.join(format!("{user}.json"));
        let bytes = serde_json::to_vec_pretty(&mix)
            .map_err(|e| Error::InvalidMix(format!("Serializing mix: {e}")))?;
        fs_store::atomic_write(&path, &bytes).map_err(Error::Io)?;
        Ok(mix)
    }
}
