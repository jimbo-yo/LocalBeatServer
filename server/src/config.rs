//! The server's settings, from a TOML file (see `localbeat-server.example.toml`).

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where to listen. On the Mac: all addresses ("0.0.0.0:4533"), the firewall
    /// deciding who gets in; on the laptop, loopback.
    pub listen: SocketAddr,
    /// Music folders (the FLAC library, Miscellaneous). Read only.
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
        if config.libraries.is_empty() {
            bail!("{}: no libraries", path.display());
        }
        if config.users.is_empty() && config.people.is_none() {
            bail!("{}: no [[user]] and no people folder", path.display());
        }
        Ok(config)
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

    pub fn workers(&self) -> usize {
        self.workers.unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get().saturating_sub(1)).unwrap_or(1).max(1)
        })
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

/// Same rule as `localbeat-people`: lowercase letters, digits and -, up to 31.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= 31
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}
