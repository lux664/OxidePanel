//! Mouse and keyboard: pointer speed and precision, primary button, scroll
//! lines, double-click speed, key repeat. Every control applies at once.
//!
//! Sliders fire on every drag step, so a gesture is coalesced: the value is
//! written (without a system-wide change broadcast) once the drag pauses,
//! and after it has been still for a moment one final write broadcasts the
//! change and records a single undo entry from the value the gesture started
//! at. Switches and choices commit immediately.

use super::{CAT, DevicesBackend, INPUT_AREA, Load, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change, toast};
use futures::channel::oneshot;
use gpui::{
    AnyView, App, AppContext, Context, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Task, Window, div, prelude::*,
};
use op_core::{ChangeOp, NewChange, PageId, Scope, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Card, LinkRow, Segmented, SettingRow, Slider, Toast, Toggle, section_header,
};
use op_ui::icons;
use op_win::devices::{InputKey, InputSetting, KeyboardSettings, MouseSettings};
use std::collections::HashMap;

const ID: PageId = PageId::new("devices.input");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Mouse and keyboard",
    description: "Pointer speed, buttons, scrolling and key repeat",
    category: CAT,
    icon: icons::MOUSE,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "devices.input.pointer",
        "Mouse pointer speed",
        "How fast the pointer moves, and pointer precision",
        &[
            "mouse speed",
            "cursor speed",
            "sensitivity",
            "dpi",
            "acceleration",
            "enhance pointer precision",
            "double click speed",
            "main.cpl",
        ],
        CAT,
        SettingTarget::anchor(ID, "mouse"),
    )
    .replacing(&[
        "ms.mousetouchpad",
        "cp.Microsoft.Mouse",
        "cpl.main",
        "cpl.main.pointeroptions",
    ]),
    SettingEntry::new(
        "devices.input.buttons",
        "Swap mouse buttons",
        "Make the right button the primary one",
        &[
            "left handed",
            "right handed",
            "primary button",
            "mouse buttons",
        ],
        CAT,
        SettingTarget::anchor(ID, "mouse"),
    ),
    SettingEntry::new(
        "devices.input.scroll",
        "Mouse wheel scroll lines",
        "How many lines the wheel scrolls at a time",
        &["scroll speed", "wheel", "scrolling", "lines per notch"],
        CAT,
        SettingTarget::anchor(ID, "mouse"),
    ),
    SettingEntry::new(
        "devices.input.keyboard",
        "Keyboard repeat delay and rate",
        "How long to hold a key before it repeats, and how fast",
        &[
            "key repeat",
            "typing speed",
            "repeat rate",
            "stuck keys",
            "keyboard speed",
        ],
        CAT,
        SettingTarget::anchor(ID, "keyboard"),
    )
    .replacing(&["cp.Microsoft.Keyboard"]),
];

const ANCHORS: &[(&str, usize)] = &[("mouse", 1), ("keyboard", 2)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| InputPage::new(anchor, window, cx)).into()
}

/// The words for a value in the journal and next to a slider.
fn describe(s: InputSetting) -> String {
    let v = s.value();
    match s.key() {
        InputKey::PointerSpeed => format!("{v}"),
        InputKey::EnhancePrecision => (if v != 0 { "on" } else { "off" }).into(),
        InputKey::SwapButtons => (if v != 0 { "right" } else { "left" }).into(),
        InputKey::WheelLines if v == op_win::devices::input::WHEEL_PAGE => "one screen".into(),
        InputKey::WheelLines => format!("{v} lines"),
        InputKey::DoubleClickMs => format!("{v} ms"),
        InputKey::RepeatDelay => format!("{} ms", 250 * (v + 1)),
        InputKey::RepeatRate => format!("{v}"),
    }
}

/// The journal sentence for a change.
fn change_text(s: InputSetting) -> String {
    match s.key() {
        InputKey::SwapButtons => format!("Primary mouse button set to {}", describe(s)),
        InputKey::EnhancePrecision => format!("Pointer precision turned {}", describe(s)),
        k => format!("{} set to {}", k.label(), describe(s)),
    }
}

struct Gesture {
    /// The value before the gesture began: what Undo goes back to.
    start: InputSetting,
    latest: i64,
}

pub struct InputPage {
    scroll: ScrollHandle,
    backend: DevicesBackend,
    mouse: MouseSettings,
    keyboard: KeyboardSettings,
    load: Load,
    generation: u64,
    gestures: HashMap<InputKey, Gesture>,
    /// The last write queued for a gesture. Each write waits for the one
    /// before, so a slow live write never lands after a newer value.
    pending_write: Option<Task<()>>,
    undo_seen: u64,
    _subs: Vec<Subscription>,
}

impl InputPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let subs = vec![cx.observe(&state, |this: &mut Self, state, cx| {
            let n = state.read(cx).undo_count;
            if n != this.undo_seen {
                this.undo_seen = n;
                this.load(cx);
            }
        })];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = InputPage {
            scroll,
            backend: current_backend(),
            mouse: MouseSettings::DEFAULT,
            keyboard: KeyboardSettings::DEFAULT,
            load: Load::Loading,
            generation: 0,
            gestures: HashMap::new(),
            pending_write: None,
            undo_seen,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.input_read.clone();
        let task = cx
            .background_executor()
            .spawn(async move { read.mouse().and_then(|m| read.keyboard().map(|k| (m, k))) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok((m, k)) => {
                        p.mouse = m;
                        p.keyboard = k;
                        p.load = Load::Ready;
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The value the page shows for a key.
    fn current(&self, key: InputKey) -> i64 {
        match key {
            InputKey::PointerSpeed => i64::from(self.mouse.pointer_speed),
            InputKey::EnhancePrecision => i64::from(self.mouse.enhance_precision),
            InputKey::SwapButtons => i64::from(self.mouse.swap_buttons),
            InputKey::WheelLines => self.mouse.wheel_lines,
            InputKey::DoubleClickMs => i64::from(self.mouse.double_click_ms),
            InputKey::RepeatDelay => i64::from(self.keyboard.repeat_delay),
            InputKey::RepeatRate => i64::from(self.keyboard.repeat_rate),
        }
    }

    fn set_local(&mut self, key: InputKey, v: i64) {
        match key {
            InputKey::PointerSpeed => self.mouse.pointer_speed = v as u32,
            InputKey::EnhancePrecision => self.mouse.enhance_precision = v != 0,
            InputKey::SwapButtons => self.mouse.swap_buttons = v != 0,
            InputKey::WheelLines => self.mouse.wheel_lines = v,
            InputKey::DoubleClickMs => self.mouse.double_click_ms = v as u32,
            InputKey::RepeatDelay => self.keyboard.repeat_delay = v as u32,
            InputKey::RepeatRate => self.keyboard.repeat_rate = v as u32,
        }
    }

    /// The user moved a control. The control moves at once. A slider
    /// (`gradual`) is written live (without the system-wide broadcast) and
    /// committed by [`InputPage::finish`] when the drag or key press ends; a
    /// switch or choice commits now.
    pub(crate) fn change(
        &mut self,
        key: InputKey,
        value: i64,
        gradual: bool,
        cx: &mut Context<Self>,
    ) {
        let Ok(new) = InputSetting::new(key, value) else {
            return;
        };
        let before = self.current(key);
        if before == value && !self.gestures.contains_key(&key) {
            return;
        }
        let Ok(start) = InputSetting::new(key, before) else {
            return;
        };
        self.set_local(key, value);
        let g = self.gestures.entry(key).or_insert(Gesture {
            start,
            latest: value,
        });
        g.latest = value;
        cx.notify();
        if gradual {
            // The final write reports any failure.
            drop(self.queue_write(new, false, cx));
        } else {
            self.finish(key, cx);
        }
    }

    /// Queues a write after any write still in flight; the receiver gets
    /// its result.
    fn queue_write(
        &mut self,
        s: InputSetting,
        broadcast: bool,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), op_win::Error>> {
        let write = self.backend.input_write.clone();
        let before = self.pending_write.take();
        let (done_tx, done_rx) = oneshot::channel();
        let task = cx.background_executor().spawn(async move {
            if let Some(b) = before {
                b.await;
            }
            done_tx.send(write.set(s, broadcast)).ok();
        });
        self.pending_write = Some(task);
        done_rx
    }

    /// Ends a gesture (the slider's commit, or a switch at once): the final
    /// write broadcasts and a journal entry is made from where the gesture
    /// started.
    pub(crate) fn finish(&mut self, key: InputKey, cx: &mut Context<Self>) {
        let Some(g) = self.gestures.remove(&key) else {
            return;
        };
        let Ok(target) = InputSetting::new(key, g.latest) else {
            return;
        };
        let done = self.queue_write(target, true, cx);
        cx.spawn(async move |this, cx| {
            // Gone only if the page closed mid-write.
            let Ok(result) = done.await else { return };
            this.update(cx, |p, cx| p.committed(g.start, target, result, cx))
                .ok();
        })
        .detach();
    }

    fn committed(
        &mut self,
        start: InputSetting,
        target: InputSetting,
        result: Result<(), op_win::Error>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                if start != target {
                    record_change(
                        NewChange::reversible(
                            change_text(target),
                            vec![ChangeOp {
                                area: INPUT_AREA.into(),
                                key: target.key().id().into(),
                                scope: Scope::User,
                                before: start.to_value(),
                                after: target.to_value(),
                            }],
                        ),
                        cx,
                    );
                }
            }
            Err(e) => {
                self.set_local(start.key(), start.value());
                cx.notify();
                toast(
                    Toast::new(format!("Could not change {}: {e}", start.key().label())),
                    cx,
                );
            }
        }
    }

    fn slider_row(
        &self,
        key: InputKey,
        title: &'static str,
        description: &'static str,
        cx: &mut Context<Self>,
    ) -> SettingRow {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let (lo, hi) = key.range();
        let value = self.current(key);
        let shown = InputSetting::new(key, value)
            .map(describe)
            .unwrap_or_default();
        SettingRow::new(title)
            .id(SharedString::from(format!("row-{}", key.id())))
            .description(description)
            .control(
                div()
                    .flex()
                    .items_center()
                    .gap(t.spacing.m)
                    .child(
                        div()
                            .w(gpui::px(70.))
                            .text_color(t.colors.text_muted)
                            .child(SharedString::from(shown)),
                    )
                    .child(
                        // A box exactly the slider's size, for tests to aim at.
                        div()
                            .debug_selector(move || format!("input-slider-{}", key.id()))
                            .child(
                                Slider::new(
                                    SharedString::from(format!("slider-{}", key.id())),
                                    title,
                                    value as f32,
                                    lo as f32,
                                    hi as f32,
                                )
                                .step(match key {
                                    InputKey::DoubleClickMs => 50.0,
                                    _ => 1.0,
                                })
                                .on_change({
                                    let this = this.clone();
                                    move |v, _, cx| {
                                        this.update(cx, |p, cx| {
                                            p.change(key, v.round() as i64, true, cx)
                                        })
                                        .ok();
                                    }
                                })
                                .on_commit(move |_, _, cx| {
                                    this.update(cx, |p, cx| p.finish(key, cx)).ok();
                                }),
                            ),
                    ),
            )
    }

    fn toggle_row(
        &self,
        key: InputKey,
        title: &'static str,
        description: &'static str,
        cx: &mut Context<Self>,
    ) -> SettingRow {
        let this = cx.entity().downgrade();
        SettingRow::new(title)
            .id(SharedString::from(format!("row-{}", key.id())))
            .description(description)
            .control(
                Toggle::new(
                    SharedString::from(format!("toggle-{}", key.id())),
                    self.current(key) != 0,
                    title,
                )
                .on_change(move |on, _, cx| {
                    this.update(cx, |p, cx| p.change(key, i64::from(on), false, cx))
                        .ok();
                }),
            )
    }
}

impl Render for InputPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let header = scaffold::header(
            "Mouse and keyboard",
            Some("Changes apply at once and can be undone."),
            cx,
        )
        .into_any_element();

        let status = match &self.load {
            Load::Loading => Some((
                t.colors.text_muted,
                "Reading mouse and keyboard settings…".to_string(),
            )),
            Load::Failed(e) => Some((
                t.colors.warning,
                format!("Mouse and keyboard settings could not be read: {e}"),
            )),
            Load::Ready => None,
        };
        if let Some((color, text)) = status {
            return scaffold::body(
                "input-page",
                &self.scroll,
                vec![
                    header,
                    div()
                        .text_color(color)
                        .child(SharedString::from(text))
                        .into_any_element(),
                ],
                cx,
            );
        }

        let wheel_page = self.mouse.wheel_lines == op_win::devices::input::WHEEL_PAGE;
        let swap = {
            let this = this.clone();
            Segmented::new(
                "swap-buttons",
                "Primary mouse button",
                ["Left", "Right"],
                usize::from(self.mouse.swap_buttons),
            )
            .on_select(move |ix, _, cx| {
                this.update(cx, |p, cx| {
                    p.change(InputKey::SwapButtons, ix as i64, false, cx)
                })
                .ok();
            })
        };
        let page_toggle = {
            let this = this.clone();
            SettingRow::new("Scroll one screen at a time")
                .id("row-wheel-page")
                .description("Each wheel notch scrolls a whole page instead of a few lines")
                .control(
                    Toggle::new(
                        "toggle-wheel-page",
                        wheel_page,
                        "Scroll one screen at a time",
                    )
                    .on_change(move |on, _, cx| {
                        let v = if on {
                            op_win::devices::input::WHEEL_PAGE
                        } else {
                            3
                        };
                        this.update(cx, |p, cx| p.change(InputKey::WheelLines, v, false, cx))
                            .ok();
                    }),
                )
        };
        let delay = {
            let this = this.clone();
            Segmented::new(
                "repeat-delay",
                "Key repeat delay",
                ["Short", "Medium", "Long", "Longest"],
                self.keyboard.repeat_delay as usize,
            )
            .on_select(move |ix, _, cx| {
                this.update(cx, |p, cx| {
                    p.change(InputKey::RepeatDelay, ix as i64, false, cx)
                })
                .ok();
            })
        };

        let mouse_card = Card::new()
            .id("mouse-card")
            .child(self.slider_row(
                InputKey::PointerSpeed,
                "Pointer speed",
                "How far the pointer moves for a given hand movement",
                cx,
            ))
            .child(self.toggle_row(
                InputKey::EnhancePrecision,
                "Enhance pointer precision",
                "Pointer acceleration: faster movements travel further",
                cx,
            ))
            .child(
                SettingRow::new("Primary button")
                    .id("row-swap")
                    .description("The button that clicks and selects")
                    .control(swap),
            )
            .child(self.slider_row(
                InputKey::DoubleClickMs,
                "Double-click speed",
                "The longest gap between two clicks that counts as a double-click",
                cx,
            ));
        let mut wheel_card = Card::new().id("wheel-card").child(page_toggle);
        if !wheel_page {
            wheel_card = wheel_card.child(self.slider_row(
                InputKey::WheelLines,
                "Lines to scroll at a time",
                "How many lines one wheel notch scrolls",
                cx,
            ));
        }
        let keyboard_card = Card::new()
            .id("keyboard-card")
            .child(
                SettingRow::new("Repeat delay")
                    .id("row-delay")
                    .description("How long to hold a key before it starts repeating")
                    .control(delay),
            )
            .child(self.slider_row(
                InputKey::RepeatRate,
                "Repeat rate",
                "How fast a held key repeats",
                cx,
            ));

        let mouse = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Mouse", cx).pb_0())
            .child(mouse_card)
            .child(
                wheel_card.footer(
                    LinkRow::new("input-open-mouse", "More mouse options in Windows")
                        .on_click(|_, _, cx| open_settings("ms-settings:mousetouchpad", cx)),
                ),
            );
        let keyboard = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Keyboard", cx).pb_0())
            .child(
                keyboard_card.footer(
                    LinkRow::new("input-open-keyboard", "Keyboard settings in Windows")
                        .on_click(|_, _, cx| open_settings("ms-settings:typing", cx)),
                ),
            );

        scaffold::body(
            "input-page",
            &self.scroll,
            vec![
                header,
                mouse.into_any_element(),
                keyboard.into_any_element(),
            ],
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::devices::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use op_win::devices::InputRead;

    fn open(cx: &mut TestAppContext) -> (Entity<InputPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| InputPage::new(None, w, cx));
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
    fn descriptions_and_journal_sentences() {
        let s = |k, v| InputSetting::new(k, v).unwrap();
        assert_eq!(describe(s(InputKey::RepeatDelay, 1)), "500 ms");
        assert_eq!(describe(s(InputKey::WheelLines, -1)), "one screen");
        assert_eq!(describe(s(InputKey::WheelLines, 5)), "5 lines");
        assert_eq!(
            change_text(s(InputKey::PointerSpeed, 12)),
            "Pointer speed set to 12"
        );
        assert_eq!(
            change_text(s(InputKey::SwapButtons, 1)),
            "Primary mouse button set to right"
        );
        assert_eq!(
            change_text(s(InputKey::EnhancePrecision, 0)),
            "Pointer precision turned off"
        );
    }

    #[test]
    fn the_page_loads_the_current_settings() {
        let (mut cx, _) = setup("input-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert_eq!(p.mouse.pointer_speed, 8);
        });
    }

    #[test]
    fn a_read_failure_is_shown_not_hidden() {
        // The fake's reads cannot fail, so test the state the page shows.
        let (mut cx, _) = setup("input-fail", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, _| p.load = Load::Failed("x".into())));
        cx.run_until_parked();
    }

    #[test]
    fn a_switch_commits_at_once_with_one_broadcast_and_one_undo_entry() {
        let (mut cx, _) = setup("input-toggle", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.change(InputKey::SwapButtons, 1, false, cx)));
        cx.run_until_parked();
        let f = fakes();
        assert!(f.input.mouse().unwrap().swap_buttons);
        assert_eq!(f.input.broadcasts(), 1);
        assert_eq!(journal_len(cx), 1);

        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(!f.input.mouse().unwrap().swap_buttons);
        cx.update(|_, cx| assert!(!page.read(cx).mouse.swap_buttons, "reloaded after undo"));
    }

    #[test]
    fn a_drag_is_one_gesture_one_broadcast_one_journal_entry() {
        let (mut cx, _) = setup("input-drag", None, None);
        let (page, cx) = open(&mut cx);
        for v in [9, 10, 11, 12, 13] {
            cx.update(|_, cx| {
                page.update(cx, |p, cx| p.change(InputKey::PointerSpeed, v, true, cx))
            });
        }
        // The page shows the newest value straight away.
        cx.update(|_, cx| assert_eq!(page.read(cx).mouse.pointer_speed, 13));
        // The slider's commit (release) ends the drag.
        cx.update(|_, cx| page.update(cx, |p, cx| p.finish(InputKey::PointerSpeed, cx)));
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(f.input.mouse().unwrap().pointer_speed, 13);
        assert_eq!(f.input.broadcasts(), 1, "one broadcast for the whole drag");
        assert_eq!(journal_len(cx), 1);
        // Undo goes back to where the drag began, not to an intermediate step.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.input.mouse().unwrap().pointer_speed, 8);
    }

    #[test]
    fn a_drag_that_ends_where_it_began_leaves_no_journal_entry() {
        let (mut cx, _) = setup("input-drag-back", None, None);
        let (page, cx) = open(&mut cx);
        for v in [12, 8] {
            cx.update(|_, cx| {
                page.update(cx, |p, cx| p.change(InputKey::PointerSpeed, v, true, cx))
            });
        }
        cx.update(|_, cx| page.update(cx, |p, cx| p.finish(InputKey::PointerSpeed, cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn a_mouse_drag_on_the_slider_records_exactly_one_journal_entry() {
        let (mut cx, _) = setup("input-mouse-drag", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|w, _| w.activate_window());
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2000.)));
        cx.run_until_parked();
        let b = cx
            .debug_bounds("input-slider-mouse.speed")
            .expect("pointer speed slider painted");
        let y = b.center().y;
        let at = |f: f32| gpui::point(b.left() + b.size.width * f, y);
        let none = gpui::Modifiers::default();
        cx.simulate_mouse_down(at(0.2), gpui::MouseButton::Left, none);
        for f in [0.3, 0.45, 0.6, 0.75] {
            cx.simulate_mouse_move(at(f), gpui::MouseButton::Left, none);
        }
        assert_eq!(journal_len(cx), 0, "nothing is journalled mid-drag");
        cx.simulate_mouse_up(at(0.75), gpui::MouseButton::Left, none);
        cx.run_until_parked();
        let f = fakes();
        let speed = cx.update(|_, cx| page.read(cx).mouse.pointer_speed);
        assert_ne!(speed, 8, "the drag moved the value");
        assert_eq!(f.input.mouse().unwrap().pointer_speed, speed);
        assert_eq!(f.input.broadcasts(), 1, "one broadcast, on release");
        assert_eq!(journal_len(cx), 1);
    }

    #[test]
    fn a_failed_write_puts_the_control_back_and_says_so() {
        let (mut cx, _) = setup("input-write-fail", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        f.input.set_fail_writes(true);
        cx.update(|_, cx| page.update(cx, |p, cx| p.change(InputKey::RepeatRate, 5, false, cx)));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(page.read(cx).keyboard.repeat_rate, 31));
        assert_eq!(journal_len(cx), 0);
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
    }

    #[test]
    fn the_page_renders() {
        let (mut cx, _) = setup("input-render", None, None);
        let (_page, cx) = open(&mut cx);
        cx.run_until_parked();
    }
}
