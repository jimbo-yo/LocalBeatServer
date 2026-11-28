//! Scanning the fixture library: tags, grouping, covers, what's skipped.

mod common;

use localbeat_server::layout::{Layout, LibraryFolder};
use localbeat_server::library::{Catalogue, Cover, scan, short_hash};
use localbeat_server::tags::Change;
use std::path::Path;

fn catalogue() -> Catalogue {
    scan(&Layout::new(common::fixtures()), None)
}

fn album<'a>(cat: &'a Catalogue, name: &str) -> &'a localbeat_server::library::Album {
    let found: Vec<_> = cat.albums.values().filter(|a| a.name == name).collect();
    assert_eq!(found.len(), 1, "albums named {name:?}: {:?}", cat.albums.values().map(|a| &a.name).collect::<Vec<_>>());
    found[0]
}

fn titles(cat: &Catalogue, name: &str) -> Vec<String> {
    album(cat, name).songs.iter().map(|id| cat.songs[id].title.clone()).collect()
}

#[test]
fn every_playable_file_and_nothing_else() {
    let cat = catalogue();
    let mut files: Vec<&str> = cat.songs.values().map(|s| s.rel.as_str()).collect();
    files.sort();
    assert_eq!(
        files,
        [
            "Björk/Homogénic/01. Björk - Jóga.flac",
            "Björk/Homogénic/02. Björk & Mark Bell - Hunter.flac",
            "Bruce Springsteen/Born to Run/01. Bruce Springsteen - Thunder Road.flac",
            "Bruce Springsteen/Born to Run/02. Bruce Springsteen - Tenth Avenue Freeze‐Out.flac",
            "Loose Song.flac",
            "Oasis/(What’s the Story) Morning Glory/01. Oasis - Hello.flac",
            "Oasis/(What’s the Story) Morning Glory/02. Oasis - Roll With It.flac",
            "Somebody - Bad Year.mp3",
            "Somebody - Some MP3.mp3",
            "The Kinks - Something Else/13 - The Kinks - Waterloo Sunset.m4a",
            "Various Artists/Two Discs/1.01. Various - One-One.flac",
            "Various Artists/Two Discs/1.02. Various - One-Two.flac",
            "Various Artists/Two Discs/2.01. Various - Two-One.flac",
            "Various Artists/Two Discs/2.07. Various - Two-Seven.flac",
        ],
        "no .m4p, no PDF, and the AAC copy of Born to Run gives way to the FLAC"
    );
}

#[test]
fn picard_style_tags() {
    let cat = catalogue();
    let a = album(&cat, "Born to Run");
    assert_eq!(a.artist, "Bruce Springsteen");
    assert_eq!(a.year, 2014, "DATE is the CD's release");
    assert_eq!(a.original_date, Some((1975, 8, 25)));
    assert_eq!(a.genres, ["Rock", "Heartland Rock"]);
    assert_eq!(a.musicbrainz_id, "aaaaaaaa-0000-4000-8000-000000000001");
    assert!(matches!(&a.cover, Some(Cover::Embedded(_))), "embedded cover preferred: {:?}", a.cover);
    assert_eq!(titles(&cat, "Born to Run"), ["Thunder Road", "Tenth Avenue Freeze‐Out"]);
    let s = &cat.songs[&a.songs[0]];
    assert_eq!((s.track, s.disc, s.suffix.as_str()), (1, 1, "flac"));
    assert_eq!(s.musicbrainz_recording_id, "bbbbbbbb-0000-4000-8000-000000000001");
    assert!(s.duration_secs == 3, "duration {}", s.duration_secs);
}

#[test]
fn lowercase_tags_and_non_ascii() {
    let cat = catalogue();
    let a = album(&cat, "Homogénic");
    assert_eq!(a.artist, "Björk");
    assert_eq!(a.original_date, Some((1997, 0, 0)), "ORIGINALYEAR counts as the original date");
    assert_eq!(a.genres, ["Electronic"]);
    assert!(matches!(&a.cover, Some(Cover::File(p)) if p.ends_with("cover.jpg")), "{:?}", a.cover);
    assert_eq!(titles(&cat, "Homogénic"), ["Jóga", "Hunter"]);
    let hunter = cat.songs.values().find(|s| s.title == "Hunter").unwrap();
    assert_eq!(hunter.artist, "Björk, Mark Bell", "one ARTIST value per artist");
}

#[test]
fn multi_disc_order() {
    let cat = catalogue();
    assert_eq!(titles(&cat, "Two Discs"), ["One-One", "One-Two", "Two-One", "Two-Seven"]);
    let a = album(&cat, "Two Discs");
    assert_eq!(a.artist, "Various Artists");
    let last = &cat.songs[a.songs.last().unwrap()];
    assert_eq!((last.disc, last.track), (2, 7), "TRACKNUMBER \"7/12\"");
    assert_eq!(a.cover.as_ref().map(|_| ()), None);
}

#[test]
fn quotes_and_case_fold_into_one_album() {
    let cat = catalogue();
    let oasis: Vec<_> = cat.albums.values().filter(|a| a.name.contains("Morning Glory")).collect();
    assert_eq!(oasis.len(), 1, "curly/straight quotes and case are one album");
    assert_eq!(oasis[0].songs.len(), 2);
}

#[test]
fn loose_files_and_miscellaneous() {
    let cat = catalogue();
    let loose = album(&cat, "Loose Song");
    assert_eq!(loose.songs.len(), 1);
    let kinks = album(&cat, "Something Else");
    let s = &cat.songs[&kinks.songs[0]];
    assert_eq!((s.suffix.as_str(), s.track, s.year, s.artist.as_str()), ("m4a", 13, 1967, "The Kinks"));
    assert!((100..=160).contains(&s.bitrate_kbps), "AAC bitrate {}", s.bitrate_kbps);
    assert!(kinks.cover.is_none());
}

#[test]
fn ids_are_stable_across_scans() {
    let a = catalogue();
    let b = catalogue();
    let mut ids_a: Vec<_> = a.songs.keys().collect();
    let mut ids_b: Vec<_> = b.songs.keys().collect();
    ids_a.sort();
    ids_b.sort();
    assert_eq!(ids_a, ids_b);
    let mut al_a: Vec<_> = a.albums.keys().collect();
    let mut al_b: Vec<_> = b.albums.keys().collect();
    al_a.sort();
    al_b.sort();
    assert_eq!(al_a, al_b);
}

#[test]
fn rescan_reuses_unchanged_and_sees_new_files() {
    let root = common::scratch("rescan-lib");
    common::make_fixtures(&root);
    let libs = Layout::new(&root);
    let first = scan(&libs, None);
    // A new album arrives; one song is re-ripped (new content, new size).
    let new_dir = root.join("FLAC/New Artist/New Album");
    std::fs::create_dir_all(&new_dir).unwrap();
    let src = root.join("FLAC/Loose Song.flac");
    std::fs::copy(&src, new_dir.join("01. New Artist - New.flac")).unwrap();
    let joga = root.join("FLAC/Björk/Homogénic/01. Björk - Jóga.flac");
    common::retag(&joga, "Jóga (re-ripped)");
    let second = scan(&libs, Some(&first));
    assert_eq!(second.songs.len(), first.songs.len() + 1);
    let old = first.songs.values().find(|s| s.title == "Jóga").unwrap();
    let new = second.songs.values().find(|s| s.path == joga).unwrap();
    assert_eq!(old.id, new.id, "same file, same ID");
    assert_eq!(new.title, "Jóga (re-ripped)", "re-read after the change");
    let hunter = |c: &Catalogue| c.songs.values().find(|s| s.title == "Hunter").unwrap().clone();
    assert_eq!(hunter(&first).modified, hunter(&second).modified, "unchanged songs reused");
    assert!(second.songs.values().any(|s| s.path == Path::new(&new_dir).join("01. New Artist - New.flac")));
}

#[test]
fn damaged_tags_are_read_as_far_as_possible() {
    let cat = catalogue();
    let s = cat.songs.values().find(|s| s.rel == "Somebody - Bad Year.mp3").expect("the file is served");
    assert_eq!((s.title.as_str(), s.artist.as_str(), s.year), ("Bad Year", "Somebody", 0));
    assert_eq!(s.duration_secs, 2);
}

/// The same song path in FLAC and Miscellaneous: two songs, not one hiding
/// the other. The FLAC keeps the plain id; so does the Miscellaneous one until
/// FLAC gets the same path (docs/adr/0001-song-ids-stay-path-only.md).
#[test]
fn same_song_path_in_both_library_folders() {
    let root = common::scratch("collision-lib");
    let path = "Artist/Album/01. Artist - Same.flac";
    let song = common::fixtures().join("FLAC/Loose Song.flac");
    let misc = root.join("Miscellaneous/Artist/Album");
    std::fs::create_dir_all(&misc).unwrap();
    std::fs::copy(&song, misc.join("01. Artist - Same.flac")).unwrap();
    let layout = Layout::new(&root);
    let plain = format!("s{}", short_hash(path));

    let first = scan(&layout, None);
    assert_eq!(first.songs.len(), 1);
    assert_eq!(first.songs[&plain].folder, LibraryFolder::Miscellaneous, "alone, it keeps the plain id");

    let flac = root.join("FLAC/Artist/Album");
    std::fs::create_dir_all(&flac).unwrap();
    std::fs::copy(&song, flac.join("01. Artist - Same.flac")).unwrap();
    let second = scan(&layout, Some(&first));
    let both: Vec<_> = second.songs.values().filter(|s| s.rel == path).collect();
    assert_eq!(both.len(), 2, "both copies are songs");
    assert_eq!(second.songs[&plain].folder, LibraryFolder::Flac, "the FLAC has the plain id");
    let other = both.iter().find(|s| s.folder == LibraryFolder::Miscellaneous).unwrap();
    assert_ne!(other.id, plain);
    assert_eq!(other.id, localbeat_server::layout::song_id(LibraryFolder::Miscellaneous, path, true));
}

/// Two retags in the same second that keep the size (genres from Studio, then
/// moods): each changes the stamp, so the song is reread and its Opus copy
/// gets a new name; "Recently added" stays.
#[test]
fn retags_in_the_same_second_are_seen() {
    let root = common::scratch("stamp-lib");
    let dir = root.join("FLAC/Artist/Album");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("01. Artist - Song.flac");
    std::fs::copy(common::fixtures().join("FLAC/Loose Song.flac"), &path).unwrap();
    let layout = Layout::new(&root);
    let song = |c: &Catalogue| c.songs.values().next().unwrap().clone();
    let first = scan(&layout, None);
    localbeat_server::tags::write(&path, &Change { genres: Some(&["Rock".to_string()]), ..Default::default() }).unwrap();
    let second = scan(&layout, Some(&first));
    localbeat_server::tags::write(&path, &Change { genres: Some(&["Jazz".to_string()]), ..Default::default() }).unwrap();
    let third = scan(&layout, Some(&second));
    let (a, b, c) = (song(&first), song(&second), song(&third));
    assert_eq!(b.size, c.size, "same size: only the stamp's times tell them apart");
    assert_eq!(c.genres, ["Jazz"], "reread after the second retag");
    assert!(second.differs_from(&first) && third.differs_from(&second));
    assert!(!third.differs_from(&scan(&layout, Some(&third))), "nothing moved: no change");
    assert_ne!(b.stamp.cache_key(), c.stamp.cache_key(), "a new Opus copy name");
    assert_eq!((a.modified, b.modified), (c.modified, c.modified), "\"Recently added\" kept");
}
