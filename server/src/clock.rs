//! Local wall-clock time without a time-zone crate: libc on Unix, UTC elsewhere.

pub struct Local {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Local {
    /// "2026-11-28"
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// "2026-11-28_101500"
    pub fn stamp(&self) -> String {
        format!("{}_{:02}{:02}{:02}", self.date(), self.hour, self.minute, self.second)
    }
}

#[cfg(unix)]
pub fn now() -> Local {
    // SAFETY: time and localtime_r only write to the tm we own.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        libc::localtime_r(&now, &mut tm);
    }
    Local {
        year: tm.tm_year as i64 + 1900,
        month: tm.tm_mon as u32 + 1,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
    }
}

#[cfg(not(unix))]
pub fn now() -> Local {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let iso = crate::library::iso8601(secs); // 2026-11-19T10:15:00Z
    let n = |r: std::ops::Range<usize>| iso[r].parse::<u32>().unwrap_or(0);
    Local { year: n(0..4) as i64, month: n(5..7), day: n(8..10), hour: n(11..13), minute: n(14..16), second: n(17..19) }
}
