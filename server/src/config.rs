//! The server's settings, from a TOML file (see `localbeat-server.example.toml`).

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use crate::layout::Layout;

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
    /// The old setting, before `music`: still read when it names the FLAC and
    /// Miscellaneous folders of one music folder.
    #[serde(default)]
    pub libraries: Vec<PathBuf>,
    /// Converted Opus files and temporary files. Disposable: delete it and it rebuilds.
    pub cache: PathBuf,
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
    /// holding their secret (`localbeat-people` writes them). Read at start and
    /// on SIGHUP (`systemctl reload localbeat-server`), so adding or revoking
    /// someone needs no restart.
    #[serde(default)]
    pub people: Option<PathBuf>,
    /// Which devices (logins) belong to which user: lines `user: device
    /// device…` (`localbeat-people add DEVICE --user NAME` writes it). A login
    /// not listed is a user of its own. Read with the logins (start, SIGHUP).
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

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        config.layout().with_context(|| path.display().to_string())?;
        if config.users.is_empty() && config.people.is_none() {
            bail!("{}: no [[user]] and no people folder", path.display());
        }
        Ok(config)
    }

    /// Where the library lives: `music`, else the old `libraries`.
    pub fn layout(&self) -> Result<Layout> {
        match (&self.music, self.libraries.is_empty()) {
            (Some(_), false) => bail!("both music and libraries: keep only music"),
            (Some(music), true) => Ok(Layout::new(music)),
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

    /// Where per-device Kept lists live: explicit `kept`, else sibling `kept/` next to `playlists`.
    pub fn kept_dir(&self) -> Option<PathBuf> {
        self.kept
            .clone()
            .or_else(|| self.playlists.as_ref().and_then(|p| p.parent()).map(|p| p.join("kept")))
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
