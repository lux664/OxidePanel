//! A synthetic PC for tests and the gallery. Every name here is made up.

use super::{
    CpuInfo, DeviceOverview, DeviceProblem, GpuInfo, MemoryInfo, OsInfo, SystemInfo, SystemRead,
    UpdateStatus, Volume, VolumeKind,
};
use crate::Error;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct Inner {
    info: SystemInfo,
    gpus: Vec<GpuInfo>,
    volumes: Vec<Volume>,
    devices: DeviceOverview,
    updates: UpdateStatus,
    fail: bool,
}

/// A configurable [`SystemRead`]. Clones share state.
#[derive(Clone, Debug)]
pub struct FakeSystem {
    inner: Arc<Mutex<Inner>>,
}

const GB: u64 = 1 << 30;

impl FakeSystem {
    /// A Windows 11 build whose registry product name says "Windows 10", one
    /// lettered volume plus a hidden partition and an empty card reader, one
    /// disabled and one driverless device.
    pub fn with_fixture() -> FakeSystem {
        let info = SystemInfo {
            computer_name: "CONTOSO-PC".into(),
            os: OsInfo {
                name: super::windows_name(26_100, "Core", "Windows 10 Home"),
                display_version: Some("25H2".into()),
                build: "26100.4061".into(),
                installed_unix: Some(1_700_000_000),
            },
            cpu: CpuInfo {
                name: "Contoso Core X9 3000".into(),
                base_mhz: Some(3_000),
                cores: 8,
                logical: 12,
                hybrid: true,
            },
            memory: MemoryInfo {
                installed: Some(32 * GB),
                usable: 31 * GB + GB * 8 / 10,
                used_percent: 41,
            },
            uptime_secs: 3 * 86_400 + 4 * 3_600,
        };
        FakeSystem {
            inner: Arc::new(Mutex::new(Inner {
                info,
                gpus: vec![
                    GpuInfo {
                        name: "Fabrikam Graphics 4000".into(),
                        vendor: "NVIDIA".into(),
                        dedicated: 12 * GB,
                    },
                    GpuInfo {
                        name: "Contoso Integrated Graphics".into(),
                        vendor: "Intel".into(),
                        dedicated: GB / 8,
                    },
                ],
                volumes: vec![
                    Volume {
                        mounts: vec!["C:\\".into()],
                        label: "System".into(),
                        file_system: "NTFS".into(),
                        kind: VolumeKind::Fixed,
                        total: 930 * GB,
                        free: 124 * GB,
                        no_media: false,
                    },
                    Volume {
                        mounts: vec![],
                        label: String::new(),
                        file_system: "FAT32".into(),
                        kind: VolumeKind::Fixed,
                        total: GB / 4,
                        free: GB / 8,
                        no_media: false,
                    },
                    Volume {
                        mounts: vec!["E:\\".into()],
                        label: String::new(),
                        file_system: String::new(),
                        kind: VolumeKind::Removable,
                        total: 0,
                        free: 0,
                        no_media: true,
                    },
                ],
                devices: DeviceOverview {
                    present: 251,
                    problems: vec![
                        DeviceProblem {
                            name: "Contoso Gigabit Adapter".into(),
                            class: Some("Net".into()),
                            code: 22,
                        },
                        DeviceProblem {
                            name: "Unknown device".into(),
                            class: None,
                            code: 28,
                        },
                    ],
                },
                updates: UpdateStatus::default(),
                fail: false,
            })),
        }
    }

    /// Makes every read fail (for error-state tests).
    pub fn set_fail(&self, fail: bool) {
        self.inner.lock().unwrap().fail = fail;
    }

    pub fn set_devices(&self, d: DeviceOverview) {
        self.inner.lock().unwrap().devices = d;
    }

    pub fn set_updates(&self, u: UpdateStatus) {
        self.inner.lock().unwrap().updates = u;
    }

    pub fn set_volumes(&self, v: Vec<Volume>) {
        self.inner.lock().unwrap().volumes = v;
    }

    fn read<T>(&self, what: &'static str, f: impl FnOnce(&Inner) -> T) -> Result<T, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail {
            return Err(Error::new(what, "injected failure"));
        }
        Ok(f(&g))
    }
}

impl SystemRead for FakeSystem {
    fn info(&self) -> Result<SystemInfo, Error> {
        self.read("read system information", |g| g.info.clone())
    }

    fn gpus(&self) -> Result<Vec<GpuInfo>, Error> {
        self.read("read graphics adapters", |g| g.gpus.clone())
    }

    fn volumes(&self) -> Result<Vec<Volume>, Error> {
        self.read("read volumes", |g| g.volumes.clone())
    }

    fn devices(&self) -> Result<DeviceOverview, Error> {
        self.read("read devices", |g| g.devices.clone())
    }

    fn updates(&self) -> Result<UpdateStatus, Error> {
        self.read("read Windows Update status", |g| g.updates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_names_windows_eleven_even_though_the_registry_says_ten() {
        let f = FakeSystem::with_fixture();
        assert_eq!(f.info().unwrap().os.name, "Windows 11 Home");
        assert_eq!(f.volumes().unwrap().len(), 3);
        assert_eq!(f.devices().unwrap().problems.len(), 2);
    }

    #[test]
    fn failures_can_be_injected() {
        let f = FakeSystem::with_fixture();
        f.set_fail(true);
        assert!(f.info().is_err() && f.volumes().is_err() && f.devices().is_err());
    }
}
