//! Shared SoundFont packs and per-user ambient mix endpoints (`localbeatSoundFonts`).

mod common;

use axum::body::Body;
use axum::http::Request;
use common::{USER, auth};
use localbeat_server::config::User;
use serde_json::{Value, json};
use std::path::PathBuf;
use tower::ServiceExt;

const SAM: &str = "sam";
const SAM_PW: &str = "sam secret 0123456789ab";

fn empty_music(name: &str) -> PathBuf {
    let dir = common::scratch(&format!("{name}-music"));
    std::fs::create_dir_all(dir.join("FLAC")).unwrap();
    dir
}

fn minimal_sf2(payload: &[u8]) -> Vec<u8> {
    let mut out = b"RIFF\x00\x00\x00\x00sfbk".to_vec();
    out.extend_from_slice(payload);
    let total = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&total.to_le_bytes());
    out
}

async fn upload_bytes(s: &common::Server, name: &str, bytes: Vec<u8>) -> common::Reply {
    let uri = format!("/rest/uploadSoundFont?name={}&{}", common::encode(name), auth());
    let req = Request::post(uri)
        .header("content-type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap();
    let resp = s.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec();
    common::Reply { status, headers, body }
}

#[tokio::test]
async fn soundfont_upload_list_download_range_delete_and_mix_work() {
    let users = common::scratch("sf-users").join("users");
    std::fs::write(&users, format!("jim: {USER}\n")).unwrap();
    let root = empty_music("sf");
    let s = common::server_with(&root, "sf", |c| {
        c.users.push(User { name: SAM.into(), password: SAM_PW.into() });
        c.users_file = Some(users);
    });

    // Extension is advertised.
    let exts = s.call("getOpenSubsonicExtensions").await.json();
    let names: Vec<&str> = exts["openSubsonicExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"localbeatSoundFonts"), "extensions: {names:?}");

    // Non-SF2 upload rejected cleanly without storing a file.
    let bad = upload_bytes(&s, "not-a-font.sf2", b"NOPE1234567890".to_vec()).await.json();
    assert_eq!(bad["status"], "failed");

    // Path traversal filename rejected.
    let bad_name = upload_bytes(&s, "../escape.sf2", minimal_sf2(b"abc")).await.json();
    assert_eq!(bad_name["status"], "failed");

    // Valid SF2 upload succeeds and appears in getSoundFonts.
    let data = minimal_sf2(b"LIST0000INFO");
    let up = upload_bytes(&s, "WarmPiano.sf2", data.clone()).await.json();
    assert_eq!(up["status"], "ok");
    assert_eq!(up["pack"]["name"], "WarmPiano.sf2");
    assert_eq!(up["pack"]["size"], data.len() as u64);

    let list = s.call("getSoundFonts").await.json();
    let packs = list["soundFonts"]["pack"].as_array().unwrap();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0]["name"], "WarmPiano.sf2");
    assert_eq!(packs[0]["md5"], up["pack"]["md5"]);
    assert!(list["soundFonts"]["mix"].is_null());

    // Download full & Range request.
    let dl = s.call("downloadSoundFont?name=WarmPiano.sf2").await;
    assert_eq!(dl.body, data);

    let range_uri = format!("/rest/downloadSoundFont?name=WarmPiano.sf2&{}", auth());
    let partial = s.raw(&range_uri, &[("Range", "bytes=0-11")]).await;
    assert_eq!(partial.status, axum::http::StatusCode::PARTIAL_CONTENT);
    assert_eq!(&partial.body[..], &data[0..12]);

    // Save per-user ambient mix & verify isolation from another user (`sam`).
    let mix = json!({
        "defaultSoundFont": "WarmPiano.sf2",
        "routes": { "strings": "builtin" },
        "presets": { "jazz_piano": [0, 4] }
    });
    let saved = s
        .post_form("saveAmbientMix", &format!("mix={}", common::encode(&mix.to_string())))
        .await
        .json();
    assert_eq!(saved["status"], "ok");
    assert_eq!(saved["mix"]["defaultSoundFont"], "WarmPiano.sf2");

    let list_after = s.call("getSoundFonts").await.json();
    assert_eq!(list_after["soundFonts"]["mix"]["defaultSoundFont"], "WarmPiano.sf2");
    assert_eq!(list_after["soundFonts"]["mix"]["routes"]["strings"], "builtin");
    assert_eq!(list_after["soundFonts"]["mix"]["presets"]["jazz_piano"], json!([0, 4]));

    // Other user sees the shared pack, not jim's mix.
    let sam_view = s.call_as(SAM, SAM_PW, "getSoundFonts").await.json();
    assert_eq!(sam_view["soundFonts"]["pack"].as_array().unwrap().len(), 1);
    assert!(sam_view["soundFonts"]["mix"].is_null());

    // Delete removes the pack.
    let del = s.call("deleteSoundFont?name=WarmPiano.sf2").await.json();
    assert_eq!(del["status"], "ok");
    let empty_list = s.call("getSoundFonts").await.json();
    assert!(empty_list["soundFonts"]["pack"].as_array().unwrap().is_empty());

    let missing_dl: Value = serde_json::from_slice(
        &s.call("downloadSoundFont?name=WarmPiano.sf2").await.body,
    )
    .unwrap();
    assert_eq!(missing_dl["subsonic-response"]["status"], "failed");
}

#[tokio::test]
async fn upload_larger_than_axum_default_body_limit() {
    let root = empty_music("sf-large");
    let s = common::server_with(&root, "sf-large", |_| {});

    // Exceeds Axum's default 2 MiB DefaultBodyLimit so regression fails cleanly.
    const THREE_MIB: usize = 3 * 1024 * 1024;
    let payload = vec![0x55u8; THREE_MIB - 12];
    let data = minimal_sf2(&payload);
    assert_eq!(data.len(), THREE_MIB);

    let up = upload_bytes(&s, "BigPack.sf2", data).await.json();
    assert_eq!(up["status"], "ok", "upload failed: {up}");
    assert_eq!(up["pack"]["name"], "BigPack.sf2");
    assert_eq!(up["pack"]["size"], THREE_MIB as u64);

    let dl = s.call("downloadSoundFont?name=BigPack.sf2").await;
    assert_eq!(dl.body.len(), THREE_MIB);
}
