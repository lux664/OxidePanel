//! Network: adapters, DNS (with DNS over HTTPS), proxy, network profile,
//! saved Wi-Fi profiles, the hosts file.
//!
//! # Layout
//!
//! - [`types`] and [`hosts`]: plain data and pure logic (the hidden-adapter
//!   join, validation, journal encodings, the hosts parser). Unit tested
//!   without Windows.
//! - Three traits, split by who may run them:
//!   - [`NetworkRead`]: side-effect-free reads. The real implementation
//!     ([`SystemNetwork`]) may run live.
//!   - [`NetworkUserWrite`]: writes that need no elevation and are done by the
//!     UI process: the per-user proxy, and Wi-Fi connect and delete (their
//!     permission is an ACL on the profile, not "administrator"; an access
//!     denied answer becomes [`NetError::AccessDenied`]).
//!   - [`NetworkMachineWrite`]: every machine-wide write (DNS, hosts file,
//!     network category, adapter on/off, static address, DNS cache flush) as
//!     one typed [`HelperRequest`]. [`SystemNetwork`] contains **no Win32
//!     write code for these**: it answers [`NetError::NeedsHelper`] carrying
//!     the request. When the elevated helper exists, a type that forwards the
//!     request over the pipe implements this one method and is handed to
//!     [`NetService::new`]; nothing else changes.
//! - [`NetService`]: the one object pages use. It reads the prior state,
//!   validates, performs the write and returns the [`op_core::NewChange`] for
//!   the journal. [`NetApplier`] undoes those changes, comparing the current
//!   value with the op's `before` first.
//! - [`FakeNetwork`]: an in-memory implementation of all three traits for
//!   tests and the gallery, with failure injection and a call log.

mod fake;
pub mod hosts;
#[cfg(windows)]
mod real;
mod service;
pub mod types;

pub use fake::FakeNetwork;
pub use hosts::{HostsDoc, HostsEntry, HostsLine};
#[cfg(windows)]
pub use real::SystemNetwork;
pub use service::{AREA_ADAPTER, AREA_DNS, AREA_HOSTS, AREA_IP, AREA_PROFILE, AREA_PROXY, AREAS};
pub use service::{NetApplier, NetService};
pub use types::*;

use crate::Error;

/// Why a network call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetError {
    /// The change needs the elevated helper, which is not available here.
    /// Carries the request that would have been sent.
    NeedsHelper(Box<HelperRequest>),
    /// Windows refused: the user lacks the permission (for example a Wi-Fi
    /// profile whose ACL denies delete).
    AccessDenied(String),
    /// The thing to change no longer exists.
    NotFound(String),
    /// The input was rejected before anything was changed.
    Invalid(String),
    /// The current value is not what the change expected.
    Conflict(String),
    /// A Windows call failed.
    Os(Error),
}

impl NetError {
    /// Show the "needs administrator" state rather than an error.
    pub fn needs_admin(&self) -> bool {
        matches!(self, NetError::NeedsHelper(_) | NetError::AccessDenied(_))
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::NeedsHelper(_) => f.write_str("This change needs administrator rights."),
            NetError::AccessDenied(m) => write!(f, "Windows denied the change: {m}"),
            NetError::NotFound(m) | NetError::Invalid(m) | NetError::Conflict(m) => f.write_str(m),
            NetError::Os(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for NetError {}

impl From<Error> for NetError {
    fn from(e: Error) -> NetError {
        NetError::Os(e)
    }
}

/// Side-effect-free reads. All methods block.
pub trait NetworkRead: Send + Sync {
    /// The adapters Windows shows in Network Connections (virtual filter
    /// devices hidden, disabled adapters included).
    fn adapters(&self) -> Result<Vec<AdapterInfo>, NetError>;

    /// The statically configured DNS servers of one adapter. Fails with
    /// [`NetError::NotFound`] for adapters with no TCP/IP bindings.
    fn dns(&self, adapter: &Guid) -> Result<DnsState, NetError>;

    /// The current user's proxy settings.
    fn proxy(&self) -> Result<ProxyState, NetError>;

    /// Remembered networks and their public/private category.
    fn network_profiles(&self) -> Result<Vec<NetProfile>, NetError>;

    /// Saved Wi-Fi networks. Empty when the PC has no Wi-Fi.
    fn wifi_profiles(&self) -> Result<Vec<WifiProfile>, NetError>;

    /// The hosts file, as text.
    fn hosts(&self) -> Result<String, NetError>;
}

/// Writes the UI process may make itself (no elevation). Blocking.
pub trait NetworkUserWrite: Send + Sync {
    /// Sets the per-user proxy and returns what it replaced.
    fn set_proxy(&self, new: &ProxyState) -> Result<ProxyState, NetError>;

    /// Connects to a saved Wi-Fi network.
    fn wifi_connect(&self, name: &str) -> Result<(), NetError>;

    /// Deletes a saved Wi-Fi network from every interface that has it and
    /// returns what was removed.
    fn wifi_delete(&self, name: &str) -> Result<WifiBackup, NetError>;
}

/// Machine-wide writes, done by the elevated helper. Blocking.
pub trait NetworkMachineWrite: Send + Sync {
    /// Whether [`Self::send`] can succeed at all: the helper is running.
    fn helper_available(&self) -> bool;

    /// Performs one request.
    fn send(&self, request: HelperRequest) -> Result<(), NetError>;
}
