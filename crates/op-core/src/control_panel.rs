//! The closed set of classic Control Panel items OxidePanel can open.
//!
//! Opening one of these changes nothing: it starts `control.exe` with an
//! argument taken from this table, never from user input or a free string.
//! The settings-index worker owns this file and may add variants.

/// A classic Control Panel item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlPanelItem {
    AdministrativeTools,
    AutoPlay,
    BitLocker,
    ColorManagement,
    CredentialManager,
    DateAndTime,
    DefaultPrograms,
    DeviceManager,
    DevicesAndPrinters,
    EaseOfAccessCenter,
    FileExplorerOptions,
    FileHistory,
    Fonts,
    IndexingOptions,
    InternetOptions,
    Keyboard,
    Mouse,
    NetworkAndSharingCenter,
    NetworkConnections,
    PhoneAndModem,
    PowerOptions,
    ProgramsAndFeatures,
    Recovery,
    Region,
    RemoteAppAndDesktopConnections,
    Sound,
    SpeechRecognition,
    StorageSpaces,
    SyncCenter,
    System,
    SystemPropertiesAdvanced,
    Troubleshooting,
    UserAccounts,
    WindowsDefenderFirewall,
    WindowsMobilityCenter,
    WorkFolders,
}

/// How `control.exe` is asked to open an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlPanelLaunch {
    /// `control.exe /name <canonical name>`.
    CanonicalName(&'static str),
    /// `control.exe <applet>.cpl`.
    Applet(&'static str),
}

impl ControlPanelLaunch {
    /// The argument string passed to `control.exe`. Built only from the
    /// static table above, and checked by [`ControlPanelLaunch::is_well_formed`].
    pub fn control_exe_args(self) -> String {
        match self {
            ControlPanelLaunch::CanonicalName(name) => format!("/name {name}"),
            ControlPanelLaunch::Applet(cpl) => cpl.to_string(),
        }
    }

    /// True if the launch argument has the only shapes the launcher accepts:
    /// `Microsoft.<Letters>` or `<letters>.cpl`.
    pub fn is_well_formed(self) -> bool {
        match self {
            ControlPanelLaunch::CanonicalName(name) => {
                name.strip_prefix("Microsoft.").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            }
            ControlPanelLaunch::Applet(cpl) => cpl.strip_suffix(".cpl").is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric())
            }),
        }
    }
}

impl ControlPanelItem {
    /// Every item, for tests and for the full index.
    pub const ALL: &'static [ControlPanelItem] = &[
        Self::AdministrativeTools,
        Self::AutoPlay,
        Self::BitLocker,
        Self::ColorManagement,
        Self::CredentialManager,
        Self::DateAndTime,
        Self::DefaultPrograms,
        Self::DeviceManager,
        Self::DevicesAndPrinters,
        Self::EaseOfAccessCenter,
        Self::FileExplorerOptions,
        Self::FileHistory,
        Self::Fonts,
        Self::IndexingOptions,
        Self::InternetOptions,
        Self::Keyboard,
        Self::Mouse,
        Self::NetworkAndSharingCenter,
        Self::NetworkConnections,
        Self::PhoneAndModem,
        Self::PowerOptions,
        Self::ProgramsAndFeatures,
        Self::Recovery,
        Self::Region,
        Self::RemoteAppAndDesktopConnections,
        Self::Sound,
        Self::SpeechRecognition,
        Self::StorageSpaces,
        Self::SyncCenter,
        Self::System,
        Self::SystemPropertiesAdvanced,
        Self::Troubleshooting,
        Self::UserAccounts,
        Self::WindowsDefenderFirewall,
        Self::WindowsMobilityCenter,
        Self::WorkFolders,
    ];

    /// How to open this item.
    pub const fn launch(self) -> ControlPanelLaunch {
        use ControlPanelLaunch::{Applet, CanonicalName};
        match self {
            Self::AdministrativeTools => CanonicalName("Microsoft.AdministrativeTools"),
            Self::AutoPlay => CanonicalName("Microsoft.AutoPlay"),
            Self::BitLocker => CanonicalName("Microsoft.BitLockerDriveEncryption"),
            Self::ColorManagement => CanonicalName("Microsoft.ColorManagement"),
            Self::CredentialManager => CanonicalName("Microsoft.CredentialManager"),
            Self::DateAndTime => CanonicalName("Microsoft.DateAndTime"),
            Self::DefaultPrograms => CanonicalName("Microsoft.DefaultPrograms"),
            Self::DeviceManager => CanonicalName("Microsoft.DeviceManager"),
            Self::DevicesAndPrinters => CanonicalName("Microsoft.DevicesAndPrinters"),
            Self::EaseOfAccessCenter => CanonicalName("Microsoft.EaseOfAccessCenter"),
            Self::FileExplorerOptions => CanonicalName("Microsoft.FolderOptions"),
            Self::FileHistory => CanonicalName("Microsoft.FileHistory"),
            Self::Fonts => CanonicalName("Microsoft.Fonts"),
            Self::IndexingOptions => CanonicalName("Microsoft.IndexingOptions"),
            Self::InternetOptions => CanonicalName("Microsoft.InternetOptions"),
            Self::Keyboard => CanonicalName("Microsoft.Keyboard"),
            Self::Mouse => CanonicalName("Microsoft.Mouse"),
            Self::NetworkAndSharingCenter => CanonicalName("Microsoft.NetworkAndSharingCenter"),
            Self::NetworkConnections => Applet("ncpa.cpl"),
            Self::PhoneAndModem => CanonicalName("Microsoft.PhoneAndModem"),
            Self::PowerOptions => CanonicalName("Microsoft.PowerOptions"),
            Self::ProgramsAndFeatures => CanonicalName("Microsoft.ProgramsAndFeatures"),
            Self::Recovery => CanonicalName("Microsoft.Recovery"),
            Self::Region => CanonicalName("Microsoft.RegionAndLanguage"),
            Self::RemoteAppAndDesktopConnections => {
                CanonicalName("Microsoft.RemoteAppAndDesktopConnections")
            }
            Self::Sound => CanonicalName("Microsoft.Sound"),
            Self::SpeechRecognition => CanonicalName("Microsoft.SpeechRecognition"),
            Self::StorageSpaces => CanonicalName("Microsoft.StorageSpaces"),
            Self::SyncCenter => CanonicalName("Microsoft.SyncCenter"),
            Self::System => CanonicalName("Microsoft.System"),
            Self::SystemPropertiesAdvanced => Applet("sysdm.cpl"),
            Self::Troubleshooting => CanonicalName("Microsoft.Troubleshooting"),
            Self::UserAccounts => CanonicalName("Microsoft.UserAccounts"),
            Self::WindowsDefenderFirewall => CanonicalName("Microsoft.WindowsFirewall"),
            Self::WindowsMobilityCenter => CanonicalName("Microsoft.MobilityCenter"),
            Self::WorkFolders => CanonicalName("Microsoft.WorkFolders"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_item_has_a_well_formed_launch() {
        for item in ControlPanelItem::ALL {
            assert!(item.launch().is_well_formed(), "{item:?}");
        }
    }

    #[test]
    fn malformed_launches_are_rejected() {
        for bad in [
            "Microsoft.",
            "Microsoft.Foo Bar",
            "Microsoft.X&calc",
            "Foo.Bar",
        ] {
            assert!(
                !ControlPanelLaunch::CanonicalName(bad).is_well_formed(),
                "{bad}"
            );
        }
        for bad in [".cpl", "a b.cpl", "..\\x.cpl", "ncpa.exe"] {
            assert!(!ControlPanelLaunch::Applet(bad).is_well_formed(), "{bad}");
        }
    }

    #[test]
    fn args_shape() {
        assert_eq!(
            ControlPanelItem::Sound.launch().control_exe_args(),
            "/name Microsoft.Sound"
        );
        assert_eq!(
            ControlPanelItem::NetworkConnections
                .launch()
                .control_exe_args(),
            "ncpa.cpl"
        );
    }
}
