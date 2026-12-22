//! Apps and startup: installed apps, startup apps and services.
//!
//! Three pages share one OS backend ([`AppsBackend`]): the real `op-win`
//! implementations in the app, fakes in tests. Reads stream in (the page
//! paints first, sources arrive as they finish); every write runs off the UI
//! thread and lands in the undo journal, except uninstalling, which asks
//! first and is recorded as irreversible.
//!
//! Machine-wide writes (all-users startup entries, scheduled tasks, service
//! start types, services the user's token may not start or stop) need the
//! elevated helper. Until it exists they come back as a typed
//! "needs administrator" error and the pages show that state instead of a
//! live control. Plugging the helper in later means building
//! [`AppsBackend::system`] with its channel; no page changes.

mod installed;
mod services;
mod startup;

use crate::page::{Appliers, PageInfo};
use crate::state::Services;
use gpui::App;
use op_core::{ApplyError, Category, ChangeApplier, ChangeOp, MsSettingsUri, Value};
use op_win::apps::{AppsRead, AppsWrite};
use op_win::launcher::External;
use op_win::services::{ServiceRead, ServiceState, ServiceWrite, StartMode};
use op_win::startup::{StartupId, StartupRead, StartupState, StartupWrite, WriteError};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const CAT: Category = Category::AppsAndStartup;

/// Journal area of startup entry changes.
pub(crate) const STARTUP_AREA: &str = "apps.startup";
/// Journal area of service changes.
pub(crate) const SERVICES_AREA: &str = "apps.services";

/// This module's pages.
pub static PAGES: &[PageInfo] = &[installed::INFO, startup::INFO, services::INFO];

/// Journal appliers for the areas this module writes.
pub fn appliers() -> Appliers {
    let b = current_backend();
    vec![
        (
            STARTUP_AREA,
            Box::new(StartupApplier {
                read: b.startup_read.clone(),
                write: b.startup_write.clone(),
            }),
        ),
        (
            SERVICES_AREA,
            Box::new(ServicesApplier {
                read: b.services_read.clone(),
                write: b.services_write.clone(),
            }),
        ),
    ]
}

// --- The backend ---------------------------------------------------------

/// Every OS call the three pages make.
#[derive(Clone)]
pub struct AppsBackend {
    pub apps_read: Arc<dyn AppsRead>,
    pub apps_write: Arc<dyn AppsWrite>,
    pub startup_read: Arc<dyn StartupRead>,
    pub startup_write: Arc<dyn StartupWrite>,
    pub services_read: Arc<dyn ServiceRead>,
    pub services_write: Arc<dyn ServiceWrite>,
    /// Whether the elevated helper is connected. Controls for machine-wide
    /// changes are live only when it is.
    pub admin: Arc<AtomicBool>,
}

impl AppsBackend {
    /// Whether machine-wide changes can be made right now.
    pub fn admin_available(&self) -> bool {
        self.admin.load(Ordering::SeqCst)
    }

    /// The real implementations. Machine-wide writes go to the elevated
    /// helper session; when it cannot start here (a development build
    /// without the owner's opt-in), they are typed "needs administrator"
    /// errors and the controls say so.
    #[cfg(not(test))]
    pub fn system() -> AppsBackend {
        use crate::helper::channels::HelperAdmin;
        use op_win::apps::SystemApps;
        use op_win::services::SystemServices;
        use op_win::startup::SystemStartup;
        let session = crate::helper::session();
        let admin_available = session.can_launch();
        let channel = Arc::new(HelperAdmin(session));
        let apps = Arc::new(SystemApps);
        let startup = Arc::new(SystemStartup::new(channel.clone()));
        let services = Arc::new(SystemServices::new(channel));
        AppsBackend {
            apps_read: apps.clone(),
            apps_write: apps,
            startup_read: startup.clone(),
            startup_write: startup,
            services_read: services.clone(),
            services_write: services,
            admin: Arc::new(AtomicBool::new(admin_available)),
        }
    }
}

#[cfg(not(test))]
pub(crate) fn current_backend() -> AppsBackend {
    use std::sync::OnceLock;
    static BACKEND: OnceLock<AppsBackend> = OnceLock::new();
    BACKEND.get_or_init(AppsBackend::system).clone()
}

#[cfg(test)]
pub(crate) use test_backend::{current_backend, fakes};

#[cfg(test)]
mod test_backend {
    use super::*;
    use op_win::apps::FakeApps;
    use op_win::services::FakeServices;
    use op_win::startup::FakeStartup;

    /// The fakes behind the backend of the current test thread.
    #[derive(Clone)]
    pub struct FakeSet {
        pub apps: FakeApps,
        pub startup: FakeStartup,
        pub services: FakeServices,
        pub admin: Arc<AtomicBool>,
        /// Replaces the services fake as the page's writer (a test that
        /// sends through a scripted helper).
        pub services_write: Arc<std::sync::Mutex<Option<Arc<dyn ServiceWrite>>>>,
        /// The same for the startup fake.
        pub startup_write: Arc<std::sync::Mutex<Option<Arc<dyn StartupWrite>>>>,
    }

    impl FakeSet {
        /// Pretends the elevated helper is (not) connected.
        pub fn set_admin(&self, connected: bool) {
            self.admin.store(connected, Ordering::SeqCst);
            self.startup.set_admin_connected(connected);
            self.services.set_admin_connected(connected);
        }
    }

    thread_local! {
        static FAKES: FakeSet = FakeSet {
            apps: FakeApps::with_fixture(),
            startup: FakeStartup::with_fixture(),
            services: FakeServices::with_fixture(),
            admin: Arc::new(AtomicBool::new(false)),
            services_write: Arc::default(),
            startup_write: Arc::default(),
        };
    }

    /// The fakes for this test (each test runs on its own thread).
    pub fn fakes() -> FakeSet {
        FAKES.with(Clone::clone)
    }

    pub fn current_backend() -> AppsBackend {
        let f = fakes();
        AppsBackend {
            apps_read: Arc::new(f.apps.clone()),
            apps_write: Arc::new(f.apps),
            startup_read: Arc::new(f.startup.clone()),
            startup_write: f
                .startup_write
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| Arc::new(f.startup)),
            services_read: Arc::new(f.services.clone()),
            services_write: f
                .services_write
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| Arc::new(f.services)),
            admin: f.admin,
        }
    }
}

// --- Shared helpers ------------------------------------------------------

/// Opens a Windows Settings page (off the UI thread).
pub(crate) fn open_settings(uri: &'static str, cx: &mut App) {
    let launcher = cx.global::<Services>().launcher.clone();
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = launcher.open(External::MsSettings(MsSettingsUri::new(uri))) {
                log::error!("{e}");
            }
        })
        .detach();
}

/// How far a read has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Load {
    Loading,
    Ready,
    Failed(String),
}

// --- Appliers ------------------------------------------------------------

fn write_to_apply(e: WriteError) -> ApplyError {
    ApplyError::Failed(e.to_string())
}

/// Undoes startup toggles: puts the saved `StartupApproved` bytes (or flag)
/// back, if the entry is still as the change left it.
struct StartupApplier {
    read: Arc<dyn StartupRead>,
    write: Arc<dyn StartupWrite>,
}

impl ChangeApplier for StartupApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let id = StartupId::from_key(&op.key)
            .ok_or_else(|| ApplyError::Invalid(format!("startup entry {:?}", op.key)))?;
        let before = StartupState::from_value(&id, &op.before)
            .ok_or_else(|| ApplyError::Invalid("saved startup state".into()))?;
        let target = StartupState::from_value(&id, &op.after)
            .ok_or_else(|| ApplyError::Invalid("saved startup state".into()))?;
        let current = self
            .read
            .state(&id)
            .map_err(|e| ApplyError::Failed(e.to_string()))?;
        if current != before {
            return Err(ApplyError::Conflict(format!(
                "startup entry {} was changed since",
                op.key
            )));
        }
        self.write.restore(&id, &target).map_err(write_to_apply)
    }
}

/// Undoes service starts, stops and start-type changes.
struct ServicesApplier {
    read: Arc<dyn ServiceRead>,
    write: Arc<dyn ServiceWrite>,
}

fn text(v: &Value) -> Option<&str> {
    match v {
        Value::Text(s) => Some(s),
        _ => None,
    }
}

impl ChangeApplier for ServicesApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let (name, what) = op
            .key
            .rsplit_once(':')
            .ok_or_else(|| ApplyError::Invalid(format!("service key {:?}", op.key)))?;
        let before = text(&op.before).ok_or_else(|| ApplyError::Invalid("saved value".into()))?;
        let after = text(&op.after).ok_or_else(|| ApplyError::Invalid("saved value".into()))?;
        match what {
            "state" => {
                let current = self
                    .read
                    .state(name)
                    .map_err(|e| ApplyError::Failed(e.to_string()))?;
                // Compare in the journal's two-state vocabulary: a service
                // that is still starting counts as running.
                if current.journal_id() != before {
                    return Err(ApplyError::Conflict(format!("{name} changed since")));
                }
                match after {
                    "running" => self.write.start(name),
                    "stopped" => self.write.stop(name),
                    other => return Err(ApplyError::Invalid(format!("state {other:?}"))),
                }
                .map(|_: ServiceState| ())
                .map_err(write_to_apply)
            }
            "start" => {
                let before = StartMode::from_journal_id(before)
                    .ok_or_else(|| ApplyError::Invalid("start type".into()))?;
                let after = StartMode::from_journal_id(after)
                    .ok_or_else(|| ApplyError::Invalid("start type".into()))?;
                let current = self
                    .read
                    .start_mode(name)
                    .map_err(|e| ApplyError::Failed(e.to_string()))?;
                if current != Some(before) {
                    return Err(ApplyError::Conflict(format!("{name} changed since")));
                }
                self.write
                    .set_start(name, after)
                    .map(|_| ())
                    .map_err(write_to_apply)
            }
            other => Err(ApplyError::Invalid(format!("service key kind {other:?}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use op_core::Scope;
    use op_win::startup::{RegView, Scope as WinScope, approved_enabled};

    fn op(area: &str, key: &str, scope: Scope, before: Value, after: Value) -> ChangeOp {
        ChangeOp {
            area: area.into(),
            key: key.into(),
            scope,
            before,
            after,
        }
    }

    fn user_run(name: &str) -> StartupId {
        StartupId::Run {
            scope: WinScope::User,
            view: RegView::Native,
            name: name.into(),
        }
    }

    #[test]
    fn startup_undo_restores_prior_bytes_and_checks_the_current_state() {
        let f = fakes();
        let b = current_backend();
        let id = user_run("Contoso Sync");
        let t = b.startup_write.set_enabled(&id, false).unwrap();
        let mut ap = StartupApplier {
            read: b.startup_read.clone(),
            write: b.startup_write.clone(),
        };
        // The journal gives the inverted op: before = what is there now.
        let undo = op(
            STARTUP_AREA,
            &id.to_key(),
            Scope::User,
            t.after.to_value(),
            t.before.to_value(),
        );
        ap.apply(&undo).unwrap();
        assert_eq!(f.startup.approved_value(&id), None);
        // Applying it again conflicts: the entry is no longer as the change
        // left it.
        assert!(matches!(ap.apply(&undo), Err(ApplyError::Conflict(_))));
    }

    #[test]
    fn startup_undo_rejects_bad_keys_and_shapes() {
        let b = current_backend();
        let mut ap = StartupApplier {
            read: b.startup_read.clone(),
            write: b.startup_write.clone(),
        };
        let bad_key = op(
            STARTUP_AREA,
            "garbage",
            Scope::User,
            Value::Absent,
            Value::Absent,
        );
        assert!(matches!(ap.apply(&bad_key), Err(ApplyError::Invalid(_))));
        let key = user_run("Contoso Sync").to_key();
        let bad_shape = op(
            STARTUP_AREA,
            &key,
            Scope::User,
            Value::Bool(true),
            Value::Absent,
        );
        assert!(matches!(ap.apply(&bad_shape), Err(ApplyError::Invalid(_))));
        // A key that names a Run entry cannot be pointed at anything else.
    }

    #[test]
    fn machine_undo_needs_the_helper() {
        let f = fakes();
        let b = current_backend();
        let id = StartupId::Run {
            scope: WinScope::Machine,
            view: RegView::Native,
            name: "Northwind Agent".into(),
        };
        f.set_admin(true);
        let t = b.startup_write.set_enabled(&id, false).unwrap();
        assert!(!approved_enabled(f.startup.approved_value(&id).as_deref()));
        f.set_admin(false);
        let mut ap = StartupApplier {
            read: b.startup_read.clone(),
            write: b.startup_write.clone(),
        };
        let undo = op(
            STARTUP_AREA,
            &id.to_key(),
            Scope::Machine,
            t.after.to_value(),
            t.before.to_value(),
        );
        assert!(
            matches!(ap.apply(&undo), Err(ApplyError::Failed(m)) if m.contains("administrator"))
        );
        f.set_admin(true);
        ap.apply(&undo).unwrap();
    }

    #[test]
    fn service_undo_inverts_state_and_start_type() {
        let f = fakes();
        let b = current_backend();
        let mut ap = ServicesApplier {
            read: b.services_read.clone(),
            write: b.services_write.clone(),
        };
        // LitwarePrint may be started by the user: start it, then undo.
        b.services_write.start("LitwarePrint").unwrap();
        let undo = op(
            SERVICES_AREA,
            "LitwarePrint:state",
            Scope::Machine,
            Value::Text("running".into()),
            Value::Text("stopped".into()),
        );
        ap.apply(&undo).unwrap();
        assert_eq!(
            f.services.get("LitwarePrint").unwrap().state,
            ServiceState::Stopped
        );
        // Now it is stopped, so the same undo conflicts.
        assert!(matches!(ap.apply(&undo), Err(ApplyError::Conflict(_))));

        f.set_admin(true);
        b.services_write
            .set_start("LitwarePrint", StartMode::Disabled)
            .unwrap();
        let undo = op(
            SERVICES_AREA,
            "LitwarePrint:start",
            Scope::Machine,
            Value::Text("disabled".into()),
            Value::Text("manual".into()),
        );
        ap.apply(&undo).unwrap();
        assert_eq!(
            f.services.get("LitwarePrint").unwrap().start,
            Some(StartMode::Manual)
        );
    }

    #[test]
    fn service_undo_rejects_bad_input() {
        let b = current_backend();
        let mut ap = ServicesApplier {
            read: b.services_read.clone(),
            write: b.services_write.clone(),
        };
        let t = |s: &str| Value::Text(s.into());
        for (key, before, after) in [
            ("nocolon", t("running"), t("stopped")),
            ("LitwarePrint:other", t("a"), t("b")),
            ("LitwarePrint:state", t("running"), t("exploded")),
            ("LitwarePrint:start", t("manual"), t("sometimes")),
            ("LitwarePrint:state", Value::Bool(true), t("stopped")),
        ] {
            let o = op(SERVICES_AREA, key, Scope::Machine, before, after);
            assert!(
                matches!(
                    ap.apply(&o),
                    Err(ApplyError::Invalid(_) | ApplyError::Conflict(_))
                ),
                "{key}"
            );
        }
    }

    #[test]
    fn page_entries_belong_to_the_category() {
        for p in PAGES {
            assert_eq!(p.category, CAT);
            assert!(!p.entries.is_empty());
        }
    }
}
