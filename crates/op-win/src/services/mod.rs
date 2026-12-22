//! Windows services: list, status, start type, start and stop.
//!
//! - **Read:** [`ServiceRead`] has a fast call ([`ServiceRead::list`]: names,
//!   display names and run state straight from the service control manager,
//!   about a millisecond) and a slow one ([`ServiceRead::config`]: start
//!   type, delayed start, description, dependencies and account, about half
//!   a second for every service). Pages paint the first, then merge the
//!   second with [`merge_config`].
//! - **Write:** [`ServiceWrite`]. Start and stop try the UI process first and
//!   fall back to the elevated helper when the service's access control list
//!   denies the user ([`WriteError::NeedsAdmin`] until a helper is
//!   connected). Changing the start type always needs the helper: no
//!   unelevated token may change service configuration.
//! - **Fake:** [`FakeServices`] simulates state transitions, the dependency
//!   refusal and the permission split.
//!
//! Drivers are out of scope (`SERVICE_WIN32` types only). Per-user service
//! instances (`Name_1a2b3c`) are hidden; the template carries the settings.

mod fake;
#[cfg(windows)]
mod real;

pub use fake::FakeServices;
#[cfg(windows)]
pub use real::SystemServices;

use crate::Error;
use crate::startup::WriteError;

/// The run state of a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServiceState {
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
}

impl ServiceState {
    /// From `dwCurrentState`.
    pub fn from_raw(raw: u32) -> ServiceState {
        match raw {
            1 => ServiceState::Stopped,
            2 => ServiceState::StartPending,
            3 => ServiceState::StopPending,
            4 => ServiceState::Running,
            5 => ServiceState::ContinuePending,
            6 => ServiceState::PausePending,
            7 => ServiceState::Paused,
            _ => ServiceState::Stopped,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ServiceState::Stopped => "Stopped",
            ServiceState::StartPending => "Starting",
            ServiceState::StopPending => "Stopping",
            ServiceState::Running => "Running",
            ServiceState::ContinuePending => "Resuming",
            ServiceState::PausePending => "Pausing",
            ServiceState::Paused => "Paused",
        }
    }

    /// True while the service is up or coming up.
    pub fn is_active(self) -> bool {
        !matches!(self, ServiceState::Stopped | ServiceState::StopPending)
    }

    /// A string for the undo journal.
    pub fn journal_id(self) -> &'static str {
        if self.is_active() {
            "running"
        } else {
            "stopped"
        }
    }
}

/// When a service starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartMode {
    /// Automatic.
    Auto,
    /// Automatic (delayed start): auto start plus the delayed flag.
    AutoDelayed,
    Manual,
    Disabled,
}

impl StartMode {
    /// Every mode in menu order.
    pub const ALL: [StartMode; 4] = [
        StartMode::Auto,
        StartMode::AutoDelayed,
        StartMode::Manual,
        StartMode::Disabled,
    ];

    /// From `dwStartType` and the delayed flag. Boot and system starts are
    /// for drivers: `None`.
    pub fn from_raw(start_type: u32, delayed: bool) -> Option<StartMode> {
        match start_type {
            2 if delayed => Some(StartMode::AutoDelayed),
            2 => Some(StartMode::Auto),
            3 => Some(StartMode::Manual),
            4 => Some(StartMode::Disabled),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StartMode::Auto => "Automatic",
            StartMode::AutoDelayed => "Automatic (delayed)",
            StartMode::Manual => "Manual",
            StartMode::Disabled => "Disabled",
        }
    }

    /// A string for the undo journal.
    pub fn journal_id(self) -> &'static str {
        match self {
            StartMode::Auto => "auto",
            StartMode::AutoDelayed => "auto-delayed",
            StartMode::Manual => "manual",
            StartMode::Disabled => "disabled",
        }
    }

    /// Parses [`StartMode::journal_id`].
    pub fn from_journal_id(s: &str) -> Option<StartMode> {
        StartMode::ALL.into_iter().find(|m| m.journal_id() == s)
    }
}

/// One service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceInfo {
    /// The service name (the key used by every call).
    pub name: String,
    pub display_name: String,
    pub state: ServiceState,
    /// Whether the service accepts a stop request right now.
    pub accepts_stop: bool,
    /// Filled by [`merge_config`]; `None` until then or when unreadable.
    pub start: Option<StartMode>,
    pub description: String,
    /// Service names this one depends on.
    pub dependencies: Vec<String>,
    /// The account it runs as, e.g. `LocalSystem`.
    pub account: String,
    /// Started by an event (device arrival, network) rather than at boot.
    pub trigger_start: bool,
}

impl ServiceInfo {
    /// A service with only the fast fields.
    pub fn basic(
        name: impl Into<String>,
        display_name: impl Into<String>,
        state: ServiceState,
        accepts_stop: bool,
    ) -> ServiceInfo {
        ServiceInfo {
            name: name.into(),
            display_name: display_name.into(),
            state,
            accepts_stop,
            start: None,
            description: String::new(),
            dependencies: Vec::new(),
            account: String::new(),
            trigger_start: false,
        }
    }
}

/// The slow fields of one service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfig {
    pub name: String,
    pub start: Option<StartMode>,
    pub description: String,
    pub dependencies: Vec<String>,
    pub account: String,
    pub trigger_start: bool,
}

/// Fills in the slow fields. Services without a config entry keep theirs.
pub fn merge_config(services: &mut [ServiceInfo], configs: Vec<ServiceConfig>) {
    let by_name: std::collections::HashMap<String, ServiceConfig> = configs
        .into_iter()
        .map(|c| (c.name.to_ascii_lowercase(), c))
        .collect();
    for s in services {
        if let Some(c) = by_name.get(&s.name.to_ascii_lowercase()) {
            s.start = c.start;
            s.description = c.description.clone();
            s.dependencies = c.dependencies.clone();
            s.account = c.account.clone();
            s.trigger_start = c.trigger_start;
        }
    }
}

/// Splits a `lpDependencies` list: drops load-order groups (`+Group`) and
/// empty entries.
pub fn parse_dependencies(items: &[String]) -> Vec<String> {
    items
        .iter()
        .filter(|s| !s.is_empty() && !s.starts_with('+'))
        .cloned()
        .collect()
}

/// Whether a service matches a filter typed in the search box (name,
/// display name or description, case-insensitive, every word must match).
pub fn matches_filter(s: &ServiceInfo, filter: &str) -> bool {
    let hay = format!("{} {} {}", s.name, s.display_name, s.description).to_lowercase();
    filter
        .split_whitespace()
        .all(|w| hay.contains(&w.to_lowercase()))
}

/// Services nothing may stop or reconfigure from here. Windows would refuse
/// most of these anyway; the list keeps a mistaken click from taking the
/// session down. Names are compared case-insensitively.
pub const PROTECTED: &[&str] = &[
    "rpcss",
    "rpceptmapper",
    "dcomlaunch",
    "lsm",
    "samss",
    "lsass",
    "wininit",
    "services",
    "eventlog",
    "coremessagingregistrar",
    "brokerinfrastructure",
    "systemeventsbroker",
    "gpsvc",
    "profsvc",
    "userinit",
    "termservice",
    "bfe",
    "mpssvc",
    "cryptsvc",
    "trustedinstaller",
    "windefend",
    "wscsvc",
    "sense",
    "securityhealthservice",
];

/// Whether `name` is in [`PROTECTED`].
pub fn is_protected(name: &str) -> bool {
    PROTECTED.iter().any(|p| p.eq_ignore_ascii_case(name))
}

/// Checks a service name before any write. Names are at most 256
/// characters and cannot contain `\` or `/` (the SCM's own rules); the
/// helper additionally checks the name against its own enumeration.
pub fn validate_name(name: &str) -> Result<(), WriteError> {
    if name.is_empty() || name.chars().count() > 256 {
        return Err(WriteError::Refused("not a valid service name".into()));
    }
    if name
        .chars()
        .any(|c| c == '\\' || c == '/' || c == '\0' || c.is_control())
    {
        return Err(WriteError::Refused("not a valid service name".into()));
    }
    Ok(())
}

/// Like [`validate_name`], plus the protected list (stop and
/// reconfiguration only).
pub fn validate_for_change(name: &str) -> Result<(), WriteError> {
    validate_name(name)?;
    if is_protected(name) {
        return Err(WriteError::Refused(format!(
            "{name} is a core Windows service and is not changed from here."
        )));
    }
    Ok(())
}

/// Reads services. Blocking; call off the UI thread.
pub trait ServiceRead: Send + Sync {
    /// Every Win32 service with name, display name and run state only.
    fn list(&self) -> Result<Vec<ServiceInfo>, Error>;
    /// Start type, description, dependencies and account for every service.
    fn config(&self) -> Result<Vec<ServiceConfig>, Error>;
    /// The current run state of one service.
    fn state(&self, name: &str) -> Result<ServiceState, Error>;
    /// The start mode of one service, for undo's compare-and-set.
    fn start_mode(&self, name: &str) -> Result<Option<StartMode>, Error>;
}

/// Changes services. Blocking; call off the UI thread.
pub trait ServiceWrite: Send + Sync {
    /// Starts a service and returns its state afterwards.
    fn start(&self, name: &str) -> Result<ServiceState, WriteError>;
    /// Stops a service (refusing while running services depend on it) and
    /// returns its state afterwards.
    fn stop(&self, name: &str) -> Result<ServiceState, WriteError>;
    /// Changes the start type and returns the previous one. Always needs
    /// the elevated helper.
    fn set_start(&self, name: &str, mode: StartMode) -> Result<StartMode, WriteError>;
}

#[cfg(test)]
mod tests;
