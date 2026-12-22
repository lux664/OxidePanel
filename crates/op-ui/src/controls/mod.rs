//! In-house controls built on GPUI primitives.
//!
//! Rules every control follows (and new controls must too):
//!
//! - **Tokens only.** Colours, radii, spacing, fonts and shadows come
//!   from `cx.theme()`. No literal colours; depth comes from
//!   `Theme::card_shadow()` and friends, which are empty in a flat theme.
//! - **Keyboard first.** Every interactive control is a tab stop, activates
//!   with Enter/Space where that makes sense, and draws [`focus_ring`] when it
//!   has keyboard focus (not after a mouse click).
//! - **Accessible.** Each control sets an AccessKit role and label.
//! - **Stateless where possible.** Simple controls ([`Button`], [`Toggle`],
//!   [`Checkbox`], [`Segmented`], [`Slider`], [`Card`], [`SettingRow`]) are
//!   `RenderOnce` builders: the owner holds the value and passes a change
//!   callback. Controls with internal state ([`TextInput`], [`Select`],
//!   [`Table`], [`Toasts`]) are entities that emit events.
//!
//! Call [`bind_keys`] once at startup.

mod banner;
mod button;
mod card;
mod chip;
mod dialog;
mod list;
mod nav;
mod scrollbar;
mod search_box;
mod segmented;
mod select;
mod slider;
mod table;
pub mod text_buffer;
mod text_input;
mod toast;
mod toggle;
mod tooltip;

pub use banner::{Banner, BannerKind};
pub use button::{Button, ButtonVariant};
pub use card::{Card, LinkRow, SettingRow, section_header};
pub use chip::{Badge, Chip, key_cap};
pub use dialog::{Dialog, DialogAction};
pub use list::{ListState, list_row, list_row_rule, virtual_list};
pub use nav::NavItem;
pub use scrollbar::{SCROLLBAR_HIT_WIDTH, SCROLLBAR_LINGER, Scrollbar, scrollbar_geometry};
pub use search_box::SearchBox;
pub use segmented::Segmented;
pub use select::{SELECT_MENU_MAX_HEIGHT, Select, SelectEvent};
pub use slider::Slider;
pub use table::{
    Cell, Column, ColumnWidth, MIN_FILL_WIDTH, MIN_FIXED_WIDTH, SortDirection, Table, TableEvent,
    numeric_columns, row_slack, sort_order,
};
pub use text_input::{CARET_BLINK, TextInput, TextInputEvent};
pub use toast::{Toast, Toasts};
pub use toggle::{Checkbox, Toggle};
pub use tooltip::Tooltip;

use crate::theme::ActiveThemeExt;
use gpui::{
    App, Div, ElementId, FocusHandle, KeyBinding, Pixels, Window, actions, div, prelude::*, px,
};

actions!(
    op_ui,
    [
        // Text editing (key context "TextInput").
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Submit,
        // Focus traversal (global).
        FocusNext,
        FocusPrev,
        // Lists, tables, open selects (key contexts "List", "Select").
        SelectPrev,
        SelectNext,
        SelectFirst,
        SelectLast,
        SelectPageUp,
        SelectPageDown,
        Confirm,
        // Close a select, dialog or go back.
        Cancel,
    ]
);

/// Installs the default key bindings for every control.
pub fn bind_keys(cx: &mut App) {
    const TEXT: Option<&str> = Some("TextInput");
    const LIST: Option<&str> = Some("List");
    const SELECT: Option<&str> = Some("Select");
    const DIALOG: Option<&str> = Some("Dialog");
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("backspace", Backspace, TEXT),
        KeyBinding::new("delete", Delete, TEXT),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, TEXT),
        KeyBinding::new("ctrl-delete", DeleteWordRight, TEXT),
        KeyBinding::new("left", Left, TEXT),
        KeyBinding::new("right", Right, TEXT),
        KeyBinding::new("ctrl-left", WordLeft, TEXT),
        KeyBinding::new("ctrl-right", WordRight, TEXT),
        KeyBinding::new("shift-left", SelectLeft, TEXT),
        KeyBinding::new("shift-right", SelectRight, TEXT),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, TEXT),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, TEXT),
        KeyBinding::new("home", Home, TEXT),
        KeyBinding::new("end", End, TEXT),
        KeyBinding::new("shift-home", SelectHome, TEXT),
        KeyBinding::new("shift-end", SelectEnd, TEXT),
        KeyBinding::new("ctrl-a", SelectAll, TEXT),
        KeyBinding::new("ctrl-c", Copy, TEXT),
        KeyBinding::new("ctrl-insert", Copy, TEXT),
        KeyBinding::new("ctrl-x", Cut, TEXT),
        KeyBinding::new("shift-delete", Cut, TEXT),
        KeyBinding::new("ctrl-v", Paste, TEXT),
        KeyBinding::new("shift-insert", Paste, TEXT),
        KeyBinding::new("enter", Submit, TEXT),
        KeyBinding::new("up", SelectPrev, LIST),
        KeyBinding::new("down", SelectNext, LIST),
        KeyBinding::new("home", SelectFirst, LIST),
        KeyBinding::new("end", SelectLast, LIST),
        KeyBinding::new("pageup", SelectPageUp, LIST),
        KeyBinding::new("pagedown", SelectPageDown, LIST),
        KeyBinding::new("enter", Confirm, LIST),
        KeyBinding::new("up", SelectPrev, SELECT),
        KeyBinding::new("down", SelectNext, SELECT),
        KeyBinding::new("home", SelectFirst, SELECT),
        KeyBinding::new("end", SelectLast, SELECT),
        KeyBinding::new("escape", Cancel, SELECT),
        KeyBinding::new("escape", Cancel, DIALOG),
    ]);
}

/// A persistent, tab-stop focus handle for a `RenderOnce` control, keyed by
/// its element id within the current view.
pub fn keyed_focus(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state(id, cx, |_, cx| cx.focus_handle().tab_stop(true))
        .read(cx)
        .clone()
}

/// True when `handle` has focus that came from the keyboard, which is when
/// the focus ring shows.
pub fn has_visible_focus(handle: &FocusHandle, window: &Window) -> bool {
    handle.is_focused(window) && window.last_input_was_keyboard()
}

/// The keyboard focus ring: a 2px outline 2px outside the control's box.
/// Add it as a child of a `relative()` control when
/// [`has_visible_focus`]. Drawn as its own element (not a box shadow) so it
/// stays crisp over translucent fills.
pub fn focus_ring(radius: Pixels, cx: &App) -> Div {
    let gap = px(3.);
    div()
        .absolute()
        .top(-gap)
        .left(-gap)
        .right(-gap)
        .bottom(-gap)
        .rounded(radius + gap)
        .border_2()
        .border_color(cx.theme().colors.focus_ring)
}

/// A Segoe Fluent Icons glyph (see [`crate::icons`]) at body size.
pub fn icon(glyph: &'static str, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex_none()
        .font_family(t.font.icons.clone())
        .text_size(t.font.body)
        .line_height(t.font.body)
        .child(glyph)
}
