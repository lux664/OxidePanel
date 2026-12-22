//! Devices: mouse and keyboard, sound, displays, printers, Bluetooth.
//!
//! Every page reads and writes through [`DevicesBackend`]: the real `op-win`
//! implementations in the app, fakes in tests. Reads load off the UI thread;
//! every write runs off it too and lands in the undo journal. Nothing here
//! needs the elevated helper: all of these settings are per-user or
//! per-session.

mod bluetooth;
mod display;
mod input;
mod printers;
mod sound;

use crate::page::{Appliers, PageInfo};
use crate::state::Services;
use gpui::App;
use op_core::{ApplyError, Category, ChangeApplier, ChangeOp, MsSettingsUri};
use op_win::devices::{
    AudioRead, AudioWrite, BluetoothRead, DisplayRead, DisplayWrite, InputRead, InputSetting,
    InputWrite, PrinterRead, PrinterWrite,
};
use op_win::launcher::External;
use std::sync::Arc;

pub(crate) const CAT: Category = Category::PersonalAndDevices;

/// Journal area of mouse and keyboard changes.
pub(crate) const INPUT_AREA: &str = "devices.input";
/// Journal area of sound changes.
pub(crate) const SOUND_AREA: &str = "devices.sound";
/// Journal area of display changes.
pub(crate) const DISPLAY_AREA: &str = "devices.display";
/// Journal area of printer changes.
pub(crate) const PRINTERS_AREA: &str = "devices.printers";

/// This module's pages.
pub static PAGES: &[PageInfo] = &[
    input::INFO,
    sound::INFO,
    display::INFO,
    printers::INFO,
    bluetooth::INFO,
];

/// Journal appliers for the areas this module writes.
pub fn appliers() -> Appliers {
    let b = current_backend();
    vec![
        (
            INPUT_AREA,
            Box::new(InputApplier {
                read: b.input_read.clone(),
                write: b.input_write.clone(),
            }),
        ),
        (
            SOUND_AREA,
            Box::new(sound::SoundApplier {
                read: b.audio_read.clone(),
                write: b.audio_write.clone(),
            }),
        ),
        (
            DISPLAY_AREA,
            Box::new(display::DisplayApplier {
                read: b.display_read.clone(),
                write: b.display_write.clone(),
            }),
        ),
        (
            PRINTERS_AREA,
            Box::new(printers::PrintersApplier {
                read: b.printer_read.clone(),
                write: b.printer_write.clone(),
            }),
        ),
    ]
}

// --- The backend ---------------------------------------------------------

/// Every OS call the device pages make.
#[derive(Clone)]
pub struct DevicesBackend {
    pub input_read: Arc<dyn InputRead>,
    pub input_write: Arc<dyn InputWrite>,
    pub audio_read: Arc<dyn AudioRead>,
    pub audio_write: Arc<dyn AudioWrite>,
    pub display_read: Arc<dyn DisplayRead>,
    pub display_write: Arc<dyn DisplayWrite>,
    pub printer_read: Arc<dyn PrinterRead>,
    pub printer_write: Arc<dyn PrinterWrite>,
    pub bluetooth_read: Arc<dyn BluetoothRead>,
}

impl DevicesBackend {
    /// The real implementations. Building them makes no system call.
    #[cfg(not(test))]
    pub fn system() -> DevicesBackend {
        use op_win::devices::{
            SystemAudio, SystemBluetooth, SystemDisplays, SystemInput, SystemPrinters,
        };
        let input = Arc::new(SystemInput);
        let audio = Arc::new(SystemAudio);
        let display = Arc::new(SystemDisplays::system());
        let printers = Arc::new(SystemPrinters);
        DevicesBackend {
            input_read: input.clone(),
            input_write: input,
            audio_read: audio.clone(),
            audio_write: audio,
            display_read: display.clone(),
            display_write: display,
            printer_read: printers.clone(),
            printer_write: printers,
            bluetooth_read: Arc::new(SystemBluetooth),
        }
    }
}

#[cfg(not(test))]
pub(crate) fn current_backend() -> DevicesBackend {
    use std::sync::OnceLock;
    static BACKEND: OnceLock<DevicesBackend> = OnceLock::new();
    BACKEND.get_or_init(DevicesBackend::system).clone()
}

#[cfg(test)]
pub(crate) use test_backend::{current_backend, fakes};

#[cfg(test)]
mod test_backend {
    use super::*;
    use op_win::devices::{FakeAudio, FakeBluetooth, FakeDisplays, FakeInput, FakePrinters};

    /// The fakes behind the backend of the current test thread.
    #[derive(Clone)]
    pub struct FakeSet {
        pub input: Arc<FakeInput>,
        pub audio: Arc<FakeAudio>,
        pub display: Arc<FakeDisplays>,
        pub printers: Arc<FakePrinters>,
        pub bluetooth: Arc<FakeBluetooth>,
    }

    thread_local! {
        static FAKES: FakeSet = FakeSet {
            input: Arc::new(FakeInput::new()),
            audio: Arc::new(FakeAudio::with_fixture()),
            display: Arc::new(FakeDisplays::with_fixture()),
            printers: Arc::new(FakePrinters::with_fixture()),
            bluetooth: Arc::new(FakeBluetooth::with_fixture()),
        };
    }

    /// The fakes for this test (each test runs on its own thread).
    pub fn fakes() -> FakeSet {
        FAKES.with(Clone::clone)
    }

    pub fn current_backend() -> DevicesBackend {
        let f = fakes();
        DevicesBackend {
            input_read: f.input.clone(),
            input_write: f.input,
            audio_read: f.audio.clone(),
            audio_write: f.audio,
            display_read: f.display.clone(),
            display_write: f.display,
            printer_read: f.printers.clone(),
            printer_write: f.printers,
            bluetooth_read: f.bluetooth,
        }
    }
}

// --- Shared helpers ------------------------------------------------------

/// Opens a Windows Settings page (off the UI thread).
pub(crate) fn open_settings(uri: &'static str, cx: &mut App) {
    let launcher = cx.global::<Services>().launcher.clone();
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = launcher.open(External::MsSettings(MsSettingsUri::new(uri))) {
                log::error!("{e}");
            }
        })
        .detach();
}

/// How far a read has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Load {
    Loading,
    Ready,
    Failed(String),
}

// --- Appliers ------------------------------------------------------------

/// Undoes mouse and keyboard changes: puts the old value back if the setting
/// is still as the change left it.
struct InputApplier {
    read: Arc<dyn InputRead>,
    write: Arc<dyn InputWrite>,
}

impl ChangeApplier for InputApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let before = InputSetting::from_journal(&op.key, &op.before)
            .ok_or_else(|| ApplyError::Invalid(format!("setting {:?}", op.key)))?;
        let target = InputSetting::from_journal(&op.key, &op.after)
            .ok_or_else(|| ApplyError::Invalid("saved value".into()))?;
        let current = self
            .read
            .get(before.key())
            .map_err(|e| ApplyError::Failed(e.to_string()))?;
        if current != before {
            return Err(ApplyError::Conflict(format!(
                "{} was changed since",
                before.key().label()
            )));
        }
        self.write
            .set(target, true)
            .map_err(|e| ApplyError::Failed(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use op_core::{Scope, Value};
    use op_win::devices::InputKey;

    fn op(key: &str, before: Value, after: Value) -> ChangeOp {
        ChangeOp {
            area: INPUT_AREA.into(),
            key: key.into(),
            scope: Scope::User,
            before,
            after,
        }
    }

    #[test]
    fn input_undo_checks_the_current_value_then_restores() {
        let f = fakes();
        let b = current_backend();
        let mut ap = InputApplier {
            read: b.input_read.clone(),
            write: b.input_write.clone(),
        };
        // The fixture speed is 8. A change 8 -> 12 was made; undo is 12 -> 8.
        b.input_write
            .set(InputSetting::new(InputKey::PointerSpeed, 12).unwrap(), true)
            .unwrap();
        let undo = op("mouse.speed", Value::Int(12), Value::Int(8));
        ap.apply(&undo).unwrap();
        assert_eq!(f.input.mouse().unwrap().pointer_speed, 8);
        assert!(matches!(ap.apply(&undo), Err(ApplyError::Conflict(_))));
    }

    #[test]
    fn input_undo_rejects_bad_input() {
        let b = current_backend();
        let mut ap = InputApplier {
            read: b.input_read.clone(),
            write: b.input_write.clone(),
        };
        for o in [
            op("nope", Value::Int(1), Value::Int(2)),
            op("mouse.speed", Value::Int(99), Value::Int(2)),
            op("mouse.speed", Value::Text("x".into()), Value::Int(2)),
        ] {
            assert!(matches!(ap.apply(&o), Err(ApplyError::Invalid(_))));
        }
    }

    #[test]
    fn page_entries_belong_to_the_category() {
        for p in PAGES {
            assert_eq!(p.category, CAT);
            assert!(!p.entries.is_empty());
        }
    }
}
