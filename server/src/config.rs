//! The server's settings, from a TOML file (see `localbeat-server.example.toml`)
//! and optional `LOCALBEAT_*` environment variable overrides.

use crate::fs_store;
use crate::layout::Layout;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where to listen. On the Mac: all addresses ("0.0.0.0:4533"), the firewall
    /// deciding who gets in; on the laptop, loopback.
    pub listen: SocketAddr,
    /// The music folder, holding FLAC, Miscellaneous and Removed (see
    /// `layout.rs`). Read only.
    #[serde(default)]
    pub music: Option<PathBuf>,
    /// Optional explicit FLAC folder (overrides `<music>/FLAC`).
    #[serde(default)]
    pub flac_dir: Option<PathBuf>,
    /// Optional explicit Miscellaneous folder (overrides `<music>/Miscellaneous`).
    #[serde(default)]
    pub misc_dir: Option<PathBuf>,
    /// The old setting, before `music`: still read when it names the FLAC and
    /// Miscellaneous folders of one music folder.
    #[serde(default)]
    pub libraries: Vec<PathBuf>,
    /// Converted Opus files and temporary files. Disposable: delete it and it rebuilds.
    pub cache: PathBuf,
    /// Root state directory; when set, `playlists`, `kept`, and `soundfonts`
    /// default to `<state>/playlists`, `<state>/kept`, and `<state>/soundfonts`.
    #[serde(default)]
    pub state: Option<PathBuf>,
    /// Cores for converting the library in the background (default: all but one).
    #[serde(default)]
    pub workers: Option<usize>,
    /// Rescan the libraries this often, in minutes (default 10).
    #[serde(default = "default_rescan")]
    pub rescan_minutes: u64,
    /// Logins written here, e.g. a shared dev login.
    #[serde(rename = "user", default)]
    pub users: Vec<User>,
    /// A folder of per-person logins: one file per person, named after them,
    /// holding their secret (`localbeat-people` writes them). Read at start, on
    /// SIGHUP, and automatically when files change.
    #[serde(default)]
    pub people: Option<PathBuf>,
    /// Which devices (logins) belong to which user: lines `user: device
    /// device…` (`localbeat-people add DEVICE --user NAME` writes it). A login
    /// not listed is a user of its own. Read with the logins.
    #[serde(rename = "users", default)]
    pub users_file: Option<PathBuf>,
    /// Where playlists are kept, one JSON file each. Not the cache (that is
    /// disposable). Without it the playlist calls answer "not set up".
    #[serde(default)]
    pub playlists: Option<PathBuf>,
    /// Where per-device Kept lists and status snapshots are stored, one JSON
    /// file per device. Defaults to `<playlists>/../kept` when `playlists` is set.
    #[serde(default)]
    pub kept: Option<PathBuf>,
    /// Where shared `.sf2` SoundFonts and per-user ambient mix files are stored.
    /// Defaults to `<playlists>/../soundfonts` when `playlists` is set.
    #[serde(default)]
    pub soundfonts: Option<PathBuf>,
    /// When true, playlists, kept, and soundfonts are opened read-only (for dev
    /// containers mounting production state `:ro`).
    #[serde(default)]
    pub read_only_state: bool,
    /// When false, this instance skips deleting unreferenced Opus cache files
    /// (useful for dev/secondary instances sharing a cache). Default: true.
    #[serde(default = "default_true")]
    pub prune_cache: bool,
    /// Minimum age (seconds) before a stale Opus cache file may be pruned, so
    /// another instance's freshly converted file is never deleted mid-rescan.
    #[serde(default = "default_prune_grace_secs")]
    pub cache_prune_grace_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: "0.0.0.0:4533".parse().unwrap(),
            music: None,
            flac_dir: None,
            misc_dir: None,
            libraries: Vec::new(),
            cache: PathBuf::from("/var/cache/localbeat"),
            state: None,
            workers: None,
            rescan_minutes: default_rescan(),
            users: Vec::new(),
            people: None,
            users_file: None,
            playlists: None,
            kept: None,
            soundfonts: None,
            read_only_state: false,
            prune_cache: default_true(),
            cache_prune_grace_secs: default_prune_grace_secs(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    /// Subsonic's token auth needs the password itself on the server.
    pub password: String,
}

fn default_rescan() -> u64 {
    10
}

fn default_true() -> bool {
    true
}

fn default_prune_grace_secs() -> u64 {
    900
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn parse_env_bool(name: &str, val: &str) -> Result<bool> {
    match val.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("{name}: expected true/false, got {val:?}"),
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        config.validate(&path.display().to_string())?;
        Ok(config)
    }

    /// Loads TOML from `path` (or `LOCALBEAT_CONFIG`, or `./localbeat-server.toml`
    /// if present), then applies `LOCALBEAT_*` environment overrides. If no TOML
    /// file exists and `LOCALBEAT_MUSIC` or `LOCALBEAT_FLAC_DIR` is set, starts
    /// from container defaults so containers can be configured purely via env vars.
    pub fn load_with_env(path: Option<&Path>) -> Result<Config> {
        let env_cfg = env_nonempty("LOCALBEAT_CONFIG").map(PathBuf::from);
        let chosen = path.map(PathBuf::from).or(env_cfg);
        let has_env_music = env_nonempty("LOCALBEAT_MUSIC").is_some() || env_nonempty("LOCALBEAT_FLAC_DIR").is_some();

        let (mut config, origin) = match chosen {
            Some(p) if p.exists() => {
                let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
                let c: Config = toml::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
                (c, p.display().to_string())
            }
            Some(p) if has_env_music => {
                let mut c = Config::default();
                c.state = Some(PathBuf::from("/var/lib/localbeat"));
                (c, format!("environment (missing {})", p.display()))
            }
            Some(p) => {
                let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
                let c: Config = toml::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
                (c, p.display().to_string())
            }
            None => {
                let default_toml = Path::new("localbeat-server.toml");
                if default_toml.exists() {
                    let text = std::fs::read_to_string(default_toml)
                        .with_context(|| format!("reading {}", default_toml.display()))?;
                    let c: Config = toml::from_str(&text)
                        .with_context(|| format!("parsing {}", default_toml.display()))?;
                    (c, default_toml.display().to_string())
                } else if has_env_music {
                    let mut c = Config::default();
                    c.state = Some(PathBuf::from("/var/lib/localbeat"));
                    (c, "environment".to_string())
                } else {
                    bail!("reading localbeat-server.toml: file not found (and LOCALBEAT_MUSIC is not set)");
                }
            }
        };

        config.apply_env_overrides()?;
        config.validate(&origin)?;
        Ok(config)
    }

    fn apply_env_overrides(&mut self) -> Result<()> {
        if let Some(v) = env_nonempty("LOCALBEAT_LISTEN") {
            self.listen = v.parse().with_context(|| format!("LOCALBEAT_LISTEN={v:?}"))?;
        }
        if let Some(v) = env_nonempty("LOCALBEAT_MUSIC") {
            self.music = Some(PathBuf::from(v));
            self.libraries.clear();
        }
        if let Some(v) = env_nonempty("LOCALBEAT_FLAC_DIR") {
            self.flac_dir = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_MISC_DIR") {
            self.misc_dir = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_CACHE") {
            self.cache = PathBuf::from(v);
        }
        if let Some(v) = env_nonempty("LOCALBEAT_STATE") {
            self.state = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_PLAYLISTS") {
            self.playlists = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_KEPT") {
            self.kept = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_SOUNDFONTS") {
            self.soundfonts = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_PEOPLE") {
            self.people = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_USERS") {
            self.users_file = Some(PathBuf::from(v));
        }
        if let Some(v) = env_nonempty("LOCALBEAT_WORKERS") {
            self.workers = Some(v.parse().with_context(|| format!("LOCALBEAT_WORKERS={v:?}"))?);
        }
        if let Some(v) = env_nonempty("LOCALBEAT_RESCAN_MINUTES") {
            self.rescan_minutes = v.parse().with_context(|| format!("LOCALBEAT_RESCAN_MINUTES={v:?}"))?;
        }
        if let Some(v) = env_nonempty("LOCALBEAT_READ_ONLY_STATE") {
            self.read_only_state = parse_env_bool("LOCALBEAT_READ_ONLY_STATE", &v)?;
        }
        if let Some(v) = env_nonempty("LOCALBEAT_PRUNE_CACHE") {
            self.prune_cache = parse_env_bool("LOCALBEAT_PRUNE_CACHE", &v)?;
        }
        if let Some(v) = env_nonempty("LOCALBEAT_CACHE_PRUNE_GRACE_SECS") {
            self.cache_prune_grace_secs = v
                .parse()
                .with_context(|| format!("LOCALBEAT_CACHE_PRUNE_GRACE_SECS={v:?}"))?;
        }
        if let (Some(u), Some(p)) = (env_nonempty("LOCALBEAT_USER"), env_nonempty("LOCALBEAT_PASSWORD")) {
            if let Some(existing) = self.users.iter_mut().find(|x| x.name == u) {
                existing.password = p;
            } else {
                self.users.push(User { name: u, password: p });
            }
        }
        Ok(())
    }

    fn validate(&self, origin: &str) -> Result<()> {
        self.layout().with_context(|| origin.to_string())?;
        if self.users.is_empty() && self.people.is_none() {
            bail!("{origin}: no [[user]] and no people folder");
        }
        Ok(())
    }

    /// Where the library lives: `music` (with optional `flac_dir`/`misc_dir`
    /// overrides), explicit `flac_dir`/`misc_dir`, else the old `libraries`.
    pub fn layout(&self) -> Result<Layout> {
        match (&self.music, self.libraries.is_empty()) {
            (Some(_), false) => bail!("both music and libraries: keep only music"),
            (Some(music), true) => Ok(Layout::with_overrides(
                music,
                self.flac_dir.clone(),
                self.misc_dir.clone(),
            )),
            (None, true) if self.flac_dir.is_some() || self.misc_dir.is_some() => {
                let base = self
                    .flac_dir
                    .as_deref()
                    .or(self.misc_dir.as_deref())
                    .and_then(|p| p.parent())
                    .unwrap_or_else(|| Path::new("."));
                Ok(Layout::with_overrides(
                    base,
                    self.flac_dir.clone(),
                    self.misc_dir.clone(),
                ))
            }
            (None, _) => Layout::from_libraries(&self.libraries),
        }
    }

    /// Everyone who can log in: the `[[user]]`s, then the people folder.
    pub fn logins(&self) -> Vec<User> {
        let mut all = self.users.clone();
        if let Some(dir) = &self.people {
            for person in load_people(dir) {
                if all.iter().any(|u| u.name == person.name) {
                    tracing::warn!("{}: {} is also a [[user]]; the [[user]] wins", dir.display(), person.name);
                } else {
                    all.push(person);
                }
            }
        }
        all
    }

    /// Cheap fingerprint of the `people` directory and `users_file` so running
    /// instances detect added/revoked logins without needing SIGHUP.
    pub fn logins_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        if let Some(dir) = &self.people
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut items = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let stamp = entry.metadata().map(|m| fs_store::file_stamp(&m)).unwrap_or_default();
                items.push((name, stamp));
            }
            items.sort_by(|a, b| a.0.cmp(&b.0));
            items.hash(&mut h);
        }
        if let Some(path) = &self.users_file {
            let stamp = std::fs::metadata(path).map(|m| fs_store::file_stamp(&m)).ok();
            stamp.hash(&mut h);
        }
        h.finish()
    }

    /// Device (login) → user, from the users file.
    pub fn users(&self) -> std::collections::HashMap<String, String> {
        match &self.users_file {
            Some(path) => match std::fs::read_to_string(path) {
                Ok(text) => parse_users(&text, &path.display().to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
                Err(e) => {
                    tracing::warn!("users file {}: {e}", path.display());
                    Default::default()
                }
            },
            None => Default::default(),
        }
    }

    pub fn workers(&self) -> usize {
        self.workers.unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get().saturating_sub(1)).unwrap_or(1).max(1)
        })
    }

    /// Where playlists live: explicit `playlists`, else `<state>/playlists`.
    pub fn playlists_dir(&self) -> Option<PathBuf> {
        self.playlists
            .clone()
            .or_else(|| self.state.as_ref().map(|s| s.join("playlists")))
    }

    /// Where per-device Kept lists live: explicit `kept`, else `<state>/kept` or sibling `kept/` next to `playlists`.
    pub fn kept_dir(&self) -> Option<PathBuf> {
        self.kept
            .clone()
            .or_else(|| self.state.as_ref().map(|s| s.join("kept")))
            .or_else(|| self.playlists.as_ref().and_then(|p| p.parent()).map(|p| p.join("kept")))
    }

    /// Where SoundFonts and per-user mixes live: explicit `soundfonts`, else `<state>/soundfonts` or sibling `soundfonts/` next to `playlists`.
    pub fn soundfonts_dir(&self) -> Option<PathBuf> {
        self.soundfonts
            .clone()
            .or_else(|| self.state.as_ref().map(|s| s.join("soundfonts")))
            .or_else(|| self.playlists.as_ref().and_then(|p| p.parent()).map(|p| p.join("soundfonts")))
    }
}

/// Shortest secret accepted from the people folder (`localbeat-people` makes 24).
pub const MIN_SECRET: usize = 16;

/// The people folder: a file per person, `NAME` holding the secret. Anything
/// else (other names, short secrets, unreadable files) is skipped with a warning.
fn load_people(dir: &Path) -> Vec<User> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!("people folder {}: {e}", dir.display());
            return Vec::new();
        }
    };
    let mut people = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if !valid_name(&name) {
            tracing::warn!("{}: not a person's name (lowercase letters, digits, -); skipped", path.display());
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) if text.trim().len() >= MIN_SECRET => {
                people.push(User { name, password: text.trim().to_string() })
            }
            Ok(_) => tracing::warn!("{}: secret shorter than {MIN_SECRET}; skipped", path.display()),
            Err(e) => tracing::warn!("{}: {e}; skipped", path.display()),
        }
    }
    people.sort_by(|a, b| a.name.cmp(&b.name));
    people
}

/// The users file: `user: device device…` per line, `#` comments. A device
/// under two users stays with the first; bad names are skipped with a warning.
pub fn parse_users(text: &str, origin: &str) -> std::collections::HashMap<String, String> {
    let mut devices = std::collections::HashMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((user, list)) = line.split_once(':') else {
            tracing::warn!("{origin}:{}: not `user: device…`; skipped", n + 1);
            continue;
        };
        let user = user.trim();
        if !valid_name(user) {
            tracing::warn!("{origin}:{}: {user:?} is not a user name; skipped", n + 1);
            continue;
        }
        for device in list.split_whitespace() {
            if !valid_name(device) {
                tracing::warn!("{origin}:{}: {device:?} is not a device name; skipped", n + 1);
            } else if let Some(first) = devices.get(device) {
                if first != user {
                    tracing::warn!("{origin}:{}: {device} already belongs to {first}; skipped", n + 1);
                }
            } else {
                devices.insert(device.to_string(), user.to_string());
            }
        }
    }
    devices
}

/// Every user: the owners in the users file (device → user), and each login
/// not listed there (a device of its own). Sorted, once each. The server's
/// `getUsers` and `localbeat-server people users` both answer with this.
pub fn user_names<'a>(owners: &std::collections::HashMap<String, String>, logins: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut all: Vec<String> = owners.values().cloned().collect();
    for login in logins {
        all.push(owners.get(login).cloned().unwrap_or_else(|| login.to_string()));
    }
    all.sort();
    all.dedup();
    all
}

/// A device or user name: lowercase letters, digits and -, up to 31
/// (`localbeat-server people` and the server both use it).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= 31
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}
