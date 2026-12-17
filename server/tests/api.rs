//! The OpenSubsonic calls LocalBeat makes: auth, lists, search, covers.

mod common;

use common::{PASSWORD, USER, encode};
use serde_json::Value;

const ERR_MISSING: u64 = 10;
const ERR_AUTH: u64 = 40;
const ERR_NOT_FOUND: u64 = 70;

fn error_code(v: &Value) -> Option<u64> {
    (v["status"] == "failed").then(|| v["error"]["code"].as_u64().unwrap())
}

#[tokio::test]
async fn auth() {
    let s = common::server("api-auth");
    let ping = |q: String| {
        let s = &s;
        async move { s.raw(&format!("/rest/ping?{q}&v=1.16.1&c=t&f=json"), &[]).await.json() }
    };
    let ok = s.call("ping").await.json();
    assert_eq!(ok["status"], "ok");
    assert_eq!(ok["openSubsonic"], true);
    assert_eq!(ok["type"], "localbeat");

    // The .view suffix older clients use.
    assert_eq!(s.raw(&format!("/rest/ping.view?{}", common::auth()), &[]).await.json()["status"], "ok");

    let pw = encode(PASSWORD);
    assert_eq!(ping(format!("u={USER}&p={pw}")).await["status"], "ok", "plain password");
    let hexpw = hex::encode(PASSWORD.as_bytes());
    assert_eq!(ping(format!("u={USER}&p=enc:{hexpw}")).await["status"], "ok", "enc: password");

    assert_eq!(error_code(&ping(format!("u={USER}&p=wrong")).await), Some(ERR_AUTH));
    assert_eq!(error_code(&ping(format!("u=nobody&p={pw}")).await), Some(ERR_AUTH));
    assert_eq!(error_code(&ping(format!("u={USER}&t=00112233445566778899aabbccddeeff&s=abc")).await), Some(ERR_AUTH));
    assert_eq!(error_code(&ping(format!("p={pw}")).await), Some(ERR_MISSING));
    assert_eq!(error_code(&ping(format!("u={USER}")).await), Some(ERR_MISSING));

    // Nothing is served without a login, covers and audio included.
    let id = s.song_id("Thunder Road");
    for method in ["getCoverArt", "stream", "download", "getAlbumList2"] {
        let r = s.raw(&format!("/rest/{method}?id={id}&u={USER}&p=wrong&f=json"), &[]).await;
        assert_eq!(error_code(&r.json()), Some(ERR_AUTH), "{method}");
    }
}

#[tokio::test]
async fn album_lists() {
    let s = common::server("api-lists");
    let r = s.call("getAlbumList2?type=alphabeticalByName&size=500").await.json();
    let names: Vec<&str> = r["albumList2"]["album"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["Bad Year", "Born to Run", "Homogénic", "Loose Song", "Some MP3", "Something Else", "Two Discs", "(What’s the Story) Morning Glory?"],
        "sorted ignoring a leading quote/bracket"
    );
    // Paging, as LocalBeat fetches it.
    let page = s.call("getAlbumList2?type=alphabeticalByName&size=3&offset=3").await.json();
    let paged: Vec<&str> = page["albumList2"]["album"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(paged, names[3..6]);
    let past = s.call("getAlbumList2?type=alphabeticalByName&size=3&offset=100").await.json();
    assert_eq!(past["albumList2"]["album"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn album_and_song() {
    let s = common::server("api-album");
    let id = s.album_id("Born to Run");
    let r = s.call(&format!("getAlbum?id={id}")).await.json();
    let a = &r["album"];
    assert_eq!(a["artist"], "Bruce Springsteen");
    assert_eq!(a["year"], 1975, "the original year");
    assert_eq!(a["originalReleaseDate"], serde_json::json!({ "year": 1975, "month": 8, "day": 25 }));
    assert_eq!(a["genres"], serde_json::json!([{ "name": "Rock" }, { "name": "Heartland Rock" }]));
    assert_eq!(a["coverArt"], id);
    assert_eq!(a["songCount"], 2);
    let songs = a["song"].as_array().unwrap();
    assert_eq!(songs.len(), 2);
    let t = &songs[0];
    assert_eq!(t["title"], "Thunder Road");
    assert_eq!(t["track"], 1);
    assert_eq!(t["discNumber"], 1);
    assert_eq!(t["year"], 2014);
    assert_eq!(t["suffix"], "flac");
    assert_eq!(t["transcodedSuffix"], "opus");
    assert_eq!(t["path"], "Bruce Springsteen/Born to Run/01. Bruce Springsteen - Thunder Road.flac");
    assert_eq!(t["albumId"], id);
    assert_eq!(t["duration"], 3);
    assert_eq!(t["musicBrainzId"], "bbbbbbbb-0000-4000-8000-000000000001", "the recording ID");

    let song = s.call(&format!("getSong?id={}", t["id"].as_str().unwrap())).await.json();
    assert_eq!(song["song"], *t);

    // Already small: served as they are, no transcoded* fields.
    let kinks = s.call(&format!("getSong?id={}", s.song_id("Waterloo Sunset"))).await.json();
    assert_eq!(kinks["song"]["suffix"], "m4a");
    assert_eq!(kinks["song"]["contentType"], "audio/mp4");
    assert!(kinks["song"].get("transcodedSuffix").is_none());

    assert_eq!(error_code(&s.call("getAlbum?id=nope").await.json()), Some(ERR_NOT_FOUND));
    assert_eq!(error_code(&s.call("getSong?id=nope").await.json()), Some(ERR_NOT_FOUND));
    assert_eq!(s.call("getSomethingElse").await.json()["status"], "failed");
}

#[tokio::test]
async fn search() {
    let s = common::server("api-search");
    // LocalBeat fetches the whole song list with an empty query, in pages.
    let mut all = Vec::new();
    for page in 0.. {
        let r = s.call(&format!("search3?query=&songCount=5&songOffset={}&albumCount=0&artistCount=0", page * 5)).await.json();
        let songs = r["searchResult3"]["song"].as_array().unwrap().clone();
        if songs.is_empty() {
            break;
        }
        all.extend(songs);
    }
    assert_eq!(all.len(), 14);
    let mut ids: Vec<&str> = all.iter().map(|s| s["id"].as_str().unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 14, "pages don't overlap");
    // Quoted empty query ("") is the same.
    let quoted = s.call("search3?query=%22%22&songCount=100").await.json();
    assert_eq!(quoted["searchResult3"]["song"].as_array().unwrap().len(), 14);

    // Folded: straight quote and lower case find the curly-quoted album.
    let r = s.call(&format!("search3?query={}", encode("what's the story"))).await.json();
    assert_eq!(r["searchResult3"]["album"].as_array().unwrap().len(), 1);
    assert_eq!(r["searchResult3"]["song"].as_array().unwrap().len(), 2);
    let r = s.call(&format!("search3?query={}", encode("BJÖRK"))).await.json();
    assert_eq!(r["searchResult3"]["song"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn covers() {
    let s = common::server("api-covers");
    let root = common::fixtures();
    // Embedded (Born to Run) and cover.jpg only (Homogénic); a song's ID gives its album's cover.
    for (album, song, file) in [
        ("Born to Run", "Thunder Road", "FLAC/Bruce Springsteen/Born to Run/cover.jpg"),
        ("Homogénic", "Jóga", "FLAC/Björk/Homogénic/cover.jpg"),
    ] {
        let want = std::fs::read(root.join(file)).unwrap();
        for id in [s.album_id(album), s.song_id(song)] {
            let r = s.call(&format!("getCoverArt?id={id}&size=600")).await;
            assert_eq!(r.header("content-type"), Some("image/jpeg"), "{album}");
            assert_eq!(r.body, want, "{album} via {id}");
        }
    }
    let none = s.call(&format!("getCoverArt?id={}", s.album_id("Two Discs"))).await.json();
    assert_eq!(error_code(&none), Some(ERR_NOT_FOUND));
}

/// LocalBeat Studio pushes an album, then asks for a scan: it shows up without
/// waiting for the periodic rescan, and getScanStatus says when it's done.
#[tokio::test]
async fn start_scan_finds_a_pushed_album() {
    let root = common::scratch("api-scan-root");
    let copied = std::process::Command::new("cp").arg("-a").arg(common::fixtures().join("FLAC")).arg(&root).status().unwrap();
    assert!(copied.success());
    std::fs::create_dir_all(root.join("Miscellaneous")).unwrap();
    // The album isn't there yet when the server starts.
    let album = root.join("FLAC/Bruce Springsteen");
    let parked = common::scratch("api-scan-parked").join("Bruce Springsteen");
    std::fs::rename(&album, &parked).unwrap();
    let s = common::server_over(&root, "api-scan");
    let found = |s: &common::Server| s.state.catalogue.read().unwrap().songs.values().any(|x| x.title == "Thunder Road");
    assert!(!found(&s));

    // "Pushed": it arrives, and Studio asks for a scan.
    std::fs::rename(&parked, &album).unwrap();
    let r = s.call("startScan").await.json();
    assert_eq!(r["status"], "ok");
    assert_eq!(r["scanStatus"]["scanning"], true);

    let mut status = Value::Null;
    for _ in 0..200 {
        status = s.call("getScanStatus").await.json()["scanStatus"].clone();
        if status["scanning"] == false && status["lastScan"].is_string() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status["scanning"], false, "scan finished: {status}");
    assert!(found(&s), "the pushed album is in the catalogue");
    assert!(status["count"].as_u64().unwrap() > 0);
}

/// Two scans asked for at once: one runs, the other follows it (none lost, none overlapping).
#[tokio::test]
async fn scans_dont_overlap() {
    let s = common::server("api-scan-twice");
    let a = { let st = s.state.clone(); tokio::spawn(async move { localbeat_server::rescan(&st).await }) };
    let b = { let st = s.state.clone(); tokio::spawn(async move { localbeat_server::rescan(&st).await }) };
    a.await.unwrap();
    b.await.unwrap();
    for _ in 0..200 {
        if !s.state.is_scanning() { break; }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!s.state.is_scanning());
    assert!(s.state.last_scan().is_some());
}

/// LocalBeat Studio's "Server status" window: the library folders (and the
/// removed songs) with their sizes, the disks they're on, the conversion,
/// and fastfetch's text or why there's none. Declared as an extension.
#[tokio::test]
async fn server_status() {
    let root = common::scratch("api-status-root");
    let copied = std::process::Command::new("cp").arg("-a").arg(common::fixtures().join("FLAC")).arg(&root).status().unwrap();
    assert!(copied.success());
    std::fs::create_dir_all(root.join("Miscellaneous")).unwrap();
    std::fs::create_dir_all(root.join("Removed/2026-11-19T10-00-00/FLAC")).unwrap();
    std::fs::write(root.join("Removed/2026-11-19T10-00-00/FLAC/x.flac"), [0u8; 1000]).unwrap();
    let s = common::server_over(&root, "api-status");

    let ext = s.call("getOpenSubsonicExtensions").await.json();
    assert!(ext["openSubsonicExtensions"].as_array().unwrap().iter().any(|e| e["name"] == "localbeatServerStatus"));

    let v = s.call("getServerStatus").await.json();
    assert_eq!(v["status"], "ok", "{v}");
    let st = &v["serverStatus"];
    assert!(st["songs"].as_u64().unwrap() > 0 && st["albums"].as_u64().unwrap() > 0);
    let folder = |name: &str| st["folders"].as_array().unwrap().iter().find(|f| f["name"] == name).cloned().unwrap_or_else(|| panic!("no {name}: {st}"));
    assert_eq!(folder("FLAC")["kind"], "library");
    assert!(folder("FLAC")["bytes"].as_u64().unwrap() > 0 && folder("FLAC")["files"].as_u64().unwrap() > 0);
    assert_eq!(folder("Miscellaneous")["files"], 0);
    assert_eq!(folder("Removed")["kind"], "removed");
    assert_eq!(folder("Removed")["bytes"], 1000);
    assert_eq!(folder("Opus copies")["kind"], "cache");

    let disks = st["disks"].as_array().unwrap();
    assert!(!disks.is_empty());
    for d in disks {
        let (total, used, avail) = (d["total"].as_u64().unwrap(), d["used"].as_u64().unwrap(), d["available"].as_u64().unwrap());
        assert!(total > 0 && used <= total && avail <= total, "{d}");
    }
    let held: Vec<&str> = disks.iter().flat_map(|d| d["holds"].as_array().unwrap()).filter_map(|h| h.as_str()).collect();
    for name in ["FLAC", "Miscellaneous", "Removed", "Opus copies", "System"] {
        assert!(held.contains(&name), "{name} on a disk: {held:?}");
    }

    // No background conversion in tests: none made yet.
    assert_eq!(st["opus"]["made"], 0);
    assert!(st["opus"]["needed"].as_u64().unwrap() > 0);
    assert!(st["fastfetch"].is_string() || st["fastfetchError"].is_string(), "{st}");
    assert_eq!(st["scanning"], false);
    assert!(st["version"].is_string() && st["uptimeSecs"].is_u64());
}

/// In-place AI retagging: updates GENRE, MOOD and LOCALBEAT_AI_ENRICHED on
/// FLAC/MP3/M4A while preserving `mtime`, detected by `startScan`, served as
/// `genres`, `moods` and `aiEnriched` over OpenSubsonic.
#[tokio::test]
async fn lyrics_written_by_retag_are_served() {
    let root = common::scratch("api-lyrics-root");
    let copied = std::process::Command::new("cp").arg("-a").arg(common::fixtures().join("FLAC")).arg(&root).status().unwrap();
    assert!(copied.success());
    let s = common::server_over(&root, "api-lyrics");

    let ext = s.call("getOpenSubsonicExtensions").await.json();
    assert!(ext["openSubsonicExtensions"].as_array().unwrap().iter().any(|e| e["name"] == "songLyrics"));

    let album = s.call(&format!("getAlbum?id={}", s.album_id("Born to Run"))).await.json()["album"].clone();
    let song = &album["song"][0];
    let (id, rel) = (song["id"].as_str().unwrap().to_string(), song["path"].as_str().unwrap().to_string());
    let none = s.call(&format!("getLyricsBySongId?id={id}")).await.json();
    assert_eq!(none["lyricsList"]["structuredLyrics"], serde_json::json!([]));

    let line = serde_json::json!({"paths": [rel], "lyrics": "[00:01.00]In the day\n[00:03.50]we sweat it out", "lyrics_ours_md5": null});
    let mut out = Vec::new();
    localbeat_server::retag::process_stream(&localbeat_server::layout::Layout::new(&root), format!("{line}\n").as_bytes(), &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().starts_with("updated FLAC/"));
    localbeat_server::rescan_with(&s.state, false).await;

    let got = s.call(&format!("getLyricsBySongId?id={id}")).await.json();
    let set = &got["lyricsList"]["structuredLyrics"][0];
    assert_eq!(set["synced"], true);
    assert_eq!(set["line"][1], serde_json::json!({"start": 3500, "value": "we sweat it out"}));
    let missing = s.call("getLyricsBySongId?id=nope").await.json();
    assert_eq!(missing["status"], "failed");
}

#[tokio::test]
async fn retag_preserves_mtime_and_serves_moods_and_ai_enriched() {
    let root = common::scratch("api-retag-root");
    for sub in ["FLAC", "Miscellaneous"] {
        let copied = std::process::Command::new("cp").arg("-a").arg(common::fixtures().join(sub)).arg(&root).status().unwrap();
        assert!(copied.success());
    }
    let s = common::server_over(&root, "api-retag");

    let ext = s.call("getOpenSubsonicExtensions").await.json();
    assert!(ext["openSubsonicExtensions"].as_array().unwrap().iter().any(|e| e["name"] == "localbeatAiTags"));

    let id = s.album_id("Born to Run");
    let before = s.call(&format!("getAlbum?id={id}")).await.json()["album"].clone();
    assert_eq!(before["moods"], serde_json::json!([]));
    assert!(before.get("aiEnriched").is_none());

    let tracks: Vec<String> = before["song"].as_array().unwrap().iter().map(|t| t["path"].as_str().unwrap().to_string()).collect();
    let orig_mtimes: Vec<_> = tracks.iter().map(|rel| std::fs::metadata(root.join("FLAC").join(rel)).unwrap().modified().unwrap()).collect();

    // Also test MP3 + M4A from Miscellaneous.
    let mp3_rel = s.call(&format!("getSong?id={}", s.song_id("Some MP3"))).await.json()["song"]["path"].as_str().unwrap().to_string();
    let m4a_rel = s.call(&format!("getSong?id={}", s.song_id("Waterloo Sunset"))).await.json()["song"]["path"].as_str().unwrap().to_string();

    let payload = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({"paths": tracks, "genres": ["Rock", "Heartland Rock"], "moods": ["Driving", "Epic"], "ai_enriched": "v1"}),
        serde_json::json!({"path": mp3_rel, "genres": ["Pop", "Synth-Pop"], "moods": ["Upbeat"], "ai_enriched": "v1"}),
        serde_json::json!({"path": m4a_rel, "genres": ["Rock", "Classic Rock"], "moods": ["Nostalgic", "Chill"], "ai_enriched": "v1"}),
    );
    let mut out = Vec::new();
    localbeat_server::retag::process_stream(&localbeat_server::layout::Layout::new(&root), payload.as_bytes(), &mut out).unwrap();
    let out_str = String::from_utf8(out).unwrap();
    assert!(out_str.contains("updated FLAC/Bruce Springsteen/Born to Run/01."), "{out_str}");
    assert!(out_str.contains("updated Miscellaneous/"), "{out_str}");

    // The modified second (and so "Recently added") is kept; the time itself
    // moves, so the stamp changes even without ctime.
    let secs = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    for (rel, orig) in tracks.iter().zip(&orig_mtimes) {
        let now = std::fs::metadata(root.join("FLAC").join(rel)).unwrap().modified().unwrap();
        assert_eq!(secs(now), secs(*orig), "modified second kept for {rel}");
        assert_ne!(now, *orig, "modified time moved for {rel}");
    }

    // Rescan picks up the new tags.
    localbeat_server::rescan_with(&s.state, false).await;
    let after = s.call(&format!("getAlbum?id={id}")).await.json()["album"].clone();
    assert_eq!(after["created"], before["created"], "album created timestamp unchanged");
    assert_eq!(after["genres"], serde_json::json!([{ "name": "Rock" }, { "name": "Heartland Rock" }]));
    assert_eq!(after["moods"], serde_json::json!(["Driving", "Epic"]));
    assert_eq!(after["aiEnriched"], "v1");

    let mp3_song = s.call(&format!("getSong?id={}", s.song_id("Some MP3"))).await.json()["song"].clone();
    assert_eq!(mp3_song["genres"], serde_json::json!([{ "name": "Pop" }, { "name": "Synth-Pop" }]));
    assert_eq!(mp3_song["moods"], serde_json::json!(["Upbeat"]));
    assert_eq!(mp3_song["aiEnriched"], "v1");

    let m4a_song = s.call(&format!("getSong?id={}", s.song_id("Waterloo Sunset"))).await.json()["song"].clone();
    assert_eq!(m4a_song["genres"], serde_json::json!([{ "name": "Rock" }, { "name": "Classic Rock" }]));
    assert_eq!(m4a_song["moods"], serde_json::json!(["Nostalgic", "Chill"]));
    assert_eq!(m4a_song["aiEnriched"], "v1");

    // Embedding a cover image via retag preserves mtime, writes cover.png, and serves it via getCoverArt.
    // Minimal 1x1 PNG (base64).
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let cover_payload = format!(
        "{}\n{}\n",
        serde_json::json!({"path": mp3_rel, "cover_b64": png_b64, "cover_mime": "image/png"}),
        serde_json::json!({"path": m4a_rel, "cover_b64": png_b64, "cover_mime": "image/png"}),
    );
    let mut out2 = Vec::new();
    localbeat_server::retag::process_stream(&localbeat_server::layout::Layout::new(&root), cover_payload.as_bytes(), &mut out2).unwrap();
    let out2_str = String::from_utf8(out2).unwrap();
    assert!(out2_str.contains("updated Miscellaneous/"), "{out2_str}");
    let mp3_dir = root.join("Miscellaneous").join(&mp3_rel).parent().unwrap().to_path_buf();
    assert!(mp3_dir.join("cover.png").is_file(), "cover.png written alongside MP3");
    localbeat_server::rescan_with(&s.state, false).await;
    let mp3_after = s.call(&format!("getSong?id={}", s.song_id("Some MP3"))).await.json()["song"].clone();
    let cover_id = mp3_after["coverArt"].as_str().expect("MP3 now has coverArt");
    let got_cover = s.call(&format!("getCoverArt?id={cover_id}")).await;
    assert_eq!(got_cover.status, 200);
    assert!(got_cover.body.starts_with(&[0x89, b'P', b'N', b'G']));
}
