//! **Undocumented.** Setting the default audio device.
//!
//! Windows has no public API for this. Settings and every third-party audio
//! switcher call `IPolicyConfig::SetDefaultEndpoint` on the `PolicyConfigClient`
//! COM class. Neither the interface nor the class is in the SDK or the
//! `windows` crate, so the interface is declared here by hand with its exact
//! vtable (the layout has been stable since Windows 7 but is not a contract).
//!
//! This module is isolated on purpose:
//!
//! * the only entry point is [`set_default_endpoint`];
//! * callers must check `Unverified::AudioDefault.enabled()` first (the
//!   real backend does), so on a default install this code never runs;
//! * if the call fails, the page degrades to a link to the Windows Sound page.
//!
//! The vtable below was **not verified on hardware** in development, and this
//! function was never called. The class id is registered on the probe PC; the
//! interface id has no `Interface` registry entry, which is normal.
//!
//! The `windows` crate's `interface` macro needs `windows-core` as a direct
//! dependency, which this crate does not have, so the call goes through the
//! raw vtable instead.

use crate::Error;
use std::ffi::c_void;
use windows::Win32::Media::Audio::ERole;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR};

/// `PolicyConfigClient`.
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// `IPolicyConfig`.
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

/// The `IPolicyConfig` vtable (Windows 7 and later layout): `IUnknown`'s
/// three slots, ten methods we never call (`GetMixFormat` through
/// `SetPropertyValue`), then `SetDefaultEndpoint`.
#[repr(C)]
struct PolicyConfigVtbl {
    unknown: [usize; 3],
    unused: [usize; 10],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
}

/// Sets the default endpoint for each of `roles`. **Never run in
/// development.** COM must be initialised on the calling thread.
pub(crate) fn set_default_endpoint(device_id: &str, roles: &[ERole]) -> Result<(), Error> {
    let w: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: standard in-proc creation of the class that implements the
    // interface described above.
    let unk: IUnknown = unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) }
        .map_err(|e| Error::win("open the audio policy service", e))?;
    let mut raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: QueryInterface with a valid IID and out pointer.
    unsafe { unk.query(&IID_POLICY_CONFIG, &mut raw) }
        .ok()
        .map_err(|e| Error::win("open the audio policy service", e))?;
    // SAFETY: `raw` is the owned interface pointer QueryInterface returned;
    // wrapping it releases that reference when `obj` is dropped.
    let obj = unsafe { IUnknown::from_raw(raw) };
    // SAFETY: a COM object's first word points at its vtable.
    let vtbl = unsafe { *(obj.as_raw() as *const *const PolicyConfigVtbl) };
    for role in roles {
        // SAFETY: `w` is NUL-terminated and outlives the call; the slot is
        // `SetDefaultEndpoint(PCWSTR, ERole)` in the layout declared above.
        let hr = unsafe { ((*vtbl).set_default_endpoint)(obj.as_raw(), PCWSTR(w.as_ptr()), *role) };
        if hr.is_err() {
            return Err(Error::win(
                "set the default device",
                windows::core::Error::from(hr),
            ));
        }
    }
    Ok(())
}
