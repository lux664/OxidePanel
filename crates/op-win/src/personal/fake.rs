//! In-memory personal state for tests and the gallery. Fixture data is
//! invented; nothing here reads or writes the system.

use super::WriteError;
use super::accounts::{Account, AccountsRead, CurrentUser, sort_accounts};
use super::admin::PersonalAdminRequest;
use super::clock::{
    ClockRead, ClockSnapshot, ClockWrite, CurrentZone, LocalTime, SyncService, SyncState, ZoneInfo,
    ZoneKey, ZoneSelection, sort_zones, validate_unix_seconds,
};
use super::region::{
    FormatField, Formats, GeoLocation, Measurement, RegionNames, RegionRead, RegionWrite,
    validate_format,
};
use super::theme::{
    AccentChoice, AccentState, ColourSnapshot, PersonalizationRead, PersonalizationWrite,
    ThemeChange, ThemeState, WallpaperChange, WallpaperFit, WallpaperKind, WallpaperState,
    validate_picture_path,
};
use crate::Error;
use crate::appearance::Rgb;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// --- Personalisation ------------------------------------------------------------------

#[derive(Debug)]
struct PersState {
    theme: ThemeState,
    colours: ColourSnapshot,
    wallpaper: WallpaperState,
    broadcasts: u32,
    fail_next: Option<String>,
}

/// Fake Windows personalisation. Cheap to clone; clones share state.
#[derive(Clone, Debug)]
pub struct FakePersonalization {
    inner: Arc<Mutex<PersState>>,
}

impl FakePersonalization {
    /// Dark mode, transparency on, a green accent, a picture wallpaper set to
    /// Fill.
    pub fn with_fixture() -> FakePersonalization {
        let colours =
            ColourSnapshot::default().after(AccentChoice::Colour(Rgb::new(0x10, 0x7C, 0x10)));
        FakePersonalization {
            inner: Arc::new(Mutex::new(PersState {
                theme: ThemeState {
                    apps_light: false,
                    system_light: false,
                    transparency: true,
                    accent_on_surfaces: false,
                    accent_on_title_bars: true,
                },
                colours,
                wallpaper: WallpaperState {
                    kind: WallpaperKind::Picture,
                    picture: Some("C:\\Fixtures\\Pictures\\dunes.jpg".into()),
                    fit: WallpaperFit::Fill,
                    colour: Rgb::new(0, 0, 0),
                },
                broadcasts: 0,
                fail_next: None,
            })),
        }
    }

    /// The next write fails with this message (and changes nothing).
    pub fn fail_next(&self, message: &str) {
        lock(&self.inner).fail_next = Some(message.into());
    }

    /// How many `ImmersiveColorSet` broadcasts the writes sent.
    pub fn broadcasts(&self) -> u32 {
        lock(&self.inner).broadcasts
    }

    pub fn theme_state(&self) -> ThemeState {
        lock(&self.inner).theme
    }

    pub fn wallpaper_state(&self) -> WallpaperState {
        lock(&self.inner).wallpaper.clone()
    }

    pub fn set_wallpaper_state(&self, w: WallpaperState) {
        lock(&self.inner).wallpaper = w;
    }

    pub fn set_colours(&self, c: ColourSnapshot) {
        lock(&self.inner).colours = c;
    }

    fn take_failure(s: &mut PersState) -> Result<(), WriteError> {
        match s.fail_next.take() {
            Some(m) => Err(WriteError::Failed(Error::new("fake personalisation", m))),
            None => Ok(()),
        }
    }
}

impl PersonalizationRead for FakePersonalization {
    fn theme(&self) -> Result<ThemeState, Error> {
        Ok(lock(&self.inner).theme)
    }

    fn accent(&self) -> Result<AccentState, Error> {
        lock(&self.inner)
            .colours
            .state()
            .ok_or_else(|| Error::new("read accent", "no accent colour is set"))
    }

    fn colour_snapshot(&self) -> Result<ColourSnapshot, Error> {
        Ok(lock(&self.inner).colours.clone())
    }

    fn wallpaper(&self) -> Result<WallpaperState, Error> {
        Ok(lock(&self.inner).wallpaper.clone())
    }
}

impl PersonalizationWrite for FakePersonalization {
    fn set_theme(&self, change: ThemeChange) -> Result<ThemeState, WriteError> {
        let mut s = lock(&self.inner);
        Self::take_failure(&mut s)?;
        let before = s.theme;
        s.theme = before.with(change);
        if s.theme != before {
            s.broadcasts += 1;
        }
        Ok(before)
    }

    fn set_accent(
        &self,
        choice: AccentChoice,
    ) -> Result<(ColourSnapshot, ColourSnapshot), WriteError> {
        let mut s = lock(&self.inner);
        Self::take_failure(&mut s)?;
        let before = s.colours.clone();
        let after = before.after(choice);
        s.colours = after.clone();
        s.broadcasts += 1;
        Ok((before, after))
    }

    fn restore_colours(&self, to: &ColourSnapshot) -> Result<(), WriteError> {
        let mut s = lock(&self.inner);
        Self::take_failure(&mut s)?;
        s.colours = to.clone();
        s.broadcasts += 1;
        Ok(())
    }

    fn set_wallpaper(&self, change: WallpaperChange) -> Result<WallpaperState, WriteError> {
        let mut s = lock(&self.inner);
        Self::take_failure(&mut s)?;
        let before = s.wallpaper.clone();
        match change {
            WallpaperChange::Fit(f) => s.wallpaper.fit = f,
            WallpaperChange::SolidColour(c) => {
                s.wallpaper.kind = WallpaperKind::SolidColour;
                s.wallpaper.picture = None;
                s.wallpaper.colour = c;
            }
            WallpaperChange::Picture(p) => {
                validate_picture_path(&p).map_err(WriteError::Invalid)?;
                s.wallpaper.kind = WallpaperKind::Picture;
                s.wallpaper.picture = Some(p);
            }
        }
        Ok(before)
    }

    fn restore_wallpaper(&self, to: &WallpaperState) -> Result<(), WriteError> {
        let mut s = lock(&self.inner);
        Self::take_failure(&mut s)?;
        s.wallpaper = to.clone();
        Ok(())
    }
}

// --- Clock ------------------------------------------------------------------------------

#[derive(Debug)]
struct ClockState {
    zones: Vec<ZoneInfo>,
    selection: ZoneSelection,
    now: LocalTime,
    dst_active: bool,
    sync: SyncState,
    requests: Vec<PersonalAdminRequest>,
}

/// Fake clock and time zone. Cheap to clone; clones share state.
#[derive(Clone, Debug)]
pub struct FakeClock {
    inner: Arc<Mutex<ClockState>>,
    admin: Arc<AtomicBool>,
}

fn zone(key: &str, name: &str, offset: i32, dst: bool) -> ZoneInfo {
    ZoneInfo {
        key: ZoneKey::new(key).expect("fixture key"),
        name: name.into(),
        utc_offset_minutes: offset,
        has_dst: dst,
    }
}

impl FakeClock {
    /// Pacific time on 2026-12-14 09:30:00, with a zone list that includes
    /// a zone without DST, half-hour and 45-minute offsets and a negative
    /// bias. The helper is not connected.
    pub fn with_fixture() -> FakeClock {
        let mut zones = vec![
            zone("UTC", "(UTC) Coordinated Universal Time", 0, false),
            zone(
                "GMT Standard Time",
                "(UTC+00:00) Dublin, Edinburgh, Lisbon, London",
                0,
                true,
            ),
            zone(
                "W. Europe Standard Time",
                "(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna",
                60,
                true,
            ),
            zone(
                "India Standard Time",
                "(UTC+05:30) Chennai, Kolkata, Mumbai, New Delhi",
                330,
                false,
            ),
            zone(
                "Tokyo Standard Time",
                "(UTC+09:00) Osaka, Sapporo, Tokyo",
                540,
                false,
            ),
            zone(
                "Chatham Islands Standard Time",
                "(UTC+12:45) Chatham Islands",
                765,
                true,
            ),
            zone(
                "Newfoundland Standard Time",
                "(UTC-03:30) Newfoundland",
                -210,
                true,
            ),
            zone(
                "Eastern Standard Time",
                "(UTC-05:00) Eastern Time (US & Canada)",
                -300,
                true,
            ),
            zone(
                "Pacific Standard Time",
                "(UTC-08:00) Pacific Time (US & Canada)",
                -480,
                true,
            ),
            zone("Alaskan Standard Time", "(UTC-09:00) Alaska", -540, true),
        ];
        sort_zones(&mut zones);
        FakeClock {
            inner: Arc::new(Mutex::new(ClockState {
                zones,
                selection: ZoneSelection {
                    key: ZoneKey::new("Pacific Standard Time").expect("fixture key"),
                    auto_dst: true,
                },
                now: LocalTime::new(2026, 12, 14, 9, 30, 0),
                dst_active: false,
                sync: SyncState {
                    service: SyncService::Running,
                    auto_time: Some(true),
                    server: Some("time.example.test".into()),
                    auto_zone: Some(false),
                    last_known_good_unix: Some(1_797_000_000),
                },
                requests: Vec::new(),
            })),
            admin: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Pretends the elevated helper is (not) connected.
    pub fn set_admin_connected(&self, connected: bool) {
        self.admin.store(connected, Ordering::SeqCst);
    }

    /// The requests the fake accepted, in order (only while "connected").
    pub fn requests(&self) -> Vec<PersonalAdminRequest> {
        lock(&self.inner).requests.clone()
    }

    pub fn selection(&self) -> ZoneSelection {
        lock(&self.inner).selection.clone()
    }

    pub fn set_now(&self, t: LocalTime) {
        lock(&self.inner).now = t;
    }

    pub fn set_dst_active(&self, on: bool) {
        lock(&self.inner).dst_active = on;
    }

    pub fn sync(&self) -> SyncState {
        lock(&self.inner).sync.clone()
    }

    fn admin_request(&self, s: &mut ClockState, r: PersonalAdminRequest) -> Result<(), WriteError> {
        r.validate().map_err(WriteError::Invalid)?;
        if !self.admin.load(Ordering::SeqCst) {
            return Err(WriteError::NeedsAdmin(r));
        }
        s.requests.push(r);
        Ok(())
    }

    fn offset(s: &ClockState) -> (i32, bool, bool) {
        let info = s.zones.iter().find(|z| z.key == s.selection.key);
        let has_dst = info.is_some_and(|z| z.has_dst);
        let dst = has_dst && s.selection.auto_dst && s.dst_active;
        (
            info.map_or(0, |z| z.utc_offset_minutes) + if dst { 60 } else { 0 },
            dst,
            has_dst,
        )
    }
}

impl ClockRead for FakeClock {
    fn now(&self) -> Result<ClockSnapshot, Error> {
        let s = lock(&self.inner);
        Ok(ClockSnapshot {
            time: s.now,
            utc_offset_minutes: Self::offset(&s).0,
        })
    }

    fn zone(&self) -> Result<CurrentZone, Error> {
        let s = lock(&self.inner);
        let (offset, dst, has_dst) = Self::offset(&s);
        let name = s
            .zones
            .iter()
            .find(|z| z.key == s.selection.key)
            .map_or_else(|| s.selection.key.to_string(), |z| z.name.clone());
        Ok(CurrentZone {
            key: s.selection.key.clone(),
            name,
            utc_offset_minutes: offset,
            dst_active: dst,
            auto_dst: s.selection.auto_dst,
            has_dst,
        })
    }

    fn zones(&self) -> Result<Vec<ZoneInfo>, Error> {
        Ok(lock(&self.inner).zones.clone())
    }

    fn sync_state(&self) -> Result<SyncState, Error> {
        Ok(lock(&self.inner).sync.clone())
    }
}

impl ClockWrite for FakeClock {
    fn set_zone(&self, key: &ZoneKey, auto_dst: bool) -> Result<ZoneSelection, WriteError> {
        let mut s = lock(&self.inner);
        if !s.zones.iter().any(|z| &z.key == key) {
            return Err(WriteError::Invalid(format!(
                "{key} is not one of the time zones this PC lists"
            )));
        }
        let before = s.selection.clone();
        s.selection = ZoneSelection {
            key: key.clone(),
            auto_dst,
        };
        Ok(before)
    }

    fn set_auto_time(&self, enabled: bool) -> Result<bool, WriteError> {
        let mut s = lock(&self.inner);
        let before = s.sync.auto_time.unwrap_or(false);
        self.admin_request(
            &mut s,
            PersonalAdminRequest::SetAutoTime {
                enabled,
                expected_current: before,
            },
        )?;
        s.sync.auto_time = Some(enabled);
        Ok(before)
    }

    fn set_auto_zone(&self, enabled: bool) -> Result<bool, WriteError> {
        let mut s = lock(&self.inner);
        let before = s.sync.auto_zone.unwrap_or(false);
        self.admin_request(
            &mut s,
            PersonalAdminRequest::SetAutoTimeZone {
                enabled,
                expected_current: before,
            },
        )?;
        s.sync.auto_zone = Some(enabled);
        Ok(before)
    }

    fn set_system_time(&self, unix_seconds: i64) -> Result<(), WriteError> {
        validate_unix_seconds(unix_seconds)?;
        let mut s = lock(&self.inner);
        self.admin_request(&mut s, PersonalAdminRequest::SetSystemTime { unix_seconds })?;
        let offset = Self::offset(&s).0 as i64;
        s.now = LocalTime::from_epoch(unix_seconds + offset * 60);
        Ok(())
    }

    fn sync_now(&self) -> Result<(), WriteError> {
        let mut s = lock(&self.inner);
        self.admin_request(&mut s, PersonalAdminRequest::SyncNow)
    }
}

// --- Region -------------------------------------------------------------------------------

#[derive(Debug)]
struct RegionState {
    formats: Formats,
    defaults: Formats,
    home: GeoLocation,
    locations: Vec<GeoLocation>,
    broadcasts: u32,
    fail_next: Option<String>,
}

/// Fake regional settings. Cheap to clone; clones share state.
#[derive(Clone, Debug)]
pub struct FakeRegion {
    inner: Arc<Mutex<RegionState>>,
}

fn us_formats() -> Formats {
    Formats {
        locale: "en-US".into(),
        short_date: "M/d/yyyy".into(),
        long_date: "dddd, MMMM d, yyyy".into(),
        short_time: "h:mm tt".into(),
        long_time: "h:mm:ss tt".into(),
        first_day: 6,
        decimal: ".".into(),
        thousands: ",".into(),
        grouping: vec![3, 0],
        currency_symbol: "$".into(),
        currency_position: 0,
        currency_digits: 2,
        measurement: Measurement::Us,
        list_separator: ",".into(),
    }
}

fn geo(code: &str, name: &str) -> GeoLocation {
    GeoLocation {
        code: code.into(),
        name: name.into(),
    }
}

impl FakeRegion {
    /// English (United States) formats, home location United States.
    pub fn with_fixture() -> FakeRegion {
        FakeRegion {
            inner: Arc::new(Mutex::new(RegionState {
                formats: us_formats(),
                defaults: us_formats(),
                home: geo("US", "United States"),
                locations: vec![
                    geo("DE", "Germany"),
                    geo("FR", "France"),
                    geo("GB", "United Kingdom"),
                    geo("IN", "India"),
                    geo("JP", "Japan"),
                    geo("US", "United States"),
                ],
                broadcasts: 0,
                fail_next: None,
            })),
        }
    }

    pub fn fail_next(&self, message: &str) {
        lock(&self.inner).fail_next = Some(message.into());
    }

    pub fn current(&self) -> Formats {
        lock(&self.inner).formats.clone()
    }

    /// Overrides the whole formats (as another program might).
    pub fn set_current(&self, f: Formats) {
        lock(&self.inner).formats = f;
    }

    pub fn broadcasts(&self) -> u32 {
        lock(&self.inner).broadcasts
    }
}

impl RegionRead for FakeRegion {
    fn formats(&self) -> Result<Formats, Error> {
        Ok(lock(&self.inner).formats.clone())
    }

    fn defaults(&self) -> Result<Formats, Error> {
        Ok(lock(&self.inner).defaults.clone())
    }

    fn names(&self) -> Result<RegionNames, Error> {
        Ok(RegionNames::english())
    }

    fn home_location(&self) -> Result<GeoLocation, Error> {
        Ok(lock(&self.inner).home.clone())
    }

    fn locations(&self) -> Result<Vec<GeoLocation>, Error> {
        Ok(lock(&self.inner).locations.clone())
    }
}

impl RegionWrite for FakeRegion {
    fn set_format(&self, field: FormatField, value: &str) -> Result<String, WriteError> {
        validate_format(field, value).map_err(WriteError::Invalid)?;
        let mut s = lock(&self.inner);
        if let Some(m) = s.fail_next.take() {
            return Err(WriteError::Failed(Error::new("fake region", m)));
        }
        let before = s.formats.get(field);
        s.formats = s.formats.with(field, value);
        s.broadcasts += 1;
        Ok(before)
    }

    fn set_home_location(&self, code: &str) -> Result<GeoLocation, WriteError> {
        let mut s = lock(&self.inner);
        if let Some(m) = s.fail_next.take() {
            return Err(WriteError::Failed(Error::new("fake region", m)));
        }
        let Some(new) = s.locations.iter().find(|l| l.code == code).cloned() else {
            return Err(WriteError::Invalid(format!(
                "{code} is not a known location"
            )));
        };
        let before = std::mem::replace(&mut s.home, new);
        s.broadcasts += 1;
        Ok(before)
    }
}

// --- Accounts -------------------------------------------------------------------------------

/// Fake local accounts.
#[derive(Clone, Debug)]
pub struct FakeAccounts {
    accounts: Arc<Mutex<Vec<Account>>>,
    current: CurrentUser,
}

impl FakeAccounts {
    /// A current administrator, one standard user, and the usual disabled
    /// built-in accounts. The current user has a UAC-filtered token.
    pub fn with_fixture() -> FakeAccounts {
        let built = |name: &str| Account {
            name: name.into(),
            full_name: String::new(),
            enabled: false,
            locked_out: false,
            is_admin: name == "Administrator",
            built_in: true,
            is_current: false,
        };
        let mut v = vec![
            Account {
                name: "alex".into(),
                full_name: "Alex Doe".into(),
                enabled: true,
                locked_out: false,
                is_admin: true,
                built_in: false,
                is_current: true,
            },
            Account {
                name: "sam".into(),
                full_name: "Sam Rivera".into(),
                enabled: true,
                locked_out: false,
                is_admin: false,
                built_in: false,
                is_current: false,
            },
            built("Administrator"),
            built("Guest"),
            built("DefaultAccount"),
            built("WDAGUtilityAccount"),
        ];
        sort_accounts(&mut v);
        FakeAccounts {
            accounts: Arc::new(Mutex::new(v)),
            current: CurrentUser {
                name: "alex".into(),
                elevated: false,
                is_admin: true,
            },
        }
    }

    /// An empty list (the "nothing to show" state).
    pub fn empty() -> FakeAccounts {
        let a = FakeAccounts::with_fixture();
        lock(&a.accounts).clear();
        a
    }
}

impl AccountsRead for FakeAccounts {
    fn list(&self) -> Result<Vec<Account>, Error> {
        Ok(lock(&self.accounts).clone())
    }

    fn current(&self) -> Result<CurrentUser, Error> {
        Ok(self.current.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_write_returns_before_and_broadcasts_once() {
        let f = FakePersonalization::with_fixture();
        let before = f.set_theme(ThemeChange::mode(true)).unwrap();
        assert!(!before.apps_light);
        assert!(f.theme().unwrap().apps_light && f.theme().unwrap().system_light);
        assert_eq!(f.broadcasts(), 1);
        // An empty change writes and broadcasts nothing.
        f.set_theme(ThemeChange::default()).unwrap();
        assert_eq!(f.broadcasts(), 1);
    }

    #[test]
    fn accent_write_and_restore() {
        let f = FakePersonalization::with_fixture();
        let start = f.colour_snapshot().unwrap();
        let (before, after) = f
            .set_accent(AccentChoice::Colour(Rgb::new(0xE8, 0x11, 0x23)))
            .unwrap();
        assert_eq!(before, start);
        assert_eq!(f.accent().unwrap().colour, Rgb::new(0xE8, 0x11, 0x23));
        assert_eq!(f.colour_snapshot().unwrap(), after);
        f.restore_colours(&before).unwrap();
        assert_eq!(f.colour_snapshot().unwrap(), start);
        assert_eq!(f.broadcasts(), 2);
    }

    #[test]
    fn wallpaper_writes_and_restore() {
        let f = FakePersonalization::with_fixture();
        let before = f
            .set_wallpaper(WallpaperChange::Fit(WallpaperFit::Tile))
            .unwrap();
        assert_eq!(before.fit, WallpaperFit::Fill);
        assert_eq!(f.wallpaper().unwrap().fit, WallpaperFit::Tile);
        f.set_wallpaper(WallpaperChange::SolidColour(Rgb::new(1, 2, 3)))
            .unwrap();
        let w = f.wallpaper().unwrap();
        assert_eq!(w.kind, WallpaperKind::SolidColour);
        assert_eq!(w.picture, None);
        assert!(
            f.set_wallpaper(WallpaperChange::Picture("not a path".into()))
                .is_err()
        );
        f.restore_wallpaper(&before).unwrap();
        assert_eq!(f.wallpaper().unwrap(), before);
    }

    #[test]
    fn injected_failure_changes_nothing() {
        let f = FakePersonalization::with_fixture();
        f.fail_next("boom");
        assert!(f.set_theme(ThemeChange::mode(true)).is_err());
        assert!(!f.theme().unwrap().apps_light);
        assert_eq!(f.broadcasts(), 0);
        // Only the next write fails.
        assert!(f.set_theme(ThemeChange::mode(true)).is_ok());
    }

    #[test]
    fn zone_write_returns_before_and_rejects_unknown_zones() {
        let c = FakeClock::with_fixture();
        let tokyo = ZoneKey::new("Tokyo Standard Time").unwrap();
        let before = c.set_zone(&tokyo, false).unwrap();
        assert_eq!(before.key.as_str(), "Pacific Standard Time");
        assert!(before.auto_dst);
        let z = c.zone().unwrap();
        assert_eq!(z.key, tokyo);
        assert_eq!(z.utc_offset_minutes, 540);
        assert!(!z.auto_dst && !z.has_dst);
        let nowhere = ZoneKey::new("Nowhere Standard Time").unwrap();
        assert!(matches!(
            c.set_zone(&nowhere, true),
            Err(WriteError::Invalid(_))
        ));
        assert_eq!(c.selection().key, tokyo);
    }

    #[test]
    fn dst_changes_the_effective_offset_only_when_on() {
        let c = FakeClock::with_fixture();
        c.set_dst_active(true);
        assert_eq!(c.zone().unwrap().utc_offset_minutes, -420);
        assert!(c.zone().unwrap().dst_active);
        let key = c.zone().unwrap().key;
        c.set_zone(&key, false).unwrap();
        assert_eq!(c.zone().unwrap().utc_offset_minutes, -480);
        assert_eq!(c.now().unwrap().utc_offset_minutes, -480);
    }

    #[test]
    fn machine_writes_need_the_helper() {
        let c = FakeClock::with_fixture();
        for r in [
            c.set_auto_time(false).map(|_| ()),
            c.set_auto_zone(true).map(|_| ()),
            c.sync_now(),
            c.set_system_time(1_800_000_000),
        ] {
            assert!(matches!(r, Err(WriteError::NeedsAdmin(_))), "{r:?}");
        }
        assert!(c.requests().is_empty());
        assert_eq!(c.sync().auto_time, Some(true));

        c.set_admin_connected(true);
        assert!(c.set_auto_time(false).unwrap());
        assert_eq!(c.sync().auto_time, Some(false));
        c.sync_now().unwrap();
        c.set_system_time(1_800_000_000).unwrap();
        assert_eq!(
            c.requests(),
            vec![
                PersonalAdminRequest::SetAutoTime {
                    enabled: false,
                    expected_current: true,
                },
                PersonalAdminRequest::SyncNow,
                PersonalAdminRequest::SetSystemTime {
                    unix_seconds: 1_800_000_000
                },
            ]
        );
        // The fixture is in Pacific time, so local time is 8 hours behind.
        assert_eq!(c.now().unwrap().unix_seconds(), 1_800_000_000);
    }

    #[test]
    fn the_clock_refuses_out_of_range_times_before_asking_for_admin() {
        let c = FakeClock::with_fixture();
        c.set_admin_connected(true);
        assert!(matches!(c.set_system_time(5), Err(WriteError::Invalid(_))));
        assert!(c.requests().is_empty());
    }

    #[test]
    fn region_writes_validate_and_return_before() {
        let r = FakeRegion::with_fixture();
        let before = r.set_format(FormatField::ShortDate, "yyyy-MM-dd").unwrap();
        assert_eq!(before, "M/d/yyyy");
        assert_eq!(r.formats().unwrap().short_date, "yyyy-MM-dd");
        assert!(r.set_format(FormatField::ShortDate, "nonsense x").is_err());
        assert_eq!(r.formats().unwrap().short_date, "yyyy-MM-dd");
        assert_eq!(r.set_format(FormatField::FirstDay, "0").unwrap(), "6");
        assert_eq!(r.broadcasts(), 2);
        assert_eq!(r.defaults().unwrap().short_date, "M/d/yyyy");
    }

    #[test]
    fn home_location_write() {
        let r = FakeRegion::with_fixture();
        let before = r.set_home_location("DE").unwrap();
        assert_eq!(before.code, "US");
        assert_eq!(r.home_location().unwrap().name, "Germany");
        assert!(r.set_home_location("ZZ").is_err());
        assert_eq!(r.home_location().unwrap().code, "DE");
    }

    #[test]
    fn accounts_fixture_has_hidden_built_ins() {
        let a = FakeAccounts::with_fixture();
        let all = a.list().unwrap();
        assert_eq!(all.len(), 6);
        assert_eq!(all.iter().filter(|x| x.is_listed()).count(), 2);
        assert!(all[0].is_current);
        let me = a.current().unwrap();
        assert!(me.is_admin && !me.elevated);
        assert!(FakeAccounts::empty().list().unwrap().is_empty());
    }
}
