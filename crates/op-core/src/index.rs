//! The Windows settings index: every Windows setting OxidePanel can open.
//!
//! The data lives in `data/settings-index.json` (built from `data/src/*.psv`
//! by `data/build-index.py`). The build script also writes `index/table.rs`,
//! a constant table of [`SettingEntry`] values that is compiled into the
//! binary. Nothing is parsed or allocated at startup: the table is read-only
//! static data, and the JSON is never read at run time.
//!
//! Entries for native pages do not live here: each page declares its own
//! through `Page::entries` in `op-app`. A page that replaces Windows entries
//! lists their ids with [`SettingEntry::replacing`]; search then hides those
//! and shows the page's entry instead.

use crate::{SettingEntry, SettingTarget};

// Generated: keep rustfmt out of it so a format run cannot make it differ.
#[rustfmt::skip]
mod table;

pub use table::{ENTRY_COUNT, SOURCE_FNV1A64};

/// Every Windows entry: Settings-app pages, Control Panel items, `.cpl`
/// applets, `.msc` consoles and tools, from the generated table.
pub static WINDOWS_ENTRIES: &[SettingEntry] = &table::ENTRIES;

/// Looks an index entry up by id (`ms.network-wifi`, `cp.Microsoft.Sound`,
/// `cpl.ncpa`, `msc.services`, `cmd.regedit`). Use it to build a native
/// page's [`SettingEntry::replacing`] list safely: the page's tests can
/// assert the ids exist.
pub fn by_id(id: &str) -> Option<&'static SettingEntry> {
    WINDOWS_ENTRIES.iter().find(|e| e.id == id)
}

/// True if `target` is one of the external targets in the compiled-in table.
/// The launcher refuses every other external target, so nothing that did not
/// come from the table can be opened.
pub fn is_listed(target: SettingTarget) -> bool {
    WINDOWS_ENTRIES.iter().any(|e| e.target == target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    const JSON: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/settings-index.json"
    ));

    fn fnv1a64(data: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in data {
            if b != b'\r' {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }

    #[test]
    fn generated_table_matches_the_json() {
        assert_eq!(
            fnv1a64(JSON),
            SOURCE_FNV1A64,
            "crates/op-core/src/index/table.rs is stale: run `python data/build-index.py --rust-only`"
        );
        let text = std::str::from_utf8(JSON).unwrap();
        // Entries are the only objects with an "id" key.
        assert_eq!(text.matches("\n   \"id\": ").count(), ENTRY_COUNT);
        assert_eq!(WINDOWS_ENTRIES.len(), ENTRY_COUNT);
    }

    #[test]
    fn ids_are_unique_and_namespaced() {
        let mut seen = HashSet::new();
        for e in WINDOWS_ENTRIES {
            assert!(seen.insert(e.id), "duplicate id {}", e.id);
            assert!(
                ["ms.", "cp.", "cpl.", "msc.", "cmd."]
                    .iter()
                    .any(|p| e.id.starts_with(p)),
                "{}",
                e.id
            );
        }
    }

    #[test]
    fn no_native_targets_here() {
        assert!(WINDOWS_ENTRIES.iter().all(|e| !e.target.is_native()));
    }

    #[test]
    fn entries_are_complete() {
        for e in WINDOWS_ENTRIES {
            assert!(!e.title.is_empty() && !e.description.is_empty(), "{}", e.id);
            assert!(!e.keywords.is_empty(), "{} has no keywords", e.id);
            assert!(
                e.keywords.iter().all(|k| *k == k.to_lowercase()),
                "{}",
                e.id
            );
            assert!(e.replaces.is_empty());
        }
    }

    #[test]
    fn groups_have_at_least_two_members_and_one_category() {
        let mut groups: HashMap<&str, Vec<&SettingEntry>> = HashMap::new();
        for e in WINDOWS_ENTRIES {
            if let Some(g) = e.group {
                groups.entry(g).or_default().push(e);
            }
        }
        assert!(groups.len() >= 40);
        for (g, members) in groups {
            assert!(members.len() >= 2, "group {g} has one member");
        }
    }

    #[test]
    fn lookups() {
        let wifi = by_id("ms.network-wifi").unwrap();
        assert!(is_listed(wifi.target));
        assert!(by_id("nope").is_none());
        let tgt = SettingTarget::page(crate::PageId::new("x.y"));
        assert!(!is_listed(tgt));
    }

    #[test]
    fn every_external_kind_is_present() {
        use SettingTarget as T;
        let has = |f: fn(&SettingTarget) -> bool| WINDOWS_ENTRIES.iter().any(|e| f(&e.target));
        assert!(has(|t| matches!(t, T::MsSettings(_))));
        assert!(has(|t| matches!(t, T::ControlPanelName(_))));
        assert!(has(|t| matches!(t, T::Cpl(_))));
        assert!(has(|t| matches!(t, T::Msc(_))));
        assert!(has(|t| matches!(t, T::Program(_))));
        assert!(has(|t| matches!(t, T::Protocol(_))));
    }
}
