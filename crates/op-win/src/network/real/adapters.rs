//! Adapter inventory: `GetAdaptersAddresses` for the IP side, SetupAPI and
//! the registry for the "does Windows show this adapter" side. Collecting
//! is here; the join is the pure `merge_adapters`.

use super::reg::{Key, utf16_until_nul};
use crate::network::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DEVNODE_STATUS_FLAGS, CM_Get_DevNode_Status, CM_PROB, CR_SUCCESS, DICS_FLAG_GLOBAL,
    DIREG_DRV, HDEVINFO, SETUP_DI_GET_CLASS_DEVS_FLAGS, SETUP_DI_REGISTRY_PROPERTY,
    SP_DEVINFO_DATA, SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
    SetupDiOpenDevRegKey,
};
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GAA_FLAG_INCLUDE_ALL_INTERFACES, GAA_FLAG_INCLUDE_GATEWAYS,
    GAA_FLAG_INCLUDE_PREFIX, GetAdaptersAddresses, GetIpForwardTable2, IP_ADAPTER_ADDRESSES_LH,
    MIB_IPFORWARD_TABLE2,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, NlroDHCP, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_READ};
use windows::core::{GUID, PCWSTR, PWSTR};

/// `{4d36e972-e325-11ce-bfc1-08002be10318}`, the Net setup class.
const GUID_DEVCLASS_NET: GUID = GUID::from_u128(0x4d36e972_e325_11ce_bfc1_08002be10318);

pub(super) fn read_adapters() -> Result<Vec<AdapterInfo>, NetError> {
    let rows = ip_rows()?;
    // If SetupAPI fails the heuristic filter still gives a usable list.
    let nodes = dev_nodes();
    Ok(merge_adapters(rows, nodes.as_deref()))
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

fn pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a non-null PWSTR from the adapter table is NUL-terminated.
    unsafe { p.to_string().unwrap_or_default() }
}

fn address_origin(prefix_origin: i32, suffix_origin: i32) -> AddressOrigin {
    match (prefix_origin, suffix_origin) {
        (1, _) | (_, 1) => AddressOrigin::Manual,
        (3, _) | (_, 3) => AddressOrigin::Dhcp,
        (4, _) => AddressOrigin::Router,
        (2, _) => AddressOrigin::WellKnown,
        _ => AddressOrigin::Other,
    }
}

fn ip_rows() -> Result<Vec<RawAdapter>, NetError> {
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
        if r != NO_ERROR.0 {
            return Err(NetError::Os(Error::new(
                "list network adapters",
                format!("GetAdaptersAddresses returned {r}"),
            )));
        }
        break;
    }
    let routes = default_routes4();
    let mut out = Vec::new();
    let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: the list was filled by GetAdaptersAddresses into `buf`, which
    // stays alive and unmodified while it is walked; every pointer followed
    // is either null or points inside that buffer.
    unsafe {
        while !p.is_null() {
            let a = &*p;
            p = a.Next;
            let Some(id) = Guid::parse(&a.AdapterName.to_string().unwrap_or_default()) else {
                continue;
            };
            let mut addresses = Vec::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                if let Some(addr) = sockaddr_ip((*u).Address.lpSockaddr) {
                    addresses.push(IpEntry {
                        addr,
                        prefix: (*u).OnLinkPrefixLength,
                        origin: address_origin((*u).PrefixOrigin.0, (*u).SuffixOrigin.0),
                    });
                }
                u = (*u).Next;
            }
            let mut gateways = Vec::new();
            let mut g = a.FirstGatewayAddress;
            while !g.is_null() {
                if let Some(ip) = sockaddr_ip((*g).Address.lpSockaddr) {
                    gateways.push(ip);
                }
                g = (*g).Next;
            }
            let mut dns_servers = Vec::new();
            let mut d = a.FirstDnsServerAddress;
            while !d.is_null() {
                if let Some(ip) = sockaddr_ip((*d).Address.lpSockaddr) {
                    dns_servers.push(ip);
                }
                d = (*d).Next;
            }
            let mac_len = (a.PhysicalAddressLength as usize).min(a.PhysicalAddress.len());
            let dhcp4 = a.Anonymous2.Flags & 0x4 != 0;
            let if_index = a.Anonymous1.Anonymous.IfIndex;
            let (lease_gateways, lease_value_address) = if dhcp4 {
                lease_values(&id)
            } else {
                (None, None)
            };
            out.push(RawAdapter {
                id,
                friendly_name: pwstr(a.FriendlyName),
                description: pwstr(a.Description),
                if_index,
                if_type: a.IfType,
                oper_status: a.OperStatus.0,
                transmit_bps: a.TransmitLinkSpeed,
                receive_bps: a.ReceiveLinkSpeed,
                mac: a.PhysicalAddress[..mac_len].to_vec(),
                addresses,
                gateways,
                dns_servers,
                dhcp4,
                dhcp4_server: sockaddr_ip(a.Dhcpv4Server.lpSockaddr),
                dns_suffix: pwstr(a.DnsSuffix),
                mtu: a.Mtu,
                default_routes4: routes.as_ref().map(|all| {
                    all.iter()
                        .filter(|(i, _)| *i == if_index)
                        .map(|(_, r)| *r)
                        .collect()
                }),
                lease_gateways,
                lease_value_address,
            });
        }
    }
    Ok(out)
}

/// Owns a SetupAPI device list.
struct DevInfoSet(HDEVINFO);

impl Drop for DevInfoSet {
    fn drop(&mut self) {
        // SAFETY: the list came from SetupDiGetClassDevsW and is destroyed once.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn device_string(
    set: &DevInfoSet,
    data: &SP_DEVINFO_DATA,
    prop: SETUP_DI_REGISTRY_PROPERTY,
) -> String {
    let mut buf = vec![0u8; 1024];
    let mut required = 0u32;
    // SAFETY: `buf` is a valid output buffer; `data` belongs to `set`.
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set.0,
            data,
            prop,
            None,
            Some(&mut buf),
            Some(&mut required),
        )
    };
    if ok.is_err() {
        return String::new();
    }
    let units: Vec<u16> = buf[..(required as usize).min(buf.len())]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    utf16_until_nul(&units)
}

/// The Net-class devices, or `None` if SetupAPI is unavailable.
fn dev_nodes() -> Option<Vec<DevNode>> {
    // SAFETY: the class GUID is a valid constant; no enumerator or window.
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_NET),
            PCWSTR::null(),
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
        )
    }
    .ok()?;
    let set = DevInfoSet(set);
    let mut out = Vec::new();
    let mut index = 0;
    loop {
        let mut data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `data` has its size set; `set` is a live device list.
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) }.is_err() {
            break;
        }
        index += 1;

        let mut description = device_string(&set, &data, SPDRP_FRIENDLYNAME);
        if description.is_empty() {
            description = device_string(&set, &data, SPDRP_DEVICEDESC);
        }
        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        // SAFETY: valid out pointers and a device instance from the list.
        let cr = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) };
        let problem = (cr == CR_SUCCESS).then_some(problem.0);

        // SAFETY: `set` and `data` are valid; the key is wrapped for closing.
        let key = unsafe {
            SetupDiOpenDevRegKey(set.0, &data, DICS_FLAG_GLOBAL.0, 0, DIREG_DRV, KEY_READ.0)
        };
        let Ok(key) = key else { continue };
        let key = Key::from_raw(key);
        let Some(id) = key.string("NetCfgInstanceId").and_then(|s| Guid::parse(&s)) else {
            continue;
        };
        out.push(DevNode {
            description,
            connection_name: connection_name(&id),
            characteristics: key.dword("Characteristics").unwrap_or(0),
            problem,
            id,
        });
    }
    Some(out)
}

/// Every IPv4 default route with a gateway, by interface index
/// (`GetIpForwardTable2`, read-only).
fn default_routes4() -> Option<Vec<(u32, DefaultRoute4)>> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: an out pointer; on success the table is freed below.
    if unsafe { GetIpForwardTable2(AF_INET, &mut table) }.0 != 0 {
        return None;
    }
    let mut out = Vec::new();
    // SAFETY: the table holds `NumEntries` rows after its header, and stays
    // valid until `FreeMibTable`.
    unsafe {
        let n = (*table).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), n);
        for r in rows {
            if r.DestinationPrefix.PrefixLength != 0 {
                continue;
            }
            let hop = std::ptr::from_ref(&r.NextHop).cast::<SOCKADDR>();
            if let Some(IpAddr::V4(gateway)) = sockaddr_ip(hop)
                && !gateway.is_unspecified()
            {
                out.push((
                    r.InterfaceIndex,
                    DefaultRoute4 {
                        gateway,
                        dhcp_origin: r.Origin == NlroDHCP,
                        immortal: r.Immortal || r.ValidLifetime == u32::MAX,
                    },
                ));
            }
        }
        FreeMibTable(table.cast());
    }
    Some(out)
}

/// The interface's `DhcpDefaultGateway` (`None` if absent) and
/// `DhcpIPAddress` values.
fn lease_values(id: &Guid) -> (Option<Vec<Ipv4Addr>>, Option<Ipv4Addr>) {
    let path = format!(r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{id}");
    let Some(key) = Key::open(HKEY_LOCAL_MACHINE, &path) else {
        return (None, None);
    };
    let gateways = key.raw("DhcpDefaultGateway").map(|(_, data)| {
        let units: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        units
            .split(|&c| c == 0)
            .filter_map(|s| String::from_utf16_lossy(s).trim().parse().ok())
            .collect()
    });
    let address = key
        .string("DhcpIPAddress")
        .and_then(|s| s.trim().parse().ok());
    (gateways, address)
}

/// The name Network Connections shows for an adapter.
fn connection_name(id: &Guid) -> Option<String> {
    let path = format!(
        r"SYSTEM\CurrentControlSet\Control\Network\{{4D36E972-E325-11CE-BFC1-08002BE10318}}\{id}\Connection"
    );
    Key::open(HKEY_LOCAL_MACHINE, &path)?
        .string("Name")
        .filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only. Shows that the inputs of the leftover-route signal are
    /// really read (a failed read would also mean "no leftover"). Presence
    /// only: no names or addresses.
    #[test]
    fn live_lease_inputs_are_read() {
        for r in ip_rows().expect("adapter rows") {
            if r.oper_status != 1 || !r.dhcp4 {
                continue;
            }
            let leased = r.addresses.iter().find_map(|a| match a.addr {
                IpAddr::V4(v) if a.origin == AddressOrigin::Dhcp => Some(v),
                _ => None,
            });
            eprintln!(
                "up DHCP row: route table read {}, default routes {}, leased {}, \
                 DhcpDefaultGateway present {}, its DhcpIPAddress is the lease {}",
                r.default_routes4.is_some(),
                r.default_routes4.as_ref().map_or(0, Vec::len),
                leased.is_some(),
                r.lease_gateways.is_some(),
                leased.is_some() && r.lease_value_address == leased,
            );
        }
    }
}
