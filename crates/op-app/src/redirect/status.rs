//! The one status the settings page draws from: what each switch is, the
//! sentence to show, and which way it may be switched. Pure.

use op_proto::{DebuggerValue, RedirectStatus, StubState};

use super::cpl::{self, CplKind, CplRead};
use super::ifeo::{self, RawView, ViewKind};
use super::machine_log::Interrupted;

/// Everything read, unelevated (and the helper's own reading if a helper
/// was already running).
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub cpl: Result<CplRead, String>,
    pub native: Result<RawView, String>,
    pub wow32: Result<RawView, String>,
    /// The stub's canonical path beside this program, and whether it is
    /// there. `None`: this program's folder is unknown.
    pub stub: Option<(String, bool)>,
    /// The stub and its folders can be changed only by administrators.
    pub stub_protected: bool,
    /// Whether the latest `ControlPanelRedirect` record in `machine.log` is
    /// `Pending` or `Unknown` (B.4 Get).
    pub interrupted: Interrupted,
    pub helper: Option<RedirectStatus>,
}

/// What a switch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Off,
    On,
    /// Switch B only: one of the two registry views redirects.
    PartlyOn,
    /// A value an older or moved OxidePanel left.
    Stale,
    /// Someone else's: left alone.
    NotOurs,
    /// Could not be read.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchStatus {
    pub kind: Kind,
    pub sentence: &'static str,
    pub can_switch_on: bool,
    pub can_switch_off: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// Switch A: `.cpl` files, this account.
    pub cpl: SwitchStatus,
    /// Switch B: `control.exe`, the whole computer.
    pub control: SwitchStatus,
    /// What switching Switch A off leaves on, said beside its switch while
    /// Switch B redirects (W5): switching A off is never refused.
    pub cpl_off_leaves: Option<&'static str>,
}

pub mod text {
    pub const CPL_OFF: &str = ".cpl files open in Windows Control Panel.";
    pub const CPL_ON: &str =
        ".cpl files open in OxidePanel when it has the page, otherwise in Windows Control Panel.";
    pub const CPL_ON_STUB_GONE: &str = "OxidePanel's redirect program is missing, so .cpl files \
         cannot open for this account. Switch this off.";
    pub const CPL_STALE: &str =
        "An older OxidePanel left its .cpl setting for this account. Switch this off to remove it.";
    pub const CPL_NOT_OURS: &str =
        "Another program opens .cpl files for this account. OxidePanel leaves it alone.";
    pub const CPL_UNKNOWN: &str = "The .cpl setting could not be read.";
    /// Either switch, in a development build.
    pub const DEV_BUILD: &str = "Switched off in this development build: only an installed \
         OxidePanel changes how Control Panel opens.";
    pub const CPL_OFF_UNPROTECTED: &str = "OxidePanel is in a folder that programs can change \
         without administrator rights, so .cpl files are not sent to it. Install OxidePanel \
         with its setup program to use this.";
    pub const CPL_OFF_LEAVES_CONTROL: &str = "Control Panel stays redirected for this \
         computer when this is off. Switch that off too if no account uses OxidePanel for \
         Control Panel.";

    pub const CONTROL_OFF: &str = "Control Panel starts as Windows' own.";
    pub const CONTROL_OFF_NEEDS_CPL: &str = "Switch on \"Open Control Panel items in OxidePanel\" first: \
         Control Panel opens in OxidePanel only for accounts that switched that on.";
    pub const CONTROL_ON: &str = "Control Panel opens in OxidePanel when it has the page, \
         otherwise as Windows' own. Other accounts get Windows' own.";
    pub const CONTROL_ON_CPL_OFF: &str = "On for this computer, but this account still gets \
         Windows' Control Panel until .cpl files open in OxidePanel.";
    pub const CONTROL_ON_STUB_GONE: &str = "OxidePanel's redirect program is missing, so Control \
         Panel cannot start for any account. Switch this off now.";
    pub const CONTROL_PARTLY: &str = "Partly on: one of Windows' two Control Panel settings \
         redirects, the other does not. Switch it off, or on again to complete it.";
    pub const CONTROL_STALE: &str = "An older OxidePanel left a redirect to Control Panel. \
         Switching off removes it if its folder is gone or only administrators can change it; \
         otherwise it is left alone.";
    pub const CONTROL_NOT_OURS: &str =
        "Another program already redirects Control Panel. OxidePanel leaves it alone.";
    pub const CONTROL_UNKNOWN: &str = "The Control Panel redirect could not be read.";
    pub const CONTROL_INTERRUPTED: &str = "The last change to the Control Panel redirect did \
         not finish, so what is shown may be half made. Switch it off to be sure; switching \
         off always works.";
    /// Reads as "Nothing was changed: ..." too.
    pub const COMING_SOON: &str = "this comes with a later version of OxidePanel";
    /// Not shown anywhere yet; B.8 wants it on the page.
    pub const RECOVERY: &str = "To remove the redirect by hand, an administrator runs: \
         reg delete \"HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File \
         Execution Options\\control.exe\" /v Debugger /f, and the same under \
         HKLM\\SOFTWARE\\WOW6432Node.";
}

fn switch(kind: Kind, sentence: &'static str, on: bool, off: bool) -> SwitchStatus {
    SwitchStatus {
        kind,
        sentence,
        can_switch_on: on,
        can_switch_off: off,
    }
}

/// The status of both switches.
pub fn status(s: &Snapshot) -> Status {
    let stub_present = s.stub.as_ref().is_some_and(|(_, p)| *p)
        && s.helper.is_none_or(|h| h.stub == StubState::Ready);
    let usable = stub_present && s.stub_protected;
    let cpl_ours = s.stub.as_ref().map(|(p, _)| cpl::command_for(p));
    let cpl = match &s.cpl {
        Err(_) => switch(Kind::Unknown, text::CPL_UNKNOWN, false, true),
        Ok(read) => match cpl::classify(read, cpl_ours.as_deref()) {
            CplKind::Off if stub_present && !s.stub_protected => {
                switch(Kind::Off, text::CPL_OFF_UNPROTECTED, false, false)
            }
            CplKind::Off => switch(Kind::Off, text::CPL_OFF, usable, false),
            CplKind::On if !stub_present => switch(Kind::On, text::CPL_ON_STUB_GONE, false, true),
            CplKind::On => switch(Kind::On, text::CPL_ON, false, true),
            CplKind::Stale => switch(Kind::Stale, text::CPL_STALE, false, true),
            CplKind::NotOurs => switch(Kind::NotOurs, text::CPL_NOT_OURS, false, false),
        },
    };
    let cpl_on = cpl.kind == Kind::On;
    let ours = s.stub.as_ref().map(|(p, _)| ifeo::debugger_for(p));
    let view = |raw: &Result<RawView, String>, helper: Option<DebuggerValue>| -> Option<ViewKind> {
        let local = ifeo::classify(raw.as_ref().ok()?, ours.as_deref());
        Some(match helper {
            // The helper's reading wins where it is sure; it cannot say
            // "stale", so a local stale reading stands.
            Some(DebuggerValue::Ours) => ViewKind::Ours,
            Some(DebuggerValue::Absent) => ViewKind::Absent,
            Some(DebuggerValue::Other { .. }) if local == ViewKind::Stale => ViewKind::Stale,
            Some(DebuggerValue::Other { .. }) => ViewKind::Other,
            None => local,
        })
    };
    let views = [
        view(&s.native, s.helper.map(|h| h.state.native.debugger)),
        view(&s.wow32, s.helper.map(|h| h.state.wow32.debugger)),
    ];
    let control = control_status(views, cpl_on, stub_present, usable);
    let control = if s.interrupted == Interrupted::Yes {
        SwitchStatus {
            sentence: text::CONTROL_INTERRUPTED,
            can_switch_off: true,
            ..control
        }
    } else {
        control
    };
    let cpl_off_leaves = (cpl.can_switch_off
        && matches!(control.kind, Kind::On | Kind::PartlyOn | Kind::Stale))
    .then_some(text::CPL_OFF_LEAVES_CONTROL);
    Status {
        cpl,
        control,
        cpl_off_leaves,
    }
}

/// `stub`: present (the helper agreeing); `usable`: present and
/// admin-only, so an enable would not be refused.
fn control_status(
    views: [Option<ViewKind>; 2],
    cpl_on: bool,
    stub: bool,
    usable: bool,
) -> SwitchStatus {
    let [Some(a), Some(b)] = views else {
        // Switching off is always offered: the helper reads for itself.
        return switch(Kind::Unknown, text::CONTROL_UNKNOWN, false, true);
    };
    let any = |k: ViewKind| a == k || b == k;
    let removable = any(ViewKind::Ours) || any(ViewKind::Stale);
    let can_on = cpl_on && usable;
    if any(ViewKind::Other) {
        return switch(Kind::NotOurs, text::CONTROL_NOT_OURS, false, removable);
    }
    if any(ViewKind::Stale) {
        return switch(Kind::Stale, text::CONTROL_STALE, false, true);
    }
    match (a, b) {
        (ViewKind::Ours, ViewKind::Ours) if !stub => {
            switch(Kind::On, text::CONTROL_ON_STUB_GONE, false, true)
        }
        (ViewKind::Ours, ViewKind::Ours) if !cpl_on => {
            switch(Kind::On, text::CONTROL_ON_CPL_OFF, false, true)
        }
        (ViewKind::Ours, ViewKind::Ours) => switch(Kind::On, text::CONTROL_ON, false, true),
        (ViewKind::Absent, ViewKind::Absent) if !cpl_on => {
            switch(Kind::Off, text::CONTROL_OFF_NEEDS_CPL, false, false)
        }
        (ViewKind::Absent, ViewKind::Absent) => switch(Kind::Off, text::CONTROL_OFF, can_on, false),
        _ if !stub => switch(Kind::PartlyOn, text::CONTROL_ON_STUB_GONE, false, true),
        _ => switch(Kind::PartlyOn, text::CONTROL_PARTLY, can_on, true),
    }
}
