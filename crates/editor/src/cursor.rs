//! Multi-cursor and rectangular (column/box) selection engine.

use std::ops::{Range, RangeInclusive};

use serde::{Deserialize, Serialize};

use crate::rope::RopeBuffer;
use crate::transaction::TextEdit;

/// A single cursor or text selection defined by byte offsets into a `RopeBuffer`.
///
/// When `anchor == head`, the selection is a collapsed caret.
/// When `head < anchor`, the selection is reversed (extended backwards).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub const fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    pub const fn caret(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    pub fn len(&self) -> usize {
        self.end() - self.start()
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    pub fn range(&self) -> Range<usize> {
        self.start()..self.end()
    }
}

/// Cursor movement directions supported across all active cursors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MoveDirection {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
    WordLeft,
    WordRight,
    DocumentStart,
    DocumentEnd,
}

/// Ordered, non-overlapping collection of active cursors and selections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorSet {
    selections: Vec<Selection>,
    primary_index: usize,
}

impl Default for CursorSet {
    fn default() -> Self {
        Self::new(0)
    }
}

impl CursorSet {
    /// Creates a `CursorSet` with a single caret at `offset`.
    pub fn new(offset: usize) -> Self {
        Self {
            selections: vec![Selection::caret(offset)],
            primary_index: 0,
        }
    }

    /// Creates a `CursorSet` from a list of selections, sorting and merging overlaps.
    pub fn from_selections(selections: Vec<Selection>) -> Self {
        if selections.is_empty() {
            return Self::new(0);
        }
        let primary_index = selections.len() - 1;
        let mut set = Self {
            selections,
            primary_index,
        };
        set.merge_overlapping();
        set
    }

    pub fn primary(&self) -> Selection {
        self.selections
            .get(self.primary_index)
            .copied()
            .unwrap_or_else(|| Selection::caret(0))
    }

    pub fn primary_index(&self) -> usize {
        self.primary_index
    }

    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    pub fn len(&self) -> usize {
        self.selections.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selections.is_empty()
    }

    /// Adds a cursor or selection, sets it as primary, and merges overlaps.
    pub fn add_cursor(&mut self, selection: Selection) {
        self.selections.push(selection);
        self.primary_index = self.selections.len() - 1;
        self.merge_overlapping();
    }

    /// Adds a collapsed caret at `offset`.
    pub fn add_caret(&mut self, offset: usize) {
        self.add_cursor(Selection::caret(offset));
    }

    /// Collapses multi-cursors down to only the primary cursor.
    pub fn clear_secondary(&mut self) {
        let p = self.primary();
        self.selections.clear();
        self.selections.push(p);
        self.primary_index = 0;
    }

    /// Builds a rectangular (box / column) selection across `lines` (0-based inclusive)
    /// and `cols` (0-based char columns inclusive).
    ///
    /// When `*cols.start() == *cols.end()`, places a vertical column of carets.
    pub fn rectangular_box_selection(
        rope: &RopeBuffer,
        lines: RangeInclusive<usize>,
        cols: RangeInclusive<usize>,
    ) -> Self {
        let max_line = rope.line_count().saturating_sub(1);
        let start_line = (*lines.start()).min(max_line);
        let end_line = (*lines.end()).min(max_line);
        let (lo_line, hi_line) = if start_line <= end_line {
            (start_line, end_line)
        } else {
            (end_line, start_line)
        };
        let start_col = *cols.start();
        let end_col = *cols.end();

        let mut selections = Vec::with_capacity(hi_line - lo_line + 1);
        for line in lo_line..=hi_line {
            let anchor = rope.line_col_to_byte(line, start_col);
            let head = rope.line_col_to_byte(line, end_col);
            selections.push(Selection::new(anchor, head));
        }

        Self::from_selections(selections)
    }

    /// Sorts selections by byte offset and merges overlapping ranges or duplicate carets.
    pub fn merge_overlapping(&mut self) {
        if self.selections.is_empty() {
            self.selections.push(Selection::caret(0));
            self.primary_index = 0;
            return;
        }
        let primary_idx = self.primary_index.min(self.selections.len() - 1);
        let mut tagged: Vec<(Selection, bool)> = self
            .selections
            .iter()
            .enumerate()
            .map(|(i, &s)| (s, i == primary_idx))
            .collect();

        tagged.sort_by_key(|(s, _)| (s.start(), s.end()));

        let mut merged: Vec<(Selection, bool)> = Vec::with_capacity(tagged.len());
        for (sel, is_primary) in tagged {
            if let Some((last, last_primary)) = merged.last_mut() {
                let overlaps = sel.start() < last.end()
                    || (last.is_empty() && sel.start() == last.start())
                    || (sel.is_empty() && sel.start() == last.end());
                if overlaps {
                    let new_start = last.start().min(sel.start());
                    let new_end = last.end().max(sel.end());
                    let reversed = if is_primary {
                        sel.is_reversed()
                    } else {
                        last.is_reversed()
                    };
                    *last = if reversed {
                        Selection::new(new_end, new_start)
                    } else {
                        Selection::new(new_start, new_end)
                    };
                    *last_primary = *last_primary || is_primary;
                    continue;
                }
            }
            merged.push((sel, is_primary));
        }

        self.primary_index = merged
            .iter()
            .position(|(_, is_p)| *is_p)
            .unwrap_or(merged.len() - 1);
        self.selections = merged.into_iter().map(|(s, _)| s).collect();
    }

    /// Inserts `text` at every active cursor/selection in reverse offset order.
    ///
    /// Returns the atomic pre-edit `TextEdit`s (sorted ascending by pre-edit offset).
    pub fn insert_text(&mut self, rope: &mut RopeBuffer, text: &str) -> Vec<TextEdit> {
        self.clamp_to_buffer(rope);
        self.merge_overlapping();

        let edits: Vec<TextEdit> = self
            .selections
            .iter()
            .map(|sel| TextEdit {
                start: sel.start(),
                end: sel.end(),
                new_text: text.to_string(),
            })
            .collect();

        // Apply in reverse offset order so earlier offsets stay valid.
        for edit in edits.iter().rev() {
            rope.replace(edit.start..edit.end, &edit.new_text);
        }

        // Compute shifted caret positions.
        let mut delta: isize = 0;
        let mut updated = Vec::with_capacity(edits.len());
        for edit in &edits {
            let new_pos = (edit.start as isize + delta) as usize + edit.new_text.len();
            updated.push(Selection::caret(new_pos));
            delta += edit.new_text.len() as isize - (edit.end - edit.start) as isize;
        }
        self.selections = updated;
        self.merge_overlapping();
        edits
    }

    /// Deletes the selection or one preceding character (UTF-8 char or `\r\n`) at every cursor.
    ///
    /// Returns the atomic pre-edit `TextEdit`s (sorted ascending by pre-edit offset).
    pub fn delete_backward(&mut self, rope: &mut RopeBuffer) -> Vec<TextEdit> {
        self.clamp_to_buffer(rope);
        self.merge_overlapping();

        // Compute raw delete range for each selection.
        let mut ranges: Vec<Range<usize>> = Vec::with_capacity(self.selections.len());
        for sel in &self.selections {
            if !sel.is_empty() {
                ranges.push(sel.start()..sel.end());
            } else if sel.start() > 0 {
                let start =
                    if sel.start() >= 2 && rope.slice(sel.start() - 2..sel.start()) == "\r\n" {
                        sel.start() - 2
                    } else {
                        rope.prev_char_boundary(sel.start())
                    };
                ranges.push(start..sel.start());
            } else {
                ranges.push(0..0);
            }
        }

        self.apply_delete_ranges(rope, ranges)
    }

    /// Deletes the selection or one following character (UTF-8 char or `\r\n`) at every cursor.
    pub fn delete_forward(&mut self, rope: &mut RopeBuffer) -> Vec<TextEdit> {
        self.clamp_to_buffer(rope);
        self.merge_overlapping();

        let len = rope.len_bytes();
        let mut ranges: Vec<Range<usize>> = Vec::with_capacity(self.selections.len());
        for sel in &self.selections {
            if !sel.is_empty() {
                ranges.push(sel.start()..sel.end());
            } else if sel.start() < len {
                let end = if sel.start() + 2 <= len
                    && rope.slice(sel.start()..sel.start() + 2) == "\r\n"
                {
                    sel.start() + 2
                } else {
                    rope.next_char_boundary(sel.start())
                };
                ranges.push(sel.start()..end);
            } else {
                ranges.push(len..len);
            }
        }

        self.apply_delete_ranges(rope, ranges)
    }

    fn apply_delete_ranges(
        &mut self,
        rope: &mut RopeBuffer,
        raw_ranges: Vec<Range<usize>>,
    ) -> Vec<TextEdit> {
        // Coalesce overlapping delete ranges while remembering target caret anchors.
        let mut merged_deletes: Vec<Range<usize>> = Vec::new();
        for r in &raw_ranges {
            if r.start == r.end {
                continue;
            }
            if let Some(last) = merged_deletes.last_mut() {
                if r.start <= last.end {
                    last.end = last.end.max(r.end);
                    continue;
                }
            }
            merged_deletes.push(r.clone());
        }

        let edits: Vec<TextEdit> = merged_deletes
            .iter()
            .map(|r| TextEdit {
                start: r.start,
                end: r.end,
                new_text: String::new(),
            })
            .collect();

        // Apply in reverse offset order.
        for edit in edits.iter().rev() {
            rope.delete(edit.start..edit.end);
        }

        // Map each original cursor position through the deletions.
        let mut updated = Vec::with_capacity(raw_ranges.len());
        for r in raw_ranges {
            let orig_anchor = r.start;
            let mut shift = 0usize;
            for del in &merged_deletes {
                if del.end <= orig_anchor {
                    shift += del.end - del.start;
                } else if del.start < orig_anchor {
                    shift += orig_anchor - del.start;
                }
            }
            updated.push(Selection::caret(orig_anchor.saturating_sub(shift)));
        }

        self.selections = updated;
        self.merge_overlapping();
        edits
    }

    /// Moves all cursors in `direction`, extending selections if `extend_selection` is true.
    pub fn move_cursors(
        &mut self,
        rope: &RopeBuffer,
        direction: MoveDirection,
        extend_selection: bool,
    ) {
        self.clamp_to_buffer(rope);
        for sel in &mut self.selections {
            let new_head = match direction {
                MoveDirection::Left => {
                    if !extend_selection && !sel.is_empty() {
                        sel.start()
                    } else {
                        rope.prev_char_boundary(sel.head)
                    }
                }
                MoveDirection::Right => {
                    if !extend_selection && !sel.is_empty() {
                        sel.end()
                    } else {
                        rope.next_char_boundary(sel.head)
                    }
                }
                MoveDirection::Up => {
                    let (line, col) = rope.byte_to_line_col(sel.head);
                    if line == 0 {
                        0
                    } else {
                        rope.line_col_to_byte(line - 1, col)
                    }
                }
                MoveDirection::Down => {
                    let (line, col) = rope.byte_to_line_col(sel.head);
                    if line + 1 >= rope.line_count() {
                        rope.len_bytes()
                    } else {
                        rope.line_col_to_byte(line + 1, col)
                    }
                }
                MoveDirection::LineStart => {
                    let line = rope.byte_to_line(sel.head);
                    rope.line_to_byte(line)
                }
                MoveDirection::LineEnd => {
                    let line = rope.byte_to_line(sel.head);
                    rope.line_byte_range(line).end
                }
                MoveDirection::WordLeft => prev_word_boundary(rope, sel.head),
                MoveDirection::WordRight => next_word_boundary(rope, sel.head),
                MoveDirection::DocumentStart => 0,
                MoveDirection::DocumentEnd => rope.len_bytes(),
            };

            if extend_selection {
                sel.head = new_head;
            } else {
                sel.anchor = new_head;
                sel.head = new_head;
            }
        }
        self.merge_overlapping();
    }

    /// Selects the entire buffer.
    pub fn select_all(&mut self, rope: &RopeBuffer) {
        self.selections = vec![Selection::new(0, rope.len_bytes())];
        self.primary_index = 0;
    }

    /// Adds a cursor at the next occurrence of the primary selection's text (Ctrl+D / Alt+J).
    pub fn select_next_occurrence(&mut self, rope: &RopeBuffer) -> bool {
        let primary = self.primary();
        if primary.is_empty() {
            return false;
        }
        let needle = rope.slice(primary.range());
        if needle.is_empty() {
            return false;
        }
        let full = rope.to_string();
        let search_start = primary.end();
        let found = full[search_start..]
            .find(&needle)
            .map(|rel| search_start + rel)
            .or_else(|| full[..primary.start()].find(&needle));

        if let Some(start) = found {
            let end = start + needle.len();
            if self
                .selections
                .iter()
                .any(|s| s.start() == start && s.end() == end)
            {
                return false;
            }
            self.add_cursor(Selection::new(start, end));
            true
        } else {
            false
        }
    }

    /// Clamps all cursor byte offsets to valid UTF-8 character boundaries within `rope`.
    pub fn clamp_to_buffer(&mut self, rope: &RopeBuffer) {
        let len = rope.len_bytes();
        for sel in &mut self.selections {
            sel.anchor = rope.snap_to_char_boundary(sel.anchor.min(len));
            sel.head = rope.snap_to_char_boundary(sel.head.min(len));
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_word_boundary(rope: &RopeBuffer, offset: usize) -> usize {
    let mut pos = rope.snap_to_char_boundary(offset);
    if pos == 0 {
        return 0;
    }
    // Skip non-word chars first.
    while pos > 0 {
        let prev = rope.prev_char_boundary(pos);
        if rope.char_at_byte(prev).is_some_and(is_word_char) {
            break;
        }
        pos = prev;
    }
    // Skip word chars.
    while pos > 0 {
        let prev = rope.prev_char_boundary(pos);
        if !rope.char_at_byte(prev).is_some_and(is_word_char) {
            break;
        }
        pos = prev;
    }
    pos
}

fn next_word_boundary(rope: &RopeBuffer, offset: usize) -> usize {
    let len = rope.len_bytes();
    let mut pos = rope.snap_to_char_boundary(offset);
    if pos >= len {
        return len;
    }
    while pos < len {
        if rope.char_at_byte(pos).is_some_and(is_word_char) {
            break;
        }
        pos = rope.next_char_boundary(pos);
    }
    while pos < len {
        if !rope.char_at_byte(pos).is_some_and(is_word_char) {
            break;
        }
        pos = rope.next_char_boundary(pos);
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangular_box_selection_and_multi_cursor_insert() {
        let mut rope = RopeBuffer::from_str("foo = 1\nbar = 2\nbaz = 3\n");
        let mut cursors = CursorSet::rectangular_box_selection(&rope, 0..=2, 0..=0);
        assert_eq!(cursors.len(), 3);

        let edits = cursors.insert_text(&mut rope, "let ");
        assert_eq!(edits.len(), 3);
        assert_eq!(rope.to_string(), "let foo = 1\nlet bar = 2\nlet baz = 3\n");

        // Box select variable names (cols 4..=7) and replace all simultaneously.
        let mut box_sel = CursorSet::rectangular_box_selection(&rope, 0..=2, 4..=7);
        assert_eq!(box_sel.len(), 3);
        box_sel.insert_text(&mut rope, "val");
        assert_eq!(rope.to_string(), "let val = 1\nlet val = 2\nlet val = 3\n");
    }

    #[test]
    fn merge_overlapping_selections_and_duplicate_carets() {
        let mut set = CursorSet::new(5);
        set.add_caret(5);
        assert_eq!(set.len(), 1);

        set.add_cursor(Selection::new(2, 8));
        assert_eq!(set.len(), 1);
        assert_eq!(set.selections()[0], Selection::new(2, 8));

        set.add_cursor(Selection::new(6, 12));
        assert_eq!(set.len(), 1);
        assert_eq!(set.selections()[0], Selection::new(2, 12));

        set.add_cursor(Selection::new(20, 25));
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn multi_cursor_delete_backward_with_multibyte_utf8() {
        let mut rope = RopeBuffer::from_str("a🦀b\ncЖd");
        // Place carets right after 🦀 (line 0, col 2) and right after Ж (line 1, col 2).
        let mut cursors = CursorSet::new(rope.line_col_to_byte(0, 2));
        cursors.add_caret(rope.line_col_to_byte(1, 2));

        let edits = cursors.delete_backward(&mut rope);
        assert_eq!(edits.len(), 2);
        assert_eq!(rope.to_string(), "ab\ncd");
        assert_eq!(rope.byte_to_line_col(cursors.selections()[0].head), (0, 1));
        assert_eq!(rope.byte_to_line_col(cursors.selections()[1].head), (1, 1));
    }

    #[test]
    fn move_cursors_and_select_next_occurrence() {
        let mut rope = RopeBuffer::from_str("alpha beta alpha gamma alpha");
        let mut cursors = CursorSet::new(0);
        cursors.move_cursors(&rope, MoveDirection::WordRight, true);
        assert_eq!(rope.slice(cursors.primary().range()), "alpha");

        assert!(cursors.select_next_occurrence(&rope));
        assert!(cursors.select_next_occurrence(&rope));
        assert!(!cursors.select_next_occurrence(&rope));
        assert_eq!(cursors.len(), 3);

        cursors.insert_text(&mut rope, "omega");
        assert_eq!(rope.to_string(), "omega beta omega gamma omega");
    }
}
