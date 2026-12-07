//! JetBrains-grade code editing operations for [`EditorDocument`]:
//! - Progressive Extend Selection (`Ctrl+W`) & Shrink Selection (`Ctrl+Shift+W`)
//! - Duplicate Line/Selection (`Ctrl+D`), Delete Line (`Ctrl+Y`)
//! - Move Line(s) Up/Down (`Alt+Shift+Up/Down`), Join Lines (`Ctrl+Shift+J`)
//! - Toggle Line Comment (`Ctrl+/`) & Toggle Block Comment (`Ctrl+Shift+/`)
//! - Smart Indent / Unindent (`Tab` / `Shift+Tab`), Toggle Case (`Ctrl+Shift+U`)
//! - Start New Line Below (`Shift+Enter`) & Before (`Ctrl+Alt+Enter`)
//! - Complete Current Statement (`Ctrl+Shift+Enter`)
//! - Auto-closing pairs, wrap selection on delimiter, smart backspace & smart Enter inside `{}`
//! - Matching bracket resolution (`()`, `[]`, `{}`)
//! - In-file Find & Replace (literal / case / whole-word / regex)
//! - Code Generation (`Alt+Insert`: Constructor, Getters/Setters, Stringer/Display, Test stub)

use std::ops::Range;

use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

use crate::cursor::{CursorSet, Selection};
use crate::highlight::EditorLanguage;
use crate::rope::RopeBuffer;
use crate::transaction::{EditError, TextEdit};
use crate::EditorDocument;

/// Options for in-file Find & Replace (`Ctrl+F` / `Ctrl+R`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentFindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub is_regex: bool,
}

/// A single byte range match inside an `EditorDocument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentMatch {
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

/// Code generation items surfaced in `Generate…` (`Alt+Insert` in editor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GenerateKind {
    Constructor,
    GettersAndSetters,
    StringRepr,
    UnitTest,
}

impl GenerateKind {
    pub const ALL: [GenerateKind; 4] = [
        Self::Constructor,
        Self::GettersAndSetters,
        Self::StringRepr,
        Self::UnitTest,
    ];

    pub fn label(self, lang: EditorLanguage) -> &'static str {
        match (self, lang) {
            (Self::Constructor, EditorLanguage::Go) => "Constructor (New<Struct>)",
            (Self::Constructor, EditorLanguage::Rust) => "Constructor (pub fn new)",
            (Self::Constructor, EditorLanguage::Python) => "Constructor (__init__)",
            (Self::Constructor, EditorLanguage::Php) => "Constructor (__construct)",
            (Self::Constructor, _) => "Constructor",
            (Self::GettersAndSetters, _) => "Getter and Setter",
            (Self::StringRepr, EditorLanguage::Go) => "String() string (fmt.Stringer)",
            (Self::StringRepr, EditorLanguage::Rust) => "impl Display / Debug",
            (Self::StringRepr, EditorLanguage::Python) => "__repr__ / __str__",
            (Self::StringRepr, EditorLanguage::Php) => "__toString()",
            (Self::StringRepr, _) => "toString()",
            (Self::UnitTest, _) => "Unit Test Function",
        }
    }
}

/// Finds all matches of `pattern` in `buf`.
pub fn find_all_in_buffer(
    buf: &RopeBuffer,
    pattern: &str,
    opts: &DocumentFindOptions,
) -> Result<Vec<DocumentMatch>, String> {
    if pattern.is_empty() {
        return Ok(Vec::new());
    }
    let text = buf.to_string();
    let raw = if opts.is_regex {
        pattern.to_string()
    } else {
        regex::escape(pattern)
    };
    let expr = if opts.whole_word {
        format!(r"\b(?:{raw})\b")
    } else {
        raw
    };
    let re = RegexBuilder::new(&expr)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map_err(|e| format!("Invalid pattern: {e}"))?;

    let mut out = Vec::new();
    for m in re.find_iter(&text) {
        if out.len() >= 10_000 {
            break;
        }
        out.push(DocumentMatch {
            start: m.start(),
            end: m.end(),
            line: buf.byte_to_line(m.start()),
        });
    }
    Ok(out)
}

/// Finds the matching delimiter pair `(open_byte, close_byte)` adjacent to `offset`.
pub fn find_matching_bracket(src: &str, offset: usize) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let check_pos = |p: usize| -> Option<(usize, u8, u8, bool)> {
        let b = *bytes.get(p)?;
        match b {
            b'(' => Some((p, b'(', b')', true)),
            b'[' => Some((p, b'[', b']', true)),
            b'{' => Some((p, b'{', b'}', true)),
            b')' => Some((p, b')', b'(', false)),
            b']' => Some((p, b']', b'[', false)),
            b'}' => Some((p, b'}', b'{', false)),
            _ => None,
        }
    };
    let (pos, cur, target, forward) =
        check_pos(offset).or_else(|| offset.checked_sub(1).and_then(check_pos))?;

    let mut depth = 0i32;
    if forward {
        for (i, &b) in bytes.iter().enumerate().skip(pos) {
            if b == cur {
                depth += 1;
            } else if b == target {
                depth -= 1;
                if depth == 0 {
                    return Some((pos, i));
                }
            }
        }
    } else {
        for i in (0..=pos).rev() {
            let b = bytes[i];
            if b == cur {
                depth += 1;
            } else if b == target {
                depth -= 1;
                if depth == 0 {
                    return Some((i, pos));
                }
            }
        }
    }
    None
}

/// Computes the next progressively wider JetBrains-style semantic selection for `(start..end)`.
pub fn compute_extended_selection(src: &str, cur: Range<usize>) -> Range<usize> {
    let len = src.len();
    let bytes = src.as_bytes();
    let start = cur.start.min(len);
    let end = cur.end.min(len);

    // 1. Word / identifier expansion
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    if start == end {
        let mut s = start;
        let mut e = end;
        if s < len && is_word(bytes[s]) {
            while s > 0 && is_word(bytes[s - 1]) {
                s -= 1;
            }
            while e < len && is_word(bytes[e]) {
                e += 1;
            }
        } else if s > 0 && is_word(bytes[s - 1]) {
            s -= 1;
            while s > 0 && is_word(bytes[s - 1]) {
                s -= 1;
            }
        }
        if e > s {
            return s..e;
        }
    }

    // 2. Qualified member / call chain (`a.b.c` or `a::b`)
    {
        let mut s = start;
        let mut e = end;
        let is_chain = |b: u8| is_word(b) || matches!(b, b'.' | b':' | b'-' | b'>');
        while s > 0 && is_chain(bytes[s - 1]) {
            s -= 1;
        }
        while e < len && is_chain(bytes[e]) {
            e += 1;
        }
        if (s < start || e > end) && e - s > end - start {
            return s..e;
        }
    }

    // 3. Inside / including enclosing quotes (`"..."`, `'...'`, `` `...` ``)
    let line_start = src[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = src[end..].find('\n').map(|i| end + i).unwrap_or(len);
    for q in [b'"', b'\'', b'`'] {
        if let (Some(lq), Some(rq)) = (
            bytes[line_start..start]
                .iter()
                .rposition(|&b| b == q)
                .map(|i| line_start + i),
            bytes[end..line_end]
                .iter()
                .position(|&b| b == q)
                .map(|i| end + i),
        ) {
            if lq + 1 < start || rq > end {
                return (lq + 1)..rq;
            }
            if lq < start || rq + 1 > end {
                return lq..(rq + 1);
            }
        }
    }

    // 4. Enclosing balanced delimiters `()`, `[]`, `{}` (inner first, then outer)
    let mut best_inner: Option<Range<usize>> = None;
    let mut best_outer: Option<Range<usize>> = None;
    for (open, close) in [(b'(', b')'), (b'[', b']'), (b'{', b'}')] {
        if let Some((ob, cb)) = find_enclosing_pair(bytes, start, end, open, close) {
            let inner = (ob + 1)..cb;
            let outer = ob..(cb + 1);
            if inner.start < start || inner.end > end {
                if best_inner
                    .as_ref()
                    .is_none_or(|b| (inner.end - inner.start) < (b.end - b.start))
                {
                    best_inner = Some(inner);
                }
            } else if (outer.start < start || outer.end > end)
                && best_outer
                    .as_ref()
                    .is_none_or(|b| (outer.end - outer.start) < (b.end - b.start))
            {
                best_outer = Some(outer);
            }
        }
    }
    // Compare smallest enclosing delimiter vs current trimmed line.
    let line_trim_s = line_start
        + (src[line_start..line_end].len() - src[line_start..line_end].trim_start().len());
    let line_trim_e = line_start + src[line_start..line_end].trim_end().len();
    let trimmed_line = line_trim_s..line_trim_e;

    let mut candidates: Vec<Range<usize>> = Vec::new();
    if let Some(r) = best_inner {
        candidates.push(r);
    }
    if let Some(r) = best_outer {
        candidates.push(r);
    }
    if trimmed_line.start <= start
        && trimmed_line.end >= end
        && (trimmed_line.start < start || trimmed_line.end > end)
    {
        candidates.push(trimmed_line);
    }
    let full_line = line_start..((line_end + 1).min(len));
    if full_line.start <= start
        && full_line.end >= end
        && (full_line.start < start || full_line.end > end)
    {
        candidates.push(full_line);
    }
    candidates.push(0..len);

    candidates
        .into_iter()
        .filter(|r| r.start <= start && r.end >= end && (r.start < start || r.end > end))
        .min_by_key(|r| r.end - r.start)
        .unwrap_or(0..len)
}

fn find_enclosing_pair(
    bytes: &[u8],
    start: usize,
    end: usize,
    open: u8,
    close: u8,
) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut ob = None;
    for i in (0..start).rev() {
        if bytes[i] == close {
            depth += 1;
        } else if bytes[i] == open {
            if depth == 0 {
                ob = Some(i);
                break;
            }
            depth -= 1;
        }
    }
    let ob = ob?;
    let mut depth = 0i32;
    for (i, &b) in bytes.iter().enumerate().skip(ob) {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                if i >= end {
                    return Some((ob, i));
                }
                return None;
            }
        }
    }
    None
}

/// Opening line-comment token for `lang` (`""` when the language has no comments).
pub fn line_comment_prefix(lang: EditorLanguage) -> &'static str {
    match lang {
        EditorLanguage::Python
        | EditorLanguage::Yaml
        | EditorLanguage::Toml
        | EditorLanguage::Shell
        | EditorLanguage::Dockerfile
        | EditorLanguage::Http
        | EditorLanguage::PlainText => "#",
        EditorLanguage::Sql => "--",
        EditorLanguage::Html | EditorLanguage::Markdown => "<!--",
        // CSS has only block comments: each line is wrapped in `/* ... */`.
        EditorLanguage::Css => "/*",
        EditorLanguage::Json | EditorLanguage::Regex => "",
        EditorLanguage::Go
        | EditorLanguage::Rust
        | EditorLanguage::TypeScript
        | EditorLanguage::JavaScript
        | EditorLanguage::Php
        | EditorLanguage::Java => "//",
    }
}

/// Closing token for languages whose "line comment" is a wrapped block (HTML, CSS).
pub fn line_comment_suffix(lang: EditorLanguage) -> &'static str {
    match lang {
        EditorLanguage::Html | EditorLanguage::Markdown => "-->",
        EditorLanguage::Css => "*/",
        _ => "",
    }
}

pub fn block_comment_delims(lang: EditorLanguage) -> (&'static str, &'static str) {
    match lang {
        EditorLanguage::Html | EditorLanguage::Markdown => ("<!-- ", " -->"),
        EditorLanguage::Python => ("\"\"\"", "\"\"\""),
        _ => ("/* ", " */"),
    }
}

pub fn closing_pair_for(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

fn leading_ws(s: &str) -> String {
    s.chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

fn indent_step(lang: EditorLanguage, tab_size: usize, insert_spaces: bool) -> String {
    if lang == EditorLanguage::Go || !insert_spaces {
        "\t".to_string()
    } else {
        " ".repeat(tab_size.max(1))
    }
}

impl EditorDocument {
    /// JetBrains `Ctrl+D`: duplicates active selection(s) or current line(s).
    pub fn duplicate_line_or_selection(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let primary = self.cursors.primary();
        if !primary.is_empty() {
            let text = self.buffer.slice(primary.range());
            let insert_at = primary.end();
            self.apply_edits(
                "Duplicate selection",
                vec![TextEdit::insert(insert_at, text.clone())],
                ts,
            )?;
            self.cursors =
                CursorSet::from_selections(vec![Selection::new(insert_at, insert_at + text.len())]);
            return Ok(());
        }
        let line = self.buffer.byte_to_line(primary.head);
        let range = self.buffer.line_byte_range(line);
        let raw = self.buffer.slice(range.clone());
        let clean = raw.trim_end_matches(['\r', '\n']);
        let insert_pos = range.end;
        let to_insert = if raw.ends_with('\n') {
            format!("{clean}\n")
        } else {
            format!("\n{clean}")
        };
        let col_in_line = primary.head.saturating_sub(range.start);
        self.apply_edits(
            "Duplicate line",
            vec![TextEdit::insert(insert_pos, to_insert)],
            ts,
        )?;
        let next_line_start = self
            .buffer
            .line_to_byte((line + 1).min(self.buffer.line_count().saturating_sub(1)));
        let next_line_len = self
            .buffer
            .line((line + 1).min(self.buffer.line_count().saturating_sub(1)))
            .trim_end_matches(['\r', '\n'])
            .len();
        self.cursors = CursorSet::new(next_line_start + col_in_line.min(next_line_len));
        Ok(())
    }

    /// JetBrains `Ctrl+Y`: deletes full line(s) covered by selection/caret.
    pub fn delete_line(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let primary = self.cursors.primary();
        let start_line = self.buffer.byte_to_line(primary.start());
        let end_line = self.buffer.byte_to_line(primary.end());
        let total = self.buffer.line_count();
        let del_start = self.buffer.line_to_byte(start_line);
        let del_end = if end_line + 1 < total {
            self.buffer.line_to_byte(end_line + 1)
        } else {
            self.buffer.len_bytes()
        };
        let (final_start, final_end) = if del_end == self.buffer.len_bytes() && del_start > 0 {
            (del_start - 1, del_end)
        } else {
            (del_start, del_end)
        };
        self.apply_edits(
            "Delete line",
            vec![TextEdit::delete(final_start, final_end)],
            ts,
        )?;
        let target_line = start_line.min(self.buffer.line_count().saturating_sub(1));
        self.cursors = CursorSet::new(self.buffer.line_to_byte(target_line));
        Ok(())
    }

    /// JetBrains `Alt+Shift+Up` / `Alt+Shift+Down`: moves selected line(s) up or down by 1.
    pub fn move_lines(&mut self, up: bool, ts: u64) -> Result<bool, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let primary = self.cursors.primary();
        let start_line = self.buffer.byte_to_line(primary.start());
        let end_line = self.buffer.byte_to_line(primary.end());
        let total = self.buffer.line_count();
        if (up && start_line == 0) || (!up && end_line + 1 >= total) {
            return Ok(false);
        }

        let block_start = self.buffer.line_to_byte(start_line);
        let block_end = if end_line + 1 < total {
            self.buffer.line_to_byte(end_line + 1)
        } else {
            self.buffer.len_bytes()
        };
        let mut block = self.buffer.slice(block_start..block_end);
        let had_trailing_nl = block.ends_with('\n');
        if !had_trailing_nl {
            block.push('\n');
        }

        let (rep_start, rep_end, replacement, cursor_delta): (usize, usize, String, isize) = if up {
            let prev_start = self.buffer.line_to_byte(start_line - 1);
            let prev_text = self.buffer.slice(prev_start..block_start);
            let mut combined = format!("{block}{prev_text}");
            if !had_trailing_nl && combined.ends_with('\n') {
                combined.pop();
            }
            (prev_start, block_end, combined, -(prev_text.len() as isize))
        } else {
            let next_start = block_end;
            let next_end = if end_line + 2 < total {
                self.buffer.line_to_byte(end_line + 2)
            } else {
                self.buffer.len_bytes()
            };
            let mut next_text = self.buffer.slice(next_start..next_end);
            let next_had_nl = next_text.ends_with('\n');
            if !next_had_nl {
                next_text.push('\n');
            }
            let delta = next_text.len() as isize;
            let mut combined = format!("{next_text}{block}");
            if !next_had_nl && combined.ends_with('\n') {
                combined.pop();
            }
            (block_start, next_end, combined, delta)
        };

        self.apply_edits(
            "Move lines",
            vec![TextEdit::new(rep_start, rep_end, replacement)],
            ts,
        )?;
        let new_a =
            ((primary.anchor as isize + cursor_delta).max(0) as usize).min(self.buffer.len_bytes());
        let new_h =
            ((primary.head as isize + cursor_delta).max(0) as usize).min(self.buffer.len_bytes());
        self.cursors = CursorSet::from_selections(vec![Selection::new(new_a, new_h)]);
        Ok(true)
    }

    /// JetBrains `Ctrl+/`: toggles line comments on selected line(s) or current line (and advances caret).
    pub fn toggle_line_comment(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let prefix = line_comment_prefix(self.language);
        if prefix.is_empty() {
            return Ok(());
        }
        let suffix = line_comment_suffix(self.language);
        let primary = self.cursors.primary();
        let start_line = self.buffer.byte_to_line(primary.start());
        let end_line = if !primary.is_empty()
            && primary.end() > 0
            && self.buffer.byte_to_line(primary.end() - 1) < self.buffer.byte_to_line(primary.end())
        {
            self.buffer.byte_to_line(primary.end() - 1)
        } else {
            self.buffer.byte_to_line(primary.end())
        };

        let mut all_commented = true;
        let mut min_indent = usize::MAX;
        for ln in start_line..=end_line {
            let text = self.buffer.line(ln);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            min_indent = min_indent.min(text.len() - text.trim_start().len());
            if !trimmed.starts_with(prefix) {
                all_commented = false;
            }
        }
        if min_indent == usize::MAX {
            min_indent = 0;
        }

        let mut edits = Vec::new();
        for ln in start_line..=end_line {
            let ls = self.buffer.line_to_byte(ln);
            let text = self.buffer.line(ln);
            let trimmed = text.trim();
            if trimmed.is_empty() && start_line != end_line {
                continue;
            }
            if all_commented && trimmed.starts_with(prefix) {
                let lead = text.len() - text.trim_start().len();
                let mut remove_len = prefix.len();
                if text[lead + remove_len..].starts_with(' ') {
                    remove_len += 1;
                }
                edits.push(TextEdit::delete(ls + lead, ls + lead + remove_len));
                if !suffix.is_empty() {
                    let clean = text.trim_end_matches(['\r', '\n']);
                    if let Some(end_tag) = clean.rfind(suffix) {
                        let s = if end_tag > 0 && clean.as_bytes()[end_tag - 1] == b' ' {
                            end_tag - 1
                        } else {
                            end_tag
                        };
                        edits.push(TextEdit::delete(ls + s, ls + end_tag + suffix.len()));
                    }
                }
            } else {
                let ins = ls + min_indent.min(text.trim_end_matches(['\r', '\n']).len());
                edits.push(TextEdit::insert(ins, format!("{prefix} ")));
                if !suffix.is_empty() {
                    let clean_len = text.trim_end_matches(['\r', '\n']).len();
                    edits.push(TextEdit::insert(ls + clean_len, format!(" {suffix}")));
                }
            }
        }
        if !edits.is_empty() {
            self.apply_edits("Toggle line comment", edits, ts)?;
        }
        // JetBrains UX: when commenting a single line without selection, advance caret to next line!
        if primary.is_empty() && start_line + 1 < self.buffer.line_count() {
            let next_start = self.buffer.line_to_byte(start_line + 1);
            let next_line = self.buffer.line(start_line + 1);
            let indent = next_line.len() - next_line.trim_start().len();
            self.cursors = CursorSet::new(
                next_start + indent.min(next_line.trim_end_matches(['\r', '\n']).len()),
            );
        }
        Ok(())
    }

    /// JetBrains `Ctrl+Shift+/`: toggles block comment around selection.
    pub fn toggle_block_comment(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let (open, close) = block_comment_delims(self.language);
        let primary = self.cursors.primary();
        let (s, e) = if primary.is_empty() {
            let ln = self.buffer.byte_to_line(primary.head);
            let r = self.buffer.line_byte_range(ln);
            (r.start, r.end)
        } else {
            (primary.start(), primary.end())
        };
        let selected = self.buffer.slice(s..e);
        let trimmed = selected.trim();
        let replacement = if trimmed.starts_with(open.trim()) && trimmed.ends_with(close.trim()) {
            trimmed
                .strip_prefix(open.trim())
                .unwrap_or(trimmed)
                .strip_suffix(close.trim())
                .unwrap_or(trimmed)
                .trim()
                .to_string()
        } else {
            format!("{open}{selected}{close}")
        };
        let new_end = s + replacement.len();
        self.apply_edits(
            "Toggle block comment",
            vec![TextEdit::new(s, e, replacement)],
            ts,
        )?;
        self.cursors = CursorSet::from_selections(vec![Selection::new(s, new_end)]);
        Ok(())
    }

    /// Smart block indent (`Tab`) or unindent (`Shift+Tab`) for multi-line selections or line.
    pub fn indent_lines(
        &mut self,
        unindent: bool,
        tab_size: usize,
        insert_spaces: bool,
        ts: u64,
    ) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let primary = self.cursors.primary();
        let start_line = self.buffer.byte_to_line(primary.start());
        let end_line = self.buffer.byte_to_line(primary.end());
        let step = indent_step(self.language, tab_size, insert_spaces);
        let mut edits = Vec::new();
        for ln in start_line..=end_line {
            let ls = self.buffer.line_to_byte(ln);
            let text = self.buffer.line(ln);
            if unindent {
                if text.starts_with('\t') {
                    edits.push(TextEdit::delete(ls, ls + 1));
                } else {
                    let spaces = text
                        .bytes()
                        .take(tab_size.max(1))
                        .take_while(|&b| b == b' ')
                        .count();
                    if spaces > 0 {
                        edits.push(TextEdit::delete(ls, ls + spaces));
                    }
                }
            } else {
                edits.push(TextEdit::insert(ls, step.clone()));
            }
        }
        if !edits.is_empty() {
            self.apply_edits(if unindent { "Unindent" } else { "Indent" }, edits, ts)?;
        }
        Ok(())
    }

    /// JetBrains `Shift+Enter` (below) or `Ctrl+Alt+Enter` (above): starts a new indented line.
    pub fn start_new_line(&mut self, above: bool, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let line = self.buffer.byte_to_line(self.cursors.primary().head);
        let range = self.buffer.line_byte_range(line);
        let raw = self.buffer.slice(range.clone());
        let clean = raw.trim_end_matches(['\r', '\n']);
        let indent = leading_ws(clean);
        if above {
            let text = format!("{indent}\n");
            let caret = range.start + indent.len();
            self.apply_edits(
                "Start new line before",
                vec![TextEdit::insert(range.start, text)],
                ts,
            )?;
            self.cursors = CursorSet::new(caret);
        } else {
            let insert_pos = range.start + clean.len();
            let text = format!("\n{indent}");
            let caret = insert_pos + text.len();
            self.apply_edits(
                "Start new line",
                vec![TextEdit::insert(insert_pos, text)],
                ts,
            )?;
            self.cursors = CursorSet::new(caret);
        }
        Ok(())
    }

    /// JetBrains `Ctrl+Shift+Enter`: completes the current statement (`;`, `{ ... }`, or `:`).
    pub fn complete_current_statement(
        &mut self,
        tab_size: usize,
        insert_spaces: bool,
        ts: u64,
    ) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let line = self.buffer.byte_to_line(self.cursors.primary().head);
        let range = self.buffer.line_byte_range(line);
        let raw = self.buffer.slice(range.clone());
        let clean = raw.trim_end_matches(['\r', '\n']);
        let trimmed = clean.trim();
        let indent = leading_ws(clean);
        let step = indent_step(self.language, tab_size, insert_spaces);

        // Count unclosed `(` on the line.
        let open_parens = trimmed.bytes().filter(|&b| b == b'(').count();
        let close_parens = trimmed.bytes().filter(|&b| b == b')').count();
        let missing_parens = ")".repeat(open_parens.saturating_sub(close_parens));

        let is_block_header = trimmed.starts_with("if ")
            || trimmed.starts_with("if(")
            || trimmed.starts_with("for ")
            || trimmed.starts_with("for(")
            || trimmed.starts_with("while ")
            || trimmed.starts_with("while(")
            || trimmed.starts_with("func ")
            || trimmed.starts_with("fn ")
            || trimmed.starts_with("pub fn ")
            || trimmed.starts_with("function ")
            || trimmed.starts_with("def ")
            || trimmed.starts_with("class ")
            || trimmed.starts_with("struct ")
            || trimmed.starts_with("match ")
            || trimmed.starts_with("switch ");

        let insert_pos = range.start + clean.len();
        let (addition, caret_back) = if self.language == EditorLanguage::Python && is_block_header {
            let colon = if trimmed.ends_with(':') { "" } else { ":" };
            (format!("{missing_parens}{colon}\n{indent}{step}"), 0)
        } else if is_block_header && !trimmed.ends_with('{') {
            let body = format!("{missing_parens} {{\n{indent}{step}\n{indent}}}");
            let back = 1 + indent.len() + 1; // before `\n<indent>}`
            (body, back)
        } else if matches!(
            self.language,
            EditorLanguage::Rust
                | EditorLanguage::TypeScript
                | EditorLanguage::JavaScript
                | EditorLanguage::Php
                | EditorLanguage::Java
        ) && !trimmed.is_empty()
            && !trimmed.ends_with([';', '{', '}', ','])
        {
            (format!("{missing_parens};"), 0)
        } else {
            (format!("{missing_parens}\n{indent}"), 0)
        };

        let new_caret = (insert_pos + addition.len()).saturating_sub(caret_back);
        self.apply_edits(
            "Complete statement",
            vec![TextEdit::insert(insert_pos, addition)],
            ts,
        )?;
        self.cursors = CursorSet::new(new_caret);
        Ok(())
    }

    /// JetBrains `Ctrl+Shift+J`: smartly joins current line with the next line.
    pub fn join_lines(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let line = self.buffer.byte_to_line(self.cursors.primary().head);
        if line + 1 >= self.buffer.line_count() {
            return Ok(());
        }
        let cur_r = self.buffer.line_byte_range(line);
        let next_r = self.buffer.line_byte_range(line + 1);
        let cur_clean = self
            .buffer
            .slice(cur_r.clone())
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let next_raw = self.buffer.slice(next_r.clone());
        let next_trim = next_raw.trim_start();
        let del_start = cur_r.start + cur_clean.trim_end().len();
        let del_end = next_r.start + (next_raw.len() - next_trim.len());
        let sep = if cur_clean.trim_end().ends_with(['(', '['])
            || next_trim.starts_with([')', ']', ',', ';'])
        {
            ""
        } else {
            " "
        };
        self.apply_edits(
            "Join lines",
            vec![TextEdit::new(del_start, del_end, sep)],
            ts,
        )?;
        self.cursors = CursorSet::new(del_start + sep.len());
        Ok(())
    }

    /// JetBrains `Ctrl+Shift+U`: toggles case of selection (or word under caret).
    pub fn toggle_case(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let primary = self.cursors.primary();
        let range = if !primary.is_empty() {
            primary.range()
        } else {
            compute_extended_selection(&self.buffer.to_string(), primary.head..primary.head)
        };
        if range.is_empty() {
            return Ok(());
        }
        let text = self.buffer.slice(range.clone());
        let toggled = if text.chars().any(|c| c.is_lowercase()) {
            text.to_uppercase()
        } else {
            text.to_lowercase()
        };
        let end = range.start + toggled.len();
        self.apply_edits(
            "Toggle case",
            vec![TextEdit::new(range.start, range.end, toggled)],
            ts,
        )?;
        self.cursors = CursorSet::from_selections(vec![Selection::new(range.start, end)]);
        Ok(())
    }

    /// Smart auto-closing pair typing: wraps selection, skips over closing char, or inserts pair.
    /// Returns `true` if handled specially.
    pub fn type_char_smart(&mut self, ch: char, ts: u64) -> Result<bool, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        if self.cursors.len() > 1 {
            return Ok(false);
        }
        let primary = self.cursors.primary();
        let total = self.buffer.len_bytes();

        // 1. Overtype closing delimiter if caret sits right before it.
        if matches!(ch, ')' | ']' | '}' | '"' | '\'' | '`')
            && primary.is_empty()
            && primary.head < total
        {
            let next_slice = self
                .buffer
                .slice(primary.head..(primary.head + 1).min(total));
            if next_slice.starts_with(ch) {
                self.cursors = CursorSet::new(primary.head + ch.len_utf8());
                return Ok(true);
            }
        }

        // 2. Opening delimiter: wrap non-empty selection or auto-close pair.
        if let Some(close) = closing_pair_for(ch) {
            if !primary.is_empty() {
                let inner = self.buffer.slice(primary.range());
                let wrapped = format!("{ch}{inner}{close}");
                let ns = primary.start() + ch.len_utf8();
                let ne = ns + inner.len();
                self.apply_edits(
                    "Wrap selection",
                    vec![TextEdit::new(primary.start(), primary.end(), wrapped)],
                    ts,
                )?;
                self.cursors = CursorSet::from_selections(vec![Selection::new(ns, ne)]);
                return Ok(true);
            }
            // Don't auto-close `'` inside Rust lifetimes or contractions after word chars.
            if (ch == '\'' || ch == '"' || ch == '`') && primary.head > 0 {
                let prev = self
                    .buffer
                    .slice(self.buffer.prev_char_boundary(primary.head)..primary.head);
                if prev
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\\')
                {
                    return Ok(false);
                }
            }
            if ch == '\'' && self.language == EditorLanguage::Rust {
                return Ok(false);
            }
            let next_ok = primary.head >= total || {
                let next = self
                    .buffer
                    .slice(primary.head..(primary.head + 1).min(total));
                next.chars().next().is_none_or(|c| {
                    c.is_whitespace() || matches!(c, ')' | ']' | '}' | ',' | ';' | ':')
                })
            };
            if next_ok {
                let pair = format!("{ch}{close}");
                let caret = primary.head + ch.len_utf8();
                self.apply_edits(
                    "Auto-close pair",
                    vec![TextEdit::insert(primary.head, pair)],
                    ts,
                )?;
                self.cursors = CursorSet::new(caret);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Smart Backspace: when caret is strictly between an empty auto-pair (`()`, `[]`, `{}`, `""`, `''`), deletes both.
    pub fn smart_backspace(&mut self, ts: u64) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        if self.cursors.len() == 1 {
            let p = self.cursors.primary();
            if p.is_empty() && p.head > 0 && p.head < self.buffer.len_bytes() {
                let prev = self.buffer.slice(p.head - 1..p.head);
                let next = self.buffer.slice(p.head..p.head + 1);
                if prev.chars().next().and_then(closing_pair_for) == next.chars().next() {
                    self.apply_edits(
                        "Delete empty pair",
                        vec![TextEdit::delete(p.head - 1, p.head + 1)],
                        ts,
                    )?;
                    self.cursors = CursorSet::new(p.head - 1);
                    return Ok(());
                }
            }
        }
        self.delete_backward(ts).map(|_| ())
    }

    /// Smart Enter: expands `{|}` or `(|)` cleanly with inner indent and aligned closing brace.
    pub fn smart_enter(
        &mut self,
        tab_size: usize,
        insert_spaces: bool,
        ts: u64,
    ) -> Result<(), EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let primary = self.cursors.primary();
        let line = self.buffer.byte_to_line(primary.head);
        let ls = self.buffer.line_to_byte(line);
        let before = self.buffer.slice(ls..primary.head);
        let indent = leading_ws(&before);
        let step = indent_step(self.language, tab_size, insert_spaces);

        let total = self.buffer.len_bytes();
        let prev_ch = before.trim_end().chars().last();
        let next_ch = if primary.is_empty() && primary.head < total {
            self.buffer
                .slice(primary.head..(primary.head + 1).min(total))
                .chars()
                .next()
        } else {
            None
        };

        let between_braces = matches!(
            (prev_ch, next_ch),
            (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
        );
        if between_braces {
            let insertion = format!("\n{indent}{step}\n{indent}");
            let caret = primary.head + 1 + indent.len() + step.len();
            self.apply_edits(
                "Smart newline",
                vec![TextEdit::insert(primary.head, insertion)],
                ts,
            )?;
            self.cursors = CursorSet::new(caret);
            return Ok(());
        }

        let mut next_indent = indent;
        if matches!(prev_ch, Some('{') | Some('(') | Some('[') | Some(':')) {
            next_indent.push_str(&step);
        }
        self.insert_text(&format!("\n{next_indent}"), ts)
            .map(|_| ())
    }

    /// Generates idiomatic boilerplate at caret (`Alt+Insert` Generate menu).
    pub fn generate_code(&mut self, kind: GenerateKind, ts: u64) -> Result<String, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let head = self.cursors.primary().head;
        let line = self.buffer.byte_to_line(head);
        let ls = self.buffer.line_to_byte(line);
        let indent = leading_ws(&self.buffer.line(line));
        let unit = indent_step(self.language, 4, self.language != EditorLanguage::Go);

        // Try to infer enclosing type name from outline.
        let type_name = self
            .outline()
            .into_iter()
            .find(|item| item.start_line <= line && line <= item.end_line)
            .map(|i| i.name)
            .unwrap_or_else(|| "Service".to_string());

        let snippet = match (kind, self.language) {
            (GenerateKind::Constructor, EditorLanguage::Go) => format!(
                "{indent}func New{type_name}() *{type_name} {{\n{indent}{unit}return &{type_name}{{}}\n{indent}}}\n"
            ),
            (GenerateKind::Constructor, EditorLanguage::Rust) => format!(
                "{indent}pub fn new() -> Self {{\n{indent}{unit}Self {{}}\n{indent}}}\n"
            ),
            (GenerateKind::Constructor, EditorLanguage::TypeScript | EditorLanguage::JavaScript) => format!(
                "{indent}constructor() {{\n{indent}{unit}\n{indent}}}\n"
            ),
            (GenerateKind::Constructor, EditorLanguage::Php) => format!(
                "{indent}public function __construct()\n{indent}{{\n{indent}{unit}\n{indent}}}\n"
            ),
            (GenerateKind::Constructor, EditorLanguage::Python) => format!(
                "{indent}def __init__(self) -> None:\n{indent}{unit}pass\n"
            ),
            (GenerateKind::Constructor, EditorLanguage::Java) => format!(
                "{indent}public {type_name}() {{\n{indent}{unit}\n{indent}}}\n"
            ),
            (GenerateKind::Constructor, _) => format!(
                "{indent}constructor() {{\n{indent}{unit}\n{indent}}}\n"
            ),
            (GenerateKind::GettersAndSetters, EditorLanguage::Go) => format!(
                "{indent}func (s *{type_name}) GetValue() string {{\n{indent}{unit}return s.value\n{indent}}}\n\n{indent}func (s *{type_name}) SetValue(v string) {{\n{indent}{unit}s.value = v\n{indent}}}\n"
            ),
            (GenerateKind::GettersAndSetters, EditorLanguage::Rust) => format!(
                "{indent}pub fn value(&self) -> &str {{\n{indent}{unit}&self.value\n{indent}}}\n\n{indent}pub fn set_value(&mut self, value: String) {{\n{indent}{unit}self.value = value;\n{indent}}}\n"
            ),
            (GenerateKind::GettersAndSetters, EditorLanguage::Php) => format!(
                "{indent}public function getValue(): mixed\n{indent}{{\n{indent}{unit}return $this->value;\n{indent}}}\n\n{indent}public function setValue(mixed $value): void\n{indent}{{\n{indent}{unit}$this->value = $value;\n{indent}}}\n"
            ),
            (GenerateKind::GettersAndSetters, EditorLanguage::Python) => format!(
                "{indent}@property\n{indent}def value(self):\n{indent}{unit}return self._value\n\n{indent}@value.setter\n{indent}def value(self, val):\n{indent}{unit}self._value = val\n"
            ),
            (GenerateKind::GettersAndSetters, _) => format!(
                "{indent}public getValue() {{\n{indent}{unit}return this.value;\n{indent}}}\n\n{indent}public setValue(value: any) {{\n{indent}{unit}this.value = value;\n{indent}}}\n"
            ),
            (GenerateKind::StringRepr, EditorLanguage::Go) => format!(
                "{indent}func (s *{type_name}) String() string {{\n{indent}{unit}return fmt.Sprintf(\"{type_name}{{%+v}}\", *s)\n{indent}}}\n"
            ),
            (GenerateKind::StringRepr, EditorLanguage::Rust) => format!(
                "{indent}impl std::fmt::Display for {type_name} {{\n{indent}{unit}fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n{indent}{unit}{unit}write!(f, \"{type_name}\")\n{indent}{unit}}}\n{indent}}}\n"
            ),
            (GenerateKind::StringRepr, EditorLanguage::Python) => format!(
                "{indent}def __repr__(self) -> str:\n{indent}{unit}return f\"{type_name}()\"\n"
            ),
            (GenerateKind::StringRepr, EditorLanguage::Php) => format!(
                "{indent}public function __toString(): string\n{indent}{{\n{indent}{unit}return self::class;\n{indent}}}\n"
            ),
            (GenerateKind::StringRepr, _) => format!(
                "{indent}toString(): string {{\n{indent}{unit}return `{type_name}()`;\n{indent}}}\n"
            ),
            (GenerateKind::UnitTest, EditorLanguage::Go) => format!(
                "{indent}func Test{type_name}(t *testing.T) {{\n{indent}{unit}t.Helper()\n{indent}}}\n"
            ),
            (GenerateKind::UnitTest, EditorLanguage::Rust) => format!(
                "{indent}#[test]\n{indent}fn test_{}() {{\n{indent}{unit}assert!(true);\n{indent}}}\n",
                type_name.to_ascii_lowercase()
            ),
            (GenerateKind::UnitTest, EditorLanguage::Python) => format!(
                "{indent}def test_{}():\n{indent}{unit}assert True\n",
                type_name.to_ascii_lowercase()
            ),
            (GenerateKind::UnitTest, EditorLanguage::Php) => format!(
                "{indent}public function test{type_name}(): void\n{indent}{{\n{indent}{unit}$this->assertTrue(true);\n{indent}}}\n"
            ),
            (GenerateKind::UnitTest, EditorLanguage::Java) => format!(
                "{indent}@Test\n{indent}void test{type_name}() {{\n{indent}{unit}\n{indent}}}\n"
            ),
            (GenerateKind::UnitTest, _) => format!(
                "{indent}describe('{type_name}', () => {{\n{indent}{unit}it('works', () => {{\n{indent}{unit}{unit}expect(true).toBe(true);\n{indent}{unit}}});\n{indent}}});\n"
            ),
        };

        let insert_pos = ls;
        self.apply_edits(
            "Generate code",
            vec![TextEdit::insert(insert_pos, snippet.clone())],
            ts,
        )?;
        self.cursors = CursorSet::new(insert_pos + snippet.len());
        Ok(kind.label(self.language).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progressive_extend_selection_and_matching_brackets() {
        let code = "fn run() {\n    let msg = foo.bar(\"hello world\");\n}\n";
        let off = code.find("hello").unwrap() + 2;
        let s1 = compute_extended_selection(code, off..off);
        assert_eq!(&code[s1.clone()], "hello");
        let s2 = compute_extended_selection(code, s1);
        assert_eq!(&code[s2.clone()], "hello world");
        let s3 = compute_extended_selection(code, s2);
        assert_eq!(&code[s3.clone()], "\"hello world\"");
        let s4 = compute_extended_selection(code, s3);
        assert_eq!(&code[s4.clone()], "(\"hello world\")");

        let open_b = code.find('{').unwrap();
        let close_b = code.rfind('}').unwrap();
        assert_eq!(find_matching_bracket(code, open_b), Some((open_b, close_b)));
        assert_eq!(
            find_matching_bracket(code, close_b),
            Some((open_b, close_b))
        );
    }

    #[test]
    fn duplicate_delete_move_comment_join_case_and_autopairs() {
        let mut doc = EditorDocument::from_text("let a = 1;\nlet b = 2;\n", EditorLanguage::Rust);
        doc.cursors = CursorSet::new(4);
        doc.duplicate_line_or_selection(1).unwrap();
        assert_eq!(
            doc.buffer.to_string(),
            "let a = 1;\nlet a = 1;\nlet b = 2;\n"
        );

        doc.delete_line(2).unwrap();
        assert_eq!(doc.buffer.to_string(), "let a = 1;\nlet b = 2;\n");

        doc.cursors = CursorSet::new(0);
        assert!(doc.move_lines(false, 3).unwrap());
        assert_eq!(doc.buffer.to_string(), "let b = 2;\nlet a = 1;\n");

        doc.cursors = CursorSet::new(0);
        doc.toggle_line_comment(4).unwrap();
        assert!(doc.buffer.to_string().starts_with("// let b = 2;"));
        doc.cursors = CursorSet::new(0);
        doc.toggle_line_comment(5).unwrap();
        assert!(doc.buffer.to_string().starts_with("let b = 2;"));

        doc.cursors = CursorSet::new(0);
        doc.join_lines(6).unwrap();
        assert_eq!(doc.buffer.to_string(), "let b = 2; let a = 1;\n");

        // Auto-closing pair & smart backspace
        let mut d2 = EditorDocument::from_text("fn f() ", EditorLanguage::Rust);
        d2.cursors = CursorSet::new(7);
        assert!(d2.type_char_smart('{', 10).unwrap());
        assert_eq!(d2.buffer.to_string(), "fn f() {}");
        assert_eq!(d2.cursors.primary().head, 8);
        d2.smart_enter(4, true, 11).unwrap();
        assert_eq!(d2.buffer.to_string(), "fn f() {\n    \n}");
    }

    #[test]
    fn in_file_find_and_generate_code() {
        let mut doc = EditorDocument::from_text(
            "struct User {\n    name: String,\n}\n",
            EditorLanguage::Rust,
        );
        let matches = find_all_in_buffer(
            &doc.buffer,
            "user",
            &DocumentFindOptions {
                case_sensitive: false,
                whole_word: true,
                is_regex: false,
            },
        )
        .unwrap();
        assert_eq!(matches.len(), 1);

        doc.cursors = CursorSet::new(doc.buffer.len_bytes());
        doc.generate_code(GenerateKind::UnitTest, 20).unwrap();
        assert!(doc.buffer.to_string().contains("#[test]"));
    }
}
