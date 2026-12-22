use super::*;
use crate::startup::{AdminRequest, WriteError};

fn names(list: &[ServiceInfo]) -> Vec<&str> {
    list.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn start_modes_from_raw() {
    assert_eq!(StartMode::from_raw(2, false), Some(StartMode::Auto));
    assert_eq!(StartMode::from_raw(2, true), Some(StartMode::AutoDelayed));
    // The delayed flag means nothing for other start types.
    assert_eq!(StartMode::from_raw(3, true), Some(StartMode::Manual));
    assert_eq!(StartMode::from_raw(4, false), Some(StartMode::Disabled));
    // Boot and system starts belong to drivers.
    assert_eq!(StartMode::from_raw(0, false), None);
    assert_eq!(StartMode::from_raw(1, false), None);
    for m in StartMode::ALL {
        assert_eq!(StartMode::from_journal_id(m.journal_id()), Some(m));
    }
    assert_eq!(StartMode::from_journal_id("nope"), None);
}

#[test]
fn states() {
    assert_eq!(ServiceState::from_raw(4), ServiceState::Running);
    assert_eq!(ServiceState::from_raw(1), ServiceState::Stopped);
    assert!(ServiceState::StartPending.is_active());
    assert!(!ServiceState::StopPending.is_active());
    assert_eq!(ServiceState::Paused.journal_id(), "running");
    assert_eq!(ServiceState::Stopped.journal_id(), "stopped");
}

#[test]
fn dependency_lists_drop_groups() {
    let raw = vec![
        "RpcSs".to_string(),
        "+NetworkProvider".into(),
        String::new(),
        "Tcpip".into(),
    ];
    assert_eq!(parse_dependencies(&raw), ["RpcSs", "Tcpip"]);
}

#[test]
fn names_are_validated() {
    assert!(validate_name("Spooler").is_ok());
    assert!(validate_name("My Service_1").is_ok());
    for bad in ["", "a\\b", "a/b", "a\0b", "a\nb"] {
        assert!(validate_name(bad).is_err(), "{bad:?}");
    }
    assert!(validate_name(&"x".repeat(257)).is_err());
    assert!(validate_for_change("rpcss").is_err(), "case-insensitive");
    assert!(validate_for_change("Spooler").is_ok());
    // Starting a core service is harmless and allowed by the name check.
    assert!(validate_name("RpcSs").is_ok());
}

#[test]
fn filter_searches_name_display_and_description() {
    let f = FakeServices::with_fixture();
    let mut list = f.list().unwrap();
    merge_config(&mut list, f.config().unwrap());
    let hits = |q: &str| list.iter().filter(|s| matches_filter(s, q)).count();
    assert_eq!(hits(""), list.len());
    assert_eq!(hits("contoso"), 2);
    assert_eq!(hits("sync"), 1);
    assert_eq!(hits("keeps things"), list.len(), "description text");
    assert_eq!(hits("contoso fabrikam"), 0);
}

#[test]
fn fast_list_has_no_config_until_merged() {
    let f = FakeServices::with_fixture();
    let mut list = f.list().unwrap();
    assert!(
        list.iter()
            .all(|s| s.start.is_none() && s.description.is_empty())
    );
    merge_config(&mut list, f.config().unwrap());
    let ui = list.iter().find(|s| s.name == "ContosoUi").unwrap();
    assert_eq!(ui.start, Some(StartMode::Manual));
    assert_eq!(ui.dependencies, ["ContosoBase"]);
    assert_eq!(ui.account, "LocalSystem");
    // A service with no config entry keeps what it had.
    let mut one = vec![ServiceInfo::basic(
        "Lonely",
        "Lonely",
        ServiceState::Stopped,
        true,
    )];
    merge_config(&mut one, f.config().unwrap());
    assert_eq!(one[0].start, None);
}

#[test]
fn stop_refuses_while_dependents_run_and_names_them() {
    let f = FakeServices::with_fixture();
    f.set_admin_connected(true);
    let e = f.stop("ContosoBase").unwrap_err();
    match e {
        WriteError::Refused(m) => assert!(m.contains("Contoso Interface"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(f.get("ContosoBase").unwrap().state, ServiceState::Running);
    // Stop the dependent first, then the base.
    assert_eq!(f.stop("ContosoUi").unwrap(), ServiceState::Stopped);
    assert_eq!(f.stop("ContosoBase").unwrap(), ServiceState::Stopped);
    assert_eq!(
        f.admin_requests(),
        vec![
            AdminRequest::StopService {
                name: "ContosoUi".into(),
                expected_state: ServiceState::Running,
            },
            AdminRequest::StopService {
                name: "ContosoBase".into(),
                expected_state: ServiceState::Running,
            },
        ]
    );
}

#[test]
fn start_and_stop_work_in_process_where_the_user_may() {
    let f = FakeServices::with_fixture();
    assert_eq!(f.start("LitwarePrint").unwrap(), ServiceState::Running);
    assert_eq!(f.stop("LitwarePrint").unwrap(), ServiceState::Stopped);
    assert!(f.admin_requests().is_empty(), "no helper involved");
}

#[test]
fn start_and_stop_need_the_helper_otherwise() {
    let f = FakeServices::with_fixture();
    let e = f.start("FabrikamSync").unwrap_err();
    assert_eq!(
        e,
        WriteError::NeedsAdmin(AdminRequest::StartService {
            name: "FabrikamSync".into(),
            expected_state: ServiceState::Stopped,
        })
    );
    assert_eq!(f.get("FabrikamSync").unwrap().state, ServiceState::Stopped);
    f.set_admin_connected(true);
    assert_eq!(f.start("FabrikamSync").unwrap(), ServiceState::Running);
}

#[test]
fn disabled_services_do_not_start() {
    let f = FakeServices::with_fixture();
    f.set_admin_connected(true);
    assert!(matches!(
        f.start("NorthwindOld"),
        Err(WriteError::Failed(_))
    ));
}

#[test]
fn start_type_changes_always_need_the_helper_and_return_the_previous_type() {
    let f = FakeServices::with_fixture();
    // Even a service the user may start and stop.
    let e = f
        .set_start("LitwarePrint", StartMode::Disabled)
        .unwrap_err();
    assert!(e.needs_admin());
    f.set_admin_connected(true);
    let prev = f.set_start("LitwarePrint", StartMode::Disabled).unwrap();
    assert_eq!(prev, StartMode::Manual);
    assert_eq!(
        f.start_mode("LitwarePrint").unwrap(),
        Some(StartMode::Disabled)
    );
    // Undo is the same call with the previous type.
    assert_eq!(
        f.set_start("LitwarePrint", prev).unwrap(),
        StartMode::Disabled
    );
    assert_eq!(
        f.start_mode("LitwarePrint").unwrap(),
        Some(StartMode::Manual)
    );
    // Setting the type it already has changes nothing and sends nothing.
    let before = f.admin_requests().len();
    f.set_start("LitwarePrint", StartMode::Manual).unwrap();
    assert_eq!(f.admin_requests().len(), before);
}

#[test]
fn protected_and_unknown_services_are_refused() {
    let f = FakeServices::with_fixture();
    f.set_admin_connected(true);
    assert!(matches!(f.stop("RpcSs"), Err(WriteError::Refused(_))));
    assert!(matches!(
        f.set_start("RpcSs", StartMode::Disabled),
        Err(WriteError::Refused(_))
    ));
    assert!(matches!(f.start("Nope"), Err(WriteError::NotFound(_))));
    assert!(matches!(f.stop("a\\b"), Err(WriteError::Refused(_))));
    assert!(f.admin_requests().is_empty());
}

#[test]
fn read_failures_are_errors() {
    let f = FakeServices::with_fixture();
    f.set_fail_reads(true);
    assert!(f.list().is_err());
    assert!(f.config().is_err());
    f.set_fail_reads(false);
    assert!(!names(&f.list().unwrap()).is_empty());
}

/// Real reads are side-effect free, so these run live and print nothing.
#[cfg(windows)]
#[test]
fn live_list_and_config_are_well_formed() {
    use crate::startup::NoAdmin;
    use std::sync::Arc;
    let s = SystemServices::new(Arc::new(NoAdmin));
    let mut list = s.list().expect("list");
    assert!(list.len() > 20, "a Windows install has dozens of services");
    assert!(list.iter().all(|x| !x.name.is_empty()));
    let cfg = s.config().expect("config");
    merge_config(&mut list, cfg);
    let with_start = list.iter().filter(|x| x.start.is_some()).count();
    assert!(
        with_start > list.len() / 2,
        "most services' start types are readable"
    );
    // State reads agree with the enumeration for a service that exists.
    let first = &list[0];
    assert!(s.state(&first.name).is_ok());
}

/// The real writer must refuse bad names before touching the SCM; this
/// never reaches a write.
#[cfg(windows)]
#[test]
fn live_writer_validates_before_acting() {
    use crate::startup::NoAdmin;
    use std::sync::Arc;
    let s = SystemServices::new(Arc::new(NoAdmin));
    assert!(matches!(s.stop("RpcSs"), Err(WriteError::Refused(_))));
    assert!(matches!(s.start(""), Err(WriteError::Refused(_))));
    assert!(matches!(
        s.set_start("a\\b", StartMode::Manual),
        Err(WriteError::Refused(_))
    ));
}
