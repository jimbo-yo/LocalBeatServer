//! The playlist rules through the playlists module itself (no HTTP, no
//! logins): who sees and changes what, all-or-nothing, indexes, sharing.
//! tests/playlists.rs covers the same over the Subsonic API.

mod common;

use localbeat_server::layout::Layout;
use localbeat_server::library::{Catalogue, scan};
use localbeat_server::playlists::{Edit, Error, Store};

const JIM: &str = "jim";
const SAM: &str = "sam";

fn users() -> Vec<String> {
    vec![JIM.into(), SAM.into(), "kim".into()]
}

fn ids(cat: &Catalogue, titles: &[&str]) -> Vec<String> {
    titles.iter().map(|t| cat.songs.values().find(|s| s.title == *t).unwrap_or_else(|| panic!("{t}")).id.clone()).collect()
}

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

fn titles(songs: &[&localbeat_server::library::Song]) -> Vec<String> {
    songs.iter().map(|s| s.title.clone()).collect()
}

#[test]
fn not_set_up() {
    let store = Store::open(None).unwrap();
    assert!(matches!(store.session(JIM, &Catalogue::default(), users()), Err(Error::NotSetUp)));
}

#[test]
fn who_sees_and_changes_what() {
    let cat = scan(&Layout::new(common::fixtures()), None);
    let store = Store::open(Some(&common::scratch("rules-who"))).unwrap();
    let songs = ids(&cat, &["Hunter", "Jóga"]);
    let mine = store.session(JIM, &cat, users()).unwrap().create(Some("Mine"), &refs(&songs), None).unwrap().playlist.id;
    let sams = {
        let mut s = store.session(SAM, &cat, users()).unwrap();
        s.create(Some("Sam's"), &[], None).unwrap();
        s.create(Some("Shared"), &[], Some(vec![JIM.into()])).unwrap().playlist.id
    };
    let jim = store.session(JIM, &cat, users()).unwrap();
    let names: Vec<String> = jim.list().iter().map(|v| v.playlist.name.clone()).collect();
    assert_eq!(names, ["Mine", "Shared"], "his first, then shared ones; Sam's own not shown");
    assert!(!jim.get(&mine).unwrap().readonly);
    assert!(jim.get(&sams).unwrap().readonly);
    drop(jim);
    let hidden = store_id_of(&store, &cat, SAM, "Sam's");
    let mut jim = store.session(JIM, &cat, users()).unwrap();
    assert!(matches!(jim.delete(&sams), Err(Error::NotOwner)));
    assert!(matches!(jim.edit(&sams, Edit { name: Some("x".into()), ..Default::default() }), Err(Error::NotOwner)));
    assert!(matches!(jim.get("p000000000000"), Err(Error::NotFound)));
    assert!(matches!(jim.get(&hidden), Err(Error::NotFound)), "not shared: as if it weren't there");
    assert!(matches!(jim.delete(&hidden), Err(Error::NotFound)));
    jim.delete(&mine).unwrap();
    assert!(matches!(jim.get(&mine), Err(Error::NotFound)));
}

fn store_id_of(store: &Store, cat: &Catalogue, user: &str, name: &str) -> String {
    store.session(user, cat, users()).unwrap().list().into_iter().find(|v| v.playlist.name == name).unwrap().playlist.id
}

#[test]
fn unknown_songs_or_users_change_nothing() {
    let cat = scan(&Layout::new(common::fixtures()), None);
    let store = Store::open(Some(&common::scratch("rules-all-or-nothing"))).unwrap();
    let mut s = store.session(JIM, &cat, users()).unwrap();
    let hunter = ids(&cat, &["Hunter"]);
    assert!(matches!(s.create(Some("A"), &["s-nope"], None), Err(Error::UnknownSong(id)) if id == "s-nope"));
    assert!(matches!(s.create(Some("A"), &refs(&hunter), Some(vec!["nobody".into()])), Err(Error::UnknownUser(u)) if u == "nobody"));
    assert!(matches!(s.create(Some("  "), &refs(&hunter), None), Err(Error::NoName)));
    assert!(s.list().is_empty(), "nothing made");
    let id = s.create(Some("A"), &refs(&hunter), None).unwrap().playlist.id;
    let edit = Edit { name: Some("B".into()), add: vec![hunter[0].clone(), "s-nope".into()], ..Default::default() };
    assert!(matches!(s.edit(&id, edit), Err(Error::UnknownSong(_))));
    assert!(matches!(s.edit(&id, Edit { remove: vec![0, 1], ..Default::default() }), Err(Error::BadIndex(1))));
    assert!(matches!(s.replace(&id, None, &refs(&hunter), Some(vec!["nobody".into()])), Err(Error::UnknownUser(_))));
    let v = s.get(&id).unwrap();
    assert_eq!((v.playlist.name.as_str(), titles(&v.songs)), ("A", vec!["Hunter".to_string()]), "unchanged");
}

#[test]
fn sharing_leaves_out_the_owner_and_repeats() {
    let cat = scan(&Layout::new(common::fixtures()), None);
    let store = Store::open(Some(&common::scratch("rules-sharing"))).unwrap();
    let mut s = store.session(JIM, &cat, users()).unwrap();
    let shared = vec![" sam".into(), JIM.into(), "kim".into(), "sam ".into(), "".into()];
    let v = s.create(Some("A"), &[], Some(shared)).unwrap();
    assert_eq!(v.playlist.shared_with, ["sam", "kim"]);
    let id = v.playlist.id;
    // Not given: kept; given empty: nobody.
    let v = s.replace(&id, Some("B"), &[], None).unwrap();
    assert_eq!(v.playlist.shared_with, ["sam", "kim"]);
    s.edit(&id, Edit { shared_with: Some(vec![]), ..Default::default() }).unwrap();
    assert!(s.get(&id).unwrap().playlist.shared_with.is_empty());
}

#[test]
fn replace_keeps_the_name_unless_given() {
    let cat = scan(&Layout::new(common::fixtures()), None);
    let store = Store::open(Some(&common::scratch("rules-replace"))).unwrap();
    let mut s = store.session(JIM, &cat, users()).unwrap();
    let id = s.create(Some("Road"), &refs(&ids(&cat, &["Hunter", "Jóga"])), None).unwrap().playlist.id;
    let v = s.replace(&id, None, &refs(&ids(&cat, &["Jóga", "Hunter"])), None).unwrap();
    assert_eq!((v.playlist.name.as_str(), titles(&v.songs)), ("Road", vec!["Jóga".to_string(), "Hunter".to_string()]));
    let v = s.replace(&id, Some(" "), &[], None).unwrap();
    assert_eq!((v.playlist.name.as_str(), v.songs.len()), ("Road", 0), "blank name ignored; no songs given: emptied");
}

/// Indexes count the songs shown: a missing entry (its file gone) is skipped.
#[test]
fn indexes_count_the_songs_shown() {
    let root = common::scratch("rules-index-lib");
    common::make_fixtures(&root);
    let layout = Layout::new(&root);
    let first = scan(&layout, None);
    let store = Store::open(Some(&common::scratch("rules-index"))).unwrap();
    let songs = ids(&first, &["Hunter", "Jóga", "Hello"]);
    let id = store.session(JIM, &first, users()).unwrap().create(Some("A"), &refs(&songs), None).unwrap().playlist.id;
    let joga = first.songs[&songs[1]].path.clone();
    std::fs::remove_file(&joga).unwrap();
    let cat = scan(&layout, Some(&first));
    let mut s = store.session(JIM, &cat, users()).unwrap();
    let v = s.get(&id).unwrap();
    assert_eq!((titles(&v.songs), v.missing), (vec!["Hunter".to_string(), "Hello".to_string()], 1));
    // Index 1 is Hello (shown second), not the missing Jóga.
    let v = s.edit(&id, Edit { remove: vec![1], ..Default::default() }).unwrap();
    assert_eq!((titles(&v.songs), v.missing), (vec!["Hunter".to_string()], 1), "the missing entry stays in the file");
}
