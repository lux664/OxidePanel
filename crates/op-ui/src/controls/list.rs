use crate::theme::ActiveThemeExt;
use gpui::{
    App, Div, ElementId, IntoElement, Role, ScrollStrategy, Stateful, UniformList,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use std::ops::Range;

/// Selection and scroll state for a virtualised list. Keyboard handlers in
/// the owning view call the `select_*` methods (bound to the "List" key
/// context: Up, Down, Home, End, PageUp, PageDown); each keeps the selected
/// row scrolled into view.
#[derive(Clone, Debug, Default)]
pub struct ListState {
    selected: Option<usize>,
    len: usize,
    /// Rows moved by PageUp/PageDown.
    page: usize,
    scroll: UniformListScrollHandle,
}

impl ListState {
    pub fn new() -> ListState {
        ListState {
            page: 10,
            ..Default::default()
        }
    }

    pub fn scroll_handle(&self) -> &UniformListScrollHandle {
        &self.scroll
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Sets the row count, keeping the selection in range. With
    /// `select_first`, selects row 0 if there are rows (search results).
    pub fn set_len(&mut self, len: usize, select_first: bool) {
        self.len = len;
        self.selected = match self.selected {
            _ if len == 0 => None,
            _ if select_first => Some(0),
            Some(i) => Some(i.min(len - 1)),
            None => None,
        };
        if let Some(i) = self.selected {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    pub fn select(&mut self, ix: Option<usize>) {
        self.selected = ix.filter(|&i| i < self.len);
        if let Some(i) = self.selected {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    pub fn select_next(&mut self) {
        let next = match self.selected {
            None => 0,
            Some(i) => (i + 1).min(self.len.saturating_sub(1)),
        };
        self.select(Some(next));
    }

    pub fn select_prev(&mut self) {
        let prev = match self.selected {
            None => self.len.saturating_sub(1),
            Some(i) => i.saturating_sub(1),
        };
        self.select(Some(prev));
    }

    pub fn select_first(&mut self) {
        self.select(Some(0));
    }

    pub fn select_last(&mut self) {
        self.select(self.len.checked_sub(1));
    }

    pub fn page_down(&mut self) {
        let i = self.selected.map_or(0, |i| i + self.page);
        self.select(Some(i.min(self.len.saturating_sub(1))));
    }

    pub fn page_up(&mut self) {
        let i = self.selected.map_or(0, |i| i.saturating_sub(self.page));
        self.select(Some(i));
    }
}

/// A virtualised list: only visible rows are built. `render` receives the
/// visible range. Every row must have the same height.
pub fn virtual_list<E: IntoElement>(
    id: impl Into<ElementId>,
    state: &ListState,
    render: impl 'static + Fn(Range<usize>, &mut Window, &mut App) -> Vec<E>,
) -> UniformList {
    uniform_list(id, state.len(), render).track_scroll(&state.scroll)
}

/// The standard look of a list row: full width, hover fill, and when
/// selected a rounded accent-tinted fill (plus an accent bar in themes that
/// ask for one).
///
/// Rows of a [`virtual_list`] are laid out at their content width unless
/// they ask for the full width, so this sets `w_full()`: without it, rows
/// hug their content and nothing lines up from one row to the next.
pub fn list_row(id: impl Into<ElementId>, selected: bool, cx: &App) -> Stateful<Div> {
    let t = cx.theme();
    let c = &t.colors;
    let hover = c.subtle_hover;
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_selected(selected)
        .relative()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(t.spacing.m)
        .h(t.spacing.row_height)
        .px(t.spacing.m)
        .rounded(t.radius.medium)
        .cursor_pointer()
        .when(selected, |el| el.bg(c.accent_subtle))
        .when(selected && t.effects.selection_bar, |el| {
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
        .when(!selected, |el| el.hover(move |s| s.bg(hover)))
}

/// A hairline under a [`list_row`], inset like the row's text: add it as a
/// child of every row but the last, in a list that separates its rows.
pub fn list_row_rule(cx: &App) -> Div {
    let t = cx.theme();
    div()
        .absolute()
        .left(t.spacing.m)
        .right(t.spacing.m)
        .bottom_0()
        .h(px(1.))
        .bg(t.colors.divider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_clamps() {
        let mut s = ListState::new();
        s.set_len(3, false);
        assert_eq!(s.selected(), None);
        s.select_next();
        assert_eq!(s.selected(), Some(0));
        s.select_prev();
        assert_eq!(s.selected(), Some(0));
        s.select_last();
        assert_eq!(s.selected(), Some(2));
        s.select_next();
        assert_eq!(s.selected(), Some(2));
        s.page_up();
        assert_eq!(s.selected(), Some(0));
        s.page_down();
        assert_eq!(s.selected(), Some(2));
    }

    #[test]
    fn set_len_keeps_selection_in_range() {
        let mut s = ListState::new();
        s.set_len(10, false);
        s.select(Some(8));
        s.set_len(5, false);
        assert_eq!(s.selected(), Some(4));
        s.set_len(0, false);
        assert_eq!(s.selected(), None);
        s.set_len(4, true);
        assert_eq!(s.selected(), Some(0));
        s.select(Some(99));
        assert_eq!(s.selected(), None);
    }

    #[test]
    fn prev_from_none_selects_last() {
        let mut s = ListState::new();
        s.set_len(4, false);
        s.select_prev();
        assert_eq!(s.selected(), Some(3));
    }
}
