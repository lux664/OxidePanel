//! The sidebar categories.

/// A top-level group in the sidebar. Every [`crate::SettingEntry`] belongs to
/// exactly one category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    /// Adapters, Wi-Fi, DNS, proxy, VPN, firewall.
    Network,
    /// Installed apps, default apps, startup entries, services.
    AppsAndStartup,
    /// Power plans, sleep, storage, environment variables, system info.
    PowerAndSystem,
    /// Personalisation, accounts, time and language, devices, sound.
    PersonalAndDevices,
    /// Privacy, updates, security, search, gaming and other Windows settings
    /// that have no native page yet.
    Other,
    /// OxidePanel's own settings: appearance, background mode, and the like.
    AppSettings,
}

impl Category {
    /// Every category in sidebar order.
    pub const ALL: [Category; 6] = [
        Category::Network,
        Category::AppsAndStartup,
        Category::PowerAndSystem,
        Category::PersonalAndDevices,
        Category::Other,
        Category::AppSettings,
    ];

    /// The label shown in the sidebar.
    pub const fn label(self) -> &'static str {
        match self {
            Category::Network => "Network",
            Category::AppsAndStartup => "Apps & startup",
            Category::PowerAndSystem => "Power & system",
            Category::PersonalAndDevices => "Personal & devices",
            Category::Other => "More settings",
            Category::AppSettings => "OxidePanel",
        }
    }

    /// A stable lowercase id, used in settings files and command-line arguments.
    pub const fn id(self) -> &'static str {
        match self {
            Category::Network => "network",
            Category::AppsAndStartup => "apps",
            Category::PowerAndSystem => "system",
            Category::PersonalAndDevices => "personal",
            Category::Other => "other",
            Category::AppSettings => "app",
        }
    }

    /// Parses [`Category::id`].
    pub fn from_id(id: &str) -> Option<Category> {
        Category::ALL.into_iter().find(|c| c.id() == id)
    }

    /// A Segoe Fluent Icons code point for the sidebar.
    pub const fn icon(self) -> &'static str {
        match self {
            Category::Network => "\u{E968}",            // Network
            Category::AppsAndStartup => "\u{E71D}",     // AllApps
            Category::PowerAndSystem => "\u{E7E8}",     // PowerButton
            Category::PersonalAndDevices => "\u{E771}", // Personalize
            Category::Other => "\u{E712}",              // More
            Category::AppSettings => "\u{E713}",        // Settings
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_are_unique() {
        for c in Category::ALL {
            assert_eq!(Category::from_id(c.id()), Some(c));
        }
        let mut ids: Vec<_> = Category::ALL.iter().map(|c| c.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Category::ALL.len());
    }
}
