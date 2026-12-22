//! Real backends over Win32, for the shipping helper only.
//!
//! **Written for review; the writes are never executed by tests or during
//! development.** Only `main.rs` constructs them, and only after the
//! elevation check. The read paths are ordinary unelevated queries (some
//! have live read-only tests); the write paths change the machine.
//!
//! Newer backends separate their logic from a thin OS layer behind a small
//! trait (`PowerOs`, ...). Their tests run the real request handler and the
//! real logic over a fake of that layer ([`testkit`]).
//!
//! Refusals that depend on live state run while the handler plans
//! (`check_*` on the backend traits), before anything is journalled. After
//! every write the handler reads the target back, retrying within the
//! request's wait budget ([`crate::wait`]); only a live state equal to the
//! plan is recorded as committed,
//! anything else as unknown. A failure is aborted only if the target still
//! reads as before and Windows did not accept the change for later
//! (restart required) or fail to roll it back. Undo settles an unknown
//! record once its change shows, and refuses while it still reads as
//! before (it may yet land).
//!
//! Implemented: services ([`services`]), the network area ([`net`]: DNS
//! servers with DNS over HTTPS presets, the DNS cache flush, IPv4, adapter
//! on/off, network category, Wi-Fi profile deletion), the hosts file
//! ([`hosts`]), machine startup entries ([`startup`]), the binary-location
//! policy ([`binaries`]), hibernation, Fast Startup and the allowlisted
//! power-plan values ([`power`]), date
//! and time ([`time`]), and for protocol 6 machine environment variables
//! ([`env`], with `payload\`'s read check and the digest key in [`vault`])
//! and the Control Panel redirect ([`ifeo`], whose stub check refuses while
//! `oxide-redirect.exe` does not exist). Every request has a real
//! backend; [`BackendError::NotImplemented`] remains only as the default of
//! backend trait methods a test fake leaves out, and the handler reports it
//! as `HelperError::NotImplemented` before anything is written.
//! Declarations from `windows` features op-helper does not enable are in
//! [`ffi`]; COM calls go through [`wmi`].

pub mod binaries;
pub mod env;
pub mod ffi;
pub mod hosts;
pub mod ifeo;
pub mod net;
pub mod net_win32;
pub mod power;
pub mod privilege;
pub mod reg;
pub mod services;
pub mod startup;
#[cfg(test)]
pub(crate) mod testkit;
pub mod time;
pub mod vault;
pub mod wmi;

use super::{BackendError, Backends};

/// The shipping helper's backends. `payload` is the journal's `payload\`
/// folder, where the environment digest key lives (protocol 6 A.7); `None`
/// when the journal folder is unknown, which refuses environment requests.
pub fn backends(payload: Option<std::path::PathBuf>) -> Backends {
    Backends {
        net: Box::new(net::RealNet(net::Win32Net)),
        services: Box::new(services::RealServices),
        startup: Box::new(startup::RealStartup),
        power: Box::new(power::RealPower(power::Win32Power)),
        hosts: Box::new(hosts::RealHosts),
        time: Box::new(time::RealTime(time::Win32Time)),
        binaries: Box::new(binaries::RealBinaries),
        env: Box::new(env::RealEnv(env::Win32Env)),
        vault: Box::new(vault::RealVault {
            os: vault::Win32Vault,
            payload,
        }),
        ifeo: Box::new(ifeo::RealIfeo(ifeo::Win32Ifeo)),
    }
}

pub(crate) fn os_err(e: &windows::core::Error) -> BackendError {
    BackendError::Os(op_proto::win::win32_code(e))
}

pub(crate) fn werr(e: windows::Win32::Foundation::WIN32_ERROR) -> Result<(), BackendError> {
    if e.0 == 0 {
        Ok(())
    } else {
        Err(BackendError::Os(e.0))
    }
}
