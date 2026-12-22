//! What a failed helper start tells the owner: one plain sentence per way
//! it can fail, each ending with what happened to the change. Details (exit
//! codes, Windows errors, paths, handshake text) go to the log only.
//!
//! Compiled into tests (unlike `launch.rs`, which shows a UAC prompt), so
//! every sentence is checked without starting anything.

use op_proto::client::{ConnectError, StartError};

use super::{LaunchError, NOT_PROTECTED};
use crate::logger::{Code, Event, event};

/// The ending every start failure's sentence has.
pub const NOTHING_CHANGED: &str = "Nothing was changed.";

/// Maps a failed start to what the session reports.
pub fn launch_error(e: StartError) -> LaunchError {
    let failed = |sentence: &str| LaunchError::Failed(format!("{sentence} {NOTHING_CHANGED}"));
    // The log line: fixed words and the code, never a path or a text.
    let logged = |why: &'static str, code: Code| event(Event::HelperStartFailed { why, code });
    match e {
        StartError::Declined => LaunchError::Declined,
        StartError::NotInstalled(f) => {
            log::warn!(
                "administrator helper not started: unprotected install ({})",
                f.reason
            );
            logged("program folder not protected", Code::None);
            LaunchError::NotAllowed(NOT_PROTECTED.into())
        }
        StartError::Failed { code } => {
            logged("could not be started", Code::Windows(code));
            failed(
                "The administrator helper could not be started; repairing OxidePanel may fix this.",
            )
        }
        StartError::NoIdentity => {
            logged("own Windows account unreadable", Code::None);
            failed(
                "OxidePanel could not read its own Windows account, so the administrator \
                 helper was not started.",
            )
        }
        StartError::Connect(c) => match c {
            ConnectError::VersionMismatch { helper_version } => {
                LaunchError::VersionMismatch { helper_version }
            }
            ConnectError::JournalInUse => LaunchError::JournalInUse,
            ConnectError::HelperExited { code } => {
                logged("closed before it was ready", Code::Exit(code));
                failed("The administrator helper closed before it was ready.")
            }
            ConnectError::Open { code } => {
                logged("could not be reached", Code::Windows(code));
                failed("The administrator helper started but could not be reached.")
            }
            ConnectError::ServerPidMismatch { expected, actual } => {
                log::warn!(
                    "administrator helper pipe served by another process \
                     (expected {expected}, found {actual:?})"
                );
                logged("could not be verified (process id)", Code::None);
                failed(
                    "The administrator helper could not be verified, so OxidePanel did not \
                     use it.",
                )
            }
            ConnectError::SessionMismatch => {
                logged("could not be verified (Windows session)", Code::None);
                failed(
                    "The administrator helper answered from another Windows session, so \
                     OxidePanel did not use it.",
                )
            }
            ConnectError::Handshake(why) => {
                log::warn!("administrator helper handshake failed: {why}");
                logged("first exchange failed", Code::None);
                failed(
                    "The administrator helper started, but its first exchange with OxidePanel \
                     failed.",
                )
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::Failure;

    /// What the owner reads for `e`.
    fn shown(e: StartError) -> String {
        match launch_error(e) {
            LaunchError::Failed(m) => Failure::StartFailed(m).message(),
            LaunchError::NotAllowed(m) => Failure::NotAllowed(m).message(),
            LaunchError::JournalInUse => Failure::JournalInUse.message(),
            LaunchError::Declined => Failure::Declined.message(),
            LaunchError::VersionMismatch { helper_version } => {
                Failure::VersionMismatch { helper_version }.message()
            }
        }
    }

    #[test]
    fn every_start_failure_is_a_plain_sentence_that_says_nothing_changed() {
        let cases = [
            StartError::Failed { code: 1223 },
            StartError::NoIdentity,
            StartError::NotInstalled(op_proto::win::acl::AclFailure {
                path: "C:\\Invented\\Folder".into(),
                reason: "invented".into(),
            }),
            StartError::Connect(ConnectError::Open { code: 231 }),
            StartError::Connect(ConnectError::ServerPidMismatch {
                expected: 4242,
                actual: Some(4343),
            }),
            StartError::Connect(ConnectError::SessionMismatch),
            StartError::Connect(ConnectError::Handshake("invented detail".into())),
            StartError::Connect(ConnectError::HelperExited { code: Some(61) }),
            StartError::Connect(ConnectError::HelperExited { code: None }),
            StartError::Connect(ConnectError::JournalInUse),
        ];
        for e in cases {
            let debug = format!("{e:?}");
            let m = shown(e);
            assert!(
                m.to_lowercase().contains("nothing was changed"),
                "{debug}: {m}"
            );
            for detail in [
                "1223", "231", "4242", "61", "invented", "Invented", "{", "Some(",
            ] {
                assert!(!m.contains(detail), "{debug} shows a detail: {m}");
            }
        }
        assert!(
            shown(StartError::Connect(ConnectError::HelperExited {
                code: Some(61)
            }))
            .contains("closed before it was ready")
        );
    }
}
