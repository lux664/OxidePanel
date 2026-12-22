//! System information: the facts people look up (computer name, Windows
//! edition and build, processor, memory, uptime, graphics), volumes and free
//! space, devices with problems and a Windows Update status strip.
//!
//! Everything here is **read only**. Renaming the PC, restore points and
//! device changes stay links to Windows (they need administrator and are not
//! reversible from here); Windows Update is read from the registry only, never
//! through the update agent (which would start `wuauserv`).
//!
//! [`SystemRead`] is the one trait; [`SystemInfoSource`] (real) reads the
//! live PC and [`FakeSystem`] serves synthetic data. Methods are split by
//! cost so the page can paint the cheap facts first: [`SystemRead::info`]
//! and [`SystemRead::volumes`] take a few milliseconds, [`SystemRead::gpus`]
//! tens, [`SystemRead::devices`] about 30 ms plus names of problem devices.

mod fake;
#[cfg(windows)]
mod real;
#[cfg(windows)]
pub(crate) mod reg;

pub use fake::FakeSystem;
#[cfg(windows)]
pub use real::SystemInfoSource;

use crate::Error;

// --- types ---------------------------------------------------------------

/// The installed Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsInfo {
    /// "Windows 11 Home": derived from the build number, because the
    /// registry's `ProductName` still says "Windows 10" on Windows 11.
    pub name: String,
    /// "25H2", if Windows reports one.
    pub display_version: Option<String>,
    /// "26100.4061": build and revision.
    pub build: String,
    /// Seconds since 1970 when Windows was installed.
    pub installed_unix: Option<u64>,
}

/// The processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuInfo {
    pub name: String,
    /// Nominal base speed from the registry, not the live clock.
    pub base_mhz: Option<u32>,
    pub cores: u32,
    pub logical: u32,
    /// Two or more core types (performance and efficiency).
    pub hybrid: bool,
}

/// Memory in bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryInfo {
    /// What is physically installed (SMBIOS), if Windows reports it.
    pub installed: Option<u64>,
    /// What Windows can use.
    pub usable: u64,
    /// Percent in use right now.
    pub used_percent: u32,
}

/// The cheap facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemInfo {
    pub computer_name: String,
    pub os: OsInfo,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    /// Seconds since the last full boot (with Fast Startup, "Shut down" does
    /// not reset this).
    pub uptime_secs: u64,
}

/// A graphics adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    /// "NVIDIA", "AMD", "Intel" or the hex vendor id.
    pub vendor: String,
    /// Dedicated video memory in bytes (small for integrated graphics).
    pub dedicated: u64,
}

/// What kind of drive a volume is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    Fixed,
    Removable,
    Optical,
    Network,
    Other,
}

/// A volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// Drive letters or mount folders, e.g. `C:\`. Empty for system
    /// partitions that have no letter.
    pub mounts: Vec<String>,
    pub label: String,
    /// "NTFS", "FAT32", ... Empty if unknown.
    pub file_system: String,
    pub kind: VolumeKind,
    pub total: u64,
    /// Free space available to this user (quota-aware).
    pub free: u64,
    /// A removable or optical drive with nothing in it.
    pub no_media: bool,
}

impl Volume {
    /// "C:" or the label of a letterless partition.
    pub fn display_name(&self) -> String {
        let letter = self.mounts.first().map(|m| m.trim_end_matches('\\'));
        match (letter, self.label.is_empty()) {
            (Some(l), true) => l.to_string(),
            (Some(l), false) => format!("{} ({l})", self.label),
            (None, true) => "System partition".into(),
            (None, false) => self.label.clone(),
        }
    }

    /// Used bytes.
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    /// Percent used, 0..=100 (0 when the size is unknown).
    pub fn used_percent(&self) -> u32 {
        percent(self.used(), self.total)
    }

    /// True for the partitions Windows hides from the user.
    pub fn is_hidden_partition(&self) -> bool {
        self.mounts.is_empty()
    }
}

/// A device that is not working properly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceProblem {
    pub name: String,
    /// Device class ("Net", "Display", ...), if the device has one.
    pub class: Option<String>,
    /// Windows' problem code (`CM_PROB_*`): 22 disabled, 28 no driver, ...
    pub code: u32,
}

impl DeviceProblem {
    /// What the code means, in one short line.
    pub fn explain(&self) -> &'static str {
        problem_text(self.code)
    }

    /// A disabled device is fixed by enabling it, no driver needed.
    pub fn is_disabled(&self) -> bool {
        self.code == 22
    }
}

/// How many devices are present and which ones have problems.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceOverview {
    pub present: usize,
    pub problems: Vec<DeviceProblem>,
}

/// A read-only summary of Windows Update, from the registry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateStatus {
    /// Feature or quality updates are paused.
    pub paused: bool,
    /// A restart is needed to finish updating.
    pub reboot_pending: bool,
    /// Group policy manages updates (the Settings page may be locked).
    pub managed_by_policy: bool,
}

/// Reads of the facts.
pub trait SystemRead: Send + Sync {
    fn info(&self) -> Result<SystemInfo, Error>;
    /// Slower (30–55 ms the first time).
    fn gpus(&self) -> Result<Vec<GpuInfo>, Error>;
    /// Every volume, letterless partitions included.
    fn volumes(&self) -> Result<Vec<Volume>, Error>;
    fn devices(&self) -> Result<DeviceOverview, Error>;
    fn updates(&self) -> Result<UpdateStatus, Error>;
}

// --- pure helpers ----------------------------------------------------------

/// `part / whole` as a whole percent, clamped to 0..=100.
pub fn percent(part: u64, whole: u64) -> u32 {
    if whole == 0 {
        return 0;
    }
    ((part as u128 * 100 / whole as u128).min(100)) as u32
}

/// "1.8 TB", "31.8 GB", "512 MB": binary units with the labels Windows uses.
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    let (v, unit) = if b >= KB * KB * KB * KB {
        (b / (KB * KB * KB * KB), "TB")
    } else if b >= KB * KB * KB {
        (b / (KB * KB * KB), "GB")
    } else if b >= KB * KB {
        (b / (KB * KB), "MB")
    } else if b >= KB {
        (b / KB, "KB")
    } else {
        return format!("{bytes} bytes");
    };
    if v >= 100.0 {
        format!("{v:.0} {unit}")
    } else {
        format!("{v:.1} {unit}")
    }
}

/// "3 days 4 hours", "5 hours 12 minutes", "42 minutes".
pub fn format_uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    let unit = |n: u64, s: &str| format!("{n} {s}{}", if n == 1 { "" } else { "s" });
    match (d, h, m) {
        (0, 0, m) => unit(m, "minute"),
        (0, h, m) => format!("{} {}", unit(h, "hour"), unit(m, "minute")),
        (d, h, _) => format!("{} {}", unit(d, "day"), unit(h, "hour")),
    }
}

/// A calendar date `YYYY-MM-DD` (UTC) for a Unix time.
pub fn format_date(unix: u64) -> String {
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// The marketing name of this Windows, from the build number and edition.
///
/// `ProductName` in the registry still reads "Windows 10 ..." on Windows 11,
/// so the family comes from the build (22000 and up is Windows 11) and the
/// edition from `EditionID`, falling back to `product_name` with its
/// "Windows 10" corrected.
pub fn windows_name(build: u32, edition_id: &str, product_name: &str) -> String {
    let family = if build >= 22_000 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    let edition = match edition_id {
        "Core" => "Home",
        "CoreN" => "Home N",
        "CoreSingleLanguage" => "Home Single Language",
        "CoreCountrySpecific" => "Home China",
        "Professional" => "Pro",
        "ProfessionalN" => "Pro N",
        "ProfessionalWorkstation" => "Pro for Workstations",
        "ProfessionalEducation" => "Pro Education",
        "Education" => "Education",
        "Enterprise" => "Enterprise",
        "EnterpriseN" => "Enterprise N",
        "EnterpriseS" | "IoTEnterpriseS" => "Enterprise LTSC",
        "IoTEnterprise" => "IoT Enterprise",
        "ServerStandard" | "ServerDatacenter" | "ServerStandardCore" | "ServerDatacenterCore" => {
            return product_name.to_string();
        }
        _ => {
            // Unknown edition: reuse the registry text, fixing the family.
            let rest = product_name
                .strip_prefix("Windows 10")
                .or_else(|| product_name.strip_prefix("Windows 11"))
                .unwrap_or("")
                .trim();
            return if rest.is_empty() {
                family.to_string()
            } else {
                format!("{family} {rest}")
            };
        }
    };
    format!("{family} {edition}")
}

/// Names a PCI-style vendor id.
pub fn vendor_name(id: u32) -> String {
    match id {
        0x10DE => "NVIDIA".into(),
        0x1002 | 0x1022 => "AMD".into(),
        0x8086 => "Intel".into(),
        0x1414 => "Microsoft".into(),
        0x5143 => "Qualcomm".into(),
        other => format!("0x{other:04X}"),
    }
}

/// What a Device Manager problem code means.
pub fn problem_text(code: u32) -> &'static str {
    match code {
        1 => "Not configured correctly",
        3 => "Driver may be corrupted, or the system is low on memory",
        10 => "The device cannot start",
        12 => "Not enough free resources to use the device",
        14 => "Restart the PC to finish setting it up",
        18 => "Reinstall the drivers",
        19 => "Registry information is incomplete or damaged",
        21 => "Windows is removing the device",
        22 => "Disabled",
        24 => "Not present, not working, or its drivers are missing",
        28 => "No driver is installed",
        29 => "Disabled by the firmware",
        31 => "Windows cannot load the driver",
        32 => "The driver is disabled",
        33 => "Windows cannot determine which resources are needed",
        35 => "The firmware does not give enough information",
        37 => "The driver returned a failure when starting",
        38 => "Windows cannot load the driver (a previous copy is in memory)",
        39 => "The driver is missing or corrupt",
        40 => "Windows cannot access the device's registry information",
        41 => "Windows loaded the driver, but cannot find the device",
        42 => "A duplicate device is already running",
        43 => "The device stopped itself after reporting problems",
        44 => "An application or service shut the device down",
        45 => "The device is not connected",
        47 => "Prepared for safe removal",
        48 => "The driver is blocked from starting",
        49 => "The registry is too large",
        52 => "The driver is not digitally signed",
        53 => "Reserved for the Windows debugger",
        54 => "The device is resetting (ACPI)",
        _ => "Windows reports a problem with this device",
    }
}

/// Splits a Windows multi-string (`a\0b\0\0`) into its parts.
pub fn parse_multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// Core counts read from a `GetLogicalProcessorInformationEx(RelationAll)`
/// buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessorLayout {
    pub cores: u32,
    pub logical: u32,
    /// How many different `EfficiencyClass` values the cores have.
    pub efficiency_classes: usize,
}

/// Parses the variable-length records of a processor information buffer.
/// Records are `{ Relationship: u32, Size: u32, ... }`; relationship 0 is a
/// processor core whose `PROCESSOR_RELATIONSHIP` has `EfficiencyClass` at byte
/// 9 and `GROUP_AFFINITY` entries (8-byte mask, 16 bytes each) from byte 32.
pub fn parse_processor_layout(buf: &[u8]) -> ProcessorLayout {
    let mut out = ProcessorLayout::default();
    let mut classes = std::collections::BTreeSet::new();
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let rel = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
        let size =
            u32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) as usize;
        if size < 8 || off + size > buf.len() {
            break;
        }
        if rel == 0 && size >= 32 + 16 {
            out.cores += 1;
            classes.insert(buf[off + 9]);
            let groups = u16::from_le_bytes([buf[off + 30], buf[off + 31]]) as usize;
            for g in 0..groups {
                let at = off + 32 + g * 16;
                if at + 8 > off + size {
                    break;
                }
                let mut m = [0u8; 8];
                m.copy_from_slice(&buf[at..at + 8]);
                out.logical += u64::from_le_bytes(m).count_ones();
            }
        }
        off += size;
    }
    out.efficiency_classes = classes.len();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_eleven_is_named_from_the_build_not_the_registry() {
        assert_eq!(
            windows_name(26_300, "Core", "Windows 10 Home"),
            "Windows 11 Home"
        );
        assert_eq!(
            windows_name(22_000, "Professional", "Windows 10 Pro"),
            "Windows 11 Pro"
        );
        assert_eq!(
            windows_name(19_045, "Professional", "Windows 10 Pro"),
            "Windows 10 Pro"
        );
        assert_eq!(
            windows_name(26_100, "Enterprise", "x"),
            "Windows 11 Enterprise"
        );
        // Unknown edition: reuse the text with the family fixed.
        assert_eq!(
            windows_name(26_100, "Mystery", "Windows 10 Mystery Edition"),
            "Windows 11 Mystery Edition"
        );
        assert_eq!(windows_name(26_100, "Mystery", ""), "Windows 11");
        assert_eq!(
            windows_name(20_348, "ServerStandard", "Windows Server 2022 Standard"),
            "Windows Server 2022 Standard"
        );
    }

    #[test]
    fn byte_formatting() {
        assert_eq!(format_bytes(0), "0 bytes");
        assert_eq!(format_bytes(1023), "1023 bytes");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(32 << 30), "32.0 GB");
        assert_eq!(format_bytes(128 << 30), "128 GB");
        assert_eq!(format_bytes(2u64 << 40), "2.0 TB");
        assert_eq!(format_bytes(300 << 20), "300 MB");
    }

    #[test]
    fn uptime_formatting() {
        assert_eq!(format_uptime(59), "0 minutes");
        assert_eq!(format_uptime(60), "1 minute");
        assert_eq!(format_uptime(3 * 3_600 + 5 * 60), "3 hours 5 minutes");
        assert_eq!(format_uptime(86_400 + 3_600), "1 day 1 hour");
        assert_eq!(format_uptime(5 * 86_400 + 7 * 3_600 + 20), "5 days 7 hours");
    }

    #[test]
    fn dates() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(1_700_000_000), "2023-11-14");
        assert_eq!(format_date(1_709_164_800), "2024-02-29");
    }

    #[test]
    fn percent_is_clamped_and_safe() {
        assert_eq!(percent(1, 0), 0);
        assert_eq!(percent(50, 200), 25);
        assert_eq!(percent(300, 200), 100);
        assert_eq!(percent(u64::MAX, u64::MAX), 100);
    }

    #[test]
    fn volume_naming_and_usage() {
        let mut v = Volume {
            mounts: vec!["C:\\".into()],
            label: String::new(),
            file_system: "NTFS".into(),
            kind: VolumeKind::Fixed,
            total: 1000,
            free: 250,
            no_media: false,
        };
        assert_eq!(v.display_name(), "C:");
        assert_eq!(v.used(), 750);
        assert_eq!(v.used_percent(), 75);
        v.label = "Data".into();
        assert_eq!(v.display_name(), "Data (C:)");
        v.mounts.clear();
        assert!(v.is_hidden_partition());
        assert_eq!(v.display_name(), "Data");
        v.label.clear();
        assert_eq!(v.display_name(), "System partition");
        v.free = 2000;
        assert_eq!(v.used(), 0);
    }

    #[test]
    fn vendor_and_problem_names() {
        assert_eq!(vendor_name(0x10DE), "NVIDIA");
        assert_eq!(vendor_name(0x1234), "0x1234");
        assert_eq!(problem_text(22), "Disabled");
        assert_eq!(problem_text(28), "No driver is installed");
        assert!(problem_text(9999).contains("problem"));
        let d = DeviceProblem {
            name: "Contoso NIC".into(),
            class: Some("Net".into()),
            code: 22,
        };
        assert!(d.is_disabled());
        assert_eq!(d.explain(), "Disabled");
    }

    #[test]
    fn multi_sz_parsing() {
        let buf: Vec<u16> = "ab\0cd\0\0".encode_utf16().collect();
        assert_eq!(parse_multi_sz(&buf), ["ab", "cd"]);
        assert!(parse_multi_sz(&[0, 0]).is_empty());
        assert!(parse_multi_sz(&[]).is_empty());
    }

    /// One core record: relationship 0, size 48, efficiency class `class`,
    /// one group with `mask`.
    fn core_record(class: u8, mask: u64) -> Vec<u8> {
        let mut r = vec![0u8; 48];
        r[4..8].copy_from_slice(&48u32.to_le_bytes());
        r[9] = class;
        r[30..32].copy_from_slice(&1u16.to_le_bytes());
        r[32..40].copy_from_slice(&mask.to_le_bytes());
        r
    }

    #[test]
    fn processor_layout_counts_cores_threads_and_core_types() {
        let mut buf = core_record(1, 0b11); // performance core, 2 threads
        buf.extend(core_record(1, 0b1100));
        buf.extend(core_record(0, 0b1_0000)); // efficiency core, 1 thread
        // A package record (relationship 3) must be skipped.
        let mut pkg = vec![0u8; 64];
        pkg[0..4].copy_from_slice(&3u32.to_le_bytes());
        pkg[4..8].copy_from_slice(&64u32.to_le_bytes());
        buf.extend(pkg);
        let l = parse_processor_layout(&buf);
        assert_eq!(
            l,
            ProcessorLayout {
                cores: 3,
                logical: 5,
                efficiency_classes: 2
            }
        );
        // A truncated or zero-size record stops the parse without panicking.
        assert_eq!(parse_processor_layout(&buf[..20]).cores, 0);
        assert_eq!(parse_processor_layout(&[0u8; 16]).cores, 0);
        assert_eq!(parse_processor_layout(&[]), ProcessorLayout::default());
    }
}
