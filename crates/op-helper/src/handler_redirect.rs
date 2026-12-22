//! The Control Panel redirect, Switch B (protocol 6, `docs/design/protocol-6.md`
//! part B): turning it on and off, its live state, its inverses and the
//! `GetControlPanelRedirect` answer.
//!
//! A forward request carries no expectation (B.1): the only value written
//! or removed is `Ours`, and an enable refuses `Other` in either view. It
//! is planned here from one read of both views, then goes through the
//! shared [`Handler::execute`]. Every field of the record (`changed`,
//! `created_key`, `stale_removed`) and the expected `after` are decided at
//! planning from that read, so the read-back compares the exact state.
//!
//! Inverses go through [`Handler::plan`], which hands them to
//! [`Handler::plan_redirect_inverse`]: undo of an enable removes `Ours`
//! where the enable wrote it and deletes a key it created once that key is
//! empty; undo of a disable restores `Ours` only where the disable removed
//! `Ours` (never a stale value, never a view it left alone) and keeps the
//! stub check. A record whose outcome was unknown is never undone (B.6).

use op_proto::redirect::{REDIRECT_NO_UNDO, REDIRECT_OTHER};
use op_proto::{
    DebuggerValue, HelperError, IfeoView, RedirectState, RedirectStatus, Reply, Snapshot, os_code,
};

use super::{Handler, Plan, journal_err, os};
use crate::backend::BackendError;
use crate::backend::ifeo::{IfeoBitness, IfeoRead, Stub, StubPath};
use crate::journal::{Change, Reconciled, RecordState, ViewFlags};

/// Enabling refused: a value an older or removed OxidePanel left (stale
/// ours) is in a view; a disable removes it.
pub(super) const REDIRECT_STALE: &str = "an older OxidePanel left a redirect to Control Panel; \
     switch the redirect off first";

/// Undo or redo of a redirect record that did not finish cleanly.
pub(super) const REDIRECT_UNSETTLED: &str = "this redirect change did not finish cleanly, so it \
     is not undone; switch the redirect on or off instead";

const OURS: IfeoView = IfeoView {
    key_present: true,
    debugger: DebuggerValue::Ours,
};

fn flag(f: ViewFlags, v: IfeoBitness) -> bool {
    match v {
        IfeoBitness::Native => f.native,
        IfeoBitness::Wow32 => f.wow32,
    }
}

fn set(f: &mut ViewFlags, v: IfeoBitness) {
    match v {
        IfeoBitness::Native => f.native = true,
        IfeoBitness::Wow32 => f.wow32 = true,
    }
}

fn view(s: &RedirectState, v: IfeoBitness) -> IfeoView {
    match v {
        IfeoBitness::Native => s.native,
        IfeoBitness::Wow32 => s.wow32,
    }
}

fn view_mut(s: &mut RedirectState, v: IfeoBitness) -> &mut IfeoView {
    match v {
        IfeoBitness::Native => &mut s.native,
        IfeoBitness::Wow32 => &mut s.wow32,
    }
}

fn read_of(r: &[IfeoRead; 2], v: IfeoBitness) -> IfeoRead {
    match v {
        IfeoBitness::Native => r[0],
        IfeoBitness::Wow32 => r[1],
    }
}

fn state(r: &[IfeoRead; 2]) -> RedirectState {
    RedirectState {
        native: r[0].view,
        wow32: r[1].view,
    }
}

fn redirect(s: &Snapshot) -> Option<RedirectState> {
    match s {
        Snapshot::Redirect(s) => Some(*s),
        _ => None,
    }
}

impl Handler {
    fn ifeo_read(&self) -> Result<[IfeoRead; 2], HelperError> {
        let ifeo = &self.b.ifeo;
        Ok([
            ifeo.read(IfeoBitness::Native).map_err(os)?,
            ifeo.read(IfeoBitness::Wow32).map_err(os)?,
        ])
    }

    /// Live state of both views.
    pub(super) fn redirect_live(&self) -> Result<Snapshot, HelperError> {
        Ok(Snapshot::Redirect(state(&self.ifeo_read()?)))
    }

    /// The stub, or the B.4 sentence for why not.
    fn stub_ready(&self) -> Result<StubPath, HelperError> {
        match self.b.ifeo.stub().map_err(os)? {
            Stub::Ready(p) => Ok(p),
            Stub::Refused(s) => Err(HelperError::policy(s.refusal().unwrap_or(REDIRECT_NO_UNDO))),
        }
    }

    /// `GetControlPanelRedirect`: both views and the stub's state; reads
    /// only.
    pub(super) fn redirect_status(&self) -> Result<Reply, HelperError> {
        let state = state(&self.ifeo_read()?);
        let stub = self.b.ifeo.stub().map_err(os)?.state();
        Ok(Reply::ControlPanelRedirect(RedirectStatus { state, stub }))
    }

    /// A forward `SetControlPanelRedirect` (B.4).
    pub(super) fn mutate_redirect(&mut self, enabled: bool) -> Result<Reply, HelperError> {
        // Turning it off never needs the stub.
        if enabled {
            self.stub_ready()?;
        }
        let reads = self.ifeo_read()?;
        let before = state(&reads);
        let mut after = before;
        let (mut changed, mut created_key, mut stale_removed) =
            (ViewFlags::NONE, ViewFlags::NONE, ViewFlags::NONE);
        if enabled {
            let others: Vec<&IfeoRead> = reads.iter().filter(|r| r.is_other()).collect();
            if !others.is_empty() {
                let stale_only = others.iter().all(|r| r.stale_ours);
                return Err(HelperError::policy(if stale_only {
                    REDIRECT_STALE
                } else {
                    REDIRECT_OTHER
                }));
            }
            for v in IfeoBitness::BOTH {
                let r = read_of(&reads, v);
                if !r.is_ours() {
                    set(&mut changed, v);
                    if !r.view.key_present {
                        set(&mut created_key, v);
                    }
                    *view_mut(&mut after, v) = OURS;
                }
            }
        } else {
            for v in IfeoBitness::BOTH {
                let r = read_of(&reads, v);
                if r.is_ours() || r.stale_ours {
                    set(&mut changed, v);
                    if r.stale_ours {
                        set(&mut stale_removed, v);
                    }
                    // A forward disable never deletes a key (B.4).
                    view_mut(&mut after, v).debugger = DebuggerValue::Absent;
                }
            }
        }
        if !changed.any() {
            return Ok(Reply::Done);
        }
        let plan = Plan {
            change: Change::ControlPanelRedirect {
                enabled,
                changed,
                created_key,
                stale_removed,
            },
            before: Snapshot::Redirect(before),
            after: Snapshot::Redirect(after),
            apply_data: None,
            save_payload: None,
        };
        let before = plan.before.clone();
        let (journal_id, after) = self.execute(plan, None)?;
        Ok(Reply::Applied {
            journal_id,
            before,
            after,
        })
    }

    /// Before undo or redo of record `id`: a redirect record (or its
    /// latest undo) whose outcome was unknown is never undone; a fresh
    /// enable or disable is the way out (B.6). Other records pass.
    pub(super) fn redirect_precheck(&self, id: u64) -> Result<(), HelperError> {
        let Ok(Some(rec)) = self.journal.get(id) else {
            return Ok(()); // the generic path answers
        };
        if !matches!(rec.entry.change, Change::ControlPanelRedirect { .. }) {
            return Ok(());
        }
        let unsettled = matches!(
            rec.state,
            RecordState::Pending | RecordState::Reconciled(Reconciled::Unknown)
        );
        if unsettled
            || self
                .journal
                .unconfirmed_undo(id)
                .map_err(journal_err)?
                .is_some()
        {
            return Err(HelperError::policy(REDIRECT_UNSETTLED));
        }
        Ok(())
    }

    /// `plan` for a redirect inverse, from one read of both views.
    /// `expected` is the undone record's `after`.
    pub(super) fn plan_redirect_inverse(
        &self,
        change: &Change,
        expected: &Snapshot,
    ) -> Result<Plan, HelperError> {
        let Change::ControlPanelRedirect {
            enabled,
            changed,
            created_key,
            ..
        } = *change
        else {
            return Err(HelperError::journal_unavailable());
        };
        let reads = self.ifeo_read()?;
        let before = state(&reads);
        if Snapshot::Redirect(before) != *expected {
            return Err(HelperError::Conflict {
                actual: Snapshot::Redirect(before),
            });
        }
        let mut after = before;
        let mut deletes = ViewFlags::NONE;
        if enabled {
            // Undo of a disable: `Ours` back where it removed `Ours`, to a
            // stub that still passes its check.
            self.stub_ready()?;
            let mut created = ViewFlags::NONE;
            for v in IfeoBitness::BOTH.into_iter().filter(|v| flag(changed, *v)) {
                if !view(&before, v).key_present {
                    set(&mut created, v);
                }
                *view_mut(&mut after, v) = OURS;
            }
            deletes = created;
        } else {
            // Undo of an enable: `Ours` out where it wrote it; a key it
            // created goes once it holds nothing else.
            for v in IfeoBitness::BOTH.into_iter().filter(|v| flag(changed, *v)) {
                let w = view_mut(&mut after, v);
                w.debugger = DebuggerValue::Absent;
                if flag(created_key, v) && read_of(&reads, v).only_debugger {
                    w.key_present = false;
                    set(&mut deletes, v);
                }
            }
        }
        Ok(Plan {
            change: Change::ControlPanelRedirect {
                enabled,
                changed,
                created_key: deletes,
                stale_removed: ViewFlags::NONE,
            },
            before: Snapshot::Redirect(before),
            after: Snapshot::Redirect(after),
            apply_data: None,
            save_payload: None,
        })
    }

    /// Writes a redirect plan, the 64-bit view first; on a failure, the
    /// views already touched go back to `before` (B.5).
    pub(super) fn apply_redirect(&mut self, plan: &Plan) -> Result<(), HelperError> {
        let Change::ControlPanelRedirect {
            enabled, changed, ..
        } = plan.change
        else {
            return Err(HelperError::journal_unavailable());
        };
        let (Some(before), Some(after)) = (redirect(&plan.before), redirect(&plan.after)) else {
            return Err(HelperError::journal_unavailable());
        };
        let stub = if enabled {
            Some(self.stub_ready()?)
        } else {
            None
        };
        let mut touched = Vec::new();
        for v in IfeoBitness::BOTH.into_iter().filter(|v| flag(changed, *v)) {
            touched.push(v);
            if let Err(e) = self.apply_view(v, stub.as_ref(), view(&before, v), view(&after, v)) {
                return Err(self.roll_back(&touched, &before, e));
            }
        }
        Ok(())
    }

    fn apply_view(
        &mut self,
        v: IfeoBitness,
        stub: Option<&StubPath>,
        before: IfeoView,
        after: IfeoView,
    ) -> Result<(), BackendError> {
        let ifeo = &mut self.b.ifeo;
        match stub {
            Some(stub) => {
                ifeo.create_key(v)?;
                ifeo.set_debugger(v, stub)
            }
            None => {
                ifeo.delete_debugger(v)?;
                if before.key_present && !after.key_present {
                    ifeo.delete_key_if_empty(v)?;
                }
                Ok(())
            }
        }
    }

    /// Puts each touched view back to `before`, newest first. The write's
    /// own error if every view is back; `ROLLBACK_FAILED` if one is not
    /// (a stale value or a missing stub cannot be put back).
    fn roll_back(
        &mut self,
        touched: &[IfeoBitness],
        before: &RedirectState,
        e: BackendError,
    ) -> HelperError {
        let mut ok = true;
        for v in touched.iter().rev() {
            ok &= self.restore_view(*v, view(before, *v));
        }
        if ok {
            os(e)
        } else {
            HelperError::os(os_code::ROLLBACK_FAILED)
        }
    }

    fn restore_view(&mut self, v: IfeoBitness, before: IfeoView) -> bool {
        let stub = match before.debugger {
            DebuggerValue::Ours => match self.stub_ready() {
                Ok(s) => Some(s),
                Err(_) => return false,
            },
            _ => None,
        };
        let ifeo = &mut self.b.ifeo;
        match (before.key_present, before.debugger) {
            (false, _) => ifeo.delete_debugger(v).is_ok() && ifeo.delete_key_if_empty(v).is_ok(),
            (true, DebuggerValue::Absent) => {
                ifeo.create_key(v).is_ok() && ifeo.delete_debugger(v).is_ok()
            }
            (true, DebuggerValue::Ours) => match stub {
                Some(stub) => ifeo.create_key(v).is_ok() && ifeo.set_debugger(v, &stub).is_ok(),
                None => false,
            },
            (true, DebuggerValue::Other { .. }) => false,
        }
    }
}

/// The inverse of a redirect record (B.6).
pub(super) fn inverse(change: &Change) -> Result<(Change, Option<Vec<u8>>), HelperError> {
    let Change::ControlPanelRedirect {
        enabled,
        changed,
        created_key,
        stale_removed,
    } = *change
    else {
        return Err(HelperError::journal_unavailable());
    };
    let inverse = if enabled {
        Change::ControlPanelRedirect {
            enabled: false,
            changed,
            created_key,
            stale_removed: ViewFlags::NONE,
        }
    } else {
        // Never a stale value back: `Ours` only where `Ours` was removed.
        let restore = changed.without(stale_removed);
        if !restore.any() {
            return Err(HelperError::policy(REDIRECT_NO_UNDO));
        }
        Change::ControlPanelRedirect {
            enabled: true,
            changed: restore,
            created_key: ViewFlags::NONE,
            stale_removed: ViewFlags::NONE,
        }
    };
    Ok((inverse, None))
}
