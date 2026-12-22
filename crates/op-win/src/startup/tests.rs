use super::*;

fn run(scope: Scope, name: &str) -> StartupId {
    StartupId::Run {
        scope,
        view: RegView::Native,
        name: name.into(),
    }
}

#[test]
fn approved_bytes() {
    assert!(approved_enabled(None));
    assert!(approved_enabled(Some(&encode_enabled())));
    assert!(!approved_enabled(Some(&encode_disabled(5))));
    // Windows has been seen writing 0x06 for enabled and 0x07 for disabled:
    // only bit 0 counts.
    assert!(approved_enabled(Some(&[0x06, 0, 0, 0])));
    assert!(!approved_enabled(Some(&[
        0x07, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8
    ])));
    // An empty value is not a disable record.
    assert!(approved_enabled(Some(&[])));
}

#[test]
fn encoding_layout() {
    let on = encode_enabled();
    assert_eq!(on.len(), APPROVED_LEN);
    assert_eq!(&on[..4], &[2, 0, 0, 0]);
    assert!(on[4..].iter().all(|b| *b == 0));
    let off = encode_disabled(0x0102_0304_0506_0708);
    assert_eq!(&off[..4], &[3, 0, 0, 0]);
    assert_eq!(&off[4..], &0x0102_0304_0506_0708u64.to_le_bytes());
}

#[test]
fn filetime_epoch() {
    // 1970-01-01 in FILETIME ticks.
    assert_eq!(filetime_from_unix(0), 116_444_736_000_000_000);
}

#[test]
fn ids_round_trip_through_keys() {
    let ids = [
        run(Scope::User, "My App"),
        StartupId::Run {
            scope: Scope::Machine,
            view: RegView::Wow32,
            // A colon in the name must survive.
            name: "Vendor: Helper".into(),
        },
        StartupId::Folder {
            scope: Scope::User,
            file: "Notes.lnk".into(),
        },
        StartupId::Policy {
            scope: Scope::Machine,
            name: "P".into(),
        },
        StartupId::Task {
            path: r"\Vendor\Sync".into(),
        },
        StartupId::Packaged {
            family: "A.B_8wekyb3d8bbwe".into(),
            task: "Start".into(),
        },
    ];
    for id in ids {
        assert_eq!(
            StartupId::from_key(&id.to_key()),
            Some(id.clone()),
            "{id:?}"
        );
    }
}

#[test]
fn bad_keys_are_rejected() {
    for k in [
        "",
        "run",
        "run:user",
        "run:user:native",
        "run:user:native:",
        "run:root:native:x",
        "run:user:wide:x",
        "folder:user:",
        "task:",
        "pkg:onlyfamily",
        "pkg::task",
        "bogus:user:x",
        "run:user:native:a\0b",
    ] {
        assert_eq!(StartupId::from_key(k), None, "{k:?}");
    }
}

#[test]
fn access_by_source() {
    assert_eq!(run(Scope::User, "a").access(), Access::User);
    assert_eq!(run(Scope::Machine, "a").access(), Access::NeedsAdmin);
    assert_eq!(
        StartupId::Task { path: "\\t".into() }.access(),
        Access::NeedsAdmin
    );
    assert_eq!(
        StartupId::Packaged {
            family: "f".into(),
            task: "t".into()
        }
        .access(),
        Access::ReadOnly(ReadOnlyReason::Packaged)
    );
    assert_eq!(
        StartupId::Policy {
            scope: Scope::User,
            name: "p".into()
        }
        .access(),
        Access::ReadOnly(ReadOnlyReason::Policy)
    );
}

#[test]
fn approved_key_picks_the_right_list() {
    let k = |id: &StartupId| id.approved_key().unwrap();
    assert_eq!(k(&run(Scope::User, "a")).list, ApprovedList::Run);
    let wow = StartupId::Run {
        scope: Scope::Machine,
        view: RegView::Wow32,
        name: "a".into(),
    };
    assert_eq!(k(&wow).list, ApprovedList::Run32);
    assert_eq!(k(&wow).scope, Scope::Machine);
    let folder = StartupId::Folder {
        scope: Scope::Machine,
        file: "x.lnk".into(),
    };
    assert_eq!(k(&folder).list, ApprovedList::StartupFolder);
    assert!(
        StartupId::Task { path: "t".into() }
            .approved_key()
            .is_none()
    );
}

#[test]
fn display_names() {
    assert_eq!(
        family_display_name("Vendor.App_8wekyb3d8bbwe"),
        "Vendor.App"
    );
    assert_eq!(family_display_name("NoPublisher"), "NoPublisher");
    assert_eq!(task_display_name(r"\Vendor\Updater"), "Updater");
    assert_eq!(folder_display_name("Notes.LNK"), "Notes");
    assert_eq!(folder_display_name("tool.url"), "tool");
    assert_eq!(folder_display_name("run.bat"), "run.bat");
}

#[test]
fn microsoft_tasks_are_hidden() {
    assert!(!is_user_visible_task(
        r"\Microsoft\Windows\Defrag\Scheduled"
    ));
    assert!(!is_user_visible_task(r"\MICROSOFT\WINDOWS\X"));
    assert!(is_user_visible_task(r"\Microsoft Edge Update"));
    assert!(is_user_visible_task(r"\Vendor\Sync"));
}

fn raw_fixture() -> RawStartup {
    let mut raw = RawStartup::default();
    raw.runs.push(RawRun {
        scope: Scope::User,
        view: RegView::Native,
        name: "beta".into(),
        command: "b.exe".into(),
    });
    raw.runs.push(RawRun {
        scope: Scope::Machine,
        view: RegView::Wow32,
        name: "Alpha".into(),
        command: "a.exe".into(),
    });
    raw.folders.push(RawFolderFile {
        scope: Scope::User,
        file: "Gamma.lnk".into(),
        path: r"C:\s\Gamma.lnk".into(),
    });
    raw.policies.push(RawPolicy {
        scope: Scope::Machine,
        name: "Delta".into(),
        command: "d.exe".into(),
    });
    raw.tasks.push(RawTask {
        path: r"\V\Epsilon".into(),
        enabled: false,
        command: "e.exe -x".into(),
    });
    raw.packaged.push(RawPackaged {
        family: "Zeta.App_abc".into(),
        task: "T".into(),
        state: 1,
    });
    raw.packaged.push(RawPackaged {
        family: "Eta.App_abc".into(),
        task: "T".into(),
        state: 4,
    });
    raw
}

#[test]
fn assemble_merges_every_source_sorted() {
    let items = assemble(&raw_fixture());
    let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Alpha", "beta", "Delta", "Epsilon", "Eta.App", "Gamma", "Zeta.App"
        ]
    );
    let by = |n: &str| items.iter().find(|i| i.name == n).unwrap();
    assert_eq!(by("Alpha").source, StartupSource::RunMachine32);
    assert_eq!(by("Alpha").access, Access::NeedsAdmin);
    assert_eq!(by("beta").source, StartupSource::RunUser);
    assert_eq!(by("beta").access, Access::User);
    assert_eq!(by("Gamma").source, StartupSource::FolderUser);
    assert_eq!(by("Delta").access, Access::ReadOnly(ReadOnlyReason::Policy));
    assert!(by("Delta").enabled);
    assert!(!by("Epsilon").enabled);
    assert_eq!(by("Epsilon").command, "e.exe -x");
    // Disabled by user vs enabled by policy.
    assert!(!by("Zeta.App").enabled);
    assert!(by("Eta.App").enabled);
}

#[test]
fn assemble_applies_startup_approved() {
    let mut raw = raw_fixture();
    // Disabled user Run entry; a record for the *machine* list must not
    // affect the user entry with the same name.
    raw.approved.insert(
        ApprovedKey {
            scope: Scope::User,
            list: ApprovedList::Run,
            name: "beta".into(),
        },
        encode_disabled(1),
    );
    raw.approved.insert(
        ApprovedKey {
            scope: Scope::Machine,
            list: ApprovedList::Run,
            name: "beta".into(),
        },
        encode_enabled(),
    );
    raw.approved.insert(
        ApprovedKey {
            scope: Scope::Machine,
            list: ApprovedList::Run32,
            name: "Alpha".into(),
        },
        encode_disabled(1),
    );
    raw.approved.insert(
        ApprovedKey {
            scope: Scope::User,
            list: ApprovedList::StartupFolder,
            name: "Gamma.lnk".into(),
        },
        encode_disabled(1),
    );
    let items = assemble(&raw);
    let by = |n: &str| items.iter().find(|i| i.name == n).unwrap();
    assert!(!by("beta").enabled);
    assert!(!by("Alpha").enabled);
    assert!(!by("Gamma").enabled);
}

#[test]
fn state_values_round_trip() {
    let id = run(Scope::User, "a");
    for s in [
        StartupState::Approved(None),
        StartupState::Approved(Some(encode_disabled(9))),
    ] {
        assert_eq!(StartupState::from_value(&id, &s.to_value()), Some(s));
    }
    let task = StartupId::Task { path: "\\t".into() };
    assert_eq!(
        StartupState::from_value(&task, &Value::Bool(true)),
        Some(StartupState::Flag(true))
    );
    // Wrong shapes are refused.
    assert_eq!(StartupState::from_value(&id, &Value::Bool(true)), None);
    assert_eq!(StartupState::from_value(&task, &Value::Absent), None);
}

// --- the writer, against the fake ------------------------------------------

#[test]
fn disabling_a_user_entry_writes_bytes_and_captures_the_prior_state() {
    let f = FakeStartup::with_fixture();
    let id = run(Scope::User, "Contoso Sync");
    assert_eq!(f.approved_value(&id), None);
    let t = f.set_enabled(&id, false).unwrap();
    assert_eq!(t.before, StartupState::Approved(None));
    let written = f.approved_value(&id).unwrap();
    assert!(!approved_enabled(Some(&written)));
    assert_eq!(t.after, StartupState::Approved(Some(written.clone())));
    // The list reflects it.
    let item = f
        .list_fast()
        .unwrap()
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert!(!item.enabled);
    // Undo restores "no record" exactly.
    f.restore(&id, &t.before).unwrap();
    assert_eq!(f.approved_value(&id), None);
}

#[test]
fn re_enabling_restores_prior_bytes() {
    let f = FakeStartup::with_fixture();
    let id = run(Scope::User, "Fabrikam Updater");
    let original = f.approved_value(&id).unwrap();
    assert!(!approved_enabled(Some(&original)));
    let t = f.set_enabled(&id, true).unwrap();
    assert_eq!(t.before, StartupState::Approved(Some(original.clone())));
    assert!(approved_enabled(f.approved_value(&id).as_deref()));
    f.restore(&id, &t.before).unwrap();
    assert_eq!(f.approved_value(&id), Some(original));
}

#[test]
fn machine_entries_need_the_helper() {
    let f = FakeStartup::with_fixture();
    let id = run(Scope::Machine, "Northwind Agent");
    let e = f.set_enabled(&id, false).unwrap_err();
    assert!(e.needs_admin(), "{e}");
    assert_eq!(
        e,
        WriteError::NeedsAdmin(AdminRequest::SetMachineStartupApproved {
            list: ApprovedList::Run,
            name: "Northwind Agent".into(),
            enabled: false,
            expected_current: true,
        })
    );
    // Nothing changed.
    assert_eq!(f.approved_value(&id), None);
}

#[test]
fn machine_entries_work_through_a_connected_helper() {
    let f = FakeStartup::with_fixture();
    f.set_admin_connected(true);
    let id = run(Scope::Machine, "Northwind Agent");
    let t = f.set_enabled(&id, false).unwrap();
    assert_eq!(f.admin_requests().len(), 1);
    assert_eq!(t.before, StartupState::Approved(None));
    assert!(!t.after.enabled());
    f.restore(&id, &t.before).unwrap();
    assert!(f.state(&id).unwrap().enabled());
}

#[test]
fn tasks_go_through_the_helper_and_keep_the_flag() {
    let f = FakeStartup::with_fixture();
    let id = StartupId::Task {
        path: r"\Adventure Works\Backup".into(),
    };
    assert!(f.set_enabled(&id, false).unwrap_err().needs_admin());
    f.set_admin_connected(true);
    let t = f.set_enabled(&id, false).unwrap();
    assert_eq!(t.before, StartupState::Flag(true));
    assert_eq!(f.task_enabled(r"\Adventure Works\Backup"), Some(false));
    f.restore(&id, &t.before).unwrap();
    assert_eq!(f.task_enabled(r"\Adventure Works\Backup"), Some(true));
}

#[test]
fn packaged_and_policy_entries_are_unsupported() {
    let f = FakeStartup::with_fixture();
    f.set_admin_connected(true);
    let pkg = StartupId::Packaged {
        family: "Wingtip.Player_8wekyb3d8bbwe".into(),
        task: "PlayerStartup".into(),
    };
    let e = f.set_enabled(&pkg, false).unwrap_err();
    assert!(matches!(e, WriteError::Unsupported(_)), "{e:?}");
    let policy = StartupId::Policy {
        scope: Scope::Machine,
        name: "Corp Policy Tool".into(),
    };
    assert!(matches!(
        f.set_enabled(&policy, false),
        Err(WriteError::Unsupported(_))
    ));
    assert!(f.admin_requests().is_empty());
}

#[test]
fn restore_rejects_a_state_of_the_wrong_shape() {
    let f = FakeStartup::with_fixture();
    let id = run(Scope::User, "Contoso Sync");
    assert!(matches!(
        f.restore(&id, &StartupState::Flag(true)),
        Err(WriteError::Refused(_))
    ));
}

#[test]
fn fake_read_failure_is_an_error_not_a_panic() {
    let f = FakeStartup::with_fixture();
    f.set_fail_reads(true);
    assert!(f.list_fast().is_err());
    assert!(f.list_tasks().is_err());
}

#[test]
fn fixture_splits_fast_and_task_lists() {
    let f = FakeStartup::with_fixture();
    let fast = f.list_fast().unwrap();
    assert!(fast.iter().all(|i| i.source != StartupSource::LogonTask));
    let tasks = f.list_tasks().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].source, StartupSource::LogonTask);
}

/// Real reads are side-effect free, so this runs live. It only checks that
/// the readers return without error and the result is well formed; it
/// prints nothing from this PC.
#[cfg(windows)]
#[test]
fn live_read_is_well_formed() {
    let sys = SystemStartup::new(Arc::new(NoAdmin));
    let items = sys.list_fast().expect("list_fast");
    for i in &items {
        assert!(!i.name.is_empty());
        // `assert!`: a failure must not print a startup entry.
        assert!(
            StartupId::from_key(&i.id.to_key()) == Some(i.id.clone()),
            "an id does not round-trip through its key"
        );
    }
    let tasks = sys.list_tasks().expect("list_tasks");
    for t in &tasks {
        assert_eq!(t.source, StartupSource::LogonTask);
        assert!(is_user_visible_task(match &t.id {
            StartupId::Task { path } => path,
            _ => unreachable!(),
        }));
    }
}
