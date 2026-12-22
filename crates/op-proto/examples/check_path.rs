//! Read-only path check: applies the elevated helper's folder rule to each
//! path argument and prints pass or fail, with the failing component and
//! the reason.
//!
//! ```text
//! cargo run -p op-proto --example check_path -- <path> [<path> ...]
//! ```
//!
//! The rule is [`op_proto::win::acl::check_admin_only_writable`], called
//! unchanged. It is the whole of what the helper applies: to its own
//! executable and to `oxidepanel.exe` beside it, and to
//! `%ProgramData%\OxidePanel\journal` and `journal\payload` before it opens
//! the change log there (op-helper `main.rs`, `FileJournal::open`). The UI
//! applies it to the helper's executable before the UAC prompt. Nothing
//! extra is checked for the journal folders.
//!
//! The check reads each path's position. The path itself and its parent
//! must not let anyone but Administrators, SYSTEM or TrustedInstaller add,
//! delete or rewrite entries. Folders further up only must not let anyone
//! replace an existing entry (creating new ones there is allowed). So run it
//! on the exact paths the helper checks: a shallow path such as
//! `C:\ProgramData` is tested under the strict rule, which is not how the
//! helper sees it.
//!
//! Reads only: each component is opened for `READ_CONTROL` and attributes.
//! Exit code 0 if every path passes, 1 if any fails, 2 on a usage error.
//! Run unelevated, a folder only administrators may read (the journal's
//! `payload`) fails with "access denied"; the helper reads it as
//! administrator.

// A command-line tool: its output is the point.
#![allow(clippy::print_stdout)]

use std::process::ExitCode;

#[cfg(windows)]
fn main() -> ExitCode {
    use op_proto::win::acl::check_admin_only_writable;
    use std::path::PathBuf;

    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if paths.is_empty() {
        eprintln!("usage: check_path <path> [<path> ...]");
        return ExitCode::from(2);
    }
    let mut failed = 0usize;
    for path in &paths {
        match check_admin_only_writable(path) {
            Ok(()) => println!("PASS  {}", path.display()),
            Err(f) => {
                failed += 1;
                println!("FAIL  {}", path.display());
                println!("      at   {}", f.path.display());
                println!("      why  {}", mask_account_sids(&f.reason));
                if let Some(hint) = hint(&f.reason) {
                    println!("      note {hint}");
                }
            }
        }
    }
    println!("{} of {} passed", paths.len() - failed, paths.len());
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("check_path runs on Windows only");
    ExitCode::from(2)
}

/// What a common reason means, for the person reading the output.
#[cfg_attr(not(windows), allow(dead_code))]
fn hint(reason: &str) -> Option<&'static str> {
    if reason.starts_with("cannot open (error 2)") || reason.starts_with("cannot open (error 3)") {
        Some("it does not exist; nothing above it was checked")
    } else if reason.starts_with("cannot open (error 5)") {
        Some(
            "access denied: this account cannot read its security. Expected for the journal's \
             payload folder when run unelevated; the helper reads it as administrator",
        )
    } else if reason.starts_with("is a reparse point") {
        Some("a link or junction: the helper refuses any path through one")
    } else {
        None
    }
}

/// Hides the account part of local and domain SIDs (`S-1-5-21-…`): they
/// identify the machine and the account, and this output may be pasted
/// elsewhere. Well-known SIDs (Users, Authenticated Users, Everyone and the
/// like) stay, since they say which group holds the right.
#[cfg_attr(not(windows), allow(dead_code))]
fn mask_account_sids(reason: &str) -> String {
    const PREFIX: &str = "S-1-5-21-";
    let mut out = String::with_capacity(reason.len());
    let mut rest = reason;
    while let Some(i) = rest.find(PREFIX) {
        out.push_str(&rest[..i]);
        out.push_str("S-1-5-21-… (a local or domain account)");
        let tail = &rest[i + PREFIX.len()..];
        let end = tail
            .find(|c: char| !(c.is_ascii_digit() || c == '-'))
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}
