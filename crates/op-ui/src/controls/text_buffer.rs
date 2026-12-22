//! Single-line text editing state, free of GPUI so it is unit-testable.
//!
//! Offsets are UTF-8 byte offsets into `text`, always on grapheme
//! boundaries. The platform IME speaks UTF-16; the `*_utf16` helpers convert.

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// Text, selection and IME composition range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextBuffer {
    text: String,
    /// The selection; empty means a caret at `selection.start`.
    selection: Range<usize>,
    /// True if the caret is at the start of the selection.
    reversed: bool,
    /// IME composition in progress.
    marked: Option<Range<usize>>,
    max_len: Option<usize>,
}

impl TextBuffer {
    pub fn new(text: impl Into<String>) -> TextBuffer {
        let text = text.into();
        let end = text.len();
        TextBuffer {
            text,
            selection: end..end,
            ..Default::default()
        }
    }

    /// Limits the text to `max` bytes; longer inserts are truncated.
    pub fn with_max_len(mut self, max: usize) -> TextBuffer {
        self.max_len = Some(max);
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    pub fn is_reversed(&self) -> bool {
        self.reversed
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// Where the caret is drawn.
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection.clone()]
    }

    /// Replaces all text and puts the caret at the end.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        let end = self.text.len();
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
    }

    fn clamp(&self, offset: usize) -> usize {
        let mut o = offset.min(self.text.len());
        while !self.text.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    /// Moves the caret, collapsing the selection.
    pub fn move_to(&mut self, offset: usize) {
        let o = self.clamp(offset);
        self.selection = o..o;
        self.reversed = false;
    }

    /// Extends the selection so the caret lands on `offset`.
    pub fn select_to(&mut self, offset: usize) {
        let o = self.clamp(offset);
        if self.reversed {
            self.selection.start = o;
        } else {
            self.selection.end = o;
        }
        if self.selection.end < self.selection.start {
            self.reversed = !self.reversed;
            self.selection = self.selection.end..self.selection.start;
        }
    }

    pub fn select_all(&mut self) {
        self.selection = 0..self.text.len();
        self.reversed = false;
    }

    /// The grapheme boundary before `offset`.
    pub fn prev_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(i, _)| (i < offset).then_some(i))
            .unwrap_or(0)
    }

    /// The grapheme boundary after `offset`.
    pub fn next_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(i, _)| (i > offset).then_some(i))
            .unwrap_or(self.text.len())
    }

    /// Start of the word at or before `offset` (Ctrl+Left).
    pub fn prev_word(&self, offset: usize) -> usize {
        self.text
            .unicode_word_indices()
            .rev()
            .map(|(i, _)| i)
            .find(|&i| i < offset)
            .unwrap_or(0)
    }

    /// End of the word at or after `offset` (Ctrl+Right).
    pub fn next_word(&self, offset: usize) -> usize {
        self.text
            .unicode_word_indices()
            .map(|(i, w)| i + w.len())
            .find(|&end| end > offset)
            .unwrap_or(self.text.len())
    }

    /// The word around `offset` (double-click).
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        self.text
            .unicode_word_indices()
            .map(|(i, w)| i..i + w.len())
            .find(|r| r.start <= offset && offset <= r.end)
            .unwrap_or(offset..offset)
    }

    pub fn left(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.prev_boundary(self.cursor()));
        } else {
            self.move_to(self.selection.start);
        }
    }

    pub fn right(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.next_boundary(self.cursor()));
        } else {
            self.move_to(self.selection.end);
        }
    }

    /// Replaces `range` (default: the marked range, else the selection) with
    /// `new`. Newlines become spaces (single line). Returns true if the text
    /// changed.
    pub fn replace(&mut self, range: Option<Range<usize>>, new: &str) -> bool {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let range = self.clamp(range.start)..self.clamp(range.end);
        let mut new = new.replace(['\r', '\n'], " ");
        if let Some(max) = self.max_len {
            let room = max.saturating_sub(self.text.len() - range.len());
            if new.len() > room {
                let mut cut = room;
                while !new.is_char_boundary(cut) {
                    cut -= 1;
                }
                new.truncate(cut);
            }
        }
        let changed = self.text[range.clone()] != new;
        self.text.replace_range(range.clone(), &new);
        let caret = range.start + new.len();
        self.selection = caret..caret;
        self.reversed = false;
        self.marked = None;
        changed
    }

    /// Like [`Self::replace`] but marks the inserted text as an IME
    /// composition and sets the selection inside it (`sel` is relative to
    /// the inserted text, in bytes).
    pub fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        new: &str,
        sel: Option<Range<usize>>,
    ) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let range = self.clamp(range.start)..self.clamp(range.end);
        self.text.replace_range(range.clone(), new);
        self.marked = (!new.is_empty()).then(|| range.start..range.start + new.len());
        let sel = sel
            .map(|s| range.start + s.start.min(new.len())..range.start + s.end.min(new.len()))
            .unwrap_or(range.start + new.len()..range.start + new.len());
        self.selection = self.clamp(sel.start)..self.clamp(sel.end);
        self.reversed = false;
    }

    pub fn unmark(&mut self) {
        self.marked = None;
    }

    /// Backspace: deletes the selection or the grapheme before the caret.
    /// Returns false if there was nothing to delete.
    pub fn backspace(&mut self) -> bool {
        if self.selection.is_empty() {
            let prev = self.prev_boundary(self.cursor());
            if prev == self.cursor() {
                return false;
            }
            self.select_to(prev);
        }
        self.replace(None, "")
    }

    /// Delete: deletes the selection or the grapheme after the caret.
    pub fn delete(&mut self) -> bool {
        if self.selection.is_empty() {
            let next = self.next_boundary(self.cursor());
            if next == self.cursor() {
                return false;
            }
            self.select_to(next);
        }
        self.replace(None, "")
    }

    /// Ctrl+Backspace.
    pub fn delete_word_left(&mut self) -> bool {
        if self.selection.is_empty() {
            let to = self.prev_word(self.cursor());
            self.select_to(to);
        }
        self.replace(None, "")
    }

    /// Ctrl+Delete.
    pub fn delete_word_right(&mut self) -> bool {
        if self.selection.is_empty() {
            let to = self.next_word(self.cursor());
            self.select_to(to);
        }
        self.replace(None, "")
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..self.clamp(offset)].encode_utf16().count()
    }

    pub fn offset_from_utf16(&self, utf16: usize) -> usize {
        let mut units = 0;
        for (i, ch) in self.text.char_indices() {
            if units >= utf16 {
                return i;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }

    pub fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(r.start)..self.offset_to_utf16(r.end)
    }

    pub fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(r.start)..self.offset_from_utf16(r.end)
    }

    /// Sets the selection from a UTF-16 range (IME).
    pub fn set_selection_utf16(&mut self, r: &Range<usize>) {
        self.selection = self.range_from_utf16(r);
        self.reversed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_and_caret() {
        let mut b = TextBuffer::default();
        b.replace(None, "hello");
        assert_eq!(b.text(), "hello");
        assert_eq!(b.cursor(), 5);
        b.left();
        b.replace(None, "!");
        assert_eq!(b.text(), "hell!o");
    }

    #[test]
    fn selection_extends_both_ways() {
        let mut b = TextBuffer::new("abcdef");
        b.move_to(3);
        b.select_to(5);
        assert_eq!(b.selected_text(), "de");
        b.select_to(1);
        assert_eq!(b.selected_text(), "bc");
        assert!(b.is_reversed());
        assert_eq!(b.cursor(), 1);
        b.right();
        assert_eq!(b.cursor(), 3);
    }

    #[test]
    fn graphemes_are_atomic() {
        let mut b = TextBuffer::new("ae\u{301}b"); // e + combining acute
        b.move_to(1);
        b.right();
        assert_eq!(b.cursor(), 4);
        b.backspace();
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn word_motion() {
        let b = TextBuffer::new("set dns server");
        assert_eq!(b.next_word(0), 3);
        assert_eq!(b.next_word(3), 7);
        assert_eq!(b.prev_word(14), 8);
        assert_eq!(b.prev_word(8), 4);
        assert_eq!(b.word_at(5), 4..7);
    }

    #[test]
    fn delete_word_left() {
        let mut b = TextBuffer::new("set dns server");
        assert!(b.delete_word_left());
        assert_eq!(b.text(), "set dns ");
        assert!(b.delete_word_left());
        assert_eq!(b.text(), "set ");
    }

    #[test]
    fn backspace_at_start_is_noop() {
        let mut b = TextBuffer::new("x");
        b.move_to(0);
        assert!(!b.backspace());
        assert!(b.delete());
        assert_eq!(b.text(), "");
    }

    #[test]
    fn newlines_become_spaces_and_max_len_truncates() {
        let mut b = TextBuffer::default().with_max_len(5);
        b.replace(None, "ab\ncdef");
        assert_eq!(b.text(), "ab cd");
        b.replace(None, "z");
        assert_eq!(b.text(), "ab cd");
    }

    #[test]
    fn utf16_round_trip() {
        let b = TextBuffer::new("e🙂漢");
        assert_eq!(b.offset_to_utf16(b.text().len()), 4);
        assert_eq!(b.range_from_utf16(&(1..3)), 1..5);
        assert_eq!(b.range_to_utf16(&(1..5)), 1..3);
        assert_eq!(b.offset_from_utf16(99), b.text().len());
    }

    #[test]
    fn ime_composition() {
        let mut b = TextBuffer::new("AZ");
        b.move_to(1);
        b.replace_and_mark(None, "か", Some(3..3));
        assert_eq!(b.text(), "AかZ");
        assert_eq!(b.marked(), Some(1..4));
        b.replace_and_mark(None, "漢", None);
        assert_eq!(b.text(), "A漢Z");
        b.replace(None, "漢字");
        assert_eq!(b.text(), "A漢字Z");
        assert_eq!(b.marked(), None);
        assert_eq!(b.cursor(), 7);
    }

    #[test]
    fn select_all_then_type_replaces() {
        let mut b = TextBuffer::new("old");
        b.select_all();
        b.replace(None, "new");
        assert_eq!(b.text(), "new");
    }
}
