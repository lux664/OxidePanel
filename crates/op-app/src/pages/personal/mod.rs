//! Personal pages: how Windows itself looks and is localised. (OxidePanel's
//! own appearance is `pages/appearance.rs`.)
//!
//! Four pages share one OS backend ([`PersonalBackend`]): the real `op-win`
//! implementations in the app, fakes in tests.
//!
//! **Who writes what.**
//! - The UI process itself, without elevation, writes per-user state: colour
//!   mode, transparency, accent, wallpaper fit (HKCU and `IDesktopWallpaper`),
//!   the regional formats and home location (`SetLocaleInfoW`,
//!   `SetUserGeoName`), and the **time zone** and its daylight-saving switch
//!   (`SetDynamicTimeZoneInformation`, which only needs a privilege the
//!   unelevated token already holds). The zone is machine-wide state, so its
//!   journal ops carry `Scope::Machine`, but no helper is involved and its
//!   undo stays in [`datetime::DatetimeApplier`]. Only if Windows denies
//!   that write does the zone go to the helper (`SetTimeZone`); that entry
//!   then carries helper journal ids and undoes through the helper.
//! - The elevated helper session does: automatic time, automatic time zone
//!   and "sync now" (`PersonalAdminRequest`); setting the clock exists as a
//!   request but no page sends it. Where the helper cannot start (a
//!   development build without the owner's opt-in) the page shows those as
//!   read-only with a link to Windows.

mod accounts;
mod colours;
mod datetime;
mod region;

use crate::page::{Appliers, PageInfo};
use crate::state::Services;
use gpui::App;
use op_core::{ApplyError, Category, ChangeOp, MsSettingsUri, Scope, Value};
use op_win::launcher::External;
use op_win::personal::{
    AccountsRead, ClockRead, ClockWrite, PersonalizationRead, PersonalizationWrite, RegionRead,
    RegionWrite,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const CAT: Category = Category::PersonalAndDevices;

/// Journal area of colour, accent and wallpaper changes.
pub(crate) const COLOURS_AREA: &str = "personal.colours";
/// Journal area of time zone changes.
pub(crate) const DATETIME_AREA: &str = "personal.datetime";
/// Journal area of regional format changes.
pub(crate) const REGION_AREA: &str = "personal.region";

/// This module's pages.
pub static PAGES: &[PageInfo] = &[colours::INFO, datetime::INFO, region::INFO, accounts::INFO];

/// Journal appliers for the areas this module writes.
pub fn appliers() -> Appliers {
    let b = current_backend();
    vec![
        (
            COLOURS_AREA,
            Box::new(colours::ColoursApplier {
                read: b.pers_read.clone(),
                write: b.pers_write.clone(),
            }),
        ),
        (
            DATETIME_AREA,
            Box::new(datetime::DatetimeApplier {
                read: b.clock_read.clone(),
                write: b.clock_write.clone(),
            }),
        ),
        (
            REGION_AREA,
            Box::new(region::RegionApplier {
                read: b.region_read.clone(),
                write: b.region_write.clone(),
            }),
        ),
    ]
}

// --- The backend -----------------------------------------------------------------

/// Every OS call the personal pages make.
#[derive(Clone)]
pub struct PersonalBackend {
    pub pers_read: Arc<dyn PersonalizationRead>,
    pub pers_write: Arc<dyn PersonalizationWrite>,
    pub clock_read: Arc<dyn ClockRead>,
    pub clock_write: Arc<dyn ClockWrite>,
    pub region_read: Arc<dyn RegionRead>,
    pub region_write: Arc<dyn RegionWrite>,
    pub accounts_read: Arc<dyn AccountsRead>,
    /// Whether the elevated helper is connected. The controls for machine-wide
    /// clock changes are live only when it is.
    pub admin: Arc<AtomicBool>,
}

impl PersonalBackend {
    /// Whether machine-wide changes can be made right now.
    pub fn admin_available(&self) -> bool {
        self.admin.load(Ordering::SeqCst)
    }

    /// The real implementations. Machine-wide clock writes go to the
    /// elevated helper session; where it cannot start they are typed "needs
    /// administrator" errors.
    #[cfg(not(test))]
    pub fn system() -> PersonalBackend {
        use crate::helper::channels::HelperPersonal;
        use op_win::personal::{SystemAccounts, SystemClock, SystemPersonalization, SystemRegion};
        let session = crate::helper::session();
        let admin = session.can_launch();
        let clock = Arc::new(SystemClock::new(Arc::new(HelperPersonal(session))));
        PersonalBackend {
            pers_read: Arc::new(SystemPersonalization),
            pers_write: Arc::new(SystemPersonalization),
            clock_read: clock.clone(),
            clock_write: clock,
            region_read: Arc::new(SystemRegion),
            region_write: Arc::new(SystemRegion),
            accounts_read: Arc::new(SystemAccounts),
            admin: Arc::new(AtomicBool::new(admin)),
        }
    }
}

#[cfg(not(test))]
pub(crate) fn current_backend() -> PersonalBackend {
    use std::sync::OnceLock;
    static BACKEND: OnceLock<PersonalBackend> = OnceLock::new();
    BACKEND.get_or_init(PersonalBackend::system).clone()
}

#[cfg(test)]
pub(crate) use test_backend::{current_backend, fakes};

#[cfg(test)]
mod test_backend {
    use super::*;
    use op_win::personal::{FakeAccounts, FakeClock, FakePersonalization, FakeRegion};

    /// The fakes behind the backend of the current test thread.
    #[derive(Clone)]
    pub struct FakeSet {
        pub pers: FakePersonalization,
        pub clock: FakeClock,
        pub region: FakeRegion,
        pub accounts: FakeAccounts,
        pub admin: Arc<AtomicBool>,
        /// Replaces the clock fake as the page's writer (a test that sends
        /// through a scripted helper).
        pub clock_write: Arc<std::sync::Mutex<Option<Arc<dyn ClockWrite>>>>,
    }

    impl FakeSet {
        /// Pretends the elevated helper is (not) connected.
        pub fn set_admin(&self, connected: bool) {
            self.admin.store(connected, Ordering::SeqCst);
            self.clock.set_admin_connected(connected);
        }
    }

    thread_local! {
        static FAKES: FakeSet = FakeSet {
            pers: FakePersonalization::with_fixture(),
            clock: FakeClock::with_fixture(),
            region: FakeRegion::with_fixture(),
            accounts: FakeAccounts::with_fixture(),
            admin: Arc::new(AtomicBool::new(false)),
            clock_write: Arc::default(),
        };
    }

    /// The fakes for this test (each test runs on its own thread).
    pub fn fakes() -> FakeSet {
        FAKES.with(Clone::clone)
    }

    pub fn current_backend() -> PersonalBackend {
        let f = fakes();
        PersonalBackend {
            pers_read: Arc::new(f.pers.clone()),
            pers_write: Arc::new(f.pers),
            clock_read: Arc::new(f.clock.clone()),
            clock_write: f
                .clock_write
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| Arc::new(f.clock)),
            region_read: Arc::new(f.region.clone()),
            region_write: Arc::new(f.region),
            accounts_read: Arc::new(f.accounts),
            admin: f.admin,
        }
    }
}

// --- Shared helpers ------------------------------------------------------------------

/// Opens a Windows Settings page (off the UI thread).
pub(crate) fn open_settings(uri: &'static str, cx: &mut App) {
    let launcher = cx.global::<Services>().launcher.clone();
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = launcher.open(External::MsSettings(MsSettingsUri::new(uri))) {
                log::error!("{e}");
            }
        })
        .detach();
}

/// How far a read has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Load {
    Loading,
    Ready,
    Failed(String),
}

/// A journal op for a per-user (UI process) write.
pub(crate) fn user_op(area: &str, key: &str, before: Value, after: Value) -> ChangeOp {
    ChangeOp {
        area: area.into(),
        key: key.into(),
        scope: Scope::User,
        before,
        after,
    }
}

pub(crate) fn text_of(v: &Value) -> Option<&str> {
    match v {
        Value::Text(s) => Some(s),
        _ => None,
    }
}

pub(crate) fn bool_of(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

pub(crate) fn failed(e: impl std::fmt::Display) -> ApplyError {
    ApplyError::Failed(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_belongs_to_the_category_and_has_entries() {
        for p in PAGES {
            assert_eq!(p.category, CAT);
            assert!(!p.entries.is_empty(), "{}", p.id.as_str());
            assert!(p.id.as_str().starts_with("personal."));
        }
    }

    #[test]
    fn areas_are_prefixed_and_distinct() {
        let areas = [COLOURS_AREA, DATETIME_AREA, REGION_AREA];
        for a in areas {
            assert!(a.starts_with("personal."));
        }
        assert_eq!(
            appliers().iter().map(|(a, _)| *a).collect::<Vec<_>>(),
            areas
        );
    }
}
