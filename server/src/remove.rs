//! Taking songs out of the library: `localbeat-server remove <MUSIC>` (called
//! by `localbeat-writer-session` on `localbeat-remove`, LocalBeat Studio's
//! "Remove from library…").
//!
//! Song paths on stdin, one per line, as the server's song `path` gives them.
//! Nothing is deleted: each song found moves to
//!   <music>/Removed/<date_time>/<library folder>/<song path>
//! (both copies when FLAC and Miscellaneous hold the path). An album folder
//! left with no music goes along (cover, rip log), and an artist folder left
//! empty is removed. Undo = move back, then a scan. One line out per song:
//! `removed FOLDER/PATH`, `missing PATH` or `refused PATH` (not a valid
//! song path; symlinks are never followed).

use crate::layout::{self, Layout, LibraryFolder};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::Path;

/// Removes the songs named in `reader`, reporting to `writer`.
pub fn process_stream(layout: &Layout, reader: impl BufRead, writer: impl Write) -> Result<()> {
    process_stream_at(layout, &stamp(), reader, writer)
}

/// [process_stream] into `Removed/<stamp>`.
pub fn process_stream_at(layout: &Layout, stamp: &str, reader: impl BufRead, mut writer: impl Write) -> Result<()> {
    let batch = layout.removed().join(stamp);
    // Album folders songs left: (library folder, folder inside it).
    let mut left: BTreeSet<(LibraryFolder, String)> = BTreeSet::new();
    for line in reader.lines() {
        let line = line?;
        let path = line.trim_end_matches('\r');
        if path.is_empty() {
            continue;
        }
        if !layout::valid_song_path(path) {
            writeln!(writer, "refused {path}")?;
            continue;
        }
        let found = layout.find(path);
        if found.is_empty() {
            writeln!(writer, "missing {path}")?;
            continue;
        }
        for (folder, file) in found {
            let dest = layout::join(&batch.join(folder.name()), path);
            move_into_place(&file, &dest)?;
            writeln!(writer, "removed {folder}/{path}")?;
            if let Some((dir, _)) = path.rsplit_once('/') {
                left.insert((folder, dir.to_string()));
            }
        }
    }
    for (folder, dir) in left {
        let here = layout::join(&layout.folder(folder), &dir);
        if !here.is_dir() || has_music(&here) {
            continue;
        }
        let dest = layout::join(&batch.join(folder.name()), &dir);
        std::fs::create_dir_all(&dest).with_context(|| dest.display().to_string())?;
        for entry in std::fs::read_dir(&here)?.flatten() {
            let to = dest.join(entry.file_name());
            if !to.exists() {
                let _ = std::fs::rename(entry.path(), to);
            }
        }
        let _ = std::fs::remove_dir(&here);
        // An artist folder left empty (never the library folder itself).
        if dir.contains('/') {
            if let Some(artist) = here.parent() {
                let _ = std::fs::remove_dir(artist);
            }
        }
    }
    writer.flush()?;
    Ok(())
}

/// Moves `from` to `to` (folders made as needed), never over an existing file.
fn move_into_place(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).with_context(|| parent.display().to_string())?;
    }
    if to.exists() {
        bail!("{} is already there", to.display());
    }
    std::fs::rename(from, to).with_context(|| format!("moving {} to {}", from.display(), to.display()))
}

/// Whether a folder still holds a music file, at any depth.
fn has_music(dir: &Path) -> bool {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .any(|e| e.file_type().is_file() && layout::is_music(e.path()))
}

/// The batch's folder name: local time, "2026-11-19_101500".
#[cfg(unix)]
fn stamp() -> String {
    // SAFETY: time and localtime_r only write to the tm we own.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        libc::localtime_r(&now, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02}_{:02}{:02}{:02}",
        tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec
    )
}

/// The batch's folder name: UTC here (no local time zone without libc).
#[cfg(not(unix))]
fn stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let iso = crate::library::iso8601(secs); // 2026-11-19T10:15:00Z
    format!("{}_{}", &iso[..10], iso[11..19].replace(':', ""))
}

/// CLI entrypoint: `localbeat-server remove <MUSIC>`.
pub fn cli(args: &[String]) -> Result<()> {
    let Some(music) = args.first() else {
        bail!("usage: localbeat-server remove <MUSIC>");
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    process_stream(&Layout::new(music), stdin.lock(), stdout.lock())
}
