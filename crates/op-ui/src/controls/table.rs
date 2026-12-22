use super::list::{ListState, list_row};
use super::scrollbar::Scrollbar;
use super::{
    Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPageDown, SelectPageUp, SelectPrev,
};
use super::{focus_ring, has_visible_focus, icon};
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, Pixels, Role, SharedString,
    Window, canvas, div, prelude::*, px, uniform_list,
};
use std::cell::Cell as StdCell;
use std::cmp::Ordering;
use std::rc::Rc;

/// One table cell. Numbers sort numerically and right-align.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Text(SharedString),
    Number { value: f64, display: SharedString },
}

impl Cell {
    pub fn text(s: impl Into<SharedString>) -> Cell {
        Cell::Text(s.into())
    }

    pub fn number(value: f64, display: impl Into<SharedString>) -> Cell {
        Cell::Number {
            value,
            display: display.into(),
        }
    }

    pub fn display(&self) -> &SharedString {
        match self {
            Cell::Text(s) => s,
            Cell::Number { display, .. } => display,
        }
    }

    /// Numbers before text; text compares case-insensitively.
    fn cmp(&self, other: &Cell) -> Ordering {
        match (self, other) {
            (Cell::Number { value: a, .. }, Cell::Number { value: b, .. }) => a.total_cmp(b),
            (Cell::Number { .. }, Cell::Text(_)) => Ordering::Less,
            (Cell::Text(_), Cell::Number { .. }) => Ordering::Greater,
            (Cell::Text(a), Cell::Text(b)) => a
                .chars()
                .flat_map(char::to_lowercase)
                .cmp(b.chars().flat_map(char::to_lowercase)),
        }
    }
}

/// Column width.
///
/// Header and rows lay their columns out with the same flex rules against
/// the same width, so a column's cells always line up under its header.
/// When the table is narrower than its columns, fixed columns shrink in
/// proportion to their width (down to [`MIN_FIXED_WIDTH`]) while fill
/// columns keep [`MIN_FILL_WIDTH`]; past that, cells clip with an ellipsis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColumnWidth {
    /// This width, shrinking only when the table is too narrow.
    Fixed(Pixels),
    /// Takes the remaining width (shared equally with other fill columns),
    /// on top of what its own longest text needs. When another column
    /// [takes the slack](Column::takes_slack) it keeps to its own text.
    Fill,
    /// Shares the remaining width in proportion to the weight: a column
    /// weighted 2 gets twice the share of a `Fill` column.
    Proportional(f32),
    /// As wide as its longest cell (or its title), up to `max`: a column
    /// of short values takes only the room it needs and a long one is not
    /// cut while the fill column next to it stands half empty. The width
    /// is worked out from the text's length when the rows are set, not
    /// measured, so it is a little generous.
    Content { max: Pixels },
}

/// The narrowest a fixed column shrinks to.
pub const MIN_FIXED_WIDTH: Pixels = px(56.);
/// The narrowest a fill or proportional column shrinks to.
pub const MIN_FILL_WIDTH: Pixels = px(96.);
/// The most a fill column insists on for its own text before the content
/// columns next to it are cut.
pub const FILL_KEEP_WIDTH: Pixels = px(340.);
/// How much more readily a [`Column::yields_first`] column shrinks.
const YIELD_SHRINK: f32 = 50.;
/// What a fill column keeps when another column
/// [takes the slack](Column::takes_slack): room for a typical name, which
/// it gives up last. With width to spare it grows from there to what its
/// longest text needs (to [`FILL_KEEP_WIDTH`]) while the slack-taker gets
/// the rest.
const SHARED_KEEP_WIDTH: Pixels = px(260.);
/// What a character really takes, in ems, where [`content_width`] allows
/// 0.6: the least a column of short values (a size, a state) shrinks to in
/// a table with a slack-taker, which only takes back what the estimate
/// allowed too much.
const TIGHT_EM: f32 = 0.52;

/// Which columns hold numbers. A column with any [`Cell::Number`] is
/// numeric: its header and every cell in it (including text placeholders
/// such as "-") are right-aligned, so digits line up.
pub fn numeric_columns(columns: usize, rows: &[Vec<Cell>]) -> Vec<bool> {
    (0..columns)
        .map(|i| {
            rows.iter()
                .any(|r| matches!(r.get(i), Some(Cell::Number { .. })))
        })
        .collect()
}

/// A table column.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub title: SharedString,
    pub width: ColumnWidth,
    pub sortable: bool,
    /// Gives up its width before the other columns do when the table is
    /// too narrow for all of them.
    pub yields: bool,
    /// Takes the width the table has to spare (a content column).
    pub grows: bool,
}

impl Column {
    pub fn fill(title: impl Into<SharedString>) -> Column {
        Column {
            title: title.into(),
            width: ColumnWidth::Fill,
            sortable: true,
            yields: false,
            grows: false,
        }
    }

    pub fn fixed(title: impl Into<SharedString>, width: Pixels) -> Column {
        Column {
            title: title.into(),
            width: ColumnWidth::Fixed(width),
            sortable: true,
            yields: false,
            grows: false,
        }
    }

    /// A column as wide as its content, up to `max`.
    pub fn content(title: impl Into<SharedString>, max: Pixels) -> Column {
        Column {
            title: title.into(),
            width: ColumnWidth::Content { max },
            sortable: true,
            yields: false,
            grows: false,
        }
    }

    /// A column taking `weight` shares of the remaining width.
    pub fn proportional(title: impl Into<SharedString>, weight: f32) -> Column {
        Column {
            title: title.into(),
            width: ColumnWidth::Proportional(weight),
            sortable: true,
            yields: false,
            grows: false,
        }
    }

    /// When the table is too narrow, this column is cut first (and the
    /// others only once it is down to its least width): for the column
    /// whose text matters least, next to a name that should stay whole.
    pub fn yields_first(mut self) -> Column {
        self.yields = true;
        self
    }

    /// Gives this content column the width the table has to spare, in
    /// place of the fill column: for a table whose fill column (a name)
    /// should stay about as wide as its text while a second text column
    /// uses the room. Combine it with [`Column::yields_first`] and, when
    /// the table is too narrow, this column is cut while the fill column
    /// keeps room for a typical name and the columns of short values keep
    /// what their text takes.
    pub fn takes_slack(mut self) -> Column {
        self.grows = true;
        self
    }

    /// Makes the column not sortable: its header does not react to clicks.
    pub fn unsortable(mut self) -> Column {
        self.sortable = false;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

/// The display order of `rows` sorted by column `col`. Stable: equal rows
/// keep their original order, in both directions.
pub fn sort_order(rows: &[Vec<Cell>], col: usize, dir: SortDirection) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|&a, &b| {
        let (ca, cb) = (rows[a].get(col), rows[b].get(col));
        let o = match (ca, cb) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        match dir {
            SortDirection::Ascending => o,
            SortDirection::Descending => o.reverse(),
        }
    });
    order
}

/// Emitted by [`Table`]. Row indices are indices into the data given to the
/// table, not display positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableEvent {
    SelectionChanged(Option<usize>),
    /// Enter or double-click.
    Activated(usize),
}

/// A sortable, virtualised table. Click a header (or focus it and press
/// Enter) to sort; click again to reverse. Up/Down/Home/End/PageUp/PageDown
/// move the selection; Enter activates.
///
/// Sorting runs on the UI thread; it is fine for tens of thousands of rows.
/// Larger data should be sorted off-thread and passed in with `set_rows`.
pub struct Table {
    focus: FocusHandle,
    label: SharedString,
    columns: Vec<Column>,
    rows: Vec<Vec<Cell>>,
    order: Vec<usize>,
    sort: Option<(usize, SortDirection)>,
    list: ListState,
    /// Per column: right-align (see [`numeric_columns`]).
    numeric: Vec<bool>,
    /// Shown in the body when there are no rows.
    empty: Option<SharedString>,
    /// Per column: the most characters in its title or any cell (for
    /// [`ColumnWidth::Content`]).
    chars: Vec<usize>,
    /// Which columns hold nothing but digits and their separators.
    digits: Vec<bool>,
    /// How wide a digit of the table's font is, measured when it renders.
    digit: Option<Pixels>,
    /// Drawn inside a card the page supplies: no surface of its own.
    embedded: bool,
    /// The height the body had in the last frame, to end it on a whole row.
    body_height: Rc<StdCell<Option<Pixels>>>,
}

/// The most characters in each column's title or cells. The title counts
/// with room for its sort arrow.
fn content_chars(columns: &[Column], rows: &[Vec<Cell>]) -> Vec<usize> {
    columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let title = col.title.chars().count() + 3;
            rows.iter()
                .filter_map(|r| r.get(i))
                .map(|c| c.display().chars().count())
                .fold(title, usize::max)
        })
        .collect()
}

/// Which columns hold only digits and what separates them (a version, a
/// date, a count): text whose width is known from the width of one digit,
/// since no separator is wider than a digit. A column without any text is
/// not one.
fn digit_columns(columns: usize, rows: &[Vec<Cell>]) -> Vec<bool> {
    (0..columns)
        .map(|i| {
            let mut any = false;
            let all = rows.iter().filter_map(|r| r.get(i)).all(|c| {
                let text = c.display();
                any |= !text.is_empty();
                text.chars().all(|ch| {
                    ch.is_ascii_digit() || matches!(ch, '.' | ',' | '-' | ':' | '/' | ' ')
                })
            });
            all && any
        })
        .collect()
}

/// How much of the body's height is left over after a whole number of
/// rows: what to keep empty at the bottom so no row is cut in half.
/// Nothing when not even one row fits.
pub fn row_slack(body: Pixels, inset: Pixels, row: Pixels) -> Pixels {
    let free = f32::from(body - inset * 2.);
    let row = f32::from(row);
    if row <= 0.0 || free < row {
        return px(0.);
    }
    px(free % row)
}

impl EventEmitter<TableEvent> for Table {}

impl Focusable for Table {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Table {
    pub fn new(
        label: impl Into<SharedString>,
        columns: Vec<Column>,
        cx: &mut Context<Self>,
    ) -> Table {
        let numeric = vec![false; columns.len()];
        let chars = content_chars(&columns, &[]);
        let digits = vec![false; columns.len()];
        Table {
            chars,
            digits,
            digit: None,
            embedded: false,
            body_height: Rc::default(),
            focus: cx.focus_handle().tab_stop(true),
            label: label.into(),
            columns,
            rows: Vec::new(),
            order: Vec::new(),
            sort: None,
            list: ListState::new(),
            numeric,
            empty: None,
        }
    }

    /// The text shown in the body when there are no rows, e.g. "No apps
    /// match the filter". Without one, an empty table is just empty.
    pub fn set_empty_message(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.empty = Some(text.into());
        cx.notify();
    }

    /// Draws the table without a surface, border or shadow of its own, for
    /// a page that puts it in a card together with a toolbar.
    ///
    /// An embedded table does not pad itself to end on a whole row: the
    /// page leaves [`slack`](Self::slack) free below the card instead, in
    /// a container whose own height does not depend on it, so the card
    /// ends right under the last row.
    pub fn set_embedded(&mut self, embedded: bool, cx: &mut Context<Self>) {
        self.embedded = embedded;
        cx.notify();
    }

    /// The height left over under the last whole row, from the last
    /// frame's measurement (zero until the table was drawn once).
    pub fn slack(&self, cx: &App) -> Pixels {
        let t = cx.theme();
        match self.body_height.get() {
            Some(h) if !self.order.is_empty() => row_slack(h, t.spacing.xs, t.spacing.row_height),
            _ => px(0.),
        }
    }

    /// Replaces the data, keeping the current sort.
    pub fn set_rows(&mut self, rows: Vec<Vec<Cell>>, cx: &mut Context<Self>) {
        self.rows = rows;
        self.numeric = numeric_columns(self.columns.len(), &self.rows);
        self.chars = content_chars(&self.columns, &self.rows);
        self.digits = digit_columns(self.columns.len(), &self.rows);
        self.resort();
        self.list.set_len(self.rows.len(), false);
        cx.notify();
    }

    pub fn rows(&self) -> &[Vec<Cell>] {
        &self.rows
    }

    pub fn sort(&self) -> Option<(usize, SortDirection)> {
        self.sort
    }

    /// The data index of the selected row.
    pub fn selected_row(&self) -> Option<usize> {
        self.list.selected().map(|i| self.order[i])
    }

    /// Sorts by `col`; sorting by the same column again reverses.
    pub fn sort_by(&mut self, col: usize, cx: &mut Context<Self>) {
        if !self.columns.get(col).is_some_and(|c| c.sortable) {
            return;
        }
        let keep = self.selected_row();
        let dir = match self.sort {
            Some((c, SortDirection::Ascending)) if c == col => SortDirection::Descending,
            _ => SortDirection::Ascending,
        };
        self.sort = Some((col, dir));
        self.resort();
        if let Some(row) = keep {
            let pos = self.order.iter().position(|&r| r == row);
            self.list.select(pos);
        }
        cx.notify();
    }

    fn resort(&mut self) {
        self.order = match self.sort {
            Some((col, dir)) => sort_order(&self.rows, col, dir),
            None => (0..self.rows.len()).collect(),
        };
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        cx.emit(TableEvent::SelectionChanged(self.selected_row()));
        cx.notify();
    }

    fn render_row(&self, pos: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let row = self.order[pos];
        let selected = self.list.selected() == Some(pos);
        let cells = &self.rows[row];
        let last = pos + 1 == self.order.len();
        let slack_taken = self.columns.iter().any(|c| c.grows);
        // Rows sit inside the body's `xs` inset with `row_pad` of their
        // own; the header uses the same total inset. No gap between
        // cells: the spacing is each cell's own padding, as in the header.
        list_row(("row", pos), selected, cx)
            .debug_selector(|| format!("table-row-{pos}"))
            .gap_0()
            .px(row_pad(&t))
            .rounded(t.radius.medium)
            // A rule under every row but the last. It is drawn over the
            // row's last pixel, so every row keeps the same height.
            .when(!last, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(row_pad(&t) + t.spacing.s)
                        .right(row_pad(&t) + t.spacing.s)
                        .bottom_0()
                        .h(px(1.))
                        .bg(t.colors.divider),
                )
            })
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.list.select(Some(pos));
                this.moved(cx);
                if e.click_count() >= 2 {
                    cx.emit(TableEvent::Activated(row));
                }
            }))
            .children(self.columns.iter().enumerate().map(|(i, col)| {
                let text = cells
                    .get(i)
                    .map(|c| c.display().clone())
                    .unwrap_or_default();
                let numeric = self.numeric.get(i).copied().unwrap_or(false);
                let chars = self.chars.get(i).copied().unwrap_or(0);
                let digit = self.digit.filter(|_| self.digits.get(i) == Some(&true));
                column_box(col, numeric, chars, digit, slack_taken, &t)
                    .debug_selector(|| format!("table-cell-{pos}-{i}"))
                    .child(div().min_w_0().truncate().child(text))
            }))
    }
}

/// A row's own side padding. With the body's `xs` inset and a cell's `s`
/// padding it adds up to `l`, the padding of a card: the first column's
/// text starts where the text of a card (or of a toolbar above the table)
/// starts.
fn row_pad(t: &crate::Theme) -> Pixels {
    (t.spacing.l - t.spacing.xs - t.spacing.s).max(px(0.))
}

/// The width of a content-sized column holding at most `chars` characters:
/// 0.6 em a character (wider than the average of the UI font, so text is
/// not cut) plus the cell's padding.
fn content_width(chars: usize, max: Pixels, t: &crate::Theme) -> Pixels {
    let w = t.font.body * (chars as f32 * 0.6) + t.spacing.s * 2.;
    w.max(MIN_FIXED_WIDTH).min(max.max(MIN_FIXED_WIDTH))
}

/// [`content_width`] without its allowance: what the text takes.
fn tight_width(chars: usize, max: Pixels, t: &crate::Theme) -> Pixels {
    let w = t.font.body * (chars as f32 * TIGHT_EM) + t.spacing.s * 2.;
    w.max(MIN_FIXED_WIDTH).min(max.max(MIN_FIXED_WIDTH))
}

/// The width of a column of digits (see [`digit_columns`]) whose longest
/// text has `chars` characters, `digit` being the width of one digit: as
/// wide as that text and no wider, or as wide as its title needs.
fn digit_width(col: &Column, chars: usize, digit: Pixels, max: Pixels, t: &crate::Theme) -> Pixels {
    let title = col.title.chars().count() + 3;
    let text = if chars > title {
        digit * chars as f32
    } else {
        px(0.)
    };
    let w = text.max(t.font.body * (title as f32 * 0.6)) + t.spacing.s * 2.;
    w.max(MIN_FIXED_WIDTH).min(max.max(MIN_FIXED_WIDTH))
}

/// The width of one digit in the font and size the table's rows use (the
/// theme's, whatever is on the text style stack while the table renders),
/// kept within what fonts have: narrower than 0.5 em or wider than 0.62 em
/// is not a digit.
fn digit_advance(window: &Window, t: &crate::Theme) -> Option<Pixels> {
    let system = window.text_system();
    let font = system.resolve_font(&gpui::font(t.font.family.clone()));
    let body = t.font.body;
    system
        .ch_advance(font, body)
        .ok()
        .map(|d| d.max(body * 0.5).min(body * 0.62))
}

/// One column's box, identical in the header and every row: the same flex
/// rules against the same width give the same x and width.
///
/// `slack_taken`: another column [takes the slack](Column::takes_slack),
/// so a fill column does not grow.
///
/// `digit`: the width of one digit, for a column of digits only.
fn column_box(
    col: &Column,
    numeric: bool,
    chars: usize,
    digit: Option<Pixels>,
    slack_taken: bool,
    t: &crate::Theme,
) -> gpui::Div {
    let el = div()
        .flex()
        .items_center()
        .min_w_0()
        .overflow_hidden()
        .px(t.spacing.s)
        .when(numeric, |el| el.justify_end());
    match col.width {
        ColumnWidth::Fixed(w) => {
            el.flex_grow_0()
                .flex_shrink_1()
                .flex_basis(w)
                .min_w(if w < MIN_FIXED_WIDTH {
                    w
                } else {
                    MIN_FIXED_WIDTH
                })
        }
        ColumnWidth::Content { max } => {
            // Digits are measured, other text is estimated.
            let (basis, tight) = match digit {
                Some(d) => {
                    let w = digit_width(col, chars, d, max, t);
                    (w, w)
                }
                None => (content_width(chars, max, t), tight_width(chars, max, t)),
            };
            let mut el = el
                .flex_shrink_1()
                .flex_basis(basis)
                .min_w(if col.yields || col.grows {
                    MIN_FILL_WIDTH
                } else if slack_taken {
                    tight
                } else {
                    MIN_FIXED_WIDTH
                });
            el = if col.grows {
                el.flex_grow_1()
            } else {
                el.flex_grow_0()
            };
            if col.yields {
                // Far more willing to shrink than its neighbours, so it
                // takes (nearly) all of a shortage until it is at its
                // least width.
                el.style().flex_shrink = Some(YIELD_SHRINK);
            }
            el
        }
        // The fill column takes what is left, starting from what its own
        // longest text needs (up to a limit), and is the last to give
        // width up: the content columns are cut before a name is.
        ColumnWidth::Fill => {
            let keep = content_width(chars, FILL_KEEP_WIDTH, t).max(MIN_FILL_WIDTH);
            let mut el = el.flex_grow_1().min_w(MIN_FILL_WIDTH);
            if slack_taken {
                // Room for a typical name, which it keeps while the
                // slack-taker yields; spare width goes to its longest
                // text (never past it).
                el = el
                    .flex_shrink_1()
                    .flex_basis(content_width(chars, SHARED_KEEP_WIDTH, t).max(MIN_FILL_WIDTH))
                    .max_w(keep);
            } else {
                el = el.flex_basis(keep);
                el.style().flex_shrink = Some(1. / YIELD_SHRINK);
            }
            el
        }
        ColumnWidth::Proportional(weight) => el
            .flex_grow(weight.max(0.01))
            .flex_shrink_0()
            .flex_basis(px(0.))
            .min_w(MIN_FILL_WIDTH),
    }
}

impl Render for Table {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let ring = has_visible_focus(&self.focus, window);
        let slack_taken = self.columns.iter().any(|c| c.grows);
        // Rows are built after this, from the same measure.
        self.digit = digit_advance(window, &t);
        // The body insets rows by `xs` and each row pads by `row_pad`, so
        // the header pads by both: header cells start where row cells start.
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(t.spacing.row_height)
            .px(t.spacing.xs + row_pad(&t))
            .text_size(t.font.caption)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(c.text_muted)
            .children(self.columns.iter().enumerate().map(|(i, col)| {
                let sorted = self.sort.filter(|(sc, _)| *sc == i).map(|(_, d)| d);
                let hover = c.subtle_hover;
                let numeric = self.numeric.get(i).copied().unwrap_or(false);
                let arrow = sorted.map(|d| {
                    if d == SortDirection::Ascending {
                        icons::SORT_UP
                    } else {
                        icons::SORT_DOWN
                    }
                });
                let caption = t.font.caption;
                let chars = self.chars.get(i).copied().unwrap_or(0);
                let digit = self.digit.filter(|_| self.digits.get(i) == Some(&true));
                column_box(col, numeric, chars, digit, slack_taken, &t)
                    .debug_selector(|| format!("table-header-{i}"))
                    .child(
                        // The hover pad hangs into the cell padding (negative
                        // margin), so the title stays in line with the cells.
                        div()
                            .id(("header", i))
                            .role(Role::ColumnHeader)
                            .aria_label(col.title.clone())
                            .flex()
                            .items_center()
                            .min_w_0()
                            .gap(t.spacing.xs)
                            .mx(-t.spacing.xs)
                            .px(t.spacing.xs)
                            .rounded(t.radius.small)
                            .when(col.sortable, |el| {
                                el.cursor_pointer().hover(move |s| s.bg(hover)).on_click(
                                    cx.listener(move |this, _, _, cx| this.sort_by(i, cx)),
                                )
                            })
                            // A numeric column's arrow goes before the title, so
                            // the title's right edge stays over the numbers.
                            .when_some(arrow.filter(|_| numeric), |el, g| {
                                el.child(icon(g, cx).text_size(caption).line_height(caption))
                            })
                            .child(div().min_w_0().truncate().child(col.title.clone()))
                            .when_some(arrow.filter(|_| !numeric), |el, g| {
                                el.child(icon(g, cx).text_size(caption).line_height(caption))
                            }),
                    )
            }));
        let count = self.order.len();
        let body = if count == 0 {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p(t.spacing.l)
                .text_color(c.text_muted)
                .children(self.empty.clone())
                .into_any_element()
        } else {
            uniform_list(
                "rows",
                count,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|pos| this.render_row(pos, cx).into_any_element())
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.list.scroll_handle())
            .flex_1()
            .w_full()
            .px(t.spacing.xs)
            .py(t.spacing.xs)
            .into_any_element()
        };
        // The body ends on a whole row: whatever height is left over after
        // the rows that fit stays empty below the list. The height is the
        // last frame's; when it changes (the window was resized) the table
        // is drawn once more, and then it is settled.
        let slack = self.slack(cx);
        // Embedded, the page keeps the slack free outside the card, so the
        // height there is to share is this body's plus that.
        let (inside, outside) = if self.embedded {
            (px(0.), slack)
        } else {
            (slack, px(0.))
        };
        let measured = self.body_height.clone();
        let entity = cx.entity_id();
        let body = div()
            .debug_selector(|| "table-body".into())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .pb(inside)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let h = bounds.size.height + outside;
                        let changed = measured.get().is_none_or(|was| (was - h).abs() > px(0.5));
                        if changed {
                            measured.set(Some(h));
                            cx.defer(move |cx| cx.notify(entity));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(body);
        let embedded = self.embedded;
        div()
            .id("table")
            .key_context("List")
            .track_focus(&self.focus)
            .role(Role::Table)
            .aria_label(self.label.clone())
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .when(!embedded, |el| {
                el.rounded(t.radius.large)
                    .bg(c.surface)
                    .border_1()
                    .border_color(c.border)
                    .shadow(t.card_shadow())
            })
            .text_color(c.text)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.list.select_next();
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                this.list.select_prev();
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| {
                this.list.select_first();
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                this.list.select_last();
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                this.list.page_up();
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                this.list.page_down();
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if let Some(row) = this.selected_row() {
                    cx.emit(TableEvent::Activated(row));
                }
            }))
            .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                this.list.select(None);
                this.moved(cx);
            }))
            .child(header)
            // The rule under the header, inset like a card's dividers.
            .child(div().flex_none().h(px(1.)).mx(t.spacing.l).bg(c.divider))
            .child(body)
            .when(count > 0, |el| {
                el.child(
                    Scrollbar::uniform("table-bar", self.list.scroll_handle()).visible_at_rest(),
                )
            })
            .when(ring, |el| {
                if embedded {
                    // Inside a card the ring is drawn inside the table, so
                    // it does not run over the toolbar or out of the card.
                    el.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .bottom(px(4.))
                            .left(px(4.))
                            .right(px(4.))
                            .child(focus_ring(t.radius.medium, cx)),
                    )
                } else {
                    el.child(focus_ring(t.radius.large, cx))
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_ends_on_a_whole_row() {
        // 4 px inset above and below, 36 px rows.
        let slack = |h: f32| row_slack(px(h), px(4.), px(36.));
        assert_eq!(slack(8. + 36. * 5.), px(0.));
        assert_eq!(slack(8. + 36. * 5. + 20.), px(20.));
        assert_eq!(slack(8. + 36. * 5. + 35.5), px(35.5));
        // Less than one row: nothing to round to.
        assert_eq!(slack(30.), px(0.));
        assert_eq!(slack(0.), px(0.));
        // Whatever the height, the rows that are left fit exactly.
        for h in [120., 333., 419.5, 420., 700.] {
            let rows = (h - f32::from(slack(h)) - 8.) / 36.;
            assert!((rows - rows.round()).abs() < 1e-3, "{h}: {rows} rows");
        }
    }

    #[test]
    fn content_columns_follow_their_longest_text() {
        let columns = vec![
            Column::fill("Name"),
            Column::content("Version", px(200.)),
            Column::content("Publisher", px(120.)),
        ];
        let rows = vec![
            vec![Cell::text("a"), Cell::text("1.0"), Cell::text("x")],
            vec![
                Cell::text("b"),
                Cell::text("10.0.19041.3636"),
                Cell::text("A publisher with a very long name indeed"),
            ],
        ];
        // The title (with room for its arrow) when the cells are shorter.
        assert_eq!(content_chars(&columns, &[]), vec![7, 10, 12]);
        assert_eq!(content_chars(&columns, &rows), vec![7, 15, 40]);
        let t = crate::Theme::glass(false);
        let w = |chars| content_width(chars, px(200.), &t);
        assert!(w(15) > w(10), "a longer cell widens the column");
        assert_eq!(w(400), px(200.), "up to the column's limit");
        assert_eq!(w(0), MIN_FIXED_WIDTH, "and never narrower than a fixed one");
        // The fill column keeps room for its own longest text, to a limit.
        let keep = |chars| content_width(chars, FILL_KEEP_WIDTH, &t).max(MIN_FILL_WIDTH);
        assert!(keep(30) > keep(10));
        assert_eq!(keep(400), FILL_KEEP_WIDTH);
        assert_eq!(keep(1), MIN_FILL_WIDTH);
    }

    #[test]
    fn a_column_of_digits_is_as_wide_as_its_text() {
        let rows = vec![
            vec![
                Cell::text("Name"),
                Cell::text("10.0.19041.3636"),
                Cell::text(""),
            ],
            vec![Cell::text("b2"), Cell::text("2026-12-15"), Cell::text("")],
            vec![Cell::text("12"), Cell::text(""), Cell::text("")],
        ];
        // Text is not digits; a column without any text is not either.
        assert_eq!(digit_columns(3, &rows), vec![false, true, false]);
        assert_eq!(digit_columns(2, &[]), vec![false, false]);

        let t = crate::Theme::glass(false);
        let col = Column::content("Version", px(200.));
        let digit = t.font.body * 0.54;
        // Fifteen digits take fifteen digit widths and the cell's padding:
        // less than the estimate for text of that length allows.
        let w = digit_width(&col, 15, digit, px(200.), &t);
        assert_eq!(w, digit * 15. + t.spacing.s * 2.);
        assert!(w < content_width(15, px(200.), &t));
        // Short values: the title (with room for its arrow) decides.
        assert_eq!(
            digit_width(&col, 3, digit, px(200.), &t),
            content_width(10, px(200.), &t)
        );
        // And the column's limit holds.
        assert_eq!(digit_width(&col, 80, digit, px(200.), &t), px(200.));
    }

    fn rows() -> Vec<Vec<Cell>> {
        vec![
            vec![Cell::text("beta"), Cell::number(2.0, "2")],
            vec![Cell::text("Alpha"), Cell::number(10.0, "10")],
            vec![Cell::text("gamma"), Cell::number(2.0, "2")],
        ]
    }

    #[test]
    fn text_sorts_case_insensitively() {
        assert_eq!(sort_order(&rows(), 0, SortDirection::Ascending), [1, 0, 2]);
        assert_eq!(sort_order(&rows(), 0, SortDirection::Descending), [2, 0, 1]);
    }

    #[test]
    fn numbers_sort_numerically_and_stably() {
        // "10" > "2" numerically; rows 0 and 2 tie and keep their order.
        assert_eq!(sort_order(&rows(), 1, SortDirection::Ascending), [0, 2, 1]);
        assert_eq!(sort_order(&rows(), 1, SortDirection::Descending), [1, 0, 2]);
    }

    #[test]
    fn a_column_with_any_number_is_numeric() {
        let r = vec![
            vec![Cell::text("a"), Cell::text("-")],
            vec![Cell::text("b"), Cell::number(1.0, "1 MB")],
        ];
        assert_eq!(numeric_columns(3, &r), [false, true, false]);
        assert_eq!(numeric_columns(2, &[]), [false, false]);
    }

    #[test]
    fn missing_cells_sort_last() {
        let r = vec![vec![], vec![Cell::text("a")]];
        assert_eq!(sort_order(&r, 0, SortDirection::Ascending), [1, 0]);
    }
}
