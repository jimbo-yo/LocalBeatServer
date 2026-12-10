//! Per-device Kept albums & playlists and device status reporting (`localbeatKept`).
//! Design: LocalBeat `docs/adr/0002-retire-phone-sync-for-kept.md`.

mod common;

use common::{PASSWORD, USER};
use localbeat_server::config::User;
use serde_json::{Value, json};
use std::path::PathBuf;

const ERR_MISSING: u64 = 10;
const ERR_NOT_AUTHORIZED: u64 = 50;
const ERR_NOT_FOUND: u64 = 70;

const PHONE: &str = "jim-phone";
const PHONE_PW: &str = "phone secret 0123456789";
const SAM: &str = "sam";
const SAM_PW: &str = "sam secret 0123456789ab";

fn error_code(v: &Value) -> Option<u64> {
    (v["status"] == "failed").then(|| v["error"]["code"].as_u64().unwrap())
}

fn empty_music(name: &str) -> PathBuf {
    let dir = common::scratch(&format!("{name}-music"));
    std::fs::create_dir_all(dir.join("FLAC")).unwrap();
    dir
}

/// Logins `test` (desktop) and `jim-phone` belong to user `jim`; `sam` is his own user.
fn household(name: &str, kept_dir: Option<PathBuf>) -> common::Server {
    let users = common::scratch(&format!("{name}-users")).join("users");
    std::fs::write(&users, format!("jim: {USER} {PHONE}\n")).unwrap();
    let root = empty_music(name);
    common::server_with(&root, name, |c| {
        c.users.push(User { name: PHONE.into(), password: PHONE_PW.into() });
        c.users.push(User { name: SAM.into(), password: SAM_PW.into() });
        c.users_file = Some(users);
        c.kept = kept_dir;
    })
}

#[tokio::test]
async fn extension_declared_and_devices_listed() {
    let s = household("kept-ext", None);

    let exts = s.call("getOpenSubsonicExtensions").await.json();
    let names: Vec<&str> = exts["openSubsonicExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"localbeatKept"), "extensions: {names:?}");

    // Desktop (`test`) sees jim's devices (`test` and `jim-phone`), not `sam`.
    let devs = s.call("getDevices").await.json();
    let list = devs["devices"]["device"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name"], USER);
    assert_eq!(list[0]["self"], true);
    assert_eq!(list[1]["name"], PHONE);
    assert_eq!(list[1]["self"], false);
    assert_eq!(list[1]["albumCount"], 0);
    assert_eq!(list[1]["playlistCount"], 0);

    // Sam sees only himself.
    let sam_devs = s.call_as(SAM, SAM_PW, "getDevices").await.json();
    let sam_list = sam_devs["devices"]["device"].as_array().unwrap();
    assert_eq!(sam_list.len(), 1);
    assert_eq!(sam_list[0]["name"], SAM);
    assert_eq!(sam_list[0]["self"], true);
}

#[tokio::test]
async fn desktop_and_phone_edit_kept_and_phone_reports_status() {
    let kept_dir = common::scratch("kept-shared-dir");
    let s = household("kept-flow", Some(kept_dir.clone()));

    // Desktop (Studio) keeps two albums and a playlist for `jim-phone`.
    let r = s
        .call(&format!(
            "updateKept?device={PHONE}&addAlbum=a111&addAlbum=a222&addPlaylist=p0001"
        ))
        .await
        .json();
    assert_eq!(r["status"], "ok", "{r}");
    assert_eq!(r["kept"]["device"], PHONE);
    assert_eq!(r["kept"]["albums"], json!(["a111", "a222"]));
    assert_eq!(r["kept"]["playlists"], json!(["p0001"]));
    let changed_v1 = r["kept"]["changed"].as_str().unwrap().to_string();

    // Phone reads its own Kept list (defaulting `device` to caller).
    let phone_view = s.call_as(PHONE, PHONE_PW, "getKept").await.json();
    assert_eq!(phone_view["kept"]["albums"], json!(["a111", "a222"]));
    assert_eq!(phone_view["kept"]["playlists"], json!(["p0001"]));

    // Desktop removes `a111`, adds `a333`, and removes `p0001` for `jim-phone` via formPost.
    let post = s
        .post_form(
            "updateKept",
            &format!("device={PHONE}&removeAlbum=a111&addAlbum=a333&removePlaylist=p0001"),
        )
        .await
        .json();
    assert_eq!(post["status"], "ok", "{post}");
    assert_eq!(post["kept"]["albums"], json!(["a222", "a333"]));
    assert_eq!(post["kept"]["playlists"], json!([]));

    // Phone reports storage & download status.
    let st = s
        .call_as(
            PHONE,
            PHONE_PW,
            "reportDeviceStatus?freeBytes=21000000000&keptBytes=5000000000&readySongs=40&totalSongs=42",
        )
        .await
        .json();
    assert_eq!(st["status"], "ok", "{st}");
    assert_eq!(st["kept"]["status"]["freeBytes"], 21_000_000_000u64);
    assert_eq!(st["kept"]["status"]["keptBytes"], 5_000_000_000u64);
    assert_eq!(st["kept"]["status"]["readySongs"], 40);
    assert_eq!(st["kept"]["status"]["totalSongs"], 42);
    assert!(st["kept"]["status"]["reported"].is_string());

    // Desktop sees the phone's updated counts and status in `getDevices`.
    let devs = s.call("getDevices").await.json();
    let phone_row = devs["devices"]["device"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == PHONE)
        .unwrap();
    assert_eq!(phone_row["albumCount"], 2);
    assert_eq!(phone_row["playlistCount"], 0);
    assert_eq!(phone_row["status"]["readySongs"], 40);
    assert_eq!(phone_row["status"]["totalSongs"], 42);

    // Missing required parameter on reportDeviceStatus returns error 10.
    let bad = s.call_as(PHONE, PHONE_PW, "reportDeviceStatus?freeBytes=100").await.json();
    assert_eq!(error_code(&bad), Some(ERR_MISSING));

    // Restart server over the same kept_dir: data persists.
    let s2 = household("kept-flow-2", Some(kept_dir));
    let reloaded = s2.call_as(PHONE, PHONE_PW, "getKept").await.json();
    assert_eq!(reloaded["kept"]["albums"], json!(["a222", "a333"]));
    assert_eq!(reloaded["kept"]["status"]["freeBytes"], 21_000_000_000u64);
    assert!(!changed_v1.is_empty());
}

#[tokio::test]
async fn authorization_and_unknown_devices() {
    let s = household("kept-auth", None);

    // Sam cannot read or edit jim-phone's Kept list.
    assert_eq!(
        error_code(&s.call_as(SAM, SAM_PW, &format!("getKept?device={PHONE}")).await.json()),
        Some(ERR_NOT_AUTHORIZED)
    );
    assert_eq!(
        error_code(&s.call_as(SAM, SAM_PW, &format!("updateKept?device={PHONE}&addAlbum=a1")).await.json()),
        Some(ERR_NOT_AUTHORIZED)
    );

    // Unknown device returns NOT_FOUND.
    assert_eq!(
        error_code(&s.call("getKept?device=ghost-phone").await.json()),
        Some(ERR_NOT_FOUND)
    );
    assert_eq!(
        error_code(&s.call("updateKept?device=ghost-phone&addAlbum=a1").await.json()),
        Some(ERR_NOT_FOUND)
    );

    // Desktop cannot spoof status for jim-phone even though both belong to jim.
    assert_eq!(
        error_code(
            &s.call(&format!(
                "reportDeviceStatus?device={PHONE}&freeBytes=1&keptBytes=1&readySongs=1&totalSongs=1"
            ))
            .await
            .json()
        ),
        Some(ERR_NOT_AUTHORIZED)
    );

    // Desktop (`test`) can still manage its own Kept list if desired.
    let own = s.call_as(USER, PASSWORD, "updateKept?addAlbum=a999").await.json();
    assert_eq!(own["kept"]["device"], USER);
    assert_eq!(own["kept"]["albums"], json!(["a999"]));
}
