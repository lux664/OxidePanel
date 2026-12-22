//! `oxide-redirect.exe`: where a redirected Control Panel start lands.
//!
//! Started by Windows in two ways, both switched on only by the owner:
//! - Switch B, the IFEO `Debugger` value on `control.exe` (written by the
//!   elevated helper, `docs/design/protocol-6.md` part B): the command
//!   line is this program, then `control.exe`'s own line;
//! - Switch A, the per-user `.cpl` verb (written by the UI,
//!   `op-app/src/redirect/cpl.rs`): `--cpl "<file>.cpl",<rest>`.
//!
//! It opens OxidePanel on the matching page for an account that switched
//! the redirect on, and in every other case, and on any doubt or error,
//! starts the real Control Panel in a way that cannot come back here
//! (`decide.rs`). It never elevates, writes nothing, reads no network and
//! logs nothing. No window of its own.

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod decide;
#[cfg(windows)]
mod os;
mod route;

fn main() {
    #[cfg(windows)]
    {
        let line = os::command_line();
        std::process::exit(decide::run(&os::RealOs, &line));
    }
    #[cfg(not(windows))]
    std::process::exit(decide::exit::NO_SYSTEM_DIR);
}
