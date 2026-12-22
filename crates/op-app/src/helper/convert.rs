//! op-win's machine-write shims → `op_proto::Request`, and the helper's
//! answers back into each shim's error type.
//!
//! op-win cannot depend on op-proto, so this is the one place the two meet.
//! Every match is exhaustive in both directions (no `_` arm): adding a
//! variant on either side fails to compile here until it is mapped.
//!
//! A shim value the closed request set cannot carry is refused here, before
//! any launch: a scheduled-task path, a custom DNS-over-HTTPS template, the
//! domain network category as a target, a hosts file that would not survive
//! the helper's line model.

use op_proto as p;
use op_win::network as net;
use op_win::personal::admin::PersonalAdminRequest;
use op_win::power::PowerHelperRequest;
use op_win::services::{ServiceState as WinState, StartMode};
use op_win::startup::{AdminRequest, ApprovedList};

use super::Failure;

/// Why a shim request has no protocol equivalent. The text is shown as is.
fn unsupported(why: &str) -> Failure {
    Failure::Unsupported(why.to_string())
}

// ------------------------------------------------------------------ GUIDs

/// op-win's GUID text (`{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`) as the
/// in-memory `GUID` bytes the helper hands to Windows (Data1..3 little
/// endian). The one conversion for adapters, networks, interfaces and power
/// schemes.
pub fn guid(g: &net::Guid) -> Result<p::Guid, Failure> {
    let hex: String = g
        .as_str()
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    if hex.len() != 32 {
        return Err(unsupported("That identifier is not a valid GUID."));
    }
    u128::from_str_radix(&hex, 16)
        .map(p::Guid::from_u128)
        .map_err(|_| unsupported("That identifier is not a valid GUID."))
}

// ------------------------------------------------------------------ apps

fn start_type(m: StartMode) -> p::StartType {
    match m {
        StartMode::Auto => p::StartType::Automatic,
        StartMode::AutoDelayed => p::StartType::AutomaticDelayed,
        StartMode::Manual => p::StartType::Manual,
        StartMode::Disabled => p::StartType::Disabled,
    }
}

fn service_state(s: WinState) -> p::ServiceState {
    match s {
        WinState::Stopped => p::ServiceState::Stopped,
        WinState::StartPending => p::ServiceState::StartPending,
        WinState::StopPending => p::ServiceState::StopPending,
        WinState::Running => p::ServiceState::Running,
        WinState::ContinuePending => p::ServiceState::ContinuePending,
        WinState::PausePending => p::ServiceState::PausePending,
        WinState::Paused => p::ServiceState::Paused,
    }
}

fn startup_location(l: ApprovedList) -> p::MachineStartupLocation {
    match l {
        ApprovedList::Run => p::MachineStartupLocation::HklmRun,
        ApprovedList::Run32 => p::MachineStartupLocation::HklmRun32,
        ApprovedList::StartupFolder => p::MachineStartupLocation::CommonStartupFolder,
    }
}

/// The apps area's shim (startup entries and services).
pub fn admin_request(r: &AdminRequest) -> Result<p::Request, Failure> {
    Ok(match r {
        AdminRequest::SetMachineStartupApproved {
            list,
            name,
            enabled,
            expected_current,
        } => p::Request::SetMachineStartupEnabled {
            entry: p::MachineStartupId {
                location: startup_location(*list),
                name: name.clone(),
            },
            enabled: *enabled,
            expected_current: *expected_current,
        },
        // Owner decision pending: the helper takes no task path.
        AdminRequest::SetTaskEnabled { .. } => {
            return Err(unsupported(
                "OxidePanel cannot turn this scheduled task on or off yet, so nothing was \
                 changed. Task Scheduler can.",
            ));
        }
        AdminRequest::SetServiceStart {
            name,
            start,
            expected_current,
        } => p::Request::SetServiceStartType {
            service: p::ServiceName(name.clone()),
            start_type: start_type(*start),
            expected_current: start_type(*expected_current),
        },
        AdminRequest::StartService {
            name,
            expected_state,
        } => p::Request::ControlService {
            service: p::ServiceName(name.clone()),
            action: p::ServiceAction::Start,
            expected_state: service_state(*expected_state),
        },
        AdminRequest::StopService {
            name,
            expected_state,
        } => p::Request::ControlService {
            service: p::ServiceName(name.clone()),
            action: p::ServiceAction::Stop,
            expected_state: service_state(*expected_state),
        },
    })
}

// ------------------------------------------------------------------ network

fn family(f: net::IpFamily) -> p::IpFamily {
    match f {
        net::IpFamily::V4 => p::IpFamily::V4,
        net::IpFamily::V6 => p::IpFamily::V6,
    }
}

/// A server the user asked for: a custom template cannot be sent.
fn dns_target(s: &net::DnsServer) -> Result<p::DnsServer, Failure> {
    let doh = match &s.doh {
        None => p::DohPreset::Off,
        Some(net::DohSetting {
            template: net::DohTemplate::Auto,
            fallback_udp,
        }) => p::DohPreset::WellKnown {
            fallback_to_plain: *fallback_udp,
        },
        Some(net::DohSetting {
            template: net::DohTemplate::Custom(_),
            ..
        }) => {
            return Err(unsupported(
                "A custom DNS-over-HTTPS address cannot be set yet, so nothing was changed. \
                 Encryption with the address Windows knows for this server can.",
            ));
        }
    };
    Ok(p::DnsServer { addr: s.addr, doh })
}

/// A server as read: a custom template is reported as `Other`.
fn dns_current(s: &net::DnsServer) -> p::DnsServer {
    let doh = match &s.doh {
        None => p::DohPreset::Off,
        Some(net::DohSetting {
            template: net::DohTemplate::Auto,
            fallback_udp,
        }) => p::DohPreset::WellKnown {
            fallback_to_plain: *fallback_udp,
        },
        Some(net::DohSetting {
            template: net::DohTemplate::Custom(_),
            ..
        }) => p::DohPreset::Other,
    };
    p::DnsServer { addr: s.addr, doh }
}

fn ipv4(c: &net::Ipv4Config) -> p::Ipv4Config {
    match c {
        net::Ipv4Config::Dhcp => p::Ipv4Config::Dhcp,
        net::Ipv4Config::Static {
            address,
            prefix_len,
            gateway,
        } => p::Ipv4Config::Static {
            address: *address,
            prefix_len: *prefix_len,
            gateway: *gateway,
        },
    }
}

fn category_target(c: net::NetCategory) -> Result<p::NetworkCategory, Failure> {
    match c {
        net::NetCategory::Public => Ok(p::NetworkCategory::Public),
        net::NetCategory::Private => Ok(p::NetworkCategory::Private),
        net::NetCategory::Domain => Err(unsupported(
            "A network cannot be set to Domain; Windows decides that.",
        )),
    }
}

fn category_current(c: net::NetCategory) -> p::NetworkCategory {
    match c {
        net::NetCategory::Public => p::NetworkCategory::Public,
        net::NetCategory::Private => p::NetworkCategory::Private,
        net::NetCategory::Domain => p::NetworkCategory::DomainAuthenticated,
    }
}

/// The hosts text as helper lines. Refused unless the lines read back as
/// the same lines, so nothing the user wrote is silently dropped.
pub fn hosts_lines(text: &str) -> Result<Vec<p::HostsLine>, Failure> {
    let lines = p::hosts::parse(text);
    let rendered = p::hosts::render(&lines);
    let again = p::hosts::parse_bytes(&rendered);
    if again.as_ref() != Some(&lines) {
        return Err(unsupported(
            "This hosts file has lines the administrator helper cannot write back exactly, \
             so nothing was changed.",
        ));
    }
    Ok(lines)
}

/// SHA-256 of the hosts file as read. op-win reads it as text, so a file
/// that is not valid UTF-8 never matches: the helper then refuses with a
/// conflict instead of writing over it.
#[cfg(windows)]
fn hosts_digest(current: &str) -> [u8; 32] {
    p::win::sha256(current.as_bytes())
}

/// The network area's shim.
pub fn net_request(r: &net::HelperRequest) -> Result<p::Request, Failure> {
    Ok(match r {
        net::HelperRequest::SetDnsServers {
            adapter,
            family: f,
            servers,
            expected_current,
        } => p::Request::SetDnsServers {
            adapter: p::AdapterGuid(guid(adapter)?),
            family: family(*f),
            servers: servers.iter().map(dns_target).collect::<Result<_, _>>()?,
            expected_current: p::DnsConfig {
                servers: expected_current.iter().map(dns_current).collect(),
            },
        },
        net::HelperRequest::SetIpv4Config {
            adapter,
            config,
            expected_current,
        } => p::Request::SetIpv4Config {
            adapter: p::AdapterGuid(guid(adapter)?),
            config: ipv4(config),
            expected_current: ipv4(expected_current),
        },
        net::HelperRequest::SetAdapterEnabled {
            adapter,
            enabled,
            expected_current,
        } => p::Request::SetAdapterEnabled {
            adapter: p::AdapterGuid(guid(adapter)?),
            enabled: *enabled,
            expected_current: *expected_current,
        },
        net::HelperRequest::SetNetworkCategory {
            network,
            category,
            expected_current,
        } => p::Request::SetNetworkCategory {
            network: p::NetworkId(guid(network)?),
            category: category_target(*category)?,
            expected_current: category_current(*expected_current),
        },
        net::HelperRequest::WriteHostsFile {
            text,
            expected_current,
        } => p::Request::SetHostsFile {
            lines: hosts_lines(text)?,
            expected_digest: hosts_digest(expected_current),
        },
        net::HelperRequest::FlushDnsCache => p::Request::FlushDnsCache,
    })
}

// ------------------------------------------------------------------ power

/// The power area's shim. Every variant has an equivalent.
pub fn power_request(r: &PowerHelperRequest) -> p::Request {
    match *r {
        PowerHelperRequest::SetHibernation {
            enabled,
            expected_current,
        } => p::Request::SetHibernation {
            enabled,
            expected_current,
        },
        PowerHelperRequest::SetFastStartup {
            enabled,
            expected_current,
        } => p::Request::SetFastStartup {
            enabled,
            expected_current,
        },
    }
}

// ------------------------------------------------------------------ date and time

/// The date-and-time shim. Every variant has an equivalent.
pub fn personal_request(r: &PersonalAdminRequest) -> p::Request {
    match r {
        PersonalAdminRequest::SetSystemTime { unix_seconds } => p::Request::SetSystemTime {
            unix_seconds: *unix_seconds,
        },
        PersonalAdminRequest::SetAutoTime {
            enabled,
            expected_current,
        } => p::Request::SetAutoTime {
            enabled: *enabled,
            expected_current: *expected_current,
        },
        PersonalAdminRequest::SetAutoTimeZone {
            enabled,
            expected_current,
        } => p::Request::SetAutoTimeZone {
            enabled: *enabled,
            expected_current: *expected_current,
        },
        PersonalAdminRequest::SyncNow => p::Request::SyncTimeNow,
        PersonalAdminRequest::SetTimeZone {
            key,
            auto_dst,
            expected_key,
            expected_auto_dst,
        } => p::Request::SetTimeZone {
            setting: p::TimeZoneSetting {
                zone: p::TimeZoneId(key.clone()),
                auto_dst: *auto_dst,
            },
            expected_current: p::TimeZoneSetting {
                zone: p::TimeZoneId(expected_key.clone()),
                auto_dst: *expected_auto_dst,
            },
        },
    }
}

#[cfg(test)]
mod tests;
