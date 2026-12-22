//! Searchable setting entries and where they lead.

use crate::external::{ControlPanelName, CplApplet, MscConsole, ProgramCommand, ProtocolUri};
use crate::{Category, ControlPanelItem};

/// Identifies a native page. Ids are dotted, lowercase, and stable, for
/// example `network.dns` or `app.appearance`; they appear in the settings
/// file (last page) and on the command line (`--page`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId(&'static str);

impl PageId {
    /// Creates a page id. Panics (at compile time in a `const`) if the id is
    /// not dotted lowercase ASCII: `[a-z0-9-]+(\.[a-z0-9-]+)*`.
    pub const fn new(id: &'static str) -> PageId {
        assert!(
            is_valid_page_id(id),
            "page id must be dotted lowercase ascii"
        );
        PageId(id)
    }

    /// The id string.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

const fn is_valid_page_id(id: &str) -> bool {
    let b = id.as_bytes();
    if b.is_empty() || b[0] == b'.' || b[b.len() - 1] == b'.' {
        return false;
    }
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let ok = c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'.';
        if !ok || (c == b'.' && b[i - 1] == b'.') {
            return false;
        }
        i += 1;
    }
    true
}

/// A Windows Settings deep link, `ms-settings:<page>`. Opening one changes
/// nothing; it starts the Settings app on that page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MsSettingsUri(&'static str);

impl MsSettingsUri {
    /// Creates a URI. Panics (at compile time in a `const`) unless it is
    /// `ms-settings:` followed by `[A-Za-z0-9-]*`.
    pub const fn new(uri: &'static str) -> MsSettingsUri {
        assert!(is_valid_ms_settings(uri), "not an ms-settings: uri");
        MsSettingsUri(uri)
    }

    /// The full URI, for example `ms-settings:network-status`.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

const fn is_valid_ms_settings(uri: &str) -> bool {
    const PREFIX: &[u8] = b"ms-settings:";
    let b = uri.as_bytes();
    if b.len() < PREFIX.len() {
        return false;
    }
    let mut i = 0;
    while i < PREFIX.len() {
        if b[i] != PREFIX[i] {
            return false;
        }
        i += 1;
    }
    while i < b.len() {
        let c = b[i];
        if !(c.is_ascii_alphanumeric() || c == b'-') {
            return false;
        }
        i += 1;
    }
    true
}

/// Where opening an entry leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingTarget {
    /// A native OxidePanel page, optionally scrolled to an anchor (a section
    /// or row id the page understands).
    Page {
        page: PageId,
        anchor: Option<&'static str>,
    },
    /// A Windows Settings page.
    MsSettings(MsSettingsUri),
    /// A classic Control Panel item.
    ControlPanel(ControlPanelItem),
    /// A Control Panel item by canonical name, from the settings index.
    ControlPanelName(ControlPanelName),
    /// A `.cpl` applet, from the settings index.
    Cpl(CplApplet),
    /// A management console (`.msc`), from the settings index.
    Msc(MscConsole),
    /// A Windows program with fixed arguments, from the settings index.
    Program(ProgramCommand),
    /// A Windows protocol URL, from the settings index.
    Protocol(ProtocolUri),
}

impl SettingTarget {
    /// A native page with no anchor.
    pub const fn page(page: PageId) -> SettingTarget {
        SettingTarget::Page { page, anchor: None }
    }

    /// A native page scrolled to `anchor`.
    pub const fn anchor(page: PageId, anchor: &'static str) -> SettingTarget {
        SettingTarget::Page {
            page,
            anchor: Some(anchor),
        }
    }

    /// A Windows Settings page. Panics at compile time on a malformed URI.
    pub const fn ms_settings(uri: &'static str) -> SettingTarget {
        SettingTarget::MsSettings(MsSettingsUri::new(uri))
    }

    /// True if this opens an OxidePanel page rather than a Windows one.
    pub const fn is_native(self) -> bool {
        matches!(self, SettingTarget::Page { .. })
    }

    /// What to call the destination in a result row, or `None` for a native
    /// page.
    pub const fn external_label(self) -> Option<&'static str> {
        match self {
            SettingTarget::Page { .. } => None,
            SettingTarget::MsSettings(_) => Some("Windows Settings"),
            SettingTarget::ControlPanel(_)
            | SettingTarget::ControlPanelName(_)
            | SettingTarget::Cpl(_) => Some("Control Panel"),
            SettingTarget::Msc(_) => Some("Management console"),
            SettingTarget::Program(_) | SettingTarget::Protocol(_) => Some("Windows tool"),
        }
    }

    /// Order in which routes to one setting are preferred: native page, then
    /// the Settings app, then the classic routes.
    pub const fn route_rank(self) -> u8 {
        match self {
            SettingTarget::Page { .. } => 0,
            SettingTarget::MsSettings(_) => 1,
            SettingTarget::ControlPanel(_) | SettingTarget::ControlPanelName(_) => 2,
            SettingTarget::Cpl(_) => 3,
            SettingTarget::Msc(_) => 4,
            SettingTarget::Program(_) | SettingTarget::Protocol(_) => 5,
        }
    }
}

/// Whether changing the setting needs administrator rights (from the index).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum AdminNeed {
    /// Opens and works without elevation.
    None,
    /// Opens unelevated; changing things prompts.
    ForChanges,
    /// Needs elevation to work at all.
    Required,
    /// Not known.
    #[default]
    Unknown,
}

/// Whether an entry should be shown on every machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Availability {
    /// Show it.
    #[default]
    Always,
    /// The index builder did not find the target on its PC (for example
    /// `gpedit.msc` on Windows Home). Show it only if the launcher's
    /// presence check finds the target on this machine.
    CheckPresence,
}

/// A range of Windows build numbers an entry applies to. `0` means open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct BuildRange {
    pub min: u32,
    pub max: u32,
}

impl BuildRange {
    /// True if `build` is inside the range.
    pub const fn contains(self, build: u32) -> bool {
        (self.min == 0 || build >= self.min) && (self.max == 0 || build <= self.max)
    }
}

/// One searchable setting. Everything is `'static` so the whole index is a
/// set of constant tables with no allocation at startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingEntry {
    /// Stable, unique, dotted id, for example `network.dns.servers`.
    pub id: &'static str,
    /// What the user sees in results.
    pub title: &'static str,
    /// Extra words that should find this entry (synonyms, old names, jargon).
    pub keywords: &'static [&'static str],
    /// One short line shown under the title.
    pub description: &'static str,
    pub category: Category,
    pub target: SettingTarget,
    /// Entries sharing a group are one setting reachable several ways; search
    /// shows one result for the group. `None` for a standalone entry.
    pub group: Option<&'static str>,
    /// Ids of index entries this entry replaces. A native page lists the
    /// Windows entries it makes redundant; search hides them and shows this
    /// entry instead. Empty for most entries.
    pub replaces: &'static [&'static str],
    pub admin: AdminNeed,
    pub availability: Availability,
    pub builds: BuildRange,
}

impl SettingEntry {
    /// Shorthand for building tables.
    pub const fn new(
        id: &'static str,
        title: &'static str,
        description: &'static str,
        keywords: &'static [&'static str],
        category: Category,
        target: SettingTarget,
    ) -> SettingEntry {
        SettingEntry {
            id,
            title,
            keywords,
            description,
            category,
            target,
            group: None,
            replaces: &[],
            admin: AdminNeed::Unknown,
            availability: Availability::Always,
            builds: BuildRange { min: 0, max: 0 },
        }
    }

    /// Declares the index entries this entry replaces. Use it on a native
    /// page's entry: the Windows entries named here are hidden from search
    /// and this entry takes their place (and their group, so the classic
    /// routes stay reachable from it).
    pub const fn replacing(mut self, ids: &'static [&'static str]) -> SettingEntry {
        self.replaces = ids;
        self
    }

    /// Puts the entry in a group (one setting, several routes).
    pub const fn in_group(mut self, group: &'static str) -> SettingEntry {
        self.group = Some(group);
        self
    }
}

/// Builds a row of the generated index table. Crate-private: only
/// `index/table.rs` (generated from `data/settings-index.json`) calls it.
#[allow(clippy::too_many_arguments)]
pub(crate) const fn ix(
    id: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static [&'static str],
    category: Category,
    target: SettingTarget,
    group: Option<&'static str>,
    admin: AdminNeed,
    availability: Availability,
    min_build: u32,
    max_build: u32,
) -> SettingEntry {
    SettingEntry {
        id,
        title,
        keywords,
        description,
        category,
        target,
        group,
        replaces: &[],
        admin,
        availability,
        builds: BuildRange {
            min: min_build,
            max: max_build,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_ids() {
        assert!(is_valid_page_id("network.dns"));
        assert!(is_valid_page_id("app"));
        assert!(is_valid_page_id("apps.startup-items"));
        for bad in ["", ".a", "a.", "a..b", "Network", "a b", "a/b"] {
            assert!(!is_valid_page_id(bad), "{bad}");
        }
    }

    #[test]
    fn ms_settings_uris() {
        assert!(is_valid_ms_settings("ms-settings:"));
        assert!(is_valid_ms_settings("ms-settings:network-wifi"));
        assert!(is_valid_ms_settings("ms-settings:dateandtime-showClock"));
        for bad in [
            "ms-setting:x",
            "ms-settings:x y",
            "ms-settings:x&y",
            "https://x",
            "ms-settings:x_y",
        ] {
            assert!(!is_valid_ms_settings(bad), "{bad}");
        }
    }
}
