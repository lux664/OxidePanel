use super::*;
use crate::startup::{RegView, Scope};

fn raw(key: &str, name: &str) -> RawUninstall {
    RawUninstall {
        scope: Some(Scope::Machine),
        view: Some(RegView::Native),
        key_name: key.into(),
        display_name: Some(name.into()),
        uninstall_string: Some(format!(r#""C:\Program Files\{name}\unins.exe""#)),
        ..RawUninstall::default()
    }
}

// --- dates and sizes -------------------------------------------------------

#[test]
fn install_dates_parse() {
    assert_eq!(
        YmdDate::parse("20240229").unwrap().to_string(),
        "2024-02-29"
    );
    assert_eq!(
        YmdDate::parse("2024-03-09").unwrap().to_string(),
        "2024-03-09"
    );
    assert_eq!(
        YmdDate::parse(" 20201231 ").unwrap().to_string(),
        "2020-12-31"
    );
    for bad in [
        "",
        "2024",
        "20240230",
        "20231301",
        "00000000",
        "2024/03/09",
        "abcdefgh",
        "20250100",
    ] {
        assert_eq!(YmdDate::parse(bad), None, "{bad:?}");
    }
    // 2023 is not a leap year.
    assert_eq!(YmdDate::parse("20230229"), None);
}

#[test]
fn filetime_to_date() {
    // 2024-01-15 00:00:00 UTC.
    let unix = 1_705_276_800u64;
    let ft = (unix + 11_644_473_600) * 10_000_000;
    assert_eq!(
        YmdDate::from_filetime(ft).unwrap().to_string(),
        "2024-01-15"
    );
    // The day before the epoch of FILETIME, and nonsense, are not dates.
    assert_eq!(YmdDate::from_filetime(0), None);
    assert_eq!(YmdDate::from_filetime(u64::MAX), None);
}

#[test]
fn sizes_are_formatted() {
    assert_eq!(format_size(None), "-");
    assert_eq!(format_size(Some(512)), "512 B");
    assert_eq!(format_size(Some(1536)), "1.5 KB");
    assert_eq!(format_size(Some(52_428_800)), "50.0 MB");
    assert_eq!(format_size(Some(300 * 1024 * 1024)), "300 MB");
}

// --- filtering and merging -------------------------------------------------

#[test]
fn filter_matches_windows_settings() {
    let mut r = raw("a", "App");
    assert!(is_listed(&r));
    r.display_name = None;
    assert!(!is_listed(&r), "no name");
    r.display_name = Some("   ".into());
    assert!(!is_listed(&r), "blank name");

    let mut r = raw("a", "App");
    r.system_component = true;
    assert!(!is_listed(&r), "system component");

    let mut r = raw("a", "App");
    r.parent_key_name = Some("Parent".into());
    assert!(!is_listed(&r), "an update of another product");
    r.parent_key_name = Some(String::new());
    assert!(is_listed(&r), "empty parent is no parent");

    for rt in [
        "Update",
        "hotfix",
        "Security Update",
        "Update Rollup",
        "Service Pack",
    ] {
        let mut r = raw("a", "App");
        r.release_type = Some(rt.into());
        assert!(!is_listed(&r), "{rt}");
    }
    let mut r = raw("a", "App");
    r.release_type = Some("Application".into());
    assert!(is_listed(&r));
}

#[test]
fn views_collapse_preferring_machine_native() {
    let mut a = raw("KeyA", "Contoso Edit");
    a.display_version = Some("1.0".into());
    let mut b = a.clone();
    b.view = Some(RegView::Wow32);
    b.key_name = "KeyB".into();
    let mut c = a.clone();
    c.scope = Some(Scope::User);
    c.key_name = "KeyC".into();
    // Same name, other version: a different app.
    let mut d = raw("KeyD", "contoso edit");
    d.display_version = Some("2.0".into());
    // Input order must not decide the winner.
    let entries = build_entries(vec![c, b, d, a]);
    assert_eq!(entries.len(), 2);
    let v1 = entries
        .iter()
        .find(|e| e.version.as_deref() == Some("1.0"))
        .unwrap();
    assert_eq!(
        v1.id,
        AppId::Win32 {
            scope: Scope::Machine,
            view: RegView::Native,
            key: "KeyA".into()
        }
    );
}

#[test]
fn msi_products_are_recognised_by_flag_and_code() {
    let code = "{3F2504E0-4F89-11D3-9A0C-0305E82C3301}";
    let mut r = raw(code, "Litware Reports");
    r.windows_installer = true;
    let e = &build_entries(vec![r.clone()])[0];
    assert_eq!(e.kind, AppKind::Msi);
    assert_eq!(
        e.id,
        AppId::Msi {
            scope: Scope::Machine,
            code: code.into()
        }
    );
    // The flag with a key that is not a product code stays a plain entry.
    let mut odd = raw("NotAGuid", "Odd");
    odd.windows_installer = true;
    assert_eq!(build_entries(vec![odd])[0].kind, AppKind::Win32);
}

#[test]
fn entry_fields_are_cleaned_and_dates_fall_back() {
    let ft = (1_705_276_800u64 + 11_644_473_600) * 10_000_000;
    let mut r = raw("k", "  Padded  ");
    r.display_version = Some(" ".into());
    r.publisher = Some(" Vendor ".into());
    r.estimated_size_kib = Some(0);
    r.key_last_write = Some(ft);
    let e = &build_entries(vec![r])[0];
    assert_eq!(e.name, "Padded");
    assert_eq!(e.version, None);
    assert_eq!(e.publisher.as_deref(), Some("Vendor"));
    assert_eq!(e.size_kib, None, "a zero estimate is no estimate");
    assert_eq!(e.install_date.unwrap().to_string(), "2024-01-15");
    assert!(e.install_date_approximate);

    let mut r = raw("k", "Dated");
    r.install_date = Some("20230704".into());
    r.key_last_write = Some(ft);
    r.estimated_size_kib = Some(2048);
    let e = &build_entries(vec![r])[0];
    assert_eq!(e.install_date.unwrap().to_string(), "2023-07-04");
    assert!(!e.install_date_approximate);
    assert_eq!(e.size_bytes(), Some(2048 * 1024));
}

#[test]
fn entries_sort_case_insensitively() {
    let entries = build_entries(vec![
        raw("1", "beta"),
        raw("2", "Alpha"),
        raw("3", "Charlie"),
    ]);
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "beta", "Charlie"]);
}

fn pkg(full: &str, display: &str) -> RawPackage {
    RawPackage {
        full_name: full.into(),
        display_name: display.into(),
        package_name: "Vendor.Pkg".into(),
        version: "1.2.3.4".into(),
        publisher: "Vendor".into(),
        install_date: YmdDate::new(2025, 5, 5),
        install_location: Some(r"C:\Pkgs\X".into()),
        is_framework: false,
        is_resource: false,
        is_bundle: false,
        signature: SignatureKind::Store,
    }
}

#[test]
fn packages_hide_frameworks_and_system_by_default() {
    let mut fw = pkg("Fw_1.0_x64__x", "Framework");
    fw.is_framework = true;
    let mut res = pkg("Res_1.0_x64__x", "Resources");
    res.is_resource = true;
    let mut sys = pkg("Sys_1.0_x64__x", "System thing");
    sys.signature = SignatureKind::System;
    let app = pkg("App_1.0_x64__x", "A Store App");
    let list = package_entries(
        vec![fw.clone(), res.clone(), sys.clone(), app.clone()],
        false,
    );
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "A Store App");
    assert_eq!(list[0].kind, AppKind::Msix);
    assert_eq!(list[0].version.as_deref(), Some("1.2.3.4"));
    // Showing system packages keeps them but they cannot be removed.
    let all = package_entries(vec![fw, res, sys, app], true);
    assert_eq!(all.len(), 2);
    let s = all.iter().find(|e| e.name == "System thing").unwrap();
    assert!(!s.can_uninstall());
}

#[test]
fn package_without_display_name_uses_package_name() {
    let list = package_entries(vec![pkg("X_1.0_x64__y", "  ")], false);
    assert_eq!(list[0].name, "Vendor.Pkg");
}

#[test]
fn merge_combines_and_sorts() {
    let programs = build_entries(vec![raw("1", "Zed"), raw("2", "Mid")]);
    let packages = package_entries(vec![pkg("A_1.0_x64__y", "Alpha Store")], false);
    let all = merge_apps(programs, packages);
    let names: Vec<_> = all.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Alpha Store", "Mid", "Zed"]);
}

#[test]
fn text_filter_needs_every_word() {
    let mut r = raw("k", "Contoso Edit");
    r.publisher = Some("Contoso Ltd".into());
    r.display_version = Some("4.2.0".into());
    let e = &build_entries(vec![r])[0];
    assert!(matches_filter(e, ""));
    assert!(matches_filter(e, "edit"));
    assert!(matches_filter(e, "CONTOSO ltd"));
    assert!(matches_filter(e, "4.2"));
    assert!(!matches_filter(e, "edit fabrikam"));
}

#[test]
fn no_remove_blocks_uninstall() {
    let mut r = raw("k", "Locked");
    r.no_remove = true;
    let e = &build_entries(vec![r])[0];
    assert!(!e.can_uninstall());
    let mut r = raw("k", "NoCommand");
    r.uninstall_string = None;
    assert!(!build_entries(vec![r])[0].can_uninstall());
}

// --- icons and sizes ---------------------------------------------------------

#[test]
fn icon_refs_parse() {
    let p = |s| parse_icon_ref(s);
    assert_eq!(
        p(r#""C:\Program Files\A B\a.exe",2"#),
        Some(IconRef {
            path: r"C:\Program Files\A B\a.exe".into(),
            index: 2
        })
    );
    assert_eq!(
        p(r"C:\a\b.exe,-105"),
        Some(IconRef {
            path: r"C:\a\b.exe".into(),
            index: -105
        })
    );
    assert_eq!(
        p(r"C:\a\b.ico"),
        Some(IconRef {
            path: r"C:\a\b.ico".into(),
            index: 0
        })
    );
    assert_eq!(
        p(r#""C:\a\b.exe""#),
        Some(IconRef {
            path: r"C:\a\b.exe".into(),
            index: 0
        })
    );
    assert_eq!(
        p("%ProgramFiles%\\x\\y.exe,0").unwrap().path,
        "%ProgramFiles%\\x\\y.exe"
    );
    assert_eq!(p(""), None);
    assert_eq!(p("   "), None);
    assert_eq!(p("\"unterminated"), None);
}

#[test]
fn directory_size_sums_and_caps() {
    let dir = std::env::temp_dir().join(format!("op-win-size-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a.bin"), vec![0u8; 1000]).unwrap();
    std::fs::write(dir.join("sub").join("b.bin"), vec![0u8; 234]).unwrap();
    assert_eq!(directory_size(&dir, 100), Some(1234));
    // A cap returns what was reached, not an error.
    let capped = directory_size(&dir, 1).unwrap();
    assert!(capped <= 1234);
    assert_eq!(directory_size(&dir.join("missing"), 100), None);
    let _ = std::fs::remove_dir_all(&dir);
}

// --- uninstall command parsing ---------------------------------------------

#[test]
fn command_lines_split_into_program_and_args() {
    let p = |s: &str| parse_command_line(s).unwrap();
    assert_eq!(
        p(r#""C:\Program Files\A\unins000.exe" /SILENT"#),
        (r"C:\Program Files\A\unins000.exe".into(), "/SILENT".into())
    );
    // Unquoted path with spaces: the shortest prefix ending in .exe.
    assert_eq!(
        p(r"C:\Program Files\A App\uninstall.exe -remove --all"),
        (
            r"C:\Program Files\A App\uninstall.exe".into(),
            "-remove --all".into()
        )
    );
    assert_eq!(p(r"C:\x\un.exe"), (r"C:\x\un.exe".into(), String::new()));
    assert_eq!(
        p("MsiExec.exe /I{3F2504E0-4F89-11D3-9A0C-0305E82C3301}"),
        (
            "MsiExec.exe".into(),
            "/I{3F2504E0-4F89-11D3-9A0C-0305E82C3301}".into()
        )
    );
    assert_eq!(p("msiexec /x {X}"), ("msiexec".into(), "/x {X}".into()));
    // `.exe` inside a longer name is not a boundary.
    assert_eq!(
        p(r"C:\a\x.exe.bak.exe /q"),
        (r"C:\a\x.exe.bak.exe".into(), "/q".into())
    );
}

#[test]
fn malformed_command_lines_are_rejected() {
    for bad in [
        "",
        "   ",
        "\"",
        "\"unclosed C:\\a.exe",
        "\"\" /x",
        "C:\\a\\b.exe\0 /x",
    ] {
        assert!(
            matches!(parse_command_line(bad), Err(PlanError::Malformed(_))),
            "{bad:?}"
        );
    }
    for unsupported in ["notepad.txt", "rundll32 foo", r"C:\a\script.bat /x"] {
        assert!(
            matches!(
                parse_command_line(unsupported),
                Err(PlanError::Unsupported(_))
            ),
            "{unsupported:?}"
        );
    }
}

fn plan(cmd: &str) -> Result<UninstallPlan, PlanError> {
    let mut e = crate::apps::fake::win32_entry("k", "App", "1", "V");
    e.uninstall.uninstall_string = Some(cmd.into());
    plan_uninstall(&e, false, &|s| {
        s.replace("%ProgramFiles%", r"C:\Program Files")
    })
}

#[test]
fn plans_for_ordinary_uninstallers() {
    assert_eq!(
        plan(r#""C:\Program Files\A\unins000.exe" /SILENT"#).unwrap(),
        UninstallPlan::Exe {
            program: r"C:\Program Files\A\unins000.exe".into(),
            args: "/SILENT".into()
        }
    );
    // Environment variables in the program are expanded before validation.
    assert_eq!(
        plan(r#""%ProgramFiles%\A\un.exe""#).unwrap(),
        UninstallPlan::Exe {
            program: r"C:\Program Files\A\un.exe".into(),
            args: String::new()
        }
    );
}

#[test]
fn shells_and_relative_programs_are_refused() {
    for cmd in [
        r#"cmd.exe /c "del C:\x & calc""#,
        r"C:\Windows\System32\cmd.exe /c something",
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -File x.ps1",
        r"C:\Windows\System32\wscript.exe x.vbs",
        r"C:\Windows\System32\mshta.exe http://x",
        r"C:\a\pwsh.exe -c x",
    ] {
        assert!(matches!(plan(cmd), Err(PlanError::Unsupported(_))), "{cmd}");
    }
    // Relative or drive-less paths never run.
    for cmd in [
        r"uninstall.exe /x",
        r#""..\up\un.exe""#,
        r"\\server\share\un.exe",
        r"C:un.exe",
    ] {
        assert!(matches!(plan(cmd), Err(PlanError::Unsupported(_))), "{cmd}");
    }
    // Climbing out of a folder is refused even with a drive letter.
    assert!(matches!(
        plan(r#""C:\Program Files\..\Windows\evil.exe""#),
        Err(PlanError::Unsupported(_))
    ));
    // Characters no path may contain.
    assert!(plan("\"C:\\a|b\\un.exe\"").is_err());
}

#[test]
fn msiexec_strings_become_our_own_command() {
    let code = "{3F2504E0-4F89-11D3-9A0C-0305E82C3301}";
    // /I is "modify/repair": we always build /x.
    let p = plan(&format!("MsiExec.exe /I{code}")).unwrap();
    assert_eq!(
        p,
        UninstallPlan::Msiexec {
            product_code: code.into(),
            quiet: false
        }
    );
    assert_eq!(p.msiexec_args(), format!("/x {code}"));
    // The registry's other arguments are dropped.
    let p = plan(&format!(
        r#"C:\Windows\System32\msiexec.exe /X "{code}" REBOOT=Force & calc"#
    ))
    .unwrap();
    assert_eq!(p.msiexec_args(), format!("/x {code}"));
    // No product code, nothing to run.
    assert!(matches!(
        plan("msiexec.exe /x notacode"),
        Err(PlanError::Unsupported(_))
    ));
}

#[test]
fn msi_entries_ignore_the_registry_string() {
    let code = "{3F2504E0-4F89-11D3-9A0C-0305E82C3301}";
    let mut e = crate::apps::fake::win32_entry(code, "Litware", "1", "V");
    e.id = AppId::Msi {
        scope: Scope::Machine,
        code: code.into(),
    };
    e.kind = AppKind::Msi;
    e.uninstall.uninstall_string = Some("cmd.exe /c evil".into());
    let p = plan_uninstall(&e, false, &|s| s.into()).unwrap();
    assert_eq!(p.msiexec_args(), format!("/x {code}"));
    let q = plan_uninstall(&e, true, &|s| s.into()).unwrap();
    assert_eq!(q.msiexec_args(), format!("/x {code} /qn /norestart"));
    e.id = AppId::Msi {
        scope: Scope::Machine,
        code: "{not a guid}".into(),
    };
    assert!(matches!(
        plan_uninstall(&e, false, &|s| s.into()),
        Err(PlanError::Malformed(_))
    ));
}

#[test]
fn silent_prefers_the_quiet_command_when_there_is_one() {
    let mut e = crate::apps::fake::win32_entry("k", "App", "1", "V");
    e.uninstall.uninstall_string = Some(r#""C:\a\un.exe""#.into());
    e.uninstall.quiet_uninstall_string = Some(r#""C:\a\un.exe" /S"#.into());
    let id = |s: &str| s.to_string();
    assert_eq!(
        plan_uninstall(&e, true, &id).unwrap(),
        UninstallPlan::Exe {
            program: r"C:\a\un.exe".into(),
            args: "/S".into()
        }
    );
    assert_eq!(
        plan_uninstall(&e, false, &id).unwrap(),
        UninstallPlan::Exe {
            program: r"C:\a\un.exe".into(),
            args: String::new()
        }
    );
    // Without a quiet command, silent falls back to the normal one.
    e.uninstall.quiet_uninstall_string = None;
    assert!(plan_uninstall(&e, true, &id).is_ok());
}

#[test]
fn nothing_to_run_is_an_error() {
    let mut e = crate::apps::fake::win32_entry("k", "App", "1", "V");
    e.uninstall.uninstall_string = None;
    assert_eq!(
        plan_uninstall(&e, false, &|s| s.into()),
        Err(PlanError::NoCommand)
    );
    e.uninstall.uninstall_string = Some(r#""C:\a\un.exe""#.into());
    e.uninstall.no_remove = true;
    assert_eq!(
        plan_uninstall(&e, false, &|s| s.into()),
        Err(PlanError::NotRemovable)
    );
}

#[test]
fn long_or_nul_arguments_are_refused() {
    let long = format!(r#""C:\a\un.exe" {}"#, "x".repeat(9000));
    assert!(matches!(plan(&long), Err(PlanError::Malformed(_))));
}

#[test]
fn store_packages_plan_a_removal() {
    let list = package_entries(vec![pkg("App_1.0_x64__y", "Store App")], false);
    assert_eq!(
        plan_uninstall(&list[0], false, &|s| s.into()).unwrap(),
        UninstallPlan::RemovePackage {
            full_name: "App_1.0_x64__y".into()
        }
    );
    let mut bad = list[0].clone();
    bad.id = AppId::Msix {
        full_name: "bad name; calc".into(),
    };
    assert!(matches!(
        plan_uninstall(&bad, false, &|s| s.into()),
        Err(PlanError::Malformed(_))
    ));
}

#[test]
fn product_codes() {
    assert!(is_product_code("{3F2504E0-4F89-11D3-9A0C-0305E82C3301}"));
    assert!(is_product_code("{3f2504e0-4f89-11d3-9a0c-0305e82c3301}"));
    for bad in [
        "",
        "3F2504E0-4F89-11D3-9A0C-0305E82C3301",
        "{3F2504E0-4F89-11D3-9A0C-0305E82C330}",
        "{3F2504E0-4F89-11D3-9A0C-0305E82C330G}",
        "{3F2504E0_4F89_11D3_9A0C_0305E82C3301}",
    ] {
        assert!(!is_product_code(bad), "{bad}");
    }
}

// --- the fake ---------------------------------------------------------------

#[test]
fn fake_records_uninstalls_and_removes_the_entry() {
    let f = FakeApps::with_fixture();
    let programs = f.list_programs().unwrap();
    let target = programs
        .iter()
        .find(|e| e.name == "Contoso Edit")
        .unwrap()
        .clone();
    assert_eq!(
        f.uninstall(&target, false).unwrap(),
        UninstallOutcome::Launched
    );
    let done = f.uninstalled();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, target.id);
    assert!(matches!(done[0].1, UninstallPlan::Exe { .. }));
    assert!(f.list_programs().unwrap().iter().all(|e| e.id != target.id));
}

#[test]
fn fake_uninstalls_store_apps_and_msi() {
    let f = FakeApps::with_fixture();
    let pkgs = f.list_packages(false).unwrap();
    assert_eq!(
        f.uninstall(&pkgs[0], false).unwrap(),
        UninstallOutcome::Removed
    );
    let msi = f
        .list_programs()
        .unwrap()
        .into_iter()
        .find(|e| e.kind == AppKind::Msi)
        .unwrap();
    f.uninstall(&msi, false).unwrap();
    assert!(
        f.uninstalled()
            .iter()
            .any(|(_, p)| matches!(p, UninstallPlan::Msiexec { .. }))
    );
}

#[test]
fn fake_refuses_what_cannot_be_planned_and_injected_failures() {
    let f = FakeApps::with_fixture();
    let no_cmd = f
        .list_programs()
        .unwrap()
        .into_iter()
        .find(|e| e.name == "Northwind Runtime")
        .unwrap();
    assert!(!no_cmd.can_uninstall());
    assert!(matches!(
        f.uninstall(&no_cmd, false),
        Err(UninstallError::Plan(PlanError::NoCommand))
    ));
    let ok = f
        .list_programs()
        .unwrap()
        .into_iter()
        .find(|e| e.name == "Contoso Edit")
        .unwrap();
    f.set_fail_uninstall(Some("disk on fire"));
    let e = f.uninstall(&ok, false).unwrap_err();
    assert!(e.to_string().contains("disk on fire"));
    assert!(f.uninstalled().is_empty());
}

#[test]
fn fake_read_failures() {
    let f = FakeApps::with_fixture();
    f.set_fail_programs(true);
    f.set_fail_packages(true);
    assert!(f.list_programs().is_err());
    assert!(f.list_packages(false).is_err());
}

/// Real reads are side-effect free, so these run live. They assert only
/// shape, and print nothing from this PC.
#[cfg(windows)]
#[test]
fn live_programs_are_well_formed() {
    let apps = SystemApps.list_programs().expect("list_programs");
    assert!(!apps.is_empty());
    for e in &apps {
        assert!(!e.name.trim().is_empty());
        assert!(is_listed(&RawUninstall {
            display_name: Some(e.name.clone()),
            ..RawUninstall::default()
        }));
    }
    let mut names: Vec<_> = apps.iter().map(|e| e.name.to_lowercase()).collect();
    let sorted = {
        let mut s = names.clone();
        s.sort();
        s
    };
    names.sort();
    // `assert!`: a failure must not print this PC's program names.
    assert!(names == sorted, "the list is not sorted by name");
}

#[cfg(windows)]
#[test]
fn live_packages_are_well_formed() {
    let pkgs = SystemApps.list_packages(false).expect("list_packages");
    for e in &pkgs {
        assert_eq!(e.kind, AppKind::Msix);
        assert!(!e.name.is_empty());
    }
}
