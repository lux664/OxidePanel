//! Machine-wide writes: what the elevated helper will be asked to do.
//!
//! **Local shim.** The real requests belong in `op-proto`'s `Request` enum,
//! which the main session owns. Until the helper exists, this module holds
//! the typed request each machine-wide write needs, a channel trait the
//! helper client will implement, and the typed error every write returns
//! when no helper is connected. Pages never see a registry key or a command
//! line: only these closed variants, whose strings the helper validates
//! against its own enumeration.
//!
//! The write implementations in `startup`, `services` and `apps` take an
//! `Arc<dyn AdminChannel>`. Today that is [`NoAdmin`]; plugging the helper in
//! later means passing a different channel, with no page change.

use crate::Error;
use crate::services::{ServiceState, StartMode};
use std::sync::{Arc, Mutex};

/// Which `StartupApproved` list a machine entry lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovedList {
    /// `...\StartupApproved\Run`
    Run,
    /// `...\StartupApproved\Run32` (the 32-bit `Run` key)
    Run32,
    /// `...\StartupApproved\StartupFolder`
    StartupFolder,
}

/// One request for the elevated helper. Closed set: no paths, no keys, no
/// command lines. Names must match something the helper enumerates itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminRequest {
    /// Write the machine-wide `StartupApproved` value for one entry.
    SetMachineStartupApproved {
        list: ApprovedList,
        name: String,
        enabled: bool,
        /// Whether the entry was enabled when the UI read it. The helper
        /// refuses the change if that is no longer true.
        expected_current: bool,
    },
    /// Enable or disable one scheduled task (by its full path).
    SetTaskEnabled { path: String, enabled: bool },
    /// Change a service's start type (and the delayed flag).
    SetServiceStart {
        name: String,
        start: StartMode,
        /// The start type the UI read.
        expected_current: StartMode,
    },
    /// Start a service the user's token may not start.
    StartService {
        name: String,
        /// The state the UI read.
        expected_state: ServiceState,
    },
    /// Stop a service the user's token may not stop.
    StopService {
        name: String,
        /// The state the UI read.
        expected_state: ServiceState,
    },
}

impl AdminRequest {
    /// A short sentence for "needs administrator" messages.
    pub fn describe(&self) -> String {
        match self {
            AdminRequest::SetMachineStartupApproved { name, enabled, .. } => format!(
                "{} the startup entry {name}",
                if *enabled { "enable" } else { "disable" }
            ),
            AdminRequest::SetTaskEnabled { path, enabled } => format!(
                "{} the scheduled task {path}",
                if *enabled { "enable" } else { "disable" }
            ),
            AdminRequest::SetServiceStart { name, start, .. } => {
                format!("set the start type of {name} to {}", start.label())
            }
            AdminRequest::StartService { name, .. } => format!("start the service {name}"),
            AdminRequest::StopService { name, .. } => format!("stop the service {name}"),
        }
    }
}

/// Why the helper could not carry out a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminError {
    /// No elevated helper is running (the user has not approved the prompt,
    /// or this build has none).
    NotAvailable,
    /// The helper refused (validation or policy).
    Refused(String),
    /// The helper tried and Windows failed the call.
    Failed(String),
}

/// A connection to the elevated helper. Blocking; call off the UI thread.
pub trait AdminChannel: Send + Sync {
    fn submit(&self, request: &AdminRequest) -> Result<(), AdminError>;
}

/// The channel used until the helper exists: every request is unavailable.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoAdmin;

impl AdminChannel for NoAdmin {
    fn submit(&self, _: &AdminRequest) -> Result<(), AdminError> {
        Err(AdminError::NotAvailable)
    }
}

/// A channel for tests that records requests and can be told to succeed
/// or fail. Does not change any state by itself; fakes that want the
/// effect wrap it.
#[derive(Clone, Debug, Default)]
pub struct RecordingAdmin {
    inner: Arc<Mutex<RecordingInner>>,
}

#[derive(Debug, Default)]
struct RecordingInner {
    requests: Vec<AdminRequest>,
    unavailable: bool,
}

impl RecordingAdmin {
    /// An available helper that accepts everything.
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
    pub fn requests(&self) -> Vec<AdminRequest> {
        self.inner.lock().unwrap().requests.clone()
    }
}

impl AdminChannel for RecordingAdmin {
    fn submit(&self, request: &AdminRequest) -> Result<(), AdminError> {
        let mut g = self.inner.lock().unwrap();
        if g.unavailable {
            return Err(AdminError::NotAvailable);
        }
        g.requests.push(request.clone());
        Ok(())
    }
}

/// Why a write did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// The change needs the elevated helper, which is not connected. The
    /// page shows a "needs administrator" state, never a crash.
    NeedsAdmin(AdminRequest),
    /// There is no supported way to do this (packaged-app startup tasks,
    /// policy-enforced entries).
    Unsupported(String),
    /// The thing no longer exists.
    NotFound(String),
    /// Refused on purpose: a protected service, a running dependent, a
    /// value that changed since it was read.
    Refused(String),
    /// Windows failed the call.
    Failed(Error),
}

impl WriteError {
    /// Maps a helper failure for `request`.
    pub fn from_admin(request: &AdminRequest, e: AdminError) -> WriteError {
        match e {
            AdminError::NotAvailable => WriteError::NeedsAdmin(request.clone()),
            AdminError::Refused(m) => WriteError::Refused(m),
            AdminError::Failed(m) => WriteError::Failed(Error::new("administrator helper", m)),
        }
    }

    /// True when only an elevated helper can make this change.
    pub fn needs_admin(&self) -> bool {
        matches!(self, WriteError::NeedsAdmin(_))
    }
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::NeedsAdmin(r) => {
                write!(f, "needs administrator to {}", r.describe())
            }
            WriteError::Unsupported(m) | WriteError::NotFound(m) | WriteError::Refused(m) => {
                f.write_str(m)
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_admin_maps_to_needs_admin() {
        let req = AdminRequest::StopService {
            name: "x".into(),
            expected_state: ServiceState::Running,
        };
        let e = NoAdmin.submit(&req).unwrap_err();
        let w = WriteError::from_admin(&req, e);
        assert!(w.needs_admin());
        assert!(w.to_string().contains("stop the service x"));
    }

    #[test]
    fn recording_admin_records_in_order() {
        let a = RecordingAdmin::new();
        let r1 = AdminRequest::StartService {
            name: "a".into(),
            expected_state: ServiceState::Stopped,
        };
        let r2 = AdminRequest::StopService {
            name: "b".into(),
            expected_state: ServiceState::Running,
        };
        a.submit(&r1).unwrap();
        a.submit(&r2).unwrap();
        assert_eq!(a.requests(), vec![r1, r2]);
        let off = RecordingAdmin::unavailable();
        assert_eq!(
            off.submit(&AdminRequest::StartService {
                name: "a".into(),
                expected_state: ServiceState::Stopped,
            }),
            Err(AdminError::NotAvailable)
        );
        assert!(off.requests().is_empty());
    }
}
