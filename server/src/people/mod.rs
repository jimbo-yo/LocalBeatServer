//! The devices that can use the server (see GLOSSARY.md): for each, a tunnel
//! (WireGuard peer), a login, the user it belongs to and, for an admin
//! computer, a writer key. `localbeat-server people …`, run as
//! `sudo localbeat-people …` (host/localbeat-people) and by the admin page,
//! is the one place devices are added, changed, listed and removed
//! (docs/adr/0002-device-lifecycle-in-the-server-binary.md).
//!
//! Files (environment variables for tests): WG_CONF (/etc/wireguard/wg0.conf),
//! ENDPOINT_FILE (/etc/localbeat/wireguard-endpoint), PEOPLE_DIR
//! (/etc/localbeat/people: a login per device, root:localbeat 640), USERS_FILE
//! (/etc/localbeat/users). The system itself (keys, the running tunnel, the
//! server's reload, writer keys) goes through [system::System].

pub mod system;
pub mod users;
pub mod wg;

use crate::config::{parse_users, user_names, valid_name};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use system::System;

pub const SERVER_IP: &str = "10.8.0.1";
const NET: &str = "10.8.0";
const BOOTSTRAP_NET: &str = "10.8.250";
const PORT: u16 = 51820;
pub const SERVER_URL: &str = "http://10.8.0.1:4533";
const NAME_RULE: &str = "name: lowercase letters, digits and -, e.g. my-phone";

/// Where the files are.
#[derive(Debug, Clone)]
pub struct Paths {
    pub wg_conf: PathBuf,
    pub endpoint_file: PathBuf,
    pub people_dir: PathBuf,
    pub users_file: PathBuf,
}

impl Paths {
    pub fn from_env() -> Paths {
        let var = |k: &str, d: &str| std::env::var_os(k).map(PathBuf::from).unwrap_or_else(|| d.into());
        Paths {
            wg_conf: var("WG_CONF", "/etc/wireguard/wg0.conf"),
            endpoint_file: var("ENDPOINT_FILE", "/etc/localbeat/wireguard-endpoint"),
            people_dir: var("PEOPLE_DIR", "/etc/localbeat/people"),
            users_file: var("USERS_FILE", "/etc/localbeat/users"),
        }
    }

    pub fn dropin_dir(&self) -> Option<PathBuf> {
        wg::dropin_dir(&self.wg_conf)
    }

    pub fn dropin_active(&self) -> bool {
        self.dropin_dir().is_some_and(|d| d.join("10-localbeat.conf").is_file())
    }

    pub fn peer_conf_path(&self) -> PathBuf {
        if self.dropin_active() {
            if let Some(dir) = self.dropin_dir() {
                return dir.join("10-localbeat.conf");
            }
        }
        self.wg_conf.clone()
    }

    pub fn interface_conf_path(&self) -> PathBuf {
        if self.dropin_active() {
            if let Some(dir) = self.dropin_dir() {
                return dir.join("00-interface.conf");
            }
        }
        self.wg_conf.clone()
    }
}

/// What to add.
#[derive(Debug, Default, Clone)]
pub struct AddRequest {
    /// This exact name…
    pub name: Option<String>,
    /// …or one made from this (Studio's computer name, a phone model): free,
    /// valid, starting with the user's name.
    pub suggest: Option<String>,
    /// For a suggested name that comes out empty: "phone", else "computer".
    pub phone: bool,
    pub user: Option<String>,
    /// The home's DNS name, kept for next time.
    pub endpoint: Option<String>,
    /// "192.168.1.10:51820", for devices joining at home.
    pub lan_endpoint: Option<String>,
    /// The device made its own WireGuard keys: only its public key comes here.
    pub public_key: Option<String>,
    /// An admin computer's SSH public key (`localbeat-writers add`).
    pub writer_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Tunnel {
    pub address: String,
    pub server_key: String,
    pub preshared_key: String,
    pub endpoint: String,
    pub endpoint_public: Option<String>,
    pub endpoint_lan: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Login {
    pub secret: String,
    /// localbeat://connect?server=…&user=…&secret=…
    pub link: String,
}

#[derive(Debug, Clone)]
pub struct Added {
    pub name: String,
    pub user: Option<String>,
    /// The device's WireGuard config (with its private key unless it made its own).
    pub wireguard: String,
    pub tunnel: Tunnel,
    pub login: Login,
    pub writer: bool,
}

/// A device, as listed.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub name: String,
    /// Its tunnel address, if it has a tunnel.
    pub address: Option<String>,
    /// Seconds since it last connected through the tunnel.
    pub last_seen_secs: Option<u64>,
    pub login: bool,
    pub user: Option<String>,
    pub writer: bool,
}

#[derive(Debug, Clone)]
pub struct Bootstrap {
    pub address: String,
    pub private_key: String,
    pub preshared_key: String,
    pub server_key: String,
    pub endpoint_public: Option<String>,
    pub endpoint_lan: Option<String>,
}

pub struct Devices<S: System> {
    pub paths: Paths,
    pub sys: S,
}

fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// Writes through a hidden temporary file in the same folder (the server
/// skips hidden files), private until `then` shares it, then renamed.
fn write_file(path: &Path, text: &str, then: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut f = open.open(&tmp).with_context(|| tmp.display().to_string())?;
        std::io::Write::write_all(&mut f, text.as_bytes())?;
        f.sync_all()?;
    }
    then(&tmp)?;
    std::fs::rename(&tmp, path).with_context(|| path.display().to_string())
}

/// A random login secret: 24 letters and digits.
fn new_secret() -> Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom").context("/dev/urandom")?;
    let mut secret = String::new();
    let mut buf = [0u8; 256];
    while secret.len() < 24 {
        f.read_exact(&mut buf)?;
        secret.extend(buf.iter().map(|&b| b as char).filter(char::is_ascii_alphanumeric).take(24 - secret.len()));
    }
    Ok(secret)
}

fn link(name: &str, secret: &str) -> String {
    let server = SERVER_URL.replace(':', "%3A").replace('/', "%2F");
    format!("localbeat://connect?server={server}&user={name}&secret={secret}")
}

/// A device name from free text: lowercase, runs of anything else as one -.
fn slug(raw: &str) -> String {
    let mut s = String::new();
    for c in raw.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    s.trim_matches('-').chars().take(31).collect()
}

fn check_name(name: &str) -> Result<()> {
    if !valid_name(name) {
        bail!("{NAME_RULE}");
    }
    Ok(())
}

fn valid_bootstrap_id(id: &str) -> bool {
    (4..=40).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl<S: System> Devices<S> {
    fn conf(&self) -> Result<String> {
        let path = self.paths.peer_conf_path();
        std::fs::read_to_string(&path)
            .with_context(|| format!("{} not found: run host/setup.sh first", path.display()))
    }

    fn write_conf(&self, text: &str) -> Result<()> {
        write_file(&self.paths.peer_conf_path(), text, |_| Ok(()))?;
        self.sys.sync_wg()
    }

    fn server_key(&self, conf: &str) -> Result<String> {
        if self.paths.dropin_active() {
            let iface_path = self.paths.interface_conf_path();
            let iface_conf = std::fs::read_to_string(&iface_path)
                .with_context(|| format!("{} not found", iface_path.display()))?;
            let private = wg::server_private_key(&iface_conf)
                .with_context(|| format!("{} has no PrivateKey", iface_path.display()))?;
            return self.sys.pubkey(private);
        }
        let private = wg::server_private_key(conf).context("wg0.conf has no PrivateKey")?;
        self.sys.pubkey(private)
    }

    fn key_in_use_anywhere(&self, conf: &str, key: &str) -> Result<bool> {
        if wg::key_in_use(conf, key) {
            return Ok(true);
        }
        if self.paths.dropin_active() {
            if let Some(dir) = self.paths.dropin_dir() {
                for entry in std::fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
                    let entry = entry?;
                    let path = entry.path();
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with('.') || !name.ends_with(".conf") || !path.is_file() {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path)
                        .with_context(|| path.display().to_string())?;
                    if wg::key_in_use(&text, key) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn has_login(&self, name: &str) -> bool {
        self.paths.people_dir.join(name).is_file()
    }

    /// Names with a login (files in the people folder).
    fn logins(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.paths.people_dir)
            .map(|d| {
                d.flatten()
                    .filter(|e| e.path().is_file())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| !n.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn owners(&self) -> Result<HashMap<String, String>> {
        Ok(parse_users(&read(&self.paths.users_file)?, &self.paths.users_file.display().to_string()))
    }

    /// Every device name in use: tunnels and logins.
    fn taken(&self, conf: &str) -> BTreeSet<String> {
        wg::persons(conf).into_iter().map(|p| p.name).chain(self.logins()).collect()
    }

    fn writer_names(&self) -> BTreeSet<String> {
        match self.sys.writers(&["list"], None) {
            Ok(out) => out.lines().filter_map(|l| l.split('\t').next()).filter(|n| !n.is_empty()).map(String::from).collect(),
            Err(e) => {
                eprintln!("localbeat-people: couldn't list writer keys: {e}");
                BTreeSet::new()
            }
        }
    }

    /// Puts `device` under `user` (None: under no one) in the users file.
    fn set_owner(&self, device: &str, user: Option<&str>) -> Result<()> {
        let old = read(&self.paths.users_file)?;
        let base = if old.is_empty() { format!("{}\n", users::HEADER) } else { old };
        write_file(&self.paths.users_file, &users::set_owner(&base, device, user), |tmp| self.sys.share_with_server(tmp))
    }

    fn make_login(&self, name: &str) -> Result<Login> {
        let secret = new_secret()?;
        write_file(&self.paths.people_dir.join(name), &format!("{secret}\n"), |tmp| self.sys.share_with_server(tmp))?;
        Ok(Login { link: link(name, &secret), secret })
    }

    /// A free name from a suggestion (see [AddRequest::suggest]).
    fn pick_name(&self, conf: &str, suggested: &str, user: Option<&str>, phone: bool) -> String {
        let fallback = if phone { "phone" } else { "computer" };
        let mut base = slug(suggested);
        if base.is_empty() {
            base = fallback.into();
        }
        if let Some(u) = user {
            if base != u && !base.starts_with(&format!("{u}-")) {
                base = format!("{u}-{base}").chars().take(31).collect::<String>().trim_end_matches('-').to_string();
            }
        }
        let taken = self.taken(conf);
        if !taken.contains(&base) {
            return base;
        }
        for n in 2..1000 {
            let suffix = format!("-{n}");
            let cut: String = base.chars().take(31 - suffix.len()).collect();
            let candidate = format!("{}{suffix}", cut.trim_end_matches('-'));
            if !taken.contains(&candidate) {
                return candidate;
            }
        }
        format!("{fallback}-{}", &new_secret().unwrap_or_default().to_lowercase()[..6])
    }

    /// Adds a device: tunnel, user, login and writer key. If a part fails, the
    /// parts already made are taken away again.
    pub fn add(&self, req: &AddRequest) -> Result<Added> {
        let conf = self.conf()?;
        if let Some(user) = &req.user {
            check_name(user)?;
        }
        let name = match (&req.name, &req.suggest) {
            (Some(name), _) => name.clone(),
            (None, Some(s)) => self.pick_name(&conf, s, req.user.as_deref(), req.phone),
            (None, None) => bail!("add: a NAME or --suggest TEXT"),
        };
        check_name(&name)?;
        if let Some(key) = &req.public_key {
            if !wg::is_key(key) {
                bail!("not a WireGuard public key");
            }
            if self.key_in_use_anywhere(&conf, key)? {
                bail!("that WireGuard key is already in use");
            }
        }
        if wg::has_person(&conf, &name) {
            bail!("{name} is already there (remove them first to make new keys)");
        }
        if let Some(endpoint) = &req.endpoint {
            write_file(&self.paths.endpoint_file, &format!("{endpoint}\n"), |tmp| system::set_mode(tmp, 0o644))?;
        }
        let endpoint = read(&self.paths.endpoint_file)?.trim().to_string();
        if endpoint.is_empty() && req.lan_endpoint.is_none() {
            bail!("no endpoint yet: add --endpoint HOST (the home's DNS name)");
        }
        let address = wg::free_address(&conf, NET).context("no free tunnel address left")?;
        let (private, public) = match &req.public_key {
            Some(key) => (None, key.clone()),
            None => {
                let private = self.sys.genkey()?;
                let public = self.sys.pubkey(&private)?;
                (Some(private), public)
            }
        };
        let psk = self.sys.genpsk()?;
        let server_key = self.server_key(&conf)?;

        let block = wg::person_block(&name, &crate::clock::now().date(), &public, &psk, &address);
        self.write_conf(&format!("{conf}{block}"))?;
        let rest = || -> Result<(Login, bool)> {
            if let Some(user) = &req.user {
                self.set_owner(&name, Some(user))?;
            }
            let login = self.make_login(&name)?;
            let writer = match &req.writer_key {
                Some(key) => {
                    self.sys.writers(&["add", &name], Some(&format!("{}\n", key.trim()))).context("couldn't add writer key")?;
                    true
                }
                None => false,
            };
            Ok((login, writer))
        };
        let (login, writer) = match rest() {
            Ok(done) => done,
            Err(e) => {
                let _ = self.take_away(&name);
                return Err(e);
            }
        };
        self.sys.reload_server()?;

        let endpoint_public = (!endpoint.is_empty()).then(|| format!("{endpoint}:{PORT}"));
        let tunnel_endpoint = endpoint_public.clone().or_else(|| req.lan_endpoint.clone()).unwrap_or_default();
        let private_line = private.map(|k| format!("PrivateKey = {k}\n")).unwrap_or_default();
        let wireguard = format!(
            "[Interface]\nAddress = {address}/32\n{private_line}\n[Peer]\nPublicKey = {server_key}\nPresharedKey = {psk}\nEndpoint = {tunnel_endpoint}\nAllowedIPs = {SERVER_IP}/32"
        );
        Ok(Added {
            name,
            user: req.user.clone(),
            wireguard,
            tunnel: Tunnel {
                address: format!("{address}/32"),
                server_key,
                preshared_key: psk,
                endpoint: tunnel_endpoint,
                endpoint_public,
                endpoint_lan: req.lan_endpoint.clone(),
            },
            login,
            writer,
        })
    }

    /// Tunnel, login and user gone (not the writer key).
    fn take_away(&self, name: &str) -> Result<()> {
        let conf = self.conf()?;
        if wg::has_person(&conf, name) {
            self.write_conf(&wg::drop_block(&conf, &format!("# person: {name}")))?;
        }
        if self.has_login(name) {
            std::fs::remove_file(self.paths.people_dir.join(name))?;
        }
        if self.owners()?.contains_key(name) {
            self.set_owner(name, None)?;
        }
        self.sys.reload_server()
    }

    /// A new login (the old secret stops working); the tunnel stays.
    pub fn login(&self, name: &str) -> Result<Login> {
        check_name(name)?;
        self.conf()?;
        let login = self.make_login(name)?;
        self.sys.reload_server()?;
        Ok(login)
    }

    pub fn had_login(&self, name: &str) -> bool {
        self.has_login(name)
    }

    /// Makes `name` one of `user`'s devices.
    pub fn set_user(&self, name: &str, user: &str) -> Result<()> {
        check_name(name)?;
        check_name(user)?;
        let conf = self.conf()?;
        if !wg::has_person(&conf, name) && !self.has_login(name) {
            bail!("no device called {name} (see: localbeat-people list)");
        }
        self.set_owner(name, Some(user))?;
        self.sys.reload_server()
    }

    /// Takes a device away completely: writer key first (if that fails,
    /// nothing has changed), then tunnel, login and user.
    pub fn remove(&self, name: &str) -> Result<()> {
        let conf = self.conf()?;
        if !wg::has_person(&conf, name) && !self.has_login(name) {
            bail!("no one called {name} (see: localbeat-people list)");
        }
        if self.writer_names().contains(name) {
            self.sys.writers(&["remove", name], None).with_context(|| format!("couldn't remove {name}'s writer key"))?;
        }
        self.take_away(name)
    }

    /// Every device: those with a tunnel (in wg0.conf's order), then those
    /// with only a login.
    pub fn list(&self) -> Result<Vec<Device>> {
        let conf = self.conf()?;
        let owners = self.owners()?;
        let writers = self.writer_names();
        let seen = self.sys.handshakes();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let device = |name: String, address: Option<String>, last_seen_secs: Option<u64>| Device {
            login: self.has_login(&name),
            user: owners.get(&name).cloned(),
            writer: writers.contains(&name),
            name,
            address,
            last_seen_secs,
        };
        let persons = wg::persons(&conf);
        let mut out: Vec<Device> = persons
            .iter()
            .map(|p| {
                let last = seen.get(&p.public_key).copied().filter(|&t| t > 0).map(|t| now.saturating_sub(t));
                let address = p.allowed_ips.strip_suffix("/32").unwrap_or(&p.allowed_ips).to_string();
                device(p.name.clone(), Some(address), last)
            })
            .collect();
        for name in self.logins() {
            if !persons.iter().any(|p| p.name == name) {
                out.push(device(name, None, None));
            }
        }
        Ok(out)
    }

    /// Every user (the server's definition, [crate::config::user_names]).
    pub fn users(&self) -> Result<Vec<String>> {
        let logins = self.logins();
        Ok(user_names(&self.owners()?, logins.iter().map(String::as_str)))
    }

    /// A single-use tunnel in 10.8.250.0/24 for claiming an invite.
    pub fn bootstrap_add(&self, id: &str, lan_endpoint: Option<&str>) -> Result<Bootstrap> {
        if !valid_bootstrap_id(id) {
            bail!("bad bootstrap id");
        }
        let conf = self.conf()?;
        if wg::has_bootstrap(&conf, id) {
            bail!("bootstrap {id} already exists");
        }
        let endpoint = read(&self.paths.endpoint_file)?.trim().to_string();
        if endpoint.is_empty() && lan_endpoint.is_none() {
            bail!("no endpoint yet: set {} or pass --lan-endpoint", self.paths.endpoint_file.display());
        }
        let address = wg::free_address(&conf, BOOTSTRAP_NET).context("no free bootstrap tunnel address left")?;
        let private_key = self.sys.genkey()?;
        let public = self.sys.pubkey(&private_key)?;
        let preshared_key = self.sys.genpsk()?;
        let server_key = self.server_key(&conf)?;
        self.write_conf(&format!("{conf}{}", wg::bootstrap_block(id, &public, &preshared_key, &address)))?;
        Ok(Bootstrap {
            address: format!("{address}/32"),
            private_key,
            preshared_key,
            server_key,
            endpoint_public: (!endpoint.is_empty()).then(|| format!("{endpoint}:{PORT}")),
            endpoint_lan: lan_endpoint.map(String::from),
        })
    }

    pub fn bootstrap_remove(&self, id: &str) -> Result<()> {
        if !valid_bootstrap_id(id) {
            bail!("bad bootstrap id");
        }
        let conf = self.conf()?;
        if wg::has_bootstrap(&conf, id) {
            self.write_conf(&wg::drop_block(&conf, &format!("# bootstrap: {id}")))?;
        }
        Ok(())
    }
}

// ---- the command line ----

const USAGE: &str = "usage:
  localbeat-people add NAME|--suggest TEXT [--phone] [--user USER] [--endpoint HOST] [--lan-endpoint HOST:PORT] [--public-key KEY] [--writer-key -] [--json]
  localbeat-people bootstrap-add ID [--lan-endpoint HOST:PORT]
  localbeat-people bootstrap-remove ID
  localbeat-people login NAME [--json]
  localbeat-people user NAME USER
  localbeat-people remove NAME
  localbeat-people list [--json]
  localbeat-people users [--json]";

fn tunnel_json(t: &Tunnel) -> Value {
    json!({
        "address": t.address, "server_key": t.server_key, "preshared_key": t.preshared_key,
        "endpoint": t.endpoint, "endpoint_public": t.endpoint_public, "endpoint_lan": t.endpoint_lan,
        "allowed_ips": format!("{SERVER_IP}/32"),
    })
}

fn login_json(name: &str, wireguard: &str, tunnel: Value, login: &Login, user: Option<&str>, writer: bool) -> Value {
    json!({
        "name": name, "wireguard": wireguard, "tunnel": tunnel, "link": login.link,
        "server": SERVER_URL, "secret": login.secret, "user": user, "writer": writer,
    })
}

fn show_qr(text: &str) -> Result<()> {
    if std::env::var_os("PRINT_CONFIG").is_some_and(|v| !v.is_empty()) {
        println!("{text}");
        return Ok(());
    }
    let mut child = std::process::Command::new("qrencode")
        .args(["-t", "ansiutf8"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .context("running qrencode")?;
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), format!("{text}\n").as_bytes())?;
    child.wait()?;
    Ok(())
}

fn print_login(name: &str, login: &Login) -> Result<()> {
    println!();
    println!("LocalBeat login for {name}. This QR code is for LocalBeat, NOT the WireGuard");
    println!("app: scan it with the phone's camera (once LocalBeat can open such links),");
    println!("or type it in LocalBeat's Settings -> Music server:");
    println!("  address  {SERVER_URL}");
    println!("  user     {name}");
    println!("  secret   {}", login.secret);
    println!();
    show_qr(&login.link)
}

fn print_list(devices: &[Device]) {
    for d in devices {
        let tunnel = match (&d.address, d.last_seen_secs) {
            (None, _) => "no tunnel".to_string(),
            (Some(a), None) => format!("{a}, never connected"),
            (Some(a), Some(s)) => format!("{a}, last seen {} min ago", s / 60),
        };
        let login = if d.login { "login".to_string() } else { format!("no login (localbeat-people login {})", d.name) };
        let user = d.user.as_ref().map(|u| format!("user {u}")).unwrap_or_default();
        println!("{:<16} {:<14} {:<34} {}", d.name, user, tunnel, login);
    }
}

/// Takes the value after a flag.
fn value(args: &mut std::slice::Iter<'_, String>, flag: &str) -> Result<String> {
    args.next().cloned().with_context(|| format!("{flag} needs a value"))
}

fn run_cli<S: System>(devices: &Devices<S>, args: &[String]) -> Result<()> {
    let json = args.iter().any(|a| a == "--json");
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--json").collect();
    match words.as_slice() {
        ["add", rest @ ..] => {
            let mut req = AddRequest::default();
            let rest: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--suggest" => req.suggest = Some(value(&mut it, a)?),
                    "--phone" => req.phone = true,
                    "--user" => req.user = Some(value(&mut it, a)?),
                    "--endpoint" => req.endpoint = Some(value(&mut it, a)?),
                    "--lan-endpoint" => req.lan_endpoint = Some(value(&mut it, a)?),
                    "--public-key" => req.public_key = Some(value(&mut it, a)?),
                    "--writer-key" => {
                        let from = value(&mut it, a)?;
                        if from != "-" {
                            bail!("--writer-key -: the SSH public key on stdin");
                        }
                        let mut key = String::new();
                        std::io::Read::read_to_string(&mut std::io::Read::take(std::io::stdin(), 16384), &mut key)?;
                        req.writer_key = Some(key);
                    }
                    flag if flag.starts_with("--") => bail!("{USAGE}"),
                    name if req.name.is_none() => req.name = Some(name.to_string()),
                    _ => bail!("{USAGE}"),
                }
            }
            let added = devices.add(&req)?;
            if json {
                let tunnel = tunnel_json(&added.tunnel);
                println!("{}", login_json(&added.name, &added.wireguard, tunnel, &added.login, added.user.as_deref(), added.writer));
                return Ok(());
            }
            println!();
            println!("1 of 2. Added {} at {}. In the WireGuard app: + -> Scan from QR code.", added.name, added.tunnel.address.trim_end_matches("/32"));
            println!("This QR holds {}'s private key: scan it now, don't photograph or send it.", added.name);
            println!();
            show_qr(&added.wireguard)?;
            println!();
            println!("Then in the app: name the tunnel, Edit -> Applications: include LocalBeat only;");
            println!("Android Settings -> Network -> VPN -> the tunnel: Always-on VPN.");
            println!();
            println!("2 of 2.");
            print_login(&added.name, &added.login)
        }
        ["login", name] => {
            let had = devices.had_login(name);
            let login = devices.login(name)?;
            if json {
                println!("{}", login_json(name, "", Value::Null, &login, None, false));
                return Ok(());
            }
            if had {
                println!("Replacing {name}'s login: the old secret stops working.");
            }
            print_login(name, &login)
        }
        ["user", name, user] => {
            devices.set_user(name, user)?;
            println!("{name} is now {user}'s device: it shares {user}'s playlists.");
            Ok(())
        }
        ["remove", name] => {
            devices.remove(name)?;
            println!("Removed {name}: their phone can no longer connect or log in.");
            Ok(())
        }
        ["list"] => {
            let list = devices.list()?;
            if json {
                let rows: Vec<Value> = list
                    .iter()
                    .map(|d| json!({
                        "name": d.name, "address": d.address, "last_seen_secs": d.last_seen_secs,
                        "login": d.login, "user": d.user, "writer": d.writer,
                    }))
                    .collect();
                println!("{}", Value::Array(rows));
            } else {
                print_list(&list);
            }
            Ok(())
        }
        ["users"] => {
            let users = devices.users()?;
            if json {
                println!("{}", json!(users));
            } else {
                for u in users {
                    println!("{u}");
                }
            }
            Ok(())
        }
        ["bootstrap-add", id, rest @ ..] => {
            let lan = match rest {
                [] => None,
                ["--lan-endpoint", ep] => Some(*ep),
                _ => bail!("{USAGE}"),
            };
            let b = devices.bootstrap_add(id, lan)?;
            println!("{}", json!({
                "address": b.address, "private_key": b.private_key, "preshared_key": b.preshared_key,
                "server_key": b.server_key, "endpoint_public": b.endpoint_public, "endpoint_lan": b.endpoint_lan,
            }));
            Ok(())
        }
        ["bootstrap-remove", id] => devices.bootstrap_remove(id),
        _ => bail!("{USAGE}"),
    }
}

#[cfg(unix)]
fn may_run(sys: &system::Real) -> bool {
    // SAFETY: geteuid has no preconditions.
    !sys.sync || unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn may_run(_sys: &system::Real) -> bool {
    false
}

/// `localbeat-server people ARGS`: the exit code (messages already printed).
pub fn cli(args: &[String]) -> i32 {
    let devices = Devices { paths: Paths::from_env(), sys: system::Real::from_env() };
    if !may_run(&devices.sys) {
        eprintln!("localbeat-people: run with sudo");
        return 1;
    }
    match run_cli(&devices, args) {
        Ok(()) => 0,
        Err(e) if e.to_string().starts_with("usage:") => {
            eprintln!("{e}");
            2
        }
        Err(e) => {
            eprintln!("localbeat-people: {e:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("Pixel 9"), "pixel-9");
        assert_eq!(slug("  Jim's  Surface Pro! "), "jim-s-surface-pro");
        assert_eq!(slug("Ünïcode"), "n-code");
        assert_eq!(slug("!!!"), "");
        assert_eq!(slug(&"a".repeat(40)).len(), 31);
    }

    #[test]
    fn links() {
        assert_eq!(link("sam", "abc"), "localbeat://connect?server=http%3A%2F%2F10.8.0.1%3A4533&user=sam&secret=abc");
    }
}
