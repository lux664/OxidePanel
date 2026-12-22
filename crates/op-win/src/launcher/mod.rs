//! Opens Windows Settings pages, Control Panel items, `.cpl` applets, `.msc`
//! consoles, Windows tools and protocol URLs.
//!
//! Launching changes no system state, but it does open a window, so tests
//! use [`FakeLauncher`] and the pure [`plan`] function only.
//!
//! Everything launched comes from a compiled-in table: the closed
//! [`ControlPanelItem`] enum, `ms-settings:` URIs (checked for shape) and the
//! generated settings index. The index types (`ControlPanelName`,
//! `CplApplet`, `MscConsole`, `ProgramCommand`, `ProtocolUri`) cannot be built
//! outside `op-core`, and [`validate`] refuses any of them that is not a
//! member of the index table. No string typed by the user, read from a file
//! or received from another process reaches `ShellExecute`.

#[cfg(windows)]
mod real;

#[cfg(windows)]
pub use real::SystemLauncher;

use crate::Error;
use op_core::control_panel::ControlPanelLaunch;
use op_core::{
    ControlPanelItem, ControlPanelName, CplApplet, MsSettingsUri, MscConsole, ProgramCommand,
    ProtocolUri, SettingTarget,
};
use std::sync::{Arc, Mutex};

/// Something outside OxidePanel that can be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum External {
    MsSettings(MsSettingsUri),
    ControlPanel(ControlPanelItem),
    ControlPanelName(ControlPanelName),
    Cpl(CplApplet),
    Msc(MscConsole),
    Program(ProgramCommand),
    Protocol(ProtocolUri),
}

impl External {
    /// The external target of a setting, or `None` for a native page.
    pub fn from_target(target: SettingTarget) -> Option<External> {
        match target {
            SettingTarget::Page { .. } => None,
            SettingTarget::MsSettings(uri) => Some(External::MsSettings(uri)),
            SettingTarget::ControlPanel(item) => Some(External::ControlPanel(item)),
            SettingTarget::ControlPanelName(n) => Some(External::ControlPanelName(n)),
            SettingTarget::Cpl(c) => Some(External::Cpl(c)),
            SettingTarget::Msc(m) => Some(External::Msc(m)),
            SettingTarget::Program(p) => Some(External::Program(p)),
            SettingTarget::Protocol(u) => Some(External::Protocol(u)),
        }
    }

    /// The setting target this came from.
    pub fn target(self) -> SettingTarget {
        match self {
            External::MsSettings(u) => SettingTarget::MsSettings(u),
            External::ControlPanel(i) => SettingTarget::ControlPanel(i),
            External::ControlPanelName(n) => SettingTarget::ControlPanelName(n),
            External::Cpl(c) => SettingTarget::Cpl(c),
            External::Msc(m) => SettingTarget::Msc(m),
            External::Program(p) => SettingTarget::Program(p),
            External::Protocol(u) => SettingTarget::Protocol(u),
        }
    }
}

/// Opens external pages. Blocking (it may wait on the shell); call off the
/// UI thread.
pub trait Launcher: Send + Sync {
    fn open(&self, target: External) -> Result<(), Error>;
}

fn rejected(what: &'static str, detail: String) -> Error {
    Error::new(what, format!("rejected {detail}"))
}

/// Checks a target before launch: it has the shape the launcher accepts and,
/// for everything that comes from the settings index, it is a member of the
/// compiled-in table. Both shapes come from `'static` tables validated at
/// compile time or in tests; this is defence in depth.
pub fn validate(target: External) -> Result<(), Error> {
    let listed = |name: &'static str, ok: bool| -> Result<(), Error> {
        if !ok {
            Err(rejected(name, format!("{target:?}")))
        } else if !op_core::index::is_listed(target.target()) {
            Err(rejected(name, format!("{target:?}: not in the index")))
        } else {
            Ok(())
        }
    };
    match target {
        External::MsSettings(uri) => {
            let s = uri.as_str();
            let ok = s
                .strip_prefix("ms-settings:")
                .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
            if ok {
                Ok(())
            } else {
                Err(rejected("open settings page", format!("uri {s:?}")))
            }
        }
        External::ControlPanel(item) => {
            let launch: ControlPanelLaunch = item.launch();
            if launch.is_well_formed() {
                Ok(())
            } else {
                Err(rejected("open control panel item", format!("{launch:?}")))
            }
        }
        External::ControlPanelName(n) => listed("open control panel item", n.is_well_formed()),
        External::Cpl(c) => listed("open control panel applet", c.is_well_formed()),
        External::Msc(m) => listed("open management console", m.is_well_formed()),
        External::Program(p) => listed("open Windows tool", p.is_well_formed()),
        External::Protocol(u) => listed("open Windows page", u.is_well_formed()),
    }
}

/// The Windows folders launches are resolved against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemDirs {
    /// `%SystemRoot%\System32`, without a trailing separator.
    pub system32: String,
    /// `%SystemRoot%`, without a trailing separator.
    pub windows: String,
}

/// What to hand to `ShellExecuteW("open", file, params)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    /// An absolute path, or a URI for a protocol handler.
    pub file: String,
    pub params: Option<String>,
}

/// Works out the exact `ShellExecute` call for a target. Pure: the Windows
/// folders and the file-exists check are passed in, so every entry of the
/// index can be planned in a test without touching the system. Programs and
/// consoles are resolved to an absolute path in `System32` (then the Windows
/// folder) and must exist there; `control.exe` and `ms-settings:` URIs are
/// used as they are.
pub fn plan(
    target: External,
    dirs: &SystemDirs,
    exists: &dyn Fn(&str) -> bool,
) -> Result<LaunchPlan, Error> {
    validate(target)?;
    let control = || format!("{}\\control.exe", dirs.system32);
    let resolve = |what: &'static str, file: &str, folders: &[&str]| -> Result<String, Error> {
        folders
            .iter()
            .map(|d| format!("{d}\\{file}"))
            .find(|p| exists(p))
            .ok_or_else(|| Error::new(what, format!("{file} is not present on this PC")))
    };
    Ok(match target {
        External::MsSettings(uri) => LaunchPlan {
            file: uri.as_str().to_string(),
            params: None,
        },
        External::ControlPanel(item) => LaunchPlan {
            file: control(),
            params: Some(item.launch().control_exe_args()),
        },
        External::ControlPanelName(n) => LaunchPlan {
            file: control(),
            params: Some(n.control_exe_args()),
        },
        External::Cpl(c) => LaunchPlan {
            file: control(),
            params: Some(c.control_exe_args()),
        },
        External::Msc(m) => LaunchPlan {
            file: resolve("open management console", m.file(), &[&dirs.system32])?,
            params: None,
        },
        External::Program(p) => {
            let params = p.parameters();
            LaunchPlan {
                file: resolve(
                    "open Windows tool",
                    p.exe(),
                    &[&dirs.system32, &dirs.windows],
                )?,
                params: (!params.is_empty()).then_some(params),
            }
        }
        External::Protocol(u) => LaunchPlan {
            file: u.as_str().to_string(),
            params: None,
        },
    })
}

/// The variable OxidePanel's Control Panel redirect program
/// (`oxide-redirect.exe`) counts its passes in. Any value makes it hand
/// the start to Windows' own Control Panel, never back to OxidePanel, so
/// "Open in Windows" opens Windows' page even with the redirect on. The
/// stub's tests check that this text matches theirs.
pub const REDIRECT_HOPS_VAR: &str = "OXIDEPANEL_REDIRECT_HOPS";

/// How a planned launch is started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// `ShellExecuteW("open", file, params)`.
    Shell,
    /// `CreateProcessW` of the plan's file (`System32\control.exe`), with
    /// this whole command line and [`child_environment`]: the program the
    /// redirect catches, so only this child carries [`REDIRECT_HOPS_VAR`].
    Direct { command_line: String },
}

/// Whether `plan` starts `control.exe` (every Control Panel item, `.cpl`
/// applet and canonical name, and the `control.exe` tool entry). Pure.
pub fn start_of(plan: &LaunchPlan, dirs: &SystemDirs) -> Start {
    let control = format!("{}\\control.exe", dirs.system32);
    if !plan.file.eq_ignore_ascii_case(&control) {
        return Start::Shell;
    }
    let mut command_line = format!("\"{}\"", plan.file);
    if let Some(p) = &plan.params {
        command_line.push(' ');
        command_line.push_str(p);
    }
    Start::Direct { command_line }
}

/// The environment block for a `control.exe` this program starts: `vars`
/// (this process's own environment) with [`REDIRECT_HOPS_VAR`] set to 1,
/// sorted by name ignoring case, as `CREATE_UNICODE_ENVIRONMENT` wants.
/// Builds a copy: this process's environment, and the user's and
/// machine's, are never changed.
#[cfg(windows)]
pub fn child_environment(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut vars: Vec<_> = vars
        .into_iter()
        .filter(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case(REDIRECT_HOPS_VAR))
        .collect();
    vars.push((REDIRECT_HOPS_VAR.into(), "1".into()));
    vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// True if the target exists on this PC (read-only: it looks for the file, it
/// opens nothing). Used to hide entries such as `gpedit.msc` on Windows Home.
/// Targets that are not files (URIs, `control.exe` items) count as present.
#[cfg(windows)]
pub fn is_present_here(target: SettingTarget) -> bool {
    real::is_present_here(target)
}

/// Non-Windows builds have nothing to look for.
#[cfg(not(windows))]
pub fn is_present_here(_target: SettingTarget) -> bool {
    true
}

/// Records what would have been opened.
#[derive(Clone, Debug, Default)]
pub struct FakeLauncher {
    opened: Arc<Mutex<Vec<External>>>,
}

impl FakeLauncher {
    pub fn new() -> FakeLauncher {
        FakeLauncher::default()
    }

    /// Everything opened so far, in order.
    pub fn opened(&self) -> Vec<External> {
        self.opened.lock().unwrap().clone()
    }
}

impl Launcher for FakeLauncher {
    fn open(&self, target: External) -> Result<(), Error> {
        validate(target)?;
        self.opened.lock().unwrap().push(target);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use op_core::PageId;
    use op_core::index::{WINDOWS_ENTRIES, by_id};

    fn dirs() -> SystemDirs {
        SystemDirs {
            system32: "C:\\Windows\\System32".into(),
            windows: "C:\\Windows".into(),
        }
    }

    fn plan_of(id: &str, exists: &dyn Fn(&str) -> bool) -> Result<LaunchPlan, Error> {
        let e = by_id(id).unwrap_or_else(|| panic!("no entry {id}"));
        plan(External::from_target(e.target).unwrap(), &dirs(), exists)
    }

    fn lp(file: &str, params: Option<&str>) -> LaunchPlan {
        LaunchPlan {
            file: file.into(),
            params: params.map(String::from),
        }
    }

    #[test]
    fn native_pages_are_not_external() {
        let t = SettingTarget::page(PageId::new("app.appearance"));
        assert_eq!(External::from_target(t), None);
    }

    #[test]
    fn fake_records_and_validates() {
        let l = FakeLauncher::new();
        let uri = External::MsSettings(MsSettingsUri::new("ms-settings:sound"));
        l.open(uri).unwrap();
        l.open(External::ControlPanel(ControlPanelItem::Sound))
            .unwrap();
        assert_eq!(l.opened().len(), 2);
        for item in ControlPanelItem::ALL {
            assert!(validate(External::ControlPanel(*item)).is_ok());
        }
    }

    #[test]
    fn every_index_entry_validates_and_plans_without_a_system() {
        let always = |_: &str| true;
        let mut n = 0;
        for e in WINDOWS_ENTRIES {
            let ext = External::from_target(e.target).expect("index entries are external");
            assert_eq!(ext.target(), e.target);
            validate(ext).unwrap_or_else(|err| panic!("{}: {err}", e.id));
            let p = plan(ext, &dirs(), &always).unwrap_or_else(|err| panic!("{}: {err}", e.id));
            assert!(!p.file.is_empty(), "{}", e.id);
            for text in std::iter::once(&p.file).chain(p.params.iter()) {
                assert!(
                    !text.contains(['&', '|', '<', '>', '^', '%', ';', '`']),
                    "{}: {text}",
                    e.id
                );
            }
            n += 1;
        }
        assert_eq!(n, WINDOWS_ENTRIES.len());
        // The fake records every one without opening anything.
        let l = FakeLauncher::new();
        for e in WINDOWS_ENTRIES {
            l.open(External::from_target(e.target).unwrap()).unwrap();
        }
        assert_eq!(l.opened().len(), WINDOWS_ENTRIES.len());
    }

    #[test]
    fn exact_launch_lines() {
        let always = |_: &str| true;
        let sys = "C:\\Windows\\System32";
        assert_eq!(
            plan_of("ms.network-wifi", &always).unwrap(),
            lp("ms-settings:network-wifi", None)
        );
        assert_eq!(
            plan_of("cpl.mmsys.recording", &always).unwrap(),
            lp(&format!("{sys}\\control.exe"), Some("mmsys.cpl,,1"))
        );
        assert_eq!(
            plan_of("cpl.ncpa", &always).unwrap(),
            lp(&format!("{sys}\\control.exe"), Some("ncpa.cpl"))
        );
        assert_eq!(
            plan_of("cp.Microsoft.WindowsFirewall.Apps", &always).unwrap(),
            lp(
                &format!("{sys}\\control.exe"),
                Some("/name Microsoft.WindowsFirewall /page pageConfigureApps")
            )
        );
        assert_eq!(
            plan_of("cp.Microsoft.Sound", &always).unwrap(),
            lp(
                &format!("{sys}\\control.exe"),
                Some("/name Microsoft.Sound")
            )
        );
        assert_eq!(
            plan_of("msc.services", &always).unwrap(),
            lp(&format!("{sys}\\services.msc"), None)
        );
        assert_eq!(
            plan_of("cmd.EnvironmentVariables", &always).unwrap(),
            lp(
                &format!("{sys}\\rundll32.exe"),
                Some("sysdm.cpl,EditEnvironmentVariables")
            )
        );
        assert_eq!(
            plan_of("cmd.shell.commonstartup", &always).unwrap().params,
            Some("\"shell:common startup\"".to_string())
        );
        assert_eq!(
            plan_of("cmd.proto.defender.threat", &always).unwrap(),
            lp("windowsdefender://threat", None)
        );
    }

    #[test]
    fn programs_resolve_system32_then_windows_and_must_exist() {
        let only_windows = |p: &str| p == "C:\\Windows\\regedit.exe";
        assert_eq!(
            plan_of("cmd.regedit", &only_windows).unwrap(),
            lp("C:\\Windows\\regedit.exe", None)
        );
        let both = |p: &str| p.ends_with("regedit.exe");
        assert_eq!(
            plan_of("cmd.regedit", &both).unwrap().file,
            "C:\\Windows\\System32\\regedit.exe"
        );
        let nothing = |_: &str| false;
        assert!(plan_of("cmd.regedit", &nothing).is_err());
        assert!(plan_of("msc.gpedit", &nothing).is_err());
        // URIs and control.exe items need no file.
        assert!(plan_of("ms.network-wifi", &nothing).is_ok());
        assert!(plan_of("cpl.ncpa", &nothing).is_ok());
    }
}

#[cfg(test)]
mod hop_tests {
    use super::*;
    use op_core::index::WINDOWS_ENTRIES;

    fn dirs() -> SystemDirs {
        SystemDirs {
            system32: "C:\\Windows\\System32".into(),
            windows: "C:\\Windows".into(),
        }
    }

    /// Every index entry that starts `control.exe` is started directly
    /// (so its child carries the hop count); nothing else is.
    #[test]
    fn control_exe_targets_start_directly_and_only_they() {
        let mut direct = 0;
        for e in WINDOWS_ENTRIES {
            let Some(ext) = External::from_target(e.target) else {
                continue;
            };
            let Ok(p) = plan(ext, &dirs(), &|_| true) else {
                continue;
            };
            let control = p
                .file
                .eq_ignore_ascii_case("C:\\Windows\\System32\\control.exe");
            match start_of(&p, &dirs()) {
                Start::Direct { command_line } => {
                    assert!(control, "{}", e.id);
                    let expect = match &p.params {
                        Some(a) => format!("\"{}\" {a}", p.file),
                        None => format!("\"{}\"", p.file),
                    };
                    assert_eq!(command_line, expect);
                    direct += 1;
                }
                Start::Shell => assert!(!control, "{}", e.id),
            }
        }
        assert!(direct > 0);
        // The tool entry that is `control.exe` itself, with no arguments.
        let p = LaunchPlan {
            file: "c:\\windows\\system32\\CONTROL.EXE".into(),
            params: None,
        };
        assert!(matches!(start_of(&p, &dirs()), Start::Direct { .. }));
        let p = LaunchPlan {
            file: "ms-settings:display".into(),
            params: None,
        };
        assert_eq!(start_of(&p, &dirs()), Start::Shell);
    }

    fn block_vars(block: &[u16]) -> Vec<String> {
        assert_eq!(&block[block.len() - 2..], &[0, 0], "double NUL");
        String::from_utf16(&block[..block.len() - 2])
            .unwrap()
            .split('\0')
            .map(String::from)
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn the_child_block_carries_the_hop_count_and_ours_is_unchanged() {
        let before: Vec<_> = std::env::vars_os().collect();
        let block = child_environment(std::env::vars_os());
        let after: Vec<_> = std::env::vars_os().collect();
        assert_eq!(before, after, "this process's environment is unchanged");
        assert_eq!(std::env::var_os(REDIRECT_HOPS_VAR), None);
        let vars = block_vars(&block);
        assert_eq!(
            vars.iter()
                .filter(|v| v.to_uppercase().starts_with("OXIDEPANEL_REDIRECT_HOPS="))
                .collect::<Vec<_>>(),
            ["OXIDEPANEL_REDIRECT_HOPS=1"]
        );
        assert_eq!(vars.len(), before.len() + 1);
        // Invented values: an inherited count of any spelling is replaced,
        // the rest kept, sorted ignoring case.
        let vars = block_vars(&child_environment([
            ("Zeta".into(), "z".into()),
            ("oxidepanel_redirect_hops".into(), "7".into()),
            ("alpha".into(), "a=b".into()),
        ]));
        assert_eq!(vars, ["alpha=a=b", "OXIDEPANEL_REDIRECT_HOPS=1", "Zeta=z"]);
    }
}
