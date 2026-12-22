//! The current user's proxy.
//!
//! Read: the per-user registry values (what Settings edits and WinINet
//! uses), which also keeps a remembered server while the proxy is off.
//! Write: `InternetSetOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION)`, which
//! updates the registry blob consistently and tells running apps, instead of
//! hand-editing the binary blob.
//!
//! SHIM: the `Win32_Networking_WinInet` feature is not enabled in `op-win`'s
//! `Cargo.toml` (the main session owns it), so the two WinINet calls and
//! their structs are declared here, linked with `raw-dylib`. When the feature
//! is added they can be replaced by the `windows` bindings.

use super::reg::{Key, wide};
use crate::network::*;
use std::ffi::c_void;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

const INTERNET_OPTION_REFRESH: u32 = 37;
const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;
const INTERNET_OPTION_PER_CONNECTION_OPTION: u32 = 75;

const INTERNET_PER_CONN_FLAGS: u32 = 1;
const INTERNET_PER_CONN_PROXY_SERVER: u32 = 2;
const INTERNET_PER_CONN_PROXY_BYPASS: u32 = 3;
const INTERNET_PER_CONN_AUTOCONFIG_URL: u32 = 4;

const PROXY_TYPE_DIRECT: u32 = 0x1;
const PROXY_TYPE_PROXY: u32 = 0x2;
const PROXY_TYPE_AUTO_PROXY_URL: u32 = 0x4;
const PROXY_TYPE_AUTO_DETECT: u32 = 0x8;

#[repr(C)]
#[derive(Clone, Copy)]
union OptionValue {
    dword: u32,
    string: *mut u16,
    filetime: [u32; 2],
}

#[repr(C)]
struct PerConnOption {
    option: u32,
    value: OptionValue,
}

#[repr(C)]
struct PerConnOptionList {
    size: u32,
    connection: *mut u16,
    count: u32,
    error: u32,
    options: *mut PerConnOption,
}

#[link(name = "wininet", kind = "raw-dylib")]
unsafe extern "system" {
    fn InternetSetOptionW(
        internet: *mut c_void,
        option: u32,
        buffer: *mut c_void,
        length: u32,
    ) -> i32;
    #[cfg(test)]
    fn InternetQueryOptionW(
        internet: *mut c_void,
        option: u32,
        buffer: *mut c_void,
        length: *mut u32,
    ) -> i32;
}

const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

/// Reads the per-user proxy from the registry.
pub(super) fn read_proxy() -> ProxyState {
    let mut s = ProxyState {
        auto_detect: true,
        ..ProxyState::default()
    };
    if let Some(k) = Key::open(HKEY_CURRENT_USER, INTERNET_SETTINGS) {
        s.use_manual = k.dword("ProxyEnable").unwrap_or(0) != 0;
        s.server = k.string("ProxyServer").unwrap_or_default();
        s.bypass = k.string("ProxyOverride").unwrap_or_default();
        s.pac_url = k.string("AutoConfigURL").unwrap_or_default();
        s.use_pac = !s.pac_url.is_empty();
        if let Some(c) = Key::open(
            HKEY_CURRENT_USER,
            &format!(r"{INTERNET_SETTINGS}\Connections"),
        ) && let Some(blob) = c.binary("DefaultConnectionSettings")
            && let Some((pac, auto)) = decode_connection_flags(&blob)
        {
            s.use_pac = pac;
            s.auto_detect = auto;
        }
    }
    // Group Policy "make proxy settings per-machine".
    s.policy_locked = Key::open(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Policies\Microsoft\Windows\CurrentVersion\Internet Settings",
    )
    .and_then(|k| k.dword("ProxySettingsPerUser"))
        == Some(0);
    s
}

/// The flags WinINet itself reports; used to check our struct layout and the
/// registry read against it.
#[cfg(test)]
pub(super) struct WininetFlags {
    pub manual: bool,
    pub pac: bool,
    pub auto_detect: bool,
}

/// Reads `INTERNET_PER_CONN_FLAGS` through WinINet. Read only.
#[cfg(test)]
pub(super) fn query_wininet() -> Option<WininetFlags> {
    let mut opt = PerConnOption {
        option: INTERNET_PER_CONN_FLAGS,
        value: OptionValue { dword: 0 },
    };
    let mut list = PerConnOptionList {
        size: std::mem::size_of::<PerConnOptionList>() as u32,
        connection: std::ptr::null_mut(),
        count: 1,
        error: 0,
        options: &mut opt,
    };
    let mut len = list.size;
    // SAFETY: `list` and `opt` are valid for the call, `len` is the size of
    // `list`; only a DWORD option is queried, so nothing needs freeing.
    let ok = unsafe {
        InternetQueryOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&mut list as *mut PerConnOptionList).cast(),
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: the FLAGS option holds a DWORD.
    let f = unsafe { opt.value.dword };
    Some(WininetFlags {
        manual: f & PROXY_TYPE_PROXY != 0,
        pac: f & PROXY_TYPE_AUTO_PROXY_URL != 0,
        auto_detect: f & PROXY_TYPE_AUTO_DETECT != 0,
    })
}

/// Writes the per-user proxy and returns the previous state. NOT exercised in
/// development: it changes the real proxy.
pub(super) fn write_proxy(new: &ProxyState) -> Result<ProxyState, NetError> {
    new.validate()?;
    let previous = read_proxy();

    let mut flags = PROXY_TYPE_DIRECT;
    if new.use_manual {
        flags |= PROXY_TYPE_PROXY;
    }
    if new.use_pac {
        flags |= PROXY_TYPE_AUTO_PROXY_URL;
    }
    if new.auto_detect {
        flags |= PROXY_TYPE_AUTO_DETECT;
    }
    // Kept alive until after the call.
    let mut server = wide(&new.server);
    let mut bypass = wide(&new.bypass);
    let mut pac = wide(&new.pac_url);
    let mut options = [
        PerConnOption {
            option: INTERNET_PER_CONN_FLAGS,
            value: OptionValue { dword: flags },
        },
        PerConnOption {
            option: INTERNET_PER_CONN_PROXY_SERVER,
            value: OptionValue {
                string: server.as_mut_ptr(),
            },
        },
        PerConnOption {
            option: INTERNET_PER_CONN_PROXY_BYPASS,
            value: OptionValue {
                string: bypass.as_mut_ptr(),
            },
        },
        PerConnOption {
            option: INTERNET_PER_CONN_AUTOCONFIG_URL,
            value: OptionValue {
                string: pac.as_mut_ptr(),
            },
        },
    ];
    let mut list = PerConnOptionList {
        size: std::mem::size_of::<PerConnOptionList>() as u32,
        connection: std::ptr::null_mut(), // the LAN settings
        count: options.len() as u32,
        error: 0,
        options: options.as_mut_ptr(),
    };
    // SAFETY: `list` points at `options`, whose strings are NUL-terminated
    // buffers that outlive the call; WinINet copies what it needs.
    let ok = unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&mut list as *mut PerConnOptionList).cast(),
            list.size,
        )
    };
    if ok == 0 {
        // SAFETY: reads the calling thread's last error.
        let code = unsafe { GetLastError() }.0;
        return Err(if code == 5 {
            NetError::AccessDenied("the proxy settings are locked".into())
        } else {
            NetError::Os(Error::new(
                "set the proxy",
                format!("InternetSetOptionW failed with {code}"),
            ))
        });
    }
    // Tell running apps to re-read the settings.
    for option in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
        // SAFETY: these two options take no buffer.
        let _ =
            unsafe { InternetSetOptionW(std::ptr::null_mut(), option, std::ptr::null_mut(), 0) };
    }
    Ok(previous)
}
