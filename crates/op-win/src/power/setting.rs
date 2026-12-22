//! The curated power settings: their GUIDs, what values they take and how
//! those values read. Only these settings are ever written. Everything else
//! in a plan (hundreds of hidden settings) is left alone.

/// One value a setting can take, with its label.
pub type Choice = (u32, &'static str);

/// A group of related rows on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingGroup {
    /// Screen, sleep and hibernate timeouts.
    Timeouts,
    /// What the buttons and the lid do.
    Buttons,
    /// Processor performance.
    Processor,
    /// Device power saving.
    Devices,
}

impl SettingGroup {
    pub const ALL: [SettingGroup; 4] = [
        SettingGroup::Timeouts,
        SettingGroup::Buttons,
        SettingGroup::Processor,
        SettingGroup::Devices,
    ];

    pub fn title(self) -> &'static str {
        match self {
            SettingGroup::Timeouts => "Screen and sleep",
            SettingGroup::Buttons => "Buttons and lid",
            SettingGroup::Processor => "Processor",
            SettingGroup::Devices => "Devices",
        }
    }
}

/// What a setting's number means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    /// Seconds; 0 means never.
    Timeout,
    /// One of a fixed list.
    Choice(&'static [Choice]),
    /// 0 to 100 percent.
    Percent,
}

/// A setting OxidePanel can change, identified in the journal by [`PowerSetting::id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PowerSetting {
    DisplayOff,
    DisplayDim,
    Sleep,
    Hibernate,
    DiskIdle,
    PowerButton,
    SleepButton,
    LidClose,
    BoostMode,
    MinProcessor,
    MaxProcessor,
    UsbSuspend,
    PcieLinkState,
}

const BUTTON_ACTIONS: &[Choice] = &[
    (0, "Do nothing"),
    (1, "Sleep"),
    (2, "Hibernate"),
    (3, "Shut down"),
    (4, "Turn off the display"),
];
const LID_ACTIONS: &[Choice] = &[
    (0, "Do nothing"),
    (1, "Sleep"),
    (2, "Hibernate"),
    (3, "Shut down"),
];
const BOOST: &[Choice] = &[
    (0, "Disabled"),
    (1, "Enabled"),
    (2, "Aggressive"),
    (3, "Efficient enabled"),
    (4, "Efficient aggressive"),
    (5, "Aggressive at guaranteed"),
    (6, "Efficient aggressive at guaranteed"),
];
const ON_OFF: &[Choice] = &[(0, "Disabled"), (1, "Enabled")];
const PCIE: &[Choice] = &[
    (0, "Off"),
    (1, "Moderate power savings"),
    (2, "Maximum power savings"),
];

/// The timeouts Windows offers, in seconds (0 = never goes last).
const TIMEOUT_PRESETS: &[u32] = &[
    60, 120, 180, 300, 600, 900, 1_200, 1_500, 1_800, 2_700, 3_600, 7_200, 10_800, 14_400, 18_000,
];

/// The longest timeout accepted: a day.
pub const MAX_TIMEOUT_SECS: u32 = 86_400;

impl PowerSetting {
    pub const ALL: [PowerSetting; 13] = [
        PowerSetting::DisplayOff,
        PowerSetting::DisplayDim,
        PowerSetting::Sleep,
        PowerSetting::Hibernate,
        PowerSetting::DiskIdle,
        PowerSetting::PowerButton,
        PowerSetting::SleepButton,
        PowerSetting::LidClose,
        PowerSetting::BoostMode,
        PowerSetting::MinProcessor,
        PowerSetting::MaxProcessor,
        PowerSetting::UsbSuspend,
        PowerSetting::PcieLinkState,
    ];

    /// A stable id for journal keys and anchors.
    pub fn id(self) -> &'static str {
        match self {
            PowerSetting::DisplayOff => "display-off",
            PowerSetting::DisplayDim => "display-dim",
            PowerSetting::Sleep => "sleep",
            PowerSetting::Hibernate => "hibernate-after",
            PowerSetting::DiskIdle => "disk-idle",
            PowerSetting::PowerButton => "power-button",
            PowerSetting::SleepButton => "sleep-button",
            PowerSetting::LidClose => "lid-close",
            PowerSetting::BoostMode => "boost-mode",
            PowerSetting::MinProcessor => "min-processor",
            PowerSetting::MaxProcessor => "max-processor",
            PowerSetting::UsbSuspend => "usb-suspend",
            PowerSetting::PcieLinkState => "pcie-link-state",
        }
    }

    pub fn from_id(id: &str) -> Option<PowerSetting> {
        PowerSetting::ALL.into_iter().find(|s| s.id() == id)
    }

    /// The subgroup GUID, as a number (see `PlanId` for the text form).
    pub fn subgroup(self) -> u128 {
        match self {
            PowerSetting::DisplayOff | PowerSetting::DisplayDim => {
                0x7516b95f_f776_4464_8c53_06167f40cc99
            }
            PowerSetting::Sleep | PowerSetting::Hibernate => 0x238c9fa8_0aad_41ed_83f4_97be242c8f20,
            PowerSetting::DiskIdle => 0x0012ee47_9041_4b5d_9b77_535fba8b1442,
            PowerSetting::PowerButton | PowerSetting::SleepButton | PowerSetting::LidClose => {
                0x4f971e89_eebd_4455_a8de_9e59040e7347
            }
            PowerSetting::BoostMode | PowerSetting::MinProcessor | PowerSetting::MaxProcessor => {
                0x54533251_82be_4824_96c1_47b60b740d00
            }
            PowerSetting::UsbSuspend => 0x2a737441_1930_4402_8d77_b2bebba308a3,
            PowerSetting::PcieLinkState => 0x501a4d13_42af_4429_9fd1_a8218c268e20,
        }
    }

    /// The setting GUID, as a number.
    pub fn guid(self) -> u128 {
        match self {
            PowerSetting::DisplayOff => 0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e,
            PowerSetting::DisplayDim => 0x17aaa29b_8b43_4b94_aafe_35f64daaf1ee,
            PowerSetting::Sleep => 0x29f6c1db_86da_48c5_9fdb_f2b67b1f44da,
            PowerSetting::Hibernate => 0x9d7815a6_7ee4_497e_8888_515a05f02364,
            PowerSetting::DiskIdle => 0x6738e2c4_e8a5_4a42_b16a_e040e769756e,
            PowerSetting::PowerButton => 0x7648efa3_dd9c_4e3e_b566_50f929386280,
            PowerSetting::SleepButton => 0x96996bc0_ad50_47ec_923b_6f41874dd9eb,
            PowerSetting::LidClose => 0x5ca83367_6e45_459f_a27b_476b1d01c936,
            PowerSetting::BoostMode => 0xbe337238_0d82_4146_a960_4f3749d470c7,
            PowerSetting::MinProcessor => 0x893dee8e_2bef_41e0_89c6_b55d0929964c,
            PowerSetting::MaxProcessor => 0xbc5038f7_23e0_4960_96da_33abaf5935ec,
            PowerSetting::UsbSuspend => 0x48e6b7a6_50f5_4782_a5d4_53bb8f07e226,
            PowerSetting::PcieLinkState => 0xee12f906_d277_404b_b6da_e5fa1a576df5,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            PowerSetting::DisplayOff => "Turn off the display after",
            PowerSetting::DisplayDim => "Dim the display after",
            PowerSetting::Sleep => "Put the computer to sleep after",
            PowerSetting::Hibernate => "Hibernate after",
            PowerSetting::DiskIdle => "Turn off the hard disk after",
            PowerSetting::PowerButton => "Power button does",
            PowerSetting::SleepButton => "Sleep button does",
            PowerSetting::LidClose => "Closing the lid does",
            PowerSetting::BoostMode => "Processor boost mode",
            PowerSetting::MinProcessor => "Minimum processor speed",
            PowerSetting::MaxProcessor => "Maximum processor speed",
            PowerSetting::UsbSuspend => "USB selective suspend",
            PowerSetting::PcieLinkState => "PCI Express link power saving",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            PowerSetting::DisplayOff => "How long the screen stays on without activity",
            PowerSetting::DisplayDim => "How long before the screen dims",
            PowerSetting::Sleep => "Idle time before the PC sleeps",
            PowerSetting::Hibernate => "Idle time before the PC hibernates",
            PowerSetting::DiskIdle => "Idle time before drives spin down",
            PowerSetting::PowerButton => "What pressing the power button does",
            PowerSetting::SleepButton => "What pressing the sleep button does",
            PowerSetting::LidClose => "What happens when you close the laptop lid",
            PowerSetting::BoostMode => "How eagerly the processor runs above its base speed",
            PowerSetting::MinProcessor => "The lowest speed the processor idles at",
            PowerSetting::MaxProcessor => "Cap the processor below full speed to run cooler",
            PowerSetting::UsbSuspend => "Let Windows power down idle USB devices",
            PowerSetting::PcieLinkState => "Let PCI Express devices save power when idle",
        }
    }

    /// Words people search for, beyond the title.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            PowerSetting::DisplayOff => &["screen off", "monitor", "screen timeout"],
            PowerSetting::DisplayDim => &["dim", "brightness", "screen"],
            PowerSetting::Sleep => &["standby", "idle", "sleep timer"],
            PowerSetting::Hibernate => &["hibernation", "idle"],
            PowerSetting::DiskIdle => &["hard disk", "spin down", "hdd"],
            PowerSetting::PowerButton => &["shut down", "power key"],
            PowerSetting::SleepButton => &["sleep key"],
            PowerSetting::LidClose => &["laptop", "close lid", "cover"],
            PowerSetting::BoostMode => &["turbo", "turbo boost", "cpu boost", "precision boost"],
            PowerSetting::MinProcessor => &["cpu", "throttle", "min state"],
            PowerSetting::MaxProcessor => &["cpu", "throttle", "max state", "cooler", "quieter"],
            PowerSetting::UsbSuspend => &["usb", "selective suspend"],
            PowerSetting::PcieLinkState => &["pcie", "aspm", "link state"],
        }
    }

    pub fn group(self) -> SettingGroup {
        match self {
            PowerSetting::DisplayOff
            | PowerSetting::DisplayDim
            | PowerSetting::Sleep
            | PowerSetting::Hibernate
            | PowerSetting::DiskIdle => SettingGroup::Timeouts,
            PowerSetting::PowerButton | PowerSetting::SleepButton | PowerSetting::LidClose => {
                SettingGroup::Buttons
            }
            PowerSetting::BoostMode | PowerSetting::MinProcessor | PowerSetting::MaxProcessor => {
                SettingGroup::Processor
            }
            PowerSetting::UsbSuspend | PowerSetting::PcieLinkState => SettingGroup::Devices,
        }
    }

    pub fn kind(self) -> SettingKind {
        match self {
            PowerSetting::DisplayOff
            | PowerSetting::DisplayDim
            | PowerSetting::Sleep
            | PowerSetting::Hibernate
            | PowerSetting::DiskIdle => SettingKind::Timeout,
            PowerSetting::PowerButton | PowerSetting::SleepButton => {
                SettingKind::Choice(BUTTON_ACTIONS)
            }
            PowerSetting::LidClose => SettingKind::Choice(LID_ACTIONS),
            PowerSetting::BoostMode => SettingKind::Choice(BOOST),
            PowerSetting::MinProcessor | PowerSetting::MaxProcessor => SettingKind::Percent,
            PowerSetting::UsbSuspend => SettingKind::Choice(ON_OFF),
            PowerSetting::PcieLinkState => SettingKind::Choice(PCIE),
        }
    }

    /// Checks a value before it is written.
    pub fn validate(self, value: u32) -> Result<(), String> {
        match self.kind() {
            SettingKind::Timeout if value <= MAX_TIMEOUT_SECS => Ok(()),
            SettingKind::Timeout => Err("A timeout can be at most 24 hours.".into()),
            SettingKind::Percent if value <= 100 => Ok(()),
            SettingKind::Percent => Err("A speed is 0 to 100 percent.".into()),
            SettingKind::Choice(list) if list.iter().any(|(v, _)| *v == value) => Ok(()),
            SettingKind::Choice(_) => Err(format!("{value} is not a choice for {}.", self.title())),
        }
    }

    /// Every option to offer, as `(value, label)`. `extra` holds values
    /// already set that are not on the usual list (so a custom timeout stays
    /// visible and selectable instead of being replaced silently).
    pub fn options(self, extra: &[u32]) -> Vec<(u32, String)> {
        let mut out: Vec<(u32, String)> = match self.kind() {
            SettingKind::Choice(list) => list.iter().map(|(v, l)| (*v, (*l).to_string())).collect(),
            SettingKind::Timeout => TIMEOUT_PRESETS
                .iter()
                .map(|&v| (v, self.label(v)))
                .collect(),
            SettingKind::Percent => (0..=20)
                .map(|i| i * 5)
                .map(|v| (v, self.label(v)))
                .collect(),
        };
        for &v in extra {
            if !out.iter().any(|(x, _)| *x == v) {
                out.push((v, self.label(v)));
            }
        }
        match self.kind() {
            SettingKind::Timeout => {
                // Never goes last, everything else ascending.
                if !out.iter().any(|(v, _)| *v == 0) {
                    out.push((0, self.label(0)));
                }
                out.sort_by_key(|(v, _)| if *v == 0 { u32::MAX } else { *v });
            }
            SettingKind::Percent => out.sort_by_key(|(v, _)| *v),
            SettingKind::Choice(_) => {}
        }
        out
    }

    /// How a value reads: "10 minutes", "Never", "Sleep", "85%".
    pub fn label(self, value: u32) -> String {
        match self.kind() {
            SettingKind::Timeout => format_timeout(value),
            SettingKind::Percent => format!("{value}%"),
            SettingKind::Choice(list) => list
                .iter()
                .find(|(v, _)| *v == value)
                .map_or_else(|| format!("Value {value}"), |(_, l)| (*l).to_string()),
        }
    }
}

/// "Never", "30 seconds", "5 minutes", "1 hour", "1 hour 30 minutes".
pub fn format_timeout(secs: u32) -> String {
    if secs == 0 {
        return "Never".into();
    }
    let unit = |n: u32, s: &str| format!("{n} {s}{}", if n == 1 { "" } else { "s" });
    let (h, m, s) = (secs / 3_600, secs % 3_600 / 60, secs % 60);
    match (h, m, s) {
        (0, 0, s) => unit(s, "second"),
        (0, m, 0) => unit(m, "minute"),
        (0, m, s) => format!("{} {}", unit(m, "minute"), unit(s, "second")),
        (h, 0, 0) => unit(h, "hour"),
        (h, m, _) => format!("{} {}", unit(h, "hour"), unit(m, "minute")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_and_guids_are_unique_and_round_trip() {
        let mut ids = HashSet::new();
        let mut guids = HashSet::new();
        for s in PowerSetting::ALL {
            assert!(ids.insert(s.id()));
            assert!(guids.insert(s.guid()));
            assert_eq!(PowerSetting::from_id(s.id()), Some(s));
        }
        assert_eq!(PowerSetting::from_id("nope"), None);
        assert_eq!(PowerSetting::ALL.len(), 13);
    }

    #[test]
    fn the_researched_guids_are_the_ones_used() {
        assert_eq!(
            PowerSetting::BoostMode.guid(),
            0xbe337238_0d82_4146_a960_4f3749d470c7
        );
        assert_eq!(
            PowerSetting::LidClose.subgroup(),
            0x4f971e89_eebd_4455_a8de_9e59040e7347
        );
        assert_eq!(
            PowerSetting::DisplayOff.guid(),
            0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e
        );
    }

    #[test]
    fn validation_follows_the_kind() {
        assert!(PowerSetting::DisplayOff.validate(0).is_ok());
        assert!(PowerSetting::DisplayOff.validate(MAX_TIMEOUT_SECS).is_ok());
        assert!(
            PowerSetting::DisplayOff
                .validate(MAX_TIMEOUT_SECS + 1)
                .is_err()
        );
        assert!(PowerSetting::LidClose.validate(3).is_ok());
        assert!(
            PowerSetting::LidClose.validate(4).is_err(),
            "the lid list stops at shut down"
        );
        assert!(PowerSetting::PowerButton.validate(4).is_ok());
        assert!(PowerSetting::BoostMode.validate(6).is_ok());
        assert!(PowerSetting::BoostMode.validate(7).is_err());
        assert!(PowerSetting::MaxProcessor.validate(100).is_ok());
        assert!(PowerSetting::MaxProcessor.validate(101).is_err());
    }

    #[test]
    fn timeout_options_keep_a_custom_value_and_put_never_last() {
        let o = PowerSetting::Sleep.options(&[]);
        assert_eq!(o.first().unwrap().0, 60);
        assert_eq!(o.last().unwrap(), &(0, "Never".to_string()));
        let o = PowerSetting::Sleep.options(&[400, 300]);
        let values: Vec<u32> = o.iter().map(|(v, _)| *v).collect();
        assert!(values.contains(&400));
        assert_eq!(
            values.iter().filter(|v| **v == 300).count(),
            1,
            "no duplicates"
        );
        let mut sorted = values[..values.len() - 1].to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, values[..values.len() - 1]);
    }

    #[test]
    fn labels() {
        assert_eq!(format_timeout(0), "Never");
        assert_eq!(format_timeout(30), "30 seconds");
        assert_eq!(format_timeout(60), "1 minute");
        assert_eq!(format_timeout(300), "5 minutes");
        assert_eq!(format_timeout(3_600), "1 hour");
        assert_eq!(format_timeout(5_400), "1 hour 30 minutes");
        assert_eq!(format_timeout(90), "1 minute 30 seconds");
        assert_eq!(PowerSetting::LidClose.label(1), "Sleep");
        assert_eq!(PowerSetting::LidClose.label(9), "Value 9");
        assert_eq!(PowerSetting::MaxProcessor.label(85), "85%");
        let p = PowerSetting::MinProcessor.options(&[7]);
        assert_eq!(p.len(), 22);
        assert!(p.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn every_setting_has_options_that_validate() {
        for s in PowerSetting::ALL {
            for (v, _) in s.options(&[]) {
                assert!(s.validate(v).is_ok(), "{s:?} {v}");
            }
            assert!(!s.title().is_empty() && !s.description().is_empty());
        }
    }
}
