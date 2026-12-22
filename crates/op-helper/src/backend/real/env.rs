//! Machine environment variables (protocol 6 A.11): the one fixed HKLM
//! key, 64-bit view. **Written for review; the writes are never executed
//! by tests or during development.**
//!
//! The logic ([`RealEnv`]) is separate from the registry calls ([`EnvOs`],
//! [`Win32Env`]) and tested over a fake of them. Names come from requests
//! only as [`op_proto::EnvName`] (printable ASCII, validated) and only as a
//! value name under the constant key; no request names a key.
//!
//! Reads are raw: `RegQueryValueExW` gives the stored type and bytes, with
//! no expansion and no trimming (A.5). The stored spelling of a name is
//! found by listing the key's values, so an edit keeps it and its undo
//! restores it.

use op_proto::EnvKind;
use op_proto::env::ENV_NOT_EDITABLE;

use super::reg::{Key, View};
use crate::backend::{BResult, BackendError, MachineEnvBackend, RawEnv};

/// The machine environment, `HKLM\...\Session Manager\Environment`.
pub const ENV_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

/// The registry calls, on [`ENV_KEY`] only.
pub trait EnvOs: Send {
    /// Every value name, as stored.
    fn names(&self) -> BResult<Vec<String>>;
    /// A value by name (the registry ignores case); `None` if absent.
    fn get(&self, name: &str) -> BResult<Option<(u32, Vec<u8>)>>;
    fn set(&mut self, stored: &str, reg_type: u32, data: &[u8]) -> BResult<()>;
    /// A missing value is success.
    fn delete(&mut self, stored: &str) -> BResult<()>;
}

/// The real backend over an [`EnvOs`].
pub struct RealEnv<O>(pub O);

impl<O: EnvOs> MachineEnvBackend for RealEnv<O> {
    fn read(&self, name: &str) -> BResult<Option<RawEnv>> {
        let names = self.0.names()?;
        let mut same = names.iter().filter(|n| n.eq_ignore_ascii_case(name));
        match (same.next(), same.next()) {
            (Some(stored), None) => Ok(self.0.get(stored)?.map(|(reg_type, data)| RawEnv {
                stored_name: stored.clone(),
                reg_type,
                data,
            })),
            // The registry keeps names unique ignoring case; two that
            // differ only in ASCII case cannot both be there.
            (Some(_), Some(_)) => Err(BackendError::Refused(ENV_NOT_EDITABLE)),
            // No name equal ignoring ASCII case. If the registry still
            // finds one (its case folding is Unicode's), a write would
            // land on a value this read did not see: refuse.
            (None, _) => match self.0.get(name)? {
                Some(_) => Err(BackendError::Refused(ENV_NOT_EDITABLE)),
                None => Ok(None),
            },
        }
    }

    fn write(&mut self, stored_name: &str, reg_type: u32, data: &[u8]) -> BResult<()> {
        // Only the two string types are ever written (A.5).
        if EnvKind::from_reg_type(reg_type).is_none() {
            return Err(BackendError::Refused(ENV_NOT_EDITABLE));
        }
        self.0.set(stored_name, reg_type, data)
    }

    fn delete(&mut self, stored_name: &str) -> BResult<()> {
        self.0.delete(stored_name)
    }
}

/// [`EnvOs`] over the registry.
pub struct Win32Env;

impl EnvOs for Win32Env {
    fn names(&self) -> BResult<Vec<String>> {
        match Key::open(ENV_KEY, View::Native64, false)? {
            Some(k) => k.names(),
            None => Err(BackendError::Unsupported),
        }
    }

    fn get(&self, name: &str) -> BResult<Option<(u32, Vec<u8>)>> {
        match Key::open(ENV_KEY, View::Native64, false)? {
            Some(k) => k.get(name),
            None => Err(BackendError::Unsupported),
        }
    }

    fn set(&mut self, stored: &str, reg_type: u32, data: &[u8]) -> BResult<()> {
        match Key::open(ENV_KEY, View::Native64, true)? {
            Some(k) => k.set(stored, reg_type, data),
            None => Err(BackendError::Unsupported),
        }
    }

    fn delete(&mut self, stored: &str) -> BResult<()> {
        match Key::open(ENV_KEY, View::Native64, true)? {
            Some(k) => k.delete(stored),
            None => Err(BackendError::Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use op_proto::env::{REG_EXPAND_SZ, REG_SZ, request_data};

    use super::*;

    /// A fake key. `fold` is how the "registry" matches names: by default
    /// ASCII case only; a test may add Unicode folds.
    #[derive(Default)]
    struct FakeOs {
        values: BTreeMap<String, (String, u32, Vec<u8>)>,
        sets: Vec<(String, u32, Vec<u8>)>,
        folds: Vec<(&'static str, &'static str)>,
    }

    impl FakeOs {
        fn fold(&self, name: &str) -> String {
            let mut n = name.to_ascii_uppercase();
            for (from, to) in &self.folds {
                n = n.replace(from, to);
            }
            n
        }
        fn put(&mut self, name: &str, ty: u32, text: &str) {
            let k = self.fold(name);
            self.values.insert(k, (name.into(), ty, request_data(text)));
        }
    }

    impl EnvOs for FakeOs {
        fn names(&self) -> BResult<Vec<String>> {
            Ok(self.values.values().map(|(n, ..)| n.clone()).collect())
        }
        fn get(&self, name: &str) -> BResult<Option<(u32, Vec<u8>)>> {
            Ok(self
                .values
                .get(&self.fold(name))
                .map(|(_, t, d)| (*t, d.clone())))
        }
        fn set(&mut self, stored: &str, ty: u32, data: &[u8]) -> BResult<()> {
            self.sets.push((stored.into(), ty, data.to_vec()));
            Ok(())
        }
        fn delete(&mut self, _: &str) -> BResult<()> {
            Ok(())
        }
    }

    #[test]
    fn reads_find_the_stored_spelling_and_the_raw_bytes() {
        let mut os = FakeOs::default();
        os.put("ToolHome", REG_EXPAND_SZ, "%SystemRoot%\\x");
        let env = RealEnv(os);
        let raw = env.read("TOOLHOME").unwrap().unwrap();
        assert_eq!(raw.stored_name, "ToolHome");
        assert_eq!(raw.reg_type, REG_EXPAND_SZ);
        assert_eq!(raw.data, request_data("%SystemRoot%\\x"));
        assert!(env.read("OTHER").unwrap().is_none());
    }

    /// A value the registry matches by a fold that is not ASCII case is
    /// refused rather than overwritten unseen.
    #[test]
    fn a_name_only_unicode_folding_matches_is_refused() {
        let mut os = FakeOs::default();
        os.folds.push(("\u{212A}", "K")); // KELVIN SIGN folds to K
        os.put("\u{212A}EY", REG_SZ, "invented");
        let env = RealEnv(os);
        assert!(matches!(
            env.read("KEY"),
            Err(BackendError::Refused(ENV_NOT_EDITABLE))
        ));
    }

    #[test]
    fn only_string_types_are_written() {
        let mut env = RealEnv(FakeOs::default());
        for ty in [0u32, 3, 4, 7, 11] {
            assert!(env.write("A", ty, &[1, 0, 0, 0]).is_err());
        }
        env.write("A", REG_SZ, &request_data("x")).unwrap();
        env.write("A", REG_EXPAND_SZ, &request_data("x")).unwrap();
        assert_eq!(env.0.sets.len(), 2);
    }

    /// Live, read-only: the machine key lists `Path` as a string value.
    /// Nothing is printed, and no value is kept.
    #[test]
    fn live_machine_path_is_a_string_value() {
        let env = RealEnv(Win32Env);
        let raw = env.read("path").unwrap().expect("Path exists");
        assert!(raw.stored_name.eq_ignore_ascii_case("Path"));
        assert!(matches!(raw.reg_type, REG_SZ | REG_EXPAND_SZ));
    }
}
