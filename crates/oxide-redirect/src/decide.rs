//! What this program does with a start, and how it never loops.
//!
//! **No loop, whatever the registry says.** The real Control Panel is
//! started:
//! 1. by its full path in the system folder (`GetSystemDirectoryW`), never
//!    by name and never through the shell, so no PATH entry, App Paths
//!    entry or file-type verb is consulted;
//! 2. as a debuggee (`DEBUG_PROCESS | DEBUG_ONLY_THIS_PROCESS`), which Windows exempts from
//!    the IFEO `Debugger` value (research 2.1, [D]), then detached at once;
//! 3. with [`HOPS_VAR`] in its environment, one more than this program saw.
//!    A start that arrives with the variable set never opens OxidePanel
//!    and only passes through; one that arrives with [`MAX_HOPS`] or more
//!    starts nothing at all.
//!
//! (1) and (2) mean the real Control Panel should never come back here;
//! (3) bounds the chain even if both failed (a `.cpl` verb Windows itself
//! runs from inside `control.exe`, say): at most [`MAX_HOPS`] starts, then
//! it stops. Every other doubt or error ends in the real Control Panel.
//!
//! What came in is forwarded only to the real Control Panel, verbatim.
//! OxidePanel gets a typed argument list built from the route tables
//! alone. Nothing is logged, written, elevated or fetched.

use std::path::{Path, PathBuf};

use crate::route::{self, Invocation, Route};

/// Set in the real Control Panel's environment: how many times a start has
/// passed through this program.
pub const HOPS_VAR: &str = "OXIDEPANEL_REDIRECT_HOPS";
/// A start that has passed through this many times starts nothing.
pub const MAX_HOPS: u32 = 8;
/// OxidePanel's program, beside this one.
pub const APP_FILE: &str = "oxidepanel.exe";

/// What this program needs from the system. The real one is in `os.rs`;
/// tests use a fake. Reads only, and the two starts.
pub trait Os {
    /// `GetSystemDirectoryW`, no trailing backslash.
    fn system_dir(&self) -> Option<String>;
    /// This program's own folder, canonical (long names).
    fn own_dir(&self) -> Option<PathBuf>;
    /// True if this account's `.cpl` verb (Switch A) points at this
    /// program in `own_dir`: the account opted in.
    fn opted_in(&self, own_dir: &Path) -> bool;
    /// The value of [`HOPS_VAR`] in this program's environment.
    fn hops_var(&self) -> Option<String>;
    /// Whether this process runs elevated (`TokenElevation`); `None` if
    /// unknown. A start from an elevated program (an administrator
    /// terminal, "Run as administrator" on a `.cpl`) runs this program
    /// elevated, and OxidePanel's UI never runs elevated.
    fn elevated(&self) -> Option<bool>;
    /// Starts OxidePanel: `exe` with exactly `args`, never through the
    /// shell, without waiting.
    fn start_app(&self, exe: &Path, args: &[&'static str]) -> Result<(), u32>;
    /// Starts the real Control Panel at `exe` with `command_line` as its
    /// whole command line, as a debuggee detached at once, with
    /// [`HOPS_VAR`] = `hops` in its environment.
    fn start_control(&self, exe: &Path, command_line: &str, hops: u32) -> Result<(), u32>;
}

/// The decision, before anything is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Open OxidePanel on this page (`None`: home); pass through if that
    /// fails.
    Open(Option<&'static str>),
    /// Start the real Control Panel with what came in.
    PassThrough,
    /// The hop limit is reached: start nothing.
    Stop,
}

/// How many times a start has passed through: 0 when the variable is
/// absent; a value that is present but not a number counts as 1.
pub fn hops(var: Option<&str>) -> u32 {
    match var {
        None => 0,
        Some(v) => v.trim().parse::<u32>().map_or(1, |n| n.max(1)),
    }
}

/// The decision table. `may_open`: the account opted in and this process
/// is known not to be elevated.
pub fn plan(route: Route, hops: u32, may_open: bool) -> Plan {
    if hops >= MAX_HOPS {
        Plan::Stop
    } else if hops > 0 || !may_open {
        Plan::PassThrough
    } else {
        match route {
            Route::Page(p) => Plan::Open(p),
            Route::NotOurs => Plan::PassThrough,
        }
    }
}

/// The real Control Panel's whole command line for a pass-through: what
/// `control.exe` would have had. Through IFEO that is its own line,
/// verbatim; through the `.cpl` verb, the verb's stock form
/// (`control.exe "%1",%*`) with the verb's arguments verbatim. With no
/// readable invocation, or an empty line, just the program.
pub fn pass_through_line(control: &str, inv: Option<Invocation<'_>>) -> String {
    let bare = format!("\"{control}\"");
    match inv {
        Some(Invocation::Control { original }) if !original.trim().is_empty() => {
            original.to_owned()
        }
        Some(Invocation::CplVerb { tail }) => format!("{bare} {tail}"),
        _ => bare,
    }
}

/// Exit codes.
pub mod exit {
    pub const OPENED: i32 = 0;
    pub const PASSED: i32 = 0;
    /// The real Control Panel could not be started either.
    pub const FAILED: i32 = 1;
    /// No system folder: nothing can be started safely by full path.
    pub const NO_SYSTEM_DIR: i32 = 2;
    /// The hop limit was reached.
    pub const STOPPED: i32 = 3;
}

/// Runs one start. `own_line` is this program's command line.
pub fn run(os: &dyn Os, own_line: &str) -> i32 {
    let Some(sys) = os.system_dir().filter(|s| !s.is_empty()) else {
        return exit::NO_SYSTEM_DIR;
    };
    let control = PathBuf::from(format!("{sys}\\control.exe"));
    let wow = Path::new(&sys)
        .parent()
        .map(|w| format!("{}\\SysWOW64", w.display()));
    let mut dirs = vec![sys.as_str()];
    if let Some(w) = &wow {
        dirs.push(w);
    }
    let inv = route::invocation(own_line);
    let route = inv.map_or(Route::NotOurs, |i| route::route(i, &dirs));
    let hops = hops(os.hops_var().as_deref());
    let own = os.own_dir();
    // Elevation first: an elevated start never reads this account's verb.
    let may_open = os.elevated() == Some(false) && own.as_deref().is_some_and(|d| os.opted_in(d));
    let plan = plan(route, hops, may_open);
    if let (Plan::Open(page), Some(dir)) = (plan, &own) {
        let args: Vec<&'static str> = match page {
            Some(p) => vec!["--page", p],
            None => Vec::new(),
        };
        if os.start_app(&dir.join(APP_FILE), &args).is_ok() {
            return exit::OPENED;
        }
    }
    if plan == Plan::Stop {
        return exit::STOPPED;
    }
    let line = pass_through_line(&control.display().to_string(), inv);
    let next = hops.saturating_add(1);
    if os.start_control(&control, &line, next).is_ok() {
        return exit::PASSED;
    }
    // The forwarded line could not start it (too long, say): the real
    // Control Panel's home instead.
    let bare = pass_through_line(&control.display().to_string(), None);
    if line != bare && os.start_control(&control, &bare, next).is_ok() {
        return exit::PASSED;
    }
    exit::FAILED
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const OWN: &str = r"C:\Program Files\OxidePanel";
    const STUB: &str = r#""C:\Program Files\OxidePanel\oxide-redirect.exe""#;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Started {
        App(PathBuf, Vec<&'static str>),
        Control(PathBuf, String, u32),
    }

    struct Fake {
        sys: Option<String>,
        own: Option<PathBuf>,
        opted_in: bool,
        hops: Option<String>,
        elevated: Option<bool>,
        app_fails: bool,
        control_fails: u32,
        started: RefCell<Vec<Started>>,
        opted_in_reads: std::cell::Cell<u32>,
    }

    impl Default for Fake {
        fn default() -> Self {
            Fake {
                sys: Some(r"C:\WINDOWS\system32".into()),
                own: Some(OWN.into()),
                opted_in: true,
                hops: None,
                elevated: Some(false),
                app_fails: false,
                control_fails: 0,
                started: RefCell::default(),
                opted_in_reads: std::cell::Cell::new(0),
            }
        }
    }

    impl Os for Fake {
        fn system_dir(&self) -> Option<String> {
            self.sys.clone()
        }
        fn own_dir(&self) -> Option<PathBuf> {
            self.own.clone()
        }
        fn opted_in(&self, own_dir: &Path) -> bool {
            assert_eq!(own_dir, Path::new(OWN));
            self.opted_in_reads.set(self.opted_in_reads.get() + 1);
            self.opted_in
        }
        fn hops_var(&self) -> Option<String> {
            self.hops.clone()
        }
        fn elevated(&self) -> Option<bool> {
            self.elevated
        }
        fn start_app(&self, exe: &Path, args: &[&'static str]) -> Result<(), u32> {
            self.started
                .borrow_mut()
                .push(Started::App(exe.into(), args.to_vec()));
            if self.app_fails { Err(2) } else { Ok(()) }
        }
        fn start_control(&self, exe: &Path, line: &str, hops: u32) -> Result<(), u32> {
            self.started
                .borrow_mut()
                .push(Started::Control(exe.into(), line.into(), hops));
            let n = self
                .started
                .borrow()
                .iter()
                .filter(|s| matches!(s, Started::Control(..)))
                .count() as u32;
            if n <= self.control_fails {
                Err(5)
            } else {
                Ok(())
            }
        }
    }

    fn control_exe() -> PathBuf {
        PathBuf::from(r"C:\WINDOWS\system32\control.exe")
    }

    fn app(args: &[&'static str]) -> Started {
        Started::App(Path::new(OWN).join(APP_FILE), args.to_vec())
    }

    fn real(line: &str, hops: u32) -> Started {
        Started::Control(control_exe(), line.into(), hops)
    }

    fn go(fake: &Fake, original: &str) -> (i32, Vec<Started>) {
        let code = run(fake, &format!("{STUB} {original}"));
        (code, fake.started.borrow().clone())
    }

    /// OxidePanel's "Open in Windows" sets the same variable in the child
    /// it starts (op-win launcher), so a classic page never lands back here.
    #[test]
    fn the_launcher_sets_this_variable() {
        let src = include_str!("../../op-win/src/launcher/mod.rs");
        assert!(src.contains(&format!(
            "pub const REDIRECT_HOPS_VAR: &str = \"{HOPS_VAR}\";"
        )));
        assert_eq!(hops(Some("1")), 1);
        assert_eq!(
            plan(Route::Page(None), hops(Some("1")), true),
            Plan::PassThrough
        );
    }

    /// R1: a start from an elevated program, or one whose elevation cannot
    /// be read, gives exactly one start, the real Control Panel with the
    /// caller's own line, for every routed form, opted in or not; it never
    /// starts OxidePanel and never reads this account's verb.
    #[test]
    fn elevated_or_unknown_elevation_always_passes_through() {
        let routed = [
            "control",
            "control mouse",
            "control /name Microsoft.Mouse",
            "control ncpa.cpl",
            r"C:\WINDOWS\system32\control.exe appwiz.cpl",
        ];
        for elevated in [Some(true), None] {
            for opted_in in [true, false] {
                for line in routed {
                    let f = Fake {
                        elevated,
                        opted_in,
                        ..Fake::default()
                    };
                    let (code, started) = go(&f, line);
                    assert_eq!(code, exit::PASSED, "{line}");
                    assert_eq!(started, [real(line, 1)], "{elevated:?} {line}");
                    assert_eq!(f.opted_in_reads.get(), 0, "{line}");
                }
                // The `.cpl` verb form: the stock Windows line.
                let f = Fake {
                    elevated,
                    opted_in,
                    ..Fake::default()
                };
                let (code, started) = go(&f, r#"--cpl "C:\WINDOWS\system32\ncpa.cpl","#);
                assert_eq!(code, exit::PASSED);
                assert_eq!(
                    started,
                    [real(
                        r#""C:\WINDOWS\system32\control.exe" "C:\WINDOWS\system32\ncpa.cpl","#,
                        1
                    )]
                );
                assert!(!started.iter().any(|s| matches!(s, Started::App(..))));
            }
        }
        // Known not elevated and opted in: the same lines open OxidePanel.
        for line in routed {
            let f = Fake::default();
            assert!(matches!(go(&f, line).1[..], [Started::App(..)]), "{line}");
        }
    }

    #[test]
    fn the_decision_table() {
        let page = Route::Page(Some("devices.input"));
        assert_eq!(plan(page, 0, true), Plan::Open(Some("devices.input")));
        assert_eq!(plan(Route::Page(None), 0, true), Plan::Open(None));
        assert_eq!(plan(Route::NotOurs, 0, true), Plan::PassThrough);
        assert_eq!(plan(page, 0, false), Plan::PassThrough);
        for h in 1..MAX_HOPS {
            assert_eq!(plan(page, h, true), Plan::PassThrough, "{h}");
        }
        for h in [MAX_HOPS, MAX_HOPS + 1, u32::MAX] {
            assert_eq!(plan(page, h, true), Plan::Stop);
            assert_eq!(plan(Route::NotOurs, h, false), Plan::Stop);
        }
    }

    #[test]
    fn hops_parse_and_never_read_as_zero_once_present() {
        assert_eq!(hops(None), 0);
        assert_eq!(hops(Some("0")), 1);
        assert_eq!(hops(Some("")), 1);
        assert_eq!(hops(Some("junk")), 1);
        assert_eq!(hops(Some("-3")), 1);
        assert_eq!(hops(Some(" 4 ")), 4);
        assert_eq!(hops(Some("99999999999")), 1);
    }

    #[test]
    fn our_page_opens_oxidepanel_with_a_typed_list() {
        let f = Fake::default();
        let (code, s) = go(&f, "control /name Microsoft.Mouse");
        assert_eq!(code, exit::OPENED);
        assert_eq!(s, [app(&["--page", "devices.input"])]);
        let f = Fake::default();
        assert_eq!(go(&f, "control").1, [app(&[])]);
    }

    #[test]
    fn everything_else_reaches_the_real_control_panel_verbatim() {
        // Not ours.
        let f = Fake::default();
        let line = r#""C:\WINDOWS\System32\control.exe"/name Microsoft.DeviceManager"#;
        assert_eq!(go(&f, line), (exit::PASSED, vec![real(line, 1)]));
        // Not opted in.
        let f = Fake {
            opted_in: false,
            ..Fake::default()
        };
        assert_eq!(go(&f, "control mouse").1, [real("control mouse", 1)]);
        // Elevated, or not known to be unelevated: OxidePanel's UI never
        // starts elevated, so the real Control Panel (elevated, as Windows
        // would have started it).
        for elevated in [Some(true), None] {
            let f = Fake {
                elevated,
                ..Fake::default()
            };
            assert_eq!(go(&f, "control mouse").1, [real("control mouse", 1)]);
        }
        // No own folder: cannot find OxidePanel, so not opted in.
        let f = Fake {
            own: None,
            ..Fake::default()
        };
        assert_eq!(go(&f, "control mouse").1, [real("control mouse", 1)]);
        // OxidePanel fails to start (missing, say).
        let f = Fake {
            app_fails: true,
            ..Fake::default()
        };
        let (code, s) = go(&f, "control mouse");
        assert_eq!(code, exit::PASSED);
        assert_eq!(
            s,
            [app(&["--page", "devices.input"]), real("control mouse", 1)]
        );
        // Hostile input passes through as it came.
        let f = Fake::default();
        let hostile = "control \"\\\\host\\share\\x.cpl\" & calc";
        assert_eq!(go(&f, hostile).1, [real(hostile, 1)]);
    }

    #[test]
    fn the_cpl_verb_passes_through_in_its_stock_form() {
        let f = Fake {
            opted_in: false,
            ..Fake::default()
        };
        let code = run(
            &f,
            &format!(r#"{STUB} --cpl "C:\WINDOWS\system32\ncpa.cpl","#),
        );
        assert_eq!(code, exit::PASSED);
        assert_eq!(
            f.started.borrow().clone(),
            [real(
                r#""C:\WINDOWS\system32\control.exe" "C:\WINDOWS\system32\ncpa.cpl","#,
                1
            )]
        );
        let f = Fake::default();
        run(
            &f,
            &format!(r#"{STUB} --cpl "C:\WINDOWS\system32\ncpa.cpl","#),
        );
        assert_eq!(
            f.started.borrow().clone(),
            [app(&["--page", "network.overview"])]
        );
    }

    /// The loop guard: a start that already passed through never opens
    /// OxidePanel, passes the count on, and stops at the limit.
    #[test]
    fn a_returning_start_never_redirects_and_the_chain_ends() {
        for h in 1..MAX_HOPS {
            let f = Fake {
                hops: Some(h.to_string()),
                ..Fake::default()
            };
            assert_eq!(go(&f, "control mouse").1, [real("control mouse", h + 1)]);
        }
        let f = Fake {
            hops: Some(MAX_HOPS.to_string()),
            ..Fake::default()
        };
        assert_eq!(go(&f, "control mouse"), (exit::STOPPED, vec![]));
        // Simulate the worst case: every pass-through comes straight back.
        let mut var = None;
        let mut starts = 0;
        loop {
            let f = Fake {
                hops: var.clone(),
                ..Fake::default()
            };
            let (_, s) = go(&f, "control /name Microsoft.DeviceManager");
            match s.as_slice() {
                [Started::Control(_, _, n)] => {
                    starts += 1;
                    var = Some(n.to_string());
                }
                [] => break,
                other => panic!("{other:?}"),
            }
            assert!(starts <= MAX_HOPS);
        }
        assert_eq!(starts, MAX_HOPS);
    }

    #[test]
    fn errors_end_in_the_real_control_panel_or_nothing() {
        // The forwarded line fails: home instead.
        let f = Fake {
            control_fails: 1,
            ..Fake::default()
        };
        let (code, s) = go(&f, "control /name Microsoft.DeviceManager");
        assert_eq!(code, exit::PASSED);
        assert_eq!(
            s,
            [
                real("control /name Microsoft.DeviceManager", 1),
                real(r#""C:\WINDOWS\system32\control.exe""#, 1)
            ]
        );
        // Both fail.
        let f = Fake {
            control_fails: 2,
            ..Fake::default()
        };
        assert_eq!(go(&f, "control x").0, exit::FAILED);
        // No system folder: nothing is started by name instead.
        let f = Fake {
            sys: None,
            ..Fake::default()
        };
        assert_eq!(go(&f, "control mouse"), (exit::NO_SYSTEM_DIR, vec![]));
        // An unreadable own line: the real Control Panel, bare.
        let f = Fake::default();
        assert_eq!(run(&f, r#""unclosed"#), exit::PASSED);
        assert_eq!(
            f.started.borrow().clone(),
            [real(r#""C:\WINDOWS\system32\control.exe""#, 1)]
        );
    }

    /// The real Control Panel is always the system folder's, by full path,
    /// whatever the input names.
    #[test]
    fn only_the_system_control_exe_is_ever_started() {
        for line in [
            "control",
            r"C:\evil\control.exe mouse",
            "notepad.exe x",
            r"\\host\share\control.exe",
        ] {
            let f = Fake {
                opted_in: false,
                ..Fake::default()
            };
            go(&f, line);
            for s in f.started.borrow().iter() {
                match s {
                    Started::Control(exe, ..) => assert_eq!(exe, &control_exe()),
                    Started::App(..) => panic!("not opted in"),
                }
            }
        }
    }
}
