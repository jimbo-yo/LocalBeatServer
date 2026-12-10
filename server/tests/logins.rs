//! Per-person logins from the people folder, and reloading them.

mod common;

use common::{PASSWORD, USER};
use localbeat_server::config::{Config, User, valid_name};
use localbeat_server::{AppState, router};
use md5::{Digest, Md5};
use std::path::Path;

const ALICE: &str = "Xq7mP2vL9sKd4wRt8yBn3cHj";
const BOB: &str = "Zu5eN1aT6gWf0oYi2rMb7kQx";

fn config(people: Option<&Path>) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        music: Some(common::fixtures().to_path_buf()),
        libraries: vec![],
        cache: common::scratch("logins-cache"),
        workers: Some(1),
        rescan_minutes: 10,
        users: vec![User { name: USER.into(), password: PASSWORD.into() }],
        people: people.map(Path::to_path_buf),
        users_file: None,
        playlists: None,
        kept: None,
    }
}

/// `ping` as `user` with token auth; true if the server let them in.
async fn can_log_in(app: &axum::Router, user: &str, password: &str) -> bool {
    use tower::ServiceExt;
    let salt = "5a1t";
    let token = hex::encode(Md5::digest(format!("{password}{salt}").as_bytes()));
    let uri = format!("/rest/ping?u={user}&t={token}&s={salt}&v=1.16.1&c=t&f=json");
    let res = app.clone().oneshot(axum::http::Request::get(uri).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    let body = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    v["subsonic-response"]["status"] == "ok"
}

#[tokio::test]
async fn people_folder_add_and_revoke() {
    let dir = common::scratch("logins-people");
    std::fs::write(dir.join("alice"), format!("{ALICE}\n")).unwrap();
    std::fs::write(dir.join("Bad Name"), ALICE).unwrap(); // not a valid name
    std::fs::write(dir.join("shorty"), "too-short").unwrap(); // secret too short
    std::fs::write(dir.join(".alice.swp"), ALICE).unwrap(); // hidden: ignored
    std::fs::write(dir.join(USER), BOB).unwrap(); // also a [[user]]: the [[user]] wins

    let state = AppState::new(config(Some(&dir))).unwrap();
    let app = router(state.clone());
    assert!(can_log_in(&app, "alice", ALICE).await);
    assert!(!can_log_in(&app, "alice", BOB).await);
    assert!(!can_log_in(&app, "shorty", "too-short").await);
    assert!(can_log_in(&app, USER, PASSWORD).await);
    assert!(!can_log_in(&app, USER, BOB).await);
    let names: Vec<String> = state.logins().devices().into_iter().map(String::from).collect();
    assert_eq!(names, [USER, "alice"]);

    // Adding someone takes effect on reload, not before.
    std::fs::write(dir.join("bob"), BOB).unwrap();
    assert!(!can_log_in(&app, "bob", BOB).await);
    state.reload_logins();
    assert!(can_log_in(&app, "bob", BOB).await);

    // Revoking: delete the file, reload; the others keep working.
    std::fs::remove_file(dir.join("alice")).unwrap();
    state.reload_logins();
    assert!(!can_log_in(&app, "alice", ALICE).await);
    assert!(can_log_in(&app, "bob", BOB).await);
    assert!(can_log_in(&app, USER, PASSWORD).await);
}

#[tokio::test]
async fn missing_people_folder_leaves_the_users() {
    let state = AppState::new(config(Some(Path::new("/nonexistent/people")))).unwrap();
    let app = router(state);
    assert!(can_log_in(&app, USER, PASSWORD).await);
}

#[test]
fn settings_need_users_or_a_people_folder() {
    let dir = common::scratch("logins-settings");
    let write = |name: &str, extra: &str| {
        let path = dir.join(name);
        std::fs::write(&path, format!("listen = \"127.0.0.1:0\"\nmusic = \"/srv/music\"\ncache = \"/tmp/c\"\n{extra}")).unwrap();
        path
    };
    assert!(Config::load(&write("none.toml", "")).is_err());
    let people_only = Config::load(&write("people.toml", "people = \"/etc/localbeat/people\"\n")).unwrap();
    assert!(people_only.users.is_empty());
    assert!(Config::load(&write("user.toml", "[[user]]\nname = \"dev\"\npassword = \"x\"\n")).is_ok());
}

#[test]
fn names() {
    for good in ["my-phone", "son", "a", "x1-2", "0abc"] {
        assert!(valid_name(good), "{good}");
    }
    for bad in ["", "Jim", "-jim", "jim pixel", "jim.pixel", "jim/../x", &"a".repeat(32)] {
        assert!(!valid_name(bad), "{bad}");
    }
}

/// `music`, or the old `libraries` when it names one music folder's FLAC
/// and Miscellaneous; anything else is refused.
#[test]
fn settings_music_folder() {
    let dir = common::scratch("logins-music");
    let load = |name: &str, lib: &str| {
        let path = dir.join(name);
        std::fs::write(&path, format!("listen = \"127.0.0.1:0\"\n{lib}\ncache = \"/tmp/c\"\npeople = \"/p\"\n")).unwrap();
        Config::load(&path).and_then(|c| c.layout())
    };
    let music = std::path::Path::new("/srv/music");
    assert_eq!(load("music.toml", "music = \"/srv/music\"").unwrap().music(), music);
    let old = load("old.toml", "libraries = [\"/srv/music/FLAC\", \"/srv/music/Miscellaneous\"]").unwrap();
    assert_eq!(old.music(), music);
    assert!(load("none.toml", "").is_err());
    assert!(load("odd.toml", "libraries = [\"/home/me/Songs\"]").is_err());
    assert!(load("split.toml", "libraries = [\"/a/FLAC\", \"/b/Miscellaneous\"]").is_err());
    assert!(load("both.toml", "music = \"/srv/music\"\nlibraries = [\"/srv/music/FLAC\"]").is_err());
}

/// A device added for jim and the users file changed, then one reload: its
/// very first call is already jim's (logins and users file swap together).
#[tokio::test]
async fn reload_brings_device_and_owner_together() {
    use tower::ServiceExt;
    let dir = common::scratch("logins-together");
    let users = common::scratch("logins-together-users").join("users");
    std::fs::write(&users, "jim: old-phone\n").unwrap();
    let mut c = config(Some(&dir));
    c.users_file = Some(users.clone());
    c.playlists = Some(common::scratch("logins-together-playlists"));
    let state = AppState::new(c).unwrap();
    let app = router(state.clone());

    std::fs::write(dir.join("new-phone"), ALICE).unwrap();
    std::fs::write(&users, "jim: old-phone new-phone\n").unwrap();
    state.reload_logins();
    let salt = "5a1t";
    let token = hex::encode(Md5::digest(format!("{ALICE}{salt}").as_bytes()));
    let uri = format!("/rest/createPlaylist?name=First&u=new-phone&t={token}&s={salt}&v=1.16.1&c=t&f=json");
    let res = app.oneshot(axum::http::Request::get(uri).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(v["subsonic-response"]["playlist"]["owner"], "jim", "{v}");
    assert_eq!(state.logins().user_names(), ["jim", USER]);
}
