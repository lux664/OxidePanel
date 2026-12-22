//! Printers: the installed printers with their status and queue length, and
//! the default printer.
//!
//! The list is read in the background and never starts the Print Spooler
//! (the backend checks the service first). Making a printer the default also
//! turns off "let Windows manage my default printer", otherwise Windows moves
//! the default to the last printer used; undo puts back both. Adding and
//! removing printers is left to Windows: the page links there.

use super::{CAT, Load, PRINTERS_AREA, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change, toast};
use gpui::{
    AnyView, App, Context, IntoElement, Render, ScrollHandle, SharedString, Subscription, Window,
    div, prelude::*,
};
use op_core::{
    ApplyError, ChangeApplier, ChangeOp, NewChange, PageId, Scope, SettingEntry, SettingTarget,
    Value,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, LinkRow, SettingRow, Toast, section_header};
use op_ui::icons;
use op_win::devices::{
    PrinterRead, PrinterStatus, PrinterWrite, PrintersState, Spooler, decode_default,
    encode_default,
};
use std::sync::Arc;

const ID: PageId = PageId::new("devices.printers");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Printers",
    description: "Your printers, their status, and the default printer",
    category: CAT,
    icon: icons::PRINT,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "devices.printers.list",
        "Printers and print queues",
        "See your printers, their status and waiting jobs",
        &[
            "printer",
            "print queue",
            "printer offline",
            "scanner",
            "devices and printers",
            "pdf printer",
        ],
        CAT,
        SettingTarget::anchor(ID, "printers"),
    )
    .replacing(&["cp.Microsoft.DevicesAndPrinters"]),
    SettingEntry::new(
        "devices.printers.default",
        "Default printer",
        "Choose the printer that documents go to first",
        &[
            "default printer",
            "let windows manage my default printer",
            "set as default",
            "preferred printer",
        ],
        CAT,
        SettingTarget::anchor(ID, "printers"),
    ),
];

// (The Windows link is the last row of the printers card.)
const ANCHORS: &[(&str, usize)] = &[("printers", 1), ("links", 1)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| PrintersPage::new(anchor, window, cx)).into()
}

// --- The undo applier ------------------------------------------------------

/// Undoes a default-printer change if the default is still as it was left.
pub(super) struct PrintersApplier {
    pub read: Arc<dyn PrinterRead>,
    pub write: Arc<dyn PrinterWrite>,
}

fn state_of(v: &Value) -> Option<(Option<String>, bool)> {
    match v {
        Value::Text(s) => decode_default(s),
        _ => None,
    }
}

impl ChangeApplier for PrintersApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        if op.key != "default" {
            return Err(ApplyError::Invalid(format!("printer key {:?}", op.key)));
        }
        let expected =
            state_of(&op.before).ok_or_else(|| ApplyError::Invalid("saved printer".into()))?;
        let (default, managed) =
            state_of(&op.after).ok_or_else(|| ApplyError::Invalid("saved printer".into()))?;
        let now = self
            .read
            .state()
            .map_err(|e| ApplyError::Failed(e.to_string()))?;
        if (now.default.clone(), now.windows_managed) != expected {
            return Err(ApplyError::Conflict(
                "the default printer was changed since".into(),
            ));
        }
        if let Some(n) = &default
            && !now.printers.iter().any(|p| &p.name == n)
        {
            return Err(ApplyError::Conflict(format!("{n} is no longer installed")));
        }
        self.write
            .restore(default.as_deref(), managed)
            .map_err(|e| ApplyError::Failed(e.to_string()))
    }
}

// --- The page --------------------------------------------------------------

pub struct PrintersPage {
    scroll: ScrollHandle,
    read: Arc<dyn PrinterRead>,
    write: Arc<dyn PrinterWrite>,
    state: Option<PrintersState>,
    load: Load,
    generation: u64,
    undo_seen: u64,
    _subs: Vec<Subscription>,
}

fn describe(p: &op_win::devices::Printer, is_default: bool) -> String {
    let mut parts = Vec::new();
    if is_default {
        parts.push("Default printer".to_string());
    }
    parts.push(p.status.label().to_string());
    match p.jobs {
        0 => {}
        1 => parts.push("1 job waiting".into()),
        n => parts.push(format!("{n} jobs waiting")),
    }
    if p.network {
        parts.push("Network printer".into());
    }
    parts.join(" · ")
}

impl PrintersPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = cx.global::<GlobalState>().0.clone();
        let undo_seen = app.read(cx).undo_count;
        let subs = vec![cx.observe(&app, |this: &mut Self, app, cx| {
            let n = app.read(cx).undo_count;
            if n != this.undo_seen {
                this.undo_seen = n;
                this.load(cx);
            }
        })];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let b = current_backend();
        let mut page = PrintersPage {
            scroll,
            read: b.printer_read,
            write: b.printer_write,
            state: None,
            load: Load::Loading,
            generation: 0,
            undo_seen,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.read.clone();
        let task = cx.background_executor().spawn(async move { read.state() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(s) => {
                        p.state = Some(s);
                        p.load = Load::Ready;
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn make_default(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(state) = &self.state else { return };
        let before = encode_default(state.default.as_deref(), state.windows_managed);
        let after = encode_default(Some(&name), false);
        let write = self.write.clone();
        let n = name.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_default(&n) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                match result {
                    Ok(()) => record_change(
                        NewChange::reversible(
                            format!("Default printer set to {name}"),
                            vec![ChangeOp {
                                area: PRINTERS_AREA.into(),
                                key: "default".into(),
                                scope: Scope::User,
                                before: Value::Text(before),
                                after: Value::Text(after),
                            }],
                        ),
                        cx,
                    ),
                    Err(e) => toast(
                        Toast::new(format!("Could not set the default printer: {e}")),
                        cx,
                    ),
                }
                p.load(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The printers card, ending in `link` (the Windows page). When there
    /// is nothing to list, the card holds a row that says so.
    fn list(&self, s: &PrintersState, link: LinkRow, cx: &mut Context<Self>) -> gpui::Div {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let mut col = div().flex().flex_col().gap(t.spacing.s);
        if s.spooler == Spooler::NotRunning {
            return col.child(
                Card::new()
                    .child(scaffold::state_row(
                        icons::WARNING,
                        "The Print Spooler service is not running",
                        Some("Printers are not listed until it runs. Starting it is a job for Windows.".into()),
                    ))
                    .footer(link),
            );
        }
        if s.printers.is_empty() {
            return col.child(
                Card::new()
                    .child(scaffold::state_row(
                        icons::PRINT,
                        "No printers are installed",
                        None,
                    ))
                    .footer(link),
            );
        }
        let mut card = Card::new().id("card-printers");
        for p in &s.printers {
            let is_default = s.default.as_deref() == Some(p.name.as_str());
            let attention = !matches!(p.status, PrinterStatus::Ready | PrinterStatus::Printing);
            let name = p.name.clone();
            let this = this.clone();
            card = card.child(
                SettingRow::new(SharedString::from(p.name.clone()))
                    .id(SharedString::from(format!("printer-{}", p.name)))
                    .description(SharedString::from(describe(p, is_default)))
                    .control(
                        div()
                            .flex()
                            .items_center()
                            .gap(t.spacing.m)
                            .when(attention, |el| {
                                el.child(
                                    div()
                                        .text_color(t.colors.warning)
                                        .child(SharedString::from(p.status.label())),
                                )
                            })
                            .when(!is_default, |el| {
                                el.child(
                                    Button::new(
                                        SharedString::from(format!("default-{}", p.name)),
                                        "Make default",
                                    )
                                    .on_click(
                                        move |_, _, cx| {
                                            let name = name.clone();
                                            this.update(cx, |pg, cx| pg.make_default(name, cx))
                                                .ok();
                                        },
                                    ),
                                )
                            }),
                    ),
            );
        }
        // What Windows does with the default is a row of the card, above
        // the link.
        if s.windows_managed {
            // (No glyph: the printers' rows have none, and the titles of
            // one card start at one position.)
            card = card.child(
                SettingRow::new("Windows is set to pick your default printer by last use")
                    .id("printers-windows-managed")
                    .description("Choosing one here turns that off."),
            );
        }
        col = col.child(card.footer(link));
        col
    }
}

impl Render for PrintersPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let header = scaffold::header_with_actions(
            "Printers",
            Some("Choosing a default printer applies at once and can be undone."),
            Button::new("printers-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                }),
            cx,
        )
        .into_any_element();

        let link = LinkRow::new("printers-open", "Add or remove printers in Windows")
            .on_click(|_, _, cx| open_settings("ms-settings:printers", cx));
        let note =
            |row: SettingRow, link: LinkRow| div().child(Card::new().child(row).footer(link));
        let body = match (&self.load, self.state.clone()) {
            (Load::Failed(e), _) => note(
                scaffold::state_row(
                    icons::WARNING,
                    "Printers could not be read",
                    Some(SharedString::from(e.to_string())),
                ),
                link,
            ),
            (_, None) => note(
                scaffold::state_row(icons::PRINT, "Looking for printers…", None),
                link,
            ),
            (_, Some(s)) => self.list(&s, link, cx),
        };
        let printers = div()
            .child(section_header("Printers", cx))
            .child(body)
            .into_any_element();

        scaffold::body("printers-page", &self.scroll, vec![header, printers], cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::devices::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{Entity, TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<PrintersPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| PrintersPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn journal_len(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
                .len()
        })
    }

    #[test]
    fn the_page_lists_printers_with_status_and_default() {
        let (mut cx, _) = setup("printers-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            let s = p.state.as_ref().unwrap();
            assert_eq!(s.printers.len(), 3);
            let office = &s.printers[1];
            assert_eq!(
                describe(office, false),
                "Offline · 2 jobs waiting · Network printer"
            );
            assert_eq!(describe(&s.printers[0], true), "Default printer · Ready");
        });
    }

    #[test]
    fn choosing_a_default_is_journalled_and_undo_restores_both_parts() {
        let (mut cx, _) = setup("printers-default", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.make_default("Print to PDF".into(), cx)));
        cx.run_until_parked();
        let f = fakes();
        let s = f.printers.snapshot();
        assert_eq!(s.default.as_deref(), Some("Print to PDF"));
        assert!(!s.windows_managed);
        assert_eq!(journal_len(cx), 1);

        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        let s = f.printers.snapshot();
        assert_eq!(s.default.as_deref(), Some("Contoso LaserJet 400"));
        assert!(s.windows_managed);
    }

    #[test]
    fn a_failed_write_says_so_and_journals_nothing() {
        let (mut cx, _) = setup("printers-fail-write", None, None);
        let (page, cx) = open(&mut cx);
        fakes().printers.set_fail_writes(true);
        cx.update(|_, cx| page.update(cx, |p, cx| p.make_default("Print to PDF".into(), cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        cx.update(|_, cx| assert_eq!(cx.global::<Services>().toasts.read(cx).len(), 1));
    }

    #[test]
    fn a_read_failure_is_shown_not_hidden() {
        let (mut cx, _) = setup("printers-fail-read", None, None);
        fakes().printers.set_fail_reads(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| assert!(matches!(page.read(cx).load, Load::Failed(_))));
    }

    #[test]
    fn a_stopped_spooler_is_reported_and_nothing_is_listed() {
        let (mut cx2, _) = setup("printers-spooler", None, None);
        fakes().printers.set_spooler(Spooler::NotRunning);
        let (page, cx2) = open(&mut cx2);
        cx2.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.state.as_ref().unwrap().spooler, Spooler::NotRunning);
        });
    }

    #[test]
    fn undo_conflicts_when_the_default_changed_since_or_the_printer_is_gone() {
        let (mut cx, _) = setup("printers-conflict", None, None);
        let _ = &mut cx;
        let f = fakes();
        let mut ap = PrintersApplier {
            read: f.printers.clone(),
            write: f.printers.clone(),
        };
        let op = |b: &str, a: &str| ChangeOp {
            area: PRINTERS_AREA.into(),
            key: "default".into(),
            scope: Scope::User,
            before: Value::Text(b.into()),
            after: Value::Text(a.into()),
        };
        // The journal expects "Print to PDF"; the default is the laser.
        assert!(matches!(
            ap.apply(&op("0:Print to PDF", "1:Contoso LaserJet 400")),
            Err(ApplyError::Conflict(_))
        ));
        // The printer to go back to was uninstalled.
        assert!(matches!(
            ap.apply(&op("1:Contoso LaserJet 400", "0:Removed Printer")),
            Err(ApplyError::Conflict(_))
        ));
        assert!(matches!(
            ap.apply(&op("x", "y")),
            Err(ApplyError::Invalid(_))
        ));
        let wrong_key = ChangeOp {
            key: "wat".into(),
            ..op("1:", "1:")
        };
        assert!(matches!(ap.apply(&wrong_key), Err(ApplyError::Invalid(_))));
        assert!(f.printers.writes().is_empty());
    }

    #[test]
    fn the_page_renders_when_there_are_no_printers() {
        let (mut cx, _) = setup("printers-empty", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                let mut s = p.state.clone().unwrap();
                s.printers.clear();
                s.default = None;
                p.state = Some(s);
                cx.notify();
            })
        });
        cx.run_until_parked();
    }
}
