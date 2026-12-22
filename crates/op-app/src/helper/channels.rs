//! Each op-win area's machine-write trait, implemented over the helper
//! session. Pages build their services with these and keep calling op-win.
//!
//! Errors map into each area's own error type; the full user-facing
//! sentence also goes to the current [`super::capture`], so a page can show
//! it instead of its generic text.

use std::sync::Arc;

use op_proto::{HelperError, Reply, Request};
use op_win::Error;
use op_win::network::{HelperRequest, NetError, NetworkMachineWrite};
use op_win::personal::admin::{PersonalAdminChannel, PersonalAdminError, PersonalAdminRequest};
use op_win::power::{PowerError, PowerHelperRequest, PowerMachineWrite};
use op_win::startup::{AdminChannel, AdminError, AdminRequest};

use super::{Failure, HelperSession, convert, note_failure};

/// Converts, then sends. A conversion refusal is noted like any failure.
fn send(session: &Arc<HelperSession>, request: Result<Request, Failure>) -> Result<Reply, Failure> {
    match request {
        Ok(r) => session.send(r),
        Err(f) => {
            note_failure(&f);
            Err(f)
        }
    }
}

/// How a failure reads to an area: the helper could not be reached at all,
/// the request was refused for a reason the user can act on, or something
/// failed.
enum Kind {
    Unreachable,
    Refused,
    Conflict,
    NotFound,
    Invalid,
    Failed,
}

fn kind(f: &Failure) -> Kind {
    match f {
        Failure::NotAllowed(_) => Kind::Unreachable,
        Failure::Declined | Failure::Withheld => Kind::Refused,
        Failure::Unsupported(_) => Kind::Invalid,
        Failure::StartFailed(_)
        | Failure::VersionMismatch { .. }
        | Failure::Lost
        | Failure::Unsent
        | Failure::StillFinishing
        | Failure::JournalInUse => Kind::Failed,
        Failure::Refused(e) => match e {
            HelperError::InvalidParameter { .. } => Kind::Invalid,
            HelperError::NotFound { .. } => Kind::NotFound,
            HelperError::Conflict { .. } => Kind::Conflict,
            HelperError::PolicyDenied { .. }
            | HelperError::Unsupported
            | HelperError::NotImplemented => Kind::Refused,
            HelperError::Os { .. }
            | HelperError::TimedOut { .. }
            | HelperError::JournalUnavailable { .. } => Kind::Failed,
        },
    }
}

const CONTEXT: &str = "administrator helper";

// ------------------------------------------------------------------ apps

/// Startup entries and services.
#[derive(Clone)]
pub struct HelperAdmin(pub Arc<HelperSession>);

impl AdminChannel for HelperAdmin {
    fn submit(&self, request: &AdminRequest) -> Result<(), AdminError> {
        send(&self.0, convert::admin_request(request))
            .map(drop)
            .map_err(|f| admin_error(&f))
    }
}

pub fn admin_error(f: &Failure) -> AdminError {
    match kind(f) {
        Kind::Unreachable => AdminError::NotAvailable,
        Kind::Refused | Kind::Conflict | Kind::NotFound | Kind::Invalid => {
            AdminError::Refused(f.message())
        }
        Kind::Failed => AdminError::Failed(f.message()),
    }
}

// ------------------------------------------------------------------ network

/// DNS, IPv4, adapters, network category, hosts file, DNS cache.
#[derive(Clone)]
pub struct HelperNet(pub Arc<HelperSession>);

impl NetworkMachineWrite for HelperNet {
    fn helper_available(&self) -> bool {
        self.0.can_launch()
    }

    fn send(&self, request: HelperRequest) -> Result<(), NetError> {
        send(&self.0, convert::net_request(&request))
            .map(drop)
            .map_err(|f| net_error(&f, request))
    }
}

pub fn net_error(f: &Failure, request: HelperRequest) -> NetError {
    match kind(f) {
        Kind::Unreachable => NetError::NeedsHelper(Box::new(request)),
        Kind::Conflict => NetError::Conflict(f.message()),
        Kind::NotFound => NetError::NotFound(f.message()),
        Kind::Invalid => NetError::Invalid(f.message()),
        Kind::Refused | Kind::Failed => NetError::Os(Error::new(CONTEXT, f.message())),
    }
}

// ------------------------------------------------------------------ power

/// Hibernation and Fast Startup.
#[derive(Clone)]
pub struct HelperPower(pub Arc<HelperSession>);

impl HelperPower {
    fn run(&self, request: PowerHelperRequest) -> Result<(), PowerError> {
        send(&self.0, Ok(convert::power_request(&request)))
            .map(drop)
            .map_err(|f| power_error(&f, request))
    }
}

impl PowerMachineWrite for HelperPower {
    fn set_hibernate(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError> {
        self.run(PowerHelperRequest::SetHibernation {
            enabled,
            expected_current,
        })
    }

    fn set_fast_startup(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError> {
        self.run(PowerHelperRequest::SetFastStartup {
            enabled,
            expected_current,
        })
    }
}

pub fn power_error(f: &Failure, request: PowerHelperRequest) -> PowerError {
    match kind(f) {
        Kind::Unreachable => PowerError::NeedsHelper(Box::new(request)),
        Kind::Conflict => PowerError::Conflict(f.message()),
        Kind::NotFound => PowerError::NotFound(f.message()),
        Kind::Invalid => PowerError::Invalid(f.message()),
        Kind::Refused | Kind::Failed => PowerError::Os(Error::new(CONTEXT, f.message())),
    }
}

// ------------------------------------------------------------------ date and time

/// Automatic time and zone, sync, the time-zone fallback, setting the clock.
#[derive(Clone)]
pub struct HelperPersonal(pub Arc<HelperSession>);

impl PersonalAdminChannel for HelperPersonal {
    fn submit(&self, request: &PersonalAdminRequest) -> Result<(), PersonalAdminError> {
        send(&self.0, Ok(convert::personal_request(request)))
            .map(drop)
            .map_err(|f| personal_error(&f))
    }
}

pub fn personal_error(f: &Failure) -> PersonalAdminError {
    match kind(f) {
        Kind::Unreachable => PersonalAdminError::NotAvailable,
        Kind::Refused | Kind::Conflict | Kind::NotFound | Kind::Invalid => {
            PersonalAdminError::Refused(f.message())
        }
        Kind::Failed => PersonalAdminError::Failed(f.message()),
    }
}
