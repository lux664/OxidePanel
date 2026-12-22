//! The protocol between the unelevated OxidePanel UI and its elevated helper.
//!
//! The design is `docs/design/elevated-helper.md`; section numbers below refer
//! to it.
//!
//! # Layers
//!
//! * [`frame`]: `u32` little-endian length prefix, then the body. Bodies are
//!   1..=[`MAX_FRAME_LEN`] bytes; a larger declared length is rejected before
//!   anything is allocated, and once a length has arrived the body must follow
//!   within [`BODY_TIMEOUT`] (3.1). Works over any [`frame::Transport`], so the
//!   same code runs over the named pipe and over an in-memory buffer in tests.
//! * [`handshake`]: the first frame each way has a fixed binary layout
//!   ([`ClientHello`], 40 bytes; [`ServerHello`], 13 bytes) that does not
//!   depend on the postcard enum layout, so two builds with different request
//!   sets can still tell each other "wrong version" (3.3). The client hello
//!   carries the 32-byte session nonce.
//! * [`message`]: after the handshake, [`RequestFrame`]s and
//!   [`ResponseFrame`]s encoded with postcard (3.2). Request ids start at 1
//!   and strictly increase ([`RequestIds`], [`IdGuard`]); one request is in
//!   flight at a time.
//! * [`types`]: the typed parameters and the [`Snapshot`] of live state.
//! * [`hosts`]: the hosts-file line model shared by the UI and the helper.
//! * [`env`] and [`redirect`]: machine environment variables and the Control
//!   Panel redirect (protocol 6, `docs/design/protocol-6.md`).
//!
//! On Windows, [`win`] adds the overlapped named-pipe transport, the SHA-256
//! digest used by `expected_*_digest` fields, the admin-only-writable check of
//! section 6.2, and the UI-side [`client`]. They live here rather than in
//! `op-helper` so the UI links the protocol and the client without linking
//! the helper's write backends.
//!
//! # The closed-set rule (3.6)
//!
//! Every request is a variant with typed, bounded fields. **No field carries
//! a file path, registry key, command line, executable name, URL or script.**
//! Targets are ids the helper resolves against live state.
//!
//! **One owner-approved exception** (protocol 6, `docs/design/protocol-6.md`
//! A.3): `SetMachineEnvVar` carries a value that may be a list of paths
//! (`Path`). The helper stores it as given under one fixed key, never splits,
//! expands, resolves or runs anything in it, and refuses the names that
//! select code for privileged programs (A.6). The redirect requests carry
//! one bool; the helper derives its program's path itself.
//!
//! # Changing the protocol
//!
//! postcard encodes enum variants by index. Any change to [`Request`],
//! [`Reply`], [`HelperError`] or a type they contain changes the wire format:
//! bump [`PROTOCOL_VERSION`] and update the golden-bytes tests in
//! `message.rs` deliberately. UI and helper always ship together, so there is
//! no compatibility to keep beyond "both sides refuse a mismatch".

pub mod env;
pub mod frame;
pub mod handshake;
pub mod hosts;
pub mod message;
pub mod redirect;
pub mod refusal;
pub mod session;
pub mod types;

#[cfg(windows)]
pub mod win;

#[cfg(windows)]
pub use win::client;

pub use env::{EnvExpect, EnvKind, EnvName, EnvSnap, EnvText, EnvValue};
pub use frame::{FrameError, Transport, TransportError};
pub use handshake::{ClientHello, HelloStatus, Nonce, ServerHello};
pub use message::{
    HelperError, IdGuard, Reply, Request, RequestFrame, RequestIds, ResponseFrame, WriteRecord,
    decode, encode, os_code,
};
pub use redirect::{DebuggerValue, IfeoView, RedirectState, RedirectStatus, StubState};
pub use types::*;

use std::time::Duration;

/// Bumped by any change to the request or response types or to the
/// handshake. UI and helper must match exactly (3.3).
///
/// * 1: foundation placeholder (`Hello`/`Ping` as postcard variants).
/// * 2: fixed-layout handshake with nonce; the phase-1 request set.
/// * 3: adapters by interface GUID; DNS servers carry a DoH preset;
///   `FlushDnsCache`, `RedoMachineChange`, the date-and-time requests and
///   [`Reply::Done`].
/// * 4: no type changed shape, but a field's meaning did:
///   `DeleteWlanProfile.expected_profile_digest` is taken over the profile
///   with its formatting (XML declaration, whitespace between tags) removed
///   as well as its key ([`crate::win::wlan_profile_digest`]). A UI and
///   helper on 3 and 4 would disagree on every Wi-Fi delete.
/// * 5: [`HelperError::Os`] and [`HelperError::TimedOut`] carry a
///   [`WriteRecord`]: the helper journal id of the request's record and
///   whether it was journalled aborted or unknown, or that none was written.
/// * 6: machine environment variables (`SetMachineEnvVar`,
///   `DeleteMachineEnvVar`), the Control Panel redirect
///   (`SetControlPanelRedirect`, `GetControlPanelRedirect`), the snapshots
///   [`Snapshot::MachineEnv`] and [`Snapshot::Redirect`], and the replies
///   [`Reply::Requested`] and [`Reply::ControlPanelRedirect`]; all appended.
pub const PROTOCOL_VERSION: u32 = 6;

/// Largest accepted frame body, in bytes, in both directions (3.1).
pub const MAX_FRAME_LEN: usize = 64 * 1024;

/// Once a frame's length has arrived, its body must follow within this time.
pub const BODY_TIMEOUT: Duration = Duration::from_secs(5);

/// Bound on each side's wait for the other's hello (3.5).
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the UI waits for the helper's pipe after launching it, and how
/// long the helper waits for the UI to connect (3.5).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The helper's longest bounded OS wait inside one request (service start or
/// stop), after which it answers [`HelperError::TimedOut`] (3.5).
pub const HELPER_OS_WAIT: Duration = Duration::from_secs(30);

/// What one machine change may spend, in all, waiting to confirm itself
/// (reading the setting back, waiting for a DHCP lease), on top of
/// [`HELPER_OS_WAIT`] and the Windows calls. A change can therefore take
/// several seconds: the UI shows that it is being applied, off its own
/// thread. Cut short when the UI exits.
pub const HELPER_CONFIRM_WAIT: Duration = Duration::from_secs(4);

/// The UI's hard per-request limit: above [`HELPER_OS_WAIT`] plus
/// [`HELPER_CONFIRM_WAIT`]. When it expires the UI treats the helper as hung
/// (4.3).
pub const REQUEST_HARD_TIMEOUT: Duration = Duration::from_secs(45);

/// Prefix of every helper pipe name. The rest is 32 lowercase hex digits
/// (128 random bits) generated by the UI (2.2).
pub const PIPE_PREFIX: &str = r"\\.\pipe\OxidePanel.Helper.";

/// True for names of the form `\\.\pipe\OxidePanel.Helper.<32 lowercase hex>`
/// and nothing else.
pub fn is_valid_pipe_name(s: &str) -> bool {
    s.strip_prefix(PIPE_PREFIX).is_some_and(|rest| {
        rest.len() == 32
            && rest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

/// Lowercase hex of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Parses exactly `2 * N` hex digits (either case) into `N` bytes.
pub fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Constant-time equality for secrets of equal length.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names() {
        let good = format!("{PIPE_PREFIX}{}", "0123456789abcdef".repeat(2));
        assert!(is_valid_pipe_name(&good));
        assert!(!is_valid_pipe_name(&good.to_uppercase()));
        assert!(!is_valid_pipe_name(&format!("{good}0")));
        assert!(!is_valid_pipe_name(&good[..good.len() - 1]));
        assert!(!is_valid_pipe_name(&format!(
            r"\\localhost\pipe\OxidePanel.Helper.{}",
            "a".repeat(32)
        )));
        assert!(!is_valid_pipe_name(&format!(
            "{PIPE_PREFIX}{}",
            "g".repeat(32)
        )));
    }

    #[test]
    fn hex_round_trip_and_rejects() {
        let b = [0u8, 1, 0xab, 0xff];
        assert_eq!(to_hex(&b), "0001abff");
        assert_eq!(from_hex::<4>("0001ABff"), Some(b));
        assert_eq!(from_hex::<4>("0001abf"), None);
        assert_eq!(from_hex::<4>("0001abfg"), None);
        assert_eq!(from_hex::<2>("+1ab"), None);
    }

    #[test]
    fn constant_time_eq() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
