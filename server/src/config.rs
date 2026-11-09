//! The server's settings, from a TOML file (see `localbeat-server.example.toml`).

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where to listen. On the Pi: the WireGuard address only, e.g. "10.8.0.1:4533".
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
    #[serde(rename = "user", default)]
    pub users: Vec<User>,
}

#[derive(Debug, Deserialize)]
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
        if config.users.is_empty() {
            bail!("{}: no [[user]]", path.display());
        }
        Ok(config)
    }

    pub fn workers(&self) -> usize {
        self.workers.unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get().saturating_sub(1)).unwrap_or(1).max(1)
        })
    }
}
