//! LocalBeat tags (genres, moods, the AI-enriched marker, the front cover)
//! written and read back through crate::tags, in each playable format.

mod common;

use localbeat_server::stamp::Stamp;
use localbeat_server::tags::{self, Change, Tags};
use lofty::picture::{MimeType, PictureType};
use lofty::prelude::*;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One song in each format, from the fixtures; the FLAC (and the Opus and Ogg
/// made from it) carry a tag the server doesn't know, ACCURATERIP.
fn songs(root: &Path) -> Vec<PathBuf> {
    std::fs::create_dir_all(root).unwrap();
    let fx = common::fixtures();
    let flac = root.join("song.flac");
    std::fs::copy(fx.join("FLAC/Loose Song.flac"), &flac).unwrap();
    assert!(Command::new("metaflac").arg("--set-tag=ACCURATERIP=1").arg(&flac).status().unwrap().success());
    let opus = root.join("song.opus");
    assert!(Command::new("opusenc").arg("--quiet").arg(&flac).arg(&opus).status().unwrap().success());
    let ogg = root.join("song.ogg");
    let made = Command::new("ffmpeg").args(["-loglevel", "error", "-y", "-i"]).arg(&flac).args(["-map", "0:a", "-c:a", "libvorbis"]).arg(&ogg).status().unwrap();
    assert!(made.success(), "ffmpeg with libvorbis");
    let mp3 = root.join("song.mp3");
    std::fs::copy(fx.join("Miscellaneous/Somebody - Some MP3.mp3"), &mp3).unwrap();
    let m4a_src = walkdir::WalkDir::new(fx.join("Miscellaneous")).into_iter().flatten()
        .find(|e| e.path().extension().is_some_and(|x| x == "m4a")).unwrap();
    let m4a = root.join("song.m4a");
    std::fs::copy(m4a_src.path(), &m4a).unwrap();
    vec![flac, opus, ogg, mp3, m4a]
}

fn title(p: &Path) -> String {
    let (f, _) = tags::open(p).unwrap();
    f.primary_tag().or_else(|| f.first_tag()).and_then(|t| t.get_string(ItemKey::TrackTitle)).unwrap_or_default().to_string()
}

fn front_cover(p: &Path) -> Option<Vec<u8>> {
    let (f, _) = tags::open(p).unwrap();
    let t = f.primary_tag().or_else(|| f.first_tag())?;
    t.pictures().iter().find(|pic| pic.pic_type() == PictureType::CoverFront || f.file_type() == lofty::file::FileType::Mp4).map(|pic| pic.data().to_vec())
}

fn stamp(p: &Path) -> Stamp {
    Stamp::of(&std::fs::metadata(p).unwrap())
}

#[test]
fn round_trip_in_every_format() {
    let root = common::scratch("tags-round-trip");
    let cover = std::fs::read(walkdir::WalkDir::new(common::fixtures()).into_iter().flatten()
        .find(|e| e.file_name() == "cover.jpg").unwrap().path()).unwrap();
    for p in songs(&root) {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let before = (title(&p), stamp(&p));
        assert!(!before.0.is_empty(), "{name}: has a title");

        // Written as given, read back by the one rule: split, trimmed, no repeats.
        let genres = vec!["Rock; Pop".to_string(), "Jazz".into(), " rock".into(), "Christmas".into()];
        let moods = vec!["Calm".to_string(), "Nostalgic".into()];
        let occasions = vec!["Dinner Party; Studying".to_string(), " dinner party ".into()];
        let change = Change {
            genres: Some(&genres),
            moods: Some(&moods),
            energy: Some(Some("Low")),
            tempo: Some(Some("Slow")),
            vocal: Some(Some("Vocal")),
            familiarity: Some(Some("Deep cut")),
            occasions: Some(&occasions),
            song_year: Some(Some(1971)),
            ai_enriched: Some(Some("v2")),
            cover: Some((&cover, &MimeType::Jpeg)),
        };
        tags::write(&p, &change).unwrap();
        let (_, got) = tags::open(&p).unwrap();
        let want = Tags {
            genres: vec!["Rock".into(), "Pop".into(), "Jazz".into(), "Christmas".into()],
            moods: vec!["Calm".into(), "Nostalgic".into()],
            energy: Some("Low".into()),
            tempo: Some("Slow".into()),
            vocal: Some("Vocal".into()),
            familiarity: Some("Deep cut".into()),
            occasions: vec!["Dinner Party".into(), "Studying".into()],
            song_year: Some(1971),
            ai_enriched: Some("v2".into()),
        };
        assert_eq!(got, want, "{name}");
        assert_eq!(front_cover(&p).as_deref(), Some(cover.as_slice()), "{name}: cover");
        assert_eq!(title(&p), before.0, "{name}: title kept");
        if !name.ends_with(".mp3") && !name.ends_with(".m4a") {
            assert!(std::fs::read(&p).unwrap().windows(11).any(|w| w.eq_ignore_ascii_case(b"ACCURATERIP")), "{name}: unknown tag kept");
        }
        let after = stamp(&p);
        assert_ne!(after, before.1, "{name}: stamp changed");
        assert_eq!(after.modified_secs(), before.1.modified_secs(), "{name}: modified second kept");

        // Nothing asked: nothing changes.
        tags::write(&p, &Change::default()).unwrap();
        assert_eq!(tags::open(&p).unwrap().1, want, "{name}: untouched");

        // Removed.
        tags::write(
            &p,
            &Change {
                genres: Some(&[]),
                moods: Some(&[]),
                energy: Some(None),
                tempo: Some(None),
                vocal: Some(None),
                familiarity: Some(None),
                occasions: Some(&[]),
                song_year: Some(None),
                ai_enriched: Some(None),
                cover: None,
            },
        )
        .unwrap();
        assert_eq!(tags::open(&p).unwrap().1, Tags::default(), "{name}: removed");
        assert_eq!(front_cover(&p).as_deref(), Some(cover.as_slice()), "{name}: cover left alone");
    }
}
