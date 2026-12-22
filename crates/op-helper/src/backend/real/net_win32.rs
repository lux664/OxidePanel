//! The Win32 layer under [`super::net::RealNet`]: one thin function per
//! system call, no decisions. Reads mirror op-win's network reads exactly,
//! so the helper's live state equals what the UI showed.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, GetLastError, HANDLE, HWND};
use windows::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceGuidToLuid, DNS_DOH_SERVER_SETTINGS, DNS_INTERFACE_SETTINGS,
    DNS_INTERFACE_SETTINGS_VERSION1, DNS_INTERFACE_SETTINGS_VERSION3,
    DNS_INTERFACE_SETTINGS_VERSION4, DNS_INTERFACE_SETTINGS3, DNS_INTERFACE_SETTINGS4,
    DNS_SERVER_PROPERTY, DNS_SERVER_PROPERTY_TYPES, DNS_SERVER_PROPERTY_VERSION1, DNS_SETTING_DOH,
    DNS_SETTING_IPV6, DNS_SETTING_NAMESERVER, DnsServerDohProperty, FreeInterfaceDnsSettings,
    FreeMibTable, GAA_FLAG_INCLUDE_ALL_INTERFACES, GAA_FLAG_INCLUDE_GATEWAYS,
    GAA_FLAG_INCLUDE_PREFIX, GetAdaptersAddresses, GetInterfaceDnsSettings, GetIpForwardTable2,
    IP_ADAPTER_ADDRESSES_LH, MIB_IPFORWARD_TABLE2, SetInterfaceDnsSettings,
};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, NlroDHCP, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};
use windows::Win32::System::Registry::KEY_READ;
use windows::core::{GUID, PCWSTR, PWSTR};

use super::ffi::setupapi::*;
use super::ffi::wlan::*;
use super::net::{DeviceState, DnsWrite, Ipv4Step, NetOs, RawDnsServer, RawIpv4, RawRoute};
use super::reg::{Key, reg_string};
use super::wmi::{ERROR_NOT_FOUND, Nlm, WBEM_E_NOT_FOUND, Wmi};
use crate::backend::{BResult, BackendError};
use op_proto::win::wide;
use op_proto::{AdapterGuid, Guid, IpFamily, NetworkId};

/// `E_UNEXPECTED`: what `GetNetwork` returns for an unknown id (probed).
const E_UNEXPECTED: u32 = 0x8000_FFFF;
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`.
const HR_NOT_FOUND: u32 = 0x8007_0490;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_GEN_FAILURE: u32 = 31;
const ERROR_INVALID_DATA: u32 = 13;

/// The network OS layer on Windows.
pub struct Win32Net;

pub fn win_guid(g: &Guid) -> GUID {
    let b = g.0;
    GUID {
        data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        data2: u16::from_le_bytes([b[4], b[5]]),
        data3: u16::from_le_bytes([b[6], b[7]]),
        data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    }
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`, upper case.
pub fn guid_text(g: &GUID) -> String {
    let d = g.data4;
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1, g.data2, g.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
    )
}

/// The interface GUID if such an interface exists.
fn interface(a: AdapterGuid) -> Option<GUID> {
    let g = win_guid(&a.0);
    let mut luid = NET_LUID_LH::default();
    // SAFETY: valid in and out pointers. Only checks the interface exists.
    let r = unsafe { ConvertInterfaceGuidToLuid(&g, &mut luid) };
    (r.0 == 0).then_some(g)
}

/// A string Windows may leave null (an empty `NameServer`, no template).
fn pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a non-null PWSTR from Windows is NUL-terminated.
    unsafe { p.to_string().unwrap_or_default() }
}

/// A string that must be there and be valid UTF-16 (a profile's XML):
/// null or unconvertible is `ERROR_INVALID_DATA`, never an empty string.
fn pwstr_required(p: PWSTR) -> BResult<String> {
    if p.is_null() {
        return Err(BackendError::Os(ERROR_INVALID_DATA));
    }
    // SAFETY: a non-null PWSTR from Windows is NUL-terminated.
    unsafe { p.to_string() }.map_err(|_| BackendError::Os(ERROR_INVALID_DATA))
}

/// Splits `NameServer` as op-win does, skipping what does not parse.
fn parse_name_servers(s: &str) -> Vec<IpAddr> {
    s.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .collect()
}

fn servers_from(s: &DNS_INTERFACE_SETTINGS4) -> Vec<RawDnsServer> {
    let mut out: Vec<RawDnsServer> = parse_name_servers(&pwstr(s.NameServer))
        .into_iter()
        .map(|addr| RawDnsServer { addr, doh: None })
        .collect();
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
        if let Some(server) = out.get_mut(prop.ServerIndex as usize) {
            server.doh = Some((doh.Flags, pwstr(doh.Template)));
        }
    }
    out
}

fn family_flag(f: IpFamily) -> u64 {
    match f {
        IpFamily::V4 => 0,
        IpFamily::V6 => u64::from(DNS_SETTING_IPV6),
    }
}

/// `WlanOpenHandle` / `WlanCloseHandle`.
struct Wlan(HANDLE);

impl Wlan {
    fn open() -> BResult<Wlan> {
        let mut h = HANDLE::default();
        let mut ver = 0u32;
        // SAFETY: valid out pointers; closed in Drop.
        werr32(unsafe { WlanOpenHandle(WLAN_CLIENT_VERSION, std::ptr::null(), &mut ver, &mut h) })?;
        Ok(Wlan(h))
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: the handle came from WlanOpenHandle.
        unsafe { WlanCloseHandle(self.0, std::ptr::null()) };
    }
}

fn werr32(r: u32) -> BResult<()> {
    if r == 0 {
        Ok(())
    } else {
        Err(BackendError::Os(r))
    }
}

/// A SetupAPI device list, destroyed on drop.
struct DevSet(HDEVINFO);

impl Drop for DevSet {
    fn drop(&mut self) {
        // SAFETY: the list came from SetupDiGetClassDevsW.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn last_error() -> BackendError {
    // SAFETY: reads the calling thread's last-error value.
    BackendError::Os(unsafe { GetLastError() }.0)
}

/// The Net-class device whose driver key names this interface (op-win
/// `dev_nodes`: every Net-class device, present or not).
fn find_device(a: AdapterGuid) -> BResult<Option<(DevSet, SP_DEVINFO_DATA)>> {
    let want = guid_text(&win_guid(&a.0));
    // SAFETY: the class GUID is a valid constant; no enumerator or window.
    let set =
        unsafe { SetupDiGetClassDevsW(&GUID_DEVCLASS_NET, PCWSTR::null(), HWND::default(), 0) };
    if set == INVALID_HDEVINFO {
        return Err(last_error());
    }
    let set = DevSet(set);
    for index in 0.. {
        let mut data = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ClassGuid: GUID::zeroed(),
            DevInst: 0,
            Reserved: 0,
        };
        // SAFETY: `data` has its size set; `set` is a live device list.
        if !unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) }.as_bool() {
            break;
        }
        // SAFETY: `set` and `data` are valid; the key is owned by `Key`.
        let h = unsafe {
            SetupDiOpenDevRegKey(set.0, &data, DICS_FLAG_GLOBAL, 0, DIREG_DRV, KEY_READ.0)
        };
        if h.0.is_null() || h.0 as isize == -1 {
            continue;
        }
        let key = Key::from_raw(h);
        let id = key.get("NetCfgInstanceId")?.map(|(_, b)| reg_string(&b));
        if id.is_some_and(|id| id.eq_ignore_ascii_case(&want)) {
            return Ok(Some((set, data)));
        }
    }
    Ok(None)
}

/// A WMI method's `ReturnValue` for `Win32_NetworkAdapterConfiguration`:
/// 0 succeeds, 1 succeeds with a restart needed (`Ok(true)`); the
/// documented failures map to the nearest Win32 error.
pub fn method_result(code: u32) -> BResult<bool> {
    match code {
        0 => Ok(false),
        1 => Ok(true),
        // Method not supported on this platform.
        64 => Err(BackendError::Unsupported),
        // Invalid subnet mask, input parameter, IP address, gateway.
        66 | 68 | 70 | 71 => Err(BackendError::Os(ERROR_INVALID_PARAMETER)),
        // Access denied.
        91 => Err(BackendError::Os(ERROR_ACCESS_DENIED)),
        // IP not enabled on this adapter.
        84 => Err(BackendError::Os(ERROR_FILE_NOT_FOUND)),
        _ => Err(BackendError::Os(ERROR_GEN_FAILURE)),
    }
}

/// `Win32_NetworkAdapterConfiguration.Index` and the interface index.
fn adapter_config(w: &Wmi, a: AdapterGuid) -> BResult<(u32, u32)> {
    let id = guid_text(&win_guid(&a.0));
    let rows = w.query(&format!(
        "SELECT Index, InterfaceIndex FROM Win32_NetworkAdapterConfiguration WHERE SettingID='{id}'"
    ))?;
    let row = rows.first().ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
    let index = row
        .u32("Index")?
        .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
    let if_index = row
        .u32("InterfaceIndex")?
        .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
    Ok((index, if_index))
}

/// What `Remove-NetRoute` does for the default route through `gw`: delete
/// its persistent-store instance (`Store = 0`, the static configuration)
/// and, if `active`, its active-store instance too.
fn delete_default_routes(if_index: u32, gw: Ipv4Addr, active: bool) -> BResult<()> {
    let cim = Wmi::connect(r"ROOT\StandardCimv2")?;
    let routes = cim.query(&format!(
        "SELECT * FROM MSFT_NetRoute WHERE InterfaceIndex={if_index} \
         AND DestinationPrefix='0.0.0.0/0' AND NextHop='{gw}'"
    ))?;
    for r in routes {
        let persistent = r.u32("Store")? == Some(0);
        if !persistent && !active {
            continue;
        }
        if let Some(path) = r.string("__PATH")? {
            match cim.delete(&path) {
                // Already gone with the other store's copy.
                Err(BackendError::Os(WBEM_E_NOT_FOUND)) => {}
                other => other?,
            }
        }
    }
    Ok(())
}

/// A value under the adapter's TCP/IP interface key, read only; `None` if
/// the key or the value is absent.
fn tcpip_value(a: AdapterGuid, name: &str) -> BResult<Option<Vec<u8>>> {
    let path = format!(
        r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{}",
        guid_text(&win_guid(&a.0))
    );
    let Some(key) = Key::open(&path, super::reg::View::Native64, false)? else {
        return Ok(None);
    };
    Ok(key.get(name)?.map(|(_, data)| data))
}

/// The gateways `DhcpDefaultGateway` names; `None` if the value is absent.
fn dhcp_gateways(a: AdapterGuid) -> BResult<Option<Vec<Ipv4Addr>>> {
    Ok(tcpip_value(a, "DhcpDefaultGateway")?.map(|data| {
        parse_multi_sz(&data)
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect()
    }))
}

/// The interface's active IPv4 default routes (`GetIpForwardTable2`).
fn default_routes(if_index: u32) -> BResult<Vec<RawRoute>> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: an out pointer; on success the table is freed below.
    werr32(unsafe { GetIpForwardTable2(AF_INET, &mut table) }.0)?;
    let mut out = Vec::new();
    // SAFETY: the table holds `NumEntries` rows after its header, and stays
    // valid until `FreeMibTable`.
    unsafe {
        let n = (*table).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), n);
        for r in rows {
            if r.InterfaceIndex != if_index || r.DestinationPrefix.PrefixLength != 0 {
                continue;
            }
            let hop = std::ptr::from_ref(&r.NextHop).cast::<SOCKADDR>();
            if let Some(IpAddr::V4(gateway)) = sockaddr_ip(hop)
                && !gateway.is_unspecified()
            {
                out.push(RawRoute {
                    gateway,
                    dhcp_origin: r.Origin == NlroDHCP,
                    immortal: r.Immortal || r.ValidLifetime == u32::MAX,
                });
            }
        }
        FreeMibTable(table.cast());
    }
    Ok(out)
}

/// The strings of a `REG_MULTI_SZ` value.
fn parse_multi_sz(data: &[u8]) -> Vec<String> {
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

impl NetOs for Win32Net {
    fn dns_read(&self, a: AdapterGuid, f: IpFamily) -> BResult<Option<Vec<RawDnsServer>>> {
        let Some(guid) = interface(a) else {
            return Ok(None);
        };
        let mut last = ERROR_FILE_NOT_FOUND;
        for version in [
            DNS_INTERFACE_SETTINGS_VERSION4,
            DNS_INTERFACE_SETTINGS_VERSION3,
        ] {
            // The v4 struct is a superset of the older layouts.
            let mut s = DNS_INTERFACE_SETTINGS4 {
                Version: version,
                Flags: family_flag(f),
                ..Default::default()
            };
            let p = (&mut s as *mut DNS_INTERFACE_SETTINGS4).cast::<DNS_INTERFACE_SETTINGS>();
            // SAFETY: `s` is large enough for any version and has Version set.
            let r = unsafe { GetInterfaceDnsSettings(guid, p) };
            if r.0 != 0 {
                last = r.0;
                continue;
            }
            let servers = servers_from(&s);
            // SAFETY: the settings were filled by GetInterfaceDnsSettings.
            unsafe { FreeInterfaceDnsSettings(p) };
            return Ok(Some(servers));
        }
        Err(BackendError::Os(last))
    }

    /// `SetInterfaceDnsSettings`: the server list, and with DoH involved
    /// the whole DoH property list (`DNS_SETTING_DOH`), each server set to
    /// its well-known template (`ENABLE_AUTO`), with or without fallback.
    fn dns_write(&mut self, a: AdapterGuid, f: IpFamily, w: &DnsWrite) -> BResult<()> {
        let guid = interface(a).ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        let list = w
            .servers
            .iter()
            .map(IpAddr::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut name_server = wide(&list);
        let flags = u64::from(DNS_SETTING_NAMESERVER) | family_flag(f);
        // DoH not involved, or no servers (automatic DNS): only the list.
        // Otherwise the list and one DoH property per server, in one call
        // (see `DnsWrite`).
        let props = match &w.doh {
            Some(p) if !w.servers.is_empty() && !p.is_empty() => p,
            _ => &Vec::new(),
        };
        if props.is_empty() {
            let s = DNS_INTERFACE_SETTINGS {
                Version: DNS_INTERFACE_SETTINGS_VERSION1,
                Flags: flags,
                NameServer: PWSTR(name_server.as_mut_ptr()),
                ..Default::default()
            };
            // SAFETY: `s` and the string it points to outlive the call.
            return super::werr(unsafe { SetInterfaceDnsSettings(guid, &s) });
        }
        let mut doh: Vec<DNS_DOH_SERVER_SETTINGS> = props
            .iter()
            .map(|&(_, flags)| DNS_DOH_SERVER_SETTINGS {
                Template: PWSTR::null(),
                Flags: flags,
            })
            .collect();
        let mut list: Vec<DNS_SERVER_PROPERTY> = props
            .iter()
            .zip(doh.iter_mut())
            .map(|(&(index, _), d)| DNS_SERVER_PROPERTY {
                Version: DNS_SERVER_PROPERTY_VERSION1,
                ServerIndex: index,
                Type: DnsServerDohProperty,
                Property: DNS_SERVER_PROPERTY_TYPES { DohSettings: d },
            })
            .collect();
        let s = DNS_INTERFACE_SETTINGS3 {
            Version: DNS_INTERFACE_SETTINGS_VERSION3,
            Flags: flags | u64::from(DNS_SETTING_DOH),
            NameServer: PWSTR(name_server.as_mut_ptr()),
            cServerProperties: list.len() as u32,
            // Never empty here: one property per server.
            ServerProperties: list.as_mut_ptr(),
            ..Default::default()
        };
        let p = (&s as *const DNS_INTERFACE_SETTINGS3).cast::<DNS_INTERFACE_SETTINGS>();
        // SAFETY: `s`, the name-server string, the property list and the
        // DoH settings it points to all outlive the call; Version says v3.
        super::werr(unsafe { SetInterfaceDnsSettings(guid, p) })
    }

    /// WMI `MSFT_DNSClientCache.Clear` (a static method).
    fn flush_dns(&mut self) -> BResult<()> {
        let w = Wmi::connect(r"ROOT\StandardCimv2")?;
        match w.exec("MSFT_DNSClientCache", "Clear", None)? {
            0 => Ok(()),
            code => Err(BackendError::Os(code)),
        }
    }

    fn ipv4_read(&self, a: AdapterGuid) -> BResult<Option<RawIpv4>> {
        let want = guid_text(&win_guid(&a.0));
        let flags =
            GAA_FLAG_INCLUDE_PREFIX | GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_INCLUDE_ALL_INTERFACES;
        let mut size: u32 = 16 * 1024;
        // u64 storage keeps the buffer 8-byte aligned for the adapter structs.
        let mut buf: Vec<u64>;
        let mut attempts = 0;
        loop {
            buf = vec![0u64; (size as usize).div_ceil(8)];
            // SAFETY: `buf` is at least `size` bytes, aligned, and outlives the call.
            let r = unsafe {
                GetAdaptersAddresses(
                    AF_UNSPEC.0 as u32,
                    flags,
                    None,
                    Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                    &mut size,
                )
            };
            if r == ERROR_BUFFER_OVERFLOW.0 && attempts < 5 {
                attempts += 1;
                continue;
            }
            werr32(r)?;
            break;
        }
        let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the list was filled into `buf`, which stays alive and
        // unmodified while it is walked; every pointer followed is null or
        // inside that buffer.
        unsafe {
            while !p.is_null() {
                let ad = &*p;
                p = ad.Next;
                let name = ad.AdapterName.to_string().unwrap_or_default();
                if !name.eq_ignore_ascii_case(&want) {
                    continue;
                }
                let mut raw = RawIpv4 {
                    dhcp: ad.Anonymous2.Flags & 0x4 != 0,
                    // IfOperStatusUp.
                    connected: ad.OperStatus.0 == 1,
                    ..Default::default()
                };
                let mut u = ad.FirstUnicastAddress;
                while !u.is_null() {
                    // Origins: 1 manual, 3 DHCP.
                    let manual = (*u).PrefixOrigin.0 == 1 || (*u).SuffixOrigin.0 == 1;
                    if let Some(IpAddr::V4(v)) = sockaddr_ip((*u).Address.lpSockaddr) {
                        if manual {
                            raw.manual.push((v, (*u).OnLinkPrefixLength));
                        }
                        if (*u).PrefixOrigin.0 == 3 {
                            raw.leased = true;
                            raw.lease_address.get_or_insert(v);
                        }
                    }
                    u = (*u).Next;
                }
                let mut g = ad.FirstGatewayAddress;
                while !g.is_null() {
                    if let Some(IpAddr::V4(v)) = sockaddr_ip((*g).Address.lpSockaddr) {
                        raw.gateways.push(v);
                    }
                    g = (*g).Next;
                }
                if raw.dhcp {
                    raw.lease_gateways = dhcp_gateways(a)?;
                    raw.lease_value_address = tcpip_value(a, "DhcpIPAddress")?
                        .and_then(|d| reg_string(&d).trim().parse().ok());
                }
                // A route table that cannot be read leaves `routes` unknown
                // (no leftover claim is made from it).
                raw.routes = default_routes(ad.Anonymous1.Anonymous.IfIndex).ok();
                return Ok(Some(raw));
            }
        }
        Ok(None)
    }

    fn ipv4_step(&mut self, a: AdapterGuid, step: Ipv4Step) -> BResult<bool> {
        const CLASS: &str = "Win32_NetworkAdapterConfiguration";
        let w = Wmi::connect(r"ROOT\CIMV2")?;
        let (index, if_index) = adapter_config(&w, a)?;
        let path = format!("{CLASS}.Index={index}");
        let input = |method: &str| -> BResult<_> {
            w.params(CLASS, method)?
                .ok_or(BackendError::Os(ERROR_INVALID_PARAMETER))
        };
        match step {
            Ipv4Step::EnableDhcp => method_result(w.exec(&path, "EnableDHCP", None)?),
            Ipv4Step::EnableStatic { address, mask } => {
                let p = input("EnableStatic")?;
                p.put_strings("IPAddress", &[address.to_string()])?;
                p.put_strings("SubnetMask", &[mask.to_string()])?;
                method_result(w.exec(&path, "EnableStatic", Some(&p))?)
            }
            Ipv4Step::SetGateway(gw) => {
                let p = input("SetGateways")?;
                // No `GatewayCostMetric`: the optional parameter is left out
                // rather than forcing a metric the adapter did not have.
                p.put_strings("DefaultIPGateway", &[gw.to_string()])?;
                method_result(w.exec(&path, "SetGateways", Some(&p))?)
            }
            Ipv4Step::RemoveGateway(gw) => {
                delete_default_routes(if_index, gw, true)?;
                Ok(false)
            }
            // The persistent route always goes; the active one only when
            // `RealNet` decided the lease does not use it.
            Ipv4Step::ForgetGateway { gateway, active } => {
                delete_default_routes(if_index, gateway, active)?;
                Ok(false)
            }
        }
    }

    /// The interface's `NameServer` registry value (`REG_SZ`, servers
    /// separated by commas or spaces); empty if absent.
    fn static_dns_v4(&self, a: AdapterGuid) -> BResult<Vec<IpAddr>> {
        Ok(tcpip_value(a, "NameServer")?
            .map(|data| parse_name_servers(&reg_string(&data)))
            .unwrap_or_default())
    }

    fn device_problem(&self, a: AdapterGuid) -> BResult<Option<DeviceState>> {
        let Some((_set, data)) = find_device(a)? else {
            return Ok(None);
        };
        let (mut status, mut problem) = (0u32, 0u32);
        // SAFETY: valid out pointers and a device instance from the list.
        let cr = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) };
        // A device that is not present has no devnode status.
        Ok(Some(if cr == CR_SUCCESS {
            DeviceState::Present(problem)
        } else {
            DeviceState::NotPresent
        }))
    }

    /// `DIF_PROPERTYCHANGE` as devcon does it: disable for the current
    /// hardware profile; enable globally (best effort) and for the current
    /// profile.
    fn set_device(&mut self, a: AdapterGuid, enable: bool) -> BResult<bool> {
        let (set, data) = find_device(a)?.ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        let scopes: &[u32] = if enable {
            &[DICS_FLAG_GLOBAL, DICS_FLAG_CONFIGSPECIFIC]
        } else {
            &[DICS_FLAG_CONFIGSPECIFIC]
        };
        for (i, &scope) in scopes.iter().enumerate() {
            let params = SP_PROPCHANGE_PARAMS {
                ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                    cbSize: size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                    InstallFunction: DIF_PROPERTYCHANGE,
                },
                StateChange: if enable { DICS_ENABLE } else { DICS_DISABLE },
                Scope: scope,
                HwProfile: 0,
            };
            // SAFETY: `params` starts with its header and is sized exactly.
            let ok = unsafe {
                SetupDiSetClassInstallParamsW(
                    set.0,
                    &data,
                    &params.ClassInstallHeader,
                    size_of::<SP_PROPCHANGE_PARAMS>() as u32,
                )
            }
            .as_bool()
                // SAFETY: the device's install parameters were set above.
                && unsafe { SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set.0, &data) }.as_bool();
            let global_enable = enable && i == 0;
            if !ok && !global_enable {
                return Err(last_error());
            }
        }
        // SAFETY: zero is a valid bit pattern for this plain struct.
        let mut ip: SP_DEVINSTALL_PARAMS_W = unsafe { std::mem::zeroed() };
        ip.cbSize = size_of::<SP_DEVINSTALL_PARAMS_W>() as u32;
        // SAFETY: `ip` has its size set.
        let got = unsafe { SetupDiGetDeviceInstallParamsW(set.0, &data, &mut ip) }.as_bool();
        Ok(got && ip.Flags & (DI_NEEDRESTART | DI_NEEDREBOOT) != 0)
    }

    fn category(&self, n: NetworkId) -> BResult<Option<i32>> {
        let nlm = Nlm::open()?;
        match nlm.network(win_guid(&n.0)) {
            Ok(net) => Ok(Some(net.category()?)),
            Err(BackendError::Os(E_UNEXPECTED | HR_NOT_FOUND | ERROR_NOT_FOUND)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn set_category(&mut self, n: NetworkId, c: i32) -> BResult<()> {
        let nlm = Nlm::open()?;
        nlm.network(win_guid(&n.0))?.set_category(c)
    }

    fn wlan_get(&self, iface: Guid, name: &str) -> BResult<Option<(String, u32)>> {
        let h = Wlan::open()?;
        let g = win_guid(&iface);
        let n = wide(name);
        let mut xml = PWSTR::null();
        let (mut flags, mut access) = (0u32, 0u32);
        // SAFETY: valid in and out pointers; the XML is freed below.
        let r = unsafe {
            WlanGetProfile(
                h.0,
                &g,
                PCWSTR(n.as_ptr()),
                std::ptr::null(),
                &mut xml,
                &mut flags,
                &mut access,
            )
        };
        if r == ERROR_NOT_FOUND {
            return Ok(None);
        }
        werr32(r)?;
        let text = pwstr_required(xml);
        if !xml.is_null() {
            // SAFETY: the XML was allocated by WlanGetProfile.
            unsafe { WlanFreeMemory(xml.0.cast()) };
        }
        Ok(Some((text?, flags)))
    }

    fn wlan_delete(&mut self, iface: Guid, name: &str) -> BResult<()> {
        let h = Wlan::open()?;
        let g = win_guid(&iface);
        let n = wide(name);
        // SAFETY: valid pointers for the duration of the call.
        werr32(unsafe { WlanDeleteProfile(h.0, &g, PCWSTR(n.as_ptr()), std::ptr::null()) })
    }

    /// `WlanSetProfile` as an all-user profile (flags 0), never
    /// overwriting one that exists.
    fn wlan_set(&mut self, iface: Guid, xml: &str) -> BResult<()> {
        let h = Wlan::open()?;
        let g = win_guid(&iface);
        let x = wide(xml);
        let mut reason = 0u32;
        // SAFETY: valid pointers for the duration of the call.
        werr32(unsafe {
            WlanSetProfile(
                h.0,
                &g,
                0,
                PCWSTR(x.as_ptr()),
                PCWSTR::null(),
                false.into(),
                std::ptr::null(),
                &mut reason,
            )
        })
    }
}

/// # Safety
/// `sa` must be null or point to a valid `SOCKADDR` of the family it names.
unsafe fn sockaddr_ip(sa: *const SOCKADDR) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: not null, and the caller promises it is a valid SOCKADDR.
    let family = unsafe { (*sa).sa_family };
    if family == AF_INET {
        // SAFETY: AF_INET addresses are SOCKADDR_IN.
        let s = unsafe { &*(sa as *const SOCKADDR_IN) };
        // SAFETY: reading the plain integer view of the address union.
        let raw = unsafe { s.sin_addr.S_un.S_addr };
        Some(IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes())))
    } else if family == AF_INET6 {
        // SAFETY: AF_INET6 addresses are SOCKADDR_IN6.
        let s = unsafe { &*(sa as *const SOCKADDR_IN6) };
        // SAFETY: reading the byte view of the address union.
        let bytes = unsafe { s.sin6_addr.u.Byte };
        Some(IpAddr::V6(Ipv6Addr::from(bytes)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_sz_values_split() {
        let data: Vec<u8> = "192.0.2.1\u{0}198.51.100.1\u{0}\u{0}"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(parse_multi_sz(&data), vec!["192.0.2.1", "198.51.100.1"]);
        assert!(parse_multi_sz(&[]).is_empty());
    }

    #[test]
    fn guid_text_round_trip() {
        let g = Guid::from_u128(0x4d36e972_e325_11ce_bfc1_08002be10318);
        assert_eq!(
            guid_text(&win_guid(&g)),
            "{4D36E972-E325-11CE-BFC1-08002BE10318}"
        );
        assert_eq!(win_guid(&g), GUID_DEVCLASS_NET);
    }

    #[test]
    fn wmi_return_values() {
        assert_eq!(method_result(0), Ok(false));
        assert_eq!(method_result(1), Ok(true));
        assert_eq!(method_result(64), Err(BackendError::Unsupported));
        assert_eq!(method_result(70), Err(BackendError::Os(87)));
        assert_eq!(method_result(91), Err(BackendError::Os(5)));
        assert_eq!(method_result(99), Err(BackendError::Os(31)));
    }

    #[test]
    fn name_server_lists() {
        assert_eq!(parse_name_servers(""), Vec::<IpAddr>::new());
        assert_eq!(parse_name_servers("1.1.1.1,1.0.0.1").len(), 2);
        assert_eq!(parse_name_servers("2606:4700::1111 ::1").len(), 2);
        assert_eq!(parse_name_servers("1.1.1.1,nonsense").len(), 1);
    }

    /// Live, read only: every adapter the IP stack lists can be read the way
    /// the backend reads it, and its device found. Prints no addresses.
    #[test]
    fn live_reads() {
        let os = Win32Net;
        let w = Wmi::connect(r"ROOT\CIMV2").expect("wmi");
        let rows = w
            .query("SELECT SettingID FROM Win32_NetworkAdapterConfiguration WHERE IPEnabled=TRUE")
            .expect("query");
        assert!(!rows.is_empty());
        for r in rows {
            let id = r.string("SettingID").unwrap().unwrap();
            let hex: String = id.chars().filter(char::is_ascii_hexdigit).collect();
            let a = AdapterGuid(Guid::from_u128(u128::from_str_radix(&hex, 16).unwrap()));
            assert!(os.dns_read(a, IpFamily::V4).unwrap().is_some());
            assert!(os.dns_read(a, IpFamily::V6).unwrap().is_some());
            let raw = os.ipv4_read(a).unwrap().expect("ipv4");
            // Facts about this PC, reported, not asserted (a lease renewal or
            // a VPN adapter can make them false): a connected DHCP adapter
            // reads as plain DHCP (its gateways are the lease's), and the
            // DNS servers GetInterfaceDnsSettings reports are the registry's
            // own `NameServer`. Only whether they hold is printed, no values.
            let state = super::super::net::ipv4_state(&raw);
            assert!(!matches!(state, Err(BackendError::Os(_))), "{state:?}");
            if raw.connected && raw.dhcp {
                eprintln!(
                    "connected DHCP adapter reads as plain DHCP: {}; leased: {}; \
                     DhcpDefaultGateway present: {}; its DhcpIPAddress is the current \
                     lease: {}; route table read: {}",
                    state
                        == Ok(crate::backend::Ipv4State::Config(
                            op_proto::Ipv4Config::Dhcp
                        )),
                    raw.leased,
                    raw.lease_gateways.is_some(),
                    raw.lease_address.is_some() && raw.lease_value_address == raw.lease_address,
                    raw.routes.is_some(),
                );
                let named = raw.lease_gateways.clone().unwrap_or_default();
                for r in raw.routes.iter().flatten() {
                    eprintln!(
                        "  default route: DHCP origin {}, no lifetime {}, named by \
                         DhcpDefaultGateway {}",
                        r.dhcp_origin,
                        r.immortal,
                        named.contains(&r.gateway)
                    );
                }
            }
            let reported: Vec<IpAddr> = os
                .dns_read(a, IpFamily::V4)
                .unwrap()
                .unwrap()
                .iter()
                .map(|s| s.addr)
                .collect();
            eprintln!(
                "registry NameServer equals the reported IPv4 DNS list: {}",
                os.static_dns_v4(a).unwrap() == reported
            );
            assert!(os.device_problem(a).unwrap().is_some());
            assert!(adapter_config(&w, a).is_ok());
        }
        let unknown = AdapterGuid(Guid::from_u128(0x0bad0000_0000_4000_8000_000000000002));
        assert_eq!(os.dns_read(unknown, IpFamily::V4).unwrap(), None);
        assert_eq!(os.ipv4_read(unknown).unwrap(), None);
        assert_eq!(os.device_problem(unknown).unwrap(), None);
        let net = NetworkId(Guid::from_u128(0x0bad0000_0000_4000_8000_000000000003));
        assert_eq!(os.category(net).unwrap(), None);
    }
}
