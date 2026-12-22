//! Saved Wi-Fi networks through Native Wifi (`wlanapi`).
//!
//! Listing is read only. Connect and delete are real and run in the UI
//! process: Native Wifi guards them with an ACL on the profile, not with
//! "administrator", and `granted_access` from `WlanGetProfile` says up front
//! whether this user may delete. Neither is exercised during development.

use super::reg::utf16_until_nul;
use crate::network::*;
use std::ffi::c_void;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_CONNECTION_ATTRIBUTES, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    WLAN_PROFILE_INFO_LIST, WlanCloseHandle, WlanConnect, WlanDeleteProfile, WlanEnumInterfaces,
    WlanFreeMemory, WlanGetProfile, WlanGetProfileList, WlanOpenHandle, WlanQueryInterface,
    dot11_BSS_type_any, wlan_connection_mode_profile, wlan_intf_opcode_current_connection,
};
use windows::core::{GUID, PCWSTR, PWSTR};

const DELETE_ACCESS: u32 = 0x0001_0000;
const PROFILE_GROUP_POLICY: u32 = 0x1;
const PROFILE_USER: u32 = 0x2;
const ERROR_ACCESS_DENIED: u32 = 5;
const WLAN_CONNECTED: i32 = 1;

/// An open Native Wifi client handle.
struct Client(HANDLE);

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: the handle came from WlanOpenHandle and is closed once.
        let _ = unsafe { WlanCloseHandle(self.0, None) };
    }
}

fn guid_text(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn os_error(what: &'static str, code: u32) -> NetError {
    if code == ERROR_ACCESS_DENIED {
        NetError::AccessDenied("this Wi-Fi network is protected".into())
    } else {
        NetError::Os(Error::new(what, format!("Windows error {code}")))
    }
}

/// `Ok(None)` when the PC has no Wi-Fi service or adapter.
fn open() -> Result<Option<Client>, NetError> {
    let mut negotiated = 0u32;
    let mut handle = HANDLE::default();
    // SAFETY: valid out pointers; reserved is None.
    let rc = unsafe { WlanOpenHandle(2, None, &mut negotiated, &mut handle) };
    match rc {
        0 => Ok(Some(Client(handle))),
        // ERROR_SERVICE_NOT_ACTIVE, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_NOT_SUPPORTED:
        // there is simply no Wi-Fi here.
        1062 | 1060 | 50 => Ok(None),
        other => Err(os_error("open Wi-Fi", other)),
    }
}

struct Interface {
    id: GUID,
    connected_profile: Option<String>,
}

fn interfaces(c: &Client) -> Result<Vec<Interface>, NetError> {
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    // SAFETY: valid handle and out pointer; the list is freed below.
    let rc = unsafe { WlanEnumInterfaces(c.0, None, &mut list) };
    if rc != 0 || list.is_null() {
        return Err(os_error("list Wi-Fi adapters", rc));
    }
    let mut out = Vec::new();
    // SAFETY: the list has `dwNumberOfItems` entries.
    let items = unsafe {
        std::slice::from_raw_parts(
            (*list).InterfaceInfo.as_ptr(),
            (*list).dwNumberOfItems as usize,
        )
    };
    for i in items {
        let connected_profile = if i.isState.0 == WLAN_CONNECTED {
            current_profile(c, &i.InterfaceGuid)
        } else {
            None
        };
        out.push(Interface {
            id: i.InterfaceGuid,
            connected_profile,
        });
    }
    // SAFETY: allocated by WlanEnumInterfaces.
    unsafe { WlanFreeMemory(list as *const c_void) };
    Ok(out)
}

fn current_profile(c: &Client, iface: &GUID) -> Option<String> {
    let mut size = 0u32;
    let mut data: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid out pointers; the buffer is freed below.
    let rc = unsafe {
        WlanQueryInterface(
            c.0,
            iface,
            wlan_intf_opcode_current_connection,
            None,
            &mut size,
            &mut data,
            None,
        )
    };
    if rc != 0 || data.is_null() {
        return None;
    }
    // SAFETY: this opcode returns a WLAN_CONNECTION_ATTRIBUTES.
    let name =
        unsafe { utf16_until_nul(&(*(data as *const WLAN_CONNECTION_ATTRIBUTES)).strProfileName) };
    // SAFETY: allocated by WlanQueryInterface.
    unsafe { WlanFreeMemory(data as *const c_void) };
    Some(name).filter(|n| !n.is_empty())
}

struct Entry {
    name: String,
    flags: u32,
}

fn profile_entries(c: &Client, iface: &GUID) -> Vec<Entry> {
    let mut list: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
    // SAFETY: valid handle, interface GUID and out pointer.
    let rc = unsafe { WlanGetProfileList(c.0, iface, None, &mut list) };
    if rc != 0 || list.is_null() {
        return Vec::new();
    }
    // SAFETY: the list has `dwNumberOfItems` entries.
    let items = unsafe {
        std::slice::from_raw_parts(
            (*list).ProfileInfo.as_ptr(),
            (*list).dwNumberOfItems as usize,
        )
    };
    let out = items
        .iter()
        .map(|p| Entry {
            name: utf16_until_nul(&p.strProfileName),
            flags: p.dwFlags,
        })
        .collect();
    // SAFETY: allocated by WlanGetProfileList.
    unsafe { WlanFreeMemory(list as *const c_void) };
    out
}

/// The profile XML (without the plaintext key) and the access this user has.
fn profile_xml(c: &Client, iface: &GUID, name: &str) -> Option<(String, u32)> {
    let n = super::reg::wide(name);
    let mut xml = PWSTR::null();
    let mut flags = 0u32;
    let mut granted = 0u32;
    // SAFETY: `n` is NUL-terminated; out pointers valid; the XML is freed below.
    let rc = unsafe {
        WlanGetProfile(
            c.0,
            iface,
            PCWSTR(n.as_ptr()),
            None,
            &mut xml,
            Some(&mut flags),
            Some(&mut granted),
        )
    };
    if rc != 0 || xml.is_null() {
        return None;
    }
    // SAFETY: a non-null PWSTR returned by WlanGetProfile.
    let text = unsafe { xml.to_string().unwrap_or_default() };
    // SAFETY: allocated by WlanGetProfile.
    unsafe { WlanFreeMemory(xml.0 as *const c_void) };
    Some((text, granted))
}

pub(super) fn list_profiles() -> Result<Vec<WifiProfile>, NetError> {
    let Some(c) = open()? else {
        return Ok(Vec::new());
    };
    let mut out: Vec<WifiProfile> = Vec::new();
    for iface in interfaces(&c)? {
        let iface_guid = Guid::parse(&guid_text(&iface.id));
        for e in profile_entries(&c, &iface.id) {
            let (secured, granted) = profile_xml(&c, &iface.id, &e.name)
                .map(|(x, g)| (wifi_xml_is_secured(&x), g))
                .unwrap_or((true, 0));
            let group_policy = e.flags & PROFILE_GROUP_POLICY != 0;
            let can_delete = !group_policy && granted & DELETE_ACCESS != 0;
            let connected = iface.connected_profile.as_deref() == Some(e.name.as_str());
            match out.iter_mut().find(|p| p.name == e.name) {
                Some(p) => {
                    p.interfaces.extend(iface_guid.clone());
                    p.per_user |= e.flags & PROFILE_USER != 0;
                    p.group_policy |= group_policy;
                    p.can_delete &= can_delete;
                    p.connected |= connected;
                }
                None => out.push(WifiProfile {
                    name: e.name,
                    interfaces: iface_guid.clone().into_iter().collect(),
                    per_user: e.flags & PROFILE_USER != 0,
                    group_policy,
                    can_delete,
                    secured,
                    connected,
                }),
            }
        }
    }
    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

/// Connects through the first interface that has the profile. NOT exercised
/// in development.
pub(super) fn connect(name: &str) -> Result<(), NetError> {
    let Some(c) = open()? else {
        return Err(NetError::NotFound("This PC has no Wi-Fi.".into()));
    };
    let wide_name = super::reg::wide(name);
    for iface in interfaces(&c)? {
        if !profile_entries(&c, &iface.id)
            .iter()
            .any(|e| e.name == name)
        {
            continue;
        }
        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: PCWSTR(wide_name.as_ptr()),
            pDot11Ssid: std::ptr::null_mut(),
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_any,
            dwFlags: 0,
        };
        // SAFETY: `params` and the profile name outlive the call; the connect is asynchronous.
        let rc = unsafe { WlanConnect(c.0, &iface.id, &params, None) };
        return if rc == 0 {
            Ok(())
        } else {
            Err(os_error("connect to Wi-Fi", rc))
        };
    }
    Err(NetError::NotFound(
        "That Wi-Fi network is no longer saved.".into(),
    ))
}

/// Deletes the profile from every interface that holds it, keeping its XML
/// (key material stays machine-bound ciphertext). NOT exercised in
/// development.
pub(super) fn delete(name: &str) -> Result<WifiBackup, NetError> {
    let Some(c) = open()? else {
        return Err(NetError::NotFound("This PC has no Wi-Fi.".into()));
    };
    let wide_name = super::reg::wide(name);
    let mut backup = WifiBackup {
        name: name.to_string(),
        xml_by_interface: Vec::new(),
    };
    for iface in interfaces(&c)? {
        let Some(entry) = profile_entries(&c, &iface.id)
            .into_iter()
            .find(|e| e.name == name)
        else {
            continue;
        };
        if entry.flags & PROFILE_GROUP_POLICY != 0 {
            return Err(NetError::AccessDenied(
                "this network was set up by your organisation".into(),
            ));
        }
        let xml = profile_xml(&c, &iface.id, name);
        // SAFETY: valid handle, interface and NUL-terminated profile name.
        let rc = unsafe { WlanDeleteProfile(c.0, &iface.id, PCWSTR(wide_name.as_ptr()), None) };
        if rc != 0 {
            return Err(os_error("delete the Wi-Fi network", rc));
        }
        if let (Some((x, _)), Some(g)) = (xml, Guid::parse(&guid_text(&iface.id))) {
            backup.xml_by_interface.push((g, x));
        }
    }
    if backup.xml_by_interface.is_empty() {
        return Err(NetError::NotFound(
            "That Wi-Fi network is no longer saved.".into(),
        ));
    }
    Ok(backup)
}
