//! Network pages: an overview of the connection, DNS (with DNS over HTTPS),
//! proxy, saved Wi-Fi networks and the hosts file.
//!
//! All five pages talk to one [`NetService`] ([`backend`]). Reads and
//! per-user writes are real; machine-wide writes go to the elevated helper
//! and, until it exists, answer "needs administrator", which the pages show
//! as a clear note rather than an error. See `docs/ADDING_A_PAGE.md`.

mod dns;
mod hosts;
mod overview;
mod proxy;
mod wifi;

use crate::helper::Settle;
use crate::page::{Appliers, PageInfo};
use crate::state::{record_change_ids, toast};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, IntoElement, SharedString, Window,
    prelude::*,
};
use op_core::NewChange;
use op_ui::controls::{Button, Card, SettingRow, Toast};
use op_ui::icons;
use op_win::network::{NetApplier, NetError, NetService, NetworkMachineWrite};
use std::cell::RefCell;

/// This module's pages, in sidebar order.
pub static PAGES: &[PageInfo] = &[
    overview::INFO,
    dns::INFO,
    proxy::INFO,
    wifi::INFO,
    hosts::INFO,
];

/// Journal appliers for the areas this module writes (DNS, proxy, hosts,
/// network category, adapter on/off, IP address). They share the page's
/// backend, so an undo goes through the same service as the change did.
pub fn appliers() -> Appliers {
    let svc = backend();
    op_win::network::AREAS
        .iter()
        .map(|area| {
            (
                *area,
                Box::new(NetApplier::new(area, svc.clone()))
                    as Box<dyn op_core::ChangeApplier + Send>,
            )
        })
        .collect()
}

thread_local! {
    static OVERRIDE: RefCell<Option<NetService>> = const { RefCell::new(None) };
}

/// The service every network page uses. Machine-wide writes (DNS, IPv4,
/// adapters, network category, hosts file, DNS cache) go to the elevated
/// helper session.
///
/// In this crate's tests it defaults to an in-memory fake, so no test can
/// reach the real proxy or Wi-Fi code; a test that needs to inspect the fake
/// installs its own with [`use_test_backend`] before `test_support::setup`.
pub(crate) fn backend() -> NetService {
    if let Some(svc) = OVERRIDE.with(|o| o.borrow().clone()) {
        return svc;
    }
    default_backend()
}

#[cfg(not(test))]
fn default_backend() -> NetService {
    NetService::system().with_machine(std::sync::Arc::new(crate::helper::channels::HelperNet(
        crate::helper::session(),
    )))
}

#[cfg(test)]
fn default_backend() -> NetService {
    NetService::fake(&std::sync::Arc::new(op_win::network::FakeNetwork::sample()))
}

/// Installs `svc` for the current thread (tests run one per thread).
#[cfg(test)]
pub(crate) fn use_test_backend(svc: NetService) {
    OVERRIDE.with(|o| *o.borrow_mut() = Some(svc));
}

// SHIM (op-win): `NetService` keeps its machine channel private, and its
// `set_ipv4` skips a write equal to what it reads. An IPv4 repair is exactly
// such a write: the adapter reads as DHCP while the helper sees it as
// incomplete (a leftover gateway, or no IPv4 configuration at all), and
// applying DHCP again is what repairs it. Until op-win offers
// `NetService::repair_ipv4(adapter, config)`, the overview page sends that
// one request through this channel, the same one `NetService` uses.
thread_local! {
    static MACHINE: RefCell<Option<std::sync::Arc<dyn NetworkMachineWrite>>> =
        const { RefCell::new(None) };
}

/// The machine-write channel the network pages' service uses.
pub(super) fn machine() -> std::sync::Arc<dyn NetworkMachineWrite> {
    if let Some(m) = MACHINE.with(|o| o.borrow().clone()) {
        return m;
    }
    default_machine()
}

#[cfg(not(test))]
fn default_machine() -> std::sync::Arc<dyn NetworkMachineWrite> {
    std::sync::Arc::new(crate::helper::channels::HelperNet(crate::helper::session()))
}

#[cfg(test)]
fn default_machine() -> std::sync::Arc<dyn NetworkMachineWrite> {
    std::sync::Arc::new(op_win::network::FakeNetwork::sample())
}

/// Installs the machine channel for the current thread, together with the
/// service that uses it.
#[cfg(test)]
pub(crate) fn use_test_machine(m: std::sync::Arc<dyn NetworkMachineWrite>) {
    MACHINE.with(|o| *o.borrow_mut() = Some(m));
}

// ---------------------------------------------------------------- loading

/// The state of data a page loads in the background.
pub(super) enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub(super) fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(t) => Some(t),
            _ => None,
        }
    }
}

/// Runs `work` on the background executor, then `done` on the page.
pub(super) fn load<V: 'static, T: Send + 'static>(
    cx: &mut Context<V>,
    work: impl FnOnce(&NetService) -> Result<T, NetError> + Send + 'static,
    done: impl FnOnce(&mut V, Result<T, NetError>, &mut Context<V>) + 'static,
) {
    let svc = backend();
    let task = cx.background_executor().spawn(async move { work(&svc) });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        this.update(cx, |v, cx| done(v, result, cx)).ok();
    })
    .detach();
}

/// What happened to a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Applied and recorded in the journal.
    Applied,
    /// Nothing needed to change.
    Unchanged,
    /// Needs the administrator helper (or Windows denied it). The text says
    /// what to tell the user.
    NeedsAdmin(String),
    /// Failed; already shown as a toast.
    Failed(String),
    /// The helper's answer left the outcome open or deferred (sent but not
    /// confirmed, a failed rollback, a restart needed). Shown as a toast;
    /// History was refreshed. The page re-reads and shows what is true.
    Unsettled(Settle, String),
}

impl Outcome {
    /// The note the page keeps above its controls after this write: the
    /// "needs administrator" text, or what an unsettled answer means.
    pub(super) fn note(&self) -> Option<Note> {
        match self {
            Outcome::NeedsAdmin(m) => Some(Note::warning(m)),
            Outcome::Unsettled(s, m) if s.is_warning() => Some(Note::warning(m)),
            Outcome::Unsettled(_, m) => Some(Note::info(m)),
            _ => None,
        }
    }
}

/// A note above a page's controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Note {
    pub text: String,
    /// A warning (something needs the user); otherwise information.
    pub warn: bool,
}

impl Note {
    pub(super) fn warning(text: &str) -> Note {
        Note {
            text: text.into(),
            warn: true,
        }
    }

    pub(super) fn info(text: &str) -> Note {
        Note {
            text: text.into(),
            warn: false,
        }
    }

    pub(super) fn banner(&self) -> AnyElement {
        if self.warn {
            op_ui::controls::Banner::warning(self.text.clone()).into_any_element()
        } else {
            op_ui::controls::Banner::info(self.text.clone()).into_any_element()
        }
    }
}

/// Shown on a control while its change is with Windows: the helper waits up
/// to a few seconds for a change to show, and up to half a minute for a
/// service.
pub(super) const APPLYING: &str = "Applying\u{2026} Windows can take a few seconds to confirm.";

/// A read-only fingerprint of the setting a write touches.
type Probe = Box<dyn Fn(&NetService) -> Option<String> + Send>;

/// A change named for History, with a read of the setting it touches.
pub(super) struct Named {
    area: &'static str,
    description: String,
    /// The keys op-win gives the same change when it is confirmed.
    keys: Vec<String>,
    probe: Probe,
    undo: crate::helper::Undo,
}

impl Named {
    /// The helper refuses every undo of this change (an IPv4 repair): its
    /// History entry offers none.
    pub(super) fn no_undo(mut self) -> Named {
        self.undo = crate::helper::Undo::Never;
        self
    }
}

/// Names a change for History: an area, a sentence and the settings it
/// touches (`keys`, as op-win keys the same change when it is confirmed, so
/// History marks an older entry for the same setting superseded), with
/// `probe`, a read-only fingerprint of the setting: when the helper is lost
/// with the request (no record says what happened) it is read again, and
/// the change is recorded only if it moved.
pub(super) fn named(
    area: &'static str,
    description: impl Into<String>,
    keys: impl IntoIterator<Item = String>,
    probe: impl Fn(&NetService) -> Option<String> + Send + 'static,
) -> Option<Named> {
    Some(Named {
        area,
        description: description.into(),
        keys: keys.into_iter().collect(),
        probe: Box::new(probe),
        undo: crate::helper::Undo::ByRecord,
    })
}

/// What an adapter's on/off and IPv4 state read as.
pub(super) fn adapter_print(
    id: op_win::network::Guid,
) -> impl Fn(&NetService) -> Option<String> + Send {
    move |svc| {
        let a = svc.adapters().ok()?.into_iter().find(|a| a.id == id)?;
        let v4: Vec<_> = a.ipv4().map(|e| (e.addr, e.origin)).collect();
        Some(format!(
            "{:?} {} {v4:?} {:?} {:?}",
            a.status, a.dhcp4, a.gateways, a.ipv4_leftover_gateways
        ))
    }
}

/// Runs a write on the background executor, records it for undo, and tells
/// the page what happened so it can reload and show a note. `what`
/// ([`named`]) names the change for History when the helper answers that it
/// may have changed: the entry's Undo goes to the helper by the record its
/// reply named (see `record_unsettled`). `None` for writes that never go
/// through the helper or change no setting.
pub(super) fn write<V: 'static>(
    cx: &mut Context<V>,
    what: Option<Named>,
    work: impl FnOnce(&NetService) -> Result<Option<NewChange>, NetError> + Send + 'static,
    after: impl FnOnce(&mut V, Outcome, &mut Context<V>) + 'static,
) {
    let svc = backend();
    let (what, probe) = match what {
        Some(n) => (Some((n.area, n.description, n.keys, n.undo)), Some(n.probe)),
        None => (None, None),
    };
    let task = cx.background_executor().spawn(async move {
        // The helper's journal ids for this write, kept with the UI entry so
        // undo goes back through the helper.
        crate::helper::capture_write_probed(|| probe.as_ref().and_then(|p| p(&svc)), || work(&svc))
    });
    cx.spawn(async move |this, cx| {
        let (result, receipt) = task.await;
        // The journal, the toast and History first, page or no page.
        let journal = move |cx: &mut gpui::App| {
            match result {
                Ok(Some(change)) => {
                    record_change_ids(change, &receipt.ids, cx);
                    Outcome::Applied
                }
                Ok(None) => Outcome::Unchanged,
                Err(e) if e.needs_admin() => Outcome::NeedsAdmin(admin_message(&e)),
                // The change may have landed, or lands later: not a success
                // and not a plain failure.
                Err(_) if receipt.may_have_changed() => {
                    let settle = receipt.settle().unwrap_or(Settle::Unconfirmed);
                    let message = receipt.message_or(String::new);
                    toast(Toast::new(message.clone()), cx);
                    if let Some((area, description, keys, undo)) = &what {
                        crate::helper::record_unsettled(
                            description,
                            crate::helper::setting_ops(area, keys.iter().cloned()),
                            area,
                            *undo,
                            &receipt,
                            cx,
                        );
                    }
                    crate::helper::refresh_history(cx);
                    Outcome::Unsettled(settle, message)
                }
                Err(e) => {
                    // The helper's own sentence when it said no (a declined
                    // prompt, a stale value), else the generic one.
                    let message = receipt.message_or(|| format!("Could not change it: {e}"));
                    toast(Toast::new(message.clone()), cx);
                    if receipt.helper_answered() {
                        crate::helper::refresh_history(cx);
                    }
                    Outcome::Failed(message)
                }
            }
        };
        crate::helper::finish_write(&this, cx, journal, |v, outcome, cx| after(v, outcome, cx));
    })
    .detach();
}

/// The sentence shown when a change needs administrator rights.
pub(super) fn admin_message(e: &NetError) -> String {
    match e {
        NetError::AccessDenied(m) => format!("Windows does not allow this change: {m}."),
        _ => "This change needs administrator rights, and the administrator helper is not \
              running, so nothing was changed."
            .to_string(),
    }
}

// ---------------------------------------------------------------- small views

/// A full-width card with one message row.
pub(super) fn message_card(
    glyph: &'static str,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    _cx: &App,
) -> AnyElement {
    let mut row = SettingRow::new(title).icon(glyph);
    if let Some(d) = detail {
        row = row.description(d);
    }
    Card::new().child(row).into_any_element()
}

/// The "could not load" card with a retry button.
pub(super) fn failed_card(
    what: &str,
    error: &str,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    _cx: &App,
) -> AnyElement {
    Card::new()
        .child(
            SettingRow::new(format!("Could not read {what}"))
                .icon(icons::WARNING)
                .description(SharedString::from(error.to_string()))
                .control(Button::new("retry", "Try again").on_click(retry)),
        )
        .into_any_element()
}

/// The "needs administrator" note shown above controls that need the helper.
pub(super) fn admin_banner(text: impl Into<SharedString>, _cx: &App) -> AnyElement {
    op_ui::controls::Banner::warning(text).into_any_element()
}

/// The page's administrator note, if any: a warning only when the controls
/// below it cannot be used.
pub(super) fn status_banner(status: crate::helper::status::AdminStatus) -> Option<AnyElement> {
    use op_ui::controls::Banner;
    let note = status.note?;
    Some(if status.usable {
        Banner::info(note).into_any_element()
    } else {
        Banner::warning(note).into_any_element()
    })
}

/// Copies text and says so.
pub(super) fn copy_text(text: &str, what: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    toast(Toast::new(format!("Copied {what}")), cx);
}

/// Segoe Fluent glyphs used by these pages.
pub(super) mod glyph {
    pub use op_ui::icons::{
        ADD, BROADCAST, COPY, DELETE, DOCUMENT, ETHERNET, GLOBE, LOCK, NETWORK, WIFI,
    };
}

/// Shared helpers for this module's page tests.
#[cfg(test)]
pub(super) mod testing {
    use super::*;
    use crate::state::Services;
    use gpui::VisualTestContext;
    use op_core::ChangeRecord;
    use op_win::network::FakeNetwork;
    use std::sync::Arc;

    /// A fresh sample fake, installed as this thread's backend. Call it
    /// before `test_support::setup`, which builds the appliers from it.
    pub fn install(seed: impl FnOnce(&FakeNetwork)) -> Arc<FakeNetwork> {
        let fake = Arc::new(FakeNetwork::sample());
        seed(&fake);
        use_test_backend(NetService::fake(&fake));
        use_test_machine(fake.clone());
        fake
    }

    pub fn journal(cx: &mut VisualTestContext) -> Vec<ChangeRecord> {
        cx.update(|_, cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
        })
    }

    /// Undoes the newest record the way the Undo button does, then lets the
    /// page reload.
    pub fn undo_last(cx: &mut VisualTestContext) {
        let id = journal(cx).first().expect("a journal record").id;
        cx.update(|_, cx| crate::state::undo_change(id, cx));
        cx.run_until_parked();
    }
}
