//! Paired devices (Bluetooth): the radio's state and the paired devices, read-only.
//!
//! Pairing, removing and connecting devices and turning the radio on or off
//! stay in Windows: they show system dialogs and could not be verified on the
//! development PC. The page says clearly when there is no Bluetooth radio
//! (Wi-Fi radios are not shown) and links to the Windows page for the rest.

use super::{CAT, Load, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use gpui::{
    AnyView, App, Context, IntoElement, Render, ScrollHandle, SharedString, Window, div, prelude::*,
};
use op_core::{PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, LinkRow, SettingRow, section_header};
use op_ui::icons;
use op_win::devices::{BluetoothRead, BluetoothState, DeviceKind};
use std::sync::Arc;

const ID: PageId = PageId::new("devices.bluetooth");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Paired devices",
    description: "Whether the Bluetooth radio is on and which devices are paired",
    category: CAT,
    icon: icons::BLUETOOTH,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[SettingEntry::new(
    "devices.bluetooth.devices",
    "Paired devices and radio state",
    "See whether the radio is on and which devices are paired",
    &[
        "paired devices",
        "headphones",
        "wireless mouse",
        "bthprops.cpl",
    ],
    CAT,
    SettingTarget::anchor(ID, "devices"),
)
.replacing(&["cpl.bthprops"])];

// (The Windows link is the last row of the last card.)
const ANCHORS: &[(&str, usize)] = &[("devices", 1), ("links", 1)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| BluetoothPage::new(anchor, window, cx)).into()
}

pub struct BluetoothPage {
    scroll: ScrollHandle,
    read: Arc<dyn BluetoothRead>,
    state: BluetoothState,
    load: Load,
    generation: u64,
}

fn kind_label(k: DeviceKind) -> &'static str {
    match k {
        DeviceKind::Classic => "Bluetooth",
        DeviceKind::LowEnergy => "Bluetooth LE",
    }
}

impl BluetoothPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = BluetoothPage {
            scroll,
            read: current_backend().bluetooth_read,
            state: BluetoothState::default(),
            load: Load::Loading,
            generation: 0,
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
                        p.state = s;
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
}

impl Render for BluetoothPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let header = scaffold::header_with_actions(
            "Paired devices",
            Some("Pair devices and turn Bluetooth on or off in Windows."),
            Button::new("bluetooth-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                }),
            cx,
        )
        .into_any_element();

        // The Windows page is the last row of the last card. When there is
        // nothing to list, the card holds a row that says so.
        let mut link = Some(
            LinkRow::new("bluetooth-open", "Pair or remove devices in Windows")
                .on_click(|_, _, cx| open_settings("ms-settings:bluetooth", cx)),
        );
        let with_link = |card: Card, link: &mut Option<LinkRow>| match link.take() {
            Some(l) => card.footer(l),
            None => card,
        };
        let mut body = div().flex().flex_col().gap(t.spacing.s);
        match &self.load {
            Load::Loading => {
                body = body.child(with_link(
                    Card::new().child(scaffold::state_row(
                        icons::BLUETOOTH,
                        "Looking for Bluetooth…",
                        None,
                    )),
                    &mut link,
                ));
            }
            Load::Failed(e) => {
                body = body.child(with_link(
                    Card::new().child(scaffold::state_row(
                        icons::WARNING,
                        "Bluetooth could not be read",
                        Some(SharedString::from(e.to_string())),
                    )),
                    &mut link,
                ));
            }
            Load::Ready if self.state.radios.is_empty() => {
                body = body.child(with_link(
                    Card::new().child(scaffold::state_row(
                        icons::BLUETOOTH,
                        "This PC has no Bluetooth radio",
                        None,
                    )),
                    &mut link,
                ));
            }
            Load::Ready => {
                let mut radios = Card::new().id("card-radios");
                for r in &self.state.radios {
                    radios = radios.child(
                        SettingRow::new(SharedString::from(r.name.clone()))
                            .id(SharedString::from(format!("radio-{}", r.name)))
                            .description("Bluetooth radio")
                            .control(div().child(r.state.label())),
                    );
                }
                if self.state.devices.is_empty() {
                    body = body.child(radios).child(with_link(
                        Card::new().id("card-devices").child(scaffold::state_row(
                            icons::BLUETOOTH,
                            "No devices are paired",
                            None,
                        )),
                        &mut link,
                    ));
                } else {
                    body = body.child(radios);
                    let mut devices = Card::new().id("card-devices");
                    for d in &self.state.devices {
                        devices = devices.child(
                            SettingRow::new(SharedString::from(d.name.clone()))
                                .id(SharedString::from(format!("btdev-{}", d.name)))
                                .description(kind_label(d.kind))
                                .control(div().child(if d.connected {
                                    "Connected"
                                } else {
                                    "Paired"
                                })),
                        );
                    }
                    body = body.child(with_link(devices, &mut link));
                }
            }
        }
        let section = div()
            .child(section_header("Bluetooth", cx))
            .child(body)
            .into_any_element();
        scaffold::body("bluetooth-page", &self.scroll, vec![header, section], cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::devices::fakes;
    use crate::test_support::setup;
    use gpui::{Entity, TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<BluetoothPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| BluetoothPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    #[test]
    fn the_page_lists_the_radio_and_paired_devices() {
        let (mut cx, _) = setup("bt-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert_eq!(p.state.radios.len(), 1);
            assert_eq!(p.state.devices.len(), 2);
        });
    }

    #[test]
    fn no_radio_is_a_state_not_an_error() {
        let (mut cx, _) = setup("bt-none", None, None);
        fakes().bluetooth.set_state(BluetoothState::default());
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert!(p.state.radios.is_empty());
        });
    }

    #[test]
    fn a_read_failure_is_shown() {
        let (mut cx, _) = setup("bt-fail", None, None);
        fakes().bluetooth.set_fail_reads(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| assert!(matches!(page.read(cx).load, Load::Failed(_))));
        // It recovers when the read works again, on Refresh.
        fakes().bluetooth.set_fail_reads(false);
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(page.read(cx).load, Load::Ready));
    }
}
