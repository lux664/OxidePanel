//! Power and system: the power page, environment variables and the system
//! facts page.
//!
//! The three pages share one OS backend ([`SystemBackend`]): the real `op-win`
//! implementations in the app, fakes in tests. Reads load off the UI thread;
//! every write runs off the UI thread and lands in the undo journal.
//!
//! **Who writes what.** The UI process makes plan and plan-setting changes
//! (power API) and user environment variable changes (`HKCU`). Hibernate and
//! Fast Startup go to the elevated helper session; machine variables are
//! read-only by the owner's decision (the page opens Windows' own dialog
//! instead), and no helper request exists for them.
//!
//! Plan switches and plan settings are journalled as machine-scoped but made
//! by the UI process, so they undo through [`PowerApplier`]; hibernate and
//! Fast Startup carry helper journal ids and undo through the helper.

mod environment;
mod info;
pub(crate) mod machine_env;
mod power;
mod power_helper;

use crate::page::{Appliers, PageInfo};
use crate::state::Services;
use gpui::App;
use op_core::Category;
use op_win::environment::{AREA_ENV, EnvApplier, EnvRead, EnvWrite};
use op_win::launcher::External;
use op_win::power::{AREA_POWER, PowerApplier, PowerMachineWrite, PowerRead, PowerUserWrite};
use op_win::system::SystemRead;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const CAT: Category = Category::PowerAndSystem;

/// This module's pages.
pub static PAGES: &[PageInfo] = &[power::INFO, environment::INFO, info::INFO];

/// Journal appliers for the areas this module writes.
pub fn appliers() -> Appliers {
    let b = current_backend();
    vec![
        (
            AREA_POWER,
            Box::new(PowerApplier::new(
                b.power_read.clone(),
                b.power_user.clone(),
                b.power_machine.clone(),
            )),
        ),
        (
            AREA_ENV,
            Box::new(EnvApplier::new(b.env_read.clone(), b.env_write.clone())),
        ),
    ]
}

/// Every OS call the three pages make.
#[derive(Clone)]
pub struct SystemBackend {
    pub power_read: Arc<dyn PowerRead>,
    pub power_user: Arc<dyn PowerUserWrite>,
    pub power_machine: Arc<dyn PowerMachineWrite>,
    pub env_read: Arc<dyn EnvRead>,
    pub env_write: Arc<dyn EnvWrite>,
    pub system: Arc<dyn SystemRead>,
    /// Whether the elevated helper can be used. The hibernate and Fast
    /// Startup switches are live only when it can.
    pub admin: Arc<AtomicBool>,
}

impl SystemBackend {
    /// Whether machine-wide changes can be made right now.
    pub fn admin_available(&self) -> bool {
        self.admin.load(Ordering::SeqCst)
    }

    /// The real implementations. Hibernate and Fast Startup go to the
    /// helper session; where it cannot start (a development build without
    /// the owner's opt-in) they answer "needs administrator".
    #[cfg(not(test))]
    pub fn system() -> SystemBackend {
        use crate::helper::channels::HelperPower;
        use op_win::environment::SystemEnvironment;
        use op_win::power::SystemPower;
        use op_win::system::SystemInfoSource;
        let session = crate::helper::session();
        let admin = session.can_launch();
        let power = Arc::new(SystemPower);
        let env = Arc::new(SystemEnvironment);
        SystemBackend {
            power_read: power.clone(),
            power_user: power,
            power_machine: Arc::new(HelperPower(session)),
            env_read: env.clone(),
            env_write: env,
            system: Arc::new(SystemInfoSource),
            admin: Arc::new(AtomicBool::new(admin)),
        }
    }

    pub fn power_service(&self) -> op_win::power::PowerService {
        op_win::power::PowerService::new(
            self.power_read.clone(),
            self.power_user.clone(),
            self.power_machine.clone(),
        )
    }

    pub fn env_service(&self) -> op_win::environment::EnvService {
        op_win::environment::EnvService::new(self.env_read.clone(), self.env_write.clone())
    }
}

#[cfg(not(test))]
pub(crate) fn current_backend() -> SystemBackend {
    use std::sync::OnceLock;
    static BACKEND: OnceLock<SystemBackend> = OnceLock::new();
    BACKEND.get_or_init(SystemBackend::system).clone()
}

#[cfg(test)]
pub(crate) use test_backend::{current_backend, fakes};

#[cfg(test)]
mod test_backend {
    use super::*;
    use op_win::environment::FakeEnvironment;
    use op_win::power::FakePower;
    use op_win::system::FakeSystem;

    /// The fakes behind the backend of the current test thread.
    #[derive(Clone)]
    pub struct FakeSet {
        pub power: FakePower,
        pub env: FakeEnvironment,
        pub system: FakeSystem,
        pub admin: Arc<AtomicBool>,
        /// A machine-write channel replacing the fake's own (the in-process
        /// helper, in end-to-end tests).
        pub machine: Arc<std::sync::Mutex<Option<Arc<dyn PowerMachineWrite>>>>,
    }

    impl FakeSet {
        /// Pretends the elevated helper is (not) connected.
        pub fn set_admin(&self, connected: bool) {
            self.admin.store(connected, Ordering::SeqCst);
            self.power.set_helper_connected(connected);
        }
    }

    thread_local! {
        static FAKES: FakeSet = FakeSet {
            power: FakePower::with_fixture(),
            env: FakeEnvironment::with_fixture(),
            system: FakeSystem::with_fixture(),
            admin: Arc::new(AtomicBool::new(false)),
            machine: Arc::default(),
        };
    }

    /// The fakes for this test (each test runs on its own thread).
    pub fn fakes() -> FakeSet {
        FAKES.with(Clone::clone)
    }

    pub fn current_backend() -> SystemBackend {
        let f = fakes();
        let machine = f.machine.lock().unwrap().clone();
        SystemBackend {
            power_read: Arc::new(f.power.clone()),
            power_user: Arc::new(f.power.clone()),
            power_machine: machine.unwrap_or_else(|| Arc::new(f.power)),
            env_read: Arc::new(f.env.clone()),
            env_write: Arc::new(f.env),
            system: Arc::new(f.system),
            admin: f.admin,
        }
    }
}

// --- shared helpers --------------------------------------------------------

/// Opens a Windows tool or page from the compiled-in settings index, by its
/// index id (off the UI thread). Unknown ids do nothing.
pub(crate) fn open_indexed(id: &'static str, cx: &mut App) {
    let Some(target) = op_core::index::by_id(id).and_then(|e| External::from_target(e.target))
    else {
        log::error!("no index entry {id}");
        return;
    };
    let launcher = cx.global::<Services>().launcher.clone();
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = launcher.open(target) {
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
