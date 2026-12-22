//! The OxidePanel elevated helper, as a library. The binary (`main.rs`) is a
//! thin shell: hardening, the elevation and install-location checks, the
//! command line, then [`server::run`].
//!
//! Design: `docs/design/elevated-helper.md`.
//!
//! * [`args`]: the command line, every argument an untrusted claim (1.3).
//! * [`server`]: pipe creation, peer verification, handshake, the request
//!   loop and lifetime (2, 3, 4).
//! * [`handler`]: all request semantics over backend traits (3.6, 7, 9).
//! * [`backend`]: the traits, [`backend::fake`] for tests and
//!   [`backend::real`] for the shipping helper (never run by tests).
//! * [`journal`]: the machine-change journal behind
//!   [`journal::MachineJournal`] (7).
//! * [`policy`]: the protected-service denylist and command-line resolution
//!   for the binary-location policy.
//! * [`wait`]: the per-request budget for optional waits, cut short when
//!   the UI exits.
//!
//! # Joining the journal in `op-journal`
//!
//! The handler only sees [`journal::MachineJournal`]. When `op-journal`'s
//! on-disk format is ready, implement that trait over it (an adapter in
//! `op-journal` or here): `begin` = append a `Pending` record and flush,
//! then write the payload under the admin-only `payload\` directory;
//! `finish` = append the terminal state and flush; `get`, `pending`,
//! `undone_by` and `payload` are reads. The record shape is
//! [`journal::NewRecord`] / [`journal::Record`] with [`journal::Change`]
//! as the typed target; `op-journal` may serialise them however it likes.
//! Then swap [`journal::FileJournal`] for it in `main.rs`. Nothing else
//! changes.

pub mod args;
pub mod backend;
pub mod handler;
pub mod journal;
pub mod policy;

#[cfg(windows)]
pub mod server;
pub mod wait;
#[cfg(windows)]
pub mod win;

/// File name of the UI binary the helper serves, next to its own.
pub const UI_EXE_NAME: &str = "oxidepanel.exe";
