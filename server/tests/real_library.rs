//! The user's real library (~/Music/FLAC and ~/Music/Miscellaneous), when it's
//! there: every file reads, and only lossy duplicates are left out. Skipped
//! quietly on other computers.

use localbeat_server::library::scan;
use std::path::PathBuf;

#[test]
fn real_library() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
    let libs: Vec<PathBuf> = ["Music/FLAC", "Music/Miscellaneous"].iter().map(|d| home.join(d)).filter(|d| d.is_dir()).collect();
    if libs.is_empty() {
        eprintln!("no ~/Music/FLAC: skipped");
        return;
    }
    let audio = ["flac", "opus", "ogg", "m4a", "mp3"];
    let files: Vec<PathBuf> = libs
        .iter()
        .flat_map(|l| walkdir::WalkDir::new(l).follow_links(true).into_iter().filter_map(Result::ok))
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| p.extension().and_then(|x| x.to_str()).is_some_and(|x| audio.contains(&x.to_lowercase().as_str())))
        .collect();
    let cat = scan(&libs, None);
    let kept: std::collections::HashSet<&PathBuf> = cat.songs.values().map(|s| &s.path).collect();
    let dropped: Vec<&PathBuf> = files.iter().filter(|p| !kept.contains(p)).collect();
    for p in &dropped {
        assert!(
            !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("flac")),
            "a FLAC was left out (unreadable, or taken for a duplicate): {}",
            p.display()
        );
        assert!(libs.len() < 2 || p.starts_with(&libs[1]), "only Miscellaneous copies give way: {}", p.display());
    }
    // Problems in the files themselves: listed, not failed (they're the library's to fix).
    let mut problems = Vec::new();
    for s in cat.songs.values() {
        if s.duration_secs == 0 {
            problems.push(format!("no length in the header: {}", s.path.display()));
        }
        if s.suffix == "flac" && (s.album.is_empty() || s.artist.is_empty()) {
            problems.push(format!("FLAC without album/artist tags: {}", s.path.display()));
        }
    }
    problems.sort();
    for p in &problems {
        eprintln!("  problem: {p}");
    }
    eprintln!(
        "real library: {} files, {} songs in {} albums, {} lossy duplicates left out",
        files.len(), cat.songs.len(), cat.albums.len(), dropped.len()
    );
    for p in dropped.iter() {
        eprintln!("  left out: {}", p.display());
    }
}
