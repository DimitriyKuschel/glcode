//! Fast incremental multi-language syntax tokenizer & highlighter with
//! LSP semantic token overlay.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::rope::{RopeBuffer, Utf16Position};

/// Languages supported natively by the editor's incremental highlighter and structure tools.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EditorLanguage {
    Go,
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Php,
    Html,
    Css,
    Java,
    Json,
    Yaml,
    Toml,
    Sql,
    Markdown,
    Dockerfile,
    Shell,
    Http,
    Regex,
    #[default]
    PlainText,
}

impl EditorLanguage {
    /// Every language, in the order of the enum.
    pub const ALL: [Self; 19] = [
        Self::Go,
        Self::Rust,
        Self::TypeScript,
        Self::JavaScript,
        Self::Python,
        Self::Php,
        Self::Html,
        Self::Css,
        Self::Java,
        Self::Json,
        Self::Yaml,
        Self::Toml,
        Self::Sql,
        Self::Markdown,
        Self::Dockerfile,
        Self::Shell,
        Self::Http,
        Self::Regex,
        Self::PlainText,
    ];

    /// Stable lowercase id, as settings name the language: `go`, `typescript`, `plaintext`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Php => "php",
            Self::Html => "html",
            Self::Css => "css",
            Self::Java => "java",
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Toml => "toml",
            Self::Sql => "sql",
            Self::Markdown => "markdown",
            Self::Dockerfile => "dockerfile",
            Self::Shell => "shell",
            Self::Http => "http",
            Self::Regex => "regex",
            Self::PlainText => "plaintext",
        }
    }

    /// Name shown to the user: `Go`, `TypeScript`, `Plain Text`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Go => "Go",
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Php => "PHP",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::Java => "Java",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Sql => "SQL",
            Self::Markdown => "Markdown",
            Self::Dockerfile => "Dockerfile",
            Self::Shell => "Shell",
            Self::Http => "HTTP",
            Self::Regex => "Regex",
            Self::PlainText => "Plain Text",
        }
    }

    /// Detects the language from a file path's filename or extension.
    pub fn from_path(path: &Path) -> Self {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let lower = name.to_ascii_lowercase();
            if lower == "dockerfile" || lower.starts_with("dockerfile.") {
                return Self::Dockerfile;
            }
            if lower == "makefile" || lower == "gnumakefile" {
                return Self::Shell;
            }
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("go") => Self::Go,
            Some("rs") => Self::Rust,
            Some("ts" | "tsx" | "mts" | "cts") => Self::TypeScript,
            Some("js" | "jsx" | "mjs" | "cjs") => Self::JavaScript,
            Some("py" | "pyi" | "pyw") => Self::Python,
            Some("php" | "phtml") => Self::Php,
            Some("html" | "htm" | "vue" | "svelte" | "xml" | "svg") => Self::Html,
            Some("css" | "scss" | "less") => Self::Css,
            Some("java") => Self::Java,
            Some("json" | "jsonc" | "json5") => Self::Json,
            Some("yaml" | "yml") => Self::Yaml,
            Some("toml") => Self::Toml,
            Some("sql") => Self::Sql,
            Some("md" | "markdown" | "mdx") => Self::Markdown,
            Some("dockerfile") => Self::Dockerfile,
            Some("sh" | "bash" | "zsh" | "fish" | "env") => Self::Shell,
            Some("http" | "rest") => Self::Http,
            _ => Self::PlainText,
        }
    }

    /// Parses a language identifier string (e.g. `"go"`, `"rust"`, `"ts"`, `"php"`).
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "go" | "golang" => Self::Go,
            "rs" | "rust" => Self::Rust,
            "ts" | "tsx" | "typescript" => Self::TypeScript,
            "js" | "jsx" | "javascript" => Self::JavaScript,
            "py" | "python" => Self::Python,
            "php" => Self::Php,
            "html" | "htm" | "vue" | "xml" => Self::Html,
            "css" | "scss" | "less" => Self::Css,
            "java" => Self::Java,
            "json" | "jsonc" | "json5" => Self::Json,
            "yaml" | "yml" => Self::Yaml,
            "toml" => Self::Toml,
            "sql" => Self::Sql,
            "md" | "markdown" => Self::Markdown,
            "docker" | "dockerfile" => Self::Dockerfile,
            "sh" | "bash" | "zsh" | "shell" => Self::Shell,
            "http" | "rest" => Self::Http,
            "regex" | "regexp" => Self::Regex,
            _ => Self::PlainText,
        }
    }
}

/// Semantic/syntax token classification mapped by UI themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TokenKind {
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Punctuation,
    Attribute,
    Variable,
    Tag,
    Property,
    Constant,
    Plain,
}

/// Byte-range highlight span (line-relative or document-relative depending on the API).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightSpan {
    pub start: usize,
    pub end: usize,
    pub kind: TokenKind,
}

impl HighlightSpan {
    pub const fn new(start: usize, end: usize, kind: TokenKind) -> Self {
        Self { start, end, kind }
    }
}

/// Carry-over lexer state between consecutive lines enabling fast incremental re-highlighting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LineLexState {
    #[default]
    Normal,
    BlockComment {
        depth: u8,
    },
    BacktickString,
    TripleQuoteString {
        quote: u8,
    },
    HtmlComment,
    MarkdownFence,
    RawRustString {
        hashes: u8,
    },
}

/// Incremental per-line syntax highlighter caching end-of-line lexer states.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyntaxHighlighter {
    language: EditorLanguage,
    line_states: Vec<LineLexState>,
    line_spans: Vec<Vec<HighlightSpan>>,
}

impl SyntaxHighlighter {
    pub fn new(language: EditorLanguage) -> Self {
        Self {
            language,
            line_states: Vec::new(),
            line_spans: Vec::new(),
        }
    }

    pub fn language(&self) -> EditorLanguage {
        self.language
    }

    pub fn set_language(&mut self, language: EditorLanguage) {
        if self.language != language {
            self.language = language;
            self.line_states.clear();
            self.line_spans.clear();
        }
    }

    /// Fully highlights all lines in `rope`.
    pub fn highlight_document(&mut self, rope: &RopeBuffer) {
        let count = rope.line_count();
        self.line_states.clear();
        self.line_spans.clear();
        self.line_states.reserve(count);
        self.line_spans.reserve(count);

        let mut state = LineLexState::Normal;
        for line_idx in 0..count {
            let line = rope.line(line_idx);
            let (spans, next_state) = lex_line(&line, self.language, state);
            self.line_spans.push(spans);
            self.line_states.push(next_state);
            state = next_state;
        }
    }

    /// Incrementally re-highlights starting at `start_line`, stopping as soon as
    /// the line count aligns and the carry-over `LineLexState` converges with cached state.
    ///
    /// Returns the number of lines actually re-tokenized.
    pub fn update_incremental(&mut self, rope: &RopeBuffer, start_line: usize) -> usize {
        self.update_incremental_range(rope, start_line, start_line)
    }

    /// Incrementally re-highlights all lines in `start_line..=dirty_end_line` (plus any lines
    /// affected by line-count shifts or carry-over lexer state changes such as block comments).
    ///
    /// Returns the number of lines actually re-tokenized.
    pub fn update_incremental_range(
        &mut self,
        rope: &RopeBuffer,
        start_line: usize,
        dirty_end_line: usize,
    ) -> usize {
        let new_count = rope.line_count();
        if new_count == 0 {
            self.line_states.clear();
            self.line_spans.clear();
            return 0;
        }
        let start = start_line.min(new_count.saturating_sub(1));
        let end_dirty = dirty_end_line.max(start).min(new_count.saturating_sub(1));

        if self.line_states.is_empty() || (start == 0 && end_dirty + 1 >= new_count) {
            self.highlight_document(rope);
            return new_count;
        }

        let old_count = self.line_states.len();

        if new_count > old_count {
            let added = new_count - old_count;
            let insert_at = (start + 1).min(old_count);
            self.line_states.splice(
                insert_at..insert_at,
                std::iter::repeat_n(LineLexState::Normal, added),
            );
            self.line_spans.splice(
                insert_at..insert_at,
                std::iter::repeat_with(Vec::new).take(added),
            );
        } else if new_count < old_count {
            let removed = old_count - new_count;
            let remove_at = (start + 1).min(new_count);
            let remove_end = (remove_at + removed).min(old_count);
            self.line_states.drain(remove_at..remove_end);
            self.line_spans.drain(remove_at..remove_end);
            // Adjust if clamping left extra elements.
            self.line_states.truncate(new_count);
            self.line_spans.truncate(new_count);
        }

        let mut state = if start == 0 {
            LineLexState::Normal
        } else {
            self.line_states[start - 1]
        };

        let mut relexed = 0usize;
        let diff_horizon = if new_count != old_count {
            start + new_count.abs_diff(old_count) + 1
        } else {
            start + 1
        };
        let dirty_horizon = (end_dirty + 1).max(diff_horizon).min(new_count);

        for line_idx in start..new_count {
            let line = rope.line(line_idx);
            let (spans, next_state) = lex_line(&line, self.language, state);
            let prev_state = self.line_states[line_idx];
            self.line_spans[line_idx] = spans;
            self.line_states[line_idx] = next_state;
            relexed += 1;
            state = next_state;

            if line_idx + 1 >= dirty_horizon && next_state == prev_state {
                break;
            }
        }
        relexed
    }

    /// Returns cached line-relative spans for 0-based `line`.
    pub fn line_spans(&self, line: usize) -> &[HighlightSpan] {
        self.line_spans.get(line).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Returns all document-relative spans across the cached document.
    pub fn document_spans(&self, rope: &RopeBuffer) -> Vec<HighlightSpan> {
        let mut out = Vec::new();
        for (line_idx, spans) in self.line_spans.iter().enumerate() {
            let base = rope.line_to_byte(line_idx);
            for s in spans {
                out.push(HighlightSpan::new(base + s.start, base + s.end, s.kind));
            }
        }
        out
    }
}

/// Highlights an entire text buffer and returns document-relative byte spans.
pub fn highlight_text(text: &str, language: EditorLanguage) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut state = LineLexState::Normal;
    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let content = raw_line.trim_end_matches(['\r', '\n']);
        let (spans, next_state) = lex_line(content, language, state);
        for s in spans {
            out.push(HighlightSpan::new(offset + s.start, offset + s.end, s.kind));
        }
        state = next_state;
        offset += raw_line.len();
    }
    if text.is_empty() {
        return out;
    }
    out
}

/// Highlights a single line starting from `LineLexState::Normal`.
pub fn highlight_line(line: &str, language: EditorLanguage) -> Vec<HighlightSpan> {
    lex_line(line, language, LineLexState::Normal).0
}

/// Lexes a single line given an incoming `LineLexState`, returning `(spans, outgoing_state)`.
pub fn lex_line(
    line: &str,
    language: EditorLanguage,
    state: LineLexState,
) -> (Vec<HighlightSpan>, LineLexState) {
    let (mut spans, out_state) = lex_line_raw(line, language, state);
    // The per-language lexers step through bytes; an escape like `\é` can end a span inside
    // a multi-byte character. Snap every boundary to a char boundary so consumers can slice
    // `&line[span.start..span.end]` without panicking.
    for span in &mut spans {
        span.start = floor_char_boundary(line, span.start.min(line.len()));
        span.end = ceil_char_boundary(line, span.end.min(line.len()));
    }
    spans.retain(|s| s.start < s.end);
    (spans, out_state)
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn lex_line_raw(
    line: &str,
    language: EditorLanguage,
    state: LineLexState,
) -> (Vec<HighlightSpan>, LineLexState) {
    match language {
        EditorLanguage::PlainText => {
            if line.is_empty() {
                (Vec::new(), LineLexState::Normal)
            } else {
                (
                    vec![HighlightSpan::new(0, line.len(), TokenKind::Plain)],
                    LineLexState::Normal,
                )
            }
        }
        EditorLanguage::Html => lex_html_line(line, state),
        EditorLanguage::Css => lex_css_line(line, state),
        EditorLanguage::Json => lex_json_line(line, state),
        EditorLanguage::Yaml => lex_yaml_line(line),
        EditorLanguage::Toml => lex_toml_line(line, state),
        EditorLanguage::Sql => lex_sql_line(line, state),
        EditorLanguage::Markdown => lex_markdown_line(line, state),
        EditorLanguage::Dockerfile => lex_dockerfile_line(line),
        EditorLanguage::Shell => lex_shell_line(line),
        EditorLanguage::Http => lex_http_line(line),
        EditorLanguage::Regex => (lex_regex_line(line), LineLexState::Normal),
        EditorLanguage::Go
        | EditorLanguage::Rust
        | EditorLanguage::TypeScript
        | EditorLanguage::JavaScript
        | EditorLanguage::Python
        | EditorLanguage::Php
        | EditorLanguage::Java => lex_code_line(line, language, state),
    }
}

fn lex_code_line(
    line: &str,
    lang: EditorLanguage,
    mut state: LineLexState,
) -> (Vec<HighlightSpan>, LineLexState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();
    let nested_block_comments = lang == EditorLanguage::Rust;

    // Handle active multi-line state at start of line.
    match state {
        LineLexState::BlockComment { mut depth } => {
            let start = i;
            while i < len {
                if nested_block_comments && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*'
                {
                    depth = depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth = depth.saturating_sub(1);
                    i += 2;
                    if depth == 0 {
                        state = LineLexState::Normal;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if i > start {
                spans.push(HighlightSpan::new(start, i, TokenKind::Comment));
            }
            if state != LineLexState::Normal {
                return (spans, LineLexState::BlockComment { depth });
            }
        }
        LineLexState::BacktickString => {
            let start = i;
            while i < len {
                if bytes[i] == b'\\' && lang != EditorLanguage::Go {
                    i = (i + 2).min(len);
                } else if bytes[i] == b'`' {
                    i += 1;
                    state = LineLexState::Normal;
                    break;
                } else {
                    i += 1;
                }
            }
            if i > start {
                spans.push(HighlightSpan::new(start, i, TokenKind::String));
            }
            if state != LineLexState::Normal {
                return (spans, LineLexState::BacktickString);
            }
        }
        LineLexState::TripleQuoteString { quote } => {
            let start = i;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if i + 2 < len
                    && bytes[i] == quote
                    && bytes[i + 1] == quote
                    && bytes[i + 2] == quote
                {
                    i += 3;
                    state = LineLexState::Normal;
                    break;
                } else {
                    i += 1;
                }
            }
            if i > start {
                spans.push(HighlightSpan::new(start, i, TokenKind::String));
            }
            if state != LineLexState::Normal {
                return (spans, LineLexState::TripleQuoteString { quote });
            }
        }
        LineLexState::RawRustString { hashes } => {
            let start = i;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'"' {
                    let mut h = 0u8;
                    let mut j = i + 1;
                    while j < len && bytes[j] == b'#' && h < hashes {
                        h += 1;
                        j += 1;
                    }
                    if h == hashes {
                        i = j;
                        closed = true;
                        break;
                    }
                }
                i += 1;
            }
            if i > start {
                spans.push(HighlightSpan::new(start, i, TokenKind::String));
            }
            if !closed {
                return (spans, LineLexState::RawRustString { hashes });
            }
            state = LineLexState::Normal;
        }
        _ => {
            state = LineLexState::Normal;
        }
    }

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // PHP tags <?php, <?=, ?>
        if lang == EditorLanguage::Php {
            if bytes[i..].starts_with(b"<?php") {
                spans.push(HighlightSpan::new(i, i + 5, TokenKind::Tag));
                i += 5;
                continue;
            }
            if bytes[i..].starts_with(b"<?=") {
                spans.push(HighlightSpan::new(i, i + 3, TokenKind::Tag));
                i += 3;
                continue;
            }
            if bytes[i..].starts_with(b"?>") {
                spans.push(HighlightSpan::new(i, i + 2, TokenKind::Tag));
                i += 2;
                continue;
            }
        }

        // Rust/PHP attributes: #[...] or #![...]
        if (lang == EditorLanguage::Rust || lang == EditorLanguage::Php)
            && b == b'#'
            && (bytes.get(i + 1) == Some(&b'[')
                || (lang == EditorLanguage::Rust
                    && bytes.get(i + 1) == Some(&b'!')
                    && bytes.get(i + 2) == Some(&b'[')))
        {
            let start = i;
            let mut depth = 0usize;
            while i < len {
                if bytes[i] == b'[' {
                    depth += 1;
                } else if bytes[i] == b']' {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Attribute));
            continue;
        }

        // Line comments: // (C-like/PHP) or # (Python/PHP)
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') && lang != EditorLanguage::Python {
            spans.push(HighlightSpan::new(i, len, TokenKind::Comment));
            break;
        }
        if b == b'#' && (lang == EditorLanguage::Python || lang == EditorLanguage::Php) {
            spans.push(HighlightSpan::new(i, len, TokenKind::Comment));
            break;
        }

        // Block comment /* ... */
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') && lang != EditorLanguage::Python {
            let start = i;
            i += 2;
            let mut depth = 1u8;
            while i < len && depth > 0 {
                if nested_block_comments && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*'
                {
                    depth = depth.saturating_add(1);
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Comment));
            if depth > 0 {
                return (spans, LineLexState::BlockComment { depth });
            }
            continue;
        }

        // Decorators / Annotations (@foo) in TS, JS, Python, Java
        if b == b'@'
            && matches!(
                lang,
                EditorLanguage::TypeScript
                    | EditorLanguage::JavaScript
                    | EditorLanguage::Python
                    | EditorLanguage::Java
            )
        {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Attribute));
            continue;
        }

        // PHP $variables
        if b == b'$' && lang == EditorLanguage::Php {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Variable));
            continue;
        }

        // Rust raw string r#"..."#
        if lang == EditorLanguage::Rust && b == b'r' {
            let mut j = i + 1;
            let mut hashes = 0u8;
            while j < len && bytes[j] == b'#' {
                hashes = hashes.saturating_add(1);
                j += 1;
            }
            if j < len && bytes[j] == b'"' && hashes > 0 {
                let start = i;
                i = j + 1;
                let mut closed = false;
                while i < len {
                    if bytes[i] == b'"' {
                        let mut h = 0u8;
                        let mut k = i + 1;
                        while k < len && bytes[k] == b'#' && h < hashes {
                            h += 1;
                            k += 1;
                        }
                        if h == hashes {
                            i = k;
                            closed = true;
                            break;
                        }
                    }
                    i += 1;
                }
                spans.push(HighlightSpan::new(start, i, TokenKind::String));
                if !closed {
                    return (spans, LineLexState::RawRustString { hashes });
                }
                continue;
            }
        }

        // Backtick strings (Go raw string, JS/TS template literal)
        if b == b'`'
            && matches!(
                lang,
                EditorLanguage::Go | EditorLanguage::TypeScript | EditorLanguage::JavaScript
            )
        {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' && lang != EditorLanguage::Go {
                    i = (i + 2).min(len);
                } else if bytes[i] == b'`' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
            if !closed {
                return (spans, LineLexState::BacktickString);
            }
            continue;
        }

        // Python triple-quoted strings (including prefixed f""", r""", b""")
        if lang == EditorLanguage::Python {
            let prefix_len = if matches!(b, b'f' | b'F' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U')
                && matches!(bytes.get(i + 1), Some(b'"' | b'\''))
            {
                1
            } else {
                0
            };
            let qpos = i + prefix_len;
            if qpos + 2 < len
                && matches!(bytes[qpos], b'"' | b'\'')
                && bytes[qpos + 1] == bytes[qpos]
                && bytes[qpos + 2] == bytes[qpos]
            {
                let quote = bytes[qpos];
                let start = i;
                i = qpos + 3;
                let mut closed = false;
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if i + 2 < len
                        && bytes[i] == quote
                        && bytes[i + 1] == quote
                        && bytes[i + 2] == quote
                    {
                        i += 3;
                        closed = true;
                        break;
                    } else {
                        i += 1;
                    }
                }
                spans.push(HighlightSpan::new(start, i, TokenKind::String));
                if !closed {
                    return (spans, LineLexState::TripleQuoteString { quote });
                }
                continue;
            } else if prefix_len == 1 {
                let quote = bytes[qpos];
                let start = i;
                i = scan_quoted_string(bytes, qpos, quote);
                spans.push(HighlightSpan::new(start, i, TokenKind::String));
                continue;
            }
        }

        // Rust lifetime 'a vs char literal 'x'
        if lang == EditorLanguage::Rust && b == b'\'' {
            let start = i;
            if i + 1 < len && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') {
                // Check if this is a single char literal `'a'` vs lifetime `'a`
                if bytes.get(i + 2) == Some(&b'\'') {
                    i += 3;
                    spans.push(HighlightSpan::new(start, i, TokenKind::String));
                } else {
                    i += 1;
                    while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                        i += 1;
                    }
                    spans.push(HighlightSpan::new(start, i, TokenKind::Attribute));
                }
                continue;
            }
            i = scan_quoted_string(bytes, i, b'\'');
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
            continue;
        }

        // Standard single/double quoted strings
        if b == b'"' || b == b'\'' {
            let start = i;
            i = scan_quoted_string(bytes, i, b);
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
            continue;
        }

        // Numbers
        if b.is_ascii_digit() {
            let start = i;
            i = scan_number(bytes, i);
            spans.push(HighlightSpan::new(start, i, TokenKind::Number));
            continue;
        }

        // Identifiers, keywords, types, constants, functions, macros
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            // Rust macro invocation `foo!`
            if lang == EditorLanguage::Rust && i < len && bytes[i] == b'!' {
                i += 1;
                spans.push(HighlightSpan::new(start, i, TokenKind::Function));
                continue;
            }
            let word = &line[start..i];
            let next_non_ws = next_non_ws_byte(bytes, i);
            let prev_was_dot = spans.last().is_some_and(|s| {
                matches!(s.kind, TokenKind::Punctuation) && &line[s.start..s.end] == "."
            });

            let kind = classify_identifier(lang, word, next_non_ws, prev_was_dot);
            spans.push(HighlightSpan::new(start, i, kind));
            continue;
        }

        // Operators and punctuation
        let start = i;
        if is_punctuation(b) {
            i += 1;
            spans.push(HighlightSpan::new(start, i, TokenKind::Punctuation));
        } else if is_operator(b) {
            i += 1;
            while i < len
                && is_operator(bytes[i])
                && !(bytes[i] == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*')))
            {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Operator));
        } else {
            // Non-ASCII UTF-8 character (e.g. identifier/text)
            let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            i += ch_len;
            spans.push(HighlightSpan::new(start, i, TokenKind::Plain));
        }
    }

    (spans, state)
}

fn lex_html_line(line: &str, mut state: LineLexState) -> (Vec<HighlightSpan>, LineLexState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();

    if state == LineLexState::HtmlComment {
        let start = i;
        if let Some(rel) = line[i..].find("-->") {
            i += rel + 3;
            spans.push(HighlightSpan::new(start, i, TokenKind::Comment));
            state = LineLexState::Normal;
        } else {
            if len > 0 {
                spans.push(HighlightSpan::new(0, len, TokenKind::Comment));
            }
            return (spans, LineLexState::HtmlComment);
        }
    }

    while i < len {
        if bytes[i..].starts_with(b"<!--") {
            let start = i;
            if let Some(rel) = line[i + 4..].find("-->") {
                i = i + 4 + rel + 3;
                spans.push(HighlightSpan::new(start, i, TokenKind::Comment));
            } else {
                spans.push(HighlightSpan::new(start, len, TokenKind::Comment));
                return (spans, LineLexState::HtmlComment);
            }
        } else if bytes[i] == b'<' {
            let tag_start = i;
            i += 1;
            if i < len && (bytes[i] == b'/' || bytes[i] == b'!') {
                i += 1;
            }
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
            {
                i += 1;
            }
            spans.push(HighlightSpan::new(tag_start, i, TokenKind::Tag));

            // Attributes inside tag until '>'
            while i < len && bytes[i] != b'>' {
                if bytes[i].is_ascii_whitespace() {
                    i += 1;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                    spans.push(HighlightSpan::new(i, i + 2, TokenKind::Tag));
                    i += 2;
                    break;
                } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let s = i;
                    let q = bytes[i];
                    i = scan_quoted_string(bytes, i, q);
                    spans.push(HighlightSpan::new(s, i, TokenKind::String));
                } else if bytes[i] == b'=' {
                    spans.push(HighlightSpan::new(i, i + 1, TokenKind::Operator));
                    i += 1;
                } else {
                    let s = i;
                    while i < len
                        && !bytes[i].is_ascii_whitespace()
                        && !matches!(bytes[i], b'=' | b'>' | b'/')
                    {
                        i += 1;
                    }
                    if i > s {
                        spans.push(HighlightSpan::new(s, i, TokenKind::Attribute));
                    } else {
                        i += 1;
                    }
                }
            }
            if i < len && bytes[i] == b'>' {
                spans.push(HighlightSpan::new(i, i + 1, TokenKind::Tag));
                i += 1;
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            if i > start && !line[start..i].trim().is_empty() {
                spans.push(HighlightSpan::new(start, i, TokenKind::Plain));
            }
        }
    }

    (spans, state)
}

fn lex_css_line(line: &str, mut state: LineLexState) -> (Vec<HighlightSpan>, LineLexState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();

    if let LineLexState::BlockComment { .. } = state {
        if let Some(rel) = line.find("*/") {
            spans.push(HighlightSpan::new(0, rel + 2, TokenKind::Comment));
            i = rel + 2;
            state = LineLexState::Normal;
        } else {
            if len > 0 {
                spans.push(HighlightSpan::new(0, len, TokenKind::Comment));
            }
            return (spans, LineLexState::BlockComment { depth: 1 });
        }
    }

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            if let Some(rel) = line[i + 2..].find("*/") {
                i = i + 2 + rel + 2;
                spans.push(HighlightSpan::new(start, i, TokenKind::Comment));
            } else {
                spans.push(HighlightSpan::new(start, len, TokenKind::Comment));
                return (spans, LineLexState::BlockComment { depth: 1 });
            }
        } else if b == b'@' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Keyword));
        } else if b == b'#' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Constant));
        } else if b == b'.'
            && bytes
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'-' || *c == b'_')
        {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Attribute));
        } else if b == b'"' || b == b'\'' {
            let start = i;
            i = scan_quoted_string(bytes, i, b);
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
        } else if b.is_ascii_digit() {
            let start = i;
            i = scan_number(bytes, i);
            while i < len && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'%') {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Number));
        } else if b.is_ascii_alphabetic() || b == b'-' || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            let next = next_non_ws_byte(bytes, i);
            let kind = if next == Some(b':') {
                TokenKind::Property
            } else if next == Some(b'(') {
                TokenKind::Function
            } else if next == Some(b'{') || next == Some(b',') {
                TokenKind::Tag
            } else {
                TokenKind::Plain
            };
            spans.push(HighlightSpan::new(start, i, kind));
        } else if is_punctuation(b) {
            spans.push(HighlightSpan::new(i, i + 1, TokenKind::Punctuation));
            i += 1;
        } else {
            let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            spans.push(HighlightSpan::new(i, i + ch_len, TokenKind::Operator));
            i += ch_len;
        }
    }
    (spans, state)
}

fn lex_json_line(line: &str, state: LineLexState) -> (Vec<HighlightSpan>, LineLexState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            spans.push(HighlightSpan::new(i, len, TokenKind::Comment));
            break;
        } else if b == b'"' {
            let start = i;
            i = scan_quoted_string(bytes, i, b'"');
            let kind = if next_non_ws_byte(bytes, i) == Some(b':') {
                TokenKind::Property
            } else {
                TokenKind::String
            };
            spans.push(HighlightSpan::new(start, i, kind));
        } else if b.is_ascii_digit()
            || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let start = i;
            if b == b'-' {
                i += 1;
            }
            i = scan_number(bytes, i);
            spans.push(HighlightSpan::new(start, i, TokenKind::Number));
        } else if b.is_ascii_alphabetic() {
            let start = i;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(word, "true" | "false" | "null") {
                TokenKind::Constant
            } else {
                TokenKind::Plain
            };
            spans.push(HighlightSpan::new(start, i, kind));
        } else {
            let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            spans.push(HighlightSpan::new(i, i + ch_len, TokenKind::Punctuation));
            i += ch_len;
        }
    }
    (spans, state)
}

fn lex_yaml_line(line: &str) -> (Vec<HighlightSpan>, LineLexState) {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let mut spans = Vec::new();
    if trimmed.is_empty() {
        return (spans, LineLexState::Normal);
    }
    if trimmed.starts_with('#') {
        spans.push(HighlightSpan::new(indent, line.len(), TokenKind::Comment));
        return (spans, LineLexState::Normal);
    }
    if trimmed == "---" || trimmed == "..." {
        spans.push(HighlightSpan::new(
            indent,
            line.len(),
            TokenKind::Punctuation,
        ));
        return (spans, LineLexState::Normal);
    }

    let mut pos = indent;
    if line[pos..].starts_with("- ") {
        spans.push(HighlightSpan::new(pos, pos + 1, TokenKind::Punctuation));
        pos += 2;
    }

    if let Some(colon_rel) = line[pos..].find(':') {
        let colon = pos + colon_rel;
        let next = line.as_bytes().get(colon + 1);
        if next.is_none() || next.is_some_and(|b| b.is_ascii_whitespace()) {
            if colon > pos {
                spans.push(HighlightSpan::new(pos, colon, TokenKind::Property));
            }
            spans.push(HighlightSpan::new(colon, colon + 1, TokenKind::Punctuation));
            let val_start = colon + 1;
            lex_yaml_value(line, val_start, &mut spans);
            return (spans, LineLexState::Normal);
        }
    }

    lex_yaml_value(line, pos, &mut spans);
    (spans, LineLexState::Normal)
}

fn lex_yaml_value(line: &str, start: usize, spans: &mut Vec<HighlightSpan>) {
    let rest = &line[start..];
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return;
    }
    let val_start = start + (rest.len() - trimmed.len());
    // Strip trailing comment starting with " #"
    let (val_part, comment_start) = if let Some(rel) = trimmed.find(" #") {
        (&trimmed[..rel], Some(val_start + rel + 1))
    } else if trimmed.starts_with('#') {
        spans.push(HighlightSpan::new(
            val_start,
            line.len(),
            TokenKind::Comment,
        ));
        return;
    } else {
        (trimmed, None)
    };

    let v = val_part.trim_end();
    if !v.is_empty() {
        let v_end = val_start + v.len();
        let kind = if (v.starts_with('"') && v.ends_with('"'))
            || (v.starts_with('\'') && v.ends_with('\''))
        {
            TokenKind::String
        } else if matches!(v, "true" | "false" | "null" | "~" | "yes" | "no") {
            TokenKind::Constant
        } else if v.parse::<f64>().is_ok() {
            TokenKind::Number
        } else {
            TokenKind::String
        };
        spans.push(HighlightSpan::new(val_start, v_end, kind));
    }

    if let Some(cs) = comment_start {
        spans.push(HighlightSpan::new(cs, line.len(), TokenKind::Comment));
    }
}

fn lex_toml_line(line: &str, state: LineLexState) -> (Vec<HighlightSpan>, LineLexState) {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let mut spans = Vec::new();
    if trimmed.is_empty() {
        return (spans, state);
    }
    if trimmed.starts_with('#') {
        spans.push(HighlightSpan::new(indent, line.len(), TokenKind::Comment));
        return (spans, state);
    }
    if trimmed.starts_with('[') {
        if let Some(close) = line[indent..].rfind(']') {
            spans.push(HighlightSpan::new(
                indent,
                indent + close + 1,
                TokenKind::Tag,
            ));
            let after = indent + close + 1;
            if let Some(c) = line[after..].find('#') {
                spans.push(HighlightSpan::new(
                    after + c,
                    line.len(),
                    TokenKind::Comment,
                ));
            }
            return (spans, state);
        }
    }
    if let Some(eq_rel) = line[indent..].find('=') {
        let eq = indent + eq_rel;
        let key_trimmed = line[indent..eq].trim_end();
        if !key_trimmed.is_empty() {
            spans.push(HighlightSpan::new(
                indent,
                indent + key_trimmed.len(),
                TokenKind::Property,
            ));
        }
        spans.push(HighlightSpan::new(eq, eq + 1, TokenKind::Operator));
        let mut rest_spans = lex_json_line(&line[eq + 1..], LineLexState::Normal).0;
        for s in &mut rest_spans {
            s.start += eq + 1;
            s.end += eq + 1;
        }
        spans.extend(rest_spans);
        return (spans, state);
    }
    (lex_json_line(line, state).0, state)
}

fn lex_sql_line(line: &str, mut state: LineLexState) -> (Vec<HighlightSpan>, LineLexState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();

    if let LineLexState::BlockComment { .. } = state {
        if let Some(rel) = line.find("*/") {
            spans.push(HighlightSpan::new(0, rel + 2, TokenKind::Comment));
            i = rel + 2;
            state = LineLexState::Normal;
        } else {
            if len > 0 {
                spans.push(HighlightSpan::new(0, len, TokenKind::Comment));
            }
            return (spans, LineLexState::BlockComment { depth: 1 });
        }
    }

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            spans.push(HighlightSpan::new(i, len, TokenKind::Comment));
            break;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            if let Some(rel) = line[i + 2..].find("*/") {
                i = i + 2 + rel + 2;
                spans.push(HighlightSpan::new(start, i, TokenKind::Comment));
            } else {
                spans.push(HighlightSpan::new(start, len, TokenKind::Comment));
                return (spans, LineLexState::BlockComment { depth: 1 });
            }
        } else if b == b'\'' || b == b'"' {
            let start = i;
            i = scan_quoted_string(bytes, i, b);
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
        } else if b.is_ascii_digit() {
            let start = i;
            i = scan_number(bytes, i);
            spans.push(HighlightSpan::new(start, i, TokenKind::Number));
        } else if is_ident_start(b) {
            let start = i;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let upper = line[start..i].to_ascii_uppercase();
            let kind = if is_sql_keyword(&upper) {
                TokenKind::Keyword
            } else if is_sql_type(&upper) {
                TokenKind::Type
            } else if matches!(upper.as_str(), "TRUE" | "FALSE" | "NULL") {
                TokenKind::Constant
            } else if next_non_ws_byte(bytes, i) == Some(b'(') {
                TokenKind::Function
            } else {
                TokenKind::Variable
            };
            spans.push(HighlightSpan::new(start, i, kind));
        } else if is_punctuation(b) {
            spans.push(HighlightSpan::new(i, i + 1, TokenKind::Punctuation));
            i += 1;
        } else {
            let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            spans.push(HighlightSpan::new(i, i + ch_len, TokenKind::Operator));
            i += ch_len;
        }
    }

    (spans, state)
}

fn lex_markdown_line(line: &str, state: LineLexState) -> (Vec<HighlightSpan>, LineLexState) {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        let next = if state == LineLexState::MarkdownFence {
            LineLexState::Normal
        } else {
            LineLexState::MarkdownFence
        };
        return (
            vec![HighlightSpan::new(indent, line.len(), TokenKind::String)],
            next,
        );
    }
    if state == LineLexState::MarkdownFence {
        return (
            if line.is_empty() {
                Vec::new()
            } else {
                vec![HighlightSpan::new(0, line.len(), TokenKind::String)]
            },
            LineLexState::MarkdownFence,
        );
    }
    if trimmed.starts_with('#') {
        return (
            vec![HighlightSpan::new(indent, line.len(), TokenKind::Keyword)],
            LineLexState::Normal,
        );
    }
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
        } else if bytes[i] == b'[' {
            if let Some(close_b) = line[i..].find("](") {
                let mid = i + close_b;
                if let Some(close_p) = line[mid + 2..].find(')') {
                    let end = mid + 2 + close_p + 1;
                    spans.push(HighlightSpan::new(i, mid + 1, TokenKind::Tag));
                    spans.push(HighlightSpan::new(mid + 1, end, TokenKind::Attribute));
                    i = end;
                    continue;
                }
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    (spans, LineLexState::Normal)
}

fn lex_dockerfile_line(line: &str) -> (Vec<HighlightSpan>, LineLexState) {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let mut spans = Vec::new();
    if trimmed.is_empty() {
        return (spans, LineLexState::Normal);
    }
    if trimmed.starts_with('#') {
        spans.push(HighlightSpan::new(indent, line.len(), TokenKind::Comment));
        return (spans, LineLexState::Normal);
    }
    let first_end = trimmed
        .find(|c: char| c.is_ascii_whitespace())
        .map(|r| indent + r)
        .unwrap_or(line.len());
    let instr = line[indent..first_end].to_ascii_uppercase();
    if matches!(
        instr.as_str(),
        "FROM"
            | "RUN"
            | "CMD"
            | "LABEL"
            | "MAINTAINER"
            | "EXPOSE"
            | "ENV"
            | "ADD"
            | "COPY"
            | "ENTRYPOINT"
            | "VOLUME"
            | "USER"
            | "WORKDIR"
            | "ARG"
            | "ONBUILD"
            | "STOPSIGNAL"
            | "HEALTHCHECK"
            | "SHELL"
    ) {
        spans.push(HighlightSpan::new(indent, first_end, TokenKind::Keyword));
        let mut rest = lex_shell_line(&line[first_end..]).0;
        for s in &mut rest {
            s.start += first_end;
            s.end += first_end;
        }
        spans.extend(rest);
        return (spans, LineLexState::Normal);
    }
    lex_shell_line(line)
}

fn lex_shell_line(line: &str) -> (Vec<HighlightSpan>, LineLexState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'#' {
            spans.push(HighlightSpan::new(i, len, TokenKind::Comment));
            break;
        } else if b == b'"' || b == b'\'' {
            let start = i;
            i = scan_quoted_string(bytes, i, b);
            spans.push(HighlightSpan::new(start, i, TokenKind::String));
        } else if b == b'$' {
            let start = i;
            i += 1;
            if i < len && bytes[i] == b'{' {
                while i < len && bytes[i] != b'}' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Variable));
        } else if b == b'-'
            && bytes
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-')
        {
            let start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Attribute));
        } else if is_ident_start(b) {
            let start = i;
            while i < len && (is_ident_continue(bytes[i]) || bytes[i] == b'-') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(
                word,
                "if" | "then"
                    | "else"
                    | "elif"
                    | "fi"
                    | "for"
                    | "in"
                    | "do"
                    | "done"
                    | "while"
                    | "until"
                    | "case"
                    | "esac"
                    | "function"
                    | "return"
                    | "exit"
                    | "export"
                    | "local"
                    | "readonly"
                    | "set"
                    | "unset"
            ) {
                TokenKind::Keyword
            } else {
                TokenKind::Plain
            };
            spans.push(HighlightSpan::new(start, i, kind));
        } else if matches!(b, b'|' | b'&' | b';' | b'>' | b'<') {
            spans.push(HighlightSpan::new(i, i + 1, TokenKind::Operator));
            i += 1;
        } else {
            let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            i += ch_len;
        }
    }

    (spans, LineLexState::Normal)
}

fn lex_http_line(line: &str) -> (Vec<HighlightSpan>, LineLexState) {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let mut spans = Vec::new();
    if trimmed.is_empty() {
        return (spans, LineLexState::Normal);
    }
    if trimmed.starts_with("###") || trimmed.starts_with('#') || trimmed.starts_with("//") {
        spans.push(HighlightSpan::new(indent, line.len(), TokenKind::Comment));
        return (spans, LineLexState::Normal);
    }
    if let Some(sp) = trimmed.find(' ') {
        let first = &trimmed[..sp];
        if matches!(
            first,
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "TRACE" | "CONNECT"
        ) {
            spans.push(HighlightSpan::new(indent, indent + sp, TokenKind::Keyword));
            let url_start = indent + sp + 1;
            if url_start < line.len() {
                spans.push(HighlightSpan::new(url_start, line.len(), TokenKind::String));
            }
            return (spans, LineLexState::Normal);
        }
    }
    if let Some(colon) = trimmed.find(':') {
        let name = &trimmed[..colon];
        if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            spans.push(HighlightSpan::new(
                indent,
                indent + colon,
                TokenKind::Property,
            ));
            spans.push(HighlightSpan::new(
                indent + colon,
                indent + colon + 1,
                TokenKind::Punctuation,
            ));
            let val = indent + colon + 1;
            if val < line.len() {
                spans.push(HighlightSpan::new(val, line.len(), TokenKind::String));
            }
            return (spans, LineLexState::Normal);
        }
    }
    (
        vec![HighlightSpan::new(0, line.len(), TokenKind::Plain)],
        LineLexState::Normal,
    )
}

fn lex_regex_line(line: &str) -> Vec<HighlightSpan> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();
    while i < len {
        let b = bytes[i];
        if b == b'\\' && i + 1 < len {
            // Escape covers the backslash plus one whole character (`\é` is 3 bytes).
            let esc_len = line[i + 1..].chars().next().map_or(1, char::len_utf8);
            spans.push(HighlightSpan::new(i, i + 1 + esc_len, TokenKind::Constant));
            i += 1 + esc_len;
        } else if b == b'[' {
            let start = i;
            i += 1;
            while i < len && bytes[i] != b']' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if i < len {
                i += 1;
            }
            spans.push(HighlightSpan::new(start, i, TokenKind::Type));
        } else if matches!(b, b'(' | b')' | b'|') {
            spans.push(HighlightSpan::new(i, i + 1, TokenKind::Punctuation));
            i += 1;
        } else if matches!(b, b'*' | b'+' | b'?' | b'^' | b'$' | b'{' | b'}') {
            spans.push(HighlightSpan::new(i, i + 1, TokenKind::Operator));
            i += 1;
        } else {
            let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            spans.push(HighlightSpan::new(i, i + ch_len, TokenKind::String));
            i += ch_len;
        }
    }
    spans
}

fn scan_quoted_string(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == quote {
            return i + 1;
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if bytes.get(i) == Some(&b'0')
        && matches!(
            bytes.get(i + 1),
            Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
        )
    {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        return i;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    // Numeric suffixes like `u64`, `f32`, `L`
    while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    i
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_punctuation(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'{' | b'}' | b'[' | b']' | b',' | b';' | b'.' | b':'
    )
}

fn is_operator(b: u8) -> bool {
    matches!(
        b,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'='
            | b'!'
            | b'<'
            | b'>'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b'?'
    )
}

fn next_non_ws_byte(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    bytes.get(i).copied()
}

fn classify_identifier(
    lang: EditorLanguage,
    word: &str,
    next_non_ws: Option<u8>,
    prev_was_dot: bool,
) -> TokenKind {
    if is_keyword(lang, word) {
        return TokenKind::Keyword;
    }
    if is_constant(lang, word) {
        return TokenKind::Constant;
    }
    if is_builtin_type(lang, word) {
        return TokenKind::Type;
    }
    if next_non_ws == Some(b'(') {
        return TokenKind::Function;
    }
    if prev_was_dot {
        return TokenKind::Property;
    }
    if word.len() >= 2
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && word.bytes().any(|b| b.is_ascii_uppercase())
    {
        return TokenKind::Constant;
    }
    if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
        return TokenKind::Type;
    }
    TokenKind::Variable
}

fn is_keyword(lang: EditorLanguage, word: &str) -> bool {
    match lang {
        EditorLanguage::Go => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "type"
                | "var"
        ),
        EditorLanguage::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        EditorLanguage::TypeScript | EditorLanguage::JavaScript => matches!(
            word,
            "abstract"
                | "as"
                | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "declare"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "keyof"
                | "let"
                | "namespace"
                | "new"
                | "of"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "try"
                | "type"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        ),
        EditorLanguage::Python => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "case"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        EditorLanguage::Php => matches!(
            word,
            "abstract"
                | "and"
                | "array"
                | "as"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "clone"
                | "const"
                | "continue"
                | "declare"
                | "default"
                | "do"
                | "echo"
                | "else"
                | "elseif"
                | "enum"
                | "extends"
                | "final"
                | "finally"
                | "fn"
                | "for"
                | "foreach"
                | "function"
                | "global"
                | "if"
                | "implements"
                | "include"
                | "include_once"
                | "instanceof"
                | "interface"
                | "match"
                | "namespace"
                | "new"
                | "or"
                | "print"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "require"
                | "require_once"
                | "return"
                | "static"
                | "switch"
                | "throw"
                | "trait"
                | "try"
                | "use"
                | "var"
                | "while"
                | "yield"
        ),
        EditorLanguage::Java => matches!(
            word,
            "abstract"
                | "assert"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "continue"
                | "default"
                | "do"
                | "else"
                | "enum"
                | "extends"
                | "final"
                | "finally"
                | "for"
                | "if"
                | "implements"
                | "import"
                | "instanceof"
                | "interface"
                | "native"
                | "new"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "record"
                | "return"
                | "sealed"
                | "static"
                | "super"
                | "switch"
                | "synchronized"
                | "this"
                | "throw"
                | "throws"
                | "transient"
                | "try"
                | "var"
                | "void"
                | "volatile"
                | "while"
        ),
        _ => false,
    }
}

fn is_constant(lang: EditorLanguage, word: &str) -> bool {
    match lang {
        EditorLanguage::Go => matches!(word, "true" | "false" | "nil" | "iota"),
        EditorLanguage::Rust => matches!(word, "true" | "false" | "None" | "Some" | "Ok" | "Err"),
        EditorLanguage::TypeScript | EditorLanguage::JavaScript => {
            matches!(
                word,
                "true" | "false" | "null" | "undefined" | "NaN" | "Infinity"
            )
        }
        EditorLanguage::Python => matches!(word, "True" | "False" | "None"),
        EditorLanguage::Php => {
            matches!(word, "true" | "false" | "null" | "TRUE" | "FALSE" | "NULL")
        }
        EditorLanguage::Java => matches!(word, "true" | "false" | "null"),
        _ => false,
    }
}

fn is_builtin_type(lang: EditorLanguage, word: &str) -> bool {
    match lang {
        EditorLanguage::Go => matches!(
            word,
            "any"
                | "bool"
                | "byte"
                | "comparable"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
        ),
        EditorLanguage::Rust => matches!(
            word,
            "bool"
                | "char"
                | "str"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "f32"
                | "f64"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
        ),
        EditorLanguage::TypeScript | EditorLanguage::JavaScript => matches!(
            word,
            "string"
                | "number"
                | "boolean"
                | "bigint"
                | "symbol"
                | "any"
                | "unknown"
                | "never"
                | "object"
                | "Promise"
                | "Record"
                | "Array"
        ),
        EditorLanguage::Python => matches!(
            word,
            "int"
                | "str"
                | "float"
                | "bool"
                | "bytes"
                | "list"
                | "dict"
                | "tuple"
                | "set"
                | "object"
        ),
        EditorLanguage::Php => matches!(
            word,
            "int"
                | "string"
                | "float"
                | "bool"
                | "array"
                | "object"
                | "callable"
                | "iterable"
                | "mixed"
                | "void"
                | "never"
        ),
        EditorLanguage::Java => matches!(
            word,
            "boolean"
                | "byte"
                | "char"
                | "short"
                | "int"
                | "long"
                | "float"
                | "double"
                | "String"
                | "Object"
        ),
        _ => false,
    }
}

fn is_sql_keyword(upper: &str) -> bool {
    matches!(
        upper,
        "SELECT"
            | "FROM"
            | "WHERE"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "UPDATE"
            | "SET"
            | "DELETE"
            | "CREATE"
            | "TABLE"
            | "INDEX"
            | "ALTER"
            | "DROP"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "OUTER"
            | "FULL"
            | "CROSS"
            | "ON"
            | "AS"
            | "AND"
            | "OR"
            | "NOT"
            | "IN"
            | "IS"
            | "LIKE"
            | "ILIKE"
            | "BETWEEN"
            | "GROUP"
            | "BY"
            | "ORDER"
            | "ASC"
            | "DESC"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "DISTINCT"
            | "UNION"
            | "ALL"
            | "CASE"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
            | "WITH"
            | "PRIMARY"
            | "KEY"
            | "FOREIGN"
            | "REFERENCES"
            | "UNIQUE"
            | "DEFAULT"
            | "CONSTRAINT"
            | "RETURNING"
            | "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
    )
}

fn is_sql_type(upper: &str) -> bool {
    matches!(
        upper,
        "INT"
            | "INTEGER"
            | "BIGINT"
            | "SMALLINT"
            | "SERIAL"
            | "BIGSERIAL"
            | "VARCHAR"
            | "CHAR"
            | "TEXT"
            | "BOOLEAN"
            | "BOOL"
            | "NUMERIC"
            | "DECIMAL"
            | "FLOAT"
            | "DOUBLE"
            | "TIMESTAMP"
            | "TIMESTAMPTZ"
            | "DATE"
            | "TIME"
            | "UUID"
            | "JSON"
            | "JSONB"
            | "BYTEA"
    )
}

/// Single semantic token provided by an LSP server in document byte coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticToken {
    pub start: usize,
    pub end: usize,
    pub kind: TokenKind,
    #[serde(default)]
    pub modifiers: Vec<String>,
}

/// LSP semantic token overlay merged on top of tree/syntax highlighting spans.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokenOverlay {
    tokens: Vec<SemanticToken>,
}

impl SemanticTokenOverlay {
    pub fn new(mut tokens: Vec<SemanticToken>) -> Self {
        tokens.retain(|t| t.start < t.end);
        tokens.sort_by_key(|t| (t.start, t.end));
        Self { tokens }
    }

    pub fn tokens(&self) -> &[SemanticToken] {
        &self.tokens
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Decodes standard LSP 3.17 delta-encoded `semanticTokens` data array
    /// (`[deltaLine, deltaStart, length, tokenType, tokenModifiersBitset, ...]`)
    /// into document byte coordinates using `rope`.
    pub fn from_lsp_data(
        rope: &RopeBuffer,
        data: &[u32],
        token_types: &[TokenKind],
        token_modifiers: &[&str],
    ) -> Self {
        let mut tokens = Vec::with_capacity(data.len() / 5);
        let mut cur_line = 0usize;
        let mut cur_char = 0usize;

        for chunk in data.as_chunks::<5>().0 {
            let delta_line = chunk[0] as usize;
            let delta_start = chunk[1] as usize;
            let length = chunk[2] as usize;
            let type_idx = chunk[3] as usize;
            let mod_bits = chunk[4];

            if delta_line > 0 {
                cur_line += delta_line;
                cur_char = delta_start;
            } else {
                cur_char += delta_start;
            }

            let start = rope.utf16_pos_to_byte(Utf16Position::new(cur_line, cur_char));
            let end = rope.utf16_pos_to_byte(Utf16Position::new(cur_line, cur_char + length));
            if start < end {
                let kind = token_types
                    .get(type_idx)
                    .copied()
                    .unwrap_or(TokenKind::Plain);
                let mut modifiers = Vec::new();
                for (bit, name) in token_modifiers.iter().enumerate() {
                    if bit < 32 && (mod_bits & (1u32 << bit)) != 0 {
                        modifiers.push((*name).to_string());
                    }
                }
                tokens.push(SemanticToken {
                    start,
                    end,
                    kind,
                    modifiers,
                });
            }
        }
        Self::new(tokens)
    }

    /// Merges semantic tokens on top of `syntax_spans` (both in identical byte coordinates).
    ///
    /// Semantic tokens override any overlapping portions of syntax spans, splitting syntax
    /// spans around semantic tokens to return a sorted, non-overlapping span list.
    pub fn merge(&self, syntax_spans: &[HighlightSpan]) -> Vec<HighlightSpan> {
        if self.tokens.is_empty() {
            return syntax_spans.to_vec();
        }
        merge_spans_with_overrides(syntax_spans, &self.tokens)
    }

    /// Merges document-level semantic tokens falling inside `[line_start_byte..line_start_byte+line_len]`
    /// onto line-relative `line_syntax_spans`, returning line-relative merged spans.
    pub fn merge_line(
        &self,
        line_start_byte: usize,
        line_len_bytes: usize,
        line_syntax_spans: &[HighlightSpan],
    ) -> Vec<HighlightSpan> {
        if self.tokens.is_empty() {
            return line_syntax_spans.to_vec();
        }
        let line_end = line_start_byte + line_len_bytes;
        let first = self.tokens.partition_point(|t| t.end <= line_start_byte);
        let mut local_sem = Vec::new();
        for t in &self.tokens[first..] {
            if t.start >= line_end {
                break;
            }
            let s = t.start.max(line_start_byte) - line_start_byte;
            let e = t.end.min(line_end) - line_start_byte;
            if s < e {
                local_sem.push(SemanticToken {
                    start: s,
                    end: e,
                    kind: t.kind,
                    modifiers: Vec::new(),
                });
            }
        }
        if local_sem.is_empty() {
            return line_syntax_spans.to_vec();
        }
        merge_spans_with_overrides(line_syntax_spans, &local_sem)
    }
}

fn merge_spans_with_overrides(
    syntax_spans: &[HighlightSpan],
    overrides: &[SemanticToken],
) -> Vec<HighlightSpan> {
    let mut out = Vec::with_capacity(syntax_spans.len() + overrides.len());

    // Emit non-overridden fragments of each syntax span.
    for s in syntax_spans {
        if s.start >= s.end {
            continue;
        }
        let mut cursor = s.start;
        let first = overrides.partition_point(|o| o.end <= s.start);
        for o in &overrides[first..] {
            if o.start >= s.end {
                break;
            }
            if o.start > cursor {
                out.push(HighlightSpan::new(cursor, o.start, s.kind));
            }
            cursor = cursor.max(o.end);
            if cursor >= s.end {
                break;
            }
        }
        if cursor < s.end {
            out.push(HighlightSpan::new(cursor, s.end, s.kind));
        }
    }

    // Add semantic override spans.
    for o in overrides {
        if o.start < o.end {
            out.push(HighlightSpan::new(o.start, o.end, o.kind));
        }
    }

    out.sort_by_key(|s| (s.start, s.end));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn highlights_all_major_languages_accurately() {
        // Go
        let go_spans = highlight_text(
            "package main\nfunc Add(a int) int { return a + 1 }\n",
            EditorLanguage::Go,
        );
        assert!(go_spans.iter().any(|s| s.kind == TokenKind::Keyword));
        assert!(go_spans.iter().any(|s| s.kind == TokenKind::Type));
        assert!(go_spans.iter().any(|s| s.kind == TokenKind::Function));
        assert!(go_spans.iter().any(|s| s.kind == TokenKind::Number));

        // Rust nested block comments + attributes + macros
        let rs_code = "#[derive(Debug)]\n/* outer /* inner */ still comment */\nfn main() { println!(\"hi\"); }";
        let rs_spans = highlight_text(rs_code, EditorLanguage::Rust);
        assert!(rs_spans.iter().any(|s| s.kind == TokenKind::Attribute));
        assert!(rs_spans.iter().any(|s| s.kind == TokenKind::Comment));
        assert!(rs_spans
            .iter()
            .any(|s| s.kind == TokenKind::Function && &rs_code[s.start..s.end] == "println!"));

        // Python triple-quoted multiline string + decorator
        let py =
            "@staticmethod\ndef greet():\n    s = \"\"\"hello\n    world\"\"\"\n    return None\n";
        let py_spans = highlight_text(py, EditorLanguage::Python);
        assert!(py_spans.iter().any(|s| s.kind == TokenKind::Attribute));
        assert!(py_spans
            .iter()
            .any(|s| s.kind == TokenKind::Constant && &py[s.start..s.end] == "None"));
        assert!(
            py_spans
                .iter()
                .filter(|s| s.kind == TokenKind::String)
                .count()
                >= 2
        );

        // PHP tags + variables
        let php = "<?php\n$user = new User();\n";
        let php_spans = highlight_text(php, EditorLanguage::Php);
        assert!(php_spans
            .iter()
            .any(|s| s.kind == TokenKind::Tag && &php[s.start..s.end] == "<?php"));
        assert!(php_spans
            .iter()
            .any(|s| s.kind == TokenKind::Variable && &php[s.start..s.end] == "$user"));

        // HTML, CSS, JSON, YAML, TOML, SQL, Dockerfile, Shell, Http, Markdown
        assert!(
            highlight_line("<div class=\"card\">hi</div>", EditorLanguage::Html)
                .iter()
                .any(|s| s.kind == TokenKind::Tag)
        );
        assert!(highlight_line("color: #ff00aa;", EditorLanguage::Css)
            .iter()
            .any(|s| s.kind == TokenKind::Property));
        assert!(highlight_line("{\"enabled\": true}", EditorLanguage::Json)
            .iter()
            .any(|s| s.kind == TokenKind::Property));
        assert!(highlight_line("port: 8080 # dev", EditorLanguage::Yaml)
            .iter()
            .any(|s| s.kind == TokenKind::Number));
        assert!(highlight_line("[dependencies]", EditorLanguage::Toml)
            .iter()
            .any(|s| s.kind == TokenKind::Tag));
        assert!(highlight_line(
            "SELECT id FROM users WHERE active = TRUE;",
            EditorLanguage::Sql
        )
        .iter()
        .any(|s| s.kind == TokenKind::Keyword));
        assert!(
            highlight_line("FROM rust:1.82-alpine", EditorLanguage::Dockerfile)
                .iter()
                .any(|s| s.kind == TokenKind::Keyword)
        );
        assert!(
            highlight_line("export PATH=$HOME/bin", EditorLanguage::Shell)
                .iter()
                .any(|s| s.kind == TokenKind::Variable)
        );
        assert!(highlight_line(
            "POST https://api.example.com/v1/users",
            EditorLanguage::Http
        )
        .iter()
        .any(|s| s.kind == TokenKind::Keyword));
        assert!(highlight_line("## Heading", EditorLanguage::Markdown)
            .iter()
            .any(|s| s.kind == TokenKind::Keyword));
    }

    #[test]
    fn semantic_token_overlay_overrides_syntax_spans_cleanly() {
        let code = "let value = compute(arg);";
        let syntax = highlight_line(code, EditorLanguage::Rust);
        let arg_start = code.find("arg").unwrap();
        let val_start = code.find("value").unwrap();

        let rope = RopeBuffer::from_str(code);
        // Encode two LSP semantic tokens on line 0: `value` as Constant, `arg` as Type.
        let lsp_data = vec![
            0,
            val_start as u32,
            5,
            0,
            1, // deltaLine=0, deltaStart=4, len=5, type=0 (Constant), mod=readonly
            0,
            (arg_start - val_start) as u32,
            3,
            1,
            0, // deltaLine=0, deltaStart=16, len=3, type=1 (Type)
        ];
        let overlay = SemanticTokenOverlay::from_lsp_data(
            &rope,
            &lsp_data,
            &[TokenKind::Constant, TokenKind::Type],
            &["readonly"],
        );
        assert_eq!(overlay.tokens().len(), 2);
        assert_eq!(overlay.tokens()[0].modifiers, vec!["readonly".to_string()]);

        let merged = overlay.merge(&syntax);
        // Verify sorted and strictly non-overlapping.
        for pair in merged.windows(2) {
            assert!(
                pair[0].end <= pair[1].start,
                "overlapping merged spans: {pair:?}"
            );
        }
        assert!(merged.iter().any(|s| s.start == val_start
            && s.end == val_start + 5
            && s.kind == TokenKind::Constant));
        assert!(merged
            .iter()
            .any(|s| s.start == arg_start && s.end == arg_start + 3 && s.kind == TokenKind::Type));
    }

    #[test]
    fn incremental_rehighlight_is_fast_on_10k_lines() {
        let mut src = String::with_capacity(500_000);
        for i in 0..10_000 {
            src.push_str(&format!(
                "func handler{i}(id int) string {{ return \"ok\" }}\n"
            ));
        }
        let mut rope = RopeBuffer::from_str(&src);
        let mut hl = SyntaxHighlighter::new(EditorLanguage::Go);

        let t0 = Instant::now();
        hl.highlight_document(&rope);
        let full_ms = t0.elapsed().as_millis();
        // Even in debug mode, should be very fast; budget in release is < 50 ms.
        assert!(
            full_ms < 2_000,
            "full 10k highlight took too long: {full_ms}ms"
        );

        // Edit a single line in the middle without changing multi-line state -> only 1 line re-lexed!
        let pos = rope.line_to_byte(5_000);
        rope.insert(pos, "// ");
        let relexed = hl.update_incremental(&rope, 5_000);
        assert_eq!(relexed, 1);
        assert_eq!(hl.line_spans(5_000)[0].kind, TokenKind::Comment);

        // Opening a block comment on line 10 propagates to line 11 when closed there, then stops!
        let l10 = rope.line_to_byte(10);
        let l11_end = rope.line_byte_range(11).end;
        rope.insert(l11_end, " */");
        rope.insert(l10, "/* ");
        let prop = hl.update_incremental(&rope, 10);
        assert_eq!(prop, 2);
        assert_eq!(hl.line_spans(10)[0].kind, TokenKind::Comment);
        assert_eq!(hl.line_spans(11)[0].kind, TokenKind::Comment);
    }
}
