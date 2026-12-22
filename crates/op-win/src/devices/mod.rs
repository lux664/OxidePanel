//! Devices: displays, sound, mouse and keyboard, printers, Bluetooth.
//!
//! One submodule per area, each with the usual shape: plain types, a read
//! trait, a separate write trait, a real implementation (`System*`, Windows
//! only) and a fake (`Fake*`). Nothing here needs the elevated helper: every
//! write is per-user or per-session and runs in the UI process.
//!
//! # What may run live and what may not
//!
//! The `System*` read paths only query (QueryDisplayConfig, enumeration of
//! audio endpoints, `SystemParametersInfoW` getters, `EnumPrintersW`, WinRT
//! radio and device queries). They are safe to run on the owner's PC.
//!
//! The `System*` write paths are written for review and are **never run in
//! development or tests**. Where a write rests on an undocumented interface
//! (display scale, the default audio device, HDR) it lives in its own module
//! and the real backend reports it as unavailable unless the owner opts in
//! with [`UNVERIFIED_ENV`]; the pages then link to the matching Windows page.
//!
//! Every decision (which mode, which layout, which value) is pure code over
//! plain data and is covered by unit tests. The FFI is a thin last step that
//! re-reads fresh state and patches it, because adapter LUIDs and endpoint
//! ids change across reboots.

pub mod bluetooth;
pub mod display;
pub mod input;
pub mod printers;
pub mod sound;

#[cfg(windows)]
pub(crate) mod policy_config;

pub use input::{
    FakeInput, InputKey, InputRead, InputSetting, InputWrite, KeyboardSettings, MouseSettings,
};

pub use bluetooth::{
    BluetoothRead, BluetoothState, DeviceKind, FakeBluetooth, PairedDevice, RadioInfo, RadioKind,
    RadioState,
};
pub use display::{
    ApplyOutcome, DisplayChange, DisplayError, DisplayId, DisplayLayout, DisplayPlan, DisplayRead,
    DisplayState, DisplayWrite, FakeDisplays, HdrState, Mode, Orientation, PendingRevert,
    RevertStatus, RevertToken, ScaleInfo, plan_change,
};
pub use printers::{
    FakePrinters, Printer, PrinterRead, PrinterStatus, PrinterWrite, PrintersState, Spooler,
    decode_default, encode_default,
};
pub use sound::{
    AudioCall, AudioDevice, AudioRead, AudioSession, AudioWrite, DefaultRoles, FakeAudio, Flow,
    Role, volume_from_permille, volume_to_permille,
};

#[cfg(windows)]
pub use bluetooth::SystemBluetooth;
#[cfg(windows)]
pub use display::SystemDisplays;
#[cfg(windows)]
pub use input::SystemInput;
#[cfg(windows)]
pub use printers::SystemPrinters;
#[cfg(windows)]
pub use sound::SystemAudio;

/// Environment variable that opts in to the features whose Windows interface
/// is undocumented or unverified. A comma-separated list of
/// [`Unverified`] names, for example
/// `OXIDEPANEL_ENABLE_UNVERIFIED=display-scale,audio-default,hdr`.
/// Off by default: the pages show a link to the Windows page instead.
pub const UNVERIFIED_ENV: &str = "OXIDEPANEL_ENABLE_UNVERIFIED";

/// A feature whose real write has never been verified on hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unverified {
    /// `DisplayConfigSetDeviceInfo` type -4 (undocumented).
    DisplayScale,
    /// `IPolicyConfig::SetDefaultEndpoint` (undocumented COM interface).
    AudioDefault,
    /// The v1 `SET_ADVANCED_COLOR_STATE` request (unresolved on build 26300).
    Hdr,
    /// The Control Panel redirect: written and reviewed, never switched on.
    ControlPanel,
}

impl Unverified {
    /// The name used in [`UNVERIFIED_ENV`].
    pub const fn name(self) -> &'static str {
        match self {
            Unverified::DisplayScale => "display-scale",
            Unverified::AudioDefault => "audio-default",
            Unverified::Hdr => "hdr",
            Unverified::ControlPanel => "control-panel",
        }
    }

    /// Whether `list` (the value of [`UNVERIFIED_ENV`]) enables this
    /// feature. Names are matched exactly after trimming; `all` enables
    /// every one.
    pub fn listed_in(self, list: &str) -> bool {
        list.split(',')
            .map(str::trim)
            .any(|n| n == self.name() || n == "all")
    }

    /// Whether the owner opted in to this feature.
    pub fn enabled(self) -> bool {
        std::env::var(UNVERIFIED_ENV).is_ok_and(|v| self.listed_in(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_list_is_parsed_exactly() {
        assert!(Unverified::Hdr.listed_in("hdr"));
        assert!(Unverified::Hdr.listed_in("display-scale, hdr"));
        assert!(Unverified::AudioDefault.listed_in("all"));
        assert!(!Unverified::Hdr.listed_in(""));
        assert!(!Unverified::Hdr.listed_in("hdr2"));
        assert!(!Unverified::DisplayScale.listed_in("hdr,audio-default"));
    }
}
