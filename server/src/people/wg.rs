//! The WireGuard settings file (/etc/wireguard/wg0.conf): one [Interface],
//! then a [Peer] block per device, each after a `# person: NAME` line, and
//! per bootstrap tunnel after `# bootstrap: ID`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Sibling drop-in directory for `wg0.conf` (e.g. `/etc/wireguard/wg0.d`).
pub fn dropin_dir(wg_conf: &Path) -> Option<PathBuf> {
    let parent = wg_conf.parent()?;
    let stem = wg_conf.file_stem()?.to_string_lossy();
    Some(parent.join(format!("{stem}.d")))
}

/// `key = value` with any spacing round the `=`.
fn setting<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?;
    let rest = rest.trim_start_matches(' ').strip_prefix('=')?;
    Some(rest.trim())
}

pub fn has_person(conf: &str, name: &str) -> bool {
    conf.lines().any(|l| l == format!("# person: {name}"))
}

pub fn has_bootstrap(conf: &str, id: &str) -> bool {
    conf.lines().any(|l| l == format!("# bootstrap: {id}"))
}

/// Whether a peer already has this public key.
pub fn key_in_use(conf: &str, key: &str) -> bool {
    conf.lines().any(|l| setting(l, "PublicKey") == Some(key))
}

/// The server's own private key (the [Interface]'s).
pub fn server_private_key(conf: &str) -> Option<&str> {
    conf.lines().find_map(|l| setting(l, "PrivateKey"))
}

/// The first free address `NET.2`…`NET.254` (NET like "10.8.0").
pub fn free_address(conf: &str, net: &str) -> Option<String> {
    let prefix = format!("{net}.");
    let used: BTreeSet<u32> = conf
        .lines()
        .filter_map(|l| setting(l, "AllowedIPs"))
        .filter_map(|v| v.strip_prefix(&prefix))
        .filter_map(|v| v.split(['/', ',', ' ']).next()?.parse().ok())
        .collect();
    (2..255).find(|n| !used.contains(n)).map(|n| format!("{net}.{n}"))
}

/// A device's peer, as listed.
pub struct Person {
    pub name: String,
    /// "10.8.0.2/32"
    pub allowed_ips: String,
    pub public_key: String,
}

/// The devices' peers, in file order (bootstrap tunnels left out).
pub fn persons(conf: &str) -> Vec<Person> {
    let mut out = Vec::new();
    let mut current: Option<(String, String)> = None; // name, key
    for line in conf.lines() {
        if let Some(name) = line.strip_prefix("# person: ") {
            current = Some((name.split_whitespace().next().unwrap_or("").to_string(), String::new()));
        } else if line.starts_with("# bootstrap: ") {
            current = None;
        } else if let Some(key) = setting(line, "PublicKey") {
            if let Some(c) = current.as_mut() {
                c.1 = key.to_string();
            }
        } else if let Some(ips) = setting(line, "AllowedIPs") {
            if let Some((name, key)) = current.take() {
                out.push(Person { name, allowed_ips: ips.to_string(), public_key: key });
            }
        }
    }
    out
}

/// The text of a new device's block, to append.
pub fn person_block(name: &str, date: &str, public_key: &str, psk: &str, address: &str) -> String {
    format!("\n# person: {name}\n# added {date}\n[Peer]\nPublicKey = {public_key}\nPresharedKey = {psk}\nAllowedIPs = {address}/32\n")
}

pub fn bootstrap_block(id: &str, public_key: &str, psk: &str, address: &str) -> String {
    format!("\n# bootstrap: {id}\n[Peer]\nPublicKey = {public_key}\nPresharedKey = {psk}\nAllowedIPs = {address}/32\n")
}

/// `conf` without the block starting at the `marker` line ("# person: NAME"
/// or "# bootstrap: ID") up to the next block, with the blank line before it.
pub fn drop_block(conf: &str, marker: &str) -> String {
    let mut out = String::new();
    let (mut skip, mut blank) = (false, false);
    for line in conf.lines() {
        if line == marker {
            skip = true;
            continue;
        }
        if line.starts_with("# person: ") || line.starts_with("# bootstrap: ") || line.starts_with("# peer: ") {
            skip = false;
            blank = true;
        }
        if skip {
            continue;
        }
        if line.is_empty() {
            blank = true;
            continue;
        }
        if blank {
            out.push('\n');
        }
        blank = false;
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A WireGuard key as `wg` prints it: 32 bytes in base64.
pub fn is_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 44
        && b[..42].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/')
        && b"AEIMQUYcgkosw048".contains(&b[42])
        && b[43] == b'='
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "[Interface]\nAddress = 10.8.0.1/24\nPrivateKey = SERVERKEY\n\n# person: a\n# added 2026-11-13\n[Peer]\nPublicKey=KA\nPresharedKey = PA\nAllowedIPs = 10.8.0.2/32\n\n# bootstrap: inv-1\n[Peer]\nPublicKey = KB\nPresharedKey = PB\nAllowedIPs = 10.8.250.2/32\n\n# person: c\n[Peer]\nPublicKey = KC\nPresharedKey = PC\nAllowedIPs = 10.8.0.4/32\n";

    #[test]
    fn reads_the_file() {
        let p = persons(CONF);
        assert_eq!(p.iter().map(|p| (p.name.as_str(), p.allowed_ips.as_str(), p.public_key.as_str())).collect::<Vec<_>>(),
                   [("a", "10.8.0.2/32", "KA"), ("c", "10.8.0.4/32", "KC")]);
        assert_eq!(server_private_key(CONF), Some("SERVERKEY"));
        assert_eq!(free_address(CONF, "10.8.0").as_deref(), Some("10.8.0.3"));
        assert_eq!(free_address(CONF, "10.8.250").as_deref(), Some("10.8.250.3"));
        assert!(key_in_use(CONF, "KB") && !key_in_use(CONF, "K"));
        assert!(has_person(CONF, "a") && !has_person(CONF, "inv-1") && has_bootstrap(CONF, "inv-1"));
    }

    #[test]
    fn drops_one_block() {
        let without = drop_block(CONF, "# person: a");
        assert_eq!(without, "[Interface]\nAddress = 10.8.0.1/24\nPrivateKey = SERVERKEY\n\n# bootstrap: inv-1\n[Peer]\nPublicKey = KB\nPresharedKey = PB\nAllowedIPs = 10.8.250.2/32\n\n# person: c\n[Peer]\nPublicKey = KC\nPresharedKey = PC\nAllowedIPs = 10.8.0.4/32\n");
        let last = drop_block(&without, "# person: c");
        assert!(last.ends_with("AllowedIPs = 10.8.250.2/32\n") && !last.contains("KC"));
        let added = format!("{last}{}", person_block("d", "2026-11-28", "KD", "PD", "10.8.0.2"));
        assert_eq!(persons(&added).len(), 1);
    }

    #[test]
    fn keys() {
        assert!(is_key("yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk="));
        assert!(!is_key("yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmZ="));
        assert!(!is_key("short="));
    }

    #[test]
    fn drop_block_preserves_other_app_peers() {
        let mixed = format!("{CONF}\n# peer: kitchen-tablet\n[Peer]\nPublicKey = KE\nPresharedKey = PE\nAllowedIPs = 10.8.1.2/32\n");
        let after = drop_block(&mixed, "# person: c");
        assert!(after.contains("# peer: kitchen-tablet"));
        assert!(after.contains("AllowedIPs = 10.8.1.2/32"));
        assert!(!after.contains("# person: c"));
        assert_eq!(dropin_dir(Path::new("/etc/wireguard/wg0.conf")), Some(PathBuf::from("/etc/wireguard/wg0.d")));
    }
}
