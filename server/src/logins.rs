//! Who may log in and whose devices they are: one snapshot of the logins
//! (each device's secret) and the users file, replaced as a whole on reload
//! (SIGHUP), so a request never sees new logins with the old users file.
//! Also the Subsonic login check, which says who is calling.

use crate::config::{self, User};
use md5::{Digest, Md5};
use std::collections::HashMap;

pub struct Logins {
    logins: Vec<User>,
    /// Device → user, from the users file.
    owners: HashMap<String, String>,
}

/// Who a request comes from: a device and the user it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Caller {
    pub device: String,
    pub user: String,
}

/// Why a login was refused.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// A parameter is missing (Subsonic error 10); its name.
    Missing(&'static str),
    /// Unknown device or wrong secret (error 40); which one isn't told.
    Wrong,
}

impl Logins {
    pub fn new(logins: Vec<User>, owners: HashMap<String, String>) -> Logins {
        Logins { logins, owners }
    }

    /// The devices that can log in, in settings order.
    pub fn devices(&self) -> Vec<&str> {
        self.logins.iter().map(|l| l.name.as_str()).collect()
    }

    /// True if `device` is a configured login.
    pub fn has_device(&self, device: &str) -> bool {
        self.logins.iter().any(|l| l.name == device)
    }

    /// Every login device belonging to `user`, in settings order.
    pub fn devices_of(&self, user: &str) -> Vec<&str> {
        self.logins
            .iter()
            .filter(|l| self.user_of(&l.name) == user)
            .map(|l| l.name.as_str())
            .collect()
    }

    /// The user a device belongs to: from the users file, else the device is
    /// a user of its own.
    pub fn user_of(&self, device: &str) -> String {
        self.owners.get(device).cloned().unwrap_or_else(|| device.to_string())
    }

    /// Every user: those in the users file, and logins not in it. Sorted.
    pub fn user_names(&self) -> Vec<String> {
        config::user_names(&self.owners, self.logins.iter().map(|l| l.name.as_str()))
    }

    /// Subsonic auth: `t = md5(secret + s)`, or `p` (plain, or `enc:` + hex).
    pub fn authenticate(&self, u: Option<&str>, t: Option<&str>, s: Option<&str>, p: Option<&str>) -> Result<Caller, Refused> {
        let device = u.ok_or(Refused::Missing("u"))?;
        let login = self.logins.iter().find(|l| l.name == device).ok_or(Refused::Wrong)?;
        let good = match (t, s, p) {
            (Some(t), Some(s), _) => {
                let expected = hex::encode(Md5::digest(format!("{}{}", login.password, s).as_bytes()));
                constant_time_eq(t.to_lowercase().as_bytes(), expected.as_bytes())
            }
            (_, _, Some(pw)) => {
                let pw = match pw.strip_prefix("enc:") {
                    Some(h) => String::from_utf8(hex::decode(h).unwrap_or_default()).unwrap_or_default(),
                    None => pw.to_string(),
                };
                constant_time_eq(pw.as_bytes(), login.password.as_bytes())
            }
            _ => return Err(Refused::Missing("t and s, or p")),
        };
        if good { Ok(Caller { device: device.to_string(), user: self.user_of(device) }) } else { Err(Refused::Wrong) }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "Xq7mP2vL9sKd4wRt8yBn3cHj";

    fn logins() -> Logins {
        let l = |n: &str| User { name: n.into(), password: SECRET.into() };
        Logins::new(vec![l("my-phone"), l("tv")], config::parse_users("jim: my-phone\n", "test"))
    }

    fn token(secret: &str, salt: &str) -> String {
        hex::encode(Md5::digest(format!("{secret}{salt}").as_bytes()))
    }

    #[test]
    fn token_and_passwords() {
        let l = logins();
        let jim = Caller { device: "my-phone".into(), user: "jim".into() };
        assert_eq!(l.authenticate(Some("my-phone"), Some(&token(SECRET, "ab12")), Some("ab12"), None), Ok(jim.clone()));
        assert_eq!(l.authenticate(Some("my-phone"), Some(&token(SECRET, "ab12").to_uppercase()), Some("ab12"), None), Ok(jim.clone()));
        assert_eq!(l.authenticate(Some("my-phone"), None, None, Some(SECRET)), Ok(jim.clone()));
        assert_eq!(l.authenticate(Some("my-phone"), None, None, Some(&format!("enc:{}", hex::encode(SECRET)))), Ok(jim));
    }

    #[test]
    fn refused() {
        let l = logins();
        assert_eq!(l.authenticate(Some("my-phone"), Some(&token("wrong", "ab12")), Some("ab12"), None), Err(Refused::Wrong));
        assert_eq!(l.authenticate(Some("my-phone"), Some(&token(SECRET, "ab12")), Some("other"), None), Err(Refused::Wrong));
        assert_eq!(l.authenticate(Some("my-phone"), None, None, Some("wrong")), Err(Refused::Wrong));
        assert_eq!(l.authenticate(Some("nobody"), None, None, Some(SECRET)), Err(Refused::Wrong), "unknown device: the same answer");
        assert_eq!(l.authenticate(None, None, None, Some(SECRET)), Err(Refused::Missing("u")));
        assert_eq!(l.authenticate(Some("my-phone"), Some("t"), None, None), Err(Refused::Missing("t and s, or p")));
    }

    #[test]
    fn users() {
        let l = logins();
        assert_eq!(l.user_of("my-phone"), "jim");
        assert_eq!(l.user_of("tv"), "tv", "not in the users file: a user of its own");
        assert_eq!(l.user_names(), ["jim", "tv"]);
        assert_eq!(l.devices(), ["my-phone", "tv"]);
    }
}
