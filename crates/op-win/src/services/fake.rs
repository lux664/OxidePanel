//! An in-memory service control manager.

use super::{
    ServiceConfig, ServiceInfo, ServiceRead, ServiceState, ServiceWrite, StartMode,
    validate_for_change, validate_name,
};
use crate::Error;
use crate::startup::{AdminRequest, WriteError};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

struct Inner {
    services: Vec<ServiceInfo>,
    /// Lower-case names the "user" may start and stop without the helper.
    user_controllable: HashSet<String>,
    admin_connected: bool,
    admin_log: Vec<AdminRequest>,
    fail_reads: bool,
}

/// Lists seeded services and simulates start, stop and start-type changes.
/// Cloning shares state.
#[derive(Clone)]
pub struct FakeServices {
    inner: Arc<Mutex<Inner>>,
}

impl FakeServices {
    /// An empty fake; the pretend helper is **not** connected.
    pub fn new() -> FakeServices {
        FakeServices {
            inner: Arc::new(Mutex::new(Inner {
                services: Vec::new(),
                user_controllable: HashSet::new(),
                admin_connected: false,
                admin_log: Vec::new(),
                fail_reads: false,
            })),
        }
    }

    /// A small invented set: a chain of dependent services, one the user may
    /// control without the helper, one disabled, one core service.
    pub fn with_fixture() -> FakeServices {
        let f = FakeServices::new();
        let mk = |name: &str, display: &str, state, start, deps: &[&str]| {
            let mut s = ServiceInfo::basic(name, display, state, true);
            s.start = Some(start);
            s.description = format!("{display} keeps things working.");
            s.dependencies = deps.iter().map(|d| (*d).to_string()).collect();
            s.account = "LocalSystem".into();
            s
        };
        f.add(mk(
            "ContosoBase",
            "Contoso Base Service",
            ServiceState::Running,
            StartMode::Auto,
            &[],
        ));
        f.add(mk(
            "ContosoUi",
            "Contoso Interface",
            ServiceState::Running,
            StartMode::Manual,
            &["ContosoBase"],
        ));
        f.add(mk(
            "FabrikamSync",
            "Fabrikam Sync",
            ServiceState::Stopped,
            StartMode::AutoDelayed,
            &[],
        ));
        f.add(mk(
            "NorthwindOld",
            "Northwind Legacy Agent",
            ServiceState::Stopped,
            StartMode::Disabled,
            &[],
        ));
        f.add(mk(
            "RpcSs",
            "Remote Procedure Call (RPC)",
            ServiceState::Running,
            StartMode::Auto,
            &[],
        ));
        f.add(mk(
            "LitwarePrint",
            "Litware Print Helper",
            ServiceState::Stopped,
            StartMode::Manual,
            &[],
        ));
        f.allow_user_control("LitwarePrint");
        f
    }

    /// Adds a service (with its config filled in).
    pub fn add(&self, s: ServiceInfo) {
        self.inner.lock().unwrap().services.push(s);
    }

    /// Lets the user start and stop this service without the helper.
    pub fn allow_user_control(&self, name: &str) {
        self.inner
            .lock()
            .unwrap()
            .user_controllable
            .insert(name.to_ascii_lowercase());
    }

    pub fn set_admin_connected(&self, connected: bool) {
        self.inner.lock().unwrap().admin_connected = connected;
    }

    /// Requests the pretend helper accepted, in order.
    pub fn admin_requests(&self) -> Vec<AdminRequest> {
        self.inner.lock().unwrap().admin_log.clone()
    }

    pub fn set_fail_reads(&self, fail: bool) {
        self.inner.lock().unwrap().fail_reads = fail;
    }

    /// The service as currently stored.
    pub fn get(&self, name: &str) -> Option<ServiceInfo> {
        self.inner
            .lock()
            .unwrap()
            .services
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .cloned()
    }
}

impl Default for FakeServices {
    fn default() -> Self {
        FakeServices::new()
    }
}

fn find<'a>(inner: &'a mut Inner, name: &str) -> Result<&'a mut ServiceInfo, WriteError> {
    inner
        .services
        .iter_mut()
        .find(|s| s.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| WriteError::NotFound(format!("There is no service named {name}.")))
}

/// Who performs a write: the user directly, or the helper.
fn authorise(inner: &mut Inner, name: &str, request: AdminRequest) -> Result<(), WriteError> {
    if inner.user_controllable.contains(&name.to_ascii_lowercase()) {
        return Ok(());
    }
    if !inner.admin_connected {
        return Err(WriteError::NeedsAdmin(request));
    }
    inner.admin_log.push(request);
    Ok(())
}

impl ServiceRead for FakeServices {
    fn list(&self) -> Result<Vec<ServiceInfo>, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail_reads {
            return Err(Error::new("list services", "injected failure"));
        }
        // The fast call carries no configuration, like the real one.
        Ok(g.services
            .iter()
            .map(|s| ServiceInfo::basic(&s.name, &s.display_name, s.state, s.accepts_stop))
            .collect())
    }

    fn config(&self) -> Result<Vec<ServiceConfig>, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail_reads {
            return Err(Error::new("read service configuration", "injected failure"));
        }
        Ok(g.services
            .iter()
            .map(|s| ServiceConfig {
                name: s.name.clone(),
                start: s.start,
                description: s.description.clone(),
                dependencies: s.dependencies.clone(),
                account: s.account.clone(),
                trigger_start: s.trigger_start,
            })
            .collect())
    }

    fn state(&self, name: &str) -> Result<ServiceState, Error> {
        self.get(name)
            .map(|s| s.state)
            .ok_or_else(|| Error::new("read service state", format!("no service {name}")))
    }

    fn start_mode(&self, name: &str) -> Result<Option<StartMode>, Error> {
        self.get(name)
            .map(|s| s.start)
            .ok_or_else(|| Error::new("read service start type", format!("no service {name}")))
    }
}

impl ServiceWrite for FakeServices {
    fn start(&self, name: &str) -> Result<ServiceState, WriteError> {
        validate_name(name)?;
        let mut g = self.inner.lock().unwrap();
        let (state, start) = {
            let s = find(&mut g, name)?;
            (s.state, s.start)
        };
        if state.is_active() {
            return Ok(state);
        }
        if start == Some(StartMode::Disabled) {
            return Err(WriteError::Failed(Error::new(
                "start service",
                "the service is disabled",
            )));
        }
        authorise(
            &mut g,
            name,
            AdminRequest::StartService {
                name: name.into(),
                expected_state: state,
            },
        )?;
        let s = find(&mut g, name)?;
        s.state = ServiceState::Running;
        Ok(s.state)
    }

    fn stop(&self, name: &str) -> Result<ServiceState, WriteError> {
        validate_for_change(name)?;
        let mut g = self.inner.lock().unwrap();
        let (state, accepts) = {
            let s = find(&mut g, name)?;
            (s.state, s.accepts_stop)
        };
        if !state.is_active() {
            return Ok(state);
        }
        if !accepts {
            return Err(WriteError::Refused(format!(
                "{name} does not accept a stop request."
            )));
        }
        let dependents: Vec<String> = g
            .services
            .iter()
            .filter(|s| {
                s.state.is_active() && s.dependencies.iter().any(|d| d.eq_ignore_ascii_case(name))
            })
            .map(|s| s.display_name.clone())
            .collect();
        if !dependents.is_empty() {
            return Err(WriteError::Refused(format!(
                "Running services depend on it: {}. Stop them first.",
                dependents.join(", ")
            )));
        }
        authorise(
            &mut g,
            name,
            AdminRequest::StopService {
                name: name.into(),
                expected_state: state,
            },
        )?;
        let s = find(&mut g, name)?;
        s.state = ServiceState::Stopped;
        Ok(s.state)
    }

    fn set_start(&self, name: &str, mode: StartMode) -> Result<StartMode, WriteError> {
        validate_for_change(name)?;
        let mut g = self.inner.lock().unwrap();
        let previous = find(&mut g, name)?.start.ok_or_else(|| {
            WriteError::Refused(format!("The start type of {name} cannot be read."))
        })?;
        if previous == mode {
            return Ok(previous);
        }
        // Configuration always needs the helper, never the user's token.
        let request = AdminRequest::SetServiceStart {
            name: name.into(),
            start: mode,
            expected_current: previous,
        };
        if !g.admin_connected {
            return Err(WriteError::NeedsAdmin(request));
        }
        g.admin_log.push(request);
        find(&mut g, name)?.start = Some(mode);
        Ok(previous)
    }
}
