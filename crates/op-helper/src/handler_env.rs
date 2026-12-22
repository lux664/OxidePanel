//! Machine environment variables (protocol 6, `docs/design/protocol-6.md`
//! part A): the forward requests, their live state and their inverses.
//!
//! A forward request does not fit [`Handler::plan`]: its expectation is the
//! UI's plain SHA-256 ([`EnvExpect`]), not a [`Snapshot`]. So it is planned
//! here, from **one** raw read: the plain digest for the conflict check, the
//! keyed snapshot for the record and the payload's `before` all come from
//! the same bytes. It then goes through the shared [`Handler::execute`]
//! (journal first, write, read back by keyed digest).
//!
//! Inverses (undo, redo) do go through `plan`, whose `MachineEnvVar` arm
//! checks the payload against the record instead of the forward policy:
//! they restore bytes the registry held before, so they are exempt from
//! the name policy and the text rules (A.6), and never cross the pipe.
//!
//! **Secrecy.** Values travel only in the payload bytes (`Plan::apply_data`,
//! `Plan::save_payload`) and in [`EnvPayload`], whose `Debug` is redacted.
//! Records, replies and refusals carry [`EnvSnap`]s and names only.

use op_proto::env::{ENV_NOT_EDITABLE, ENV_UNCHECKABLE, editable_text, env_refusal};
use op_proto::{EnvExpect, EnvKind, EnvName, EnvSnap, EnvValue, HelperError, Reply, Snapshot};
use serde::{Deserialize, Serialize};

use super::{Handler, Plan, os};
use crate::backend::{EnvKey, RawEnv};
use crate::journal::Change;

/// One stored value: registry type and data bytes exactly.
pub(crate) type Stored = (u32, Vec<u8>);

/// What a record's payload file holds for a machine variable (A.7): the
/// name as stored and the bytes before and after the change. For an
/// inverse, `before` is what is live now and `after` what it restores.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EnvPayload {
    pub stored_name: String,
    pub before: Option<Stored>,
    pub after: Option<Stored>,
}

impl std::fmt::Debug for EnvPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "EnvPayload {{ stored_name: {:?}, .. }}",
            self.stored_name
        )
    }
}

impl EnvPayload {
    fn encode(&self) -> Vec<u8> {
        postcard::to_stdvec(self).unwrap_or_default()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (p, rest) = postcard::take_from_bytes::<Self>(bytes).ok()?;
        rest.is_empty().then_some(p)
    }

    /// The same change seen from its end: what an inverse saves.
    fn swapped(self) -> Self {
        EnvPayload {
            stored_name: self.stored_name,
            before: self.after,
            after: self.before,
        }
    }
}

/// The keyed snapshot of a stored value. A value of a type other than
/// REG_SZ or REG_EXPAND_SZ is never written by the helper, but it can be
/// live (a conflict, a change made since): it gets a digest over its real
/// type, so it never equals a snapshot of a string value.
pub(crate) fn snap(key: &[u8; 32], name: &str, stored: Option<(u32, &[u8])>) -> EnvSnap {
    match stored {
        None => EnvSnap::Absent,
        Some((ty, data)) => {
            op_proto::win::env_snap(key, name, Some((ty, data))).unwrap_or(EnvSnap::Present {
                kind: EnvKind::Plain,
                key_id: op_proto::win::env_key_id(key),
                digest: op_proto::win::hmac_sha256(
                    key,
                    &op_proto::env::keyed_input(name, ty, data),
                ),
            })
        }
    }
}

fn as_ref(raw: &Option<RawEnv>) -> Option<(u32, &[u8])> {
    raw.as_ref().map(|r| (r.reg_type, r.data.as_slice()))
}

fn stored_ref(s: &Option<Stored>) -> Option<(u32, &[u8])> {
    s.as_ref().map(|(t, d)| (*t, d.as_slice()))
}

/// The key id a snapshot was made with, if it holds one.
fn key_id_of(s: &Snapshot) -> Option<[u8; 8]> {
    match s {
        Snapshot::MachineEnv(EnvSnap::Present { key_id, .. }) => Some(*key_id),
        _ => None,
    }
}

impl Handler {
    /// `payload\` passes its read check (A.8), or every environment request
    /// is refused as journal unavailable and nothing is written there.
    fn env_private(&self) -> Result<(), HelperError> {
        match self.b.vault.private() {
            Ok(true) => Ok(()),
            _ => Err(HelperError::journal_unavailable()),
        }
    }

    /// The digest key for reading: loaded, never created. Missing or
    /// failing its check: the record "can no longer be checked".
    pub(super) fn env_key(&self) -> Result<[u8; 32], HelperError> {
        self.env_private()?;
        match self
            .b
            .vault
            .load_key()
            .map_err(|_| HelperError::policy(ENV_UNCHECKABLE))?
        {
            EnvKey::Key(k) => Ok(k),
            EnvKey::Missing | EnvKey::Bad => Err(HelperError::policy(ENV_UNCHECKABLE)),
        }
    }

    /// Live state of a variable, by keyed digest.
    pub(super) fn env_live(&self, name: &EnvName) -> Result<Snapshot, HelperError> {
        let key = self.env_key()?;
        let raw = self.b.env.read(&name.0).map_err(os)?;
        Ok(Snapshot::MachineEnv(snap(&key, &name.0, as_ref(&raw))))
    }

    /// Before undo or redo of record `id` (A.7 order): `payload\` checked,
    /// the key loaded and its id equal to the record's, all before any
    /// digest is compared, so a lost or replaced key is a clear refusal
    /// and never a misleading conflict. Other kinds of record pass.
    pub(super) fn env_precheck(&self, id: u64) -> Result<(), HelperError> {
        let Ok(Some(rec)) = self.journal.get(id) else {
            return Ok(()); // the generic path answers
        };
        if !matches!(rec.entry.change, Change::MachineEnvVar { .. }) {
            return Ok(());
        }
        let key = self.env_key()?;
        let id_now = op_proto::win::env_key_id(&key);
        for s in [&rec.entry.before, &rec.entry.after] {
            if key_id_of(s).is_some_and(|k| k != id_now) {
                return Err(HelperError::policy(ENV_UNCHECKABLE));
            }
        }
        Ok(())
    }

    /// A forward `SetMachineEnvVar` (`value` is `Some`) or
    /// `DeleteMachineEnvVar` (A.6 steps 0-5).
    pub(super) fn mutate_env(
        &mut self,
        name: EnvName,
        value: Option<EnvValue>,
        expected: EnvExpect,
    ) -> Result<Reply, HelperError> {
        // 0. The journal, `payload\` and the key; only a forward request
        //    creates a key, and only when no key file exists.
        self.journal
            .available()
            .map_err(|_| HelperError::journal_unavailable())?;
        self.env_private()?;
        let key = match self
            .b
            .vault
            .load_key()
            .map_err(|_| HelperError::journal_unavailable())?
        {
            EnvKey::Key(k) => k,
            EnvKey::Bad => return Err(HelperError::journal_unavailable()),
            EnvKey::Missing => self
                .b
                .vault
                .create_key()
                .map_err(|_| HelperError::journal_unavailable())?,
        };

        // 1. Resolve, ignoring ASCII case; one raw read.
        let raw = self.b.env.read(&name.0).map_err(os)?;
        let deleting = value.is_none();
        if deleting && raw.is_none() {
            return Err(HelperError::not_found("variable"));
        }
        // 2. Only a value the same paths can restore exactly.
        if let Some(r) = &raw
            && editable_text(&r.stored_name, r.reg_type, &r.data).is_none()
        {
            return Err(HelperError::policy(ENV_NOT_EDITABLE));
        }
        let live = snap(&key, &name.0, as_ref(&raw));
        // 3. Conflict, against the UI's plain digest of the same bytes.
        if op_proto::win::env_expect(as_ref(&raw)).as_ref() != Some(&expected) {
            return Err(HelperError::Conflict {
                actual: Snapshot::MachineEnv(live),
            });
        }
        // 4. The name policy, forward only.
        if let Some(why) = env_refusal(&name.0, deleting) {
            return Err(HelperError::policy(why));
        }
        // 5. Journal, then write.
        let stored_name = raw
            .as_ref()
            .map_or_else(|| name.0.clone(), |r| r.stored_name.clone());
        let new: Option<Stored> =
            value.map(|v| (v.kind.reg_type(), op_proto::env::request_data(&v.text.0)));
        let after = snap(&key, &stored_name, stored_ref(&new));
        let payload = EnvPayload {
            stored_name: stored_name.clone(),
            before: raw.map(|r| (r.reg_type, r.data)),
            after: new,
        }
        .encode();
        let plan = Plan {
            change: Change::MachineEnvVar {
                name: EnvName(stored_name),
                to: after,
            },
            before: Snapshot::MachineEnv(live),
            after: Snapshot::MachineEnv(after),
            apply_data: Some(payload.clone()),
            save_payload: Some(payload),
        };
        let before = plan.before.clone();
        let (journal_id, after) = self.execute(plan, None)?;
        Ok(Reply::Applied {
            journal_id,
            before,
            after,
        })
    }

    /// `plan`'s arm for an inverse: the payload is checked against the
    /// record instead of the forward policy. `expected` is the record's
    /// `after` (what is live now), `restored` its `before`. Any mismatch
    /// is a damaged journal: nothing is written.
    pub(super) fn plan_env_inverse(
        &self,
        name: &EnvName,
        to: EnvSnap,
        apply_data: Option<&[u8]>,
        expected: &Snapshot,
        restored: Option<&Snapshot>,
    ) -> Result<Snapshot, HelperError> {
        let damaged = HelperError::journal_unavailable;
        let key = self.env_key()?;
        let p = apply_data
            .and_then(EnvPayload::decode)
            .ok_or_else(damaged)?;
        if !name.is(&p.stored_name) {
            return Err(damaged());
        }
        // What it writes must be a string value, or nothing.
        if let Some((ty, _)) = &p.after
            && EnvKind::from_reg_type(*ty).is_none()
        {
            return Err(damaged());
        }
        let restores = Snapshot::MachineEnv(snap(&key, &name.0, stored_ref(&p.after)));
        let replaces = Snapshot::MachineEnv(snap(&key, &name.0, stored_ref(&p.before)));
        if Some(&restores) != restored
            || restores != Snapshot::MachineEnv(to)
            || &replaces != expected
        {
            return Err(damaged());
        }
        Ok(restores)
    }

    /// Writes (or deletes) what the payload says the variable becomes.
    pub(super) fn apply_env(&mut self, apply_data: Option<&[u8]>) -> Result<(), HelperError> {
        let p = apply_data
            .and_then(EnvPayload::decode)
            .ok_or_else(HelperError::journal_unavailable)?;
        match &p.after {
            Some((ty, data)) => self.b.env.write(&p.stored_name, *ty, data).map_err(os),
            None => self.b.env.delete(&p.stored_name).map_err(os),
        }
    }
}

/// The inverse of an environment change: the same name, back to the
/// record's `before`, with the payload seen from its end.
pub(super) fn inverse(
    name: &EnvName,
    before: &Snapshot,
    payload: Option<Vec<u8>>,
) -> Result<(Change, Option<Vec<u8>>), HelperError> {
    let Snapshot::MachineEnv(to) = before else {
        return Err(HelperError::journal_unavailable());
    };
    let p = payload
        .as_deref()
        .and_then(EnvPayload::decode)
        .ok_or_else(HelperError::journal_unavailable)?;
    Ok((
        Change::MachineEnvVar {
            name: name.clone(),
            to: *to,
        },
        Some(p.swapped().encode()),
    ))
}
