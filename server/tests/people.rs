//! Devices: `localbeat-server people` (what `sudo localbeat-people` and the
//! admin page run), against scratch files and a stand-in for the system.

use anyhow::{Result, bail};
use localbeat_server::config::{Config, user_names};
use localbeat_server::people::system::System;
use localbeat_server::people::{AddRequest, Devices, Paths};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Keys from a counter, writers kept in memory, nothing else done.
#[derive(Default)]
struct Fake {
    n: Cell<u32>,
    writers: RefCell<BTreeSet<String>>,
    fail_writers: Cell<bool>,
    reloads: Cell<u32>,
    syncs: Cell<u32>,
    seen: RefCell<HashMap<String, u64>>,
}

impl System for Fake {
    fn genkey(&self) -> Result<String> {
        self.n.set(self.n.get() + 1);
        Ok(format!("priv{}", self.n.get()))
    }
    fn pubkey(&self, private_key: &str) -> Result<String> {
        Ok(format!("pub-{private_key}"))
    }
    fn genpsk(&self) -> Result<String> {
        self.n.set(self.n.get() + 1);
        Ok(format!("psk{}", self.n.get()))
    }
    fn sync_wg(&self) -> Result<()> {
        self.syncs.set(self.syncs.get() + 1);
        Ok(())
    }
    fn reload_server(&self) -> Result<()> {
        self.reloads.set(self.reloads.get() + 1);
        Ok(())
    }
    fn handshakes(&self) -> HashMap<String, u64> {
        self.seen.borrow().clone()
    }
    fn writers(&self, args: &[&str], stdin: Option<&str>) -> Result<String> {
        if self.fail_writers.get() && args[0] != "list" {
            bail!("not a valid SSH public key");
        }
        let mut w = self.writers.borrow_mut();
        match args {
            ["list"] => Ok(w.iter().map(|n| format!("{n}\tfrom 192.168.1.0/24\tSHA256:x\n")).collect()),
            ["add", name] => {
                assert!(stdin.unwrap().starts_with("ssh-ed25519 "));
                w.insert(name.to_string());
                Ok(String::new())
            }
            ["remove", name] => {
                if !w.remove(*name) {
                    bail!("no writer called {name}");
                }
                Ok(String::new())
            }
            _ => bail!("unexpected {args:?}"),
        }
    }
    fn share_with_server(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
}

struct Setup {
    _dir: tempfile::TempDir,
    d: Devices<Fake>,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    std::fs::write(p.join("wg0.conf"), "[Interface]\nAddress = 10.8.0.1/24\nListenPort = 51820\nPrivateKey = SERVERPRIV\n").unwrap();
    std::fs::write(p.join("endpoint"), "vpn.example.com\n").unwrap();
    let paths = Paths {
        wg_conf: p.join("wg0.conf"),
        endpoint_file: p.join("endpoint"),
        people_dir: p.join("people"),
        users_file: p.join("users"),
    };
    Setup { d: Devices { paths, sys: Fake::default() }, _dir: dir }
}

fn named(name: &str) -> AddRequest {
    AddRequest { name: Some(name.into()), ..Default::default() }
}

fn conf(s: &Setup) -> String {
    std::fs::read_to_string(&s.d.paths.wg_conf).unwrap()
}

const SSH: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwnOwn studio";

#[test]
fn add_a_phone() {
    let s = setup();
    let a = s.d.add(&named("sam-pixel")).unwrap();
    assert_eq!(a.name, "sam-pixel");
    assert_eq!(a.tunnel.address, "10.8.0.2/32");
    assert_eq!(a.tunnel.endpoint, "vpn.example.com:51820");
    assert_eq!(a.tunnel.server_key, "pub-SERVERPRIV");
    assert!(a.wireguard.starts_with("[Interface]\nAddress = 10.8.0.2/32\nPrivateKey = priv1\n\n[Peer]\nPublicKey = pub-SERVERPRIV\n"));
    assert!(a.wireguard.ends_with("Endpoint = vpn.example.com:51820\nAllowedIPs = 10.8.0.1/32"));
    let secret = std::fs::read_to_string(s.d.paths.people_dir.join("sam-pixel")).unwrap();
    assert_eq!(secret.trim(), a.login.secret);
    assert!(a.login.secret.len() == 24 && a.login.secret.chars().all(|c| c.is_ascii_alphanumeric()));
    assert!(a.login.link.ends_with(&format!("&user=sam-pixel&secret={}", a.login.secret)));
    assert!(conf(&s).contains("# person: sam-pixel\n# added "));
    assert!(s.d.sys.syncs.get() >= 1 && s.d.sys.reloads.get() >= 1, "tunnel synced, server reloaded");
    assert!(!a.writer);

    let b = s.d.add(&named("other")).unwrap();
    assert_eq!(b.tunnel.address, "10.8.0.3/32", "next free address");
    s.d.remove("sam-pixel").unwrap();
    assert_eq!(s.d.add(&named("third")).unwrap().tunnel.address, "10.8.0.2/32", "a freed address is reused");
}

#[test]
fn refused() {
    let s = setup();
    s.d.add(&named("sam")).unwrap();
    let err = |r: AddRequest| s.d.add(&r).unwrap_err().to_string();
    assert!(err(named("sam")).contains("already there"));
    assert!(err(named("Sam Pixel")).starts_with("name:"));
    assert!(err(AddRequest { user: Some("Bad User".into()), ..named("x") }).starts_with("name:"));
    assert!(err(AddRequest { public_key: Some("nope".into()), ..named("x") }).contains("not a WireGuard public key"));
    std::fs::remove_file(&s.d.paths.endpoint_file).unwrap();
    assert!(err(named("x")).contains("no endpoint yet"));
    assert!(s.d.remove("nobody").unwrap_err().to_string().contains("no one called nobody"));
    assert!(s.d.set_user("nobody", "jim").unwrap_err().to_string().contains("no device called nobody"));
}

#[test]
fn its_own_keys_and_the_home_endpoint() {
    let s = setup();
    std::fs::remove_file(&s.d.paths.endpoint_file).unwrap();
    let key = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    let req = AddRequest { public_key: Some(key.into()), lan_endpoint: Some("192.168.1.10:51820".into()), ..named("studio") };
    let a = s.d.add(&req).unwrap();
    assert!(!a.wireguard.contains("PrivateKey"), "its private key never comes here");
    assert_eq!(a.tunnel.endpoint, "192.168.1.10:51820");
    assert_eq!(a.tunnel.endpoint_public, None);
    assert!(conf(&s).contains(&format!("PublicKey = {key}")));
    let again = AddRequest { name: Some("other".into()), ..req };
    assert!(s.d.add(&again).unwrap_err().to_string().contains("already in use"));
}

#[test]
fn users_and_their_devices() {
    let s = setup();
    std::fs::write(&s.d.paths.users_file, "# who owns what\njim: old-phone  # Jim's\n").unwrap();
    s.d.add(&AddRequest { user: Some("jim".into()), ..named("jim-pixel") }).unwrap();
    s.d.add(&named("loner")).unwrap();
    let list = s.d.list().unwrap();
    assert_eq!(list.iter().map(|d| (d.name.as_str(), d.user.as_deref())).collect::<Vec<_>>(),
               [("jim-pixel", Some("jim")), ("loner", None)]);
    assert_eq!(s.d.users().unwrap(), ["jim", "loner"], "a device not listed is a user of its own");
    s.d.set_user("loner", "sam").unwrap();
    assert_eq!(s.d.users().unwrap(), ["jim", "sam"]);
    let text = std::fs::read_to_string(&s.d.paths.users_file).unwrap();
    assert_eq!(text, "# who owns what\njim: old-phone jim-pixel  # Jim's\nsam: loner\n", "comments kept");
    s.d.remove("loner").unwrap();
    assert!(!std::fs::read_to_string(&s.d.paths.users_file).unwrap().contains("sam"));
}

/// The server reads what the tool writes: same users, same owners.
#[test]
fn the_server_agrees() {
    let s = setup();
    s.d.add(&AddRequest { user: Some("jim".into()), ..named("jim-pixel") }).unwrap();
    s.d.add(&AddRequest { user: Some("jim".into()), ..named("jim-laptop") }).unwrap();
    s.d.add(&named("guest")).unwrap();
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        music: Some("/srv/music".into()),
        libraries: vec![],
        cache: "/tmp/c".into(),
        workers: None,
        rescan_minutes: 10,
        users: vec![],
        people: Some(s.d.paths.people_dir.clone()),
        users_file: Some(s.d.paths.users_file.clone()),
        playlists: None,
        kept: None,
    };
    let logins = config.logins();
    let owners = config.users();
    assert_eq!(logins.len(), 3, "every login read by the server");
    assert_eq!(user_names(&owners, logins.iter().map(|l| l.name.as_str())), s.d.users().unwrap());
    assert_eq!(owners["jim-laptop"], "jim");
}

#[test]
fn new_login_keeps_the_tunnel() {
    let s = setup();
    let a = s.d.add(&named("sam")).unwrap();
    let before = conf(&s);
    let l = s.d.login("sam").unwrap();
    assert_ne!(l.secret, a.login.secret);
    assert_eq!(std::fs::read_to_string(s.d.paths.people_dir.join("sam")).unwrap().trim(), l.secret);
    assert_eq!(conf(&s), before);
    // A home-only device: a login, no tunnel.
    s.d.login("home-pc").unwrap();
    let d = s.d.list().unwrap().into_iter().find(|d| d.name == "home-pc").unwrap();
    assert!(d.login && d.address.is_none());
}

#[test]
fn writer_key_comes_and_goes_with_the_device() {
    let s = setup();
    let a = s.d.add(&AddRequest { writer_key: Some(SSH.into()), ..named("jim-laptop") }).unwrap();
    assert!(a.writer);
    assert!(s.d.list().unwrap()[0].writer);
    s.d.remove("jim-laptop").unwrap();
    assert!(s.d.sys.writers.borrow().is_empty(), "removing the device removes its writer key");
    assert!(!conf(&s).contains("jim-laptop"));
    assert!(!s.d.paths.people_dir.join("jim-laptop").exists());
}

#[test]
fn a_failed_writer_key_undoes_the_device() {
    let s = setup();
    s.d.sys.fail_writers.set(true);
    let req = AddRequest { user: Some("jim".into()), writer_key: Some(SSH.into()), ..named("jim-laptop") };
    let err = s.d.add(&req).unwrap_err();
    assert!(format!("{err:#}").contains("couldn't add writer key: not a valid SSH public key"), "{err:#}");
    assert!(!conf(&s).contains("jim-laptop"), "tunnel taken away");
    assert!(!s.d.paths.people_dir.join("jim-laptop").exists(), "login taken away");
    assert!(!std::fs::read_to_string(&s.d.paths.users_file).unwrap_or_default().contains("jim-laptop"), "user taken away");
    s.d.sys.fail_writers.set(false);
    s.d.add(&req).unwrap();
}

#[test]
fn a_failed_writer_removal_changes_nothing() {
    let s = setup();
    s.d.add(&AddRequest { writer_key: Some(SSH.into()), ..named("jim-laptop") }).unwrap();
    s.d.sys.fail_writers.set(true);
    assert!(format!("{:#}", s.d.remove("jim-laptop").unwrap_err()).contains("writer key"));
    assert!(conf(&s).contains("# person: jim-laptop"));
    assert!(s.d.paths.people_dir.join("jim-laptop").exists());
}

#[test]
fn suggested_names() {
    let s = setup();
    let suggest = |text: &str, user: Option<&str>, phone: bool| {
        let req = AddRequest { suggest: Some(text.into()), user: user.map(String::from), phone, ..Default::default() };
        s.d.add(&req).unwrap().name
    };
    assert_eq!(suggest("Pixel 9", Some("sarah"), true), "sarah-pixel-9");
    assert_eq!(suggest("Pixel 9", Some("sarah"), true), "sarah-pixel-9-2");
    assert_eq!(suggest("sarah-tablet", Some("sarah"), true), "sarah-tablet", "already starts with the user");
    assert_eq!(suggest("!!!", Some("sarah"), true), "sarah-phone");
    assert_eq!(suggest("", None, false), "computer");
    assert_eq!(suggest("Jim's Surface Laptop Studio Two Thousand", None, false), "jim-s-surface-laptop-studio-two");
    s.d.login("taken-pc").unwrap();
    assert_eq!(suggest("Taken PC", None, false), "taken-pc-2", "a login counts as taken");
}

#[test]
fn list_shows_when_a_tunnel_was_last_used() {
    let s = setup();
    s.d.add(&named("a")).unwrap();
    s.d.add(&named("b")).unwrap();
    let key_a = conf(&s).lines().find(|l| l.starts_with("PublicKey = pub-")).unwrap().trim_start_matches("PublicKey = ").to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    s.d.sys.seen.borrow_mut().insert(key_a, now - 300);
    let list = s.d.list().unwrap();
    assert!(list[0].last_seen_secs.is_some_and(|t| (299..=301).contains(&t)));
    assert_eq!(list[1].last_seen_secs, None);
    assert_eq!(list[0].address.as_deref(), Some("10.8.0.2"));
}

#[test]
fn bootstrap_tunnels() {
    let s = setup();
    s.d.add(&named("sam")).unwrap();
    let b = s.d.bootstrap_add("inv-abc123", Some("192.168.1.10:51820")).unwrap();
    assert_eq!(b.address, "10.8.250.2/32");
    assert_eq!(b.endpoint_public.as_deref(), Some("vpn.example.com:51820"));
    assert!(s.d.bootstrap_add("inv-abc123", None).is_err(), "only once");
    assert!(s.d.bootstrap_add("x", None).is_err(), "bad id");
    assert_eq!(s.d.list().unwrap().len(), 1, "not a device");
    assert_eq!(s.d.add(&named("next")).unwrap().tunnel.address, "10.8.0.3/32");
    s.d.bootstrap_remove("inv-abc123").unwrap();
    assert!(!conf(&s).contains("bootstrap"));
    s.d.bootstrap_remove("inv-abc123").unwrap();
    assert_eq!(s.d.list().unwrap().len(), 2, "devices untouched");
}

#[test]
fn dropin_directory_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let dropin = p.join("wg0.d");
    std::fs::create_dir_all(&dropin).unwrap();

    let iface_orig = "[Interface]\nAddress = 10.8.0.1/16\nListenPort = 51820\nPrivateKey = SERVERPRIV\n";
    let hc_key = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    let hc_orig = format!("# peer: kitchen\n# added 2026-12-12\n[Peer]\nPublicKey = {hc_key}\nPresharedKey = HCPSK\nAllowedIPs = 10.8.1.2/32\n");

    std::fs::write(dropin.join("00-interface.conf"), iface_orig).unwrap();
    std::fs::write(dropin.join("10-localbeat.conf"), "").unwrap();
    std::fs::write(dropin.join("20-homecontrol.conf"), &hc_orig).unwrap();
    std::fs::write(p.join("endpoint"), "vpn.example.com\n").unwrap();

    let paths = Paths {
        wg_conf: p.join("wg0.conf"),
        endpoint_file: p.join("endpoint"),
        people_dir: p.join("people"),
        users_file: p.join("users"),
    };
    let d = Devices { paths, sys: Fake::default() };

    let added = d.add(&named("sam-pixel")).unwrap();
    assert_eq!(added.tunnel.server_key, "pub-SERVERPRIV");
    assert_eq!(added.tunnel.address, "10.8.0.2/32");

    // Public key collision across drop-ins must be rejected.
    let dup = AddRequest { public_key: Some(hc_key.into()), ..named("other") };
    assert!(d.add(&dup).unwrap_err().to_string().contains("already in use"));

    // Bootstrap and removal touch only 10-localbeat.conf.
    let b = d.bootstrap_add("inv-drop1", None).unwrap();
    assert_eq!(b.address, "10.8.250.2/32");
    assert_eq!(b.server_key, "pub-SERVERPRIV");
    d.bootstrap_remove("inv-drop1").unwrap();
    d.remove("sam-pixel").unwrap();

    assert_eq!(std::fs::read_to_string(dropin.join("00-interface.conf")).unwrap(), iface_orig);
    assert_eq!(std::fs::read_to_string(dropin.join("20-homecontrol.conf")).unwrap(), hc_orig);
    let lb = std::fs::read_to_string(dropin.join("10-localbeat.conf")).unwrap();
    assert!(!lb.contains("sam-pixel") && !lb.contains("inv-drop1"));
    assert!(!p.join("wg0.conf").exists());
    assert!(d.sys.syncs.get() >= 4);
}
