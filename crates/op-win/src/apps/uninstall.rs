//! Turning an installed app into a safe uninstall command.
//!
//! The uninstall command lives in the registry, where any installer (or any
//! program running as the user) can put anything. So it is **never** handed
//! to a shell, and never run as written: it is parsed into a program and
//! its arguments, the program must be an absolute path to an `.exe` that is
//! not a script host or shell, and Windows Installer products are always
//! removed with a command we build ourselves (`msiexec /x {code}`), whatever
//! the registry says.

use super::{AppEntry, AppId};

/// A validated uninstall action. The closed set of things that may run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UninstallPlan {
    /// Run the vendor's uninstaller: an absolute `.exe` path and its raw
    /// argument string. Started with `CreateProcessW` (never a shell); an
    /// elevation-required result retries through `ShellExecuteExW` so the
    /// uninstaller's own manifest raises the prompt.
    Exe { program: String, args: String },
    /// `msiexec.exe /x {code}`, built here.
    Msiexec { product_code: String, quiet: bool },
    /// `PackageManager.RemovePackageAsync`.
    RemovePackage { full_name: String },
}

impl UninstallPlan {
    /// The argument string for [`UninstallPlan::Msiexec`] (empty for the
    /// other plans).
    pub fn msiexec_args(&self) -> String {
        match self {
            UninstallPlan::Msiexec {
                product_code,
                quiet,
            } => {
                if *quiet {
                    format!("/x {product_code} /qn /norestart")
                } else {
                    format!("/x {product_code}")
                }
            }
            _ => String::new(),
        }
    }
}

/// Why an entry cannot be uninstalled from here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// No uninstall command is recorded.
    NoCommand,
    /// The recorded command cannot be parsed.
    Malformed(String),
    /// Parsed, but not something we run (a shell, a relative path, ...).
    Unsupported(String),
    /// The vendor or Windows says it cannot be removed.
    NotRemovable,
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanError::NoCommand => f.write_str("This app has no uninstall command."),
            PlanError::Malformed(m) => write!(f, "The uninstall command could not be read: {m}"),
            PlanError::Unsupported(m) => {
                write!(f, "The uninstall command is not run from here: {m}")
            }
            PlanError::NotRemovable => f.write_str("This app cannot be removed."),
        }
    }
}

impl std::error::Error for PlanError {}

/// Programs an uninstall command may never start: shells and script hosts.
const REFUSED_PROGRAMS: &[&str] = &[
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "wmic.exe",
    "bash.exe",
    "wsl.exe",
];

/// The longest argument string accepted.
const MAX_ARGS: usize = 8192;

/// Whether `s` is `{8-4-4-4-12}` hex digits, the shape of an MSI product code.
pub fn is_product_code(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 38 || b[0] != b'{' || b[37] != b'}' {
        return false;
    }
    b[1..37].iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

/// The first `{GUID}` in `s`, wherever it sits (`/I{...}`, `/x "{...}"`).
fn find_product_code(s: &str) -> Option<&str> {
    s.match_indices('{')
        .filter_map(|(i, _)| s.get(i..i + 38))
        .find(|c| is_product_code(c))
}

fn leaf(program: &str) -> &str {
    program.rsplit(['\\', '/']).next().unwrap_or(program)
}

fn is_msiexec(program: &str) -> bool {
    let l = leaf(program).to_ascii_lowercase();
    l == "msiexec.exe" || l == "msiexec"
}

/// Splits a command line into program and argument string. The program is
/// the quoted prefix, or the shortest unquoted prefix ending in `.exe`
/// (paths with spaces are common in the registry), or for the bare name
/// `msiexec` its first word. No environment expansion happens here.
pub fn parse_command_line(cmd: &str) -> Result<(String, String), PlanError> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return Err(PlanError::Malformed("empty".into()));
    }
    if cmd.contains('\0') {
        return Err(PlanError::Malformed("contains a NUL character".into()));
    }
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest
            .find('"')
            .ok_or_else(|| PlanError::Malformed("unclosed quote".into()))?;
        let program = rest[..end].trim();
        if program.is_empty() {
            return Err(PlanError::Malformed("empty program".into()));
        }
        return Ok((program.to_string(), rest[end + 1..].trim().to_string()));
    }
    let lower = cmd.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(".exe") {
        let end = from + pos + 4;
        let at_boundary = lower[end..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace());
        if at_boundary {
            return Ok((cmd[..end].to_string(), cmd[end..].trim().to_string()));
        }
        from = end;
    }
    // No ".exe": accept only a bare `msiexec`.
    let (first, rest) = cmd.split_once(char::is_whitespace).unwrap_or((cmd, ""));
    if first.eq_ignore_ascii_case("msiexec") {
        return Ok((first.to_string(), rest.trim().to_string()));
    }
    Err(PlanError::Unsupported(
        "it does not start a program (.exe)".into(),
    ))
}

/// Checks an (expanded) program path.
fn validate_program(program: &str) -> Result<(), PlanError> {
    let b = program.as_bytes();
    let absolute = b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    if !absolute {
        return Err(PlanError::Unsupported(
            "the program is not an absolute path".into(),
        ));
    }
    if program
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '*' | '?'))
    {
        return Err(PlanError::Malformed(
            "the program path has invalid characters".into(),
        ));
    }
    if program.split('\\').any(|seg| seg == "..") {
        return Err(PlanError::Unsupported(
            "the program path climbs out of its folder".into(),
        ));
    }
    let name = leaf(program).to_ascii_lowercase();
    if !name.ends_with(".exe") {
        return Err(PlanError::Unsupported("the program is not an .exe".into()));
    }
    if REFUSED_PROGRAMS.contains(&name.as_str()) {
        return Err(PlanError::Unsupported(format!(
            "{name} is a shell or script host"
        )));
    }
    Ok(())
}

fn check_args(args: &str) -> Result<(), PlanError> {
    if args.len() > MAX_ARGS {
        return Err(PlanError::Malformed("the arguments are too long".into()));
    }
    if args.contains('\0') {
        return Err(PlanError::Malformed("contains a NUL character".into()));
    }
    Ok(())
}

/// A package full name is `Name_Version_Arch_ResourceId_PublisherId`:
/// letters, digits, dot, dash, underscore and tilde.
fn is_package_full_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'~'))
}

/// Plans the uninstall of `entry`. `expand` expands `%VAR%` references in a
/// program path (the real implementation passes `ExpandEnvironmentStringsW`).
/// `silent` prefers the quiet command when the entry has one.
pub fn plan_uninstall(
    entry: &AppEntry,
    silent: bool,
    expand: &dyn Fn(&str) -> String,
) -> Result<UninstallPlan, PlanError> {
    if entry.uninstall.no_remove {
        return Err(PlanError::NotRemovable);
    }
    match &entry.id {
        AppId::Msix { full_name } => {
            if !is_package_full_name(full_name) {
                return Err(PlanError::Malformed("the package name is not valid".into()));
            }
            Ok(UninstallPlan::RemovePackage {
                full_name: full_name.clone(),
            })
        }
        // Always built by us from the product code, never from the registry's
        // string (which may say `/I`, meaning repair).
        AppId::Msi { code, .. } if is_product_code(code) => Ok(UninstallPlan::Msiexec {
            product_code: code.clone(),
            quiet: silent,
        }),
        AppId::Msi { .. } => Err(PlanError::Malformed("the product code is not valid".into())),
        AppId::Win32 { .. } => {
            let u = &entry.uninstall;
            let cmd = if silent {
                u.quiet_uninstall_string
                    .as_deref()
                    .or(u.uninstall_string.as_deref())
            } else {
                u.uninstall_string.as_deref()
            }
            .ok_or(PlanError::NoCommand)?;
            let (program, args) = parse_command_line(cmd)?;
            check_args(&args)?;
            if is_msiexec(&program) {
                let code = find_product_code(&args).ok_or_else(|| {
                    PlanError::Unsupported("msiexec without a product code".into())
                })?;
                return Ok(UninstallPlan::Msiexec {
                    product_code: code.to_string(),
                    quiet: silent && u.quiet_uninstall_string.is_some(),
                });
            }
            let program = expand(&program);
            validate_program(&program)?;
            Ok(UninstallPlan::Exe { program, args })
        }
    }
}
