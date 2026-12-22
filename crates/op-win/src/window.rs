//! Attributes of OxidePanel's *own* window. These change only how our
//! window is drawn, never system state.

/// The DWM system backdrop applied to a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackdropType {
    Auto,
    None,
    Mica,
    Acrylic,
    MicaAlt,
    Other(i32),
}

impl BackdropType {
    fn from_raw(v: i32) -> BackdropType {
        match v {
            0 => BackdropType::Auto,
            1 => BackdropType::None,
            2 => BackdropType::Mica,
            3 => BackdropType::Acrylic,
            4 => BackdropType::MicaAlt,
            o => BackdropType::Other(o),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::BackdropType;
    use crate::Error;
    use windows::Win32::Foundation::{HWND, TRUE};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TEXT_COLOR,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmGetWindowAttribute,
        DwmSetWindowAttribute,
    };
    use windows::core::BOOL;

    /// Sets one of the DWM colour attributes of a window. `colorref` is
    /// `0x00BBGGRR`; the top byte must be zero.
    fn set_color(
        hwnd: isize,
        attribute: DWMWINDOWATTRIBUTE,
        colorref: u32,
        what: &'static str,
    ) -> Result<(), Error> {
        let value = colorref & 0x00ff_ffff;
        // SAFETY: `value` is a valid COLORREF of the documented size; an
        // invalid hwnd makes the call fail, not misbehave.
        unsafe {
            DwmSetWindowAttribute(
                HWND(hwnd as *mut _),
                attribute,
                &value as *const u32 as *const _,
                size_of::<u32>() as u32,
            )
        }
        .map_err(|e| Error::win(what, e))
    }

    /// Paints the native title bar of our window in `colorref`
    /// (`0x00BBGGRR`) instead of the system's choice (the accent colour,
    /// when the user has "accent colour on title bars" on), so the caption
    /// blends into the app. The caption buttons and hit testing stay
    /// native. Windows 11 only; fails harmlessly on older builds.
    ///
    /// `hwnd` must be a window owned by this process.
    pub fn set_caption_color(hwnd: isize, colorref: u32) -> Result<(), Error> {
        set_color(hwnd, DWMWA_CAPTION_COLOR, colorref, "set caption colour")
    }

    /// The colour of the title text and caption glyphs of our window.
    pub fn set_caption_text_color(hwnd: isize, colorref: u32) -> Result<(), Error> {
        set_color(hwnd, DWMWA_TEXT_COLOR, colorref, "set caption text colour")
    }

    /// The colour of the thin frame DWM draws around our window.
    pub fn set_border_color(hwnd: isize, colorref: u32) -> Result<(), Error> {
        set_color(
            hwnd,
            DWMWA_BORDER_COLOR,
            colorref,
            "set window border colour",
        )
    }

    /// Tells DWM whether our window is dark, which sets the frame colour and
    /// the tint of the Mica backdrop. GPUI sets this from the *system* mode
    /// and re-applies it when the system mode changes, so the app calls this
    /// again after every theme switch and every system appearance change.
    ///
    /// `hwnd` must be a window owned by this process.
    pub fn set_dark_frame(hwnd: isize, dark: bool) -> Result<(), Error> {
        let value: BOOL = if dark { TRUE } else { BOOL(0) };
        // SAFETY: `value` is a valid BOOL for the documented size; an invalid
        // hwnd makes the call fail, not misbehave.
        unsafe {
            DwmSetWindowAttribute(
                HWND(hwnd as *mut _),
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const BOOL as *const _,
                size_of::<BOOL>() as u32,
            )
        }
        .map_err(|e| Error::win("set window dark mode", e))
    }

    /// Reads which backdrop DWM is applying to a window. Read-only; used to
    /// verify that Mica is active.
    pub fn backdrop_type(hwnd: isize) -> Result<BackdropType, Error> {
        let mut value: i32 = 0;
        // SAFETY: `value` is valid writable storage of the size passed.
        unsafe {
            DwmGetWindowAttribute(
                HWND(hwnd as *mut _),
                DWMWA_SYSTEMBACKDROP_TYPE,
                &mut value as *mut i32 as *mut _,
                size_of::<i32>() as u32,
            )
        }
        .map_err(|e| Error::win("read backdrop type", e))?;
        Ok(BackdropType::from_raw(value))
    }
}

#[cfg(windows)]
pub use imp::{
    backdrop_type, set_border_color, set_caption_color, set_caption_text_color, set_dark_frame,
};
