//! Typed parameters of helper requests and the [`Snapshot`] of live state.
//!
//! No type here can carry a path, registry key, command line or URL. Names
//! that the helper resolves (a service name, a startup value name, a Wi-Fi
//! profile name) are bounded, checked for shape, and must exist in live state
//! before anything happens.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};

/// Longest name accepted in any request, in UTF-16 units (3.6).
pub const MAX_NAME_UNITS: usize = 256;

/// A GUID in its in-memory (little-endian `Data1..3`) byte order, as Win32
/// `GUID` stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    pub const fn from_u128(v: u128) -> Self {
        // `GUID::from_u128` order: Data1 (u32), Data2 (u16), Data3 (u16),
        // Data4 ([u8; 8]); the first three are stored little-endian.
        let b = v.to_be_bytes();
        Self([
            b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13],
            b[14], b[15],
        ])
    }
}

impl std::fmt::Display for Guid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let b = &self.0;
        write!(
            f,
            "{{{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            b[3],
            b[2],
            b[1],
            b[0],
            b[5],
            b[4],
            b[7],
            b[6],
            b[8],
            b[9],
            b[10],
            b[11],
            b[12],
            b[13],
            b[14],
            b[15]
        )
    }
}

/// Address family of a DNS setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpFamily {
    V4,
    V6,
}

/// A network adapter, by its interface GUID (`IP_ADAPTER_ADDRESSES.AdapterName`).
///
/// Protocol 3 chose the GUID over the LUID: the UI reads, lists and journals
/// adapters by GUID; the GUID names the adapter's TCP/IP settings key and is
/// what `SetInterfaceDnsSettings` takes, so the helper needs no conversion
/// for DNS; and it is stable across reboots and driver reinstalls of the same
/// interface, which a journal entry that may be undone days later needs. The
/// helper converts to a LUID only where an API demands one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AdapterGuid(pub Guid);

/// DNS over HTTPS for one server. A closed set of presets: the helper never
/// receives a template URL (closed-set rule, 3.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DohPreset {
    /// Plain DNS.
    Off,
    /// Encrypted with the template Windows itself knows for this server
    /// address (`DnsGetDnsServerDohSetting` well-known list). With
    /// `fallback_to_plain`, plain DNS is used when encryption fails.
    WellKnown { fallback_to_plain: bool },
    /// Live state only: a template set some other way (a custom URL). It can
    /// appear in `expected_current` and in snapshots, never as a target, so
    /// the URL itself never crosses the pipe.
    Other,
}

/// One configured DNS server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DnsServer {
    pub addr: IpAddr,
    pub doh: DohPreset,
}

impl DnsServer {
    pub const fn plain(addr: IpAddr) -> Self {
        DnsServer {
            addr,
            doh: DohPreset::Off,
        }
    }
}

/// DNS servers of one adapter and family. Empty means "use the servers DHCP
/// or router advertisements provide".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsConfig {
    pub servers: Vec<DnsServer>,
}

/// A Windows time zone id (the key under `Time Zones`, e.g. `W. Europe
/// Standard Time`): 1..=127 ASCII letters, digits, spaces and `. - + ( ) , _`,
/// not starting with a space. The helper also requires it to be in the
/// system's own zone list.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimeZoneId(pub String);

impl TimeZoneId {
    pub fn is_well_formed(&self) -> bool {
        let s = &self.0;
        !s.is_empty()
            && s.len() <= 127
            && !s.starts_with(' ')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || " .-+(),_".contains(c))
    }
}

/// The time zone and its daylight-saving switch.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimeZoneSetting {
    pub zone: TimeZoneId,
    /// "Adjust for daylight saving time automatically".
    pub auto_dst: bool,
}

/// Lowest and highest instant `SetSystemTime` accepts (Unix seconds):
/// 2020-01-01T00:00:00Z to 2100-01-01T00:00:00Z.
pub const MIN_SYSTEM_TIME: i64 = 1_577_836_800;
pub const MAX_SYSTEM_TIME: i64 = 4_102_444_800;

/// Most DNS servers one request may set.
pub const MAX_DNS_SERVERS: usize = 4;

/// IPv4 configuration of one adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ipv4Config {
    Dhcp,
    Static {
        address: Ipv4Addr,
        /// 1..=32.
        prefix_len: u8,
        gateway: Option<Ipv4Addr>,
    },
}

/// An `INetworkListManager` network id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NetworkId(pub Guid);

/// Network location category. `DomainAuthenticated` can be read but is never
/// a settable target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NetworkCategory {
    Public,
    Private,
    DomainAuthenticated,
}

/// A Wi-Fi profile's XML with the text inside every `<keyMaterial>`
/// element removed, and without what Windows may change when it stores a
/// profile it is given: the XML declaration and whitespace-only text
/// between tags (indentation, line endings). What the profile digest
/// covers: an edit to any setting still changes it.
///
/// Windows returns the key as an encrypted blob. The UI reads profiles
/// unelevated and the helper reads them elevated, so the two blobs are not
/// known to match (and DPAPI output is normally salted per call, not
/// verified here). Leaving the key out makes the digest depend only on what
/// both sides see the same way. The key is never sent anywhere: the helper
/// keeps the full XML for undo.
pub fn wlan_profile_canonical(xml: &[u8]) -> Vec<u8> {
    const OPEN: &[u8] = b"<keyMaterial>";
    const CLOSE: &[u8] = b"</keyMaterial>";
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).position(|w| w == needle);
    let mut out = Vec::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = find(rest, OPEN) {
        let body = &rest[i + OPEN.len()..];
        let Some(j) = find(body, CLOSE) else { break };
        out.extend_from_slice(&rest[..i + OPEN.len()]);
        rest = &body[j..];
    }
    out.extend_from_slice(rest);
    without_formatting(&out)
}

/// `xml` without a leading `<?xml ...?>` declaration and without
/// whitespace-only runs between `>` and `<` (or the ends).
fn without_formatting(xml: &[u8]) -> Vec<u8> {
    let mut s = xml.trim_ascii_start();
    if s.starts_with(b"<?xml")
        && let Some(end) = s.windows(2).position(|w| w == b"?>")
    {
        s = &s[end + 2..];
    }
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i].is_ascii_whitespace() {
            let start = i;
            while i < s.len() && s[i].is_ascii_whitespace() {
                i += 1;
            }
            let after_tag = start == 0 || s[start - 1] == b'>';
            let before_tag = i == s.len() || s[i] == b'<';
            if !(after_tag && before_tag) {
                out.extend_from_slice(&s[start..i]);
            }
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// An all-user Wi-Fi profile name (<= 256 units, no control characters).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WlanProfileName(pub String);

/// A service key name: 1..=256 characters of `[A-Za-z0-9_.-]`. The helper
/// also requires it to exist in the SCM.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ServiceName(pub String);

impl ServiceName {
    pub fn is_well_formed(&self) -> bool {
        let s = &self.0;
        !s.is_empty()
            && s.len() <= MAX_NAME_UNITS
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
    }
}

/// Settable service start types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StartType {
    Automatic,
    AutomaticDelayed,
    Manual,
    Disabled,
}

/// What to do to a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
}

/// `SERVICE_STATUS.dwCurrentState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceState {
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
}

/// Where a machine-wide startup entry lives. The helper derives the key or
/// folder from this; the request never names one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MachineStartupLocation {
    /// `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run`, 64-bit view.
    HklmRun,
    /// The same key in the 32-bit (`WOW6432Node`) view.
    HklmRun32,
    /// `FOLDERID_CommonStartup`.
    CommonStartupFolder,
}

/// A machine-wide startup entry: a value name under a `Run` key, or a bare
/// file name in the common startup folder. Must exist now.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MachineStartupId {
    pub location: MachineStartupLocation,
    pub name: String,
}

/// A power setting, identified by its subgroup and setting GUIDs. Only
/// settings on the helper's compiled-in allowlist are accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PowerSettingId {
    pub subgroup: Guid,
    pub setting: Guid,
}

/// One setting the helper writes in `SetPowerSetting`, and the values a
/// request may set: `0..=max` (every allowlisted setting takes a contiguous
/// range from 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllowedPowerSetting {
    pub id: PowerSettingId,
    /// A short name for logs and tests (never sent).
    pub name: &'static str,
    /// The largest value a request may set.
    pub max: u32,
}

const fn allowed(
    name: &'static str,
    subgroup: u128,
    setting: u128,
    max: u32,
) -> AllowedPowerSetting {
    AllowedPowerSetting {
        id: PowerSettingId {
            subgroup: Guid::from_u128(subgroup),
            setting: Guid::from_u128(setting),
        },
        name,
        max,
    }
}

/// The longest timeout a request may set, in seconds: a day. The same
/// bound as the power page (`op-win` `MAX_TIMEOUT_SECS`).
pub const MAX_POWER_TIMEOUT_SECS: u32 = 86_400;

const SUB_VIDEO: u128 = 0x7516b95f_f776_4464_8c53_06167f40cc99;
const SUB_SLEEP: u128 = 0x238c9fa8_0aad_41ed_83f4_97be242c8f20;
const SUB_DISK: u128 = 0x0012ee47_9041_4b5d_9b77_535fba8b1442;
const SUB_BUTTONS: u128 = 0x4f971e89_eebd_4455_a8de_9e59040e7347;
const SUB_PROCESSOR: u128 = 0x54533251_82be_4824_96c1_47b60b740d00;
const SUB_USB: u128 = 0x2a737441_1930_4402_8d77_b2bebba308a3;
const SUB_PCIE: u128 = 0x501a4d13_42af_4429_9fd1_a8218c268e20;

/// The power settings the helper accepts in `SetPowerSetting`: exactly the
/// curated settings the power page shows (`op-win` `PowerSetting`, same
/// GUIDs), each with the values the page offers.
///
/// The UI writes these itself first: the research found plan-setting writes
/// are allowed to standard users through the power API
/// (`docs/research/api-power-system.md`, finding 2, not yet confirmed by a
/// write). The helper is the route for a PC where that write is denied.
/// Not here, on purpose: "Require a password on wakeup" (its descriptor is
/// read-only for Users, finding 2) and every other plan setting.
///
/// The helper also checks the setting's own range as Windows reports it
/// before every write, undo included.
pub const POWER_SETTING_ALLOWLIST: &[AllowedPowerSetting] = &[
    // Timeouts, in seconds; 0 = never.
    allowed(
        "display-off",
        SUB_VIDEO,
        0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e,
        MAX_POWER_TIMEOUT_SECS,
    ),
    allowed(
        "display-dim",
        SUB_VIDEO,
        0x17aaa29b_8b43_4b94_aafe_35f64daaf1ee,
        MAX_POWER_TIMEOUT_SECS,
    ),
    allowed(
        "sleep",
        SUB_SLEEP,
        0x29f6c1db_86da_48c5_9fdb_f2b67b1f44da,
        MAX_POWER_TIMEOUT_SECS,
    ),
    allowed(
        "hibernate-after",
        SUB_SLEEP,
        0x9d7815a6_7ee4_497e_8888_515a05f02364,
        MAX_POWER_TIMEOUT_SECS,
    ),
    allowed(
        "disk-idle",
        SUB_DISK,
        0x6738e2c4_e8a5_4a42_b16a_e040e769756e,
        MAX_POWER_TIMEOUT_SECS,
    ),
    // Button actions: do nothing, sleep, hibernate, shut down, display off.
    allowed(
        "power-button",
        SUB_BUTTONS,
        0x7648efa3_dd9c_4e3e_b566_50f929386280,
        4,
    ),
    allowed(
        "sleep-button",
        SUB_BUTTONS,
        0x96996bc0_ad50_47ec_923b_6f41874dd9eb,
        4,
    ),
    // The lid has no "turn off the display".
    allowed(
        "lid-close",
        SUB_BUTTONS,
        0x5ca83367_6e45_459f_a27b_476b1d01c936,
        3,
    ),
    // Disabled .. efficient aggressive at guaranteed.
    allowed(
        "boost-mode",
        SUB_PROCESSOR,
        0xbe337238_0d82_4146_a960_4f3749d470c7,
        6,
    ),
    // Percent.
    allowed(
        "min-processor",
        SUB_PROCESSOR,
        0x893dee8e_2bef_41e0_89c6_b55d0929964c,
        100,
    ),
    allowed(
        "max-processor",
        SUB_PROCESSOR,
        0xbc5038f7_23e0_4960_96da_33abaf5935ec,
        100,
    ),
    // Disabled, enabled.
    allowed(
        "usb-suspend",
        SUB_USB,
        0x48e6b7a6_50f5_4782_a5d4_53bb8f07e226,
        1,
    ),
    // Off, moderate, maximum.
    allowed(
        "pcie-link-state",
        SUB_PCIE,
        0xee12f906_d277_404b_b6da_e5fa1a576df5,
        2,
    ),
];

/// The allowlist entry for `id`, if the helper writes it.
pub fn allowed_power_setting(id: &PowerSettingId) -> Option<&'static AllowedPowerSetting> {
    POWER_SETTING_ALLOWLIST.iter().find(|a| a.id == *id)
}

/// AC or DC power index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PowerSource {
    Ac,
    Dc,
}

/// One line of the hosts file, as the UI edits it. See [`crate::hosts`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostsLine {
    /// An empty or whitespace-only line.
    Blank,
    /// `#` followed by this text.
    Comment(String),
    /// An address with its host names; `enabled == false` is written
    /// commented out (`# 10.0.0.1 name`).
    Entry(HostsEntry),
    /// A line that is neither: kept verbatim so a round trip loses nothing.
    Other(String),
}

/// An address and the names that resolve to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsEntry {
    pub address: IpAddr,
    /// 1..=[`MAX_HOSTS_NAMES_PER_LINE`] names.
    pub hostnames: Vec<String>,
    pub enabled: bool,
    /// Trailing `# comment`, without the `#`.
    pub comment: Option<String>,
}

/// Names per hosts line. Windows' resolver has historically read at most
/// nine aliases per line; one canonical name plus eight aliases.
pub const MAX_HOSTS_NAMES_PER_LINE: usize = 9;

/// Longest comment or verbatim line accepted, in characters.
pub const MAX_HOSTS_TEXT: usize = 1024;

/// Live state the helper read, returned with every change and in
/// `Conflict` errors so the UI can update its view without re-reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    Dns(DnsConfig),
    Ipv4(Ipv4Config),
    /// Adapter enabled, startup entry enabled, hibernation, fast startup,
    /// automatic time, automatic time zone.
    Enabled(bool),
    Category(NetworkCategory),
    StartType(StartType),
    ServiceState(ServiceState),
    /// An item (Wi-Fi profile, startup entry) exists; SHA-256 of its data.
    Present {
        digest: [u8; 32],
    },
    /// The item does not exist.
    Absent,
    /// SHA-256 of the hosts file bytes.
    Hosts {
        digest: [u8; 32],
    },
    PowerValue(u32),
    TimeZone(TimeZoneSetting),
    // Protocol 6.
    /// A machine environment variable: kind and keyed digest, never its
    /// data.
    MachineEnv(crate::env::EnvSnap),
    /// Both IFEO views of `control.exe`.
    Redirect(crate::redirect::RedirectState),
}

/// A per-field static check failure: the name of the field and why.
pub(crate) type FieldError = (&'static str, String);

/// Rejects empty, over-long, NUL- and control-character-bearing names.
pub(crate) fn check_name(field: &'static str, s: &str, max_units: usize) -> Result<(), FieldError> {
    if s.is_empty() {
        return Err((field, "must not be empty".into()));
    }
    check_text(field, s, max_units)
}

/// Rejects over-long text and text containing NUL or control characters
/// (which includes CR and LF, so text can never inject a new line).
pub(crate) fn check_text(field: &'static str, s: &str, max_units: usize) -> Result<(), FieldError> {
    if s.encode_utf16().count() > max_units {
        return Err((field, format!("longer than {max_units} characters")));
    }
    if s.chars().any(char::is_control) {
        return Err((field, "contains a control character".into()));
    }
    Ok(())
}

/// A unicast address usable as a DNS server: not unspecified, multicast or
/// the IPv4 broadcast address.
pub(crate) fn is_unicast(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => !(a.is_unspecified() || a.is_multicast() || a.is_broadcast()),
        IpAddr::V6(a) => !(a.is_unspecified() || a.is_multicast()),
    }
}

/// A unicast host address for a static IPv4 configuration: additionally not
/// loopback and not in `0.0.0.0/8` or the class E range.
pub(crate) fn is_host_v4(a: &Ipv4Addr) -> bool {
    let o = a.octets();
    !(a.is_unspecified()
        || a.is_multicast()
        || a.is_broadcast()
        || a.is_loopback()
        || o[0] == 0
        || o[0] >= 240)
}

/// Bit mask for a prefix length of 1..=32.
pub(crate) fn v4_mask(prefix_len: u8) -> u32 {
    u32::MAX << (32 - u32::from(prefix_len))
}

/// A host name as the hosts file accepts it: labels of `[A-Za-z0-9_-]`,
/// separated by single dots, each 1..=63 bytes, 1..=253 bytes in total.
pub(crate) fn is_valid_hostname(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_display_matches_registry_form() {
        let g = Guid::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
        assert_eq!(g.to_string(), "{381B4222-F694-41F0-9685-FF5BB260DF2E}");
        // Data1 is stored little-endian.
        assert_eq!(&g.0[..4], &[0x22, 0x42, 0x1b, 0x38]);
    }

    #[test]
    fn service_names() {
        for ok in ["EventLog", "wuauserv", "CDPUserSvc_1a2b3", "a.b-c"] {
            assert!(ServiceName(ok.into()).is_well_formed(), "{ok}");
        }
        for bad in [
            "",
            "a b",
            r"..\x",
            "a/b",
            "MSSQL$SQLEXPRESS",
            "naïve",
            &"a".repeat(257),
        ] {
            assert!(!ServiceName(bad.into()).is_well_formed(), "{bad}");
        }
    }

    #[test]
    fn text_checks() {
        assert!(check_name("f", "", 10).is_err());
        assert!(check_name("f", "ok name", 10).is_ok());
        assert!(check_name("f", "nul\0", 10).is_err());
        assert!(check_text("f", "line\r\nbreak", 100).is_err());
        assert!(check_text("f", "tab\there", 100).is_err());
        assert!(check_text("f", "12345678901", 10).is_err());
        // Counted in UTF-16 units: one astral character is two units.
        assert!(check_text("f", "😀😀😀😀😀😀", 10).is_err());
        assert!(check_text("f", "😀😀😀😀😀", 10).is_ok());
    }

    #[test]
    fn hostnames() {
        for ok in ["localhost", "a.example.com", "my_host-1", &"a".repeat(63)] {
            assert!(is_valid_hostname(ok), "{ok}");
        }
        for bad in [
            "",
            ".a",
            "a..b",
            "a.",
            "a b",
            "a#b",
            &"a".repeat(64),
            "ex\u{e4}mple",
        ] {
            assert!(!is_valid_hostname(bad), "{bad}");
        }
    }

    #[test]
    fn masks_and_hosts() {
        assert_eq!(v4_mask(24), 0xFFFF_FF00);
        assert_eq!(v4_mask(32), u32::MAX);
        assert_eq!(v4_mask(1), 0x8000_0000);
        assert!(is_host_v4(&Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!is_host_v4(&Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_host_v4(&Ipv4Addr::new(0, 1, 2, 3)));
        assert!(!is_host_v4(&Ipv4Addr::new(224, 0, 0, 1)));
        assert!(!is_host_v4(&Ipv4Addr::new(250, 0, 0, 1)));
        assert!(is_unicast(&"127.0.0.1".parse().unwrap()));
        assert!(!is_unicast(&"0.0.0.0".parse().unwrap()));
        assert!(!is_unicast(&"ff02::1".parse().unwrap()));
    }
}
