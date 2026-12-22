//! The OxidePanel elevated helper.
//!
//! Started once per session by the UI through `ShellExecuteExW` with the
//! `runas` verb, from a worker thread, as the direct result of a user action
//! that needs admin. It serves a closed set of typed requests over a named
//! pipe it creates, validates every parameter, journals every machine
//! change, and exits when the UI goes. It never writes per-user state.
//!
//! This file is deliberately thin; see the library for everything else.
#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
    std::process::exit(run().code());
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn run() -> op_helper::server::Exit {
    use op_helper::backend::{SystemClock, real};
    use op_helper::handler::Handler;
    use op_helper::journal::{FileJournal, MachineJournal, UnavailableJournal, serving_journal};
    use op_helper::server::{self, Exit, ServerConfig};
    use op_helper::{UI_EXE_NAME, args, win};
    use op_proto::win::acl::check_admin_only_writable;

    // DLLs from System32 only, before anything else can load one (6.1).
    win::harden_dll_search();

    // Unconditional: an unelevated copy does nothing at all. This also
    // keeps the binary inert if anything ever spawns it during development.
    if !win::is_elevated() {
        return Exit::NotElevated;
    }

    let Ok(a) = args::parse(std::env::args_os().skip(1)) else {
        return Exit::BadArgs;
    };
    let Some(ui_sid) = win::canonical_user_sid(&a.ui_sid) else {
        return Exit::BadArgs;
    };

    // Both binaries must sit in an admin-only directory (6.1, 6.2): a copy
    // launched from anywhere else refuses to serve.
    let Ok(own) = std::env::current_exe() else {
        return Exit::Internal;
    };
    let Some(dir) = own.parent() else {
        return Exit::Internal;
    };
    let ui_exe = dir.join(UI_EXE_NAME);
    if check_admin_only_writable(&own).is_err() || check_admin_only_writable(&ui_exe).is_err() {
        return Exit::NotInstalled;
    }

    // The machine journal under %ProgramData%, created by the installer.
    // If it is missing or fails verification, every machine change is
    // refused with JournalUnavailable; the helper never repairs it (7.1).
    // If another helper still holds it (a request the UI gave up on is
    // still running), this one exits before creating its pipe: one writer,
    // and the UI can say "still finishing the last change".
    let journal_folder = journal_dir();
    let journal: Box<dyn MachineJournal> = match journal_folder.clone() {
        Some(d) => {
            // Files it creates are made Administrators' at once, so the
            // owner check at the next start never depends on the token's
            // default owner.
            let opened = FileJournal::open_owned(
                &d,
                |p| check_admin_only_writable(p).map_err(|f| f.to_string()),
                win::own_by_administrators,
            );
            match serving_journal(opened) {
                Some(j) => j,
                None => return Exit::JournalInUse,
            }
        }
        None => Box::new(UnavailableJournal("ProgramData not found".into())),
    };

    // The environment digest key and payloads live in `payload\` (A.7).
    let payload = journal_folder.map(|d| d.join("payload"));
    let mut handler = Handler::new(real::backends(payload), journal, Box::new(SystemClock));
    // Settle changes a crashed helper left pending, before serving (7.3).
    handler.reconcile();

    let cfg = ServerConfig::new(a.pipe, a.ui_pid, ui_sid, a.nonce, ui_exe);
    server::run(&cfg, &mut handler)
}

/// `%ProgramData%\OxidePanel\journal`, from the known-folder API rather than
/// the environment.
#[cfg(windows)]
fn journal_dir() -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_ProgramData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the returned string is freed with CoTaskMemFree.
    let base = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        s.ok()?
    };
    Some(
        std::path::PathBuf::from(base)
            .join(op_proto_product_dir())
            .join("journal"),
    )
}

/// Directory name under `%ProgramData%`. Matches `op_core::PRODUCT_NAME`;
/// op-helper does not depend on op-core, so it is restated here.
#[cfg(windows)]
fn op_proto_product_dir() -> &'static str {
    "OxidePanel"
}
