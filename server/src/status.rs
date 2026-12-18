//! `getServerStatus`, our `localbeatServerStatus` extension: what LocalBeat
//! Studio's "Server status" window shows. The computer (fastfetch's plain
//! text, when it's installed), each disk's size and use, the space the
//! library folders, the removed songs and the Opus copies take, and how far
//! the background conversion has got. Any login may ask: system facts only,
//! no logins, addresses or users.

use crate::AppState;
use crate::library::Catalogue;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const EXTENSION: &str = "localbeatServerStatus";

/// fastfetch's settings: the machine, no logo, no colours, the CPU's
/// temperature (the Mac Mini's fan story). Not LocalIp (the addresses) and
/// not Disk (the reply has its own, per library folder). A file, because
/// fastfetch 2.x dropped per-module command-line options (`--cpu-temp`).
const FASTFETCH_CONFIG: &str = r#"{
  "logo": { "type": "none" },
  "display": { "pipe": true },
  "modules": ["title", "separator", "os", "host", "kernel", "uptime", "packages",
              { "type": "cpu", "temp": true }, "gpu", "memory", "swap", "loadavg"]
}
"#;
const FASTFETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// The `serverStatus` object.
pub async fn status(state: &Arc<AppState>) -> Value {
    let cat = state.catalogue.read().unwrap().clone();
    let st = state.clone();
    let measured = tokio::task::spawn_blocking(move || measure(&st, &cat));
    let (fastfetch, measured) = tokio::join!(fastfetch(&state.config.cache), measured);
    let mut v = measured.unwrap_or_else(|e| json!({ "measureError": e.to_string() }));
    v["version"] = json!(env!("CARGO_PKG_VERSION"));
    v["uptimeSecs"] = json!(state.started.elapsed().as_secs());
    v["scanning"] = json!(state.is_scanning());
    if let Some(t) = state.last_scan() {
        let secs = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        v["lastScan"] = json!(crate::library::iso8601(secs));
    }
    match fastfetch {
        Ok(text) => v["fastfetch"] = json!(text),
        Err(e) => v["fastfetchError"] = json!(e),
    }
    let default_backup = state
        .config
        .state
        .as_ref()
        .map(|s| s.join("backup-status.json"))
        .unwrap_or_else(|| PathBuf::from("/var/lib/localbeat/backup-status.json"));
    let backup_path = std::env::var("LOCALBEAT_BACKUP_STATUS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default_backup);
    if let Some(backup) = read_backup_status(&backup_path) {
        v["backup"] = backup;
    }
    v
}

/// Reads `/var/lib/localbeat/backup-status.json` (written atomically by
/// `localbeat-backup`) and returns a camelCase summary for `getServerStatus`.
fn read_backup_status(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    let d: Value = serde_json::from_str(&raw).ok()?;
    if !d["configured"].as_bool().unwrap_or(false) {
        return None;
    }
    Some(json!({
        "state": d["state"].as_str().unwrap_or("unknown"),
        "paused": d["paused"].as_bool().unwrap_or(false),
        "running": d["running"].as_bool().unwrap_or(false),
        "seeded": d["seeded"].as_bool().unwrap_or(false),
        "seedPercent": d["seed_percent"].as_f64().unwrap_or(0.0),
        "seedIncludedBytes": d["seed_included_bytes"].as_u64().unwrap_or(0),
        "seedTotalBytes": d["seed_total_bytes"].as_u64().unwrap_or(0),
        "lastRunAt": d["last_run_at"],
        "lastRunOk": d["last_run_ok"],
        "lastError": d["last_error"],
        "snapshotCount": d["snapshot_count"].as_u64().unwrap_or(0),
        "lastCheckAt": d["last_check_at"],
        "lastCheckOk": d["last_check_ok"],
    }))
}

/// Folders, disks and the conversion: reads the file system (blocking).
fn measure(state: &AppState, cat: &Catalogue) -> Value {
    let mut folders: Vec<(String, &'static str, PathBuf)> = Vec::new();
    for folder in crate::layout::LibraryFolder::ALL {
        folders.push((folder.name().into(), "library", state.layout.folder(folder)));
    }
    // Songs taken out of the library (`localbeat-server remove`): they still
    // take space until emptied.
    let removed = state.layout.removed();
    if removed.is_dir() {
        folders.push(("Removed".into(), "removed", removed));
    }
    folders.push(("Opus copies".into(), "cache", state.config.cache.join("opus")));

    let folder_json: Vec<Value> = folders
        .iter()
        .map(|(name, kind, path)| {
            let (files, bytes) = du(path);
            json!({ "name": name, "kind": kind, "path": path.display().to_string(), "files": files, "bytes": bytes })
        })
        .collect();

    // One entry per file system, with the folders on it.
    let mut disks: Vec<(PathBuf, Vec<String>)> = Vec::new();
    let mut places: Vec<(String, PathBuf)> = folders.iter().map(|(n, _, p)| (n.clone(), p.clone())).collect();
    places.push(("System".into(), PathBuf::from("/")));
    for (name, path) in places {
        if !path.exists() {
            continue;
        }
        let mount = mount_point(&path);
        match disks.iter_mut().find(|d| d.0 == mount) {
            Some(d) => d.1.push(name),
            None => disks.push((mount, vec![name])),
        }
    }
    let disk_json: Vec<Value> = disks
        .into_iter()
        .filter_map(|(mount, holds)| {
            let s = space(&mount)?;
            Some(json!({ "mount": mount.display().to_string(), "total": s.total, "used": s.used, "available": s.available, "holds": holds }))
        })
        .collect();

    let flac: Vec<_> = cat.songs.values().filter(|s| crate::opus::needs_conversion(s)).collect();
    let made = flac.iter().filter(|s| state.converter.path_for(s).exists()).count();

    json!({
        "songs": cat.songs.len(),
        "albums": cat.albums.len(),
        "folders": folder_json,
        "disks": disk_json,
        "opus": { "made": made, "needed": flac.len() },
    })
}

/// Files and bytes under `dir` (not following links).
fn du(dir: &Path) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    for e in walkdir::WalkDir::new(dir).into_iter().flatten() {
        if e.file_type().is_file()
            && let Ok(m) = e.metadata()
        {
            files += 1;
            bytes += m.len();
        }
    }
    (files, bytes)
}

/// The top folder of the file system holding `p`.
#[cfg(unix)]
fn mount_point(p: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let device = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
    let Some(dev) = device(p) else { return p.to_path_buf() };
    let mut at = p.to_path_buf();
    while let Some(parent) = at.parent() {
        if device(parent) != Some(dev) {
            break;
        }
        at = parent.to_path_buf();
    }
    at
}

#[cfg(not(unix))]
fn mount_point(p: &Path) -> PathBuf {
    p.ancestors().last().unwrap_or(p).to_path_buf()
}

struct Space {
    total: u64,
    used: u64,
    /// Free for an ordinary user (less than total − used: blocks kept for root).
    available: u64,
}

#[cfg(unix)]
fn space(p: &Path) -> Option<Space> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid C string and a zeroed statvfs for the call to fill.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let block = s.f_frsize as u64;
    Some(Space {
        total: s.f_blocks as u64 * block,
        used: (s.f_blocks as u64).saturating_sub(s.f_bfree as u64) * block,
        available: s.f_bavail as u64 * block,
    })
}

#[cfg(not(unix))]
fn space(_: &Path) -> Option<Space> {
    None // The Windows desktop server: later.
}

/// fastfetch's report as plain text, or why there's none. Its settings go
/// in the cache folder (the one place the service may write).
async fn fastfetch(cache: &Path) -> Result<String, String> {
    let config = cache.join("fastfetch.jsonc");
    let up_to_date = std::fs::read_to_string(&config).is_ok_and(|s| s == FASTFETCH_CONFIG);
    let with_config = if up_to_date {
        true
    } else {
        crate::fs_store::atomic_write(&config, FASTFETCH_CONFIG.as_bytes()).is_ok()
    };
    let run = |args: Vec<std::ffi::OsString>| async move {
        let mut cmd = tokio::process::Command::new("fastfetch");
        cmd.args(args).kill_on_drop(true).stdin(std::process::Stdio::null());
        match tokio::time::timeout(FASTFETCH_TIMEOUT, cmd.output()).await {
            Err(_) => Err("fastfetch took too long".to_string()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Err("fastfetch isn't installed on the server".to_string()),
            Ok(Err(e)) => Err(format!("running fastfetch: {e}")),
            // It reports bad settings on stdout and still exits 0.
            Ok(Ok(out)) => {
                let text = strip_ansi(&String::from_utf8_lossy(&out.stdout));
                if out.status.success() && !text.is_empty() && !text.starts_with("Error:") {
                    Ok(text)
                } else {
                    let why = if text.is_empty() { String::from_utf8_lossy(&out.stderr).trim().to_string() } else { text };
                    Err(format!("fastfetch failed: {why}"))
                }
            }
        }
    };
    // Same modules, without the temperature (and without the addresses).
    let plain = || {
        let structure = "Title:Separator:OS:Host:Kernel:Uptime:Packages:CPU:GPU:Memory:Swap:Loadavg";
        vec!["--pipe".into(), "--logo".into(), "none".into(), "--structure".into(), structure.into()]
    };
    if !with_config {
        return run(plain()).await;
    }
    match run(vec!["--config".into(), config.into_os_string()]).await {
        // A fastfetch that reads the settings file differently.
        Err(e) if e.starts_with("fastfetch failed") => run(plain()).await,
        other => other,
    }
}

/// `--pipe` already means no colours; this catches any escape left over.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn strips_escapes() {
        assert_eq!(super::strip_ansi("\u{1b}[1;34mOS\u{1b}[0m: Fedora\n\n"), "OS: Fedora");
    }

    #[test]
    fn reads_backup_status_json() {
        let dir = std::env::temp_dir().join(format!("lb-status-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("backup-status.json");
        assert!(super::read_backup_status(&p).is_none());

        std::fs::write(&p, r#"{"configured":false,"state":"unconfigured"}"#).unwrap();
        assert!(super::read_backup_status(&p).is_none());

        std::fs::write(
            &p,
            r#"{"configured":true,"state":"seeding","paused":false,"running":false,"seeded":false,"seed_percent":42.5,"seed_included_bytes":1000,"seed_total_bytes":2500,"last_run_at":"2026-11-25T07:00:00Z","last_run_ok":true,"last_error":null,"snapshot_count":3,"last_check_at":"2026-11-24T08:00:00Z","last_check_ok":true}"#,
        )
        .unwrap();
        let b = super::read_backup_status(&p).unwrap();
        assert_eq!(b["state"], "seeding");
        assert_eq!(b["seedPercent"], 42.5);
        assert_eq!(b["snapshotCount"], 3);
        assert_eq!(b["lastRunAt"], "2026-11-25T07:00:00Z");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
