//! The page registry: the one place that lists every page module.
//!
//! **Owned by the main session.** Every planned page module already has its
//! line below, so page workers never edit this file: they fill in their own
//! `pages/<area>.rs` (its `PAGES` and `appliers`). A new module needs one
//! line in `MODULES` and one in `appliers`, done by the main session at
//! merge time.

use crate::page::{Appliers, PageInfo};
use crate::pages;
use op_core::{PageId, SettingEntry, SettingTarget};

/// Every page module's pages, in sidebar order within each category.
const MODULES: &[&[PageInfo]] = &[
    pages::network::PAGES,
    pages::apps::PAGES,
    pages::system::PAGES,
    pages::personal::PAGES,
    pages::devices::PAGES,
    pages::appearance::PAGES,
    pages::behaviour::PAGES,
    pages::history::PAGES,
    pages::help::PAGES,
    pages::gallery::PAGES,
];

/// Every native page.
pub fn pages() -> impl Iterator<Item = &'static PageInfo> {
    MODULES.iter().flat_map(|m| m.iter())
}

/// Looks up a page by id.
pub fn page(id: PageId) -> Option<&'static PageInfo> {
    pages().find(|p| p.id == id)
}

/// Every journal applier contributed by page modules.
pub fn appliers() -> Appliers {
    let mut all = Appliers::new();
    all.extend(pages::network::appliers());
    all.extend(pages::apps::appliers());
    all.extend(pages::system::appliers());
    all.extend(pages::personal::appliers());
    all.extend(pages::devices::appliers());
    // The Control Panel redirect's per-user switch (undo of a change made
    // from its settings page; nothing switches it on by itself).
    all.extend(crate::redirect::appliers());
    all
}

/// Every searchable entry: one per page title, each page's own entries, one
/// per help topic, and the Windows-only index.
pub fn entries() -> Vec<SettingEntry> {
    let mut all = Vec::new();
    for p in pages() {
        all.push(SettingEntry::new(
            p.id.as_str(),
            p.title,
            p.description,
            &[],
            p.category,
            SettingTarget::page(p.id),
        ));
        all.extend_from_slice(p.entries);
    }
    all.extend(pages::help::entries());
    // The full Windows index. Entries with `Availability::CheckPresence` (for
    // example `gpedit.msc`, which Windows Home lacks) stay in: hiding them
    // needs a file check, which belongs on the background loader in
    // `state::load`, not here (this runs on the UI thread). Opening one that
    // is missing shows the "could not open" toast.
    all.extend_from_slice(op_core::index::WINDOWS_ENTRIES);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn page_ids_are_unique() {
        let mut seen = HashSet::new();
        for p in pages() {
            assert!(seen.insert(p.id), "duplicate page id {}", p.id.as_str());
        }
    }

    #[test]
    fn entry_ids_are_unique() {
        let mut seen = HashSet::new();
        for e in entries() {
            assert!(seen.insert(e.id), "duplicate entry id {}", e.id);
        }
    }

    #[test]
    fn native_entries_point_at_registered_pages() {
        for e in entries() {
            if let SettingTarget::Page { page: id, .. } = e.target {
                assert!(
                    page(id).is_some(),
                    "entry {} targets unknown page {}",
                    e.id,
                    id.as_str()
                );
            }
        }
    }

    #[test]
    fn page_entries_target_their_own_page() {
        for p in pages() {
            for e in p.entries {
                match e.target {
                    SettingTarget::Page { page: id, .. } => assert_eq!(id, p.id, "{}", e.id),
                    _ => panic!("page {} lists non-native entry {}", p.id.as_str(), e.id),
                }
                assert_eq!(e.category, p.category, "{}", e.id);
            }
        }
    }

    #[test]
    fn replaced_windows_entries_exist() {
        let index = op_core::SearchIndex::new(entries());
        assert!(
            index.dangling_replaces().is_empty(),
            "entries replace ids that are not in the index: {:?}",
            index.dangling_replaces()
        );
    }

    #[test]
    fn appliers_have_unique_areas() {
        let mut seen = HashSet::new();
        for (area, _) in appliers() {
            assert!(seen.insert(area), "duplicate applier area {area}");
            assert_ne!(area, crate::settings::AREA, "app.settings is reserved");
        }
    }
}
