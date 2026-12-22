//! The Control Panel redirect, Switch B (protocol 6, `docs/design/protocol-6.md`
//! part B): what the helper reports about the two IFEO `control.exe` views
//! and OxidePanel's redirect program. No type here carries a path: `Ours` is
//! a fact the helper decides, `Other` carries only a digest.

use serde::{Deserialize, Serialize};

/// A view's root `Debugger` value, as the helper classifies it (B.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DebuggerValue {
    /// No `Debugger` value and no other redirection form.
    Absent,
    /// REG_SZ equal to the quoted canonical stub path, ignoring case.
    Ours,
    /// Anything else: another value, another type, or another redirection
    /// form (`UseFilter`, a filter subkey, `MonitorProcess`). SHA-256 of what
    /// was read; a path or command, not a secret.
    Other { digest: [u8; 32] },
}

/// One IFEO view of `control.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IfeoView {
    pub key_present: bool,
    pub debugger: DebuggerValue,
}

impl IfeoView {
    pub const ABSENT: IfeoView = IfeoView {
        key_present: false,
        debugger: DebuggerValue::Absent,
    };
}

/// Both views: the 64-bit one and the 32-bit (`WOW6432Node`) one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RedirectState {
    pub native: IfeoView,
    pub wow32: IfeoView,
}

/// OxidePanel's redirect program `oxide-redirect.exe`, beside the helper
/// (B.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StubState {
    Ready,
    Missing,
    /// A directory or a reparse point, not a regular file.
    NotRegularFile,
    /// The program or a folder above it can be changed without
    /// administrator rights.
    NotProtected,
    /// Not on a local fixed drive (a network share, `subst`, removable).
    NotLocalFixedVolume,
}

impl StubState {
    /// The refusal sentence for enabling, or undoing a disable, in this
    /// state (B.4); `None` when ready.
    pub fn refusal(self) -> Option<&'static str> {
        match self {
            StubState::Ready => None,
            StubState::Missing | StubState::NotRegularFile => {
                Some("OxidePanel's redirect program is missing; reinstall OxidePanel")
            }
            StubState::NotProtected => Some(
                "OxidePanel's folder can be changed without administrator rights, so it cannot \
                 redirect Control Panel",
            ),
            StubState::NotLocalFixedVolume => {
                Some("OxidePanel must be installed on a local drive to redirect Control Panel")
            }
        }
    }
}

/// The answer to `GetControlPanelRedirect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RedirectStatus {
    pub state: RedirectState,
    pub stub: StubState,
}

/// Enabling refused: another redirection is already in place (B.4 step 2).
pub const REDIRECT_OTHER: &str =
    "another program already redirects Control Panel; OxidePanel leaves it alone";
/// Undo of a change that has no undo (a disable that removed only a value
/// left by an older install, B.3).
pub const REDIRECT_NO_UNDO: &str = "this change cannot be undone";
