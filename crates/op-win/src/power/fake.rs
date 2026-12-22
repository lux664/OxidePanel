//! An in-memory power configuration for tests and the gallery. Synthetic.

use super::{
    AcDc, BatteryHealth, BatteryStatus, PlanId, PowerCaps, PowerError, PowerHelperRequest,
    PowerMachineWrite, PowerMode, PowerPlan, PowerRead, PowerSetting, PowerUserWrite,
};
use crate::Error;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct Inner {
    plans: Vec<PowerPlan>,
    active: PlanId,
    mode: PowerMode,
    caps: PowerCaps,
    settings: HashMap<(PlanId, PowerSetting), AcDc>,
    battery: Option<BatteryStatus>,
    fast_startup: Option<bool>,
    helper_connected: bool,
    fail_reads: bool,
    fail_writes: bool,
    /// Every write, in order, as text.
    log: Vec<String>,
}

/// A configurable fake of every power trait. Clones share state.
#[derive(Clone, Debug)]
pub struct FakePower {
    inner: Arc<Mutex<Inner>>,
}

/// The custom plan in the fixture.
pub const CUSTOM_PLAN: PlanId = PlanId(0x11111111_2222_3333_4444_555555555555);

impl FakePower {
    /// A desktop-like PC: three built-in plans plus a custom one, Balanced
    /// active, no battery, no lid.
    pub fn with_fixture() -> FakePower {
        let plans = vec![
            PowerPlan {
                id: PlanId::BALANCED,
                name: "Balanced".into(),
            },
            PowerPlan {
                id: PlanId::HIGH_PERFORMANCE,
                name: "High performance".into(),
            },
            PowerPlan {
                id: PlanId::POWER_SAVER,
                name: "Power saver".into(),
            },
            PowerPlan {
                id: CUSTOM_PLAN,
                name: "Contoso gaming".into(),
            },
        ];
        let mut settings = HashMap::new();
        for p in &plans {
            for (s, v) in [
                (PowerSetting::DisplayOff, AcDc { ac: 300, dc: 600 }),
                (PowerSetting::DisplayDim, AcDc { ac: 240, dc: 120 }),
                (PowerSetting::Sleep, AcDc { ac: 0, dc: 900 }),
                (PowerSetting::Hibernate, AcDc { ac: 0, dc: 0 }),
                (PowerSetting::PowerButton, AcDc { ac: 3, dc: 3 }),
                (PowerSetting::SleepButton, AcDc { ac: 2, dc: 1 }),
                (PowerSetting::LidClose, AcDc { ac: 1, dc: 1 }),
                (PowerSetting::BoostMode, AcDc { ac: 2, dc: 2 }),
                (PowerSetting::MinProcessor, AcDc { ac: 100, dc: 5 }),
                (PowerSetting::MaxProcessor, AcDc { ac: 100, dc: 100 }),
                (PowerSetting::UsbSuspend, AcDc { ac: 1, dc: 1 }),
                // DiskIdle and PcieLinkState are left out: "this PC does not have it".
            ] {
                settings.insert((p.id, s), v);
            }
        }
        FakePower {
            inner: Arc::new(Mutex::new(Inner {
                plans,
                active: PlanId::BALANCED,
                mode: PowerMode::Balanced,
                caps: PowerCaps {
                    sleep: true,
                    hibernate: true,
                    modern_standby: false,
                    lid: false,
                    power_button: true,
                    sleep_button: true,
                    battery: false,
                    fast_startup: true,
                },
                settings,
                battery: None,
                fast_startup: Some(true),
                helper_connected: false,
                fail_reads: false,
                fail_writes: false,
                log: Vec::new(),
            })),
        }
    }

    /// Turns the fixture into a laptop: a lid, a discharging battery with
    /// 82 % health.
    pub fn make_laptop(&self) {
        let mut g = self.inner.lock().unwrap();
        g.caps.lid = true;
        g.caps.battery = true;
        g.battery = Some(BatteryStatus {
            percent: Some(64),
            on_ac: false,
            charging: false,
            minutes_left: Some(185),
            saver_on: false,
            health: Some(BatteryHealth {
                design_mwh: 50_000,
                full_mwh: 41_000,
            }),
        });
    }

    pub fn set_battery(&self, b: Option<BatteryStatus>) {
        let mut g = self.inner.lock().unwrap();
        g.caps.battery = b.is_some();
        g.battery = b;
    }

    pub fn set_caps(&self, c: PowerCaps) {
        self.inner.lock().unwrap().caps = c;
    }

    pub fn set_mode(&self, m: PowerMode) {
        self.inner.lock().unwrap().mode = m;
    }

    /// Pretends the elevated helper is (not) connected: machine writes then
    /// work (or answer `NeedsHelper`).
    pub fn set_helper_connected(&self, connected: bool) {
        self.inner.lock().unwrap().helper_connected = connected;
    }

    pub fn set_fail_reads(&self, fail: bool) {
        self.inner.lock().unwrap().fail_reads = fail;
    }

    pub fn set_fail_writes(&self, fail: bool) {
        self.inner.lock().unwrap().fail_writes = fail;
    }

    /// Removes a plan (for "the plan no longer exists" tests).
    pub fn remove_plan(&self, id: PlanId) {
        let mut g = self.inner.lock().unwrap();
        g.plans.retain(|p| p.id != id);
    }

    pub fn active(&self) -> PlanId {
        self.inner.lock().unwrap().active
    }

    pub fn value(&self, plan: PlanId, s: PowerSetting) -> Option<AcDc> {
        self.inner.lock().unwrap().settings.get(&(plan, s)).copied()
    }

    pub fn hibernate_enabled(&self) -> bool {
        self.inner.lock().unwrap().caps.hibernate
    }

    /// Every write so far.
    pub fn log(&self) -> Vec<String> {
        self.inner.lock().unwrap().log.clone()
    }

    fn read<T>(&self, f: impl FnOnce(&Inner) -> T) -> Result<T, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail_reads {
            return Err(Error::new("read power settings", "injected failure"));
        }
        Ok(f(&g))
    }
}

impl PowerRead for FakePower {
    fn plans(&self) -> Result<Vec<PowerPlan>, Error> {
        self.read(|g| g.plans.clone())
    }

    fn active_plan(&self) -> Result<PlanId, Error> {
        self.read(|g| g.active)
    }

    fn mode(&self) -> Result<PowerMode, Error> {
        self.read(|g| g.mode)
    }

    fn capabilities(&self) -> Result<PowerCaps, Error> {
        self.read(|g| g.caps)
    }

    fn setting(&self, plan: PlanId, setting: PowerSetting) -> Result<Option<AcDc>, Error> {
        self.read(|g| g.settings.get(&(plan, setting)).copied())
    }

    fn battery(&self) -> Result<Option<BatteryStatus>, Error> {
        self.read(|g| g.battery)
    }

    fn fast_startup(&self) -> Result<Option<bool>, Error> {
        self.read(|g| g.fast_startup)
    }
}

impl PowerUserWrite for FakePower {
    fn set_active_plan(&self, plan: PlanId) -> Result<(), PowerError> {
        let mut g = self.inner.lock().unwrap();
        if g.fail_writes {
            return Err(PowerError::AccessDenied("injected failure".into()));
        }
        if !g.plans.iter().any(|p| p.id == plan) {
            return Err(PowerError::NotFound(
                "that power plan no longer exists".into(),
            ));
        }
        g.log.push(format!("activate {plan}"));
        g.active = plan;
        Ok(())
    }

    fn write_setting(
        &self,
        plan: PlanId,
        setting: PowerSetting,
        value: AcDc,
    ) -> Result<(), PowerError> {
        let mut g = self.inner.lock().unwrap();
        if g.fail_writes {
            return Err(PowerError::AccessDenied("injected failure".into()));
        }
        if !g.settings.contains_key(&(plan, setting)) {
            return Err(PowerError::NotFound(format!(
                "{} is not available here",
                setting.title()
            )));
        }
        g.log
            .push(format!("write {plan} {} {}", setting.id(), value.encode()));
        g.settings.insert((plan, setting), value);
        Ok(())
    }
}

impl PowerMachineWrite for FakePower {
    fn set_hibernate(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError> {
        let mut g = self.inner.lock().unwrap();
        if !g.helper_connected {
            return Err(PowerError::NeedsHelper(Box::new(
                PowerHelperRequest::SetHibernation {
                    enabled,
                    expected_current,
                },
            )));
        }
        if g.caps.hibernate != expected_current {
            return Err(PowerError::Conflict("hibernate changed since".into()));
        }
        g.log.push(format!("hibernate {enabled}"));
        g.caps.hibernate = enabled;
        Ok(())
    }

    fn set_fast_startup(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError> {
        let mut g = self.inner.lock().unwrap();
        if !g.helper_connected {
            return Err(PowerError::NeedsHelper(Box::new(
                PowerHelperRequest::SetFastStartup {
                    enabled,
                    expected_current,
                },
            )));
        }
        if g.fast_startup != Some(expected_current) {
            return Err(PowerError::Conflict("fast startup changed since".into()));
        }
        g.log.push(format!("fast-startup {enabled}"));
        g.fast_startup = Some(enabled);
        Ok(())
    }
}
