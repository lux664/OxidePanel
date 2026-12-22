//! Power plans, the Windows 11 power mode, sleep and display timeouts, lid and
//! button actions, processor boost, battery state.
//!
//! # Who writes what
//!
//! - [`PowerRead`]: side-effect-free reads, safe to run live. Slow ones are
//!   marked (the power mode takes ~200 ms, battery health a little).
//! - [`PowerUserWrite`]: changes the active plan and a curated list of plan
//!   settings. The research found (from the power objects' security
//!   descriptors, **not yet confirmed by a real write**) that a standard user
//!   may do this through the power API, so the UI process does it. The real
//!   implementation is written but never run in development.
//! - [`PowerMachineWrite`]: hibernate on/off and Fast Startup need the
//!   elevated helper. [`SystemPower`] contains no Win32 code for them: it
//!   answers [`PowerError::NeedsHelper`] carrying the request (shaped like
//!   `op-proto`'s `SetHibernation` and `SetFastStartup`).
//! - **The power mode is read only.** Changing the slider needs an
//!   undocumented export with unverified GUIDs, so pages link to Windows
//!   Settings for it.
//! - [`PowerService`]: the object pages use; it reads the prior value, writes,
//!   and returns the [`op_core::NewChange`]. [`PowerApplier`] undoes those.
//! - [`FakePower`]: in-memory implementation of all three traits.

mod fake;
#[cfg(windows)]
mod real;
mod service;
mod setting;

pub use fake::FakePower;
#[cfg(windows)]
pub use real::SystemPower;
pub use service::{AREA_POWER, PowerApplier, PowerService};
pub use setting::{
    Choice, MAX_TIMEOUT_SECS, PowerSetting, SettingGroup, SettingKind, format_timeout,
};

use crate::Error;

/// A power plan's GUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlanId(pub u128);

impl PlanId {
    pub const BALANCED: PlanId = PlanId(0x381b4222_f694_41f0_9685_ff5bb260df2e);
    pub const HIGH_PERFORMANCE: PlanId = PlanId(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);
    pub const POWER_SAVER: PlanId = PlanId(0xa1841308_3541_4fab_bc81_f71556f20b4a);
    pub const ULTIMATE_PERFORMANCE: PlanId = PlanId(0xe9a42b02_d5df_448d_aa00_03f14749eb61);

    /// Parses `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (any case, optional braces).
    pub fn parse(s: &str) -> Option<PlanId> {
        let s = s.trim().trim_start_matches('{').trim_end_matches('}');
        let groups: Vec<&str> = s.split('-').collect();
        let lens = [8, 4, 4, 4, 12];
        if groups.len() != 5
            || groups
                .iter()
                .zip(lens)
                .any(|(g, n)| g.len() != n || !g.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return None;
        }
        u128::from_str_radix(&groups.concat(), 16).ok().map(PlanId)
    }
}

impl std::fmt::Display for PlanId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (v >> 96) as u32,
            (v >> 80) as u16,
            (v >> 64) as u16,
            (v >> 48) as u16,
            v & 0xffff_ffff_ffff
        )
    }
}

/// Which of Windows' own plans this is, if any. Custom plans (including
/// copies of Ultimate Performance, which get a new GUID) are [`PlanKind::Custom`]:
/// logic never keys on plan names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanKind {
    Balanced,
    PowerSaver,
    HighPerformance,
    UltimatePerformance,
    Custom,
}

/// A power plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerPlan {
    pub id: PlanId,
    pub name: String,
}

impl PowerPlan {
    pub fn kind(&self) -> PlanKind {
        match self.id {
            PlanId::BALANCED => PlanKind::Balanced,
            PlanId::POWER_SAVER => PlanKind::PowerSaver,
            PlanId::HIGH_PERFORMANCE => PlanKind::HighPerformance,
            PlanId::ULTIMATE_PERFORMANCE => PlanKind::UltimatePerformance,
            _ => PlanKind::Custom,
        }
    }
}

/// The Windows 11 "Power mode" slider position (an overlay on the Balanced
/// plan). **Read only**; the GUID mapping comes from public reports and is not
/// confirmed on this PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    BestPowerEfficiency,
    Balanced,
    BetterPerformance,
    BestPerformance,
    /// An overlay GUID this build does not know.
    Other,
}

impl PowerMode {
    pub fn from_overlay(guid: u128) -> PowerMode {
        match guid {
            0 => PowerMode::Balanced,
            0x961cc777_2547_4f9d_8174_7d86181b8a7a => PowerMode::BestPowerEfficiency,
            0x3af9b8d9_7c97_431d_ad78_34a8bfea439f => PowerMode::BetterPerformance,
            0xded574b5_45a0_4f42_8737_46345c09c238 => PowerMode::BestPerformance,
            _ => PowerMode::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PowerMode::BestPowerEfficiency => "Best power efficiency",
            PowerMode::Balanced => "Balanced",
            PowerMode::BetterPerformance => "Better performance",
            PowerMode::BestPerformance => "Best performance",
            PowerMode::Other => "Custom",
        }
    }
}

/// A setting's values on mains power and on battery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcDc {
    pub ac: u32,
    pub dc: u32,
}

impl AcDc {
    pub fn both(v: u32) -> AcDc {
        AcDc { ac: v, dc: v }
    }

    /// The journal text: `"ac,dc"`.
    pub fn encode(self) -> String {
        format!("{},{}", self.ac, self.dc)
    }

    pub fn decode(s: &str) -> Option<AcDc> {
        let (a, d) = s.split_once(',')?;
        Some(AcDc {
            ac: a.parse().ok()?,
            dc: d.parse().ok()?,
        })
    }
}

/// What this PC can do, from `SystemPowerCapabilities`. Rows are gated on
/// these, never on a setting's "hidden" attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerCaps {
    /// Sleep (S3 or Modern Standby) is available.
    pub sleep: bool,
    /// Hibernate is available and `hiberfil.sys` exists.
    pub hibernate: bool,
    /// Modern Standby (S0 low power idle) instead of classic sleep.
    pub modern_standby: bool,
    pub lid: bool,
    pub power_button: bool,
    pub sleep_button: bool,
    pub battery: bool,
    /// Windows supports Fast Startup on this hardware.
    pub fast_startup: bool,
}

/// Health of the battery, from its design and full-charge capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryHealth {
    pub design_mwh: u32,
    pub full_mwh: u32,
}

impl BatteryHealth {
    /// Full-charge capacity as a percent of design capacity; `None` when the
    /// design capacity is zero or unknown.
    pub fn percent(self) -> Option<u32> {
        (self.design_mwh > 0)
            .then(|| (self.full_mwh as u64 * 100 / self.design_mwh as u64).min(100) as u32)
    }
}

/// The battery now. Absent (`None` from [`PowerRead::battery`]) on a desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryStatus {
    /// 0..=100, `None` if Windows does not know.
    pub percent: Option<u8>,
    pub on_ac: bool,
    pub charging: bool,
    /// Minutes of battery left while discharging.
    pub minutes_left: Option<u32>,
    /// Battery saver is on.
    pub saver_on: bool,
    pub health: Option<BatteryHealth>,
}

/// The requests the helper would get for machine-wide power changes.
/// **Local shim:** these mirror `op-proto`'s `SetHibernation` and
/// `SetFastStartup`, which the main session owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerHelperRequest {
    SetHibernation {
        enabled: bool,
        expected_current: bool,
    },
    SetFastStartup {
        enabled: bool,
        expected_current: bool,
    },
}

/// Why a power call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PowerError {
    /// The change needs the elevated helper (not connected).
    NeedsHelper(Box<PowerHelperRequest>),
    /// Windows refused (a standard user may not change this).
    AccessDenied(String),
    NotFound(String),
    /// Rejected before anything was written.
    Invalid(String),
    /// The current value is not what the change expected.
    Conflict(String),
    Os(Error),
}

impl PowerError {
    /// Show the "needs administrator" state rather than an error.
    pub fn needs_admin(&self) -> bool {
        matches!(
            self,
            PowerError::NeedsHelper(_) | PowerError::AccessDenied(_)
        )
    }
}

impl std::fmt::Display for PowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PowerError::NeedsHelper(_) => f.write_str("This change needs administrator rights."),
            PowerError::AccessDenied(m) => write!(f, "Windows denied the change: {m}"),
            PowerError::NotFound(m) | PowerError::Invalid(m) | PowerError::Conflict(m) => {
                f.write_str(m)
            }
            PowerError::Os(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PowerError {}

impl From<Error> for PowerError {
    fn from(e: Error) -> PowerError {
        PowerError::Os(e)
    }
}

/// Side-effect-free reads. Blocking: call off the UI thread.
pub trait PowerRead: Send + Sync {
    fn plans(&self) -> Result<Vec<PowerPlan>, Error>;
    fn active_plan(&self) -> Result<PlanId, Error>;
    /// The power mode slider. **Slow (~200 ms)**: load it after the rest.
    fn mode(&self) -> Result<PowerMode, Error>;
    fn capabilities(&self) -> Result<PowerCaps, Error>;
    /// A setting's values on `plan`; `None` if this PC does not have it.
    fn setting(&self, plan: PlanId, setting: PowerSetting) -> Result<Option<AcDc>, Error>;
    /// The battery; `None` on a PC without one.
    fn battery(&self) -> Result<Option<BatteryStatus>, Error>;
    /// Fast Startup on or off; `None` if the PC does not support it.
    fn fast_startup(&self) -> Result<Option<bool>, Error>;

    /// Every curated setting on `plan` that exists on this PC.
    fn settings(&self, plan: PlanId) -> Result<Vec<(PowerSetting, AcDc)>, Error> {
        let mut out = Vec::new();
        for s in PowerSetting::ALL {
            if let Some(v) = self.setting(plan, s)? {
                out.push((s, v));
            }
        }
        Ok(out)
    }
}

/// Writes the UI process may make. Blocking.
pub trait PowerUserWrite: Send + Sync {
    /// Makes `plan` the active plan.
    fn set_active_plan(&self, plan: PlanId) -> Result<(), PowerError>;

    /// Writes both values of a setting on `plan`, then re-applies the plan if
    /// it is the active one (Windows requires that for the change to take
    /// effect).
    fn write_setting(
        &self,
        plan: PlanId,
        setting: PowerSetting,
        value: AcDc,
    ) -> Result<(), PowerError>;
}

/// Machine-wide writes: the helper's job.
pub trait PowerMachineWrite: Send + Sync {
    fn set_hibernate(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError>;
    fn set_fast_startup(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_ids_parse_and_print() {
        let s = "381b4222-f694-41f0-9685-ff5bb260df2e";
        let id = PlanId::parse(s).unwrap();
        assert_eq!(id, PlanId::BALANCED);
        assert_eq!(id.to_string(), s);
        assert_eq!(
            PlanId::parse(&format!("{{{}}}", s.to_uppercase())),
            Some(id)
        );
        // Leading zeros survive the round trip.
        let z = PlanId(0x0012ee47_9041_4b5d_9b77_535fba8b1442);
        assert_eq!(z.to_string(), "0012ee47-9041-4b5d-9b77-535fba8b1442");
        assert_eq!(PlanId::parse(&z.to_string()), Some(z));
        for bad in [
            "",
            "x",
            "381b4222-f694-41f0-9685-ff5bb260df2",
            "381b4222-f694-41f0-9685-ff5bb260df2ez",
            "381b4222f69441f09685ff5bb260df2e",
        ] {
            assert_eq!(PlanId::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn plan_kinds_come_from_ids_not_names() {
        let p = |id, name: &str| PowerPlan {
            id,
            name: name.into(),
        };
        assert_eq!(p(PlanId::BALANCED, "Anything").kind(), PlanKind::Balanced);
        assert_eq!(p(PlanId(7), "Balanced").kind(), PlanKind::Custom);
        assert_eq!(
            p(PlanId::ULTIMATE_PERFORMANCE, "x").kind(),
            PlanKind::UltimatePerformance
        );
    }

    #[test]
    fn power_mode_mapping() {
        assert_eq!(PowerMode::from_overlay(0), PowerMode::Balanced);
        assert_eq!(
            PowerMode::from_overlay(0x961cc777_2547_4f9d_8174_7d86181b8a7a),
            PowerMode::BestPowerEfficiency
        );
        assert_eq!(PowerMode::from_overlay(5), PowerMode::Other);
        assert_eq!(PowerMode::BestPerformance.label(), "Best performance");
    }

    #[test]
    fn ac_dc_encoding() {
        let v = AcDc { ac: 300, dc: 0 };
        assert_eq!(v.encode(), "300,0");
        assert_eq!(AcDc::decode("300,0"), Some(v));
        assert_eq!(AcDc::decode("300"), None);
        assert_eq!(AcDc::decode("a,b"), None);
        assert_eq!(AcDc::both(5), AcDc { ac: 5, dc: 5 });
    }

    #[test]
    fn battery_health_guards_zero_design_capacity() {
        assert_eq!(
            BatteryHealth {
                design_mwh: 50_000,
                full_mwh: 41_000
            }
            .percent(),
            Some(82)
        );
        assert_eq!(
            BatteryHealth {
                design_mwh: 0,
                full_mwh: 41_000
            }
            .percent(),
            None
        );
        assert_eq!(
            BatteryHealth {
                design_mwh: 100,
                full_mwh: 120
            }
            .percent(),
            Some(100)
        );
    }
}
