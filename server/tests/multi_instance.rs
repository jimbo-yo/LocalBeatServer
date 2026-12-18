//! Multi-instance shared-store tests: two AppState instances sharing the same
//! state, cache, people, and users directories, plus read-only dev mode,
//! `/healthz`, and `LOCALBEAT_*` environment configuration.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use localbeat_server::config::Config;
use localbeat_server::library::Song;
use localbeat_server::opus::Converter;
use localbeat_server::stamp::Stamp;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;
use tower::ServiceExt;

fn empty_music(name: &str) -> PathBuf {
    let dir = common::scratch(&format!("{name}-music"));
    std::fs::create_dir_all(dir.join("FLAC")).unwrap();
    dir
}

#[tokio::test]
async fn two_instances_share_playlists_kept_and_soundfonts() {
    let music = empty_music("mi-shared");
    let state_dir = common::scratch("mi-state");
    let cache_dir = common::scratch("mi-cache");
    let playlists = state_dir.join("playlists");
    let kept = state_dir.join("kept");
    let soundfonts = state_dir.join("soundfonts");

    let a = common::server_with(&music, "mi-a", |c| {
        c.cache = cache_dir.clone();
        c.playlists = Some(playlists.clone());
        c.kept = Some(kept.clone());
        c.soundfonts = Some(soundfonts.clone());
    });
    let b = common::server_with(&music, "mi-b", |c| {
        c.cache = cache_dir.clone();
        c.playlists = Some(playlists.clone());
        c.kept = Some(kept.clone());
        c.soundfonts = Some(soundfonts.clone());
    });

    // Instance A creates a playlist -> Instance B immediately sees it without restart.
    let created = a.call("createPlaylist?name=Road+Trip").await.json();
    let pl_id = created["playlist"]["id"].as_str().unwrap().to_string();

    let b_list = b.call("getPlaylists").await.json();
    let pls = b_list["playlists"]["playlist"].as_array().unwrap();
    assert_eq!(pls.len(), 1);
    assert_eq!(pls[0]["id"], pl_id);
    assert_eq!(pls[0]["name"], "Road Trip");

    // Instance B renames it -> Instance A immediately sees the rename.
    b.call(&format!("updatePlaylist?playlistId={pl_id}&name=Highway+Mix")).await;
    let a_got = a.call(&format!("getPlaylist?id={pl_id}")).await.json();
    assert_eq!(a_got["playlist"]["name"], "Highway Mix");

    // Instance A updates Kept + device status -> Instance B sees both immediately.
    a.call("updateKept?addAlbum=a1&addPlaylist=p1").await;
    a.call("reportDeviceStatus?freeBytes=1000&keptBytes=200&readySongs=5&totalSongs=5").await;
    let b_kept = b.call("getKept").await.json();
    assert_eq!(b_kept["kept"]["albums"], json!(["a1"]));
    assert_eq!(b_kept["kept"]["status"]["freeBytes"], 1000);

    // Instance A saves an ambient mix -> Instance B sees it immediately.
    let mix = json!({
        "defaultSoundFont": null,
        "routes": { "piano": "builtin" },
        "presets": { "piano": [0, 1] }
    });
    a.call(&format!("saveAmbientMix?mix={}", common::encode(&mix.to_string()))).await;
    let b_sf = b.call("getSoundFonts").await.json();
    assert_eq!(b_sf["soundFonts"]["mix"]["routes"]["piano"], "builtin");
}

#[tokio::test]
async fn read_only_state_instance_reads_but_refuses_writes() {
    let music = empty_music("mi-ro");
    let state_dir = common::scratch("mi-ro-state");
    let playlists = state_dir.join("playlists");
    let kept = state_dir.join("kept");
    let soundfonts = state_dir.join("soundfonts");

    let prod = common::server_with(&music, "mi-prod", |c| {
        c.playlists = Some(playlists.clone());
        c.kept = Some(kept.clone());
        c.soundfonts = Some(soundfonts.clone());
    });
    let created = prod.call("createPlaylist?name=Shared+List").await.json();
    let pl_id = created["playlist"]["id"].as_str().unwrap().to_string();
    prod.call("updateKept?addAlbum=alb1").await;

    let dev = common::server_with(&music, "mi-dev", |c| {
        c.playlists = Some(playlists.clone());
        c.kept = Some(kept.clone());
        c.soundfonts = Some(soundfonts.clone());
        c.read_only_state = true;
    });

    // Dev can read prod's playlists and kept state.
    let got = dev.call(&format!("getPlaylist?id={pl_id}")).await.json();
    assert_eq!(got["playlist"]["name"], "Shared List");
    let kept_res = dev.call("getKept").await.json();
    assert_eq!(kept_res["kept"]["albums"], json!(["alb1"]));

    // Dev refuses mutations with Subsonic error 50 (NotAuthorized).
    let fail_pl = dev.call("createPlaylist?name=Blocked").await.json();
    assert_eq!(fail_pl["status"], "failed");
    assert_eq!(fail_pl["error"]["code"], 50);

    let fail_kept = dev.call("updateKept?addAlbum=alb2").await.json();
    assert_eq!(fail_kept["status"], "failed");
    assert_eq!(fail_kept["error"]["code"], 50);

    let fail_mix = dev
        .call("saveAmbientMix?mix=%7B%22routes%22%3A%7B%7D%7D")
        .await
        .json();
    assert_eq!(fail_mix["status"], "failed");
    assert_eq!(fail_mix["error"]["code"], 50);
}

#[tokio::test]
async fn healthz_responds_without_auth() {
    let music = empty_music("mi-health");
    let s = common::server_with(&music, "mi-health", |_| {});
    let resp = s
        .app
        .clone()
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["songs"], 0);
}

#[test]
fn converter_preserves_sibling_tmp_and_honors_prune_settings() {
    let cache = common::scratch("mi-conv-cache");
    let conv_a = Converter::with_options(&cache, 1, true, Duration::from_secs(900)).unwrap();

    // Simulate an active in-progress temp file from instance A.
    let active_part = cache.join("tmp").join("s1-active.opus.part");
    std::fs::write(&active_part, b"OggS...").unwrap();

    // Starting instance B must NOT delete instance A's active temp file.
    let _conv_b = Converter::with_options(&cache, 1, false, Duration::from_secs(900)).unwrap();
    assert!(active_part.exists(), "sibling active .part file must survive startup");

    // Simulate a fresh Opus copy in cache/opus/ converted by another instance.
    let dummy_song = Song {
        id: "s123".into(),
        album_id: "a1".into(),
        folder: localbeat_server::layout::LibraryFolder::Flac,
        rel: "Artist/Album/01.flac".into(),
        path: PathBuf::from("nonexistent.flac"),
        modified: 0,
        stamp: Stamp::default(),
        title: "Track".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        album_artist: "Artist".into(),
        track: 1,
        disc: 1,
        year: 2020,
        original_date: None,
        duration_secs: 10,
        bitrate_kbps: 0,
        suffix: "flac".into(),
        size: 100,
        musicbrainz_album_id: String::new(),
        musicbrainz_recording_id: String::new(),
        genres: vec![],
        moods: vec![],
        energy: None,
        tempo: None,
        vocal: None,
        familiarity: None,
        occasions: vec![],
        song_year: None,
        ai_enriched: None,
        has_picture: false,
    };
    let opus_file = conv_a.path_for(&dummy_song);
    std::fs::write(&opus_file, b"OggS").unwrap();

    // With prune_grace = 900s, a fresh orphan opus file is preserved.
    let empty_cat = localbeat_server::library::Catalogue::default();
    conv_a.prune(&empty_cat);
    assert!(opus_file.exists(), "fresh Opus file within grace window must not be pruned");

    // With prune_grace = 0s, orphan is removed.
    let conv_immediate = Converter::with_options(&cache, 1, true, Duration::ZERO).unwrap();
    conv_immediate.prune(&empty_cat);
    assert!(!opus_file.exists(), "expired orphan Opus file should be pruned when grace=0");
}

#[test]
fn logins_fingerprint_detects_added_and_removed_people() {
    let people = common::scratch("mi-fp-people");
    let users = common::scratch("mi-fp-users").join("users");
    std::fs::write(&users, "jim: alice\n").unwrap();

    let cfg = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        music: Some(common::scratch("mi-fp-music")),
        cache: common::scratch("mi-fp-cache"),
        people: Some(people.clone()),
        users_file: Some(users.clone()),
        ..Config::default()
    };

    let f0 = cfg.logins_fingerprint();
    std::fs::write(people.join("alice"), "secret-value-over-16-chars").unwrap();
    let f1 = cfg.logins_fingerprint();
    assert_ne!(f0, f1);

    std::fs::write(&users, "jim: alice bob\n").unwrap();
    let f2 = cfg.logins_fingerprint();
    assert_ne!(f1, f2);
}
