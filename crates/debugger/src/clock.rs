//! UTC time formatting without a date crate: the two stamps upstream puts in file names.

use std::time::{SystemTime, UNIX_EPOCH};

/// A UTC calendar time with millisecond precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utc {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
}

impl Utc {
    pub fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }

    pub fn from_system_time(t: SystemTime) -> Self {
        // before the epoch is clamped: file name stamps never need it
        let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
        Self::from_unix_millis(d.as_millis() as i64)
    }

    pub fn from_unix_millis(ms: i64) -> Self {
        let days = ms.div_euclid(86_400_000);
        let in_day = ms.rem_euclid(86_400_000);
        // days since 1970-01-01 -> civil date (Howard Hinnant's algorithm)
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self {
            year,
            month,
            day,
            hour: (in_day / 3_600_000) as u32,
            minute: (in_day / 60_000 % 60) as u32,
            second: (in_day / 1000 % 60) as u32,
            millis: (in_day % 1000) as u32,
        }
    }

    /// JavaScript's `Date.prototype.toISOString`: `2026-12-09T10:11:12.345Z`.
    pub fn iso(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millis
        )
    }

    /// The ISO string with every `:` as `-`, as in `Capture_<this>_JS.cpuprofile`.
    pub fn capture_stamp(&self) -> String {
        self.iso().replace(':', "-")
    }

    /// `YYYYMMDD-HHMMSS`, as in `entity-trends-<this>.csv`.
    pub fn export_stamp(&self) -> String {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_javascript() {
        let t = Utc::from_unix_millis(1_796_811_072_345);
        assert_eq!(t.iso(), "2026-12-09T10:11:12.345Z");
        assert_eq!(t.capture_stamp(), "2026-12-09T10-11-12.345Z");
        assert_eq!(t.export_stamp(), "20261209-101112");
        assert_eq!(Utc::from_unix_millis(0).iso(), "1970-01-01T00:00:00.000Z");
        // a leap day
        assert_eq!(
            Utc::from_unix_millis(951_782_400_000).iso(),
            "2000-02-29T00:00:00.000Z"
        );
        assert_eq!(Utc::from_unix_millis(-1).iso(), "1969-12-31T23:59:59.999Z");
    }
}
