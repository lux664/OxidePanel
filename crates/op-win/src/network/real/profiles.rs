//! Remembered networks and their category, via the Network List Manager.
//! Read only: `SetCategory` needs Administrators, so it is a helper request.

use super::ensure_com;
use crate::network::*;
use windows::Win32::Networking::NetworkListManager::{
    INetworkListManager, NLM_ENUM_NETWORK_ALL, NetworkListManager,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::GUID;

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

pub(super) fn read_profiles() -> Result<Vec<NetProfile>, NetError> {
    ensure_com();
    let com = |what: &'static str, e: windows::core::Error| NetError::Os(Error::win(what, e));
    // SAFETY: standard in-process COM activation of a system class.
    let mgr: INetworkListManager =
        unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) }
            .map_err(|e| com("open the network list", e))?;
    // SAFETY: plain COM call on a live interface.
    let en = unsafe { mgr.GetNetworks(NLM_ENUM_NETWORK_ALL) }
        .map_err(|e| com("list remembered networks", e))?;
    let mut out = Vec::new();
    loop {
        let mut slot = [None];
        let mut got = 0u32;
        // SAFETY: `slot` holds one interface pointer slot; `got` is valid.
        let r = unsafe { en.Next(&mut slot, Some(&mut got)) };
        if r.is_err() || got == 0 {
            break;
        }
        let Some(n) = slot[0].take() else { break };
        // SAFETY: plain COM getters on a live interface.
        let (name, category, connected, id) = unsafe {
            (
                n.GetName().map(|b| b.to_string()).unwrap_or_default(),
                n.GetCategory()
                    .ok()
                    .and_then(|c| NetCategory::from_nlm(c.0)),
                n.IsConnected().map(|b| b.as_bool()).unwrap_or(false),
                n.GetNetworkId().ok(),
            )
        };
        let (Some(category), Some(id)) = (category, id.and_then(|g| Guid::parse(&guid_text(&g))))
        else {
            continue;
        };
        out.push(NetProfile {
            id,
            name,
            category,
            connected,
        });
    }
    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}
