use super::{Cancel, SelectFirst, SelectLast, SelectNext, SelectPrev};
use super::{focus_ring, has_visible_focus, icon};
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{
    Anchor, App, Context, EventEmitter, FocusHandle, Focusable, Pixels, Role, ScrollHandle,
    SharedString, Window, anchored, deferred, div, prelude::*, px,
};

/// The tallest an open list gets before it scrolls (about ten rows).
pub const SELECT_MENU_MAX_HEIGHT: Pixels = px(360.);

/// Emitted when the user picks a different option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectEvent {
    Changed(usize),
}

/// A dropdown. Closed: Up/Down change the value directly, Enter or Space
/// opens the list. Open: Up/Down move the highlight, Enter or Space picks,
/// Esc or a click outside closes. A long list scrolls (at most
/// [`SELECT_MENU_MAX_HEIGHT`] tall, less if the window is smaller), opens
/// scrolled to the current value, and keeps the highlighted option in view.
pub struct Select {
    focus: FocusHandle,
    label: SharedString,
    options: Vec<SharedString>,
    selected: usize,
    open: bool,
    highlighted: usize,
    menu_scroll: ScrollHandle,
}

impl EventEmitter<SelectEvent> for Select {}

impl Focusable for Select {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Select {
    /// `label` is the accessible name.
    pub fn new(
        label: impl Into<SharedString>,
        options: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Select {
        Select {
            focus: cx.focus_handle().tab_stop(true),
            label: label.into(),
            options: options.into_iter().map(Into::into).collect(),
            selected,
            open: false,
            highlighted: selected,
            menu_scroll: ScrollHandle::new(),
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Whether the option list is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn selected_label(&self) -> SharedString {
        self.options.get(self.selected).cloned().unwrap_or_default()
    }

    /// Sets the value without emitting an event (to reflect external state).
    pub fn set_selected(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.options.len() {
            self.selected = ix;
            self.highlighted = ix;
            cx.notify();
        }
    }

    pub fn set_options(
        &mut self,
        options: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
        cx: &mut Context<Self>,
    ) {
        self.options = options.into_iter().map(Into::into).collect();
        self.selected = selected.min(self.options.len().saturating_sub(1));
        self.highlighted = self.selected;
        cx.notify();
    }

    fn pick(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.open = false;
        if ix < self.options.len() && ix != self.selected {
            self.selected = ix;
            cx.emit(SelectEvent::Changed(ix));
        }
        self.highlighted = self.selected;
        cx.notify();
    }

    /// The option highlighted in the open list.
    pub fn highlighted(&self) -> usize {
        self.highlighted
    }

    /// Opens the list at the current value (what Enter, Space or a click
    /// does).
    pub fn open_menu(&mut self, cx: &mut Context<Self>) {
        self.open = true;
        self.highlighted = self.selected;
        self.menu_scroll.scroll_to_item(self.highlighted);
        cx.notify();
    }

    /// The open list's scroll position, for tests and scrollbars.
    pub fn menu_scroll(&self) -> &ScrollHandle {
        &self.menu_scroll
    }

    fn highlight(&mut self, to: usize, cx: &mut Context<Self>) {
        self.highlighted = to;
        self.menu_scroll.scroll_to_item(to);
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.options.len();
        if n == 0 {
            return;
        }
        let from = if self.open {
            self.highlighted
        } else {
            self.selected
        };
        let to = (from as isize + delta).clamp(0, n as isize - 1) as usize;
        if self.open {
            self.highlight(to, cx);
        } else {
            self.pick(to, cx);
        }
    }

    fn jump(&mut self, to: usize, cx: &mut Context<Self>) {
        if self.open {
            self.highlight(to, cx);
        } else {
            self.pick(to, cx);
        }
    }
}

impl Render for Select {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // An open list closes when focus leaves (typing from anywhere moves
        // focus to the search box, Tab moves it on): a list left open with
        // no focus would ignore the keyboard.
        if self.open && !self.focus.is_focused(window) {
            self.open = false;
            self.highlighted = self.selected;
        }
        let t = cx.theme().clone();
        let c = &t.colors;
        let ring = has_visible_focus(&self.focus, window);
        let (hover, active, strong) = (c.control_hover, c.control_active, c.border_strong);
        // Never taller than the window (less a margin), so the list's ends
        // stay reachable in a small window.
        let room = window.viewport_size().height - px(16.);
        let menu_max_h = if room < SELECT_MENU_MAX_HEIGHT {
            room.max(t.spacing.row_height * 2.)
        } else {
            SELECT_MENU_MAX_HEIGHT
        };
        let menu = self.open.then(|| {
            let item_hover = c.subtle_hover;
            deferred(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .id("menu")
                            .role(Role::ListBox)
                            .aria_label(self.label.clone())
                            .occlude()
                            .mt(t.spacing.xs)
                            .min_w(px(160.))
                            .debug_selector(|| "select-menu".into())
                            .max_h(menu_max_h)
                            .overflow_y_scroll()
                            .track_scroll(&self.menu_scroll)
                            .p(t.spacing.xs)
                            .flex()
                            .flex_col()
                            .rounded(t.radius.large)
                            .bg(c.surface_raised)
                            .border_1()
                            .border_color(c.border_strong)
                            .shadow(t.raised_shadow())
                            .text_color(c.text)
                            .font_family(t.font.family.clone())
                            .text_size(t.font.body)
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.open = false;
                                cx.notify();
                            }))
                            .children(self.options.iter().enumerate().map(|(i, opt)| {
                                let hi = i == self.highlighted;
                                let sel = i == self.selected;
                                div()
                                    .id(("option", i))
                                    .role(Role::ListBoxOption)
                                    .aria_label(opt.clone())
                                    .aria_selected(sel)
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(t.spacing.m)
                                    .h(t.spacing.row_height)
                                    .px(t.spacing.m)
                                    .rounded(t.radius.medium)
                                    .cursor_pointer()
                                    .when(hi, |el| el.bg(item_hover))
                                    .hover(move |s| s.bg(item_hover))
                                    .when(sel, |el| el.font_weight(gpui::FontWeight::MEDIUM))
                                    .when(sel && t.effects.selection_bar, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .left_0()
                                                .top_0()
                                                .bottom_0()
                                                .w(px(3.))
                                                .bg(c.accent),
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| this.pick(i, cx)))
                                    .child(opt.clone())
                                    // The current choice is ticked.
                                    .when(sel, |el| {
                                        el.child(
                                            icon(icons::CHECK, cx)
                                                .text_size(t.font.caption)
                                                .line_height(t.font.caption)
                                                .text_color(c.accent),
                                        )
                                    })
                            })),
                    ),
            )
            .with_priority(1)
        });
        div()
            .id("select")
            .key_context("Select")
            .track_focus(&self.focus)
            .role(Role::ComboBox)
            .aria_label(self.label.clone())
            .aria_expanded(self.open)
            .aria_value(self.selected_label())
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.jump(0, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                let last = this.options.len().saturating_sub(1);
                this.jump(last, cx)
            }))
            .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                if this.open {
                    this.open = false;
                    this.highlighted = this.selected;
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            // Enter and Space arrive here as clicks (GPUI activates focused
            // clickable elements on key-up), as do mouse clicks.
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                if this.open {
                    let h = this.highlighted;
                    this.pick(h, cx);
                } else {
                    this.open_menu(cx);
                }
            }))
            .relative()
            // (Tests find a select by its accessible name.)
            .debug_selector({
                let label = self.label.clone();
                move || format!("select-{label}")
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(t.spacing.m)
            .min_w(px(160.))
            .h(t.spacing.control_height)
            .px(t.spacing.m)
            .rounded(t.radius.medium)
            .bg(c.control)
            .border_1()
            // An open select keeps an accent edge, like a focused field.
            .border_color(if self.open {
                c.accent
            } else {
                c.control_border
            })
            .text_color(c.text)
            .cursor_pointer()
            .when(!self.open, |el| {
                el.hover(move |s| s.bg(hover).border_color(strong))
            })
            .active(move |s| s.bg(active))
            .child(self.selected_label())
            .child(
                icon(icons::CHEVRON_DOWN, cx)
                    .text_size(t.font.caption)
                    .text_color(c.text_muted),
            )
            .children(menu)
            .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
    }
}
