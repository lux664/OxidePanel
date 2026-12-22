//! Single-line text input: selection, clipboard, word motion, IME.
//!
//! The editing logic lives in [`super::text_buffer`]; this file connects it
//! to GPUI. The platform-input plumbing (`EntityInputHandler`, the custom
//! `TextElement`) is adapted from GPUI's `examples/input.rs`
//! (Copyright Zed Industries, Apache-2.0), extended with horizontal
//! scrolling, word motion, double-click selection, theming and events.

use super::text_buffer::TextBuffer;
use super::*;
use crate::theme::ActiveThemeExt;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Role,
    ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, div, fill,
    point, prelude::*, px, relative, size,
};
use std::ops::Range;
use std::time::Duration;

/// Caret blink half-period: Windows' default caret blink time.
pub const CARET_BLINK: Duration = Duration::from_millis(530);

/// Emitted by [`TextInput`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    /// The text changed.
    Changed,
    /// Enter was pressed.
    Submitted,
}

/// A single-line text input entity.
pub struct TextInput {
    focus_handle: FocusHandle,
    buffer: TextBuffer,
    placeholder: SharedString,
    label: SharedString,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    is_selecting: bool,
    /// Draw without the box (for embedding, e.g. in [`super::SearchBox`]).
    bare: bool,
    /// Whether the caret is in the "on" half of its blink.
    caret_on: bool,
    /// The blink timer; runs only while focused in an active window.
    blink: Option<gpui::Task<()>>,
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// What a paste inserts: the clipboard text without its trailing line
/// breaks. A copied line usually ends in one, and in a single-line field it
/// would otherwise be saved as a trailing space. Line breaks inside the text
/// still become spaces (the buffer does that).
fn pasted(text: &str) -> &str {
    text.trim_end_matches(['\r', '\n'])
}

impl TextInput {
    pub fn new(cx: &mut Context<Self>) -> TextInput {
        TextInput {
            focus_handle: cx.focus_handle().tab_stop(true),
            buffer: TextBuffer::default(),
            placeholder: SharedString::default(),
            label: SharedString::default(),
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
            bare: false,
            caret_on: true,
            blink: None,
        }
    }

    /// Whether the caret is drawn right now (it blinks while focused).
    pub fn caret_visible(&self) -> bool {
        self.caret_on
    }

    /// Shows the caret and restarts the blink, so the caret stays solid
    /// while the user types or moves it.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.caret_on = true;
        self.blink = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CARET_BLINK).await;
                let alive = this.update(cx, |input, cx| {
                    input.caret_on = !input.caret_on;
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// The accessible name.
    pub fn label(mut self, text: impl Into<SharedString>) -> Self {
        self.label = text.into();
        self
    }

    pub fn max_len(mut self, max: usize) -> Self {
        self.buffer = self.buffer.clone().with_max_len(max);
        self
    }

    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    /// Replaces the text (caret at the end) and emits `Changed` if it differs.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if text != self.buffer.text() {
            self.buffer.set_text(text);
            cx.emit(TextInputEvent::Changed);
        }
        cx.notify();
    }

    /// Inserts text at the caret as if typed. Used to forward the first
    /// keystroke when typing from anywhere focuses the search box.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.buffer.replace(None, text) {
            cx.emit(TextInputEvent::Changed);
        }
        self.restart_blink(cx);
        cx.notify();
    }

    fn edited(&mut self, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.restart_blink(cx);
        if changed {
            cx.emit(TextInputEvent::Changed);
            window.notify_text_input_changed(&self.focus_handle);
        }
        cx.notify();
    }

    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restart_blink(cx);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        let c = self.buffer.backspace();
        self.edited(c, window, cx);
    }
    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        let c = self.buffer.delete();
        self.edited(c, window, cx);
    }
    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = self.buffer.delete_word_left();
        self.edited(c, window, cx);
    }
    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = self.buffer.delete_word_right();
        self.edited(c, window, cx);
    }
    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.left();
        self.moved(window, cx);
    }
    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.right();
        self.moved(window, cx);
    }
    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        let to = self.buffer.prev_word(self.buffer.cursor());
        self.buffer.move_to(to);
        self.moved(window, cx);
    }
    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        let to = self.buffer.next_word(self.buffer.cursor());
        self.buffer.move_to(to);
        self.moved(window, cx);
    }
    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        let to = self.buffer.prev_boundary(self.buffer.cursor());
        self.buffer.select_to(to);
        self.moved(window, cx);
    }
    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        let to = self.buffer.next_boundary(self.buffer.cursor());
        self.buffer.select_to(to);
        self.moved(window, cx);
    }
    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let to = self.buffer.prev_word(self.buffer.cursor());
        self.buffer.select_to(to);
        self.moved(window, cx);
    }
    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let to = self.buffer.next_word(self.buffer.cursor());
        self.buffer.select_to(to);
        self.moved(window, cx);
    }
    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.move_to(0);
        self.moved(window, cx);
    }
    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.move_to(usize::MAX);
        self.moved(window, cx);
    }
    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.select_to(0);
        self.moved(window, cx);
    }
    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.select_to(usize::MAX);
        self.moved(window, cx);
    }
    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.select_all();
        self.moved(window, cx);
    }
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.buffer.selection().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.buffer.selected_text().to_string(),
            ));
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.buffer.selection().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.buffer.selected_text().to_string(),
            ));
            let c = self.buffer.replace(None, "");
            self.edited(c, window, cx);
        }
    }
    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let c = self.buffer.replace(None, pasted(&text));
            self.edited(c, window, cx);
        }
    }
    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Submitted);
    }

    fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if self.buffer.text().is_empty() {
            return 0;
        }
        line.closest_index_for_x(position.x - bounds.left() + self.scroll_x)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let ix = self.index_for_position(event.position);
        match event.click_count {
            2 => {
                let w = self.buffer.word_at(ix);
                self.buffer.move_to(w.start);
                self.buffer.select_to(w.end);
            }
            n if n >= 3 => self.buffer.select_all(),
            _ => {
                self.is_selecting = true;
                if event.modifiers.shift {
                    self.buffer.select_to(ix);
                } else {
                    self.buffer.move_to(ix);
                }
            }
        }
        self.moved(window, cx);
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            let ix = self.index_for_position(event.position);
            self.buffer.select_to(ix);
            self.moved(window, cx);
        }
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.buffer.range_from_utf16(&range_utf16);
        actual_range.replace(self.buffer.range_to_utf16(&range));
        Some(self.buffer.text()[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.buffer.range_to_utf16(&self.buffer.selection()),
            reversed: self.buffer.is_reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer.set_selection_utf16(&range_utf16);
        self.moved(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.buffer.offset_to_utf16(self.buffer.text().len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.buffer.marked().map(|r| self.buffer.range_to_utf16(&r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.unmark();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.buffer.range_from_utf16(&r));
        let c = self.buffer.replace(range, new_text);
        self.edited(c, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.buffer.range_from_utf16(&r));
        // The selection is relative to the inserted text, in UTF-16 units.
        let sel = new_selected_range_utf16.map(|s| {
            let to_bytes = |u: usize| {
                let mut units = 0;
                for (i, ch) in new_text.char_indices() {
                    if units >= u {
                        return i;
                    }
                    units += ch.len_utf16();
                }
                new_text.len()
            };
            to_bytes(s.start)..to_bytes(s.end)
        });
        self.buffer.replace_and_mark(range, new_text, sel);
        self.edited(true, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        let range = self.buffer.range_from_utf16(&range_utf16);
        let left = bounds.left() - self.scroll_x;
        Some(Bounds::from_corners(
            point(left + layout.x_for_index(range.start), bounds.top()),
            point(left + layout.x_for_index(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.last_bounds?.localize(&point)?;
        let layout = self.last_layout.as_ref()?;
        let ix = layout.closest_index_for_x(local.x + self.scroll_x);
        Some(self.buffer.offset_to_utf16(ix))
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let focused = self.focus_handle.is_focused(window);
        let ring = has_visible_focus(&self.focus_handle, window);
        // Blink only while focused in the active window; otherwise stop the
        // timer so an idle window does no work.
        if focused && window.is_window_active() {
            if self.blink.is_none() {
                self.restart_blink(cx);
            }
        } else if self.blink.is_some() {
            self.blink = None;
            self.caret_on = true;
        }
        div()
            .id(ElementId::from(cx.entity_id().as_u64()))
            .key_context("TextInput")
            .track_focus(&self.focus_handle)
            .role(Role::TextInput)
            .aria_label(self.label.clone())
            .aria_value(SharedString::from(self.buffer.text().to_string()))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::submit))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .relative()
            .flex()
            .items_center()
            .w_full()
            .text_size(t.font.body)
            .text_color(t.colors.text)
            .when(!self.bare, |el| {
                el.h(t.spacing.control_height)
                    .px(t.spacing.m)
                    .bg(t.colors.input)
                    .border_1()
                    .rounded(t.radius.medium)
                    // A full border that turns accent while editing.
                    .when(!focused, |el| el.border_color(t.colors.outline))
                    .when(focused, |el| el.border_color(t.colors.accent))
                    .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
            })
            .child(TextElement { input: cx.entity() })
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct Prepaint {
    line: Option<ShapedLine>,
    origin_x: Pixels,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let theme = cx.theme().clone();
        let input = self.input.read(cx);
        let buffer = input.buffer.clone();
        let style = window.text_style();
        let (display, color) = if buffer.text().is_empty() {
            (input.placeholder.clone(), theme.colors.text_muted)
        } else {
            (SharedString::from(buffer.text().to_string()), style.color)
        };
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match buffer.marked() {
            Some(m) if !buffer.text().is_empty() => vec![
                TextRun {
                    len: m.start,
                    ..run.clone()
                },
                TextRun {
                    len: m.end - m.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display.len() - m.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect(),
            _ => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display, font_size, &runs, None);

        // Keep the caret visible: scroll horizontally as needed.
        let cursor_ix = if buffer.text().is_empty() {
            0
        } else {
            buffer.cursor()
        };
        let cursor_x = line.x_for_index(cursor_ix);
        let width = bounds.size.width;
        let mut scroll = input.scroll_x;
        if line.width <= width {
            scroll = px(0.);
        } else {
            if cursor_x - scroll > width - px(2.) {
                scroll = cursor_x - width + px(2.);
            }
            if cursor_x < scroll {
                scroll = cursor_x;
            }
            scroll = scroll.min(line.width - width + px(2.)).max(px(0.));
        }
        self.input.update(cx, |i, _| i.scroll_x = scroll);
        let origin_x = bounds.left() - scroll;

        let sel = buffer.selection();
        let (selection, cursor) = if sel.is_empty() || buffer.text().is_empty() {
            let caret = fill(
                Bounds::new(
                    point(origin_x + cursor_x, bounds.top()),
                    size(px(1.5), bounds.size.height),
                ),
                theme.colors.text,
            );
            (None, Some(caret))
        } else {
            let quad = fill(
                Bounds::from_corners(
                    point(origin_x + line.x_for_index(sel.start), bounds.top()),
                    point(origin_x + line.x_for_index(sel.end), bounds.bottom()),
                ),
                theme.colors.selection,
            );
            (Some(quad), None)
        };
        Prepaint {
            line: Some(line),
            origin_x,
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let Some(line) = prepaint.line.take() else {
            return;
        };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(sel) = prepaint.selection.take() {
                window.paint_quad(sel);
            }
            let origin = point(prepaint.origin_x, bounds.top());
            line.paint(
                origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            )
            .ok();
            if focus.is_focused(window)
                && self.input.read(cx).caret_on
                && let Some(c) = prepaint.cursor.take()
            {
                window.paint_quad(c);
            }
        });
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paste_drops_trailing_line_breaks_only() {
        assert_eq!(pasted("C:\\Tools\r\n"), "C:\\Tools");
        assert_eq!(pasted("a\n\n\r\n"), "a");
        assert_eq!(pasted("a\nb\n"), "a\nb");
        assert_eq!(pasted(" a "), " a ");
        assert_eq!(pasted("\n"), "");
    }
}
