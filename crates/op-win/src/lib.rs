//! Safe wrappers over Windows APIs.
//!
//! # The pattern every area copies
//!
//! Each area (network, power, services, ...) is one module with:
//!
//! - **Types** for what it reads and writes, plain data, no handles.
//! - **A read trait** (`FooRead`) with only side-effect-free calls. Real
//!   implementations of read traits may run live during development.
//! - **A write trait** (`FooWrite`), separate from the read trait. Every
//!   mutation lives here, so a reviewer can see the full blast radius of an
//!   area in one trait. Writes that need elevation are not implemented here:
//!   they become typed `op-proto` requests served by the helper.
//! - **`real`**: the implementation over Win32/WinRT (`System*` types).
//!   Write implementations are written and reviewed but **never exercised**
//!   in development or tests without the owner's explicit OK.
//! - **`fake`**: an in-memory implementation (`Fake*` types) that every test
//!   and the Controls gallery use. Fakes are configurable (seed values,
//!   inject failures) and record what was written.
//!
//! All trait methods are blocking and may be slow (registry, WMI, IP
//! Helper): callers run them on GPUI's background executor, never on the UI
//! thread. Traits are `Send + Sync` so one instance can be shared.
//!
//! See [`appearance`] for a complete read-only area with change
//! notification, and [`launcher`] for a side-effect area with a fake.

pub mod appearance;
pub mod diag;
pub mod hotkey;
pub mod launcher;
pub mod tray;
pub mod window;

// Planned areas. Each module is a stub owned by its page worker, declared
// here up front so workers never need to edit this file.
pub mod apps;
pub mod devices;
pub mod environment;
pub mod network;
pub mod personal;
pub mod power;
pub mod protect;
pub mod services;
pub mod startup;
pub mod system;

/// A failed Windows call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// What was being attempted, e.g. `"read AppsUseLightTheme"`.
    pub context: &'static str,
    /// The OS error text or code.
    pub detail: String,
}

impl Error {
    pub fn new(context: &'static str, detail: impl Into<String>) -> Error {
        Error {
            context,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.context, self.detail)
    }
}

impl std::error::Error for Error {}

#[cfg(windows)]
impl Error {
    pub(crate) fn win(context: &'static str, e: windows::core::Error) -> Error {
        Error::new(context, e.message())
    }
}

/// Keeps a change subscription alive; dropping it unsubscribes.
#[must_use = "dropping the guard stops the notifications"]
pub struct WatchGuard(Option<Box<dyn FnOnce() + Send>>);

impl WatchGuard {
    /// A guard that runs `on_drop` when dropped.
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> WatchGuard {
        WatchGuard(Some(Box::new(on_drop)))
    }

    /// A guard with nothing to clean up.
    pub fn none() -> WatchGuard {
        WatchGuard(None)
    }
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

impl std::fmt::Debug for WatchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WatchGuard")
    }
}
