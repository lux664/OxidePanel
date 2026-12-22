//! An in-memory list of installed apps that records uninstall requests.

use super::{
    AppEntry, AppIcon, AppId, AppKind, AppsRead, AppsWrite, UninstallError, UninstallInfo,
    UninstallOutcome, UninstallPlan, YmdDate, plan_uninstall,
};
use crate::Error;
use crate::startup::{RegView, Scope};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Inner {
    programs: Vec<AppEntry>,
    packages: Vec<AppEntry>,
    measured: HashMap<AppId, u64>,
    uninstalled: Vec<(AppId, UninstallPlan)>,
    fail_programs: bool,
    fail_packages: bool,
    fail_uninstall: Option<String>,
    keep_after_uninstall: bool,
}

/// Lists seeded apps and records uninstalls instead of running them.
/// Cloning shares state. A successful uninstall removes the app from the
/// list (as a finished uninstaller would) unless told to keep it.
#[derive(Clone, Default)]
pub struct FakeApps {
    inner: Arc<Mutex<Inner>>,
}

/// A Win32 entry for tests and the fixture.
pub fn win32_entry(key: &str, name: &str, version: &str, publisher: &str) -> AppEntry {
    AppEntry {
        id: AppId::Win32 {
            scope: Scope::Machine,
            view: RegView::Native,
            key: key.into(),
        },
        kind: AppKind::Win32,
        scope: Scope::Machine,
        name: name.into(),
        version: Some(version.into()),
        publisher: Some(publisher.into()),
        install_date: YmdDate::new(2024, 3, 9),
        install_date_approximate: false,
        size_kib: Some(51_200),
        install_location: None,
        icon_ref: None,
        uninstall: UninstallInfo {
            uninstall_string: Some(format!(r#""C:\Program Files\{name}\unins000.exe""#)),
            quiet_uninstall_string: None,
            no_remove: false,
        },
    }
}

impl FakeApps {
    pub fn new() -> FakeApps {
        FakeApps::default()
    }

    /// Invented apps: three desktop apps (one without an uninstall command),
    /// an MSI product and two Store apps.
    pub fn with_fixture() -> FakeApps {
        let f = FakeApps::new();
        f.add_program(win32_entry(
            "ContosoEdit",
            "Contoso Edit",
            "4.2.0",
            "Contoso Ltd",
        ));
        f.add_program(win32_entry(
            "FabrikamPaint",
            "Fabrikam Paint",
            "11.0.3",
            "Fabrikam Inc",
        ));
        let mut no_cmd = win32_entry("NorthwindRuntime", "Northwind Runtime", "2.1", "Northwind");
        no_cmd.uninstall.uninstall_string = None;
        f.add_program(no_cmd);
        let mut msi = win32_entry(
            "{3F2504E0-4F89-11D3-9A0C-0305E82C3301}",
            "Litware Reports",
            "7.0.1",
            "Litware",
        );
        msi.id = AppId::Msi {
            scope: Scope::Machine,
            code: "{3F2504E0-4F89-11D3-9A0C-0305E82C3301}".into(),
        };
        msi.kind = AppKind::Msi;
        msi.size_kib = None;
        f.add_program(msi);
        for (full, name, publisher) in [
            (
                "Wingtip.Player_1.4.0.0_x64__8wekyb3d8bbwe",
                "Wingtip Player",
                "Wingtip Toys",
            ),
            (
                "Tailspin.Notes_3.0.2.0_x64__8wekyb3d8bbwe",
                "Tailspin Notes",
                "Tailspin",
            ),
        ] {
            f.add_package(AppEntry {
                id: AppId::Msix {
                    full_name: full.into(),
                },
                kind: AppKind::Msix,
                scope: Scope::User,
                name: name.into(),
                version: Some("1.0".into()),
                publisher: Some(publisher.into()),
                install_date: YmdDate::new(2025, 1, 20),
                install_date_approximate: false,
                size_kib: None,
                install_location: None,
                icon_ref: None,
                uninstall: UninstallInfo::default(),
            });
        }
        f
    }

    pub fn add_program(&self, e: AppEntry) {
        self.inner.lock().unwrap().programs.push(e);
    }

    /// Replaces the program with the same id (test setup).
    pub fn replace_program(&self, e: AppEntry) {
        let mut g = self.inner.lock().unwrap();
        if let Some(slot) = g.programs.iter_mut().find(|p| p.id == e.id) {
            *slot = e;
        }
    }

    pub fn add_package(&self, e: AppEntry) {
        self.inner.lock().unwrap().packages.push(e);
    }

    /// Sets what [`AppsRead::measure_size`] returns for an entry.
    pub fn set_measured(&self, id: AppId, bytes: u64) {
        self.inner.lock().unwrap().measured.insert(id, bytes);
    }

    pub fn set_fail_programs(&self, fail: bool) {
        self.inner.lock().unwrap().fail_programs = fail;
    }

    pub fn set_fail_packages(&self, fail: bool) {
        self.inner.lock().unwrap().fail_packages = fail;
    }

    /// Makes the next uninstalls fail with this message (`None` clears it).
    pub fn set_fail_uninstall(&self, message: Option<&str>) {
        self.inner.lock().unwrap().fail_uninstall = message.map(str::to_string);
    }

    /// Keeps entries listed after an uninstall (a slow uninstaller).
    pub fn set_keep_after_uninstall(&self, keep: bool) {
        self.inner.lock().unwrap().keep_after_uninstall = keep;
    }

    /// Every uninstall carried out, in order, with the plan that was run.
    pub fn uninstalled(&self) -> Vec<(AppId, UninstallPlan)> {
        self.inner.lock().unwrap().uninstalled.clone()
    }
}

impl AppsRead for FakeApps {
    fn list_programs(&self) -> Result<Vec<AppEntry>, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail_programs {
            return Err(Error::new("read installed programs", "injected failure"));
        }
        Ok(g.programs.clone())
    }

    fn list_packages(&self, include_system: bool) -> Result<Vec<AppEntry>, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail_packages {
            return Err(Error::new("read Store apps", "injected failure"));
        }
        let _ = include_system;
        Ok(g.packages.clone())
    }

    fn measure_size(&self, entry: &AppEntry) -> Result<Option<u64>, Error> {
        Ok(self.inner.lock().unwrap().measured.get(&entry.id).copied())
    }

    fn icon(&self, _: &AppEntry) -> Result<Option<AppIcon>, Error> {
        Ok(None)
    }
}

impl AppsWrite for FakeApps {
    fn uninstall(
        &self,
        entry: &AppEntry,
        silent: bool,
    ) -> Result<UninstallOutcome, UninstallError> {
        let plan = plan_uninstall(entry, silent, &|s| s.to_string())?;
        let mut g = self.inner.lock().unwrap();
        if let Some(m) = &g.fail_uninstall {
            return Err(UninstallError::Failed(Error::new("uninstall", m.clone())));
        }
        g.uninstalled.push((entry.id.clone(), plan.clone()));
        if !g.keep_after_uninstall {
            g.programs.retain(|e| e.id != entry.id);
            g.packages.retain(|e| e.id != entry.id);
        }
        Ok(match plan {
            UninstallPlan::RemovePackage { .. } => UninstallOutcome::Removed,
            _ => UninstallOutcome::Launched,
        })
    }
}
