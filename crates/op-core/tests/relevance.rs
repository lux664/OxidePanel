//! Table-driven relevance test over the full compiled-in Windows index.
//!
//! Each row is a thing people type and the entries that are a right answer.
//! The test passes a row when at least one right answer is among the first
//! three results. A result counts for an entry if it is the result's entry or
//! one of its `alternates` (the other routes to the same setting).
//!
//! Run `cargo test -p op-core --test relevance -- --nocapture` to see every
//! row with its top results.

#![allow(clippy::print_stdout)]

use op_core::SearchIndex;
use op_core::index::WINDOWS_ENTRIES;

/// `(query, right answers)`.
const CASES: &[(&str, &[&str])] = &[
    // Network
    ("wifi", &["ms.network-wifi"]),
    ("wi-fi", &["ms.network-wifi"]),
    (
        "wifi password",
        &["ms.network-wifisettings", "ms.network-wifi"],
    ),
    ("wireless", &["ms.network-wifi"]),
    ("forget wifi network", &["ms.network-wifisettings"]),
    (
        "dns",
        &[
            "ms.network-ethernet",
            "ms.network-wifi",
            "cpl.ncpa",
            "ms.network-advancedsettings",
        ],
    ),
    (
        "change dns",
        &[
            "ms.network-ethernet",
            "ms.network-wifi",
            "cpl.ncpa",
            "ms.network-advancedsettings",
        ],
    ),
    (
        "ip",
        &[
            "ms.network-ethernet",
            "ms.network-wifi",
            "cpl.ncpa",
            "ms.network-advancedsettings",
        ],
    ),
    (
        "ip address",
        &[
            "ms.network-ethernet",
            "ms.network-wifi",
            "cpl.ncpa",
            "ms.network-advancedsettings",
        ],
    ),
    (
        "static ip",
        &[
            "ms.network-ethernet",
            "ms.network-wifi",
            "cpl.ncpa",
            "ms.network-advancedsettings",
        ],
    ),
    ("proxy", &["ms.network-proxy"]),
    ("proxy server", &["ms.network-proxy"]),
    ("vpn", &["ms.network-vpn"]),
    ("airplane mode", &["ms.network-airplanemode"]),
    ("flight mode", &["ms.network-airplanemode"]),
    ("hotspot", &["ms.network-mobilehotspot"]),
    ("ethernet", &["ms.network-ethernet"]),
    (
        "network adapters",
        &["cpl.ncpa", "ms.network-advancedsettings"],
    ),
    ("ncpa.cpl", &["cpl.ncpa"]),
    (
        "firewall",
        &["ms.network-firewall", "cp.Microsoft.WindowsFirewall"],
    ),
    (
        "allow app through firewall",
        &["cp.Microsoft.WindowsFirewall.Apps"],
    ),
    (
        "network sharing",
        &[
            "ms.network-advancedsharing",
            "cp.Microsoft.NetworkAndSharingCenter",
        ],
    ),
    ("data usage", &["ms.datausage"]),
    ("netwrok", &["ms.network", "ms.network-status"]),
    ("wireles", &["ms.network-wifi"]),
    // Apps and startup
    (
        "uninstall app",
        &[
            "ms.appsfeatures",
            "cp.Microsoft.ProgramsAndFeatures",
            "cpl.appwiz",
        ],
    ),
    (
        "uninstall program",
        &[
            "ms.appsfeatures",
            "cp.Microsoft.ProgramsAndFeatures",
            "cpl.appwiz",
        ],
    ),
    ("installed apps", &["ms.appsfeatures"]),
    (
        "programs and features",
        &[
            "cp.Microsoft.ProgramsAndFeatures",
            "cpl.appwiz",
            "ms.appsfeatures",
        ],
    ),
    ("appwiz.cpl", &["cpl.appwiz"]),
    ("startup apps", &["ms.startupapps"]),
    ("startup programs", &["ms.startupapps"]),
    ("autostart", &["ms.startupapps"]),
    ("run at startup", &["ms.startupapps"]),
    ("startup folder", &["cmd.shell.startup"]),
    ("default apps", &["ms.defaultapps"]),
    (
        "default browser",
        &["ms.defaultbrowsersettings", "ms.defaultapps"],
    ),
    (
        "file association",
        &["ms.defaultapps", "cp.Microsoft.DefaultPrograms.FileAssoc"],
    ),
    (
        "optional features",
        &["ms.optionalfeatures", "cmd.optionalfeatures"],
    ),
    (
        "windows features",
        &["cmd.optionalfeatures", "ms.optionalfeatures"],
    ),
    ("services", &["msc.services"]),
    ("task manager", &["cmd.taskmgr"]),
    ("task scheduler", &["msc.taskschd"]),
    ("background apps", &["ms.privacy-backgroundapps"]),
    // Power and system
    ("path variable", &["cmd.EnvironmentVariables"]),
    ("environment variables", &["cmd.EnvironmentVariables"]),
    ("edit path", &["cmd.EnvironmentVariables"]),
    (
        "power plan",
        &["ms.powersleep", "cp.Microsoft.PowerOptions", "cpl.powercfg"],
    ),
    ("sleep", &["ms.powersleep"]),
    ("screen timeout", &["ms.powersleep"]),
    ("battery", &["ms.powersleep", "ms.batterysaver"]),
    ("battery saver", &["ms.batterysaver"]),
    ("hibernate", &["ms.powersleep", "cpl.powercfg.advanced"]),
    ("display resolution", &["ms.display"]),
    ("resolution", &["ms.display"]),
    ("brightness", &["ms.display"]),
    ("refresh rate", &["ms.display-advanced", "ms.display"]),
    ("multiple monitors", &["ms.display", "cmd.DisplaySwitch"]),
    ("night light", &["ms.nightlight"]),
    ("sound", &["ms.sound"]),
    ("volume", &["ms.sound", "ms.apps-volume", "cmd.SndVol"]),
    ("microphone", &["ms.privacy-microphone", "ms.sound"]),
    ("speakers", &["ms.sound", "cpl.mmsys.playback"]),
    ("storage", &["ms.storagesense"]),
    ("disk cleanup", &["cmd.cleanmgr", "ms.storagesense"]),
    ("free up space", &["ms.storagesense", "cmd.cleanmgr"]),
    ("disk management", &["msc.diskmgmt", "ms.disksandvolumes"]),
    ("format drive", &["msc.diskmgmt", "ms.disksandvolumes"]),
    ("about", &["ms.about"]),
    (
        "rename pc",
        &["ms.about", "cmd.SystemPropertiesComputerName"],
    ),
    (
        "computer name",
        &["cmd.SystemPropertiesComputerName", "ms.about"],
    ),
    ("windows version", &["cmd.winver", "ms.about"]),
    (
        "device manager",
        &["msc.devmgmt", "cp.Microsoft.DeviceManager"],
    ),
    ("devmgmt.msc", &["msc.devmgmt"]),
    ("drivers", &["msc.devmgmt", "cp.Microsoft.DeviceManager"]),
    ("event viewer", &["msc.eventvwr"]),
    ("registry", &["cmd.regedit"]),
    ("regedit", &["cmd.regedit"]),
    ("group policy", &["msc.gpedit"]),
    (
        "system restore",
        &["cmd.rstrui", "cmd.SystemPropertiesProtection"],
    ),
    (
        "restore point",
        &["cmd.SystemPropertiesProtection", "cmd.rstrui"],
    ),
    ("reset pc", &["ms.recovery"]),
    ("recovery", &["ms.recovery"]),
    (
        "bitlocker",
        &[
            "cp.Microsoft.BitLockerDriveEncryption",
            "ms.deviceencryption",
        ],
    ),
    (
        "remote desktop",
        &[
            "ms.remotedesktop",
            "cmd.mstsc",
            "cmd.SystemPropertiesRemote",
        ],
    ),
    ("sysdm.cpl", &["cpl.sysdm", "cmd.SystemPropertiesAdvanced"]),
    (
        "virtual memory",
        &[
            "cmd.SystemPropertiesPerformance",
            "cmd.SystemPropertiesAdvanced",
        ],
    ),
    ("windows update", &["ms.windowsupdate"]),
    (
        "check for updates",
        &["ms.windowsupdate-action", "ms.windowsupdate"],
    ),
    ("update history", &["ms.windowsupdate-history"]),
    (
        "uninstall updates",
        &[
            "ms.windowsupdate-uninstallupdates",
            "cmd.shell.InstalledUpdates",
        ],
    ),
    (
        "windows security",
        &["ms.windowsdefender", "cmd.proto.defender"],
    ),
    (
        "virus",
        &[
            "ms.security-virusandthreatprotection",
            "cmd.proto.defender.threat",
        ],
    ),
    ("uac", &["cmd.UserAccountControlSettings"]),
    ("user account control", &["cmd.UserAccountControlSettings"]),
    // Personal and devices
    ("bluetooth", &["ms.bluetooth"]),
    ("bt", &["ms.bluetooth"]),
    ("blutooth", &["ms.bluetooth"]),
    ("pair headphones", &["ms.bluetooth"]),
    (
        "mouse speed",
        &["ms.mousetouchpad", "cpl.main.pointeroptions", "cpl.main"],
    ),
    (
        "pointer speed",
        &["ms.mousetouchpad", "cpl.main.pointeroptions", "cpl.main"],
    ),
    ("mouse", &["ms.mousetouchpad", "cpl.main"]),
    ("touchpad", &["ms.devices-touchpad"]),
    (
        "keyboard",
        &[
            "ms.keyboard",
            "ms.devices-keyboard",
            "cp.Microsoft.Keyboard",
        ],
    ),
    (
        "keybord",
        &[
            "ms.keyboard",
            "ms.devices-keyboard",
            "cp.Microsoft.Keyboard",
        ],
    ),
    (
        "keyboard layout",
        &["ms.regionlanguage", "ms.keyboard", "ms.typing"],
    ),
    (
        "default printer",
        &["ms.printers", "cp.Microsoft.DevicesAndPrinters"],
    ),
    (
        "add printer",
        &["ms.printers", "cp.Microsoft.DevicesAndPrinters"],
    ),
    ("printr", &["ms.printers"]),
    ("scanner", &["ms.printers"]),
    (
        "time zone",
        &["ms.dateandtime", "cp.Microsoft.DateAndTime", "cpl.timedate"],
    ),
    ("date and time", &["ms.dateandtime"]),
    ("clock", &["ms.dateandtime", "cpl.timedate.clocks"]),
    ("language", &["ms.regionlanguage"]),
    (
        "region",
        &[
            "ms.regionformatting",
            "ms.regionlanguage",
            "cp.Microsoft.RegionAndLanguage",
        ],
    ),
    ("dark mode", &["ms.personalization-colors", "ms.themes"]),
    ("accent color", &["ms.personalization-colors"]),
    ("wallpaper", &["ms.personalization-background"]),
    (
        "lock screen",
        &["ms.lockscreen", "ms.personalization-lockscreen"],
    ),
    ("taskbar", &["ms.taskbar"]),
    ("start menu", &["ms.personalization-start"]),
    ("themes", &["ms.themes"]),
    ("fonts", &["ms.fonts", "cp.Microsoft.Fonts"]),
    ("screen saver", &["cpl.desk.screensaver"]),
    ("sign in", &["ms.signinoptions"]),
    (
        "windows hello",
        &[
            "ms.signinoptions",
            "ms.signinoptions-launchfaceenrollment",
            "ms.signinoptions-launchfingerprintenrollment",
        ],
    ),
    (
        "fingerprint",
        &[
            "ms.signinoptions-launchfingerprintenrollment",
            "ms.signinoptions",
        ],
    ),
    (
        "pin",
        &["ms.signinoptions-launchpinenrollment", "ms.signinoptions"],
    ),
    ("password", &["ms.signinoptions", "cmd.keymgr"]),
    (
        "user accounts",
        &["ms.otherusers", "cp.Microsoft.UserAccounts", "ms.yourinfo"],
    ),
    ("add user", &["ms.otherusers"]),
    (
        "credential manager",
        &["cp.Microsoft.CredentialManager", "cmd.keymgr"],
    ),
    ("notifications", &["ms.notifications"]),
    ("do not disturb", &["ms.quiethours"]),
    ("focus assist", &["ms.quiethours"]),
    ("clipboard", &["ms.clipboard"]),
    ("game mode", &["ms.gaming-gamemode"]),
    ("game bar", &["ms.gaming-gamebar"]),
    ("accessibility", &["ms.easeofaccess"]),
    ("narrator", &["ms.easeofaccess-narrator", "cmd.narrator"]),
    ("magnifier", &["ms.easeofaccess-magnifier", "cmd.magnify"]),
    ("high contrast", &["ms.easeofaccess-highcontrast"]),
    ("on screen keyboard", &["cmd.osk"]),
    ("camera", &["ms.privacy-webcam", "ms.camera"]),
    ("webcam", &["ms.privacy-webcam", "ms.camera"]),
    ("location", &["ms.privacy-location"]),
    (
        "privacy",
        &["ms.privacy", "ms.privacy-general", "ms.security"],
    ),
    ("game controller", &["cpl.joy"]),
    ("multitasking", &["ms.multitasking"]),
    ("snap windows", &["ms.multitasking"]),
    ("hosts file", &["cmd.hostsfolder"]),
];

fn index() -> SearchIndex {
    SearchIndex::new(WINDOWS_ENTRIES.iter().copied())
}

#[test]
fn relevance_table() {
    assert!(CASES.len() >= 60, "{} cases", CASES.len());
    let idx = index();
    let known: std::collections::HashSet<&str> = WINDOWS_ENTRIES.iter().map(|e| e.id).collect();
    let mut failures = Vec::new();
    let mut first = 0usize;
    for (query, want) in CASES {
        for w in *want {
            if !known.contains(w) {
                failures.push(format!("{query:?}: unknown id {w} in the table"));
            }
        }
        let hits = idx.search(query, 10);
        let rank = hits.iter().position(|h| {
            want.contains(&h.entry.id) || h.alternates.iter().any(|a| want.contains(&a.id))
        });
        if rank == Some(0) {
            first += 1;
        }
        let top: Vec<String> = hits
            .iter()
            .take(3)
            .map(|h| format!("{} [{}]", h.entry.id, h.entry.title))
            .collect();
        if std::env::var_os("RELEVANCE_VERBOSE").is_some() {
            println!("{query:<28} rank={rank:?} {top:?}");
        }
        if !matches!(rank, Some(0..=2)) {
            failures.push(format!("{query:?}: wanted one of {want:?}, got {top:?}"));
        }
    }
    println!(
        "{} queries: {} first, {} in the top three, {} failing",
        CASES.len(),
        first,
        CASES.len() - failures.len(),
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "failing queries:\n{}",
        failures.join("\n")
    );
}

#[test]
fn every_entry_is_found_by_its_own_title() {
    let idx = index();
    for e in WINDOWS_ENTRIES {
        let hits = idx.search(e.title, 5);
        let found = hits
            .iter()
            .any(|h| h.entry.id == e.id || h.alternates.iter().any(|a| a.id == e.id));
        assert!(
            found,
            "{} is not in the top five for its own title {:?}",
            e.id, e.title
        );
    }
}

#[test]
fn every_entry_is_found_by_each_of_its_keywords() {
    // A keyword is something a person typed to find the entry, so the entry
    // (or another route to the same setting) should be easy to reach with it.
    let idx = index();
    let mut missing = Vec::new();
    for e in WINDOWS_ENTRIES {
        for kw in e.keywords {
            let hits = idx.search(kw, 10);
            let found = hits
                .iter()
                .any(|h| h.entry.id == e.id || h.alternates.iter().any(|a| a.id == e.id));
            if !found {
                missing.push(format!("{} / {kw:?}", e.id));
            }
        }
    }
    // Generic keywords ("settings", "properties") are shared by many entries
    // and cannot all be first; a handful of misses is the data, not a bug.
    assert!(
        missing.len() <= 12,
        "{} keywords miss their entry:\n{}",
        missing.len(),
        missing.join("\n")
    );
}

#[test]
fn a_native_page_outranks_and_hides_what_it_replaces() {
    use op_core::{Category, PageId, SettingEntry, SettingTarget};
    const DNS: PageId = PageId::new("network.dns");
    let native = SettingEntry::new(
        "network.dns",
        "DNS servers",
        "Set the DNS servers of an adapter",
        &["dns", "name server"],
        Category::Network,
        SettingTarget::page(DNS),
    )
    .replacing(&["ms.network-advancedsettings"]);
    let idx = SearchIndex::new(WINDOWS_ENTRIES.iter().copied().chain([native]));
    assert!(idx.dangling_replaces().is_empty());
    assert!(idx.entries().all(|e| e.id != "ms.network-advancedsettings"));
    assert_eq!(idx.len(), WINDOWS_ENTRIES.len());

    let hits = idx.search("dns", 5);
    assert_eq!(hits[0].entry.id, "network.dns");
    // The classic routes of the replaced entry stay reachable from it.
    let alt: Vec<&str> = hits[0].alternates.iter().map(|a| a.id).collect();
    assert!(alt.contains(&"cpl.ncpa"), "{alt:?}");
    // And the replaced entry is gone from every result.
    for q in [
        "dns",
        "network adapters",
        "adapter options",
        "advanced network",
    ] {
        assert!(
            idx.search(q, 20)
                .iter()
                .all(|h| h.entry.id != "ms.network-advancedsettings"
                    && h.alternates
                        .iter()
                        .all(|a| a.id != "ms.network-advancedsettings")),
            "{q}"
        );
    }
}
