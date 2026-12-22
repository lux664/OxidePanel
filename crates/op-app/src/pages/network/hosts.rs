//! The hosts file: names this PC resolves by itself. Every change is a new
//! version of the file, kept in the undo journal. Writing it needs the
//! administrator helper; until that exists the page says so.

use super::{
    APPLYING, Load, Note, Outcome, failed_card, glyph, load, message_card, status_banner, write,
};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::GlobalState;
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle,
    SharedString, Subscription, Window, div, prelude::*,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, SettingRow, TextInput, section_header};
use op_win::network::hosts::parse_entry_input;
use op_win::network::{HostsDoc, HostsEntry, NetError};

pub(super) const ID: PageId = PageId::new("network.hosts");
const CAT: Category = Category::Network;

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Hosts file",
    description: "Names this PC resolves by itself, ahead of DNS",
    category: CAT,
    icon: glyph::DOCUMENT,
    entries: ENTRIES,
    build,
};

const ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "network.hosts.entries",
        "Hosts file entries",
        "Map a name to an address on this PC, or remove a mapping",
        &[
            "hosts",
            "etc/hosts",
            "drivers/etc/hosts",
            "block website",
            "localhost",
            "override dns",
            "local dns",
            "hostname",
        ],
        CAT,
        SettingTarget::anchor(ID, "entries"),
    ),
    SettingEntry::new(
        "network.hosts.add",
        "Add a hosts entry",
        "Point a name at an address",
        &[
            "add host",
            "map hostname",
            "redirect domain",
            "new hosts line",
        ],
        CAT,
        SettingTarget::anchor(ID, "add"),
    ),
];

/// Section index of each anchor (0 is the header).
const ANCHORS: &[(&str, usize)] = &[("add", 1), ("entries", 2)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| HostsPage::new(anchor, window, cx)).into()
}

struct Data {
    doc: HostsDoc,
    helper: bool,
}

pub struct HostsPage {
    scroll: ScrollHandle,
    /// Section to scroll to once loaded (a search result's anchor).
    pending_anchor: Option<usize>,
    seen_undo: u64,
    data: Load<Data>,
    /// What the last write left to say.
    note: Option<Note>,
    /// A change is with Windows: the buttons wait for it.
    busy: bool,
    error: Option<String>,
    addr: Entity<TextInput>,
    names: Entity<TextInput>,
    comment: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl HostsPage {
    fn new(anchor: Option<&'static str>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let seen_undo = state.read(cx).undo_count;
        let input = |cx: &mut Context<Self>, label: &'static str, hint: &'static str| {
            cx.new(|cx| {
                TextInput::new(cx)
                    .label(label)
                    .placeholder(hint)
                    .max_len(253)
            })
        };
        let addr = input(cx, "Address", "127.0.0.1");
        let names = input(cx, "Host names", "example.test www.example.test");
        let comment = input(cx, "Note", "optional");
        let subs = vec![cx.observe(&state, |this: &mut Self, state, cx| {
            let n = state.read(cx).undo_count;
            if n != this.seen_undo {
                this.seen_undo = n;
                this.reload(cx);
            }
        })];
        // Applied once the data has arrived: before that the section the
        // anchor names does not exist yet.
        let pending_anchor = scaffold::anchor_index(ANCHORS, anchor);
        let scroll = ScrollHandle::new();
        let mut page = HostsPage {
            scroll,
            pending_anchor,
            seen_undo,
            data: Load::Loading,
            note: None,
            busy: false,
            error: None,
            addr,
            names,
            comment,
            _subs: subs,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        load(
            cx,
            |svc| {
                Ok(Data {
                    doc: svc.hosts()?,
                    helper: svc.helper_available(),
                })
            },
            |this: &mut Self, r, cx| {
                this.data = match r {
                    Ok(d) => Load::Ready(d),
                    Err(e) => Load::Failed(e.to_string()),
                };
                if let Some(i) = this.pending_anchor.take() {
                    this.scroll.scroll_to_top_of_item(i);
                }
                cx.notify();
            },
        );
    }

    fn finished(&mut self, o: Outcome, cx: &mut Context<Self>) {
        self.busy = false;
        self.note = o.note();
        // After an answer that may have changed the file, the list shows
        // what it holds now; what was typed is kept only after a refusal.
        if matches!(o, Outcome::Applied | Outcome::Unsettled(..)) {
            for input in [&self.addr, &self.names, &self.comment] {
                input.update(cx, |t, cx| t.set_text("", cx));
            }
        }
        self.reload(cx);
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let entry = parse_entry_input(
            self.addr.read(cx).text(),
            self.names.read(cx).text(),
            self.comment.read(cx).text(),
        );
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        self.error = None;
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        write(
            cx,
            super::named(
                op_win::network::AREA_HOSTS,
                "Hosts file entry added",
                ["file".to_string()],
                |svc| svc.hosts().ok().map(|d| d.render()),
            ),
            move |svc| {
                // Read again at the moment of writing, so an edit made
                // elsewhere in the meantime is kept.
                let mut doc = svc.hosts()?;
                doc.add_entry(entry)?;
                svc.set_hosts(&doc.render())
            },
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }

    fn remove(&mut self, line: usize, expected: HostsEntry, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        write(
            cx,
            super::named(
                op_win::network::AREA_HOSTS,
                "Hosts file entry removed",
                ["file".to_string()],
                |svc| svc.hosts().ok().map(|d| d.render()),
            ),
            move |svc| {
                let mut doc = svc.hosts()?;
                let removed = doc.remove_line(line)?;
                if removed != expected {
                    return Err(NetError::Conflict(
                        "The hosts file changed since it was read. Reloaded it; try again.".into(),
                    ));
                }
                svc.set_hosts(&doc.render())
            },
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }
}

fn describe(e: &HostsEntry) -> String {
    match &e.comment {
        Some(c) if !c.trim().is_empty() => format!("{} \u{b7} {}", e.addr, c.trim()),
        _ => e.addr.to_string(),
    }
}

impl Render for HostsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let t = cx.theme().clone();
        let mut header = scaffold::header(
            "Hosts file",
            Some("These names resolve here first, before any DNS server is asked."),
            cx,
        );
        if let Some(n) = &self.note {
            header = header.pb_0().child(n.banner());
        } else if let Some(note) = self
            .data
            .ready()
            .and_then(|d| status_banner(crate::helper::admin_status(cx).narrowed(d.helper)))
        {
            header = header.pb_0().child(note);
        }
        let mut sections: Vec<AnyElement> = vec![header.into_any_element()];

        match &self.data {
            Load::Loading => sections.push(message_card(
                glyph::DOCUMENT,
                "Reading the hosts file",
                None,
                cx,
            )),
            Load::Failed(e) => {
                let w = weak.clone();
                sections.push(failed_card(
                    "the hosts file",
                    e,
                    move |_, _, cx| {
                        w.update(cx, |p, cx| p.reload(cx)).ok();
                    },
                    cx,
                ));
            }
            Load::Ready(d) => {
                let admin = crate::helper::admin_status(cx).narrowed(d.helper);
                let off = admin.label_or_default();
                // --- add --------------------------------------------------
                // The fields take the card's width; what is under them
                // (an error, the button) starts where they start.
                let field = |label: &'static str, input: &Entity<TextInput>| {
                    scaffold::form_row(label, input.clone(), cx)
                };
                let w = weak.clone();
                let mut editor = div()
                    .flex()
                    .flex_col()
                    .px(t.spacing.l)
                    .pt(t.spacing.xs)
                    .pb(t.spacing.l)
                    .child(field("Address", &self.addr))
                    .child(field("Host names", &self.names))
                    .child(field("Note", &self.comment));
                if let Some(e) = &self.error {
                    editor = editor.child(
                        scaffold::form_tail(div().text_color(t.colors.danger).child(e.clone()), cx)
                            .pb(t.spacing.s),
                    );
                }
                if self.busy {
                    editor = editor.child(
                        scaffold::form_tail(
                            div().text_color(t.colors.text_muted).child(APPLYING),
                            cx,
                        )
                        .pb(t.spacing.s),
                    );
                }
                let add = Button::new("hosts-add", "Add entry")
                    .icon(glyph::ADD)
                    .primary()
                    .disabled(self.busy || !admin.usable)
                    .on_click(move |_, _, cx| {
                        w.update(cx, |p, cx| p.add(cx)).ok();
                    });
                editor = editor.child(
                    scaffold::form_tail(
                        if admin.usable {
                            div().child(add)
                        } else {
                            super::dns::admin_off(off, add, cx)
                        },
                        cx,
                    )
                    .pt(t.spacing.xs),
                );
                sections.push(
                    div()
                        .child(section_header("Add an entry", cx))
                        .child(Card::new().child(editor))
                        .into_any_element(),
                );

                // --- entries ----------------------------------------------
                let entries: Vec<(usize, &HostsEntry)> = d.doc.entries().collect();
                if entries.is_empty() {
                    sections.push(
                        div()
                            .child(section_header("Entries", cx))
                            .child(message_card(
                                glyph::DOCUMENT,
                                "No entries",
                                Some("The hosts file has no active mappings.".into()),
                                cx,
                            ))
                            .into_any_element(),
                    );
                } else {
                    let mut card = Card::new();
                    for (line, e) in entries {
                        let w = weak.clone();
                        let expected = e.clone();
                        let remove = Button::icon_only(
                            SharedString::from(format!("hosts-remove-{line}")),
                            glyph::DELETE,
                            format!("Remove {}", e.names.join(" ")),
                        )
                        .subtle()
                        .disabled(self.busy || !admin.usable)
                        .on_click(move |_, _, cx| {
                            let ex = expected.clone();
                            w.update(cx, |p, cx| p.remove(line, ex, cx)).ok();
                        });
                        let remove = if admin.usable {
                            div().child(remove)
                        } else {
                            super::dns::admin_off(off, remove, cx)
                        };
                        card = card.child(
                            SettingRow::new(SharedString::from(e.names.join("  ")))
                                .id(SharedString::from(format!("hosts-{line}")))
                                .description(SharedString::from(describe(e)))
                                .control(remove),
                        );
                    }
                    sections.push(
                        div()
                            .child(section_header("Entries", cx))
                            .child(card)
                            .into_any_element(),
                    );
                }
            }
        }
        scaffold::body("network-hosts-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::network::testing::{install, journal, undo_last};
    use crate::test_support::setup;
    use op_win::network::FakeNetwork;
    use std::sync::Arc;

    fn open(seed: impl FnOnce(&FakeNetwork)) -> (Arc<FakeNetwork>, gpui::TestAppContext) {
        let fake = install(seed);
        let (cx, _launcher) = setup("net-hosts", None, None);
        (fake, cx)
    }

    fn fill(page: &Entity<HostsPage>, cx: &mut gpui::VisualTestContext, a: &str, n: &str, c: &str) {
        page.update(cx, |p, cx| {
            p.addr.update(cx, |t, cx| t.set_text(a, cx));
            p.names.update(cx, |t, cx| t.set_text(n, cx));
            p.comment.update(cx, |t, cx| t.set_text(c, cx));
            p.add(cx);
        });
        cx.run_until_parked();
    }

    #[test]
    fn lists_the_active_entries() {
        let (_fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            let d = p.data.ready().expect("loaded");
            assert_eq!(d.doc.entries().count(), 3);
            assert!(d.helper);
        });
    }

    #[test]
    fn adding_keeps_the_rest_of_the_file_and_undo_restores_it() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.hosts_now();
        fill(&page, cx, "10.1.2.3", "lab.test www.lab.test", "test box");
        let after = fake.hosts_now();
        assert!(after.starts_with(&before));
        assert!(after.contains("10.1.2.3"));
        assert!(after.contains("lab.test www.lab.test"));
        assert_eq!(journal(cx).len(), 1);
        page.read_with(cx, |p, _| {
            assert_eq!(p.data.ready().expect("reloaded").doc.entries().count(), 4);
            assert!(p.error.is_none());
        });

        undo_last(cx);
        assert_eq!(fake.hosts_now(), before);
    }

    #[test]
    fn a_bad_entry_is_explained_and_nothing_is_written() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.hosts_now();
        fill(&page, cx, "not-an-ip", "x.test", "");
        assert_eq!(fake.hosts_now(), before);
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| assert!(p.error.is_some()));
    }

    #[test]
    fn removing_one_entry_leaves_comments_alone() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        let (line, entry) = page.read_with(cx, |p, _| {
            let d = p.data.ready().expect("loaded");
            let (l, e) = d
                .doc
                .entries()
                .find(|(_, e)| e.names.iter().any(|n| n == "nas.home"))
                .expect("nas entry");
            (l, e.clone())
        });
        page.update(cx, |p, cx| p.remove(line, entry, cx));
        cx.run_until_parked();
        let text = fake.hosts_now();
        assert!(!text.contains("nas.home"));
        assert!(text.contains("# Copyright (c) Microsoft Corp."));
        assert!(text.contains("localhost"));
        undo_last(cx);
        assert!(fake.hosts_now().contains("nas.home"));
    }

    #[test]
    fn removing_a_line_that_moved_is_refused() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        let (line, entry) = page.read_with(cx, |p, _| {
            let d = p.data.ready().expect("loaded");
            let (l, e) = d.doc.entries().last().expect("an entry");
            (l, e.clone())
        });
        // Someone else edits the file between the page reading it and the click.
        fake.set_hosts_text("1.1.1.1 other.test\r\n127.0.0.1 localhost\r\n10.0.0.1 x.test\r\n");
        let before = fake.hosts_now();
        page.update(cx, |p, cx| p.remove(line, entry, cx));
        cx.run_until_parked();
        assert_eq!(fake.hosts_now(), before);
        assert!(journal(cx).is_empty());
    }

    #[test]
    fn without_the_helper_it_says_so_and_changes_nothing() {
        let (fake, mut cx) = open(|f| f.set_helper_available(false));
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.hosts_now();
        fill(&page, cx, "10.1.2.3", "lab.test", "");
        assert_eq!(fake.hosts_now(), before);
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| {
            assert!(p.note.is_some());
            assert!(!p.data.ready().expect("loaded").helper);
        });
    }

    #[test]
    fn a_failed_read_shows_an_error() {
        let (fake, mut cx) = open(|_| {});
        fake.fail_next("hosts", NetError::Invalid("denied".into()));
        let (page, cx) = cx.add_window_view(|w, cx| HostsPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(matches!(p.data, Load::Failed(_))));
    }
}
