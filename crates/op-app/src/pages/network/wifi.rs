//! Wi-Fi: the networks this PC remembers. Connect to one, or forget it.
//! Forgetting is the one thing here that cannot be undone, so it asks first.

use super::{Load, Outcome, admin_banner, failed_card, glyph, load, message_card, write};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::shell::{close_dialog, show_dialog};
use crate::state::{GlobalState, toast};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::controls::{Button, Card, Dialog, SettingRow, Toast, section_header};
use op_win::network::WifiProfile;

pub(super) const ID: PageId = PageId::new("network.wifi");
const CAT: Category = Category::Network;

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Wi-Fi networks",
    description: "Saved Wi-Fi networks: connect or forget",
    category: CAT,
    icon: glyph::WIFI,
    entries: ENTRIES,
    build,
};

const ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "network.wifi.saved",
        "Saved Wi-Fi networks",
        "See, connect to or forget the Wi-Fi networks this PC remembers",
        &[
            "wifi",
            "wireless",
            "known networks",
            "manage known networks",
            "wlan",
            "wi-fi profiles",
            "ssid",
            "wifi password",
        ],
        CAT,
        SettingTarget::anchor(ID, "saved"),
    )
    .replacing(&["ms.network-wifisettings"]),
    SettingEntry::new(
        "network.wifi.forget",
        "Forget a Wi-Fi network",
        "Remove a saved network and its password from this PC",
        &[
            "delete wifi profile",
            "remove network",
            "forget wifi",
            "delete wireless network",
        ],
        CAT,
        SettingTarget::anchor(ID, "saved"),
    ),
];

/// Section index of each anchor (0 is the header).
const ANCHORS: &[(&str, usize)] = &[("saved", 1)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| WifiPage::new(anchor, window, cx)).into()
}

pub struct WifiPage {
    scroll: ScrollHandle,
    /// Section to scroll to once loaded (a search result's anchor).
    pending_anchor: Option<usize>,
    seen_undo: u64,
    data: Load<Vec<WifiProfile>>,
    notice: Option<String>,
    _subs: Vec<Subscription>,
}

impl WifiPage {
    fn new(anchor: Option<&'static str>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let seen_undo = state.read(cx).undo_count;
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
        let mut page = WifiPage {
            scroll,
            pending_anchor,
            seen_undo,
            data: Load::Loading,
            notice: None,
            _subs: subs,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        load(
            cx,
            |svc| svc.wifi_profiles(),
            |this: &mut Self, r, cx| {
                this.data = match r {
                    Ok(p) => Load::Ready(p),
                    Err(e) => Load::Failed(e.to_string()),
                };
                if let Some(i) = this.pending_anchor.take() {
                    this.scroll.scroll_to_top_of_item(i);
                }
                cx.notify();
            },
        );
    }

    fn connect(&mut self, name: String, cx: &mut Context<Self>) {
        let shown = name.clone();
        write(
            cx,
            None,
            move |svc| svc.wifi_connect(&name).map(|()| None),
            move |this: &mut Self, o: Outcome, cx| {
                match &o {
                    Outcome::Unchanged => {
                        toast(Toast::new(format!("Connecting to {shown}")), cx);
                        this.notice = None;
                    }
                    Outcome::NeedsAdmin(m) => this.notice = Some(m.clone()),
                    _ => {}
                }
                this.reload(cx);
            },
        );
    }

    /// Forgets a network. Called only after the user confirmed.
    pub(super) fn forget(&mut self, name: String, cx: &mut Context<Self>) {
        write(
            cx,
            None,
            move |svc| svc.wifi_delete(&name).map(Some),
            move |this: &mut Self, o: Outcome, cx| {
                match &o {
                    // The journal's own toast says what was forgotten.
                    Outcome::Applied => this.notice = None,
                    Outcome::NeedsAdmin(m) => this.notice = Some(m.clone()),
                    _ => {}
                }
                this.reload(cx);
            },
        );
    }
}

/// Opens the confirmation; forgetting is irreversible.
fn ask_forget(
    name: String,
    secured: bool,
    weak: gpui::WeakEntity<WifiPage>,
    window: &mut Window,
    cx: &mut App,
) {
    let message = if secured {
        format!(
            "\"{name}\" and its saved password will be removed from this PC. You will need \
             the password to join it again."
        )
    } else {
        format!("\"{name}\" will be removed from this PC.")
    };
    show_dialog(
        move |focus, _, _| {
            let weak = weak.clone();
            let n = name.clone();
            Dialog::confirm(
                focus,
                format!("Forget {name}?"),
                message.clone(),
                "Forget network",
                move |_, window, cx| {
                    close_dialog(window, cx);
                    let n = n.clone();
                    weak.update(cx, |p, cx| p.forget(n, cx)).ok();
                },
                |_, window, cx| close_dialog(window, cx),
            )
        },
        window,
        cx,
    );
}

fn describe(p: &WifiProfile) -> String {
    let mut parts: Vec<&str> = Vec::new();
    parts.push(if p.connected { "Connected" } else { "Saved" });
    parts.push(if p.secured { "Password" } else { "Open" });
    parts.push(if p.group_policy {
        "Set by your organisation"
    } else if p.per_user {
        "Only you"
    } else {
        "All users"
    });
    parts.join(" \u{b7} ")
}

impl Render for WifiPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let mut header = scaffold::header(
            "Wi-Fi networks",
            Some("Networks this PC remembers. Joining a new one stays in Windows Settings."),
            cx,
        );
        if let Some(n) = &self.notice {
            header = header.pb_0().child(admin_banner(n.clone(), cx));
        }
        let mut sections: Vec<AnyElement> = vec![header.into_any_element()];

        match &self.data {
            Load::Loading => sections.push(message_card(
                glyph::WIFI,
                "Reading saved networks",
                None,
                cx,
            )),
            Load::Failed(e) => {
                let w = weak.clone();
                sections.push(failed_card(
                    "saved Wi-Fi networks",
                    e,
                    move |_, _, cx| {
                        w.update(cx, |p, cx| p.reload(cx)).ok();
                    },
                    cx,
                ));
            }
            Load::Ready(list) if list.is_empty() => sections.push(message_card(
                glyph::WIFI,
                "No saved Wi-Fi networks",
                Some("This PC has no Wi-Fi networks saved, or no Wi-Fi adapter.".into()),
                cx,
            )),
            Load::Ready(list) => {
                let mut card = Card::new();
                for (i, p) in list.iter().enumerate() {
                    let name = p.name.clone();
                    let w = weak.clone();
                    let connect =
                        Button::new(SharedString::from(format!("wifi-connect-{i}")), "Connect")
                            .disabled(p.connected)
                            .on_click({
                                let name = name.clone();
                                move |_, _, cx| {
                                    let n = name.clone();
                                    w.update(cx, |p, cx| p.connect(n, cx)).ok();
                                }
                            });
                    let w = weak.clone();
                    let forget = Button::icon_only(
                        SharedString::from(format!("wifi-forget-{i}")),
                        glyph::DELETE,
                        format!("Forget {}", p.name),
                    )
                    .danger()
                    .disabled(!p.can_delete)
                    .on_click({
                        let name = name.clone();
                        let secured = p.secured;
                        move |_, window, cx| {
                            ask_forget(name.clone(), secured, w.clone(), window, cx)
                        }
                    });
                    card = card.child(
                        SettingRow::new(SharedString::from(p.name.clone()))
                            .id(SharedString::from(format!("wifi-{i}")))
                            .icon(glyph::WIFI)
                            .description(SharedString::from(describe(p)))
                            .control(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(connect)
                                    .child(forget),
                            ),
                    );
                }
                sections.push(
                    div()
                        .child(section_header("Saved networks", cx))
                        .child(card)
                        .into_any_element(),
                );
            }
        }
        scaffold::body("network-wifi-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::network::testing::{install, journal};
    use crate::test_support::setup;
    use op_win::network::{FakeNetwork, NetError};
    use std::sync::Arc;

    fn open(seed: impl FnOnce(&FakeNetwork)) -> (Arc<FakeNetwork>, gpui::TestAppContext) {
        let fake = install(seed);
        let (cx, _launcher) = setup("net-wifi", None, None);
        (fake, cx)
    }

    #[test]
    fn lists_the_saved_networks() {
        let (_fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| WifiPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            let list = p.data.ready().expect("loaded");
            assert_eq!(list.len(), 3);
            assert!(list.iter().any(|w| w.name == "Corp" && !w.can_delete));
        });
    }

    #[test]
    fn forgetting_removes_it_and_is_recorded_as_irreversible() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| WifiPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.forget("Corner Cafe".into(), cx));
        cx.run_until_parked();
        assert!(!fake.wifi_names().contains(&"Corner Cafe".to_string()));
        let records = journal(cx);
        assert_eq!(records.len(), 1);
        assert!(!records[0].can_undo());
        page.read_with(cx, |p, _| {
            assert_eq!(p.data.ready().expect("reloaded").len(), 2);
        });
    }

    #[test]
    fn a_network_set_by_policy_is_refused_with_a_note() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| WifiPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.forget("Corp".into(), cx));
        cx.run_until_parked();
        assert!(fake.wifi_names().contains(&"Corp".to_string()));
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| assert!(p.notice.is_some()));
    }

    #[test]
    fn connecting_asks_windows_and_changes_nothing_saved() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| WifiPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.connect("Corner Cafe".into(), cx));
        cx.run_until_parked();
        assert_eq!(fake.connected_wifi().as_deref(), Some("Corner Cafe"));
        assert_eq!(fake.wifi_names().len(), 3);
        assert!(journal(cx).is_empty());
    }

    #[test]
    fn no_saved_networks_is_an_empty_state_not_an_error() {
        let (_fake, mut cx) = open(|f| f.set_wifi(Vec::new()));
        let (page, cx) = cx.add_window_view(|w, cx| WifiPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            assert!(p.data.ready().expect("loaded").is_empty());
        });
    }

    #[test]
    fn a_failed_read_shows_an_error() {
        let (fake, mut cx) = open(|_| {});
        fake.fail_next("wifi", NetError::Invalid("no wlan service".into()));
        let (page, cx) = cx.add_window_view(|w, cx| WifiPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(matches!(p.data, Load::Failed(_))));
    }
}
