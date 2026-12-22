//! An in-memory environment for tests and the gallery.

use super::{
    EnvError, EnvKind, EnvRead, EnvScope, EnvVar, EnvWrite, StoredValue, find_var, validate_name,
    validate_value,
};
use crate::Error;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
struct Inner {
    user: Vec<EnvVar>,
    machine: Vec<EnvVar>,
    /// System values stored in a form the standard one does not give
    /// (no terminator, odd length), by upper-cased name.
    machine_stored: Vec<StoredValue>,
    /// Folders `dir_exists` says exist.
    dirs: BTreeSet<String>,
    broadcasts: u32,
    fail_reads: bool,
    fail_writes: bool,
    /// Every write, in order, as text: `set user NAME=VALUE`.
    log: Vec<String>,
}

/// An in-memory [`EnvRead`] and [`EnvWrite`]. Clones share state.
#[derive(Clone, Debug, Default)]
pub struct FakeEnvironment {
    inner: Arc<Mutex<Inner>>,
}

impl FakeEnvironment {
    pub fn new() -> FakeEnvironment {
        FakeEnvironment::default()
    }

    /// Synthetic variables only (made-up names and folders), including a
    /// PATH with an empty segment, a duplicate and a missing folder.
    pub fn with_fixture() -> FakeEnvironment {
        let f = FakeEnvironment::new();
        {
            let mut g = f.inner.lock().unwrap();
            g.user = vec![
                EnvVar::new(
                    "Path",
                    "%USERPROFILE%\\bin;C:\\Tools\\Contoso;;C:\\Gone\\Missing;C:\\Tools\\Contoso\\",
                    EnvKind::ExpandSz,
                ),
                EnvVar::new(
                    "TEMP",
                    "%USERPROFILE%\\AppData\\Local\\Temp",
                    EnvKind::ExpandSz,
                ),
                EnvVar::new("CONTOSO_HOME", "D:\\Contoso", EnvKind::Sz),
            ];
            g.machine = vec![
                EnvVar::new(
                    "Path",
                    "%SystemRoot%\\system32;%SystemRoot%;C:\\Tools\\Fabrikam",
                    EnvKind::ExpandSz,
                ),
                EnvVar::new("windir", "%SystemRoot%", EnvKind::ExpandSz),
                EnvVar::new("NUMBER_OF_PROCESSORS_NOTE", "8", EnvKind::Sz),
            ];
            for d in [
                "C:\\Users\\contoso\\bin",
                "C:\\Tools\\Contoso",
                "C:\\Windows\\system32",
                "C:\\Windows",
                "C:\\Tools\\Fabrikam",
            ] {
                g.dirs.insert(d.to_lowercase());
            }
        }
        f
    }

    pub fn set_fail_reads(&self, fail: bool) {
        self.inner.lock().unwrap().fail_reads = fail;
    }

    pub fn set_fail_writes(&self, fail: bool) {
        self.inner.lock().unwrap().fail_writes = fail;
    }

    /// Declares which folders exist (case-insensitive).
    pub fn set_dirs(&self, dirs: &[&str]) {
        let mut g = self.inner.lock().unwrap();
        g.dirs = dirs.iter().map(|d| d.to_lowercase()).collect();
    }

    /// Stores a system value as exactly these bytes, as the registry could
    /// hold it (no terminator, embedded NULs, odd length). `list` then reads
    /// it as the real reader does ([`StoredValue::to_var`]); `stored` returns
    /// the bytes.
    pub fn set_machine_stored(&self, name: &str, reg_type: u32, data: &[u8]) {
        let value = StoredValue {
            name: name.into(),
            reg_type,
            data: data.to_vec(),
        };
        let mut g = self.inner.lock().unwrap();
        g.machine_stored
            .retain(|s| !s.name.eq_ignore_ascii_case(name));
        g.machine.retain(|v| !v.name.eq_ignore_ascii_case(name));
        if let Some(var) = value.to_var() {
            g.machine.push(var);
            g.machine_stored.push(value);
        }
    }

    /// A variable as stored now.
    pub fn var(&self, scope: EnvScope, name: &str) -> Option<EnvVar> {
        let g = self.inner.lock().unwrap();
        let list = match scope {
            EnvScope::User => &g.user,
            EnvScope::Machine => &g.machine,
        };
        find_var(list, name).cloned()
    }

    /// How many times the change was broadcast.
    pub fn broadcasts(&self) -> u32 {
        self.inner.lock().unwrap().broadcasts
    }

    /// Every write so far.
    pub fn log(&self) -> Vec<String> {
        self.inner.lock().unwrap().log.clone()
    }
}

impl EnvRead for FakeEnvironment {
    fn list(&self, scope: EnvScope) -> Result<Vec<EnvVar>, Error> {
        let g = self.inner.lock().unwrap();
        if g.fail_reads {
            return Err(Error::new("read environment variables", "injected failure"));
        }
        Ok(match scope {
            EnvScope::User => g.user.clone(),
            EnvScope::Machine => g.machine.clone(),
        })
    }

    fn stored(&self, scope: EnvScope) -> Result<Vec<StoredValue>, Error> {
        let vars = self.list(scope)?;
        let g = self.inner.lock().unwrap();
        Ok(vars
            .iter()
            .map(|v| {
                g.machine_stored
                    .iter()
                    .find(|s| scope == EnvScope::Machine && s.name.eq_ignore_ascii_case(&v.name))
                    .cloned()
                    .unwrap_or_else(|| StoredValue::from_var(v))
            })
            .collect())
    }

    fn expand(&self, value: &str) -> String {
        value
            .replace("%USERPROFILE%", "C:\\Users\\contoso")
            .replace("%SystemRoot%", "C:\\Windows")
    }

    fn dir_exists(&self, path: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .dirs
            .contains(&path.trim_end_matches('\\').to_lowercase())
    }
}

impl EnvWrite for FakeEnvironment {
    fn set(&self, scope: EnvScope, name: &str, value: &str, kind: EnvKind) -> Result<(), EnvError> {
        validate_name(name)?;
        validate_value(value)?;
        if scope == EnvScope::Machine {
            return Err(EnvError::ReadOnly);
        }
        let mut g = self.inner.lock().unwrap();
        if g.fail_writes {
            return Err(EnvError::AccessDenied("injected failure".into()));
        }
        g.log.push(format!("set user {name}={value}"));
        match g
            .user
            .iter_mut()
            .find(|v| v.name.eq_ignore_ascii_case(name))
        {
            Some(v) => {
                v.value = value.into();
                v.kind = kind;
            }
            None => g.user.push(EnvVar::new(name, value, kind)),
        }
        Ok(())
    }

    fn remove(&self, scope: EnvScope, name: &str) -> Result<(), EnvError> {
        if scope == EnvScope::Machine {
            return Err(EnvError::ReadOnly);
        }
        let mut g = self.inner.lock().unwrap();
        if g.fail_writes {
            return Err(EnvError::AccessDenied("injected failure".into()));
        }
        let Some(i) = g
            .user
            .iter()
            .position(|v| v.name.eq_ignore_ascii_case(name))
        else {
            return Err(EnvError::NotFound(format!("{name} does not exist")));
        };
        g.log.push(format!("remove user {name}"));
        g.user.remove(i);
        Ok(())
    }

    fn broadcast_change(&self) -> Result<(), Error> {
        self.inner.lock().unwrap().broadcasts += 1;
        Ok(())
    }
}
