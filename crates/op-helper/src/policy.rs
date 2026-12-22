//! Policy that needs no backend: the protected-service denylist and turning
//! a command line from live state into the executable it would run.

use std::path::PathBuf;

use crate::backend::BinaryPolicy;

/// Services the helper never starts, stops or reconfigures, whatever the
/// request says (3.7). Compared case-insensitively. The design's list, plus
/// services whose loss breaks sign-in, networking or the security stack.
pub const PROTECTED_SERVICES: &[&str] = &[
    // From the design.
    "RpcSs",
    "DcomLaunch",
    "RpcEptMapper",
    "LSM",
    "SamSs",
    "EventLog",
    "Power",
    "BFE",
    "mpssvc",
    "WinDefend",
    "wscsvc",
    "SecurityHealthService",
    "CryptSvc",
    "ProfSvc",
    "Schedule",
    // Added: core plumbing and security.
    "PlugPlay",
    "Winmgmt",
    "BrokerInfrastructure",
    "SystemEventsBroker",
    "CoreMessagingRegistrar",
    "StateRepository",
    "UserManager",
    "gpsvc",
    "KeyIso",
    "VaultSvc",
    "Dnscache",
    "nsi",
    "Dhcp",
    "WdNisSvc",
    "Sense",
    "TrustedInstaller",
    "TimeBrokerSvc",
    "AppIDSvc",
    "EntAppSvc",
    "LanmanWorkstation",
];

pub fn is_protected_service(name: &str) -> bool {
    PROTECTED_SERVICES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

/// Resolves the program a command line (a service `ImagePath`, a `Run`
/// value) would start, to an absolute drive-letter path.
///
/// Fails closed (`None`) on anything ambiguous:
///
/// * an unquoted path with a space before its `.exe` (Windows would try
///   `C:\Program.exe` first: the classic unquoted-path hijack);
/// * a relative path (Windows would search for it);
/// * an undefined `%VAR%`;
/// * UNC, device or `\\?\` paths other than the NT `\??\` prefix of an
///   ordinary drive path.
///
/// `\SystemRoot\...` and `System32\...` forms (written by some installers)
/// are resolved against the backend's system root. A path without an
/// extension gets `.exe`, as `CreateProcess` does.
pub fn resolve_executable(cmd: &str, sys: &dyn BinaryPolicy) -> Option<PathBuf> {
    let cmd = cmd.trim_start();
    let raw = if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        rest[..end].to_owned()
    } else {
        let token = cmd.split([' ', '\t']).next()?;
        let lower = cmd.to_ascii_lowercase();
        if let Some(pos) = lower.find(".exe") {
            // A space before ".exe" means Windows would probe shorter
            // prefixes first.
            if cmd[..pos].contains([' ', '\t']) {
                return None;
            }
        }
        token.to_owned()
    };
    if raw.is_empty() {
        return None;
    }
    let expanded = if raw.contains('%') {
        sys.expand_env(&raw)?
    } else {
        raw
    };
    let mut path = normalise_nt_forms(&expanded, sys)?;
    if path.extension().is_none() {
        path.set_extension("exe");
    }
    is_plain_drive_path(&path).then_some(path)
}

/// Resolves `Parameters\ServiceDll` (no arguments, may contain `%VAR%`).
pub fn resolve_service_dll(dll: &str, sys: &dyn BinaryPolicy) -> Option<PathBuf> {
    let dll = dll.trim().trim_matches('"');
    let expanded = if dll.contains('%') {
        sys.expand_env(dll)?
    } else {
        dll.to_owned()
    };
    let path = normalise_nt_forms(&expanded, sys)?;
    is_plain_drive_path(&path).then_some(path)
}

fn normalise_nt_forms(s: &str, sys: &dyn BinaryPolicy) -> Option<PathBuf> {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with(r"\systemroot\") {
        return Some(sys.system_root().join(&s[r"\systemroot\".len()..]));
    }
    if lower.starts_with(r"system32\") {
        return Some(sys.system_root().join(s));
    }
    if let Some(rest) = s.strip_prefix(r"\??\") {
        return Some(PathBuf::from(rest));
    }
    Some(PathBuf::from(s))
}

fn is_plain_drive_path(p: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    let mut c = p.components();
    matches!(c.next(), Some(Component::Prefix(px)) if matches!(px.kind(), Prefix::Disk(_)))
        && c.next() == Some(Component::RootDir)
        && c.all(|x| matches!(x, Component::Normal(_)))
}

/// True if `path` is the shared service host, whose real code is the
/// service's `ServiceDll`.
pub fn is_svchost(path: &std::path::Path, sys: &dyn BinaryPolicy) -> bool {
    let expected = sys.system_root().join("System32").join("svchost.exe");
    path.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::fake::FakeBinaries;

    fn sys() -> FakeBinaries {
        let mut f = FakeBinaries::default();
        f.env.insert("SystemRoot".into(), r"C:\Windows".into());
        f.env
            .insert("ProgramFiles".into(), r"C:\Program Files".into());
        f
    }

    fn r(cmd: &str) -> Option<String> {
        resolve_executable(cmd, &sys()).map(|p| p.display().to_string())
    }

    #[test]
    fn resolves_common_forms() {
        assert_eq!(
            r(r"%SystemRoot%\system32\svchost.exe -k netsvcs -p").as_deref(),
            Some(r"C:\Windows\system32\svchost.exe")
        );
        assert_eq!(
            r(r#""C:\Program Files\Vendor\agent.exe" --service"#).as_deref(),
            Some(r"C:\Program Files\Vendor\agent.exe")
        );
        assert_eq!(
            r(r#""%ProgramFiles%\Vendor\agent.exe""#).as_deref(),
            Some(r"C:\Program Files\Vendor\agent.exe")
        );
        assert_eq!(
            r(r"\SystemRoot\System32\drivers\x.sys").as_deref(),
            Some(r"C:\Windows\System32\drivers\x.sys")
        );
        assert_eq!(
            r(r"System32\spoolsv.exe").as_deref(),
            Some(r"C:\Windows\System32\spoolsv.exe")
        );
        assert_eq!(
            r(r"\??\C:\Tools\svc.exe").as_deref(),
            Some(r"C:\Tools\svc.exe")
        );
        assert_eq!(r(r"C:\Tools\svc").as_deref(), Some(r"C:\Tools\svc.exe"));
    }

    #[test]
    fn ambiguous_or_relative_forms_fail_closed() {
        for bad in [
            r"C:\Program Files\Vendor\agent.exe --x",
            "agent.exe",
            r"Vendor\agent.exe",
            r"%UNDEFINED%\x.exe",
            r#""C:\unterminated.exe"#,
            r"\\server\share\x.exe",
            r#""\\?\C:\x.exe""#,
            r"C:\a\..\b.exe",
            "",
            r#""""#,
        ] {
            assert_eq!(r(bad), None, "{bad}");
        }
    }

    #[test]
    fn denylist_is_case_insensitive() {
        assert!(is_protected_service("rpcss"));
        assert!(is_protected_service("WINDEFEND"));
        assert!(!is_protected_service("Spooler"));
    }

    #[test]
    fn svchost_detection() {
        let s = sys();
        assert!(is_svchost(
            std::path::Path::new(r"c:\windows\system32\SVCHOST.EXE"),
            &s
        ));
        assert!(!is_svchost(
            std::path::Path::new(r"C:\Tools\svchost.exe"),
            &s
        ));
    }
}
