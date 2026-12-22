//! Gives the window its icon at both sizes.
//!
//! GPUI already registers the window class with the icon from resource id 1
//! (the one `build.rs` embeds), but as a single handle at the large size; the
//! title bar's small icon is then scaled down from it. Sending `WM_SETICON`
//! with a 16-pixel pick from the same resource keeps it crisp. Without the
//! resource (another toolchain, a test) every step quietly does nothing.

#[cfg(windows)]
pub fn set(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW, WM_SETICON,
    };
    use windows::core::PCWSTR;

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    // SAFETY: `hwnd` is this process's own live window; the icons are shared
    // handles from our own resource (never destroyed), and a failed load
    // simply skips the message.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        for (which, cx, cy) in [
            (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
            (ICON_BIG, SM_CXICON, SM_CYICON),
        ] {
            if let Ok(icon) = LoadImageW(
                Some(module.into()),
                PCWSTR(1 as _),
                IMAGE_ICON,
                GetSystemMetrics(cx),
                GetSystemMetrics(cy),
                LR_SHARED,
            ) {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
}

#[cfg(not(windows))]
pub fn set(_: &gpui::Window) {}

/// Makes the window deaf to mouse and keyboard (`--view-only`): Windows
/// delivers no input to a disabled window and never activates it. Called
/// while the window is being opened, before any message reaches it.
#[cfg(windows)]
pub fn disable_input(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_DISABLED,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    // SAFETY: `hwnd` is this process's own live window; only its own style
    // bits are read and written.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_DISABLED.0 as isize);
    }
}

#[cfg(not(windows))]
pub fn disable_input(_: &gpui::Window) {}
