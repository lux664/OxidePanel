//! One row per shim variant, both directions.

use std::net::{IpAddr, Ipv4Addr};

use op_proto as p;
use op_win::network as net;
use op_win::personal::admin::PersonalAdminRequest;
use op_win::power::PowerHelperRequest;
use op_win::services::{ServiceState as WinState, StartMode};
use op_win::startup::{AdminError, AdminRequest, ApprovedList};

use super::super::Failure;
use super::super::channels::{admin_error, net_error, personal_error, power_error};
use super::*;

const TEXT: &str = "{00112233-4455-6677-8899-AABBCCDDEEFF}";

fn g() -> net::Guid {
    net::Guid::parse(TEXT).unwrap()
}

fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(a, b, c, d))
}

fn ok(r: Result<p::Request, Failure>) -> p::Request {
    let r = r.expect("converts");
    r.validate().expect("the converted request is valid");
    r
}

#[test]
fn guid_bytes_are_the_windows_in_memory_layout() {
    let b = guid(&g()).unwrap();
    assert_eq!(
        b.0,
        [
            0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF
        ]
    );
    assert_eq!(b.to_string(), TEXT);
    // The helper rebuilds a GUID from these bytes (Data1..3 little endian):
    // it must be the GUID the text names.
    let w = windows::core::GUID::from_u128(0x00112233_4455_6677_8899_AABBCCDDEEFF);
    let x = &b.0;
    assert_eq!(u32::from_le_bytes([x[0], x[1], x[2], x[3]]), w.data1);
    assert_eq!(u16::from_le_bytes([x[4], x[5]]), w.data2);
    assert_eq!(u16::from_le_bytes([x[6], x[7]]), w.data3);
    assert_eq!(&x[8..], &w.data4);
}

#[test]
fn every_apps_request_converts() {
    let rows: Vec<(AdminRequest, p::Request)> = vec![
        (
            AdminRequest::SetMachineStartupApproved {
                list: ApprovedList::Run32,
                name: "Agent".into(),
                enabled: false,
                expected_current: true,
            },
            p::Request::SetMachineStartupEnabled {
                entry: p::MachineStartupId {
                    location: p::MachineStartupLocation::HklmRun32,
                    name: "Agent".into(),
                },
                enabled: false,
                expected_current: true,
            },
        ),
        (
            AdminRequest::SetServiceStart {
                name: "Spooler".into(),
                start: StartMode::AutoDelayed,
                expected_current: StartMode::Manual,
            },
            p::Request::SetServiceStartType {
                service: p::ServiceName("Spooler".into()),
                start_type: p::StartType::AutomaticDelayed,
                expected_current: p::StartType::Manual,
            },
        ),
        (
            AdminRequest::StartService {
                name: "Spooler".into(),
                expected_state: WinState::Stopped,
            },
            p::Request::ControlService {
                service: p::ServiceName("Spooler".into()),
                action: p::ServiceAction::Start,
                expected_state: p::ServiceState::Stopped,
            },
        ),
        (
            AdminRequest::StopService {
                name: "Spooler".into(),
                expected_state: WinState::Running,
            },
            p::Request::ControlService {
                service: p::ServiceName("Spooler".into()),
                action: p::ServiceAction::Stop,
                expected_state: p::ServiceState::Running,
            },
        ),
    ];
    for (shim, want) in rows {
        assert_eq!(ok(admin_request(&shim)), want, "{shim:?}");
    }
    for (l, want) in [
        (ApprovedList::Run, p::MachineStartupLocation::HklmRun),
        (ApprovedList::Run32, p::MachineStartupLocation::HklmRun32),
        (
            ApprovedList::StartupFolder,
            p::MachineStartupLocation::CommonStartupFolder,
        ),
    ] {
        assert_eq!(startup_location(l), want);
    }
    for (m, want) in [
        (StartMode::Auto, p::StartType::Automatic),
        (StartMode::AutoDelayed, p::StartType::AutomaticDelayed),
        (StartMode::Manual, p::StartType::Manual),
        (StartMode::Disabled, p::StartType::Disabled),
    ] {
        assert_eq!(start_type(m), want);
    }
    assert!(matches!(
        admin_request(&AdminRequest::SetTaskEnabled {
            path: r"\X".into(),
            enabled: true
        }),
        Err(Failure::Unsupported(_))
    ));
}

#[test]
fn every_network_request_converts() {
    let adapter = p::AdapterGuid(guid(&g()).unwrap());
    let auto = |fallback_udp| {
        Some(net::DohSetting {
            template: net::DohTemplate::Auto,
            fallback_udp,
        })
    };
    let custom = Some(net::DohSetting {
        template: net::DohTemplate::Custom("https://dns.example/dns-query".into()),
        fallback_udp: false,
    });
    let dns = net::HelperRequest::SetDnsServers {
        adapter: g(),
        family: net::IpFamily::V4,
        servers: vec![
            net::DnsServer {
                addr: v4(1, 1, 1, 1),
                doh: auto(true),
            },
            net::DnsServer::plain(v4(1, 0, 0, 1)),
        ],
        expected_current: vec![net::DnsServer {
            addr: v4(9, 9, 9, 9),
            doh: custom.clone(),
        }],
    };
    assert_eq!(
        ok(net_request(&dns)),
        p::Request::SetDnsServers {
            adapter,
            family: p::IpFamily::V4,
            servers: vec![
                p::DnsServer {
                    addr: v4(1, 1, 1, 1),
                    doh: p::DohPreset::WellKnown {
                        fallback_to_plain: true
                    },
                },
                p::DnsServer::plain(v4(1, 0, 0, 1)),
            ],
            // A custom template already set is only ever "Other".
            expected_current: p::DnsConfig {
                servers: vec![p::DnsServer {
                    addr: v4(9, 9, 9, 9),
                    doh: p::DohPreset::Other,
                }],
            },
        }
    );
    // A custom template as a target is refused: no URL crosses the pipe.
    let custom_target = net::HelperRequest::SetDnsServers {
        adapter: g(),
        family: net::IpFamily::V4,
        servers: vec![net::DnsServer {
            addr: v4(9, 9, 9, 9),
            doh: custom,
        }],
        expected_current: vec![],
    };
    assert!(matches!(
        net_request(&custom_target),
        Err(Failure::Unsupported(_))
    ));

    let st = net::Ipv4Config::Static {
        address: Ipv4Addr::new(192, 168, 1, 20),
        prefix_len: 24,
        gateway: Some(Ipv4Addr::new(192, 168, 1, 1)),
    };
    assert_eq!(
        ok(net_request(&net::HelperRequest::SetIpv4Config {
            adapter: g(),
            config: st,
            expected_current: net::Ipv4Config::Dhcp,
        })),
        p::Request::SetIpv4Config {
            adapter,
            config: p::Ipv4Config::Static {
                address: Ipv4Addr::new(192, 168, 1, 20),
                prefix_len: 24,
                gateway: Some(Ipv4Addr::new(192, 168, 1, 1)),
            },
            expected_current: p::Ipv4Config::Dhcp,
        }
    );
    assert_eq!(
        ok(net_request(&net::HelperRequest::SetAdapterEnabled {
            adapter: g(),
            enabled: false,
            expected_current: true,
        })),
        p::Request::SetAdapterEnabled {
            adapter,
            enabled: false,
            expected_current: true,
        }
    );
    assert_eq!(
        ok(net_request(&net::HelperRequest::SetNetworkCategory {
            network: g(),
            category: net::NetCategory::Private,
            expected_current: net::NetCategory::Domain,
        })),
        p::Request::SetNetworkCategory {
            network: p::NetworkId(guid(&g()).unwrap()),
            category: p::NetworkCategory::Private,
            expected_current: p::NetworkCategory::DomainAuthenticated,
        }
    );
    assert!(matches!(
        net_request(&net::HelperRequest::SetNetworkCategory {
            network: g(),
            category: net::NetCategory::Domain,
            expected_current: net::NetCategory::Public,
        }),
        Err(Failure::Unsupported(_))
    ));
    assert_eq!(
        ok(net_request(&net::HelperRequest::FlushDnsCache)),
        p::Request::FlushDnsCache
    );
}

#[test]
fn hosts_text_becomes_lines_and_the_digest_is_of_the_bytes_read() {
    let current = "\u{feff}# Copyright\r\n127.0.0.1 localhost\r\n";
    let text = "# Copyright\r\n127.0.0.1 localhost\r\n# 10.0.0.9 nas.test # old\r\n";
    let r = ok(net_request(&net::HelperRequest::WriteHostsFile {
        text: text.into(),
        expected_current: current.into(),
    }));
    match r {
        p::Request::SetHostsFile {
            lines,
            expected_digest,
        } => {
            assert_eq!(lines, p::hosts::parse(text));
            assert_eq!(lines.len(), 3);
            // The helper digests the raw file, BOM and CRLF included.
            assert_eq!(expected_digest, p::win::sha256(current.as_bytes()));
            assert_eq!(
                p::hosts::parse_bytes(&p::hosts::render(&lines)),
                Some(lines)
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_power_and_clock_request_converts() {
    assert_eq!(
        power_request(&PowerHelperRequest::SetHibernation {
            enabled: false,
            expected_current: true
        }),
        p::Request::SetHibernation {
            enabled: false,
            expected_current: true
        }
    );
    assert_eq!(
        power_request(&PowerHelperRequest::SetFastStartup {
            enabled: true,
            expected_current: false
        }),
        p::Request::SetFastStartup {
            enabled: true,
            expected_current: false
        }
    );
    let rows = vec![
        (
            PersonalAdminRequest::SetSystemTime {
                unix_seconds: 1_800_000_000,
            },
            p::Request::SetSystemTime {
                unix_seconds: 1_800_000_000,
            },
        ),
        (
            PersonalAdminRequest::SetAutoTime {
                enabled: false,
                expected_current: true,
            },
            p::Request::SetAutoTime {
                enabled: false,
                expected_current: true,
            },
        ),
        (
            PersonalAdminRequest::SetAutoTimeZone {
                enabled: true,
                expected_current: false,
            },
            p::Request::SetAutoTimeZone {
                enabled: true,
                expected_current: false,
            },
        ),
        (PersonalAdminRequest::SyncNow, p::Request::SyncTimeNow),
        (
            PersonalAdminRequest::SetTimeZone {
                key: "GMT Standard Time".into(),
                auto_dst: false,
                expected_key: "W. Europe Standard Time".into(),
                expected_auto_dst: true,
            },
            p::Request::SetTimeZone {
                setting: p::TimeZoneSetting {
                    zone: p::TimeZoneId("GMT Standard Time".into()),
                    auto_dst: false,
                },
                expected_current: p::TimeZoneSetting {
                    zone: p::TimeZoneId("W. Europe Standard Time".into()),
                    auto_dst: true,
                },
            },
        ),
    ];
    for (shim, want) in rows {
        assert_eq!(ok(Ok(personal_request(&shim))), want, "{shim:?}");
    }
}

#[test]
fn failures_map_into_each_area() {
    use op_win::network::NetError;
    use op_win::personal::admin::PersonalAdminError;
    use op_win::power::PowerError;
    let conflict = Failure::Refused(p::HelperError::Conflict {
        actual: p::Snapshot::Enabled(true),
    });
    let not_found = Failure::Refused(p::HelperError::not_found("service"));
    let rows = [
        Failure::NotAllowed("x".into()),
        Failure::Declined,
        Failure::StartFailed("x".into()),
        Failure::VersionMismatch { helper_version: 9 },
        Failure::Lost,
        conflict.clone(),
        not_found.clone(),
        Failure::Refused(p::HelperError::policy("protected")),
        Failure::Refused(p::HelperError::os(5)),
        Failure::Refused(p::HelperError::NotImplemented),
        Failure::Unsupported("no".into()),
    ];
    for f in &rows {
        // Every failure has a sentence, and only "not allowed" means the
        // "needs administrator" state.
        assert!(!f.message().is_empty());
        let unreachable = f.is_not_allowed();
        assert_eq!(
            admin_error(f) == AdminError::NotAvailable,
            unreachable,
            "{f:?}"
        );
        assert_eq!(
            personal_error(f) == PersonalAdminError::NotAvailable,
            unreachable
        );
        assert_eq!(
            matches!(
                net_error(f, net::HelperRequest::FlushDnsCache),
                NetError::NeedsHelper(_)
            ),
            unreachable
        );
        let req = PowerHelperRequest::SetHibernation {
            enabled: true,
            expected_current: false,
        };
        assert_eq!(
            matches!(power_error(f, req), PowerError::NeedsHelper(_)),
            unreachable
        );
    }
    assert!(matches!(
        net_error(&conflict, net::HelperRequest::FlushDnsCache),
        NetError::Conflict(_)
    ));
    assert!(matches!(
        net_error(&not_found, net::HelperRequest::FlushDnsCache),
        NetError::NotFound(_)
    ));
    assert!(
        matches!(admin_error(&Failure::Declined), AdminError::Refused(m) if m.contains("declined"))
    );
    assert!(matches!(admin_error(&Failure::Lost), AdminError::Failed(_)));
}

/// The helper's power allowlist is exactly the page's curated settings:
/// the same GUIDs, and a request value is accepted by the helper exactly
/// when the page itself would offer it (every value up to the limit, and
/// none beyond it).
#[test]
fn the_power_allowlist_is_the_pages_settings_with_the_same_values() {
    use op_win::power::PowerSetting;
    assert_eq!(p::POWER_SETTING_ALLOWLIST.len(), PowerSetting::ALL.len());
    for s in PowerSetting::ALL {
        let id = p::PowerSettingId {
            subgroup: p::Guid::from_u128(s.subgroup()),
            setting: p::Guid::from_u128(s.guid()),
        };
        let allowed = p::allowed_power_setting(&id)
            .unwrap_or_else(|| panic!("{} is not on the helper's allowlist", s.id()));
        assert_eq!(allowed.name, s.id());
        for v in [
            0,
            1,
            allowed.max / 2,
            allowed.max,
            allowed.max + 1,
            u32::MAX,
        ] {
            let request = p::Request::SetPowerSetting {
                scheme: p::Guid::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e),
                setting: id,
                source: p::PowerSource::Dc,
                value: v,
                expected_current: 0,
            };
            assert_eq!(
                request.validate().is_ok(),
                s.validate(v).is_ok(),
                "{} = {v}",
                s.id()
            );
        }
    }
}
