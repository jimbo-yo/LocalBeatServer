//! `localbeat-server remove`: songs out of the library into Removed (what
//! LocalBeat Studio's "Remove from library…" runs through the writer's key).

use localbeat_server::layout::Layout;
use localbeat_server::remove::process_stream_at;
use std::path::Path;

const STAMP: &str = "2026-11-28_101500";

/// A scratch music folder like the one host/test-writers.sh used to build.
fn music() -> (tempfile::TempDir, Layout) {
    let dir = tempfile::tempdir().unwrap();
    let m = dir.path();
    for d in ["FLAC/Artist/Album", "FLAC/Artist/Other", "Miscellaneous/Artist/Album"] {
        std::fs::create_dir_all(m.join(d)).unwrap();
    }
    for f in ["01. Artist - One.flac", "02. Artist - Two.flac", "cover.jpg", "Album.log"] {
        std::fs::write(m.join("FLAC/Artist/Album").join(f), "x").unwrap();
    }
    std::fs::write(m.join("FLAC/Artist/Other/01. Artist - Else.flac"), "x").unwrap();
    std::fs::write(m.join("Miscellaneous/Artist/Album/01. Artist - One.flac"), "x").unwrap();
    let layout = Layout::new(m);
    (dir, layout)
}

fn remove(layout: &Layout, input: &str) -> Vec<String> {
    let mut out = Vec::new();
    process_stream_at(layout, STAMP, input.as_bytes(), &mut out).unwrap();
    String::from_utf8(out).unwrap().lines().map(str::to_string).collect()
}

#[test]
fn one_song_then_the_rest_of_the_album() {
    let (_dir, l) = music();
    let m = l.music().to_path_buf();
    let out = remove(&l, "Artist/Album/02. Artist - Two.flac\nArtist/Album/03. Nope.flac\n");
    assert_eq!(out, ["removed FLAC/Artist/Album/02. Artist - Two.flac", "missing Artist/Album/03. Nope.flac"]);
    assert!(!m.join("FLAC/Artist/Album/02. Artist - Two.flac").exists());
    assert!(m.join("FLAC/Artist/Album/01. Artist - One.flac").is_file(), "only that song left the album");
    assert!(m.join(format!("Removed/{STAMP}/FLAC/Artist/Album/02. Artist - Two.flac")).is_file());
    assert!(m.join("FLAC/Artist/Album/cover.jpg").is_file(), "cover stays while the album has music");

    // The same path in both library folders: both go (CRLF from Windows is fine).
    let out = remove(&l, "Artist/Album/01. Artist - One.flac\r\n");
    assert_eq!(
        out,
        ["removed FLAC/Artist/Album/01. Artist - One.flac", "removed Miscellaneous/Artist/Album/01. Artist - One.flac"]
    );
    assert!(!m.join("FLAC/Artist/Album").exists(), "album folder with no music left goes too");
    let gone = m.join(format!("Removed/{STAMP}/FLAC/Artist/Album"));
    assert!(gone.join("cover.jpg").is_file() && gone.join("Album.log").is_file(), "cover and log moved with it");
    assert!(m.join("FLAC/Artist/Other").is_dir(), "the artist's other album stays");
    assert!(!m.join("Miscellaneous/Artist").exists(), "empty artist folder removed");
    assert!(m.join("Miscellaneous").is_dir(), "library folder kept");
}

#[test]
fn refused_and_not_followed() {
    let (_dir, l) = music();
    let m = l.music().to_path_buf();
    let out = remove(
        &l,
        "../outside/secret.flac\n/etc/passwd.flac\nArtist/./Album/01. Artist - One.flac\nArtist/Album/cover.jpg\nArtist\\Album\\x.flac\n\n",
    );
    assert_eq!(
        out,
        [
            "refused ../outside/secret.flac",
            "refused /etc/passwd.flac",
            "refused Artist/./Album/01. Artist - One.flac",
            "refused Artist/Album/cover.jpg",
            "refused Artist\\Album\\x.flac",
        ]
    );
    assert!(!m.join("Removed").exists(), "nothing moved");
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.flac"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), m.join("FLAC/Escape")).unwrap();
        assert_eq!(remove(&l, "Escape/secret.flac\n"), ["missing Escape/secret.flac"]);
        assert!(outside.path().join("secret.flac").is_file(), "a symlink out of the library is not followed");
    }
}

#[test]
fn unplayable_music_counts_as_music() {
    let (_dir, l) = music();
    let m = l.music().to_path_buf();
    std::fs::write(m.join("FLAC/Artist/Other/02. Artist - Old.m4p"), "x").unwrap();
    assert_eq!(remove(&l, "Artist/Other/01. Artist - Else.flac\n"), ["removed FLAC/Artist/Other/01. Artist - Else.flac"]);
    assert!(m.join("FLAC/Artist/Other").is_dir(), "an .m4p is still music: the album stays");
    assert_eq!(remove(&l, "Artist/Other/02. Artist - Old.m4p\n"), ["removed FLAC/Artist/Other/02. Artist - Old.m4p"]);
    assert!(!m.join("FLAC/Artist/Other").exists());
}

#[test]
fn a_loose_song_leaves_the_library_folder() {
    let (_dir, l) = music();
    let m = l.music().to_path_buf();
    std::fs::write(m.join("Miscellaneous/Loose.mp3"), "x").unwrap();
    assert_eq!(remove(&l, "Loose.mp3\n"), ["removed Miscellaneous/Loose.mp3"]);
    assert!(Path::new(&m.join("Miscellaneous")).is_dir());
}
