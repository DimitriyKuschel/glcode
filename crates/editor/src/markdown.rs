//! Clean-room CommonMark + GitHub Flavored Markdown (GFM) parser, AST, formatter,
//! and editing helpers for GLCode's built-in Markdown WYSIWYG & Live Preview plugin.
//!
//! Zero external dependencies, backend-agnostic, deterministic, and fast enough to
//! re-parse on every keystroke in Live Split and WYSIWYG modes.

use serde::{Deserialize, Serialize};

/// Preferred view mode for Markdown files when `glcode.lang.markdown` is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MarkdownViewMode {
    /// Visual rich-text WYSIWYG editor backed by bidirectional Markdown sync.
    Wysiwyg,
    /// Live side-by-side split: Markdown source code + live rendered preview.
    #[default]
    LiveSplit,
    /// Full-pane rendered Markdown preview.
    Preview,
    /// Pure Markdown source code editor.
    Source,
}

impl MarkdownViewMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "wysiwyg" | "visual" | "rich" => Self::Wysiwyg,
            "preview" | "rendered" | "render" => Self::Preview,
            "source" | "code" | "raw" => Self::Source,
            _ => Self::LiveSplit,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wysiwyg => "wysiwyg",
            Self::LiveSplit => "live",
            Self::Preview => "preview",
            Self::Source => "source",
        }
    }
}

/// Column alignment in a GFM Markdown table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableAlign {
    Left,
    Center,
    Right,
}

/// Normal blockquote or GitHub-style alert callout (`> [!NOTE]`, `> [!WARNING]`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuoteKind {
    Normal,
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

/// Parsed Markdown document containing ordered top-level blocks and total source line count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdDocument {
    pub blocks: Vec<MdBlock>,
    pub total_lines: usize,
}

/// Top-level Markdown block AST node with 0-based `source_line` for scroll sync and click-to-jump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MdBlock {
    Heading {
        level: u8,
        inlines: Vec<MdInline>,
        source_line: usize,
    },
    Paragraph {
        inlines: Vec<MdInline>,
        source_line: usize,
    },
    CodeBlock {
        lang: String,
        code: String,
        source_line: usize,
    },
    Blockquote {
        kind: QuoteKind,
        blocks: Vec<MdBlock>,
        source_line: usize,
    },
    List {
        ordered: bool,
        start: usize,
        items: Vec<MdListItem>,
        source_line: usize,
    },
    Table {
        headers: Vec<Vec<MdInline>>,
        alignments: Vec<TableAlign>,
        rows: Vec<Vec<Vec<MdInline>>>,
        source_line: usize,
    },
    ThematicBreak {
        source_line: usize,
    },
}

impl MdBlock {
    pub fn source_line(&self) -> usize {
        match self {
            Self::Heading { source_line, .. }
            | Self::Paragraph { source_line, .. }
            | Self::CodeBlock { source_line, .. }
            | Self::Blockquote { source_line, .. }
            | Self::List { source_line, .. }
            | Self::Table { source_line, .. }
            | Self::ThematicBreak { source_line } => *source_line,
        }
    }
}

/// An item in a bullet, numbered, or task checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdListItem {
    /// Visual nesting depth (`0` = top-level, `1` = 2-space/4-space nested, etc.).
    pub indent: usize,
    /// `Some(false)` for `- [ ]`, `Some(true)` for `- [x]`, `None` for normal list item.
    pub checked: Option<bool>,
    /// Ordinal prefix for ordered lists (`1`, `2`, ...).
    pub number: Option<usize>,
    pub inlines: Vec<MdInline>,
    pub source_line: usize,
}

/// Inline Markdown rich-text span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MdInline {
    Text(String),
    Bold(Vec<MdInline>),
    Italic(Vec<MdInline>),
    BoldItalic(Vec<MdInline>),
    Strikethrough(Vec<MdInline>),
    Code(String),
    Link { label: Vec<MdInline>, url: String },
    Image { alt: String, url: String },
    HardBreak,
}

/// Toolbar formatting action applicable to Markdown source selections or lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdFormatAction {
    Heading(u8),
    Paragraph,
    Bold,
    Italic,
    Strikethrough,
    InlineCode,
    BulletList,
    NumberedList,
    TaskList,
    Blockquote,
    CodeBlock,
    Link,
    Image,
    Table,
    HorizontalRule,
}

/// Statistics for a Markdown document: `(word_count, char_count, estimated_reading_minutes)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownStats {
    pub words: usize,
    pub chars: usize,
    pub reading_minutes: usize,
}

/// Computes word count, character count, and estimated reading time (~200 wpm, min 1 min if non-empty).
pub fn markdown_stats(src: &str) -> MarkdownStats {
    let words = src.split_whitespace().count();
    let chars = src.chars().count();
    let reading_minutes = if words == 0 {
        0
    } else {
        words.div_ceil(200).max(1)
    };
    MarkdownStats {
        words,
        chars,
        reading_minutes,
    }
}

/// Parses CommonMark + GFM Markdown source text into an [`MdDocument`] block AST.
pub fn parse_markdown(src: &str) -> MdDocument {
    let lines: Vec<&str> = src.lines().collect();
    let total_lines = lines.len();
    let blocks = parse_blocks(&lines, 0);
    MdDocument {
        blocks,
        total_lines,
    }
}

fn parse_blocks(lines: &[&str], line_offset: usize) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();

        // Skip blank lines
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~)
        if let Some((fence_ch, fence_len, lang)) = parse_fence_open(trimmed) {
            let start_line = line_offset + i;
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                let candidate = lines[i].trim();
                if is_fence_close(candidate, fence_ch, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock {
                lang,
                code: code_lines.join("\n"),
                source_line: start_line,
            });
            continue;
        }

        // 2. ATX Heading (# .. ######)
        if let Some((level, content)) = parse_atx_heading(trimmed) {
            blocks.push(MdBlock::Heading {
                level,
                inlines: parse_inlines(content),
                source_line: line_offset + i,
            });
            i += 1;
            continue;
        }

        // 3. Thematic break (---, ***, ___)
        if is_thematic_break(trimmed) {
            blocks.push(MdBlock::ThematicBreak {
                source_line: line_offset + i,
            });
            i += 1;
            continue;
        }

        // 4. Blockquote / GitHub Alert (`> ...`)
        if trimmed.starts_with('>') {
            let start_line = line_offset + i;
            let mut q_lines: Vec<&str> = Vec::new();
            while i < lines.len() {
                let lt = lines[i].trim_start();
                if let Some(rest) = lt.strip_prefix('>') {
                    let stripped = rest.strip_prefix(' ').unwrap_or(rest);
                    q_lines.push(stripped);
                    i += 1;
                } else {
                    break;
                }
            }
            let (kind, inner_start) = detect_alert_kind(&q_lines);
            let inner = parse_blocks(&q_lines[inner_start..], start_line + inner_start);
            blocks.push(MdBlock::Blockquote {
                kind,
                blocks: inner,
                source_line: start_line,
            });
            continue;
        }

        // 5. GFM Table (header row + delimiter row `| --- | :---: |`)
        if i + 1 < lines.len() && is_table_header_pair(lines[i], lines[i + 1]) {
            let start_line = line_offset + i;
            let headers = split_table_row(lines[i])
                .into_iter()
                .map(|cell| parse_inlines(&cell))
                .collect::<Vec<_>>();
            let alignments = parse_table_alignments(lines[i + 1], headers.len());
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let lt = lines[i].trim();
                if lt.is_empty() || !lt.contains('|') {
                    break;
                }
                let mut cells = split_table_row(lines[i])
                    .into_iter()
                    .map(|cell| parse_inlines(&cell))
                    .collect::<Vec<_>>();
                while cells.len() < headers.len() {
                    cells.push(Vec::new());
                }
                cells.truncate(headers.len());
                rows.push(cells);
                i += 1;
            }
            blocks.push(MdBlock::Table {
                headers,
                alignments,
                rows,
                source_line: start_line,
            });
            continue;
        }

        // 6. Setext heading (`Title\n===` or `Subtitle\n---`)
        if i + 1 < lines.len() {
            let next_t = lines[i + 1].trim();
            if is_setext_underline(next_t, '=') {
                blocks.push(MdBlock::Heading {
                    level: 1,
                    inlines: parse_inlines(trimmed),
                    source_line: line_offset + i,
                });
                i += 2;
                continue;
            } else if is_setext_underline(next_t, '-') && parse_list_line(raw).is_none() {
                blocks.push(MdBlock::Heading {
                    level: 2,
                    inlines: parse_inlines(trimmed),
                    source_line: line_offset + i,
                });
                i += 2;
                continue;
            }
        }

        // 7. Lists (bullet, ordered, task)
        if let Some(first) = parse_list_line(raw) {
            let start_line = line_offset + i;
            let ordered = first.ordered;
            let start_num = first.number.unwrap_or(1);
            let mut items = Vec::new();
            while i < lines.len() {
                if let Some(parsed) = parse_list_line(lines[i]) {
                    // Break into a new list if top-level list kind switches
                    if parsed.indent == 0 && parsed.ordered != ordered && !items.is_empty() {
                        break;
                    }
                    let item_line = line_offset + i;
                    let mut text = parsed.content.to_string();
                    i += 1;
                    // Collect wrapped continuation lines indented beneath this item
                    while i < lines.len() {
                        let cont = lines[i];
                        if cont.trim().is_empty()
                            || parse_list_line(cont).is_some()
                            || parse_fence_open(cont.trim()).is_some()
                            || parse_atx_heading(cont.trim()).is_some()
                            || cont.trim_start().starts_with('>')
                            || is_thematic_break(cont.trim())
                        {
                            break;
                        }
                        if cont.starts_with("  ") || cont.starts_with('\t') {
                            text.push(' ');
                            text.push_str(cont.trim());
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    items.push(MdListItem {
                        indent: parsed.indent,
                        checked: parsed.checked,
                        number: parsed.number,
                        inlines: parse_inlines(&text),
                        source_line: item_line,
                    });
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::List {
                ordered,
                start: start_num,
                items,
                source_line: start_line,
            });
            continue;
        }

        // 8. Paragraph (collect consecutive text lines until another block starts)
        let start_line = line_offset + i;
        let mut para_lines: Vec<&str> = Vec::new();
        while i < lines.len() {
            let l = lines[i];
            let lt = l.trim();
            if lt.is_empty() {
                break;
            }
            if !para_lines.is_empty()
                && (parse_fence_open(lt).is_some()
                    || parse_atx_heading(lt).is_some()
                    || is_thematic_break(lt)
                    || lt.starts_with('>')
                    || parse_list_line(l).is_some()
                    || (i + 1 < lines.len() && is_table_header_pair(l, lines[i + 1])))
            {
                break;
            }
            para_lines.push(l);
            i += 1;
        }
        let inlines = parse_paragraph_inlines(&para_lines);
        blocks.push(MdBlock::Paragraph {
            inlines,
            source_line: start_line,
        });
    }

    blocks
}

fn parse_paragraph_inlines(lines: &[&str]) -> Vec<MdInline> {
    let mut combined = String::new();
    let mut hard_breaks_after: Vec<bool> = Vec::with_capacity(lines.len());
    for l in lines {
        let is_hard = l.ends_with("  ") || l.ends_with('\\');
        hard_breaks_after.push(is_hard);
    }
    let mut result = Vec::new();
    for (idx, l) in lines.iter().enumerate() {
        let clean = if l.ends_with('\\') {
            l.trim_end_matches('\\').trim_start()
        } else {
            l.trim()
        };
        if !combined.is_empty() {
            combined.push(' ');
        }
        combined.push_str(clean);
        if hard_breaks_after[idx] && idx + 1 < lines.len() {
            result.extend(parse_inlines(&combined));
            result.push(MdInline::HardBreak);
            combined.clear();
        }
    }
    if !combined.is_empty() {
        result.extend(parse_inlines(&combined));
    }
    result
}

fn detect_alert_kind(q_lines: &[&str]) -> (QuoteKind, usize) {
    let Some(first) = q_lines.first() else {
        return (QuoteKind::Normal, 0);
    };
    let kind = match first.trim().to_ascii_uppercase().as_str() {
        "[!NOTE]" => QuoteKind::Note,
        "[!TIP]" => QuoteKind::Tip,
        "[!IMPORTANT]" => QuoteKind::Important,
        "[!WARNING]" => QuoteKind::Warning,
        "[!CAUTION]" => QuoteKind::Caution,
        _ => return (QuoteKind::Normal, 0),
    };
    (kind, 1)
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    // Backtick fence info string cannot contain backticks
    if first == '`' && rest.contains('`') {
        return None;
    }
    let lang = rest.split_whitespace().next().unwrap_or("").to_string();
    Some((first, count, lang))
}

fn is_fence_close(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let content = rest.trim().trim_end_matches('#').trim();
    Some((hashes as u8, content))
}

fn is_thematic_break(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    matches!(first, '-' | '*' | '_') && chars.iter().all(|&c| c == first)
}

fn is_setext_underline(trimmed: &str, ch: char) -> bool {
    trimmed.len() >= 3 && trimmed.chars().all(|c| c == ch)
}

struct ParsedListLine<'a> {
    indent: usize,
    ordered: bool,
    number: Option<usize>,
    checked: Option<bool>,
    content: &'a str,
}

fn parse_list_line(raw: &str) -> Option<ParsedListLine<'_>> {
    let mut leading_spaces = 0usize;
    let mut byte_idx = 0usize;
    for (idx, ch) in raw.char_indices() {
        match ch {
            ' ' => {
                leading_spaces += 1;
                byte_idx = idx + 1;
            }
            '\t' => {
                leading_spaces += 4;
                byte_idx = idx + 1;
            }
            _ => break,
        }
    }
    let rest = &raw[byte_idx..];
    let indent = leading_spaces / 2;

    // Unordered: `- `, `* `, `+ `
    if let Some(after) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        let (checked, content) = parse_task_prefix(after);
        return Some(ParsedListLine {
            indent,
            ordered: false,
            number: None,
            checked,
            content,
        });
    }

    // Ordered: `1. ` or `1) `
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 9 {
        let after_digits = &rest[digits..];
        if let Some(after) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
        {
            let num = rest[..digits].parse::<usize>().ok();
            let (checked, content) = parse_task_prefix(after);
            return Some(ParsedListLine {
                indent,
                ordered: true,
                number: num,
                checked,
                content,
            });
        }
    }
    None
}

fn parse_task_prefix(s: &str) -> (Option<bool>, &str) {
    if let Some(rest) = s.strip_prefix("[ ] ") {
        (Some(false), rest)
    } else if let Some(rest) = s.strip_prefix("[x] ").or_else(|| s.strip_prefix("[X] ")) {
        (Some(true), rest)
    } else if s == "[ ]" {
        (Some(false), "")
    } else if s == "[x]" || s == "[X]" {
        (Some(true), "")
    } else {
        (None, s)
    }
}

fn is_table_header_pair(header: &str, delim: &str) -> bool {
    let ht = header.trim();
    let dt = delim.trim();
    if !ht.contains('|') || !dt.contains('-') {
        return false;
    }
    let h_cells = split_table_row(ht);
    let d_cells = split_table_row(dt);
    if h_cells.is_empty() || d_cells.len() != h_cells.len() {
        return false;
    }
    d_cells.iter().all(|c| {
        let t = c.trim();
        let inner = t.trim_start_matches(':').trim_end_matches(':');
        !inner.is_empty() && inner.chars().all(|ch| ch == '-')
    })
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or_else(|| trimmed.strip_prefix('|').unwrap_or(trimmed));
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    let mut in_code = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '`' {
            in_code = !in_code;
            cur.push(ch);
            continue;
        }
        if ch == '|' && !in_code {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_table_alignments(delim: &str, cols: usize) -> Vec<TableAlign> {
    let mut out: Vec<TableAlign> = split_table_row(delim)
        .into_iter()
        .map(|c| {
            let t = c.trim();
            let left = t.starts_with(':');
            let right = t.ends_with(':');
            match (left, right) {
                (true, true) => TableAlign::Center,
                (false, true) => TableAlign::Right,
                _ => TableAlign::Left,
            }
        })
        .collect();
    while out.len() < cols {
        out.push(TableAlign::Left);
    }
    out.truncate(cols);
    out
}

/// Parses inline Markdown spans (`**bold**`, `*italic*`, `~~strike~~`, `` `code` ``,
/// `[label](url)`, `![alt](url)`, bare `https://` links, and backslash escapes).
pub fn parse_inlines(input: &str) -> Vec<MdInline> {
    let mut out = Vec::new();
    let mut text_buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    let flush_text = |buf: &mut String, out: &mut Vec<MdInline>| {
        if !buf.is_empty() {
            out.push(MdInline::Text(std::mem::take(buf)));
        }
    };

    while i < bytes.len() {
        let rest = &input[i..];

        // Backslash escape for ASCII punctuation
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            text_buf.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }

        // Inline code span (supports single or multi-backtick spans)
        if bytes[i] == b'`' {
            let tick_len = rest.bytes().take_while(|&b| b == b'`').count();
            let delim = &rest[..tick_len];
            if let Some(end_rel) = rest[tick_len..].find(delim) {
                flush_text(&mut text_buf, &mut out);
                let code = &rest[tick_len..tick_len + end_rel];
                let trimmed = if code.len() >= 2 && code.starts_with(' ') && code.ends_with(' ') {
                    &code[1..code.len() - 1]
                } else {
                    code
                };
                out.push(MdInline::Code(trimmed.to_string()));
                i += tick_len + end_rel + tick_len;
                continue;
            }
        }

        // Image: `![alt](url)`
        if rest.starts_with("![") {
            if let Some((alt, url, consumed)) = parse_bracket_link(&rest[1..]) {
                flush_text(&mut text_buf, &mut out);
                out.push(MdInline::Image { alt, url });
                i += 1 + consumed;
                continue;
            }
        }

        // Link: `[label](url)`
        if bytes[i] == b'[' {
            if let Some((label_raw, url, consumed)) = parse_bracket_link(rest) {
                flush_text(&mut text_buf, &mut out);
                out.push(MdInline::Link {
                    label: parse_inlines(&label_raw),
                    url,
                });
                i += consumed;
                continue;
            }
        }

        // Bold + Italic: `***...***` or `___...___`
        if rest.starts_with("***") || rest.starts_with("___") {
            let marker = &rest[..3];
            if let Some(end_rel) = find_closing_delim(&rest[3..], marker) {
                flush_text(&mut text_buf, &mut out);
                out.push(MdInline::BoldItalic(parse_inlines(&rest[3..3 + end_rel])));
                i += 3 + end_rel + 3;
                continue;
            }
        }

        // Bold: `**...**` or `__...__`
        if rest.starts_with("**") || rest.starts_with("__") {
            let marker = &rest[..2];
            if let Some(end_rel) = find_closing_delim(&rest[2..], marker) {
                flush_text(&mut text_buf, &mut out);
                out.push(MdInline::Bold(parse_inlines(&rest[2..2 + end_rel])));
                i += 2 + end_rel + 2;
                continue;
            }
        }

        // Strikethrough: `~~...~~`
        if let Some(after_tilde) = rest.strip_prefix("~~") {
            if let Some(end_rel) = find_closing_delim(after_tilde, "~~") {
                flush_text(&mut text_buf, &mut out);
                out.push(MdInline::Strikethrough(parse_inlines(
                    &after_tilde[..end_rel],
                )));
                i += 2 + end_rel + 2;
                continue;
            }
        }

        // Italic: `*...*` or `_..._` (avoid breaking snake_case_identifiers)
        if bytes[i] == b'*'
            || (bytes[i] == b'_' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()))
        {
            let ch = bytes[i] as char;
            let marker = &rest[..1];
            if rest.len() > 1 && !rest[1..].starts_with(char::is_whitespace) {
                if let Some(end_rel) = find_closing_single_emphasis(&rest[1..], ch) {
                    let after_idx = i + 1 + end_rel + 1;
                    let valid_underscore_end = ch != '_'
                        || after_idx >= bytes.len()
                        || !bytes[after_idx].is_ascii_alphanumeric();
                    if valid_underscore_end && end_rel > 0 {
                        flush_text(&mut text_buf, &mut out);
                        let _ = marker;
                        out.push(MdInline::Italic(parse_inlines(&rest[1..1 + end_rel])));
                        i += 1 + end_rel + 1;
                        continue;
                    }
                }
            }
        }

        // Bare URL autolink: `https://...` or `http://...`
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let url_len = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                .unwrap_or(rest.len());
            let mut url = &rest[..url_len];
            // Strip trailing sentence punctuation
            url = url.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
            if url.len() > 8 {
                flush_text(&mut text_buf, &mut out);
                out.push(MdInline::Link {
                    label: vec![MdInline::Text(url.to_string())],
                    url: url.to_string(),
                });
                i += url.len();
                continue;
            }
        }

        // Advance one UTF-8 character
        let ch = rest.chars().next().unwrap();
        text_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_text(&mut text_buf, &mut out);
    out
}

fn find_closing_delim(haystack: &str, marker: &str) -> Option<usize> {
    let mut pos = 0;
    while pos < haystack.len() {
        let rest = &haystack[pos..];
        if rest.starts_with('\\') && rest.len() >= 2 {
            let next_ch = rest[1..].chars().next().unwrap();
            pos += 1 + next_ch.len_utf8();
            continue;
        }
        if rest.starts_with(marker) && pos > 0 {
            return Some(pos);
        }
        let ch = rest.chars().next().unwrap();
        pos += ch.len_utf8();
    }
    None
}

fn find_closing_single_emphasis(haystack: &str, ch: char) -> Option<usize> {
    let mut pos = 0;
    let mut prev_ws = false;
    while pos < haystack.len() {
        let rest = &haystack[pos..];
        if rest.starts_with('\\') && rest.len() >= 2 {
            let next_ch = rest[1..].chars().next().unwrap();
            pos += 1 + next_ch.len_utf8();
            prev_ws = false;
            continue;
        }
        if let Some(after_tick) = rest.strip_prefix('`') {
            if let Some(end_tick) = after_tick.find('`') {
                pos += 1 + end_tick + 1;
                prev_ws = false;
                continue;
            }
        }
        let c = rest.chars().next().unwrap();
        if c == ch && !prev_ws {
            // Skip doubled delimiter (`**`) when searching for single `*`
            if rest[c.len_utf8()..].starts_with(ch) {
                pos += c.len_utf8() * 2;
                prev_ws = false;
                continue;
            }
            return Some(pos);
        }
        prev_ws = c.is_whitespace();
        pos += c.len_utf8();
    }
    None
}

fn parse_bracket_link(s: &str) -> Option<(String, String, usize)> {
    if !s.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    let mut close_bracket = None;
    let mut i = 0;
    while i < s.len() {
        let ch = s[i..].chars().next().unwrap();
        if ch == '\\' && i + 1 < s.len() {
            let next = s[i + 1..].chars().next().unwrap();
            i += 1 + next.len_utf8();
            continue;
        }
        if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            depth -= 1;
            if depth == 0 {
                close_bracket = Some(i);
                break;
            }
        }
        i += ch.len_utf8();
    }
    let cb = close_bracket?;
    let after = &s[cb + 1..];
    if !after.starts_with('(') {
        return None;
    }
    let mut p_depth = 0usize;
    let mut close_paren = None;
    let mut j = 0;
    while j < after.len() {
        let ch = after[j..].chars().next().unwrap();
        if ch == '(' {
            p_depth += 1;
        } else if ch == ')' {
            p_depth -= 1;
            if p_depth == 0 {
                close_paren = Some(j);
                break;
            }
        }
        j += ch.len_utf8();
    }
    let cp = close_paren?;
    let label = s[1..cb].to_string();
    let raw_dest = after[1..cp].trim();
    // Strip optional link title (`url "title"`) and angle brackets (`<url>`)
    let url = raw_dest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string();
    Some((label, url, cb + 1 + cp + 1))
}

/// Extracts plain unformatted text from inline spans (useful for headings, alt text, and search).
pub fn inlines_to_plain_text(inlines: &[MdInline]) -> String {
    let mut out = String::new();
    for span in inlines {
        match span {
            MdInline::Text(t) | MdInline::Code(t) => out.push_str(t),
            MdInline::Bold(c)
            | MdInline::Italic(c)
            | MdInline::BoldItalic(c)
            | MdInline::Strikethrough(c)
            | MdInline::Link { label: c, .. } => out.push_str(&inlines_to_plain_text(c)),
            MdInline::Image { alt, .. } => out.push_str(alt),
            MdInline::HardBreak => out.push('\n'),
        }
    }
    out
}

/// Toggles a GFM task checkbox (`- [ ]` <-> `- [x]`) on the 0-based `line_idx` of `src`.
/// Returns `Some(updated_source)` if that line contained a task checkbox, `None` otherwise.
pub fn toggle_task_checkbox(src: &str, line_idx: usize) -> Option<String> {
    let has_trailing_nl = src.ends_with('\n');
    let mut lines: Vec<String> = src.lines().map(str::to_string).collect();
    let line = lines.get_mut(line_idx)?;

    let replaced = if let Some(pos) = find_task_box_offset(line) {
        let ch = line.as_bytes()[pos + 1];
        let next_ch = if ch == b' ' { 'x' } else { ' ' };
        let mut updated = String::with_capacity(line.len());
        updated.push_str(&line[..pos + 1]);
        updated.push(next_ch);
        updated.push_str(&line[pos + 2..]);
        *line = updated;
        true
    } else {
        false
    };

    if !replaced {
        return None;
    }

    let mut out = lines.join("\n");
    if has_trailing_nl {
        out.push('\n');
    }
    Some(out)
}

fn find_task_box_offset(line: &str) -> Option<usize> {
    let trimmed_start = line.len() - line.trim_start().len();
    let rest = &line[trimmed_start..];
    let after_marker_offset =
        if rest.starts_with("- ") || rest.starts_with("* ") || rest.starts_with("+ ") {
            trimmed_start + 2
        } else {
            let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && (rest[digits..].starts_with(". ") || rest[digits..].starts_with(") "))
            {
                trimmed_start + digits + 2
            } else {
                return None;
            }
        };
    let box_part = line.get(after_marker_offset..after_marker_offset + 3)?;
    if matches!(box_part, "[ ]" | "[x]" | "[X]") {
        Some(after_marker_offset)
    } else {
        None
    }
}

/// Applies a Markdown formatting action to `src` at byte selection `[sel_start..sel_end]`.
/// Returns `(new_source, new_sel_start, new_sel_end)`.
pub fn apply_markdown_format(
    src: &str,
    sel_start: usize,
    sel_end: usize,
    action: MdFormatAction,
) -> (String, usize, usize) {
    let len = src.len();
    let a = snap_char_boundary(src, sel_start.min(sel_end).min(len));
    let b = snap_char_boundary(src, sel_start.max(sel_end).min(len));

    match action {
        MdFormatAction::Bold => wrap_inline(src, a, b, "**", "**", "bold text"),
        MdFormatAction::Italic => wrap_inline(src, a, b, "*", "*", "italic text"),
        MdFormatAction::Strikethrough => wrap_inline(src, a, b, "~~", "~~", "strikethrough"),
        MdFormatAction::InlineCode => wrap_inline(src, a, b, "`", "`", "code"),
        MdFormatAction::Link => {
            if a == b {
                let ins = "[link text](https://)";
                let out = format!("{}{ins}{}", &src[..a], &src[b..]);
                (out, a + 1, a + 10)
            } else {
                let selected = &src[a..b];
                let ins = format!("[{selected}](https://)");
                let url_start = a + selected.len() + 3;
                let url_end = url_start + 8;
                let out = format!("{}{ins}{}", &src[..a], &src[b..]);
                (out, url_start, url_end)
            }
        }
        MdFormatAction::Image => {
            let alt = if a == b { "alt text" } else { &src[a..b] };
            let ins = format!("![{alt}](path/to/image.png)");
            let url_start = a + alt.len() + 4;
            let url_end = url_start + "path/to/image.png".len();
            let out = format!("{}{ins}{}", &src[..a], &src[b..]);
            (out, url_start, url_end)
        }
        MdFormatAction::Heading(level) => {
            let lvl = level.clamp(1, 6) as usize;
            let prefix = format!("{} ", "#".repeat(lvl));
            set_line_prefix(src, a, b, &prefix)
        }
        MdFormatAction::Paragraph => strip_block_prefix(src, a, b),
        MdFormatAction::BulletList => toggle_lines_prefix(src, a, b, "- "),
        MdFormatAction::NumberedList => toggle_numbered_lines(src, a, b),
        MdFormatAction::TaskList => toggle_lines_prefix(src, a, b, "- [ ] "),
        MdFormatAction::Blockquote => toggle_lines_prefix(src, a, b, "> "),
        MdFormatAction::CodeBlock => {
            let selected = if a == b { "code here" } else { &src[a..b] };
            let needs_lead_nl = a > 0 && !src[..a].ends_with('\n');
            let lead = if needs_lead_nl { "\n" } else { "" };
            let ins = format!("{lead}```\n{selected}\n```\n");
            let code_start = a + lead.len() + 4;
            let code_end = code_start + selected.len();
            let out = format!("{}{ins}{}", &src[..a], &src[b..]);
            (out, code_start, code_end)
        }
        MdFormatAction::Table => {
            let needs_lead_nl = a > 0 && !src[..a].ends_with('\n');
            let lead = if needs_lead_nl { "\n\n" } else { "" };
            let ins = format!(
                "{lead}| Column 1 | Column 2 | Column 3 |\n| --- | --- | --- |\n| Cell 1 | Cell 2 | Cell 3 |\n"
            );
            let sel_s = a + lead.len() + 2;
            let out = format!("{}{ins}{}", &src[..a], &src[b..]);
            (out, sel_s, sel_s + 8)
        }
        MdFormatAction::HorizontalRule => {
            let needs_lead_nl = a > 0 && !src[..a].ends_with('\n');
            let lead = if needs_lead_nl { "\n\n" } else { "" };
            let ins = format!("{lead}---\n\n");
            let caret = a + ins.len();
            let out = format!("{}{ins}{}", &src[..a], &src[b..]);
            (out, caret, caret)
        }
    }
}

fn snap_char_boundary(s: &str, mut idx: usize) -> usize {
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn wrap_inline(
    src: &str,
    a: usize,
    b: usize,
    open: &str,
    close: &str,
    placeholder: &str,
) -> (String, usize, usize) {
    // Toggle off if selection is already wrapped by open..close
    // Compare bytes: `a - open.len()` / `b + close.len()` can fall inside a multi-byte
    // character next to the selection (Cyrillic, CJK, emoji), where `&str` slicing panics.
    let bytes = src.as_bytes();
    if a >= open.len()
        && b + close.len() <= src.len()
        && &bytes[a - open.len()..a] == open.as_bytes()
        && &bytes[b..b + close.len()] == close.as_bytes()
    {
        let out = format!(
            "{}{}{}",
            &src[..a - open.len()],
            &src[a..b],
            &src[b + close.len()..]
        );
        return (out, a - open.len(), b - open.len());
    }
    let body = if a == b { placeholder } else { &src[a..b] };
    let out = format!("{}{open}{body}{close}{}", &src[..a], &src[b..]);
    let new_a = a + open.len();
    let new_b = new_a + body.len();
    (out, new_a, new_b)
}

fn line_bounds_for_range(src: &str, a: usize, b: usize) -> (usize, usize) {
    let start = src[..a].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let end = src[b..].find('\n').map(|p| b + p).unwrap_or(src.len());
    (start, end)
}

fn strip_heading_prefix(line: &str) -> &str {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        &trimmed[hashes + 1..]
    } else {
        line
    }
}

fn set_line_prefix(src: &str, a: usize, b: usize, prefix: &str) -> (String, usize, usize) {
    let (ls, le) = line_bounds_for_range(src, a, b);
    let slice = &src[ls..le];
    let updated: Vec<String> = slice
        .split('\n')
        .map(|line| {
            let clean = strip_heading_prefix(line);
            if line.starts_with(prefix) {
                clean.to_string()
            } else {
                format!("{prefix}{clean}")
            }
        })
        .collect();
    let rep = updated.join("\n");
    let end = ls + rep.len();
    let out = format!("{}{rep}{}", &src[..ls], &src[le..]);
    (out, ls, end)
}

fn strip_block_prefix(src: &str, a: usize, b: usize) -> (String, usize, usize) {
    let (ls, le) = line_bounds_for_range(src, a, b);
    let slice = &src[ls..le];
    let updated: Vec<String> = slice
        .split('\n')
        .map(|line| {
            let s = strip_heading_prefix(line);
            let s = s.strip_prefix("> ").unwrap_or(s);
            let s = s
                .strip_prefix("- [ ] ")
                .or_else(|| s.strip_prefix("- [x] "))
                .or_else(|| s.strip_prefix("- [X] "))
                .or_else(|| s.strip_prefix("- "))
                .or_else(|| s.strip_prefix("* "))
                .unwrap_or(s);
            s.to_string()
        })
        .collect();
    let rep = updated.join("\n");
    let end = ls + rep.len();
    let out = format!("{}{rep}{}", &src[..ls], &src[le..]);
    (out, ls, end)
}

fn toggle_lines_prefix(src: &str, a: usize, b: usize, prefix: &str) -> (String, usize, usize) {
    let (ls, le) = line_bounds_for_range(src, a, b);
    let slice = &src[ls..le];
    let lines: Vec<&str> = slice.split('\n').collect();
    let all_have = lines.iter().all(|l| l.starts_with(prefix));
    let updated: Vec<String> = lines
        .into_iter()
        .map(|l| {
            if all_have {
                l.strip_prefix(prefix).unwrap_or(l).to_string()
            } else {
                format!("{prefix}{l}")
            }
        })
        .collect();
    let rep = updated.join("\n");
    let end = ls + rep.len();
    let out = format!("{}{rep}{}", &src[..ls], &src[le..]);
    (out, ls, end)
}

fn toggle_numbered_lines(src: &str, a: usize, b: usize) -> (String, usize, usize) {
    let (ls, le) = line_bounds_for_range(src, a, b);
    let slice = &src[ls..le];
    // Toggle: when every non-empty line is already numbered, remove the numbers.
    let number_prefix_len = |l: &str| -> Option<usize> {
        let digits = l.bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0 && l[digits..].starts_with(". ")).then_some(digits + 2)
    };
    let all_numbered = slice
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .all(|l| number_prefix_len(l).is_some());
    let updated: Vec<String> = slice
        .split('\n')
        .enumerate()
        .map(|(idx, l)| match (all_numbered, number_prefix_len(l)) {
            (true, Some(n)) => l[n..].to_string(),
            (true, None) => l.to_string(),
            (false, Some(n)) => format!("{}. {}", idx + 1, &l[n..]),
            (false, None) => format!("{}. {l}", idx + 1),
        })
        .collect();
    let rep = updated.join("\n");
    let end = ls + rep.len();
    let out = format!("{}{rep}{}", &src[..ls], &src[le..]);
    (out, ls, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_gfm_document_structure_and_inlines() {
        let md = r#"# GLCode Markdown

Paragraph with **bold**, *italic*, ***both***, ~~strike~~, `code`, [Docs](https://glcode.dev), and ![Logo](logo.png).

> [!TIP]
> Keyboard shortcuts work in all modes.

- [ ] First task
- [x] Done task
  - Nested bullet

1. Step one
2. Step two

```rust
fn main() {
    println!("hello");
}
```

| Name | Alignment | Score |
| :--- | :---: | ---: |
| **Go** | Center | `100` |
| Rust | Mid | 99 |

---
"#;

        let doc = parse_markdown(md);
        assert!(doc.blocks.len() >= 7, "blocks: {:?}", doc.blocks);

        assert!(matches!(
            &doc.blocks[0],
            MdBlock::Heading {
                level: 1,
                source_line: 0,
                ..
            }
        ));
        if let MdBlock::Paragraph { inlines, .. } = &doc.blocks[1] {
            assert!(inlines.iter().any(|x| matches!(x, MdInline::Bold(_))));
            assert!(inlines.iter().any(|x| matches!(x, MdInline::Italic(_))));
            assert!(inlines.iter().any(|x| matches!(x, MdInline::BoldItalic(_))));
            assert!(inlines
                .iter()
                .any(|x| matches!(x, MdInline::Strikethrough(_))));
            assert!(inlines
                .iter()
                .any(|x| matches!(x, MdInline::Code(c) if c == "code")));
            assert!(inlines
                .iter()
                .any(|x| matches!(x, MdInline::Link { url, .. } if url == "https://glcode.dev")));
            assert!(inlines.iter().any(
                |x| matches!(x, MdInline::Image { alt, url } if alt == "Logo" && url == "logo.png")
            ));
        } else {
            panic!("expected paragraph");
        }

        assert!(matches!(
            &doc.blocks[2],
            MdBlock::Blockquote {
                kind: QuoteKind::Tip,
                ..
            }
        ));

        if let MdBlock::List { ordered, items, .. } = &doc.blocks[3] {
            assert!(!ordered);
            assert_eq!(items.len(), 3);
            assert_eq!(items[0].checked, Some(false));
            assert_eq!(items[1].checked, Some(true));
            assert_eq!(items[2].indent, 1);
            assert_eq!(items[2].checked, None);
        } else {
            panic!("expected unordered list");
        }

        if let MdBlock::List { ordered, items, .. } = &doc.blocks[4] {
            assert!(*ordered);
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].number, Some(1));
            assert_eq!(items[1].number, Some(2));
        } else {
            panic!("expected ordered list");
        }

        assert!(matches!(
            &doc.blocks[5],
            MdBlock::CodeBlock { lang, .. } if lang == "rust"
        ));

        if let MdBlock::Table {
            headers,
            alignments,
            rows,
            ..
        } = &doc.blocks[6]
        {
            assert_eq!(headers.len(), 3);
            assert_eq!(
                alignments,
                &vec![TableAlign::Left, TableAlign::Center, TableAlign::Right]
            );
            assert_eq!(rows.len(), 2);
        } else {
            panic!("expected table");
        }

        assert!(matches!(&doc.blocks[7], MdBlock::ThematicBreak { .. }));
    }

    #[test]
    fn toggles_task_checkbox_and_applies_formatting_cleanly() {
        let src = "# Tasks\n- [ ] Write docs\n- [x] Ship release\n";
        let flipped = toggle_task_checkbox(src, 1).unwrap();
        assert_eq!(flipped, "# Tasks\n- [x] Write docs\n- [x] Ship release\n");
        let flipped_back = toggle_task_checkbox(&flipped, 2).unwrap();
        assert_eq!(
            flipped_back,
            "# Tasks\n- [x] Write docs\n- [ ] Ship release\n"
        );
        assert!(toggle_task_checkbox(src, 0).is_none());

        // Bold wrap & toggle unwrap
        let (bolded, a, b) = apply_markdown_format("hello world", 6, 11, MdFormatAction::Bold);
        assert_eq!(bolded, "hello **world**");
        assert_eq!(&bolded[a..b], "world");
        let (unbolded, a2, b2) = apply_markdown_format(&bolded, a, b, MdFormatAction::Bold);
        assert_eq!(unbolded, "hello world");
        assert_eq!(&unbolded[a2..b2], "world");

        // Heading prefix
        let (h2, _, _) = apply_markdown_format("Intro", 0, 5, MdFormatAction::Heading(2));
        assert_eq!(h2, "## Intro");

        // Snake case stays intact (no false italic inside words)
        let inlines = parse_inlines("foo_bar_baz and *italic*");
        assert_eq!(
            inlines,
            vec![
                MdInline::Text("foo_bar_baz and ".into()),
                MdInline::Italic(vec![MdInline::Text("italic".into())]),
            ]
        );
    }
}
