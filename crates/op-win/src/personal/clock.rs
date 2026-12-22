//! Date, time, time zone and time sync.
//!
//! The time zone is set from the UI process: the unelevated token already
//! holds `SeTimeZonePrivilege` (disabled until enabled), which is why
//! Windows lets standard users change the zone. Setting the clock, turning
//! automatic time or automatic time zone on or off, and "sync now" are
//! machine-wide service changes that go through the elevated helper.

use crate::Error;
use crate::personal::WriteError;
use crate::personal::admin::{MAX_SET_TIME, MIN_SET_TIME};

// --- Local time ---------------------------------------------------------------

/// A calendar date and time of day, with no zone attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LocalTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl LocalTime {
    pub const fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> LocalTime {
        LocalTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// Day of week, 0 = Monday .. 6 = Sunday (the numbering of
    /// `LOCALE_IFIRSTDAYOFWEEK`; `SYSTEMTIME` counts from Sunday).
    pub fn weekday(&self) -> u8 {
        // 1970-01-01 was a Thursday (3).
        ((self.days() + 3).rem_euclid(7)) as u8
    }

    fn days(&self) -> i64 {
        days_from_civil(self.year as i64, self.month as i64, self.day as i64)
    }

    /// Seconds since 1970-01-01 00:00:00 treating this as UTC.
    pub fn to_epoch(&self) -> i64 {
        self.days() * 86_400
            + self.hour as i64 * 3600
            + self.minute as i64 * 60
            + self.second as i64
    }

    /// The inverse of [`LocalTime::to_epoch`].
    pub fn from_epoch(secs: i64) -> LocalTime {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        LocalTime {
            year: y as u16,
            month: m as u8,
            day: d as u8,
            hour: (rem / 3600) as u8,
            minute: (rem % 3600 / 60) as u8,
            second: (rem % 60) as u8,
        }
    }

    /// This time plus `secs` seconds.
    pub fn plus_seconds(&self, secs: i64) -> LocalTime {
        LocalTime::from_epoch(self.to_epoch() + secs)
    }

    /// Whether every field is a real calendar value.
    pub fn is_valid(&self) -> bool {
        (1601..=9999).contains(&self.year)
            && (1..=12).contains(&self.month)
            && self.day >= 1
            && self.day <= days_in_month(self.year, self.month)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }
}

pub fn is_leap(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

pub fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

// Howard Hinnant's civil-date algorithms.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The clock at one instant: local time and the offset it was read with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSnapshot {
    pub time: LocalTime,
    /// Minutes east of UTC, daylight saving included.
    pub utc_offset_minutes: i32,
}

impl ClockSnapshot {
    /// The UTC instant, Unix seconds.
    pub fn unix_seconds(&self) -> i64 {
        self.time.to_epoch() - self.utc_offset_minutes as i64 * 60
    }
}

// --- Zones ----------------------------------------------------------------------

/// A time zone id such as `W. Europe Standard Time` (the registry key name,
/// stable across display languages). Only constructed from a valid string.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ZoneKey(String);

impl ZoneKey {
    /// Whether `s` has the shape of a zone id: 1 to 127 ASCII letters, digits,
    /// spaces and `. - + ( ) , _`.
    pub fn is_valid(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 127
            && !s.starts_with(' ')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || " .-+(),_".contains(c))
    }

    pub fn new(s: impl Into<String>) -> Option<ZoneKey> {
        let s = s.into();
        ZoneKey::is_valid(&s).then_some(ZoneKey(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ZoneKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One entry of the system's zone list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneInfo {
    pub key: ZoneKey,
    /// The localised display name, e.g. `(UTC-08:00) Pacific Time (US & Canada)`.
    pub name: String,
    /// Standard-time offset, minutes east of UTC.
    pub utc_offset_minutes: i32,
    /// Whether the zone observes daylight saving.
    pub has_dst: bool,
}

/// The zone the PC is set to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentZone {
    pub key: ZoneKey,
    pub name: String,
    /// Offset right now, daylight saving included.
    pub utc_offset_minutes: i32,
    pub dst_active: bool,
    /// "Adjust for daylight saving time automatically".
    pub auto_dst: bool,
    pub has_dst: bool,
}

/// What a zone write replaced or set: the zone and the daylight-saving
/// switch. This is the journal value for the zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneSelection {
    pub key: ZoneKey,
    pub auto_dst: bool,
}

impl ZoneSelection {
    /// `key|1` or `key|0`.
    pub fn to_text(&self) -> String {
        format!("{}|{}", self.key, u8::from(self.auto_dst))
    }

    pub fn from_text(s: &str) -> Option<ZoneSelection> {
        let (key, dst) = s.rsplit_once('|')?;
        let auto_dst = match dst {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        Some(ZoneSelection {
            key: ZoneKey::new(key)?,
            auto_dst,
        })
    }
}

/// `UTC+05:30`, `UTC-08:00`, `UTC`.
pub fn format_offset(minutes: i32) -> String {
    if minutes == 0 {
        return "UTC".into();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let m = minutes.abs();
    format!("UTC{sign}{:02}:{:02}", m / 60, m % 60)
}

/// What a `TZI` registry value holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TziInfo {
    /// Standard-time offset, minutes east of UTC.
    pub utc_offset_minutes: i32,
    pub has_dst: bool,
}

/// Parses the 44-byte `REG_TZI_FORMAT` value: `Bias`, `StandardBias`,
/// `DaylightBias` (i32 minutes west of UTC) and two `SYSTEMTIME`s. A zone
/// with no daylight saving has a zero month in the standard-time date.
pub fn parse_tzi(d: &[u8]) -> Option<TziInfo> {
    if d.len() < 44 {
        return None;
    }
    let i = |o: usize| i32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    let std_month = u16::from_le_bytes([d[14], d[15]]);
    Some(TziInfo {
        utc_offset_minutes: -(i(0) + i(4)),
        has_dst: std_month != 0,
    })
}

/// Sorts the zone list the way the page shows it: by offset, then name.
pub fn sort_zones(zones: &mut [ZoneInfo]) {
    zones.sort_by(|a, b| {
        (a.utc_offset_minutes, a.name.to_lowercase())
            .cmp(&(b.utc_offset_minutes, b.name.to_lowercase()))
    });
}

/// Zones whose name, id or offset text contains every word of `query`.
pub fn filter_zones<'a>(zones: &'a [ZoneInfo], query: &str) -> Vec<&'a ZoneInfo> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    zones
        .iter()
        .filter(|z| {
            let hay = format!(
                "{} {} {}",
                z.name.to_lowercase(),
                z.key.as_str().to_lowercase(),
                format_offset(z.utc_offset_minutes).to_lowercase()
            );
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

// --- Sync ---------------------------------------------------------------------

/// State of the Windows Time service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncService {
    Running,
    Stopped,
    /// The service is not installed.
    Missing,
}

/// What Windows says about automatic time. Everything read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncState {
    pub service: SyncService,
    /// The NTP client is enabled and the sync type is NTP ("Set time
    /// automatically"). `None` when it could not be read.
    pub auto_time: Option<bool>,
    /// The configured time server (the host name, without the flags).
    pub server: Option<String>,
    /// "Set time zone automatically": the `tzautoupdate` service is not
    /// disabled.
    pub auto_zone: Option<bool>,
    /// The Time service's `LastKnownGoodTime` (Unix seconds): when the clock
    /// was last known to be right. Not the last sync time, which Windows
    /// does not store; `None` if absent.
    pub last_known_good_unix: Option<i64>,
}

/// The host part of an `NtpServer` value such as `time.windows.com,0x9`.
pub fn ntp_host(value: &str) -> Option<String> {
    let first = value.split_whitespace().next()?;
    let host = first.split(',').next()?.trim();
    (!host.is_empty()).then(|| host.to_string())
}

/// A `FILETIME` tick count (100 ns since 1601) as Unix seconds.
pub fn filetime_to_unix(ticks: u64) -> Option<i64> {
    let secs = (ticks / 10_000_000) as i64 - 11_644_473_600;
    (secs > 0).then_some(secs)
}

// --- Traits ---------------------------------------------------------------------

/// Reads the clock and zone. Blocking; call off the UI thread.
pub trait ClockRead: Send + Sync {
    fn now(&self) -> Result<ClockSnapshot, Error>;
    fn zone(&self) -> Result<CurrentZone, Error>;
    /// The system's zone list, sorted by offset then name. Slow the first
    /// time (the registry plus display-name resolution): cache the result.
    fn zones(&self) -> Result<Vec<ZoneInfo>, Error>;
    fn sync_state(&self) -> Result<SyncState, Error>;
}

/// Changes the clock settings. Blocking; call off the UI thread.
pub trait ClockWrite: Send + Sync {
    /// Sets the time zone and the daylight-saving switch. The key must be in
    /// the system's own zone list. Returns what was set before.
    fn set_zone(&self, key: &ZoneKey, auto_dst: bool) -> Result<ZoneSelection, WriteError>;

    /// Turns automatic time on or off. Needs the helper. Returns the previous
    /// value.
    fn set_auto_time(&self, enabled: bool) -> Result<bool, WriteError>;

    /// Turns automatic time zone on or off. Needs the helper. Returns the
    /// previous value.
    fn set_auto_zone(&self, enabled: bool) -> Result<bool, WriteError>;

    /// Sets the clock to a UTC instant (Unix seconds, within
    /// `MIN_SET_TIME..=MAX_SET_TIME`). Needs the helper. Not exactly
    /// reversible, so the page never journals it as reversible.
    fn set_system_time(&self, unix_seconds: i64) -> Result<(), WriteError>;

    /// Synchronises with the time server now. Needs the helper.
    fn sync_now(&self) -> Result<(), WriteError>;
}

/// Checks a clock value before it goes anywhere.
pub fn validate_unix_seconds(s: i64) -> Result<(), WriteError> {
    if (MIN_SET_TIME..=MAX_SET_TIME).contains(&s) {
        Ok(())
    } else {
        Err(WriteError::Invalid(
            "that date is outside the range the clock can be set to".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(key: &str, name: &str, off: i32, dst: bool) -> ZoneInfo {
        ZoneInfo {
            key: ZoneKey::new(key).unwrap(),
            name: name.into(),
            utc_offset_minutes: off,
            has_dst: dst,
        }
    }

    /// A 44-byte TZI like Pacific Standard Time's.
    fn tzi(bias: i32, std_bias: i32, dlt_bias: i32, std_month: u16, dlt_month: u16) -> Vec<u8> {
        let mut v = Vec::new();
        for n in [bias, std_bias, dlt_bias] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        for month in [std_month, dlt_month] {
            for w in [0u16, month, 0, 0, 0, 0, 0, 0] {
                v.extend_from_slice(&w.to_le_bytes());
            }
        }
        v
    }

    #[test]
    fn tzi_with_dst_and_negative_offset() {
        let pst = parse_tzi(&tzi(480, 0, -60, 11, 3)).unwrap();
        assert_eq!(pst.utc_offset_minutes, -480);
        assert!(pst.has_dst);
    }

    #[test]
    fn tzi_without_dst_and_positive_half_hour_offset() {
        let ist = parse_tzi(&tzi(-330, 0, 0, 0, 0)).unwrap();
        assert_eq!(ist.utc_offset_minutes, 330);
        assert!(!ist.has_dst);
        // A zone whose standard bias is not zero (a few historical rules).
        assert_eq!(
            parse_tzi(&tzi(-60, -60, 0, 0, 0))
                .unwrap()
                .utc_offset_minutes,
            120
        );
    }

    #[test]
    fn tzi_rejects_short_data() {
        assert_eq!(parse_tzi(&[0; 43]), None);
        assert_eq!(parse_tzi(&[]), None);
    }

    #[test]
    fn offsets_format_like_windows() {
        assert_eq!(format_offset(0), "UTC");
        assert_eq!(format_offset(-480), "UTC-08:00");
        assert_eq!(format_offset(330), "UTC+05:30");
        assert_eq!(format_offset(-570), "UTC-09:30");
        assert_eq!(format_offset(765), "UTC+12:45");
    }

    #[test]
    fn zones_sort_by_offset_then_name_and_filter_by_words() {
        let mut zs = vec![
            zone(
                "Tokyo Standard Time",
                "(UTC+09:00) Osaka, Sapporo, Tokyo",
                540,
                false,
            ),
            zone(
                "Pacific Standard Time",
                "(UTC-08:00) Pacific Time (US & Canada)",
                -480,
                true,
            ),
            zone("UTC", "(UTC) Coordinated Universal Time", 0, false),
            zone("Alaskan Standard Time", "(UTC-09:00) Alaska", -540, true),
        ];
        sort_zones(&mut zs);
        let order: Vec<&str> = zs.iter().map(|z| z.key.as_str()).collect();
        assert_eq!(
            order,
            [
                "Alaskan Standard Time",
                "Pacific Standard Time",
                "UTC",
                "Tokyo Standard Time"
            ]
        );
        assert_eq!(filter_zones(&zs, "pacific us").len(), 1);
        assert_eq!(
            filter_zones(&zs, "tokyo")[0].key.as_str(),
            "Tokyo Standard Time"
        );
        assert_eq!(
            filter_zones(&zs, "utc-08")[0].key.as_str(),
            "Pacific Standard Time"
        );
        assert_eq!(filter_zones(&zs, "").len(), 4);
        assert!(filter_zones(&zs, "nowhere").is_empty());
    }

    #[test]
    fn zone_keys_are_validated() {
        for ok in [
            "UTC",
            "W. Europe Standard Time",
            "Central Standard Time (Mexico)",
            "UTC+12",
            "Mid-Atlantic Standard Time",
        ] {
            assert!(ZoneKey::is_valid(ok), "{ok}");
        }
        for bad in [
            "",
            " x",
            "a\\b",
            "a/b",
            "é",
            &"x".repeat(128),
            "a\nb",
            "a|b",
        ] {
            assert!(!ZoneKey::is_valid(bad), "{bad:?}");
        }
    }

    #[test]
    fn zone_selection_round_trips() {
        let s = ZoneSelection {
            key: ZoneKey::new("Pacific Standard Time").unwrap(),
            auto_dst: false,
        };
        assert_eq!(s.to_text(), "Pacific Standard Time|0");
        assert_eq!(ZoneSelection::from_text(&s.to_text()), Some(s));
        assert_eq!(ZoneSelection::from_text("nope"), None);
        assert_eq!(ZoneSelection::from_text("UTC|2"), None);
        assert_eq!(ZoneSelection::from_text("|1"), None);
    }

    #[test]
    fn calendar_maths() {
        let t = LocalTime::new(2026, 12, 14, 4, 39, 5);
        // 2026-12-14 is a Monday.
        assert_eq!(t.weekday(), 0);
        assert_eq!(LocalTime::new(2024, 2, 29, 0, 0, 0).weekday(), 3); // Thursday
        assert_eq!(LocalTime::new(1970, 1, 1, 0, 0, 0).to_epoch(), 0);
        assert_eq!(LocalTime::from_epoch(t.to_epoch()), t);
        assert_eq!(
            t.plus_seconds(86_400 * 20),
            LocalTime::new(2027, 1, 3, 4, 39, 5)
        );
        assert_eq!(
            LocalTime::new(2026, 12, 31, 23, 59, 59).plus_seconds(1),
            LocalTime::new(2027, 1, 1, 0, 0, 0)
        );
        assert_eq!(
            LocalTime::new(2024, 3, 1, 0, 0, 0).plus_seconds(-1),
            LocalTime::new(2024, 2, 29, 23, 59, 59)
        );
    }

    #[test]
    fn local_time_validity() {
        assert!(LocalTime::new(2024, 2, 29, 23, 59, 59).is_valid());
        assert!(!LocalTime::new(2023, 2, 29, 0, 0, 0).is_valid());
        assert!(!LocalTime::new(2023, 13, 1, 0, 0, 0).is_valid());
        assert!(!LocalTime::new(2023, 1, 1, 24, 0, 0).is_valid());
        assert!(!LocalTime::new(2023, 4, 31, 0, 0, 0).is_valid());
    }

    #[test]
    fn snapshot_converts_to_utc() {
        let s = ClockSnapshot {
            time: LocalTime::new(2026, 1, 1, 1, 0, 0),
            utc_offset_minutes: 60,
        };
        assert_eq!(
            s.unix_seconds(),
            LocalTime::new(2026, 1, 1, 0, 0, 0).to_epoch()
        );
    }

    #[test]
    fn ntp_host_drops_the_flags() {
        assert_eq!(
            ntp_host("time.windows.com,0x9"),
            Some("time.windows.com".into())
        );
        assert_eq!(
            ntp_host("a.pool.example,0x9 b.pool.example,0x9"),
            Some("a.pool.example".into())
        );
        assert_eq!(ntp_host(""), None);
        assert_eq!(ntp_host(",0x9"), None);
    }

    #[test]
    fn filetime_converts() {
        // 2020-01-01T00:00:00Z
        let ticks = (1_577_836_800u64 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_to_unix(ticks), Some(1_577_836_800));
        assert_eq!(filetime_to_unix(0), None);
    }

    #[test]
    fn clock_values_are_bounded() {
        assert!(validate_unix_seconds(1_800_000_000).is_ok());
        assert!(validate_unix_seconds(0).is_err());
    }
}
