//! Machine-wide writes the elevated helper will be asked to do.
//!
//! **Local shim.** The real requests belong in `op-proto`'s `Request` enum,
//! which the main session owns. Until then this module holds the closed set
//! of typed requests the personal area needs, the channel trait the helper
//! client will implement, and the typed error returned when no helper is
//! connected. No variant carries a path, a registry key or a command line.
//!
//! The real clock takes an `Arc<dyn PersonalAdminChannel>`. Today that is
//! [`NoAdmin`]; plugging the helper in means passing another channel.

use std::sync::{Arc, Mutex};

/// Lowest and highest instant the clock may be set to (Unix seconds):
/// 2020-01-01T00:00:00Z to 2100-01-01T00:00:00Z. The helper must re-check.
pub const MIN_SET_TIME: i64 = 1_577_836_800;
pub const MAX_SET_TIME: i64 = 4_102_444_800;

/// One request for the elevated helper. Closed set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonalAdminRequest {
    /// Set the system clock to this UTC instant, bounded to
    /// [`MIN_SET_TIME`]..=[`MAX_SET_TIME`]. Not exactly reversible.
    SetSystemTime { unix_seconds: i64 },
    /// Turn automatic time (the Windows Time service's NTP client) on or off.
    SetAutoTime {
        enabled: bool,
        /// The value the UI read; the helper refuses if it moved.
        expected_current: bool,
    },
    /// Turn "set time zone automatically" on or off (the `tzautoupdate`
    /// service's start type).
    SetAutoTimeZone {
        enabled: bool,
        expected_current: bool,
    },
    /// Ask the Windows Time service to synchronise now.
    SyncNow,
    /// Fallback only: set the time zone when the unelevated token cannot
    /// (the privilege is normally already in it). The key must be one the
    /// helper enumerates from the system's own zone list.
    SetTimeZone {
        key: String,
        auto_dst: bool,
        /// The zone and DST switch read before the local attempt.
        expected_key: String,
        expected_auto_dst: bool,
    },
}

impl PersonalAdminRequest {
    /// A short phrase for "needs administrator" messages.
    pub fn describe(&self) -> String {
        match self {
            PersonalAdminRequest::SetSystemTime { .. } => "set the clock".into(),
            PersonalAdminRequest::SetAutoTime { enabled, .. } => format!(
                "turn automatic time {}",
                if *enabled { "on" } else { "off" }
            ),
            PersonalAdminRequest::SetAutoTimeZone { enabled, .. } => format!(
                "turn automatic time zone {}",
                if *enabled { "on" } else { "off" }
            ),
            PersonalAdminRequest::SyncNow => "synchronise the clock now".into(),
            PersonalAdminRequest::SetTimeZone { .. } => "change the time zone".into(),
        }
    }

    /// Checks the parameters the way the helper must.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            PersonalAdminRequest::SetSystemTime { unix_seconds }
                if !(MIN_SET_TIME..=MAX_SET_TIME).contains(unix_seconds) =>
            {
                Err("that date is outside the range the clock can be set to".into())
            }
            PersonalAdminRequest::SetTimeZone {
                key, expected_key, ..
            } if !crate::personal::clock::ZoneKey::is_valid(key)
                || !crate::personal::clock::ZoneKey::is_valid(expected_key) =>
            {
                Err("not a valid time zone id".into())
            }
            _ => Ok(()),
        }
    }
}

/// Why the helper could not carry out a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonalAdminError {
    /// No elevated helper is running.
    NotAvailable,
    /// The helper refused (validation or policy).
    Refused(String),
    /// The helper tried and Windows failed the call.
    Failed(String),
}

/// A connection to the elevated helper. Blocking; call off the UI thread.
pub trait PersonalAdminChannel: Send + Sync {
    fn submit(&self, request: &PersonalAdminRequest) -> Result<(), PersonalAdminError>;
}

/// The channel used until the helper exists: every request is unavailable.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoAdmin;

impl PersonalAdminChannel for NoAdmin {
    fn submit(&self, _: &PersonalAdminRequest) -> Result<(), PersonalAdminError> {
        Err(PersonalAdminError::NotAvailable)
    }
}

/// A channel for tests that records requests and can pretend the helper is
/// not running.
#[derive(Clone, Debug, Default)]
pub struct RecordingAdmin {
    inner: Arc<Mutex<RecordingInner>>,
}

#[derive(Debug, Default)]
struct RecordingInner {
    requests: Vec<PersonalAdminRequest>,
    unavailable: bool,
}

impl RecordingAdmin {
    /// A helper that accepts everything.
    pub fn new() -> RecordingAdmin {
        RecordingAdmin::default()
    }

    /// A helper that is not running.
    pub fn unavailable() -> RecordingAdmin {
        let a = RecordingAdmin::default();
        a.inner.lock().unwrap().unavailable = true;
        a
    }

    /// Every request received, in order.
    pub fn requests(&self) -> Vec<PersonalAdminRequest> {
        self.inner.lock().unwrap().requests.clone()
    }
}

impl PersonalAdminChannel for RecordingAdmin {
    fn submit(&self, request: &PersonalAdminRequest) -> Result<(), PersonalAdminError> {
        let mut g = self.inner.lock().unwrap();
        if g.unavailable {
            return Err(PersonalAdminError::NotAvailable);
        }
        g.requests.push(request.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_admin_maps_to_needs_admin() {
        let req = PersonalAdminRequest::SyncNow;
        let e = NoAdmin.submit(&req).unwrap_err();
        let w = crate::personal::WriteError::from_admin(&req, e);
        assert!(w.needs_admin());
        assert!(w.to_string().contains("synchronise"));
    }

    #[test]
    fn recording_records_and_can_be_unavailable() {
        let a = RecordingAdmin::new();
        a.submit(&PersonalAdminRequest::SetAutoTime {
            enabled: true,
            expected_current: false,
        })
        .unwrap();
        assert_eq!(a.requests().len(), 1);
        let off = RecordingAdmin::unavailable();
        assert_eq!(
            off.submit(&PersonalAdminRequest::SyncNow),
            Err(PersonalAdminError::NotAvailable)
        );
        assert!(off.requests().is_empty());
    }

    #[test]
    fn validation_bounds_the_clock_and_the_zone_key() {
        assert!(
            PersonalAdminRequest::SetSystemTime {
                unix_seconds: 1_800_000_000
            }
            .validate()
            .is_ok()
        );
        for bad in [0, MIN_SET_TIME - 1, MAX_SET_TIME + 1, i64::MIN] {
            assert!(
                PersonalAdminRequest::SetSystemTime { unix_seconds: bad }
                    .validate()
                    .is_err()
            );
        }
        let zone = |k: &str| PersonalAdminRequest::SetTimeZone {
            key: k.into(),
            auto_dst: true,
            expected_key: "UTC".into(),
            expected_auto_dst: true,
        };
        assert!(zone("W. Europe Standard Time").validate().is_ok());
        assert!(zone("").validate().is_err());
        assert!(zone("..\\..\\x").validate().is_err());
    }
}
