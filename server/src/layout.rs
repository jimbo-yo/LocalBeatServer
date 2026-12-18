//! The library on disk (see GLOSSARY.md): the music folder, its two library
//! folders (FLAC, Miscellaneous) and Removed; which files are songs; song paths
//! and song ids. The one place these rules live: the scanner, retag, remove,
//! playlists and the server status all ask here. (host/localbeat-backup and
//! host/setup.sh name FLAC and Miscellaneous too: the Mac's own setup.)

use anyhow::{Result, bail};
use std::path::{Component, Path, PathBuf};

/// One of the music folder's two library folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LibraryFolder {
    /// The lossless master copies.
    Flac,
    /// Everything else, kept as it is.
    Miscellaneous,
}

impl LibraryFolder {
    /// FLAC first: where both hold a song path, the FLAC one wins.
    pub const ALL: [LibraryFolder; 2] = [LibraryFolder::Flac, LibraryFolder::Miscellaneous];

    /// The folder's name in the music folder.
    pub fn name(self) -> &'static str {
        match self {
            LibraryFolder::Flac => "FLAC",
            LibraryFolder::Miscellaneous => "Miscellaneous",
        }
    }
}

impl std::fmt::Display for LibraryFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Files the server serves and retag can edit.
const PLAYABLE: &[&str] = &["flac", "opus", "ogg", "oga", "m4a", "mp3"];
/// Songs that can't be played here (DRM, uncompressed) but are still music.
const UNPLAYABLE: &[&str] = &["m4p", "wav", "aif", "aiff"];

fn suffix(path: &Path) -> Option<String> {
    path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
}

/// A playable file (any case of extension).
pub fn is_playable(path: impl AsRef<Path>) -> bool {
    suffix(path.as_ref()).is_some_and(|s| PLAYABLE.contains(&s.as_str()))
}

/// A music file, playable or not: it can be removed, and a folder holding
/// one still holds music.
pub fn is_music(path: impl AsRef<Path>) -> bool {
    suffix(path.as_ref()).is_some_and(|s| PLAYABLE.contains(&s.as_str()) || UNPLAYABLE.contains(&s.as_str()))
}

/// A song path as a client may send it: relative, `/` between parts (no
/// `\\`), no empty, `.` or `..` parts, naming a music file.
pub fn valid_song_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && is_music(path)
}

/// The song id. A hash of the song path alone, except a Miscellaneous song
/// whose song path FLAC also holds: that one's hash includes its folder, so
/// the two don't collide and every other id stays as it always was
/// (docs/adr/0001-song-ids-stay-path-only.md).
pub fn song_id(folder: LibraryFolder, path: &str, flac_has_it_too: bool) -> String {
    if folder == LibraryFolder::Miscellaneous && flac_has_it_too {
        format!("s{}", crate::library::short_hash(&format!("{}/{path}", folder.name())))
    } else {
        format!("s{}", crate::library::short_hash(path))
    }
}

/// `base` + a song path (or a folder inside a library folder), split on `/`
/// so the result is right on every system.
pub fn join(base: &Path, song_path: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    p.extend(song_path.split('/'));
    p
}

/// Where the library lives on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    music: PathBuf,
    flac_dir: Option<PathBuf>,
    misc_dir: Option<PathBuf>,
}

impl Layout {
    pub fn new(music: impl Into<PathBuf>) -> Layout {
        Layout {
            music: music.into(),
            flac_dir: None,
            misc_dir: None,
        }
    }

    pub fn with_overrides(
        music: impl Into<PathBuf>,
        flac_dir: Option<PathBuf>,
        misc_dir: Option<PathBuf>,
    ) -> Layout {
        Layout {
            music: music.into(),
            flac_dir,
            misc_dir,
        }
    }

    /// From the old `libraries = [...]` setting: each must be `<music>/FLAC`
    /// or `<music>/Miscellaneous`, all in the same music folder.
    pub fn from_libraries(libraries: &[PathBuf]) -> Result<Layout> {
        let hint = "use music = \"/srv/music\" (the folder holding FLAC and Miscellaneous)";
        let mut music: Option<&Path> = None;
        for lib in libraries {
            let named = lib.file_name().and_then(|n| n.to_str());
            if !LibraryFolder::ALL.iter().any(|f| Some(f.name()) == named) {
                bail!("libraries: {} is not a FLAC or Miscellaneous folder; {hint}", lib.display());
            }
            let parent = lib.parent().unwrap_or(Path::new(""));
            match music {
                Some(m) if m != parent => bail!("libraries: not all in one folder; {hint}"),
                _ => music = Some(parent),
            }
        }
        match music {
            Some(m) => Ok(Layout::new(m)),
            None => bail!("no music folder; {hint}"),
        }
    }

    /// The music folder.
    pub fn music(&self) -> &Path {
        &self.music
    }

    pub fn folder(&self, folder: LibraryFolder) -> PathBuf {
        match folder {
            LibraryFolder::Flac => self
                .flac_dir
                .clone()
                .unwrap_or_else(|| self.music.join(folder.name())),
            LibraryFolder::Miscellaneous => self
                .misc_dir
                .clone()
                .unwrap_or_else(|| self.music.join(folder.name())),
        }
    }

    /// Where songs taken out of the library go (never scanned).
    pub fn removed(&self) -> PathBuf {
        self.music.join("Removed")
    }

    /// The song path of `file` inside `folder` (`/` between parts on every
    /// system); None if it isn't in there.
    pub fn song_path(&self, folder: LibraryFolder, file: &Path) -> Option<String> {
        let rel = file.strip_prefix(self.folder(folder)).ok()?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Option<_>>()?;
        (!parts.is_empty()).then(|| parts.join("/"))
    }

    /// The files at a song path, FLAC first: real files only, every folder on
    /// the way a real one inside the library folder (no symlinks followed).
    /// Empty for a path that isn't a valid song path.
    pub fn find(&self, song_path: &str) -> Vec<(LibraryFolder, PathBuf)> {
        if !valid_song_path(song_path) {
            return Vec::new();
        }
        let mut found = Vec::new();
        for folder in LibraryFolder::ALL {
            let root = self.folder(folder);
            let Ok(canon_root) = std::fs::canonicalize(&root) else { continue };
            let file = join(&root, song_path);
            let Ok(meta) = std::fs::symlink_metadata(&file) else { continue };
            if !meta.file_type().is_file() {
                continue;
            }
            let Ok(canon_file) = std::fs::canonicalize(&file) else { continue };
            if canon_file == join(&canon_root, song_path) {
                found.push((folder, file));
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_paths() {
        for good in [
            "Artist/Album/01. Artist - Title.flac",
            "Artist/Album/01. Song.MP3",
            "Loose.m4a",
            "Artist/Album/2.07. Artist - Title.oga",
            "Artist/Album/Old.m4p",
            "Artist/Album/Take.AIFF",
            "Artist/...Album/x.flac",
        ] {
            assert!(valid_song_path(good), "{good}");
        }
        for bad in [
            "",
            "/etc/passwd.flac",
            "../secret.flac",
            "Artist/../secret.flac",
            "Artist/./Song.flac",
            "./Song.flac",
            "Artist//Song.flac",
            "Artist/Album/",
            "Artist\\Album\\01.flac",
            "Artist/Album/cover.jpg",
            "Artist/Album/rip.log",
            "Artist/Album/flac",
        ] {
            assert!(!valid_song_path(bad), "{bad}");
        }
    }

    #[test]
    fn playable_and_music_files() {
        for f in ["a.flac", "a.FLAC", "a.opus", "a.ogg", "a.oga", "a.m4a", "a.mp3"] {
            assert!(is_playable(f) && is_music(f), "{f}");
        }
        for f in ["a.m4p", "a.wav", "a.aif", "a.AIFF"] {
            assert!(!is_playable(f) && is_music(f), "{f}");
        }
        for f in ["cover.jpg", "rip.log", "notes.pdf", "flac"] {
            assert!(!is_music(f), "{f}");
        }
    }

    #[test]
    fn ids_keep_their_old_value_unless_they_collide() {
        let p = "Artist/Album/01. Artist - Title.flac";
        let old = format!("s{}", crate::library::short_hash(p));
        assert_eq!(song_id(LibraryFolder::Flac, p, true), old);
        assert_eq!(song_id(LibraryFolder::Miscellaneous, p, false), old);
        assert_ne!(song_id(LibraryFolder::Miscellaneous, p, true), old);
    }

    #[test]
    fn old_libraries_setting() {
        let m = Layout::from_libraries(&["/srv/music/FLAC".into(), "/srv/music/Miscellaneous".into()]).unwrap();
        assert_eq!(m.music(), Path::new("/srv/music"));
        assert_eq!(Layout::from_libraries(&["/srv/music/FLAC".into()]).unwrap().music(), Path::new("/srv/music"));
        assert!(Layout::from_libraries(&[]).is_err());
        assert!(Layout::from_libraries(&["/srv/music".into()]).is_err());
        assert!(Layout::from_libraries(&["/a/FLAC".into(), "/b/Miscellaneous".into()]).is_err());
        assert!(Layout::from_libraries(&["/srv/music/FLAC".into(), "/srv/music/Other".into()]).is_err());
    }

    #[test]
    fn song_path_of_a_file() {
        let l = Layout::new("/srv/music");
        let f = Path::new("/srv/music/FLAC/Artist/Album/01. x.flac");
        assert_eq!(l.song_path(LibraryFolder::Flac, f).as_deref(), Some("Artist/Album/01. x.flac"));
        assert_eq!(l.song_path(LibraryFolder::Miscellaneous, f), None);
        assert_eq!(l.removed(), Path::new("/srv/music/Removed"));
    }

    #[test]
    fn find_follows_no_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let l = Layout::new(dir.path());
        let album = l.folder(LibraryFolder::Flac).join("Artist/Album");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::create_dir_all(l.folder(LibraryFolder::Miscellaneous).join("Artist/Album")).unwrap();
        std::fs::write(album.join("01. x.flac"), "x").unwrap();
        std::fs::write(l.folder(LibraryFolder::Miscellaneous).join("Artist/Album/01. x.flac"), "x").unwrap();
        let found: Vec<LibraryFolder> = l.find("Artist/Album/01. x.flac").into_iter().map(|f| f.0).collect();
        assert_eq!(found, [LibraryFolder::Flac, LibraryFolder::Miscellaneous]);
        assert!(l.find("Artist/Album/02. none.flac").is_empty());
        assert!(l.find("Artist/Album").is_empty());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("secret.flac"), "x").unwrap();
            std::os::unix::fs::symlink(outside.path(), l.folder(LibraryFolder::Flac).join("Escape")).unwrap();
            std::os::unix::fs::symlink(album.join("01. x.flac"), album.join("02. link.flac")).unwrap();
            assert!(l.find("Escape/secret.flac").is_empty());
            assert!(l.find("Artist/Album/02. link.flac").is_empty());
        }
    }
}
