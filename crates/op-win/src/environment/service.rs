//! The object pages use: validate, capture the prior state, write, broadcast
//! once, and describe the change for the journal. Plus the undo applier.

use super::{
    EnvError, EnvKind, EnvRead, EnvScope, EnvVar, EnvWrite, decode_state, encode_state, find_var,
    validate_name, validate_value,
};
use op_core::{ApplyError, ChangeApplier, ChangeOp, NewChange, Scope, Value};
use std::sync::Arc;

/// Journal area of environment variable changes. Keys are `user:NAME`.
pub const AREA_ENV: &str = "system.env";

fn op_scope(scope: EnvScope) -> Scope {
    match scope {
        EnvScope::User => Scope::User,
        EnvScope::Machine => Scope::Machine,
    }
}

/// Reads before it writes, so every change comes back with its undo data.
#[derive(Clone)]
pub struct EnvService {
    read: Arc<dyn EnvRead>,
    write: Arc<dyn EnvWrite>,
}

impl EnvService {
    pub fn new(read: Arc<dyn EnvRead>, write: Arc<dyn EnvWrite>) -> EnvService {
        EnvService { read, write }
    }

    fn current(&self, scope: EnvScope, name: &str) -> Result<Option<EnvVar>, EnvError> {
        let vars = self.read.list(scope)?;
        Ok(find_var(&vars, name).cloned())
    }

    /// Creates or changes a variable. `kind` is kept as given (pass the
    /// variable's existing kind when editing). Returns `None` when nothing
    /// would change. The change is broadcast to running programs once.
    pub fn set(
        &self,
        scope: EnvScope,
        name: &str,
        value: &str,
        kind: EnvKind,
    ) -> Result<Option<NewChange>, EnvError> {
        validate_name(name)?;
        validate_value(value)?;
        let before = self.current(scope, name)?;
        if let Some(b) = &before
            && b.value == value
            && b.kind == kind
        {
            return Ok(None);
        }
        // Keep the stored spelling of an existing name.
        let stored_name = before.as_ref().map_or(name, |b| b.name.as_str());
        self.write.set(scope, stored_name, value, kind)?;
        // The value is saved; a broadcast problem must not undo that.
        let _ = self.write.broadcast_change();
        let after = EnvVar::new(stored_name, value, kind);
        let verb = if before.is_some() { "Changed" } else { "Added" };
        let key = format!("{}:{stored_name}", scope.key_prefix());
        Ok(Some(NewChange::reversible(
            format!(
                "{verb} {} variable {stored_name}",
                scope.label().to_lowercase()
            ),
            vec![ChangeOp {
                area: AREA_ENV.into(),
                key,
                scope: op_scope(scope),
                before: encode_state(before.as_ref()),
                after: encode_state(Some(&after)),
            }],
        )))
    }

    /// Deletes a variable (reversible: undo puts back its type and text).
    pub fn remove(&self, scope: EnvScope, name: &str) -> Result<NewChange, EnvError> {
        validate_name(name)?;
        let Some(before) = self.current(scope, name)? else {
            return Err(EnvError::NotFound(format!("{name} does not exist")));
        };
        self.write.remove(scope, &before.name)?;
        let _ = self.write.broadcast_change();
        Ok(NewChange::reversible(
            format!(
                "Deleted {} variable {}",
                scope.label().to_lowercase(),
                before.name
            ),
            vec![ChangeOp {
                area: AREA_ENV.into(),
                key: format!("{}:{}", scope.key_prefix(), before.name),
                scope: op_scope(scope),
                before: encode_state(Some(&before)),
                after: Value::Absent,
            }],
        ))
    }
}

/// Undoes environment changes: puts the saved type and text (or absence)
/// back if the variable is still as the change left it. Only the user scope:
/// machine variables are not written by the UI.
pub struct EnvApplier {
    service: EnvService,
}

impl EnvApplier {
    pub fn new(read: Arc<dyn EnvRead>, write: Arc<dyn EnvWrite>) -> EnvApplier {
        EnvApplier {
            service: EnvService::new(read, write),
        }
    }
}

impl ChangeApplier for EnvApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let name = op
            .key
            .strip_prefix("user:")
            .ok_or_else(|| ApplyError::Invalid(format!("environment key {:?}", op.key)))?;
        validate_name(name).map_err(|e| ApplyError::Invalid(e.to_string()))?;
        let before = decode_state(&op.before)
            .ok_or_else(|| ApplyError::Invalid("saved variable state".into()))?;
        let target = decode_state(&op.after)
            .ok_or_else(|| ApplyError::Invalid("saved variable state".into()))?;
        let current = self
            .service
            .current(EnvScope::User, name)
            .map_err(|e| ApplyError::Failed(e.to_string()))?;
        let current_state = current.as_ref().map(|v| (v.kind, v.value.clone()));
        if current_state != before {
            return Err(ApplyError::Conflict(format!("{name} was changed since")));
        }
        let stored_name = current.as_ref().map_or(name, |v| v.name.as_str());
        let result = match &target {
            Some((kind, value)) => {
                validate_value(value).map_err(|e| ApplyError::Invalid(e.to_string()))?;
                self.service
                    .write
                    .set(EnvScope::User, stored_name, value, *kind)
            }
            None => self.service.write.remove(EnvScope::User, stored_name),
        };
        result.map_err(|e| ApplyError::Failed(e.to_string()))?;
        let _ = self.service.write.broadcast_change();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FakeEnvironment, join_path, split_path};
    use super::*;

    fn service() -> (EnvService, FakeEnvironment) {
        let f = FakeEnvironment::with_fixture();
        (EnvService::new(Arc::new(f.clone()), Arc::new(f.clone())), f)
    }

    fn applier(f: &FakeEnvironment) -> EnvApplier {
        EnvApplier::new(Arc::new(f.clone()), Arc::new(f.clone()))
    }

    #[test]
    fn adding_a_variable_broadcasts_once_and_undo_deletes_it() {
        let (s, f) = service();
        let change = s
            .set(EnvScope::User, "FABRIKAM_KEY", "abc", EnvKind::Sz)
            .unwrap()
            .expect("changed");
        assert_eq!(f.broadcasts(), 1);
        assert_eq!(f.var(EnvScope::User, "FABRIKAM_KEY").unwrap().value, "abc");
        assert_eq!(change.ops.len(), 1);
        assert_eq!(change.ops[0].before, Value::Absent);
        assert_eq!(change.ops[0].scope, Scope::User);
        applier(&f).apply(&change.ops[0].inverse()).unwrap();
        assert!(f.var(EnvScope::User, "FABRIKAM_KEY").is_none());
        assert_eq!(f.broadcasts(), 2, "undo notifies programs too");
    }

    #[test]
    fn editing_keeps_the_type_and_undo_restores_text_and_type() {
        let (s, f) = service();
        let old = f.var(EnvScope::User, "TEMP").unwrap();
        assert_eq!(old.kind, EnvKind::ExpandSz);
        let change = s
            .set(
                EnvScope::User,
                "temp",
                "%USERPROFILE%\\t",
                EnvKind::ExpandSz,
            )
            .unwrap()
            .unwrap();
        // The stored spelling is kept.
        let now = f.var(EnvScope::User, "TEMP").unwrap();
        assert_eq!(now.name, "TEMP");
        assert_eq!(now.value, "%USERPROFILE%\\t");
        applier(&f).apply(&change.ops[0].inverse()).unwrap();
        assert_eq!(f.var(EnvScope::User, "TEMP").unwrap(), old);
    }

    #[test]
    fn an_unchanged_value_writes_nothing() {
        let (s, f) = service();
        let v = f.var(EnvScope::User, "CONTOSO_HOME").unwrap();
        assert!(
            s.set(EnvScope::User, &v.name, &v.value, v.kind)
                .unwrap()
                .is_none()
        );
        assert!(f.log().is_empty());
        assert_eq!(f.broadcasts(), 0);
    }

    #[test]
    fn deleting_is_undoable() {
        let (s, f) = service();
        let old = f.var(EnvScope::User, "CONTOSO_HOME").unwrap();
        let change = s.remove(EnvScope::User, "contoso_home").unwrap();
        assert!(f.var(EnvScope::User, "CONTOSO_HOME").is_none());
        assert_eq!(change.ops[0].after, Value::Absent);
        applier(&f).apply(&change.ops[0].inverse()).unwrap();
        assert_eq!(f.var(EnvScope::User, "CONTOSO_HOME").unwrap(), old);
        assert!(matches!(
            s.remove(EnvScope::User, "NOPE"),
            Err(EnvError::NotFound(_))
        ));
    }

    #[test]
    fn path_edit_keeps_untouched_text_and_is_one_undo_step() {
        let (s, f) = service();
        let old = f.var(EnvScope::User, "Path").unwrap();
        // Unchanged list round-trips byte for byte, so nothing is written.
        let entries = split_path(&old.value);
        assert!(
            s.set(EnvScope::User, "PATH", &join_path(&entries), old.kind)
                .unwrap()
                .is_none()
        );
        // Move the first entry to the end; everything else stays as typed.
        let mut moved = entries.clone();
        let first = moved.remove(0);
        moved.push(first);
        let change = s
            .set(EnvScope::User, "PATH", &join_path(&moved), old.kind)
            .unwrap()
            .unwrap();
        assert_eq!(f.broadcasts(), 1);
        assert_eq!(
            f.var(EnvScope::User, "Path").unwrap().kind,
            EnvKind::ExpandSz
        );
        applier(&f).apply(&change.ops[0].inverse()).unwrap();
        assert_eq!(f.var(EnvScope::User, "Path").unwrap(), old);
    }

    #[test]
    fn undo_refuses_when_the_variable_changed_since() {
        let (s, f) = service();
        let change = s
            .set(EnvScope::User, "CONTOSO_HOME", "E:\\", EnvKind::Sz)
            .unwrap()
            .unwrap();
        s.set(EnvScope::User, "CONTOSO_HOME", "F:\\", EnvKind::Sz)
            .unwrap();
        let err = applier(&f).apply(&change.ops[0].inverse()).unwrap_err();
        assert!(matches!(err, ApplyError::Conflict(_)));
        assert_eq!(f.var(EnvScope::User, "CONTOSO_HOME").unwrap().value, "F:\\");
    }

    #[test]
    fn invalid_input_is_rejected_before_any_write() {
        let (s, f) = service();
        for (n, v) in [("", "x"), ("A=B", "x"), ("OK", "a\0b")] {
            assert!(matches!(
                s.set(EnvScope::User, n, v, EnvKind::Sz),
                Err(EnvError::Invalid(_))
            ));
        }
        assert!(f.log().is_empty());
    }

    #[test]
    fn machine_writes_are_refused_and_change_nothing() {
        let (s, f) = service();
        let e = s
            .set(EnvScope::Machine, "Path", "C:\\x", EnvKind::ExpandSz)
            .unwrap_err();
        assert!(matches!(e, EnvError::ReadOnly));
        assert!(matches!(
            s.remove(EnvScope::Machine, "windir"),
            Err(EnvError::ReadOnly)
        ));
        assert!(f.var(EnvScope::Machine, "windir").is_some());
        assert_eq!(f.broadcasts(), 0);
        // And the applier refuses machine keys outright.
        let op = ChangeOp {
            area: AREA_ENV.into(),
            key: "machine:Path".into(),
            scope: Scope::Machine,
            before: Value::Absent,
            after: Value::Text("S:x".into()),
        };
        assert!(matches!(
            applier(&f).apply(&op),
            Err(ApplyError::Invalid(_))
        ));
    }

    #[test]
    fn a_failed_write_changes_nothing_and_does_not_broadcast() {
        let (s, f) = service();
        f.set_fail_writes(true);
        assert!(matches!(
            s.set(EnvScope::User, "X", "1", EnvKind::Sz),
            Err(EnvError::AccessDenied(_))
        ));
        assert_eq!(f.broadcasts(), 0);
    }
}
