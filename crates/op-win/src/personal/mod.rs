//! How Windows itself looks and is localised: colour mode and accent,
//! wallpaper, date and time, region formats, and the local accounts overview.
//! (OxidePanel's own appearance is [`crate::appearance`].)
//!
//! One module per sub-area, each with types, a read trait, a write trait, a
//! fake and a real implementation (see the crate docs for the pattern):
//!
//! | Module | Reads | Writes |
//! |---|---|---|
//! | [`theme`] | light/dark, transparency, accent, wallpaper | per-user (HKCU, `IDesktopWallpaper`), by the UI process |
//! | [`clock`] | time, zone and zone list, sync state | zone: UI process; clock, auto time, auto zone, sync: the helper |
//! | [`region`] | formats, home location | per-user (`SetLocaleInfoW`), by the UI process |
//! | [`accounts`] | local accounts | none (links to Windows) |
//!
//! Every write returns the state it replaced, so the page can journal it,
//! and has a matching restore for undo. Machine-wide writes that need the
//! elevated helper go through [`admin::PersonalAdminChannel`] and come back
//! as [`WriteError::NeedsAdmin`] until a helper is connected.
//!
//! Nothing here is run against the real system in tests: reads may run live,
//! the real write implementations are reviewed but never executed.

pub mod accounts;
pub mod admin;
pub mod clock;
mod fake;
pub mod region;
pub mod theme;

#[cfg(windows)]
mod real;
#[cfg(windows)]
pub(crate) mod reg;

pub use accounts::{Account, AccountsRead, CurrentUser};
pub use admin::{
    NoAdmin, PersonalAdminChannel, PersonalAdminError, PersonalAdminRequest, RecordingAdmin,
};
pub use clock::{
    ClockRead, ClockSnapshot, ClockWrite, CurrentZone, LocalTime, SyncService, SyncState, ZoneInfo,
    ZoneKey, ZoneSelection,
};
pub use fake::{FakeAccounts, FakeClock, FakePersonalization, FakeRegion};
#[cfg(windows)]
pub use real::{SystemAccounts, SystemClock, SystemPersonalization, SystemRegion};
pub use region::{
    FormatField, Formats, GeoLocation, Measurement, Preview, RegionNames, RegionRead, RegionWrite,
    preview,
};
pub use theme::{
    AccentChoice, AccentState, ColourSnapshot, PersonalizationRead, PersonalizationWrite,
    ThemeChange, ThemeState, WallpaperChange, WallpaperFit, WallpaperKind, WallpaperState,
};

use crate::Error;

/// Why a write did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// The change needs the elevated helper, which is not connected. The page
    /// shows a "needs administrator" state, never a crash.
    NeedsAdmin(PersonalAdminRequest),
    /// The value was refused before anything was written (an unknown zone, a
    /// malformed pattern, an out-of-range time).
    Invalid(String),
    /// The helper refused, or Windows failed the call.
    Failed(Error),
}

impl WriteError {
    /// Maps a helper failure for `request`.
    pub fn from_admin(request: &PersonalAdminRequest, e: PersonalAdminError) -> WriteError {
        match e {
            PersonalAdminError::NotAvailable => WriteError::NeedsAdmin(request.clone()),
            PersonalAdminError::Refused(m) | PersonalAdminError::Failed(m) => {
                WriteError::Failed(Error::new("administrator helper", m))
            }
        }
    }

    /// True when only the elevated helper can make this change.
    pub fn needs_admin(&self) -> bool {
        matches!(self, WriteError::NeedsAdmin(_))
    }
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::NeedsAdmin(r) => write!(f, "needs administrator to {}", r.describe()),
            WriteError::Invalid(m) => f.write_str(m),
            WriteError::Failed(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for WriteError {}

impl From<Error> for WriteError {
    fn from(e: Error) -> WriteError {
        WriteError::Failed(e)
    }
}
