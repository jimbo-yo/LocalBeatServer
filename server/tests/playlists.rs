//! Playlists on the server: each user's own across their devices, shared
//! with other users or everyone, kept when songs are renamed or replaced.
//! Design: LocalBeat docs/control.md.

mod common;

use common::{USER, encode};
use localbeat_server::config::User;
use serde_json::Value;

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

fn titles(playlist: &Value) -> Vec<&str> {
    playlist["entry"].as_array().unwrap().iter().map(|s| s["title"].as_str().unwrap()).collect()
}

fn ids(playlists: &Value) -> Vec<&str> {
    playlists["playlists"]["playlist"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect()
}

/// Logins `test` and `jim-phone` are user jim's devices; `sam` is a user of his own.
fn household(name: &str) -> common::Server {
    let users = common::scratch(&format!("{name}-users")).join("users");
    std::fs::write(&users, format!("# user: devices\njim: {USER} {PHONE}\n")).unwrap();
    common::server_with(common::fixtures(), name, |c| {
        c.users.push(User { name: PHONE.into(), password: PHONE_PW.into() });
        c.users.push(User { name: SAM.into(), password: SAM_PW.into() });
        c.users_file = Some(users);
    })
}

#[tokio::test]
async fn a_users_playlists_on_all_their_devices_and_shared() {
    let s = household("pl-users");
    let (thunder, joga, hello) = (s.song_id("Thunder Road"), s.song_id("Jóga"), s.song_id("Hello"));

    let r = s.call(&format!("createPlaylist?name={}&songId={thunder}&songId={joga}", encode("Road trip"))).await.json();
    assert_eq!(r["status"], "ok", "{r}");
    let pl = &r["playlist"];
    let id = pl["id"].as_str().unwrap().to_string();
    assert!(id.starts_with('p') && id.len() == 13, "{id}");
    assert_eq!(pl["owner"], "jim", "the user, not the device");
    assert_eq!(pl["songCount"], 2);
    assert_eq!(pl["readonly"], false);
    assert_eq!(pl["public"], false);
    assert_eq!(pl["sharedWith"], serde_json::json!([]));
    assert_eq!(pl["missing"], 0);
    assert_eq!(titles(pl), ["Thunder Road", "Jóga"]);
    assert_eq!(pl["coverArt"], s.album_id("Born to Run"));

    // jim's phone: the same playlist, and it can change it.
    let phone = s.call_as(PHONE, PHONE_PW, "getPlaylists").await.json();
    assert_eq!(ids(&phone), [id.as_str()]);
    let r = s.call_as(PHONE, PHONE_PW, &format!("updatePlaylist?playlistId={id}&songIdToAdd={hello}")).await.json();
    assert_eq!(r["status"], "ok", "{r}");
    assert_eq!(titles(&s.call(&format!("getPlaylist?id={id}")).await.json()["playlist"]), ["Thunder Road", "Jóga", "Hello"]);

    // sam: not his, not shared: invisible.
    assert!(ids(&s.call_as(SAM, SAM_PW, "getPlaylists").await.json()).is_empty());
    assert_eq!(error_code(&s.call_as(SAM, SAM_PW, &format!("getPlaylist?id={id}")).await.json()), Some(ERR_NOT_FOUND));
    let r = s.call_as(SAM, SAM_PW, &format!("updatePlaylist?playlistId={id}&name=Mine")).await.json();
    assert_eq!(error_code(&r), Some(ERR_NOT_FOUND));

    // The users, for a "share with" picker.
    let users: Vec<String> = s.call_as(SAM, SAM_PW, "getUsers").await.json()["users"]["user"]
        .as_array().unwrap().iter().map(|u| u["username"].as_str().unwrap().to_string()).collect();
    assert_eq!(users, ["jim", "sam"]);

    // Shared with sam: he sees and plays it, but can't change it.
    assert_eq!(error_code(&s.call(&format!("updatePlaylist?playlistId={id}&sharedWith=nobody")).await.json()), Some(ERR_NOT_FOUND));
    let r = s.call(&format!("updatePlaylist?playlistId={id}&sharedWith={SAM}")).await.json();
    assert_eq!(r["status"], "ok", "{r}");
    let theirs = s.call_as(SAM, SAM_PW, &format!("getPlaylist?id={id}")).await.json();
    assert_eq!(theirs["playlist"]["readonly"], true);
    assert_eq!(theirs["playlist"]["owner"], "jim");
    assert!(theirs["playlist"].get("sharedWith").is_none(), "only the owner sees who it's shared with");
    assert_eq!(titles(&theirs["playlist"]).len(), 3);
    for change in [
        format!("updatePlaylist?playlistId={id}&name=Mine"),
        format!("createPlaylist?playlistId={id}&songId={hello}"),
        format!("deletePlaylist?id={id}"),
    ] {
        assert_eq!(error_code(&s.call_as(SAM, SAM_PW, &change).await.json()), Some(ERR_NOT_AUTHORIZED), "{change}");
    }
    assert_eq!(s.call(&format!("getPlaylist?id={id}")).await.json()["playlist"]["sharedWith"], serde_json::json!([SAM]));

    // His own playlist comes first in his list; jim doesn't see it.
    let r = s.call_as(SAM, SAM_PW, &format!("createPlaylist?name=Zzz&songId={hello}")).await.json();
    let sams = r["playlist"]["id"].as_str().unwrap().to_string();
    assert_eq!(r["playlist"]["owner"], SAM);
    assert_eq!(ids(&s.call_as(SAM, SAM_PW, "getPlaylists").await.json()), [sams.as_str(), id.as_str()]);
    assert_eq!(ids(&s.call("getPlaylists").await.json()), [id.as_str()]);

    // Unshared (empty sharedWith), then public: everyone sees it.
    s.call(&format!("updatePlaylist?playlistId={id}&sharedWith=")).await;
    assert_eq!(ids(&s.call_as(SAM, SAM_PW, "getPlaylists").await.json()), [sams.as_str()]);
    s.call(&format!("updatePlaylist?playlistId={id}&public=true")).await;
    assert_eq!(ids(&s.call_as(SAM, SAM_PW, "getPlaylists").await.json()), [sams.as_str(), id.as_str()]);

    // Deleted from the phone: gone for everyone, file and all.
    assert_eq!(s.call_as(PHONE, PHONE_PW, &format!("deletePlaylist?id={id}")).await.json()["status"], "ok");
    assert_eq!(error_code(&s.call(&format!("getPlaylist?id={id}")).await.json()), Some(ERR_NOT_FOUND));
    let dir = s.state.config.playlists.clone().unwrap();
    assert!(!dir.join(format!("{id}.json")).exists());
    assert!(dir.join(format!("{sams}.json")).exists());
}

#[tokio::test]
async fn editing() {
    let s = common::server("pl-edit");
    let [a, b, c, d] = ["Thunder Road", "Jóga", "Hello", "Roll With It"].map(|t| s.song_id(t));
    assert_eq!(error_code(&s.call(&format!("createPlaylist?songId={a}")).await.json()), Some(ERR_MISSING), "no name");
    let r = s.call(&format!("createPlaylist?name=Edit&songId={a}&songId={b}&songId={c}")).await.json();
    let id = r["playlist"]["id"].as_str().unwrap().to_string();
    async fn get_pl(s: &common::Server, id: &str) -> Value {
        s.call(&format!("getPlaylist?id={id}")).await.json()["playlist"].clone()
    }
    let get = || get_pl(&s, &id);

    // Remove by index (in the list before the change), then add.
    let r = s.call(&format!("updatePlaylist?playlistId={id}&songIndexToRemove=2&songIndexToRemove=0&songIdToAdd={d}&songIdToAdd={a}")).await.json();
    assert_eq!(r["status"], "ok", "{r}");
    assert_eq!(titles(&get().await), ["Jóga", "Roll With It", "Thunder Road"]);

    // Nothing changes when any part is wrong.
    for bad in [
        format!("updatePlaylist?playlistId={id}&songIndexToRemove=0&songIdToAdd=nope"),
        format!("updatePlaylist?playlistId={id}&songIndexToRemove=3"),
        format!("updatePlaylist?playlistId={id}&songIndexToRemove=x"),
        format!("updatePlaylist?playlistId={id}&public=maybe"),
        format!("createPlaylist?playlistId={id}&songId={a}&songId=nope"),
    ] {
        assert_eq!(s.call(&bad).await.json()["status"], "failed", "{bad}");
    }
    assert_eq!(titles(&get().await), ["Jóga", "Roll With It", "Thunder Road"]);
    assert_eq!(error_code(&s.call("updatePlaylist?playlistId=pnope&name=x").await.json()), Some(ERR_NOT_FOUND));
    assert_eq!(error_code(&s.call("updatePlaylist?name=x").await.json()), Some(ERR_MISSING));

    // Reorder = createPlaylist with the playlist's ID and every song in the new order.
    let r = s.call(&format!("createPlaylist?playlistId={id}&songId={a}&songId={d}&songId={b}")).await.json();
    assert_eq!(r["playlist"]["id"], id.as_str());
    assert_eq!(r["playlist"]["name"], "Edit", "kept when not given");
    assert_eq!(titles(&get().await), ["Thunder Road", "Roll With It", "Jóga"]);

    // Rename, comment; a duplicate song is allowed.
    s.call(&format!("updatePlaylist?playlistId={id}&name={}&comment={}&songIdToAdd={a}", encode("Road trip ’26"), encode("From a list"))).await;
    let pl = get().await;
    assert_eq!(pl["name"], "Road trip ’26");
    assert_eq!(pl["comment"], "From a list");
    assert_eq!(pl["songCount"], 4);
    assert_eq!(pl["duration"], 3 + 1 + 2 + 3);

    // An empty playlist is fine too.
    let r = s.call("createPlaylist?name=Empty").await.json();
    assert_eq!(r["playlist"]["songCount"], 0);
    assert!(r["playlist"].get("coverArt").is_none());
}

/// OpenSubsonic formPost: a long playlist in a POST body, login included.
#[tokio::test]
async fn form_post_and_extensions() {
    let s = common::server("pl-form");
    let ext = s.call("getOpenSubsonicExtensions").await.json();
    let names: Vec<&str> = ext["openSubsonicExtensions"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["formPost", "localbeatPlaylistSharing", "localbeatAiTags", "localbeatServerStatus", "localbeatFmp4", "localbeatIndex", "localbeatWav", "songLyrics", "localbeatKept", "localbeatSoundFonts"]);

    let all: Vec<String> = s.state.catalogue.read().unwrap().songs_by_title.clone();
    let body = format!("name={}&{}", encode("Everything & more"), all.iter().map(|id| format!("songId={id}")).collect::<Vec<_>>().join("&"));
    let r = s.post_form("createPlaylist", &body).await.json();
    assert_eq!(r["status"], "ok", "{r}");
    assert_eq!(r["playlist"]["name"], "Everything & more");
    assert_eq!(r["playlist"]["songCount"], all.len());
    let got: Vec<&str> = r["playlist"]["entry"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(got, all.iter().map(String::as_str).collect::<Vec<_>>(), "in the order given");
}

#[tokio::test]
async fn kept_across_restarts() {
    let dir = common::scratch("pl-restart-store");
    let first = common::server_with(common::fixtures(), "pl-restart-1", |c| c.playlists = Some(dir.clone()));
    let song = first.song_id("Hunter");
    let r = first.call(&format!("createPlaylist?name=Keep&songId={song}")).await.json();
    let id = r["playlist"]["id"].as_str().unwrap().to_string();
    drop(first);
    let second = common::server_with(common::fixtures(), "pl-restart-2", |c| c.playlists = Some(dir.clone()));
    let pl = second.call(&format!("getPlaylist?id={id}")).await.json();
    assert_eq!(pl["playlist"]["name"], "Keep");
    assert_eq!(titles(&pl["playlist"]), ["Hunter"]);
    // Nothing half-written left behind (the store's lock file aside).
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".playlists.lock")
        .collect();
    assert_eq!(names, [format!("{id}.json")]);
    // A damaged file is skipped, not fatal.
    std::fs::write(dir.join("pbroken000000.json"), "{ not json").unwrap();
    let third = common::server_with(common::fixtures(), "pl-restart-3", |c| c.playlists = Some(dir.clone()));
    assert_eq!(ids(&third.call("getPlaylists").await.json()), [id.as_str()]);
}

/// A re-rip with a new file name (found by MusicBrainz recording, or by
/// artist + title), a Misc album replaced by a FLAC rip, and a song that
/// goes away and comes back.
#[tokio::test]
async fn songs_found_again_after_renames() {
    let root = common::scratch("pl-renames-root");
    for lib in ["FLAC", "Miscellaneous"] {
        let ok = std::process::Command::new("cp").arg("-a").arg(common::fixtures().join(lib)).arg(&root).status().unwrap();
        assert!(ok.success());
    }
    // Born to Run only as the old AAC rip at first.
    let flac_album = root.join("FLAC/Bruce Springsteen");
    let parked = common::scratch("pl-renames-parked").join("Bruce Springsteen");
    std::fs::rename(&flac_album, &parked).unwrap();
    let s = common::server_over(&root, "pl-renames");
    let aac = s.song_id("Thunder Road");
    let ids_now = |titles: &[&str]| titles.iter().map(|t| s.song_id(t)).collect::<Vec<_>>();
    let [joga, hunter, hello] = ids_now(&["Jóga", "Hunter", "Hello"]).try_into().unwrap();
    let r = s.call(&format!("createPlaylist?name=Moves&songId={aac}&songId={joga}&songId={hunter}&songId={hello}")).await.json();
    let id = r["playlist"]["id"].as_str().unwrap().to_string();
    assert_eq!(r["playlist"]["entry"][0]["suffix"], "m4a");

    // The FLAC rip arrives (the AAC copy is now hidden); Jóga is re-ripped
    // under a new name (no MusicBrainz IDs: found by artist + title); Hunter
    // goes away.
    std::fs::rename(&parked, &flac_album).unwrap();
    let homogenic = root.join("FLAC/Björk/Homogénic");
    std::fs::rename(homogenic.join("01. Björk - Jóga.flac"), homogenic.join("01. Björk - Jóga (2024 remaster).flac")).unwrap();
    let hunter_file = homogenic.join("02. Björk & Mark Bell - Hunter.flac");
    let hunter_parked = common::scratch("pl-renames-hunter").join("hunter.flac");
    std::fs::rename(&hunter_file, &hunter_parked).unwrap();
    localbeat_server::rescan(&s.state).await;

    let pl = s.call(&format!("getPlaylist?id={id}")).await.json()["playlist"].clone();
    assert_eq!(titles(&pl), ["Thunder Road", "Jóga", "Hello"]);
    assert_eq!(pl["entry"][0]["suffix"], "flac", "the FLAC rip replaced the AAC copy");
    assert_eq!(pl["entry"][1]["path"], "Björk/Homogénic/01. Björk - Jóga (2024 remaster).flac");
    assert_eq!(pl["missing"], 1);
    assert_eq!(pl["songCount"], 3);
    // The stored paths were brought up to date; the missing song is still stored.
    let file: Value = serde_json::from_slice(&std::fs::read(s.state.config.playlists.as_ref().unwrap().join(format!("{id}.json"))).unwrap()).unwrap();
    let paths: Vec<&str> = file["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
    assert_eq!(paths[0], "Bruce Springsteen/Born to Run/01. Bruce Springsteen - Thunder Road.flac");
    assert_eq!(paths[1], "Björk/Homogénic/01. Björk - Jóga (2024 remaster).flac");
    assert_eq!(paths[2], "Björk/Homogénic/02. Björk & Mark Bell - Hunter.flac");
    assert_eq!(file["entries"][0]["recording"], "bbbbbbbb-0000-4000-8000-000000000001");

    // Indices count the songs shown: removing index 2 removes Hello, not Hunter.
    s.call(&format!("updatePlaylist?playlistId={id}&songIndexToRemove=2")).await;
    // Thunder Road is re-ripped under a new name too: found by its recording.
    let born = flac_album.join("Born to Run");
    std::fs::rename(born.join("01. Bruce Springsteen - Thunder Road.flac"), born.join("01. Bruce Springsteen - Thunder Road (live).flac")).unwrap();
    // Hunter comes back.
    std::fs::rename(&hunter_parked, &hunter_file).unwrap();
    localbeat_server::rescan(&s.state).await;
    let pl = s.call(&format!("getPlaylist?id={id}")).await.json()["playlist"].clone();
    assert_eq!(titles(&pl), ["Thunder Road", "Jóga", "Hunter"]);
    assert_eq!(pl["entry"][0]["path"], "Bruce Springsteen/Born to Run/01. Bruce Springsteen - Thunder Road (live).flac");
    assert_eq!(pl["missing"], 0);
}

#[tokio::test]
async fn users_file() {
    use localbeat_server::config::parse_users;
    let m = parse_users("# c\njim: my-phone  my-windows-pc # laptop\n\nsam: sam-phone my-phone\nBad: x\nnocolon\n", "test");
    assert_eq!(m.get("my-phone").map(String::as_str), Some("jim"), "first user wins");
    assert_eq!(m.get("my-windows-pc").map(String::as_str), Some("jim"));
    assert_eq!(m.get("sam-phone").map(String::as_str), Some("sam"));
    assert_eq!(m.len(), 3);

    // Read again with the logins (SIGHUP): ownership follows the file.
    let s = household("pl-users-reload");
    let r = s.call_as(PHONE, PHONE_PW, "createPlaylist?name=Phone").await.json();
    assert_eq!(r["playlist"]["owner"], "jim");
    std::fs::write(s.state.config.users_file.as_ref().unwrap(), format!("jim: {USER}\n")).unwrap();
    s.state.reload_logins();
    let r = s.call_as(PHONE, PHONE_PW, "createPlaylist?name=Phone").await.json();
    assert_eq!(r["playlist"]["owner"], PHONE, "no longer jim's: a user of its own");
}
