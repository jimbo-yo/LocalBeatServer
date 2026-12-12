//! What `localbeat-server people` asks of the system: WireGuard keys and
//! the running tunnel, reloading the music server, the writers' keys, file
//! ownership. [Real] does it; the tests put in a stand-in.

use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub trait System {
    /// A new WireGuard private key.
    fn genkey(&self) -> Result<String>;
    fn pubkey(&self, private_key: &str) -> Result<String>;
    fn genpsk(&self) -> Result<String>;
    /// Has the running tunnel take up wg0.conf (without dropping the others).
    fn sync_wg(&self) -> Result<()>;
    /// Has the music server read the logins and the users file again.
    fn reload_server(&self) -> Result<()>;
    /// Public key → when its device last connected (seconds since 1970).
    fn handshakes(&self) -> HashMap<String, u64>;
    /// Runs `localbeat-writers ARGS` as the music's owner; its output, or its
    /// message when it fails.
    fn writers(&self, args: &[&str], stdin: Option<&str>) -> Result<String>;
    /// A file the music server reads (logins, users file): root:localbeat 640.
    fn share_with_server(&self, path: &Path) -> Result<()>;
}

/// The real thing. `sync: false` (NO_SYNC=1, for test-admin.sh) leaves the
/// running tunnel, the music server and file owners alone.
pub struct Real {
    pub sync: bool,
    pub writers_cmd: PathBuf,
    pub music_dir: PathBuf,
}

impl Real {
    pub fn from_env() -> Real {
        let var = |k: &str, d: &str| std::env::var_os(k).map(PathBuf::from).unwrap_or_else(|| d.into());
        Real {
            sync: std::env::var_os("NO_SYNC").is_none_or(|v| v.is_empty()),
            writers_cmd: var("WRITERS_CMD", "/usr/local/bin/localbeat-writers"),
            music_dir: var("MUSIC_DIR", "/srv/music"),
        }
    }
}

/// Runs a command; its output (trimmed), or its message.
fn run(cmd: &mut Command, stdin: Option<&str>) -> Result<String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {name}"))?;
    if let Some(input) = stdin {
        child.stdin.take().unwrap().write_all(input.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("{}", if err.is_empty() { if text.is_empty() { format!("{name}: {}", out.status) } else { text } } else { err });
    }
    Ok(text)
}

#[cfg(unix)]
fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn is_root() -> bool {
    false
}

impl System for Real {
    fn genkey(&self) -> Result<String> {
        run(Command::new("wg").arg("genkey"), None)
    }

    fn pubkey(&self, private_key: &str) -> Result<String> {
        run(Command::new("wg").arg("pubkey"), Some(&format!("{private_key}\n")))
    }

    fn genpsk(&self) -> Result<String> {
        run(Command::new("wg").arg("genpsk"), None)
    }

    fn sync_wg(&self) -> Result<()> {
        if !self.sync || run(Command::new("ip").args(["link", "show", "wg0"]), None).is_err() {
            return Ok(());
        }
        let sync_cmd = std::env::var_os("WG_SYNC_CMD")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/local/sbin/wg0-sync"));
        let wg_conf = std::env::var_os("WG_CONF")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/wireguard/wg0.conf"));
        if sync_cmd.is_file()
            && super::wg::dropin_dir(&wg_conf).is_some_and(|d| d.join("10-localbeat.conf").is_file())
        {
            return run(&mut Command::new(&sync_cmd), None).map(|_| ());
        }
        run(Command::new("bash").args(["-c", "wg syncconf wg0 <(wg-quick strip wg0)"]), None).map(|_| ())
    }

    fn reload_server(&self) -> Result<()> {
        if !self.sync {
            return Ok(());
        }
        if run(Command::new("systemctl").args(["is-active", "--quiet", "localbeat-server"]), None).is_ok() {
            run(Command::new("systemctl").args(["reload", "localbeat-server"]), None)?;
        }
        Ok(())
    }

    fn handshakes(&self) -> HashMap<String, u64> {
        if !self.sync {
            return HashMap::new();
        }
        let out = run(Command::new("wg").args(["show", "wg0", "latest-handshakes"]), None).unwrap_or_default();
        out.lines()
            .filter_map(|l| {
                let (key, secs) = l.split_once('\t')?;
                Some((key.to_string(), secs.trim().parse().ok()?))
            })
            .collect()
    }

    fn writers(&self, args: &[&str], stdin: Option<&str>) -> Result<String> {
        // localbeat-writers refuses root: the keys are the music owner's.
        let mut cmd = if is_root() {
            let (uid, gid) = owner(&self.music_dir)?;
            let mut c = Command::new("setpriv");
            c.args([format!("--reuid={uid}"), format!("--regid={gid}"), "--init-groups".into(), "--reset-env".into()]);
            c.arg(&self.writers_cmd);
            c
        } else {
            Command::new(&self.writers_cmd)
        };
        cmd.args(args);
        run(&mut cmd, stdin).map_err(|e| anyhow::anyhow!("{}", e.to_string().trim_start_matches("localbeat-writers: ")))
    }

    fn share_with_server(&self, path: &Path) -> Result<()> {
        if !self.sync {
            return Ok(());
        }
        run(Command::new("chown").arg("root:localbeat").arg(path), None)?;
        set_mode(path, 0o640)
    }
}

#[cfg(unix)]
fn owner(dir: &Path) -> Result<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(dir).with_context(|| dir.display().to_string())?;
    // The owner's own group (as the admin page did: pwd's gid).
    // SAFETY: getpwuid returns a pointer into static storage or null.
    let gid = unsafe {
        let pw = libc::getpwuid(meta.uid());
        if pw.is_null() { meta.gid() } else { (*pw).pw_gid }
    };
    Ok((meta.uid(), gid))
}

#[cfg(not(unix))]
fn owner(_dir: &Path) -> Result<(u32, u32)> {
    bail!("not on this system")
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).with_context(|| path.display().to_string())
}

#[cfg(not(unix))]
pub fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}
