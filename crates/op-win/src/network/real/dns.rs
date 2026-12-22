//! DNS servers per adapter, with DNS over HTTPS, via `GetInterfaceDnsSettings`.
//! Read only: DNS writes are helper requests.

use crate::network::*;
use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::NetworkManagement::IpHelper::{
    DNS_INTERFACE_SETTINGS, DNS_INTERFACE_SETTINGS_VERSION3, DNS_INTERFACE_SETTINGS_VERSION4,
    DNS_INTERFACE_SETTINGS4, DNS_SETTING_IPV6, DnsServerDohProperty, FreeInterfaceDnsSettings,
    GetInterfaceDnsSettings,
};
use windows::core::{GUID, PWSTR};

const DOH_ENABLE_AUTO: u64 = 0x1;
const DOH_ENABLE: u64 = 0x2;
const DOH_FALLBACK_TO_UDP: u64 = 0x4;

/// `{XXXXXXXX-...}` to a Win32 `GUID`.
pub(super) fn win_guid(g: &Guid) -> GUID {
    let hex: String = g.as_str().chars().filter(char::is_ascii_hexdigit).collect();
    GUID::from_u128(u128::from_str_radix(&hex, 16).unwrap_or(0))
}

fn pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a non-null PWSTR from the DNS settings is NUL-terminated.
    unsafe { p.to_string().unwrap_or_default() }
}

pub(super) fn read_dns(adapter: &Guid) -> Result<DnsState, NetError> {
    let guid = win_guid(adapter);
    Ok(DnsState {
        v4: read_family(&guid, IpFamily::V4)?,
        v6: read_family(&guid, IpFamily::V6)?,
    })
}

fn read_family(guid: &GUID, family: IpFamily) -> Result<Vec<DnsServer>, NetError> {
    let flags = match family {
        IpFamily::V4 => 0,
        // The docs say Flags must be empty on input, but on current Windows
        // this flag selects the IPv6 list.
        IpFamily::V6 => DNS_SETTING_IPV6 as u64,
    };
    for version in [
        DNS_INTERFACE_SETTINGS_VERSION4,
        DNS_INTERFACE_SETTINGS_VERSION3,
    ] {
        // The v4 struct is a superset of the older layouts.
        let mut s = DNS_INTERFACE_SETTINGS4 {
            Version: version,
            Flags: flags,
            ..Default::default()
        };
        let p = (&mut s as *mut DNS_INTERFACE_SETTINGS4).cast::<DNS_INTERFACE_SETTINGS>();
        // SAFETY: `s` is large enough for any version and has Version set.
        if unsafe { GetInterfaceDnsSettings(*guid, p) } != NO_ERROR {
            continue;
        }
        let servers = servers_from(&s);
        // SAFETY: the settings were filled by GetInterfaceDnsSettings.
        unsafe { FreeInterfaceDnsSettings(p) };
        return Ok(servers);
    }
    // Hidden filter adapters have no TCP/IP bindings.
    Err(NetError::NotFound(
        "This adapter has no IP settings.".into(),
    ))
}

fn servers_from(s: &DNS_INTERFACE_SETTINGS4) -> Vec<DnsServer> {
    let addrs = parse_name_server_string(&pwstr(s.NameServer));
    let mut out: Vec<DnsServer> = addrs.into_iter().map(DnsServer::plain).collect();
    if s.ServerProperties.is_null() {
        return out;
    }
    for i in 0..s.cServerProperties as usize {
        // SAFETY: `ServerProperties` points at `cServerProperties` entries.
        let prop = unsafe { &*s.ServerProperties.add(i) };
        if prop.Type != DnsServerDohProperty {
            continue;
        }
        // SAFETY: for a DoH property the union holds a DoH settings pointer.
        let doh = unsafe { prop.Property.DohSettings };
        if doh.is_null() {
            continue;
        }
        // SAFETY: not null; owned by the settings until they are freed.
        let doh = unsafe { &*doh };
        let Some(server) = out.get_mut(prop.ServerIndex as usize) else {
            continue;
        };
        server.doh = doh_setting(doh.Flags, pwstr(doh.Template));
    }
    // Windows may report a well-known server's template explicitly.
    normalize_servers(&out)
}

/// Stands in for a DoH property OxidePanel does not recognise. It is never
/// a well-known template, so it always reads as a custom setting, which
/// the helper refuses to overwrite.
pub const UNRECOGNISED_DOH: &str = "unrecognised DNS over HTTPS setting";

/// One server's DoH property, read so that only shapes the helper can write
/// back exactly look like presets. The helper reads it the same way
/// (`op_helper::backend::real::net::doh_preset`); the two must agree or
/// every DNS change on such an adapter would be stale.
///
/// * no enable bit (flags 0, or fallback alone), with or without a
///   template: plain DNS. DoH is not used without an enable bit, and Windows
///   may echo the template back after "off" is written;
/// * `ENABLE_AUTO`: the automatic template, or the reported one (which
///   `normalize_servers` turns back into automatic when it is the server's
///   own well-known template);
/// * `ENABLE` with a template: that template (the same normalisation);
/// * anything else (`ENABLE` without a template, unknown bits such as
///   DDR): [`UNRECOGNISED_DOH`].
fn doh_setting(flags: u64, template: String) -> Option<DohSetting> {
    let fallback_udp = flags & DOH_FALLBACK_TO_UDP != 0;
    let setting = |template| {
        Some(DohSetting {
            template,
            fallback_udp,
        })
    };
    let unrecognised = || setting(DohTemplate::Custom(UNRECOGNISED_DOH.into()));
    if flags & !(DOH_ENABLE_AUTO | DOH_ENABLE | DOH_FALLBACK_TO_UDP) != 0 {
        return unrecognised();
    }
    if flags & (DOH_ENABLE_AUTO | DOH_ENABLE) == 0 {
        return None;
    }
    match (flags & DOH_ENABLE_AUTO != 0, template.is_empty()) {
        (true, true) => setting(DohTemplate::Auto),
        (_, false) => setting(DohTemplate::Custom(template)),
        (false, true) => unrecognised(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::types::normalize_server;
    use std::net::IpAddr;

    fn read(addr: &str, flags: u64, template: &str) -> Option<DohSetting> {
        let s = DnsServer {
            addr: addr.parse::<IpAddr>().unwrap(),
            doh: doh_setting(flags, template.into()),
        };
        normalize_server(&s).doh
    }

    #[test]
    fn only_writable_shapes_read_as_presets() {
        let auto = |fallback_udp| {
            Some(DohSetting {
                template: DohTemplate::Auto,
                fallback_udp,
            })
        };
        let custom = |t: &str, fallback_udp| {
            Some(DohSetting {
                template: DohTemplate::Custom(t.into()),
                fallback_udp,
            })
        };
        let quad9 = "https://dns.quad9.net/dns-query";
        // Off: no enable bit, whatever template Windows echoes back.
        assert_eq!(read("9.9.9.9", 0, ""), None);
        assert_eq!(read("9.9.9.9", 0, quad9), None);
        assert_eq!(read("9.9.9.9", 0, "https://doh.example.test/q"), None);
        assert_eq!(read("9.9.9.9", DOH_FALLBACK_TO_UDP, ""), None);
        // Presets.
        assert_eq!(read("9.9.9.9", DOH_ENABLE_AUTO, ""), auto(false));
        assert_eq!(
            read("9.9.9.9", DOH_ENABLE_AUTO | DOH_FALLBACK_TO_UDP, ""),
            auto(true)
        );
        assert_eq!(read("9.9.9.9", DOH_ENABLE_AUTO, quad9), auto(false));
        assert_eq!(read("9.9.9.9", DOH_ENABLE, quad9), auto(false));
        // Custom templates.
        let other = "https://doh.example.test/q";
        assert_eq!(read("9.9.9.9", DOH_ENABLE, other), custom(other, false));
        assert_eq!(
            read("9.9.9.9", DOH_ENABLE_AUTO, other),
            custom(other, false)
        );
        // Shapes the helper could not write back.
        let u = |fb| custom(UNRECOGNISED_DOH, fb);
        assert_eq!(read("9.9.9.9", DOH_ENABLE, ""), u(false));
        assert_eq!(read("9.9.9.9", 0x10, ""), u(false));
        assert_eq!(read("9.9.9.9", DOH_ENABLE_AUTO | 0x10, ""), u(false));
        assert!(!UNRECOGNISED_DOH.contains(';'), "breaks journal encoding");
    }
}
