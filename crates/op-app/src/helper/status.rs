//! What pages say about administrator changes, from one place.
//!
//! [`HelperSession::admin_status`] turns the session's state (running,
//! stopped, never asked, the start-up check's verdict) into the sentence a
//! page shows above its administrator controls, the short label beside a
//! control that cannot be used, and whether those controls are usable.
//! Pages ask [`admin_status`] while they draw: it never waits.

use super::{AGAIN_PROMPT, HelperSession, NOT_PROTECTED, Unavailable};

/// Where the administrator helper stands, as far as a page needs to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminState {
    /// Not started this run, and nothing says it cannot start: the first
    /// administrator change asks for permission.
    NotAsked,
    /// A start was tried and did not end with a helper (the prompt was
    /// declined, or the start failed): the next change asks again.
    NotStarted,
    /// Connected. (A helper that died while idle reads as running until the
    /// next change finds it gone: see the crash-policy test.)
    Running,
    /// The helper stopped with a request. Nothing starts it on its own.
    Stopped,
    /// A helper of another version answered: no further start this run.
    OtherVersion,
    /// It cannot start here at all.
    Off(Unavailable),
}

/// What a page shows for administrator controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdminStatus {
    pub state: AdminState,
    /// Whether a change that needs the helper may be attempted.
    pub usable: bool,
    /// The sentence shown above the administrator controls, if any.
    pub note: Option<&'static str>,
    /// The short label beside a control that cannot be used (`Some` exactly
    /// when not usable).
    pub label: Option<&'static str>,
}

/// Before the helper was asked for, in a copy that can start it.
pub const FIRST_ASKS: &str = "The first administrator change asks for permission once.";

/// After the helper stopped (with a request).
pub const HELPER_STOPPED: &str = "The administrator helper stopped. The next administrator \
                                  change asks for permission again.";

/// A development build without the owner's opt-in.
pub const DEV_BUILD_OFF: &str = "Administrator changes are switched off in this development build.";

/// The helper's program is not beside OxidePanel.
pub const NO_HELPER_PROGRAM: &str = "Administrator changes are not available: the administrator \
                                     helper is missing from OxidePanel's folder. Reinstalling \
                                     OxidePanel fixes this.";

/// A helper of another version answered this run.
///
/// The helper started is always the one beside OxidePanel, so the two files
/// on disk differ. A restart helps only when an update replaced them while
/// OxidePanel was running: the sentence does not promise more.
pub const OTHER_VERSION: &str = "OxidePanel and its administrator helper are different versions, \
                                 so administrator changes are off for this run. Restart \
                                 OxidePanel; if this comes back, reinstall it.";

/// Beside a control a page's own backend reports as unusable when the
/// session has nothing more precise to say.
pub const NEEDS_ADMIN: &str = "Needs administrator";

impl AdminState {
    /// The words and the verdict for this state.
    pub fn status(self) -> AdminStatus {
        let (usable, note, label) = match self {
            AdminState::Running => (true, None, None),
            AdminState::NotAsked => (true, Some(FIRST_ASKS), None),
            AdminState::NotStarted => (true, Some(AGAIN_PROMPT), None),
            AdminState::Stopped => (true, Some(HELPER_STOPPED), None),
            AdminState::OtherVersion => (false, Some(OTHER_VERSION), Some("Versions differ")),
            AdminState::Off(Unavailable::NotPermitted) => {
                (false, Some(DEV_BUILD_OFF), Some("Off in this build"))
            }
            AdminState::Off(Unavailable::NotProtected) => (
                false,
                Some(NOT_PROTECTED),
                Some("Needs the installed version"),
            ),
            AdminState::Off(Unavailable::NoHelperProgram) => {
                (false, Some(NO_HELPER_PROGRAM), Some("Helper missing"))
            }
        };
        AdminStatus {
            state: self,
            usable,
            note,
            label,
        }
    }
}

impl AdminStatus {
    /// This status, narrowed by what a page's own backend reported (taken
    /// when it was built or loaded). In the app that report comes from the
    /// same session, so it only ever agrees or is older; a backend that
    /// says "no" while the session says "yes" (a test's fake) makes the
    /// controls unusable with the plain label and no sentence.
    pub fn narrowed(self, backend_usable: bool) -> AdminStatus {
        if backend_usable || !self.usable {
            self
        } else {
            AdminStatus {
                usable: false,
                note: None,
                label: Some(NEEDS_ADMIN),
                ..self
            }
        }
    }

    /// The label beside an unusable control.
    pub fn label_or_default(self) -> &'static str {
        self.label.unwrap_or(NEEDS_ADMIN)
    }
}

impl HelperSession {
    /// Where the helper stands, for pages. Never waits: reads the run state
    /// (an atomic) and the start-up check's answer if it has come; until
    /// then, the launcher's quick answer.
    pub fn admin_state(&self) -> AdminState {
        use std::sync::atomic::Ordering;
        let run = self.run.load(Ordering::SeqCst);
        match run {
            super::RUN_OTHER_VERSION => return AdminState::OtherVersion,
            super::RUN_RUNNING => return AdminState::Running,
            _ => {}
        }
        // A refused launch is the latest word (E2).
        let why = match (self.refused.get(), self.available.get()) {
            (Some(why), _) => Some(*why),
            (None, Some(why)) => *why,
            (None, None) => (!self.launcher.available()).then_some(Unavailable::NotPermitted),
        };
        if let Some(why) = why {
            return AdminState::Off(why);
        }
        match run {
            super::RUN_STOPPED => AdminState::Stopped,
            super::RUN_NOT_STARTED => AdminState::NotStarted,
            _ => AdminState::NotAsked,
        }
    }

    /// [`Self::admin_state`] in words. Never waits.
    pub fn admin_status(&self) -> AdminStatus {
        self.admin_state().status()
    }
}

/// The app's administrator status, for a page while it draws. Never waits.
pub fn admin_status(cx: &gpui::App) -> AdminStatus {
    match cx.try_global::<crate::state::Services>() {
        Some(s) => s.helper.admin_status(),
        None => super::session().admin_status(),
    }
}
