//! The real personal-area implementations, over the registry, COM and Win32.
//!
//! Reads are side-effect free and may run live. **Writes are written and
//! reviewed but never executed in development or tests** without the
//! owner's explicit OK.

mod accounts;
mod clock;
mod region;
mod theme;

pub use accounts::SystemAccounts;
pub use clock::SystemClock;
pub use region::SystemRegion;
pub use theme::SystemPersonalization;

use crate::personal::reg::wide;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};

/// Broadcasts `WM_SETTINGCHANGE` with `area` as the parameter string
/// (`"ImmersiveColorSet"`, `"intl"`), so Explorer and running apps re-read
/// the setting. The broadcast is synchronous: call it once per change, on a
/// worker thread. A hung window costs at most the timeout and is skipped.
pub(crate) fn broadcast_setting_change(area: &str) {
    let param = wide(area);
    // SAFETY: `param` is a NUL-terminated string that outlives the call;
    // the message's lParam points at it for the duration of the broadcast
    // only (SendMessageTimeout is synchronous).
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(param.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            300,
            None,
        );
    }
    let _ = HWND::default();
}

/// Runs `f` on a fresh thread that is a COM single-threaded apartment, and
/// returns its result. `IDesktopWallpaper` must be driven from an STA.
pub(crate) fn on_sta<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, crate::Error> {
    let handle = std::thread::Builder::new()
        .name("op-personal-sta".into())
        .spawn(move || {
            // SAFETY: plain COM initialisation of this new thread, balanced
            // below.
            let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let out = f();
            if init.is_ok() {
                // SAFETY: balances the successful `CoInitializeEx` above.
                unsafe { CoUninitialize() };
            }
            out
        })
        .map_err(|e| crate::Error::new("start COM thread", e.to_string()))?;
    handle
        .join()
        .map_err(|_| crate::Error::new("COM thread", "it panicked"))
}
