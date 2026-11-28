//! The version stamp: how the server tells that a file changed.
//!
//! A stamp is a file's size, modified time and inode change time (`ctime`,
//! Unix only), each to the nanosecond. The scanner rereads a song whose stamp
//! moved, and a song's Opus copy is named after its stamp, so a changed file
//! gets a new copy and the old one is pruned.
//!
//! Retag keeps a song's modified second ("Recently added" goes by it) but
//! moves the time by a millisecond ([`nudged`]), so the stamp changes even
//! where there is no ctime (Windows). Limit: file systems that keep whole
//! seconds or less (ext3, FAT, exFAT) lose that millisecond, so there a retag
//! that keeps the file's size is seen through ctime only (not at all on
//! Windows).

use std::fs::Metadata;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stamp {
    size: u64,
    /// Seconds and nanoseconds since 1970 (0 for earlier times).
    modified: (u64, u32),
    /// The inode change time; (0, 0) where there is none.
    changed: (i64, i64),
}

impl Stamp {
    pub fn of(meta: &Metadata) -> Stamp {
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
        Stamp { size: meta.len(), modified, changed: ctime(meta) }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The modified time in whole seconds: what "Recently added" goes by.
    pub fn modified_secs(&self) -> u64 {
        self.modified.0
    }

    /// Part of the Opus copy's file name: different for every stamp.
    pub fn cache_key(&self) -> String {
        let (ms, mn) = self.modified;
        let (cs, cn) = self.changed;
        if (cs, cn) == (0, 0) {
            format!("{ms}.{mn:09}-{}", self.size)
        } else {
            format!("{ms}.{mn:09}-{}-{cs}.{cn:09}", self.size)
        }
    }

    /// The key Opus copies had before the stamp kept nanoseconds (until
    /// 2026-11-28): whole seconds, no ctime nanoseconds. Only for renaming
    /// those copies once (`Converter::prune`); remove with it.
    pub fn legacy_cache_key(&self) -> String {
        let (ms, _) = self.modified;
        let (cs, _) = self.changed;
        if cs > 0 { format!("{ms}-{}-{cs}", self.size) } else { format!("{ms}-{}", self.size) }
    }
}

/// The modified time to give a retagged file: [`t`] moved by a millisecond,
/// within its second (forward, or back at a second's last millisecond).
pub fn nudged(t: SystemTime) -> SystemTime {
    let step = Duration::from_millis(1);
    let nanos = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    if nanos as u128 + step.as_nanos() < 1_000_000_000 { t + step } else { t - step }
}

#[cfg(unix)]
fn ctime(meta: &Metadata) -> (i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
fn ctime(_meta: &Metadata) -> (i64, i64) {
    (0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(size: u64, modified: (u64, u32), changed: (i64, i64)) -> Stamp {
        Stamp { size, modified, changed }
    }

    #[test]
    fn any_part_changes_the_stamp_and_its_key() {
        let a = stamp(100, (1700000000, 5), (1700000001, 7));
        for b in [
            stamp(101, (1700000000, 5), (1700000001, 7)),
            stamp(100, (1700000000, 6), (1700000001, 7)),
            stamp(100, (1700000000, 5), (1700000001, 8)),
            stamp(100, (1700000000, 5), (1700000002, 7)),
        ] {
            assert_ne!(a, b);
            assert_ne!(a.cache_key(), b.cache_key());
        }
        assert_eq!(a, stamp(100, (1700000000, 5), (1700000001, 7)));
    }

    #[test]
    fn keys_new_and_legacy() {
        let a = stamp(100, (1700000000, 5), (1700000001, 7));
        assert_eq!(a.cache_key(), "1700000000.000000005-100-1700000001.000000007");
        assert_eq!(a.legacy_cache_key(), "1700000000-100-1700000001");
        // No ctime (Windows): the modified nanoseconds still tell retags apart.
        let w = stamp(100, (1700000000, 1_000_000), (0, 0));
        assert_eq!(w.cache_key(), "1700000000.001000000-100");
        assert_eq!(w.legacy_cache_key(), "1700000000-100");
        assert_ne!(w.cache_key(), stamp(100, (1700000000, 2_000_000), (0, 0)).cache_key());
    }

    #[test]
    fn nudged_keeps_the_second() {
        let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs();
        for nanos in [0, 500_000_000, 998_999_999, 999_000_000, 999_999_999] {
            let t = UNIX_EPOCH + Duration::new(1700000000, nanos);
            let n = nudged(t);
            assert_ne!(n, t);
            assert_eq!(secs(n), secs(t), "at {nanos} ns");
        }
    }
}
