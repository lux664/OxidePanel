//! Switch B through the helper: the protocol 6 request, nothing else. The
//! helper checks, writes and journals (`machine.log`, protocol 6 B.6); the
//! page records the History entry from the reply as for every machine
//! change (`helper::capture_write` and friends).

use std::sync::Arc;

use op_proto::{RedirectStatus, Reply, Request};

use crate::helper::{Failure, HelperSession};

/// What Switch B needs from the helper session.
pub trait MachineLink: Send + Sync {
    /// Sends one request (may start the helper: one UAC prompt per session).
    fn send(&self, request: Request) -> Result<Reply, Failure>;
    /// True if a helper is running now, so a request raises no prompt.
    fn connected(&self) -> bool;
}

impl MachineLink for Arc<HelperSession> {
    fn send(&self, request: Request) -> Result<Reply, Failure> {
        HelperSession::send(self, request)
    }
    fn connected(&self) -> bool {
        // `HelperSession::is_connected` exists only in test builds today
        // (helper/mod.rs, not this module's to change). Until it is public,
        // the helper's own reading is never asked, so it can never be the
        // reason for a prompt; the unelevated reading stands alone.
        false
    }
}

/// Why Switch B was not sent or not changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlError {
    /// Refused here, before anything was sent (no prompt was raised).
    Refused(&'static str),
    /// The helper did not change it, or may have (the page settles it as
    /// for every machine change).
    Helper(Failure),
    /// The helper answered with a reply this request never gets.
    Unexpected,
}

pub const NEEDS_CPL: &str = "Switch on \"Open Control Panel items in OxidePanel\" first: Control Panel \
     opens in OxidePanel only for accounts that switched that on";

/// Switches the `control.exe` redirect for the whole computer. Called only
/// from a page handler, on the owner's action (after the second
/// confirmation of research section 7). Switching on is refused here
/// unless this account's `.cpl` switch is on and the stub is present, so
/// no prompt is raised for a request that would only be refused or would
/// redirect nobody. `stub_present`: the stub is there and admin-only
/// (`Install::stub_protected`), the helper's own condition (B.2). Switching off is always sent: the helper removes our
/// value and a dangling one without the stub.
pub fn switch_control(
    link: &dyn MachineLink,
    enabled: bool,
    cpl_on: bool,
    stub_present: bool,
) -> Result<Reply, ControlError> {
    if enabled && !stub_present {
        return Err(ControlError::Refused(super::cpl::STUB_MISSING));
    }
    if enabled && !cpl_on {
        return Err(ControlError::Refused(NEEDS_CPL));
    }
    match link.send(Request::SetControlPanelRedirect { enabled }) {
        Ok(r @ (Reply::Done | Reply::Applied { .. })) => Ok(r),
        Ok(_) => Err(ControlError::Unexpected),
        Err(f) => Err(ControlError::Helper(f)),
    }
}

/// The helper's own reading of both views and the stub, only if a helper
/// is already running: never the reason a helper starts (B.4 Get).
pub fn helper_status(link: &dyn MachineLink) -> Option<RedirectStatus> {
    if !link.connected() {
        return None;
    }
    match link.send(Request::GetControlPanelRedirect) {
        Ok(Reply::ControlPanelRedirect(s)) => Some(s),
        _ => None,
    }
}
