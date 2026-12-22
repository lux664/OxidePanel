//! Machine-wide environment variables, UI side of protocol 6
//! (`docs/design/protocol-6.md` part A).
//!
//! The elevated helper decides and enforces; this file makes the page tell
//! the owner *before* a request would be refused (the same name policy, read
//! from `op_proto::env`), asks for the confirmations the design requires, builds
//! the two requests, words the helper's answers, and tells running programs
//! about a change (the UI process does that, never the helper).
//!
//! **Secrets.** A variable's value is only ever in the request on the pipe.
//! Nothing here puts one into a message, a journal entry, a History line or a
//! log line: texts are made from the variable's name, the kind of change and
//! rule names. The journal entry's before and after are the helper's keyed
//! digests (`EnvSnap`), which are value-free by design.

use std::sync::Arc;
use std::time::Duration;

use crate::helper::{Failure, HelperSession};
use crate::state::toast;
use gpui::App;
use op_core::{ChangeOp, NewChange, Scope, Value};
use op_proto::env::{
    ENV_NOT_EDITABLE, EnvClass, EnvExpect, EnvKind as WireKind, EnvName, EnvSnap, EnvText,
    EnvValue, check_env_text, digest_input, editable_text, env_class, env_refusal,
};
use op_proto::{HelperError, Reply, Request, Snapshot, WriteRecord};
use op_ui::controls::Toast;
use op_win::environment::{EnvKind, EnvWrite, StoredValue, SystemEnvironment};

/// The journal area and the key prefix of machine variables. User variables
/// are `user:NAME` in the same area; the page applier accepts only those.
pub(crate) const KEY_PREFIX: &str = "machine:";

// ---------------------------------------------------------------- kinds and digests

/// The wire kind for a variable's registry type.
pub(crate) fn wire_kind(k: EnvKind) -> WireKind {
    match k {
        EnvKind::Sz => WireKind::Plain,
        EnvKind::ExpandSz => WireKind::Expandable,
    }
}

/// What the helper's conflict guard should find: the value exactly as it is
/// stored (its type and its bytes), as the page last read it. `None` is "the
/// variable did not exist".
///
/// The digest is over the stored bytes themselves, so a value stored without
/// a terminator, or in any other form the registry allows, matches what the
/// helper reads.
pub(crate) fn expect_for(stored: Option<&StoredValue>) -> EnvExpect {
    match stored {
        None => EnvExpect::Absent,
        Some(s) => match WireKind::from_reg_type(s.reg_type) {
            Some(kind) => EnvExpect::Present {
                kind,
                sha256: op_proto::win::sha256(&digest_input(s.reg_type, &s.data)),
            },
            // Not a string type: nothing the page can edit. Absent never
            // matches a present value, so the helper answers a conflict.
            None => EnvExpect::Absent,
        },
    }
}

// ---------------------------------------------------------------- policy mirror

/// What the page does with an attempted change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Applied at once; it lands in the undo history.
    Free,
    /// Ask first.
    Confirm(Risk),
    /// The helper would refuse it. The sentence says why; nothing is sent.
    Refused(String),
}

/// Why a confirmation is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Risk {
    /// Every delete of a machine variable (the owner's decision).
    Delete,
    /// `Path`, `PATHEXT`, `TEMP`, `TMP`: privileged programs read them, so
    /// the design asks for an extra confirmation that names the risk.
    Essential,
}

/// Whether the machine variable of that name (`stored`, if it exists) may be
/// set to a new value. `name` is what the owner typed or the stored name.
pub(crate) fn edit_gate(name: &str, stored: Option<&StoredValue>) -> Gate {
    if let Err(rule) = EnvName(name.to_string()).check() {
        return Gate::Refused(format!("The name {rule}."));
    }
    if let Some(why) = env_refusal(name, false) {
        return Gate::Refused(why);
    }
    // A stored value the helper could not restore exactly (no string type,
    // an odd length, a NUL inside, invalid UTF-16) is Windows' own
    // dialog's to change.
    if let Some(s) = stored
        && editable_text(name, s.reg_type, &s.data).is_none()
    {
        return Gate::Refused(ENV_NOT_EDITABLE.to_string());
    }
    match env_class(name) {
        EnvClass::Essential => Gate::Confirm(Risk::Essential),
        _ => Gate::Free,
    }
}

/// Whether the stored variable `name` may be deleted (always after a
/// confirmation).
pub(crate) fn delete_gate(name: &str, stored: &StoredValue) -> Gate {
    if EnvName(name.to_string()).check().is_err() {
        return Gate::Refused(ENV_NOT_EDITABLE.to_string());
    }
    if let Some(why) = env_refusal(name, true) {
        return Gate::Refused(why);
    }
    if editable_text(name, stored.reg_type, &stored.data).is_none() {
        return Gate::Refused(ENV_NOT_EDITABLE.to_string());
    }
    Gate::Confirm(Risk::Delete)
}

/// The one short line a locked row shows.
pub(crate) fn short_reason(name: &str, delete: bool) -> &'static str {
    match (env_class(name), delete) {
        (EnvClass::Windows, _) => "Defined by Windows: read only here",
        (EnvClass::CodeLoading, false) => {
            "Can make programs run other code: not set for all users here"
        }
        (EnvClass::Essential, true) => "Windows needs it: it can be edited, not deleted",
        _ => "Only Windows' own dialog can change it",
    }
}

/// What a confirmation says.
pub(crate) struct Confirmation {
    pub title: String,
    pub body: String,
    pub label: String,
}

/// The text of the confirmation for `risk` on `name`. Names only.
pub(crate) fn confirmation(risk: Risk, name: &str) -> Confirmation {
    match risk {
        Risk::Delete => Confirmation {
            title: format!("Delete {name} for all users?"),
            body: format!(
                "{name} is removed for every account on this PC. Programs that are already \
                 running keep their copy until they restart. You can undo this from History."
            ),
            label: "Delete".into(),
        },
        Risk::Essential => {
            let what = match name.to_ascii_uppercase().as_str() {
                "PATH" => {
                    "decides which program runs when any account, administrators and Windows \
                     services included, starts one by name. A folder that ordinary users can \
                     write to, placed early, lets their programs run in place of system ones"
                }
                "PATHEXT" => {
                    "decides which file types Windows runs as programs for every account, \
                     administrators included"
                }
                _ => {
                    "is where installers and services run and unpack files for every account; \
                     a folder ordinary users can write to invites planting"
                }
            };
            Confirmation {
                title: format!("Change {name} for all users?"),
                body: format!(
                    "{name} {what}. Only use folders you trust. You can undo this from History."
                ),
                label: "Change".into(),
            }
        }
    }
}

// ---------------------------------------------------------------- the helper's state

/// Whether, and how, the machine section can be changed from this copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HelperState {
    /// An installed copy: the first change asks for administrator permission
    /// once. Nothing asks when the page opens.
    Ready,
    /// This copy cannot start the helper. The section is read only and says
    /// why, in the session's own words where it has them.
    Unavailable(String),
}

impl HelperState {
    pub(crate) fn can_change(&self) -> bool {
        matches!(self, HelperState::Ready)
    }
}

/// The helper's state for the page. **Blocking** (the session's one-time
/// disk check): call off the UI thread. Never launches the helper.
///
/// The words are the session's ([`crate::helper::status`]), the same ones
/// every other page shows.
pub(crate) fn helper_state(session: &HelperSession) -> HelperState {
    // The disk check first, so the status below has its verdict.
    let _ = session.check();
    let status = session.admin_status();
    if status.usable {
        HelperState::Ready
    } else {
        HelperState::Unavailable(status.note.unwrap_or(status.label_or_default()).to_string())
    }
}

/// Said on an installed copy, once, under the section's title.
pub(crate) const FIRST_CHANGE_NOTE: &str = "Changes here apply to every account on this PC. \
    The first change asks for administrator permission once.";

// ---------------------------------------------------------------- requests

/// One machine change, as the page decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// Create or change. `name` is the variable's stored spelling when it
    /// exists (the helper writes under that anyway). `value` is secret.
    Set {
        name: String,
        kind: EnvKind,
        value: Secret,
        expect: EnvExpect,
    },
    Delete {
        name: String,
        expect: EnvExpect,
    },
}

/// A variable's text. `Debug` prints nothing of it, so a `{:?}` of a change
/// or a failure can never carry it into a log.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Change {
    pub(crate) fn name(&self) -> &str {
        match self {
            Change::Set { name, .. } | Change::Delete { name, .. } => name,
        }
    }

    pub(crate) fn is_delete(&self) -> bool {
        matches!(self, Change::Delete { .. })
    }

    /// The request to send. Validation by the page comes first; the session
    /// validates again before anything is launched.
    pub(crate) fn request(&self) -> Request {
        match self {
            Change::Set {
                name,
                kind,
                value,
                expect,
            } => Request::SetMachineEnvVar {
                name: EnvName(name.clone()),
                value: EnvValue {
                    kind: wire_kind(*kind),
                    text: EnvText(value.0.clone()),
                },
                expected_current: expect.clone(),
            },
            Change::Delete { name, expect } => Request::DeleteMachineEnvVar {
                name: EnvName(name.clone()),
                expected_current: expect.clone(),
            },
        }
    }

    /// The rule a `Set` breaks, by name, before anything is sent. Never the
    /// text.
    pub(crate) fn invalid(&self) -> Option<String> {
        match self {
            Change::Set {
                name, kind, value, ..
            } => check_env_text(name, wire_kind(*kind), &value.0)
                .err()
                .map(|rule| format!("{name}: the value {rule}.")),
            Change::Delete { .. } => None,
        }
    }

    /// The History line (a fact that stays true): the name and what was
    /// done. `existed`: the variable was there before a `Set`.
    pub(crate) fn description(&self, existed: bool) -> String {
        let name = self.name();
        match self {
            Change::Delete { .. } => format!("Deleted {name} for all users"),
            Change::Set { .. } if !existed => format!("Added {name} for all users"),
            Change::Set { .. } => format!("Changed {name} for all users"),
        }
    }
}

/// What a confirmed change came back with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sent {
    pub before: EnvSnap,
    pub after: EnvSnap,
}

/// Sends `change` through `session` and reads the reply. **Blocking**: off
/// the UI thread. The session may start the helper (one prompt); the helper
/// journal id goes to the current [`crate::helper::capture`].
pub(crate) fn send(session: &Arc<HelperSession>, change: &Change) -> Result<Sent, Failure> {
    match session.send(change.request())? {
        Reply::Applied {
            before: Snapshot::MachineEnv(before),
            after: Snapshot::MachineEnv(after),
            ..
        } => Ok(Sent { before, after }),
        _ => Err(Failure::Unsupported(
            "The administrator helper answered something unexpected, so the page now shows what \
             is set."
                .into(),
        )),
    }
}

/// A snapshot as a journal value: the helper's own keyed digest, never the
/// data.
fn snap_value(s: &EnvSnap) -> Value {
    match s {
        EnvSnap::Absent => Value::Absent,
        EnvSnap::Present {
            kind,
            key_id,
            digest,
        } => Value::Text(format!(
            "{}:{}:{}",
            match kind {
                WireKind::Plain => "plain",
                WireKind::Expandable => "expandable",
            },
            op_proto::to_hex(key_id),
            op_proto::to_hex(digest)
        )),
    }
}

/// The UI journal entry for a confirmed change. Undo and redo go through the
/// helper by the ids stored with it, so these ops only name what changed.
pub(crate) fn new_change(change: &Change, sent: &Sent) -> NewChange {
    NewChange::reversible(
        change.description(!matches!(sent.before, EnvSnap::Absent)),
        vec![ChangeOp {
            area: op_win::environment::AREA_ENV.to_string(),
            key: format!("{KEY_PREFIX}{}", change.name().to_ascii_uppercase()),
            scope: Scope::Machine,
            before: snap_value(&sent.before),
            after: snap_value(&sent.after),
        }],
    )
}

/// The ops for a change that may have been made but was not confirmed.
pub(crate) fn unsettled_ops(change: &Change) -> Vec<ChangeOp> {
    crate::helper::setting_ops(
        op_win::environment::AREA_ENV,
        [format!(
            "{KEY_PREFIX}{}",
            change.name().to_ascii_uppercase()
        )],
    )
}

// ---------------------------------------------------------------- the helper's answers

/// Said when the helper cannot use its undo history for variables. It states
/// possible causes, not a fact: the helper sends no reason.
pub(crate) const HISTORY_UNUSABLE: &str = "The administrator helper could not use its undo \
    history for environment variables, so nothing was changed. Its private folder may be \
    readable by other accounts, or its key may be damaged; repairing the installation fixes both.";

/// OxidePanel's own wording for the answers where the generic sentence is
/// not right for a variable: a conflict names the variable, and an unusable
/// history is described as a possibility. `None`: use the generic sentence.
pub(crate) fn failure_text(f: &Failure, name: &str) -> Option<String> {
    match f {
        Failure::Refused(HelperError::Conflict { .. }) => Some(format!(
            "{name} was changed by something else since this page read it, so nothing was \
             changed. The page now shows what is set."
        )),
        Failure::Refused(HelperError::JournalUnavailable {
            record: WriteRecord::NotRecorded | WriteRecord::Aborted { .. },
        }) => Some(HISTORY_UNUSABLE.to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------- telling running programs

/// Tells running programs the environment changed. The real one broadcasts
/// `WM_SETTINGCHANGE "Environment"` (it may wait seconds for a hung window).
pub(crate) trait SettingsBroadcast: Send + Sync {
    fn environment_changed(&self) -> Result<(), String>;
}

/// The real broadcast, over op-win. **Never called in tests.**
#[cfg_attr(test, allow(dead_code))]
struct WindowsBroadcast;

impl SettingsBroadcast for WindowsBroadcast {
    fn environment_changed(&self) -> Result<(), String> {
        SystemEnvironment
            .broadcast_change()
            .map_err(|e| e.to_string())
    }
}

#[cfg(not(test))]
pub(crate) fn broadcaster() -> Arc<dyn SettingsBroadcast> {
    Arc::new(WindowsBroadcast)
}

/// Said when the broadcast failed: the change itself was made.
pub(crate) const NOT_TOLD: &str = "Programs started from now on see the change. Programs that \
    are already running, and services until they restart, keep the old value.";

/// Replies this close together share one broadcast (design A.10).
pub(crate) const COALESCE: Duration = Duration::from_millis(500);

/// Where the one broadcast stands. Never two at once: a request that comes
/// while one is running waits for it and then runs once more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Nothing wanted.
    #[default]
    Idle,
    /// Waiting out [`COALESCE`]; requests join it.
    Waiting,
    /// The broadcast is running.
    Running,
    /// Running, and another was asked for meanwhile.
    RunningAgain,
}

impl Phase {
    /// A broadcast is asked for. True: start the task.
    pub(crate) fn request(&mut self) -> bool {
        match self {
            Phase::Idle => {
                *self = Phase::Waiting;
                true
            }
            Phase::Running => {
                *self = Phase::RunningAgain;
                false
            }
            Phase::Waiting | Phase::RunningAgain => false,
        }
    }

    /// The wait is over: the broadcast starts.
    pub(crate) fn start(&mut self) {
        *self = Phase::Running;
    }

    /// The broadcast ended. True: one more round (wait, then run once).
    pub(crate) fn finish(&mut self) -> bool {
        if *self == Phase::RunningAgain {
            *self = Phase::Waiting;
            true
        } else {
            *self = Phase::Idle;
            false
        }
    }
}

#[derive(Default)]
struct Pending(Phase);

impl gpui::Global for Pending {}

/// Broadcasts once, shortly: calls within [`COALESCE`] share it, and a call
/// while a broadcast runs waits for it and then runs once. The wait and the
/// broadcast run off the UI thread. A failure does not fail the change; a
/// toast says what still holds.
pub(crate) fn schedule_broadcast(cx: &mut App) {
    if !cx.default_global::<Pending>().0.request() {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(COALESCE).await;
            cx.update(|cx| cx.default_global::<Pending>().0.start());
            let b = broadcaster();
            let result = cx
                .background_executor()
                .spawn(async move { b.environment_changed() })
                .await;
            let again = cx.update(|cx| {
                if let Err(e) = result {
                    log::warn!("environment broadcast failed: {e}");
                    toast(Toast::new(NOT_TOLD), cx);
                }
                cx.default_global::<Pending>().0.finish()
            });
            if !again {
                break;
            }
        }
    })
    .detach();
}

/// The fake broadcaster tests install: counts, can fail, calls nothing real.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeBroadcast {
    calls: std::sync::atomic::AtomicU32,
    fail: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl FakeBroadcast {
    pub(crate) fn calls(&self) -> u32 {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn set_fail(&self, fail: bool) {
        self.fail.store(fail, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
impl SettingsBroadcast for FakeBroadcast {
    fn environment_changed(&self) -> Result<(), String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            Err("injected failure".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
thread_local! {
    static FAKE: Arc<FakeBroadcast> = Arc::new(FakeBroadcast::default());
}

/// The fake behind [`broadcaster`] on this test thread.
#[cfg(test)]
pub(crate) fn fake_broadcast() -> Arc<FakeBroadcast> {
    FAKE.with(Arc::clone)
}

#[cfg(test)]
pub(crate) fn broadcaster() -> Arc<dyn SettingsBroadcast> {
    fake_broadcast()
}
