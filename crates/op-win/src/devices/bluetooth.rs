//! Bluetooth: radios and paired devices, read-only.
//!
//! Pairing, unpairing and connecting stay in Windows (they show system UI
//! and nothing beyond "no radio" could be verified on the development PC),
//! so this module only reads. The list is read through WinRT, which sees
//! both classic and low-energy devices, and only when a Bluetooth radio
//! exists: the radio list also contains Wi-Fi, which is filtered out.
//!
//! No inquiry (scan) is ever started: that is an action that takes seconds
//! and drains the radio, not a read.

use crate::Error;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioKind {
    Bluetooth,
    WiFi,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioState {
    On,
    Off,
    /// Turned off by hardware, policy or airplane mode.
    Disabled,
    Unknown,
}

impl RadioState {
    pub const fn label(self) -> &'static str {
        match self {
            RadioState::On => "On",
            RadioState::Off => "Off",
            RadioState::Disabled => "Disabled",
            RadioState::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RadioInfo {
    pub name: String,
    pub kind: RadioKind,
    pub state: RadioState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Classic,
    LowEnergy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedDevice {
    pub name: String,
    pub connected: bool,
    pub kind: DeviceKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BluetoothState {
    /// Bluetooth radios only (Wi-Fi and the rest are filtered out).
    pub radios: Vec<RadioInfo>,
    pub devices: Vec<PairedDevice>,
}

pub trait BluetoothRead: Send + Sync {
    fn state(&self) -> Result<BluetoothState, Error>;
}

/// Keeps only the Bluetooth radios, in name order.
pub fn bluetooth_radios(all: Vec<RadioInfo>) -> Vec<RadioInfo> {
    let mut v: Vec<RadioInfo> = all
        .into_iter()
        .filter(|r| r.kind == RadioKind::Bluetooth)
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

// --- Fake ------------------------------------------------------------------

/// A configurable Bluetooth stack.
pub struct FakeBluetooth {
    inner: Mutex<(BluetoothState, bool)>,
}

impl FakeBluetooth {
    /// A radio that is on, with two paired devices (one connected).
    pub fn with_fixture() -> FakeBluetooth {
        FakeBluetooth {
            inner: Mutex::new((
                BluetoothState {
                    radios: vec![RadioInfo {
                        name: "Contoso Wireless Adapter".into(),
                        kind: RadioKind::Bluetooth,
                        state: RadioState::On,
                    }],
                    devices: vec![
                        PairedDevice {
                            name: "Fabrikam Headset".into(),
                            connected: true,
                            kind: DeviceKind::Classic,
                        },
                        PairedDevice {
                            name: "Contoso Keyboard".into(),
                            connected: false,
                            kind: DeviceKind::LowEnergy,
                        },
                    ],
                },
                false,
            )),
        }
    }

    /// What this development PC shows: no Bluetooth radio, only Wi-Fi.
    pub fn no_radio() -> FakeBluetooth {
        let f = FakeBluetooth::with_fixture();
        f.inner.lock().unwrap().0 = BluetoothState::default();
        f
    }

    pub fn set_state(&self, state: BluetoothState) {
        self.inner.lock().unwrap().0 = state;
    }

    pub fn set_fail_reads(&self, fail: bool) {
        self.inner.lock().unwrap().1 = fail;
    }
}

impl BluetoothRead for FakeBluetooth {
    fn state(&self) -> Result<BluetoothState, Error> {
        let i = self.inner.lock().unwrap();
        if i.1 {
            return Err(Error::new("read Bluetooth", "the Bluetooth service failed"));
        }
        Ok(i.0.clone())
    }
}

// --- Real ------------------------------------------------------------------

/// The real Bluetooth reader (WinRT). Read-only, safe to run live.
#[cfg(windows)]
pub struct SystemBluetooth;

#[cfg(windows)]
mod real {
    use super::*;
    use crate::startup::reg::ComGuard;
    use windows::Devices::Bluetooth::{
        BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice,
    };
    use windows::Devices::Enumeration::DeviceInformation;
    use windows::Devices::Radios::{Radio, RadioKind as WinKind, RadioState as WinState};
    use windows::core::HSTRING;

    fn err(context: &'static str) -> impl Fn(windows::core::Error) -> Error {
        move |e| Error::win(context, e)
    }

    fn radios() -> Result<Vec<RadioInfo>, Error> {
        let list = Radio::GetRadiosAsync()
            .and_then(|a| a.join())
            .map_err(err("list radios"))?;
        let mut out = Vec::new();
        for r in list {
            let kind = match r.Kind() {
                Ok(WinKind::Bluetooth) => RadioKind::Bluetooth,
                Ok(WinKind::WiFi) => RadioKind::WiFi,
                _ => RadioKind::Other,
            };
            let state = match r.State() {
                Ok(WinState::On) => RadioState::On,
                Ok(WinState::Off) => RadioState::Off,
                Ok(WinState::Disabled) => RadioState::Disabled,
                _ => RadioState::Unknown,
            };
            out.push(RadioInfo {
                name: r.Name().map(|n| n.to_string()).unwrap_or_default(),
                kind,
                state,
            });
        }
        Ok(out)
    }

    fn paired(selector: &HSTRING, kind: DeviceKind) -> Result<Vec<PairedDevice>, Error> {
        let found = DeviceInformation::FindAllAsyncAqsFilter(selector)
            .and_then(|a| a.join())
            .map_err(err("list paired devices"))?;
        let mut out = Vec::new();
        for d in found {
            let (Ok(id), Ok(name)) = (d.Id(), d.Name()) else {
                continue;
            };
            // Whether it is connected right now: opening the device object
            // does not connect it.
            let connected = match kind {
                DeviceKind::Classic => BluetoothDevice::FromIdAsync(&id)
                    .and_then(|a| a.join())
                    .and_then(|d| d.ConnectionStatus()),
                DeviceKind::LowEnergy => BluetoothLEDevice::FromIdAsync(&id)
                    .and_then(|a| a.join())
                    .and_then(|d| d.ConnectionStatus()),
            }
            .map(|s| s == BluetoothConnectionStatus::Connected)
            .unwrap_or(false);
            out.push(PairedDevice {
                name: name.to_string(),
                connected,
                kind,
            });
        }
        Ok(out)
    }

    impl BluetoothRead for SystemBluetooth {
        fn state(&self) -> Result<BluetoothState, Error> {
            let _com = ComGuard::new();
            let radios = bluetooth_radios(radios()?);
            if radios.is_empty() {
                return Ok(BluetoothState::default());
            }
            let classic = BluetoothDevice::GetDeviceSelectorFromPairingState(true)
                .map_err(err("build the device filter"))?;
            let le = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)
                .map_err(err("build the device filter"))?;
            let mut devices = paired(&classic, DeviceKind::Classic)?;
            devices.extend(paired(&le, DeviceKind::LowEnergy).unwrap_or_default());
            devices.sort_by_key(|d| d.name.to_lowercase());
            devices.dedup_by(|a, b| a.name == b.name);
            Ok(BluetoothState { radios, devices })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn radio(kind: RadioKind, name: &str) -> RadioInfo {
        RadioInfo {
            name: name.into(),
            kind,
            state: RadioState::Off,
        }
    }

    #[test]
    fn only_bluetooth_radios_are_kept() {
        // This PC's real list: a Wi-Fi radio and nothing else.
        assert!(bluetooth_radios(vec![radio(RadioKind::WiFi, "Wi-Fi")]).is_empty());
        let v = bluetooth_radios(vec![
            radio(RadioKind::WiFi, "Wi-Fi"),
            radio(RadioKind::Bluetooth, "B"),
            radio(RadioKind::Bluetooth, "A"),
        ]);
        assert_eq!(
            v.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["A", "B"]
        );
    }

    #[test]
    fn the_fake_covers_present_absent_and_failing() {
        let f = FakeBluetooth::with_fixture();
        let s = f.state().unwrap();
        assert_eq!(s.radios.len(), 1);
        assert_eq!(s.devices.iter().filter(|d| d.connected).count(), 1);
        let n = FakeBluetooth::no_radio();
        assert_eq!(n.state().unwrap(), BluetoothState::default());
        f.set_fail_reads(true);
        assert!(f.state().is_err());
    }
}
