//! FLAC → Opus and serving audio: header gain, tags, cover, seeking, raw files.

mod common;

use common::opus_info;
use localbeat_server::opus::Opus;
use std::sync::Arc;

/// The Opus copy of a song, once converted.
async fn converted(s: &common::Server, title: &str) -> Vec<u8> {
    let r = s.call(&format!("stream?id={}&format=opus&maxBitRate=160", s.song_id(title))).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("audio/ogg"));
    r.body
}

#[tokio::test]
async fn opus_copy_is_clean() {
    let s = common::server("conv-clean");
    let opus = converted(&s, "Thunder Road").await;
    let info = opus_info(&opus);
    assert_eq!(info.output_gain, 0, "header gain must be 0 dB (the +99.6 dB bug)");
    assert_eq!(info.channels, 2);
    assert_eq!(info.get("TITLE"), ["Thunder Road"]);
    assert_eq!(info.get("ORIGINALDATE"), ["1975-08-25"]);
    assert_eq!(info.get("GENRE"), ["Rock", "Heartland Rock"]);
    assert_eq!(info.get("MUSICBRAINZ_ALBUMID"), ["aaaaaaaa-0000-4000-8000-000000000001"]);
    for c in &info.comments {
        let key = c.split('=').next().unwrap().to_uppercase();
        assert!(!key.starts_with("REPLAYGAIN_") && !key.starts_with("R128_"), "loudness tag left in: {key}");
    }
    assert_eq!(info.get("METADATA_BLOCK_PICTURE").len(), 1, "embedded cover copied");
    // About 160 kbps: 3 s of sine is tiny, so only check it isn't wildly off.
    assert!(opus.len() > 20_000 && opus.len() < 120_000, "{} bytes", opus.len());

    // The master FLAC is never touched.
    let master = common::fixtures().join("FLAC/Bruce Springsteen/Born to Run/01. Bruce Springsteen - Thunder Road.flac");
    let out = std::process::Command::new("metaflac").arg("--show-tag=REPLAYGAIN_TRACK_GAIN").arg(&master).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "REPLAYGAIN_TRACK_GAIN=-8.20 dB");
}

#[tokio::test]
async fn lowercase_tags_survive() {
    let s = common::server("conv-lower");
    let info = opus_info(&converted(&s, "Hunter").await);
    assert_eq!(info.output_gain, 0);
    assert_eq!(info.get("artist"), ["Björk", "Mark Bell"]);
    assert_eq!(info.get("title"), ["Hunter"]);
    assert!(info.get("METADATA_BLOCK_PICTURE").is_empty(), "no embedded cover to copy");
}

#[tokio::test]
async fn first_request_streams_then_seeks_from_the_cache() {
    let s = common::server("conv-seek");
    let id = s.song_id("Thunder Road");
    let first = s.call(&format!("stream?id={id}")).await;
    assert_eq!(first.status, 200);
    let song = s.state.catalogue.read().unwrap().songs[&id].clone();
    let cached = s.state.converter.path_for(&song);
    assert!(cached.exists(), "kept in the cache");
    assert_eq!(first.body, std::fs::read(&cached).unwrap(), "what was streamed is the finished file");

    // Now a finished file: length and ranges.
    let whole = s.call(&format!("stream?id={id}")).await;
    assert_eq!(whole.header("accept-ranges"), Some("bytes"));
    assert_eq!(whole.header("content-length"), Some(whole.body.len().to_string().as_str()));
    assert_eq!(whole.body, first.body);
    let sep = format!("/rest/stream?id={id}&{}", common::auth());
    let part = s.raw(&sep, &[("range", "bytes=1000-1999")]).await;
    assert_eq!(part.status, 206);
    assert_eq!(part.header("content-type"), Some("audio/ogg"));
    assert_eq!(part.body, whole.body[1000..2000]);
    let tail = s.raw(&sep, &[("range", "bytes=-500")]).await;
    assert_eq!(tail.status, 206);
    assert_eq!(tail.body, whole.body[whole.body.len() - 500..]);
}

#[tokio::test]
async fn simultaneous_requests_share_one_conversion() {
    let s = common::server("conv-shared");
    let song = s.state.catalogue.read().unwrap().songs[&s.song_id("Hello")].clone();
    let (Opus::Converting(a), Opus::Converting(b)) = (s.state.converter.get(&song), s.state.converter.get(&song)) else {
        panic!("expected two requests for an unconverted song to find it converting");
    };
    assert!(Arc::ptr_eq(&a, &b), "one job for both");
    let mut done = a.done.clone();
    done.wait_for(|d| d.is_some()).await.unwrap();
    assert_eq!(*done.borrow(), Some(true));
    assert!(matches!(s.state.converter.get(&song), Opus::Ready(_)));
}

#[tokio::test]
async fn raw_and_already_small_files() {
    let s = common::server("conv-raw");
    let root = common::fixtures();
    // download, or stream?format=raw: the FLAC itself.
    let flac = std::fs::read(root.join("FLAC/Loose Song.flac")).unwrap();
    let id = s.song_id("Loose Song");
    for q in [format!("download?id={id}"), format!("stream?id={id}&format=raw")] {
        let r = s.call(&q).await;
        assert_eq!(r.header("content-type"), Some("audio/flac"), "{q}");
        assert_eq!(r.body, flac, "{q}");
    }
    // AAC and MP3 are sent as they are, with seeking.
    let m4a = std::fs::read(root.join("Miscellaneous/The Kinks - Something Else/13 - The Kinks - Waterloo Sunset.m4a")).unwrap();
    let r = s.call(&format!("stream?id={}", s.song_id("Waterloo Sunset"))).await;
    assert_eq!(r.header("content-type"), Some("audio/mp4"));
    assert_eq!(r.body, m4a);
    let uri = format!("/rest/stream?id={}&{}", s.song_id("Some MP3"), common::auth());
    let r = s.raw(&uri, &[("range", "bytes=10-19")]).await;
    assert_eq!(r.status, 206);
    assert_eq!(r.header("content-type"), Some("audio/mpeg"));
    assert_eq!(r.body.len(), 10);

    let none = s.call("stream?id=nope").await.json();
    assert_eq!(none["error"]["code"], 70);
}

#[tokio::test]
async fn background_conversion_and_pruning() {
    let root = common::scratch("conv-bg-lib");
    common::make_fixtures(&root);
    let s = common::server_over(&root, "conv-bg");
    let cat = s.state.catalogue.read().unwrap().clone();
    s.state.converter.clone().convert_library(cat.clone()).await;
    // convert_library returns once every job has started; wait for them.
    let flacs: Vec<_> = cat.songs.values().filter(|x| x.suffix == "flac").collect();
    for _ in 0..200 {
        if flacs.iter().all(|x| s.state.converter.path_for(x).exists()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    for song in &flacs {
        assert!(matches!(s.state.converter.get(song), Opus::Ready(_)), "{} converted", song.title);
    }
    let opus_dir = s.state.config.cache.join("opus");
    assert_eq!(std::fs::read_dir(&opus_dir).unwrap().count(), flacs.len(), "only FLAC is converted");

    // A re-rip (changed file) and a deleted album: their old copies go.
    let joga = root.join("FLAC/Björk/Homogénic/01. Björk - Jóga.flac");
    let old_copy = s.state.converter.path_for(cat.songs.values().find(|x| x.title == "Jóga").unwrap());
    common::retag(&joga, "Jóga (re-ripped)");
    std::fs::remove_dir_all(root.join("FLAC/Various Artists")).unwrap();
    localbeat_server::rescan(&s.state).await;
    assert!(!old_copy.exists(), "stale copy of the re-ripped song removed");
    let cat = s.state.catalogue.read().unwrap().clone();
    assert!(cat.songs.values().all(|x| x.title != "Two-One"));
    let left = std::fs::read_dir(&opus_dir).unwrap().count();
    assert_eq!(left, flacs.len() - 4 - 1, "4 deleted, 1 re-ripped (its new copy is converting)");
}

/// Opus copies named before the stamp kept nanoseconds are renamed, not
/// converted again (the one-time rename in prune).
#[tokio::test]
async fn copies_with_the_old_name_are_renamed() {
    let root = common::scratch("conv-legacy-lib");
    common::make_fixtures(&root);
    let s = common::server_over(&root, "conv-legacy");
    let cat = s.state.catalogue.read().unwrap().clone();
    let song = cat.songs.values().find(|x| x.title == "Jóga").unwrap();
    let new = s.state.converter.path_for(song);
    let old = new.with_file_name(format!("{}-{}.opus", song.id, song.stamp.legacy_cache_key()));
    assert_ne!(old, new);
    std::fs::write(&old, b"an earlier conversion").unwrap();
    s.state.converter.prune(&cat);
    assert!(!old.exists(), "old name gone");
    assert_eq!(std::fs::read(&new).unwrap(), b"an earlier conversion", "the same copy, under the new name");
    assert!(matches!(s.state.converter.get(song), Opus::Ready(_)), "nothing to convert");
}
