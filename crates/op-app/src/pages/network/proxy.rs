//! Proxy: automatic detection, a setup script, or a manual proxy server for
//! the current user. This is a per-user setting, so it is written by this
//! process itself and needs no administrator.

use super::{Load, Outcome, admin_banner, failed_card, glyph, load, message_card, write};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::GlobalState;
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle,
    Subscription, Window, div, prelude::*,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, SettingRow, TextInput, Toggle, section_header};
use op_win::network::{ProxyAddress, ProxyState, join_bypass, split_bypass};

pub(super) const ID: PageId = PageId::new("network.proxy");
const CAT: Category = Category::Network;

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Proxy",
    description: "Automatic detection, a setup script or a proxy server for this user",
    category: CAT,
    icon: op_ui::icons::SWITCH,
    entries: ENTRIES,
    build,
};

const ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "network.proxy.manual",
        "Manual proxy server",
        "Send web traffic through a proxy server you choose",
        &[
            "proxy server",
            "http proxy",
            "https proxy",
            "proxy address",
            "proxy port",
            "bypass proxy",
            "exceptions",
            "wininet",
        ],
        CAT,
        SettingTarget::anchor(ID, "manual"),
    )
    .replacing(&["ms.network-proxy", "cpl.inetcpl.connections"]),
    SettingEntry::new(
        "network.proxy.auto",
        "Automatically detect proxy settings",
        "Find a proxy with WPAD discovery",
        &["wpad", "auto detect proxy", "proxy discovery"],
        CAT,
        SettingTarget::anchor(ID, "auto"),
    ),
    SettingEntry::new(
        "network.proxy.script",
        "Proxy setup script",
        "Use a PAC script to choose the proxy",
        &["pac", "pac file", "proxy script", "autoconfig", "proxy.pac"],
        CAT,
        SettingTarget::anchor(ID, "script"),
    ),
];

/// Section index of each anchor (0 is the header).
const ANCHORS: &[(&str, usize)] = &[("auto", 1), ("script", 2), ("manual", 3)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| ProxyPage::new(anchor, window, cx)).into()
}

pub struct ProxyPage {
    scroll: ScrollHandle,
    /// Section to scroll to once loaded (a search result's anchor).
    pending_anchor: Option<usize>,
    seen_undo: u64,
    /// What Windows has now.
    data: Load<ProxyState>,
    /// The toggles as the user has them; the text lives in the inputs.
    draft: ProxyState,
    bypass_local: bool,
    notice: Option<String>,
    error: Option<String>,
    pac_url: Entity<TextInput>,
    server: Entity<TextInput>,
    bypass: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl ProxyPage {
    fn new(anchor: Option<&'static str>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let seen_undo = state.read(cx).undo_count;
        let pac_url = cx.new(|cx| {
            TextInput::new(cx)
                .label("Script address")
                .placeholder("http://wpad.example.com/proxy.pac")
                .max_len(2048)
        });
        let server = cx.new(|cx| {
            TextInput::new(cx)
                .label("Proxy address")
                .placeholder("proxy.example.com:8080")
                .max_len(2048)
        });
        let bypass = cx.new(|cx| {
            TextInput::new(cx)
                .label("Do not use the proxy for")
                .placeholder("*.example.com;192.168.*")
                .max_len(2048)
        });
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
        let mut page = ProxyPage {
            scroll,
            pending_anchor,
            seen_undo,
            data: Load::Loading,
            draft: ProxyState::default(),
            bypass_local: false,
            notice: None,
            error: None,
            pac_url,
            server,
            bypass,
            _subs: subs,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        load(
            cx,
            |svc| svc.proxy(),
            |this: &mut Self, r, cx| {
                match r {
                    Ok(p) => {
                        this.fill(&p, cx);
                        this.data = Load::Ready(p);
                    }
                    Err(e) => this.data = Load::Failed(e.to_string()),
                }
                if let Some(i) = this.pending_anchor.take() {
                    this.scroll.scroll_to_top_of_item(i);
                }
                cx.notify();
            },
        );
    }

    /// Puts a state into the toggles and inputs.
    fn fill(&mut self, p: &ProxyState, cx: &mut Context<Self>) {
        let (entries, local) = split_bypass(&p.bypass);
        let bypass = entries.join(";");
        let (url, server) = (p.pac_url.clone(), p.server.clone());
        self.draft = p.clone();
        self.bypass_local = local;
        self.pac_url.update(cx, |t, cx| t.set_text(url, cx));
        self.server.update(cx, |t, cx| t.set_text(server, cx));
        self.bypass.update(cx, |t, cx| t.set_text(bypass, cx));
    }

    /// The draft toggles with the text from the inputs.
    fn collect(&self, cx: &App) -> ProxyState {
        let server_text = self.server.read(cx).text().trim().to_string();
        let server = if server_text.is_empty() {
            server_text
        } else {
            ProxyAddress::parse(&server_text).to_server_string()
        };
        let (entries, _) = split_bypass(self.bypass.read(cx).text());
        ProxyState {
            pac_url: self.pac_url.read(cx).text().trim().to_string(),
            server,
            bypass: join_bypass(&entries, self.bypass_local),
            ..self.draft.clone()
        }
    }

    /// Applies the draft. Checks the inputs first so a mistake is shown next
    /// to the field and nothing is written.
    fn apply(&mut self, cx: &mut Context<Self>) {
        let new = self.collect(cx);
        if let Err(e) = new.validate() {
            self.error = Some(e.to_string());
            // Put the toggles back to what Windows has.
            if let Some(p) = self.data.ready() {
                self.draft = p.clone();
            }
            cx.notify();
            return;
        }
        self.error = None;
        write(
            cx,
            None,
            move |svc| svc.set_proxy(&new),
            |this: &mut Self, o: Outcome, cx| {
                this.notice = match o {
                    Outcome::NeedsAdmin(m) => Some(m),
                    _ => None,
                };
                this.reload(cx);
            },
        );
    }

    fn set_draft(&mut self, edit: impl FnOnce(&mut ProxyState), cx: &mut Context<Self>) {
        edit(&mut self.draft);
        self.apply(cx);
    }
}

impl Render for ProxyPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let t = cx.theme().clone();
        let mut header = scaffold::header(
            "Proxy",
            Some("Where this user's web traffic goes. A change applies at once."),
            cx,
        );
        if let Some(n) = &self.notice {
            header = header.pb_0().child(admin_banner(n.clone(), cx));
        } else if self.data.ready().is_some_and(|p| p.policy_locked) {
            header = header.pb_0().child(admin_banner(
                "Your organisation sets a proxy for this PC. Changes here are saved but Windows \
                 ignores them.",
                cx,
            ));
        }
        if let Some(e) = &self.error {
            header = header
                .pb_0()
                .child(div().text_color(t.colors.danger).child(e.clone()));
        }
        let mut sections: Vec<AnyElement> = vec![header.into_any_element()];

        match &self.data {
            Load::Loading => sections.push(message_card(
                glyph::BROADCAST,
                "Reading proxy settings",
                None,
                cx,
            )),
            Load::Failed(e) => {
                let w = weak.clone();
                sections.push(failed_card(
                    "proxy settings",
                    e,
                    move |_, _, cx| {
                        w.update(cx, |p, cx| p.reload(cx)).ok();
                    },
                    cx,
                ));
            }
            Load::Ready(_) => {
                let draft = &self.draft;
                // The fields take the card's width; Save starts where
                // they start.
                let field = |label: &'static str, input: &Entity<TextInput>| {
                    scaffold::form_row(label, input.clone(), cx)
                };
                let save = |id: &'static str, weak: &gpui::WeakEntity<Self>| {
                    let w = weak.clone();
                    scaffold::form_tail(
                        Button::new(id, "Save").primary().on_click(move |_, _, cx| {
                            w.update(cx, |p, cx| p.apply(cx)).ok();
                        }),
                        cx,
                    )
                };

                // --- automatic detection -------------------------------
                let w = weak.clone();
                sections.push(
                    div()
                        .child(section_header("Automatic", cx))
                        .child(
                            Card::new().child(
                                SettingRow::new("Automatically detect settings")
                                    .id("proxy-auto")
                                    .description("Find a proxy on the network (WPAD).")
                                    .control(
                                        Toggle::new(
                                            "proxy-auto-toggle",
                                            draft.auto_detect,
                                            "Automatically detect proxy settings",
                                        )
                                        .without_state_text()
                                        .on_change(
                                            move |on, _, cx| {
                                                w.update(cx, |p, cx| {
                                                    p.set_draft(|s| s.auto_detect = on, cx)
                                                })
                                                .ok();
                                            },
                                        ),
                                    ),
                            ),
                        )
                        .into_any_element(),
                );

                // --- setup script --------------------------------------
                let w = weak.clone();
                let mut script = Card::new().child(
                    SettingRow::new("Use a setup script")
                        .id("proxy-script")
                        .description("A PAC script tells Windows which proxy to use.")
                        .control(
                            Toggle::new("proxy-script-toggle", draft.use_pac, "Use a setup script")
                                .without_state_text()
                                .on_change(move |on, _, cx| {
                                    w.update(cx, |p, cx| p.set_draft(|s| s.use_pac = on, cx))
                                        .ok();
                                }),
                        ),
                );
                script = script.child(
                    div()
                        .flex()
                        .flex_col()
                        .px(t.spacing.l)
                        .pt(t.spacing.xs)
                        .pb(t.spacing.l)
                        .child(field("Script address", &self.pac_url))
                        .child(save("proxy-script-save", &weak).pt(t.spacing.xs)),
                );
                sections.push(
                    div()
                        .child(section_header("Setup script", cx))
                        .child(script)
                        .into_any_element(),
                );

                // --- manual proxy --------------------------------------
                let w = weak.clone();
                let w2 = weak.clone();
                let mut manual = Card::new().child(
                    SettingRow::new("Use a proxy server")
                        .id("proxy-manual")
                        .description("Send traffic through one proxy for all protocols.")
                        .control(
                            Toggle::new(
                                "proxy-manual-toggle",
                                draft.use_manual,
                                "Use a proxy server",
                            )
                            .without_state_text()
                            .on_change(move |on, _, cx| {
                                w.update(cx, |p, cx| p.set_draft(|s| s.use_manual = on, cx))
                                    .ok();
                            }),
                        ),
                );
                // The fields, then the switch as a row like any other,
                // then Save: the order they had.
                manual = manual
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .px(t.spacing.l)
                            .py(t.spacing.xs)
                            .child(field("Proxy address", &self.server))
                            .child(field("Exceptions", &self.bypass)),
                    )
                    .child(
                        SettingRow::new("Do not use the proxy for local (intranet) addresses")
                            .id("proxy-local")
                            .control(
                                Toggle::new(
                                    "proxy-local-toggle",
                                    self.bypass_local,
                                    "Bypass the proxy for local addresses",
                                )
                                .without_state_text()
                                .on_change(move |on, _, cx| {
                                    w2.update(cx, |p, cx| {
                                        p.bypass_local = on;
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .px(t.spacing.l)
                            .py(t.spacing.m)
                            .child(save("proxy-manual-save", &weak)),
                    );
                sections.push(
                    div()
                        .child(section_header("Manual proxy", cx))
                        .child(manual)
                        .into_any_element(),
                );
            }
        }
        scaffold::body("network-proxy-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::network::testing::{install, journal, undo_last};
    use crate::test_support::setup;
    use op_win::network::{FakeNetwork, NetError};
    use std::sync::Arc;

    fn open(seed: impl FnOnce(&FakeNetwork)) -> (Arc<FakeNetwork>, gpui::TestAppContext) {
        let fake = install(seed);
        let (cx, _launcher) = setup("net-proxy", None, None);
        (fake, cx)
    }

    #[test]
    fn loads_what_windows_has() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| ProxyPage::new(None, w, cx));
        cx.run_until_parked();
        let now = fake.proxy_now();
        page.read_with(cx, |p, _| {
            assert!(p.data.ready().is_some());
            assert_eq!(p.draft.auto_detect, now.auto_detect);
            assert!(!p.draft.use_manual);
        });
    }

    #[test]
    fn a_toggle_applies_at_once_and_undo_puts_it_back() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| ProxyPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.proxy_now();
        let flipped = !before.auto_detect;
        page.update(cx, |p, cx| p.set_draft(|s| s.auto_detect = flipped, cx));
        cx.run_until_parked();
        assert_eq!(fake.proxy_now().auto_detect, flipped);
        assert_eq!(journal(cx).len(), 1);

        undo_last(cx);
        assert!(fake.proxy_now().same_settings(&before));
        page.read_with(cx, |p, _| {
            assert_eq!(p.draft.auto_detect, before.auto_detect)
        });
    }

    #[test]
    fn a_manual_proxy_needs_a_valid_address() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| ProxyPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.proxy_now();

        // On, but no address typed: nothing is written, the toggle springs back.
        page.update(cx, |p, cx| p.set_draft(|s| s.use_manual = true, cx));
        cx.run_until_parked();
        assert!(fake.proxy_now().same_settings(&before));
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| {
            assert!(p.error.is_some());
            assert!(!p.draft.use_manual);
        });

        // With an address (and a scheme that is dropped) it is written.
        page.update(cx, |p, cx| {
            p.server
                .update(cx, |t, cx| t.set_text("http://proxy.test:3128", cx));
            p.bypass.update(cx, |t, cx| t.set_text("*.corp.test", cx));
            p.bypass_local = true;
            p.set_draft(|s| s.use_manual = true, cx);
        });
        cx.run_until_parked();
        let now = fake.proxy_now();
        assert!(now.use_manual);
        assert_eq!(now.server, "proxy.test:3128");
        assert_eq!(now.bypass, "*.corp.test;<local>");
        page.read_with(cx, |p, _| assert!(p.error.is_none()));

        undo_last(cx);
        assert!(fake.proxy_now().same_settings(&before));
    }

    #[test]
    fn a_setup_script_must_be_an_http_address() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| ProxyPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| {
            p.pac_url
                .update(cx, |t, cx| t.set_text("ftp://x/proxy.pac", cx));
            p.set_draft(|s| s.use_pac = true, cx);
        });
        cx.run_until_parked();
        assert!(!fake.proxy_now().use_pac);
        page.read_with(cx, |p, _| assert!(p.error.is_some()));

        page.update(cx, |p, cx| {
            p.pac_url
                .update(cx, |t, cx| t.set_text("https://wpad.test/proxy.pac", cx));
            p.set_draft(|s| s.use_pac = true, cx);
        });
        cx.run_until_parked();
        let now = fake.proxy_now();
        assert!(now.use_pac);
        assert_eq!(now.pac_url, "https://wpad.test/proxy.pac");
    }

    #[test]
    fn a_denied_write_is_shown_as_a_note_not_applied() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| ProxyPage::new(None, w, cx));
        cx.run_until_parked();
        fake.fail_next("set_proxy", NetError::AccessDenied("policy".into()));
        let before = fake.proxy_now();
        page.update(cx, |p, cx| {
            p.set_draft(|s| s.auto_detect = !before.auto_detect, cx)
        });
        cx.run_until_parked();
        assert!(fake.proxy_now().same_settings(&before));
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| assert!(p.notice.is_some()));
    }

    #[test]
    fn a_failed_read_shows_an_error() {
        let (fake, mut cx) = open(|_| {});
        fake.fail_next("proxy", NetError::Invalid("boom".into()));
        let (page, cx) = cx.add_window_view(|w, cx| ProxyPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(matches!(p.data, Load::Failed(_))));
    }
}
