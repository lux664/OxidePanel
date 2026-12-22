//! A small client for the COM servers the network backend calls: WMI
//! (`IWbemServices`) and the Network List Manager. Interfaces come from the
//! local shim in [`super::ffi::com`].
//!
//! Every call here is synchronous and runs on the request thread, which
//! [`Com`] joins to the multithreaded apartment for the call's duration.
//! Queries are built only from typed values (integers, addresses, GUIDs)
//! that the backend formats itself; no request text reaches WQL.

use std::ffi::c_void;
use std::mem::transmute_copy;

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::core::{BSTR, GUID, HRESULT, Interface, PCWSTR};

use super::ffi::com::*;
use crate::backend::{BResult, BackendError};
use op_proto::win::wide;

/// `RPC_C_AUTHN_WINNT` and `RPC_C_AUTHZ_NONE`.
const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;

/// `WBEM_E_NOT_FOUND`: no such object or property.
pub const WBEM_E_NOT_FOUND: u32 = 0x8004_1002;

/// A method's `ReturnValue` from its out-parameters: 0 when the method
/// declares none (the property is missing, the same case as no
/// out-parameter object at all); an error when it is declared but null,
/// since nothing then says the method succeeded.
pub fn return_value(read: BResult<Option<u32>>) -> BResult<u32> {
    match read {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Err(BackendError::Os(ERROR_INVALID_DATA)),
        Err(BackendError::Os(WBEM_E_NOT_FOUND)) => Ok(0),
        Err(e) => Err(e),
    }
}

pub(crate) fn hr(h: HRESULT) -> BResult<()> {
    if h.is_ok() {
        Ok(())
    } else {
        Err(BackendError::Os(h.0 as u32))
    }
}

fn werr(e: windows::core::Error) -> BackendError {
    BackendError::Os(e.code().0 as u32)
}

/// The raw pointer a `BSTR` wraps (it is `#[repr(transparent)]`).
fn raw(b: &BSTR) -> *mut c_void {
    // SAFETY: BSTR is a transparent wrapper over one pointer.
    unsafe { transmute_copy::<BSTR, *mut c_void>(b) }
}

/// Joins this thread to the multithreaded apartment while alive. A thread
/// that is already in a single-threaded apartment stays there (COM objects
/// used here work in either) and is not uninitialised on drop.
pub struct Com(bool);

impl Com {
    pub fn init() -> BResult<Com> {
        // SAFETY: no reserved pointer; paired with CoUninitialize in Drop.
        let h = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if h == RPC_E_CHANGED_MODE {
            return Ok(Com(false));
        }
        hr(h)?;
        Ok(Com(true))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with the successful CoInitializeEx in `init`.
            unsafe { CoUninitialize() };
        }
    }
}

/// A connection to one local WMI namespace.
pub struct Wmi {
    // Field order matters: the proxy is released before COM is left.
    svc: IWbemServices,
    _com: Com,
}

/// One WMI object (an instance, a class, or method parameters).
pub struct Object(IWbemClassObject);

impl Wmi {
    /// Connects to a local namespace such as `ROOT\CIMV2`.
    pub fn connect(namespace: &str) -> BResult<Wmi> {
        let com = Com::init()?;
        // SAFETY: standard in-process activation of a system class.
        let loc: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.map_err(werr)?;
        let ns = BSTR::from(namespace);
        let mut out = std::ptr::null_mut();
        // SAFETY: the namespace BSTR outlives the call; null user, password,
        // locale, authority and context mean "this process, local machine".
        hr(unsafe {
            (loc.vtable().ConnectServer)(
                loc.as_raw(),
                raw(&ns),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut out,
            )
        })?;
        // SAFETY: ConnectServer succeeded and returned an owned reference.
        let svc = unsafe { IWbemServices::from_raw(out) };
        // SAFETY: a live proxy; impersonation is what WMI providers expect.
        unsafe {
            CoSetProxyBlanket(
                &svc.0,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        }
        .map_err(werr)?;
        Ok(Wmi { svc, _com: com })
    }

    /// Runs a WQL query and collects every result.
    pub fn query(&self, wql: &str) -> BResult<Vec<Object>> {
        let lang = BSTR::from("WQL");
        let q = BSTR::from(wql);
        let mut en = std::ptr::null_mut();
        // SAFETY: both BSTRs outlive the call; no context object.
        hr(unsafe {
            (self.svc.vtable().ExecQuery)(
                self.svc.as_raw(),
                raw(&lang),
                raw(&q),
                WBEM_FLAG_FORWARD_IMMEDIATE,
                std::ptr::null_mut(),
                &mut en,
            )
        })?;
        // SAFETY: ExecQuery succeeded and returned an owned enumerator.
        let en = unsafe { IEnumWbemClassObject::from_raw(en) };
        let mut out = Vec::new();
        loop {
            let mut obj = std::ptr::null_mut();
            let mut got = 0u32;
            // SAFETY: room for exactly one object pointer.
            let h =
                unsafe { (en.vtable().Next)(en.as_raw(), WBEM_INFINITE, 1, &mut obj, &mut got) };
            if got == 1 && !obj.is_null() {
                // SAFETY: Next returned an owned object reference.
                out.push(Object(unsafe { IWbemClassObject::from_raw(obj) }));
            }
            if h == WBEM_S_FALSE || got == 0 {
                hr(h)?;
                break;
            }
            hr(h)?;
        }
        Ok(out)
    }

    /// A class or instance by object path.
    pub fn get(&self, path: &str) -> BResult<Object> {
        let p = BSTR::from(path);
        let mut obj = std::ptr::null_mut();
        // SAFETY: the BSTR outlives the call; no context or call result.
        hr(unsafe {
            (self.svc.vtable().GetObject)(
                self.svc.as_raw(),
                raw(&p),
                0,
                std::ptr::null_mut(),
                &mut obj,
                std::ptr::null_mut(),
            )
        })?;
        // SAFETY: GetObject succeeded and returned an owned reference.
        Ok(Object(unsafe { IWbemClassObject::from_raw(obj) }))
    }

    /// A fresh input-parameter object for `class.method`, or `None` if the
    /// method takes no parameters.
    pub fn params(&self, class: &str, method: &str) -> BResult<Option<Object>> {
        let cls = self.get(class)?;
        let name = wide(method);
        let mut sig = std::ptr::null_mut();
        // SAFETY: the name is NUL-terminated; no out-signature requested.
        hr(unsafe {
            (cls.0.vtable().GetMethod)(
                cls.0.as_raw(),
                PCWSTR(name.as_ptr()),
                0,
                &mut sig,
                std::ptr::null_mut(),
            )
        })?;
        if sig.is_null() {
            return Ok(None);
        }
        // SAFETY: GetMethod returned an owned signature object.
        let sig = unsafe { IWbemClassObject::from_raw(sig) };
        let mut inst = std::ptr::null_mut();
        // SAFETY: plain call on a live object.
        hr(unsafe { (sig.vtable().SpawnInstance)(sig.as_raw(), 0, &mut inst) })?;
        // SAFETY: SpawnInstance returned an owned reference.
        Ok(Some(Object(unsafe { IWbemClassObject::from_raw(inst) })))
    }

    /// Calls a method on an object path (an instance, or a class for a
    /// static method) and returns its `ReturnValue` (0 if it has none).
    pub fn exec(&self, path: &str, method: &str, input: Option<&Object>) -> BResult<u32> {
        let p = BSTR::from(path);
        let m = BSTR::from(method);
        let mut out = std::ptr::null_mut();
        // SAFETY: the BSTRs and the input object outlive the call.
        hr(unsafe {
            (self.svc.vtable().ExecMethod)(
                self.svc.as_raw(),
                raw(&p),
                raw(&m),
                0,
                std::ptr::null_mut(),
                input.map_or(std::ptr::null_mut(), |o| o.0.as_raw()),
                &mut out,
                std::ptr::null_mut(),
            )
        })?;
        if out.is_null() {
            return Ok(0);
        }
        // SAFETY: ExecMethod returned an owned out-parameter object.
        let out = Object(unsafe { IWbemClassObject::from_raw(out) });
        return_value(out.u32("ReturnValue"))
    }

    /// Deletes an instance by object path.
    pub fn delete(&self, path: &str) -> BResult<()> {
        let p = BSTR::from(path);
        // SAFETY: the BSTR outlives the call.
        hr(unsafe {
            (self.svc.vtable().DeleteInstance)(
                self.svc.as_raw(),
                raw(&p),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        })
    }
}

/// A `VARIANT` cleared on drop.
struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: the variant was filled by WMI or by `Object::put_*` and
        // owns what it points to.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

impl Object {
    fn get(&self, name: &str) -> BResult<Var> {
        let n = wide(name);
        let mut v = Var(VARIANT::default());
        // SAFETY: the name is NUL-terminated; `v` receives an owned value.
        hr(unsafe {
            (self.0.vtable().Get)(
                self.0.as_raw(),
                PCWSTR(n.as_ptr()),
                0,
                &mut v.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        })?;
        Ok(v)
    }

    /// An integer property (`uint8` to `uint32`, `sint32`); `None` if null.
    pub fn u32(&self, name: &str) -> BResult<Option<u32>> {
        let v = self.get(name)?;
        Ok(match v.0.vt {
            VT_EMPTY | VT_NULL => None,
            VT_I4 | VT_UI4 => Some(v.0.data[0] as u32),
            VT_I2 | VT_UI2 => Some(v.0.data[0] as u16 as u32),
            VT_UI1 => Some(v.0.data[0] as u8 as u32),
            _ => return Err(BackendError::Os(ERROR_INVALID_DATA)),
        })
    }

    /// A string property; `None` if null.
    pub fn string(&self, name: &str) -> BResult<Option<String>> {
        let v = self.get(name)?;
        match v.0.vt {
            VT_EMPTY | VT_NULL => Ok(None),
            VT_BSTR => {
                let p = v.0.data[0] as *const u16;
                if p.is_null() {
                    return Ok(Some(String::new()));
                }
                // SAFETY: a BSTR is length-prefixed; read its length first.
                let len = unsafe { *(p.cast::<u32>().sub(1)) } as usize / 2;
                // SAFETY: `len` units follow the prefix; `v` keeps them alive.
                let units = unsafe { std::slice::from_raw_parts(p, len) };
                Ok(Some(String::from_utf16_lossy(units)))
            }
            _ => Err(BackendError::Os(ERROR_INVALID_DATA)),
        }
    }

    /// A boolean property; `None` if null.
    pub fn bool(&self, name: &str) -> BResult<Option<bool>> {
        let v = self.get(name)?;
        match v.0.vt {
            VT_EMPTY | VT_NULL => Ok(None),
            VT_BOOL => Ok(Some(v.0.data[0] as u16 != 0)),
            _ => Err(BackendError::Os(ERROR_INVALID_DATA)),
        }
    }

    fn put(&self, name: &str, v: &Var) -> BResult<()> {
        let n = wide(name);
        // SAFETY: the name is NUL-terminated; Put copies the value.
        hr(unsafe { (self.0.vtable().Put)(self.0.as_raw(), PCWSTR(n.as_ptr()), 0, &v.0, 0) })
    }

    /// Sets a `string[]` parameter.
    pub fn put_strings(&self, name: &str, items: &[String]) -> BResult<()> {
        let v = array(VT_BSTR, items.len())?;
        for (i, s) in items.iter().enumerate() {
            let b = BSTR::from(s.as_str());
            let idx = i as i32;
            // SAFETY: the array has `items.len()` BSTR slots; PutElement
            // copies the string, and `b` frees ours afterwards.
            hr(unsafe { SafeArrayPutElement(v.0.data[0] as *const SAFEARRAY, &idx, raw(&b)) })?;
        }
        self.put(name, &v)
    }
}

/// `ERROR_INVALID_DATA`: a property had an unexpected type.
const ERROR_INVALID_DATA: u32 = 13;

/// A `VARIANT` holding a fresh zero-based one-dimensional array.
fn array(vt: u16, len: usize) -> BResult<Var> {
    let len = u32::try_from(len).map_err(|_| BackendError::Os(87))?;
    // SAFETY: plain allocation; owned by the returned Var.
    let sa = unsafe { SafeArrayCreateVector(vt, 0, len) };
    if sa.is_null() {
        return Err(BackendError::Os(8));
    }
    let mut v = VARIANT {
        vt: VT_ARRAY | vt,
        ..VARIANT::default()
    };
    v.data[0] = sa as usize;
    Ok(Var(v))
}

/// The Network List Manager's view of one network.
pub struct Nlm {
    mgr: INetworkListManager,
    _com: Com,
}

/// `NLM_NETWORK_CATEGORY` values.
pub const NLM_PUBLIC: i32 = 0;
pub const NLM_PRIVATE: i32 = 1;
pub const NLM_DOMAIN: i32 = 2;

impl Nlm {
    pub fn open() -> BResult<Nlm> {
        let com = Com::init()?;
        // SAFETY: standard in-process activation of a system class.
        let mgr: INetworkListManager =
            unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_INPROC_SERVER) }
                .map_err(werr)?;
        Ok(Nlm { mgr, _com: com })
    }

    /// The network with this id; `Err(Os(hr))` as `GetNetwork` reports it.
    pub fn network(&self, id: GUID) -> BResult<NlmNetwork> {
        let mut out = std::ptr::null_mut();
        // SAFETY: plain call on a live interface; GUID passed by value.
        hr(unsafe { (self.mgr.vtable().GetNetwork)(self.mgr.as_raw(), id, &mut out) })?;
        if out.is_null() {
            return Err(BackendError::Os(ERROR_NOT_FOUND));
        }
        // SAFETY: GetNetwork returned an owned reference.
        Ok(NlmNetwork(unsafe { INetwork::from_raw(out) }))
    }
}

/// `ERROR_NOT_FOUND`.
pub const ERROR_NOT_FOUND: u32 = 1168;

pub struct NlmNetwork(INetwork);

impl NlmNetwork {
    pub fn category(&self) -> BResult<i32> {
        let mut c = 0i32;
        // SAFETY: valid out pointer.
        hr(unsafe { (self.0.vtable().GetCategory)(self.0.as_raw(), &mut c) })?;
        Ok(c)
    }

    /// Changes the category. Needs Administrators.
    pub fn set_category(&self, c: i32) -> BResult<()> {
        // SAFETY: plain call on a live interface.
        hr(unsafe { (self.0.vtable().SetCategory)(self.0.as_raw(), c) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live, read only: WMI connects and enumerates adapters.
    #[test]
    fn live_query_adapters() {
        let w = Wmi::connect(r"ROOT\CIMV2").expect("connect");
        let rows = w
            .query("SELECT Index, SettingID, DHCPEnabled FROM Win32_NetworkAdapterConfiguration")
            .expect("query");
        assert!(!rows.is_empty());
        for r in &rows {
            assert!(r.u32("Index").unwrap().is_some());
            let _ = r.bool("DHCPEnabled").unwrap();
            let _ = r.string("SettingID").unwrap();
        }
    }

    #[test]
    fn missing_return_value_is_success() {
        assert_eq!(return_value(Ok(Some(5))), Ok(5));
        assert_eq!(
            return_value(Ok(None)),
            Err(BackendError::Os(ERROR_INVALID_DATA))
        );
        assert_eq!(return_value(Err(BackendError::Os(WBEM_E_NOT_FOUND))), Ok(0));
        assert_eq!(
            return_value(Err(BackendError::Os(0x8004_1001))),
            Err(BackendError::Os(0x8004_1001))
        );
    }

    /// Live, read only: the parameter objects the IPv4 write uses can be
    /// built and filled; nothing is executed.
    #[test]
    fn live_method_parameters_build() {
        let w = Wmi::connect(r"ROOT\CIMV2").expect("connect");
        let p = w
            .params("Win32_NetworkAdapterConfiguration", "EnableStatic")
            .expect("params")
            .expect("has inputs");
        p.put_strings("IPAddress", &["192.0.2.10".into()]).unwrap();
        p.put_strings("SubnetMask", &["255.255.255.0".into()])
            .unwrap();
        let g = w
            .params("Win32_NetworkAdapterConfiguration", "SetGateways")
            .unwrap()
            .unwrap();
        g.put_strings("DefaultIPGateway", &["192.0.2.1".into()])
            .unwrap();
        assert!(
            w.params("Win32_NetworkAdapterConfiguration", "EnableDHCP")
                .unwrap()
                .is_none()
        );
    }

    /// Live, read only: the StandardCimv2 classes the backend uses exist.
    #[test]
    fn live_standard_cimv2_classes() {
        let w = Wmi::connect(r"ROOT\StandardCimv2").expect("connect");
        assert!(w.params("MSFT_DNSClientCache", "Clear").unwrap().is_none());
        let routes = w
            .query("SELECT * FROM MSFT_NetRoute WHERE DestinationPrefix='0.0.0.0/0'")
            .expect("query");
        for r in &routes {
            assert!(r.string("__PATH").unwrap().is_some());
            let _ = r.u32("InterfaceIndex").unwrap();
        }
    }

    /// Live, read only: an unknown network id is reported, not a crash.
    #[test]
    fn live_unknown_network_id() {
        let nlm = Nlm::open().expect("nlm");
        let r = nlm.network(GUID::from_u128(0x0bad0000_0000_4000_8000_000000000001));
        match r {
            Ok(n) => panic!("unexpected network, category {:?}", n.category()),
            Err(BackendError::Os(code)) => eprintln!("unknown network -> {code:#x}"),
            Err(e) => panic!("{e:?}"),
        }
    }
}
