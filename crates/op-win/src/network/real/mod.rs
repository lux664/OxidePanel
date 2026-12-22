//! The real network implementation over Win32.
//!
//! Reads are live. Per-user writes (proxy, Wi-Fi connect and delete) are
//! real but are written for review and are **not exercised** during
//! development. Machine-wide writes have no Win32 code at all: they answer
//! [`NetError::NeedsHelper`] until the elevated helper is plugged in.

mod adapters;
mod dns;
mod profiles;
mod proxy;
mod reg;
mod wifi;

use super::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

/// Stateless; every call opens what it needs. Cheap to copy.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemNetwork;

/// Makes COM usable on the calling thread. The blocking calls run on
/// arbitrary executor threads, so each one that needs COM calls this first.
/// A thread that is already initialised (in either mode) is fine, so the
/// result is ignored; the thread is never uninitialised, which is harmless
/// for a pool thread.
pub(super) fn ensure_com() {
    // SAFETY: plain COM initialisation with no reserved pointer.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

impl NetworkRead for SystemNetwork {
    fn adapters(&self) -> Result<Vec<AdapterInfo>, NetError> {
        adapters::read_adapters()
    }

    fn dns(&self, adapter: &Guid) -> Result<DnsState, NetError> {
        dns::read_dns(adapter)
    }

    fn proxy(&self) -> Result<ProxyState, NetError> {
        Ok(proxy::read_proxy())
    }

    fn network_profiles(&self) -> Result<Vec<NetProfile>, NetError> {
        profiles::read_profiles()
    }

    fn wifi_profiles(&self) -> Result<Vec<WifiProfile>, NetError> {
        wifi::list_profiles()
    }

    fn hosts(&self) -> Result<String, NetError> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let path = std::path::Path::new(&root)
            .join("System32")
            .join("drivers")
            .join("etc")
            .join("hosts");
        let bytes = std::fs::read(&path)
            .map_err(|e| NetError::Os(Error::new("read the hosts file", e.to_string())))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl NetworkUserWrite for SystemNetwork {
    fn set_proxy(&self, new: &ProxyState) -> Result<ProxyState, NetError> {
        proxy::write_proxy(new)
    }

    fn wifi_connect(&self, name: &str) -> Result<(), NetError> {
        wifi::connect(name)
    }

    fn wifi_delete(&self, name: &str) -> Result<WifiBackup, NetError> {
        wifi::delete(name)
    }
}

impl NetworkMachineWrite for SystemNetwork {
    fn helper_available(&self) -> bool {
        false
    }

    fn send(&self, request: HelperRequest) -> Result<(), NetError> {
        // Deliberately no Win32 write code here: machine-wide changes are
        // made by the elevated helper only.
        Err(NetError::NeedsHelper(Box::new(request)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_writes_never_reach_windows() {
        let n = SystemNetwork;
        assert!(!n.helper_available());
        for req in [
            HelperRequest::FlushDnsCache,
            HelperRequest::SetAdapterEnabled {
                adapter: FakeNetwork::guid(1),
                enabled: false,
                expected_current: true,
            },
            HelperRequest::WriteHostsFile {
                text: String::new(),
                expected_current: String::new(),
            },
        ] {
            match n.send(req.clone()) {
                Err(NetError::NeedsHelper(r)) => assert_eq!(*r, req),
                other => panic!("expected NeedsHelper, got {other:?}"),
            }
        }
    }

    // Live reads on this machine. They only read, tolerate hardware that
    // lacks Wi-Fi or adapters, and never print names, MACs or addresses.

    #[test]
    fn live_adapter_list_is_consistent() {
        let list = SystemNetwork.adapters().expect("adapter list");
        for a in &list {
            assert!(!a.name.is_empty());
            assert!(a.dns_servers.iter().all(|d| !is_dns_placeholder(d)));
            if a.status == AdapterStatus::Disabled {
                assert!(a.addresses.is_empty());
            }
        }
        let ids: std::collections::HashSet<_> = list.iter().map(|a| &a.id).collect();
        assert_eq!(ids.len(), list.len(), "duplicate adapter ids");
        // Presence only: no names or addresses.
        for a in list
            .iter()
            .filter(|a| a.status == AdapterStatus::Connected && a.dhcp4)
        {
            eprintln!(
                "connected DHCP adapter: leftover route {}, needs repair {}",
                a.ipv4_leftover_route(),
                a.ipv4_needs_repair()
            );
        }
    }

    #[test]
    fn live_dns_read_per_adapter() {
        let list = SystemNetwork.adapters().expect("adapter list");
        for a in list.iter().filter(|a| a.status != AdapterStatus::Disabled) {
            match SystemNetwork.dns(&a.id) {
                Ok(state) => {
                    assert!(state.v4.iter().all(|s| s.addr.is_ipv4()));
                    assert!(state.v6.iter().all(|s| s.addr.is_ipv6()));
                    assert!(validate_dns_servers(IpFamily::V4, &state.v4).is_ok());
                }
                Err(NetError::NotFound(_)) => {}
                Err(e) => panic!("unexpected DNS read error: {e}"),
            }
        }
    }

    #[test]
    fn live_proxy_read_matches_wininet() {
        let p = SystemNetwork.proxy().expect("proxy");
        // The same flags through WinINet validate the struct layout used by
        // the (unexercised) write path.
        let q = proxy::query_wininet().expect("WinINet answers the per-connection query");
        assert_eq!(q.manual, p.use_manual);
        assert_eq!(q.auto_detect, p.auto_detect);
        assert_eq!(q.pac, p.use_pac);
    }

    #[test]
    fn live_network_profiles_and_wifi_and_hosts() {
        let profiles = SystemNetwork.network_profiles().expect("profiles");
        let ids: std::collections::HashSet<_> = profiles.iter().map(|p| &p.id).collect();
        assert_eq!(ids.len(), profiles.len(), "duplicate network ids");
        match SystemNetwork.wifi_profiles() {
            Ok(list) => {
                let names: std::collections::HashSet<_> = list.iter().map(|w| &w.name).collect();
                assert_eq!(names.len(), list.len(), "profiles are collapsed by name");
            }
            Err(e) => assert!(matches!(e, NetError::Os(_)), "{e}"),
        }
        let hosts = SystemNetwork.hosts().expect("hosts");
        let doc = HostsDoc::parse(&hosts);
        assert_eq!(
            doc.render().replace("\r\n", "\n"),
            hosts.trim_start_matches('\u{feff}').replace("\r\n", "\n"),
            "the live hosts file round-trips through the parser"
        );
    }
}
