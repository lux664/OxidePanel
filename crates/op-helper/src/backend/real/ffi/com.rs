//! LOCAL SHIM (`Win32_System_Wmi`, `Win32_Networking_NetworkListManager`,
//! `Win32_System_Variant`, `Win32_System_Ole`): the few COM interfaces and
//! OLE automation calls the network backend uses. See the module above.
//!
//! `#[windows::core::interface]` cannot be used here: the macro expands to
//! `::windows_core::...` paths, and op-helper depends on `windows`, not on
//! `windows-core`. So each interface is a `#[repr(transparent)]` wrapper
//! over `IUnknown` with a hand-written vtable, copied slot for slot from the
//! crate; slots the backend never calls are `usize` placeholders (every slot
//! is one pointer wide, so the layout is the same). Offsets are pinned by
//! tests.

use std::ffi::c_void;

use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR};

macro_rules! com_interface {
    ($name:ident, $vtbl:ident, $iid:literal) => {
        #[repr(transparent)]
        #[derive(Clone, PartialEq, Eq, Debug)]
        pub struct $name(pub IUnknown);
        // SAFETY: the vtable type mirrors the interface's real vtable and the
        // IID is the interface's documented IID.
        unsafe impl windows::core::Interface for $name {
            type Vtable = $vtbl;
            const IID: GUID = GUID::from_u128($iid);
        }
    };
}

type This = *mut c_void;

// ---------------------------------------------------------------- WMI

/// `CLSID_WbemLocator`.
pub const WbemLocator: GUID = GUID::from_u128(0x4590f811_1d3a_11d0_891f_00aa004b2e24);

/// `WBEM_FLAG_RETURN_IMMEDIATELY | WBEM_FLAG_FORWARD_ONLY`.
pub const WBEM_FLAG_FORWARD_IMMEDIATE: i32 = 0x10 | 0x20;
/// `WBEM_INFINITE`.
pub const WBEM_INFINITE: i32 = -1;
/// `WBEM_S_FALSE`: the enumeration is finished.
pub const WBEM_S_FALSE: HRESULT = HRESULT(1);

com_interface!(
    IWbemLocator,
    IWbemLocator_Vtbl,
    0xdc12a687_737f_11cf_884d_00aa004b2e24
);
#[repr(C)]
pub struct IWbemLocator_Vtbl {
    pub base__: IUnknown_Vtbl,
    /// (namespace BSTR, user, password, locale, flags, authority, ctx, out services)
    pub ConnectServer: unsafe extern "system" fn(
        This,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        i32,
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
}

com_interface!(
    IWbemServices,
    IWbemServices_Vtbl,
    0x9556dc99_828c_11cf_a37e_00aa003240c7
);
#[repr(C)]
pub struct IWbemServices_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub OpenNamespace: usize,
    pub CancelAsyncCall: usize,
    pub QueryObjectSink: usize,
    /// (path BSTR, flags, ctx, out object, out call result)
    pub GetObject: unsafe extern "system" fn(
        This,
        *mut c_void,
        i32,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
    pub GetObjectAsync: usize,
    pub PutClass: usize,
    pub PutClassAsync: usize,
    pub DeleteClass: usize,
    pub DeleteClassAsync: usize,
    pub CreateClassEnum: usize,
    pub CreateClassEnumAsync: usize,
    pub PutInstance: usize,
    pub PutInstanceAsync: usize,
    /// (path BSTR, flags, ctx, out call result)
    pub DeleteInstance:
        unsafe extern "system" fn(This, *mut c_void, i32, *mut c_void, *mut *mut c_void) -> HRESULT,
    pub DeleteInstanceAsync: usize,
    pub CreateInstanceEnum: usize,
    pub CreateInstanceEnumAsync: usize,
    /// (language BSTR, query BSTR, flags, ctx, out enumerator)
    pub ExecQuery: unsafe extern "system" fn(
        This,
        *mut c_void,
        *mut c_void,
        i32,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
    pub ExecQueryAsync: usize,
    pub ExecNotificationQuery: usize,
    pub ExecNotificationQueryAsync: usize,
    /// (object path BSTR, method BSTR, flags, ctx, in params, out params,
    /// out call result)
    pub ExecMethod: unsafe extern "system" fn(
        This,
        *mut c_void,
        *mut c_void,
        i32,
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
    pub ExecMethodAsync: usize,
}

com_interface!(
    IEnumWbemClassObject,
    IEnumWbemClassObject_Vtbl,
    0x027947e1_d731_11ce_a357_000000000001
);
#[repr(C)]
pub struct IEnumWbemClassObject_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub Reset: usize,
    /// (timeout, count, out objects, out returned)
    pub Next: unsafe extern "system" fn(This, i32, u32, *mut *mut c_void, *mut u32) -> HRESULT,
    pub NextAsync: usize,
    pub Clone: usize,
    pub Skip: usize,
}

com_interface!(
    IWbemClassObject,
    IWbemClassObject_Vtbl,
    0xdc12a681_737f_11cf_884d_00aa004b2e24
);
#[repr(C)]
pub struct IWbemClassObject_Vtbl {
    pub base__: IUnknown_Vtbl,
    pub GetQualifierSet: usize,
    /// (name, flags, out value, out CIM type, out flavor)
    pub Get:
        unsafe extern "system" fn(This, PCWSTR, i32, *mut VARIANT, *mut i32, *mut i32) -> HRESULT,
    /// (name, flags, value, CIM type)
    pub Put: unsafe extern "system" fn(This, PCWSTR, i32, *const VARIANT, i32) -> HRESULT,
    pub Delete: usize,
    pub GetNames: usize,
    pub BeginEnumeration: usize,
    pub Next: usize,
    pub EndEnumeration: usize,
    pub GetPropertyQualifierSet: usize,
    pub Clone: usize,
    pub GetObjectText: usize,
    pub SpawnDerivedClass: usize,
    /// (flags, out instance)
    pub SpawnInstance: unsafe extern "system" fn(This, i32, *mut *mut c_void) -> HRESULT,
    pub CompareTo: usize,
    pub GetPropertyOrigin: usize,
    pub InheritsFrom: usize,
    /// (name, flags, out in-signature, out out-signature)
    pub GetMethod:
        unsafe extern "system" fn(This, PCWSTR, i32, *mut *mut c_void, *mut *mut c_void) -> HRESULT,
    pub PutMethod: usize,
    pub DeleteMethod: usize,
    pub BeginMethodEnumeration: usize,
    pub NextMethod: usize,
    pub EndMethodEnumeration: usize,
    pub GetMethodQualifierSet: usize,
    pub GetMethodOrigin: usize,
}

// ---------------------------------------------------------------- NetworkListManager

/// `CLSID_NetworkListManager`.
pub const NetworkListManager: GUID = GUID::from_u128(0xdcb00c01_570f_4a9b_8d69_199fdba5723b);

/// `IDispatch`'s four methods after `IUnknown`; never called here.
#[repr(C)]
pub struct IDispatch_Slots {
    pub base__: IUnknown_Vtbl,
    pub GetTypeInfoCount: usize,
    pub GetTypeInfo: usize,
    pub GetIDsOfNames: usize,
    pub Invoke: usize,
}

com_interface!(
    INetworkListManager,
    INetworkListManager_Vtbl,
    0xdcb00000_570f_4a9b_8d69_199fdba5723b
);
#[repr(C)]
pub struct INetworkListManager_Vtbl {
    pub base__: IDispatch_Slots,
    pub GetNetworks: usize,
    /// (network id, out network)
    pub GetNetwork: unsafe extern "system" fn(This, GUID, *mut *mut c_void) -> HRESULT,
    pub GetNetworkConnections: usize,
    pub GetNetworkConnection: usize,
    pub IsConnectedToInternet: usize,
    pub IsConnected: usize,
    pub GetConnectivity: usize,
    pub SetSimulatedProfileInfo: usize,
    pub ClearSimulatedProfileInfo: usize,
}

com_interface!(
    INetwork,
    INetwork_Vtbl,
    0xdcb00002_570f_4a9b_8d69_199fdba5723b
);
#[repr(C)]
pub struct INetwork_Vtbl {
    pub base__: IDispatch_Slots,
    pub GetName: usize,
    pub SetName: usize,
    pub GetDescription: usize,
    pub SetDescription: usize,
    pub GetNetworkId: unsafe extern "system" fn(This, *mut GUID) -> HRESULT,
    pub GetDomainType: usize,
    pub GetNetworkConnections: usize,
    pub GetTimeCreatedAndConnected: usize,
    pub IsConnectedToInternet: usize,
    pub IsConnected: usize,
    pub GetConnectivity: usize,
    /// `NLM_NETWORK_CATEGORY`: 0 public, 1 private, 2 domain.
    pub GetCategory: unsafe extern "system" fn(This, *mut i32) -> HRESULT,
    pub SetCategory: unsafe extern "system" fn(This, i32) -> HRESULT,
}

// ---------------------------------------------------------------- VARIANT and SAFEARRAY

pub const VT_EMPTY: u16 = 0;
pub const VT_NULL: u16 = 1;
pub const VT_I2: u16 = 2;
pub const VT_I4: u16 = 3;
pub const VT_BSTR: u16 = 8;
pub const VT_BOOL: u16 = 11;
pub const VT_UI1: u16 = 17;
pub const VT_UI2: u16 = 18;
pub const VT_UI4: u16 = 19;
pub const VT_ARRAY: u16 = 0x2000;

/// `VARIANT`: a 16-bit type tag, three reserved words, then a 16-byte
/// union (24 bytes on x64). Only the first union member is read: an integer
/// or a pointer (a `BSTR` or a `SAFEARRAY*`).
#[repr(C)]
#[derive(Debug)]
pub struct VARIANT {
    pub vt: u16,
    pub wReserved1: u16,
    pub wReserved2: u16,
    pub wReserved3: u16,
    pub data: [usize; 2],
}

impl Default for VARIANT {
    fn default() -> Self {
        VARIANT {
            vt: VT_EMPTY,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            data: [0; 2],
        }
    }
}

/// An opaque `SAFEARRAY`.
#[repr(C)]
pub struct SAFEARRAY {
    _private: [u8; 0],
}

windows::core::link!("oleaut32.dll" "system" fn SafeArrayCreateVector(vt : u16, llbound : i32, celements : u32) -> *mut SAFEARRAY);
windows::core::link!("oleaut32.dll" "system" fn SafeArrayPutElement(psa : *const SAFEARRAY, rgindices : *const i32, pv : *const c_void) -> HRESULT);
windows::core::link!("oleaut32.dll" "system" fn SafeArrayDestroy(psa : *const SAFEARRAY) -> HRESULT);
windows::core::link!("oleaut32.dll" "system" fn VariantClear(pvarg : *mut VARIANT) -> HRESULT);

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    const P: usize = size_of::<usize>();

    #[test]
    fn vtable_slots_match_the_crate() {
        // IUnknown is 3 slots, IDispatch adds 4.
        assert_eq!(offset_of!(IWbemLocator_Vtbl, ConnectServer), 3 * P);
        assert_eq!(offset_of!(IWbemServices_Vtbl, GetObject), (3 + 3) * P);
        assert_eq!(offset_of!(IWbemServices_Vtbl, DeleteInstance), (3 + 13) * P);
        assert_eq!(offset_of!(IWbemServices_Vtbl, ExecQuery), (3 + 17) * P);
        assert_eq!(offset_of!(IWbemServices_Vtbl, ExecMethod), (3 + 21) * P);
        assert_eq!(size_of::<IWbemServices_Vtbl>(), (3 + 23) * P);
        assert_eq!(offset_of!(IEnumWbemClassObject_Vtbl, Next), (3 + 1) * P);
        assert_eq!(offset_of!(IWbemClassObject_Vtbl, Get), (3 + 1) * P);
        assert_eq!(offset_of!(IWbemClassObject_Vtbl, Put), (3 + 2) * P);
        assert_eq!(
            offset_of!(IWbemClassObject_Vtbl, SpawnInstance),
            (3 + 12) * P
        );
        assert_eq!(offset_of!(IWbemClassObject_Vtbl, GetMethod), (3 + 16) * P);
        assert_eq!(size_of::<IWbemClassObject_Vtbl>(), (3 + 24) * P);
        assert_eq!(
            offset_of!(INetworkListManager_Vtbl, GetNetwork),
            (7 + 1) * P
        );
        assert_eq!(offset_of!(INetwork_Vtbl, GetNetworkId), (7 + 4) * P);
        assert_eq!(offset_of!(INetwork_Vtbl, GetCategory), (7 + 11) * P);
        assert_eq!(offset_of!(INetwork_Vtbl, SetCategory), (7 + 12) * P);
    }

    #[test]
    fn variant_is_24_bytes() {
        assert_eq!(size_of::<VARIANT>(), 24);
        assert_eq!(offset_of!(VARIANT, data), 8);
    }
}
