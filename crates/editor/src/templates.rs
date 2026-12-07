//! Live templates with `$VAR$` / `$END$` tabstops, Surround With, Emmet HTML/JSX
//! abbreviation expansion, and embedded language injection detection.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::highlight::EditorLanguage;

/// Declarative live template specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTemplate {
    pub trigger: String,
    pub language: EditorLanguage,
    pub description: String,
    pub body: String,
}

/// Interactive tabstop inside an expanded live template.
///
/// Linked occurrences of the same `$VAR$` appear together in `ranges` so the editor
/// can edit all occurrences simultaneously with multi-cursors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabStop {
    pub name: String,
    pub index: usize,
    pub ranges: Vec<Range<usize>>,
    pub default_value: String,
}

/// Result of expanding a `LiveTemplate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpandedTemplate {
    pub text: String,
    pub cursor_offset: usize,
    pub tabstops: Vec<TabStop>,
}

/// Live template registry & expander supporting `$VAR$`, `$VAR=default$`, and `$END$`.
#[derive(Debug, Clone)]
pub struct LiveTemplateEngine {
    templates: Vec<LiveTemplate>,
}

impl Default for LiveTemplateEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTemplateEngine {
    /// Creates an engine preloaded with built-in templates for Go, Rust, TypeScript,
    /// Python, and PHP.
    pub fn new() -> Self {
        Self {
            templates: builtin_live_templates(),
        }
    }

    /// Registers a custom live template (replacing an existing one with the same trigger & language).
    pub fn register(&mut self, template: LiveTemplate) {
        if let Some(existing) = self
            .templates
            .iter_mut()
            .find(|t| t.language == template.language && t.trigger == template.trigger)
        {
            *existing = template;
        } else {
            self.templates.push(template);
        }
    }

    /// Lists all templates available for `language` whose trigger starts with `prefix`.
    pub fn suggest(&self, language: EditorLanguage, prefix: &str) -> Vec<&LiveTemplate> {
        let lang = normalize_template_lang(language);
        self.templates
            .iter()
            .filter(|t| t.language == lang && t.trigger.starts_with(prefix))
            .collect()
    }

    /// Expands an exact live template trigger for `language` with leading `indent`
    /// and optional variable overrides `values`.
    pub fn expand(
        &self,
        language: EditorLanguage,
        trigger: &str,
        indent: &str,
        values: &HashMap<String, String>,
    ) -> Option<ExpandedTemplate> {
        let lang = normalize_template_lang(language);
        let tpl = self
            .templates
            .iter()
            .find(|t| t.language == lang && t.trigger == trigger)?;
        Some(expand_template_body(&tpl.body, indent, values))
    }
}

fn normalize_template_lang(language: EditorLanguage) -> EditorLanguage {
    match language {
        EditorLanguage::JavaScript => EditorLanguage::TypeScript,
        other => other,
    }
}

/// Reads a `$...$` token body starting right after the opening `$`: returns the unescaped
/// token text and the number of bytes consumed including the closing `$` (`$$` inside is a
/// literal `$`).
fn scan_template_token(rest: &str) -> Option<(String, usize)> {
    let bytes = rest.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                out.push('$');
                i += 2;
                continue;
            }
            return Some((out, i + 1));
        }
        let ch = rest[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

/// Expands a raw template body containing `$VAR$`, `$VAR=default$`, and `$END$` markers.
pub fn expand_template_body(
    body: &str,
    indent: &str,
    values: &HashMap<String, String>,
) -> ExpandedTemplate {
    let mut out = String::with_capacity(body.len() + 32);
    let mut end_offset: Option<usize> = None;
    let mut tabstops: Vec<TabStop> = Vec::new();
    let mut var_to_idx: HashMap<String, usize> = HashMap::new();

    let lines: Vec<&str> = body.split('\n').collect();
    for (line_idx, raw_line) in lines.iter().enumerate() {
        if line_idx > 0 {
            out.push('\n');
            if !raw_line.is_empty() {
                out.push_str(indent);
            }
        }

        let bytes = raw_line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            // `$$` is a literal `$` (PHP variables, shell): `$VAL=$$item$` defaults to `$item`.
            if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'$') {
                out.push('$');
                i += 2;
                continue;
            }
            if bytes[i] == b'$' {
                if let Some((token_owned, consumed)) = scan_template_token(&raw_line[i + 1..]) {
                    let token = token_owned.as_str();
                    let close_rel = consumed - 1;
                    if token == "END" {
                        end_offset = Some(out.len());
                        i = i + 1 + close_rel + 1;
                        continue;
                    }
                    if !token.is_empty()
                        && token
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    {
                        let (name, default_val) = match token.split_once('=') {
                            Some((n, d)) => (n.to_string(), d.to_string()),
                            None => (token.to_string(), token.to_string()),
                        };
                        let rendered = values
                            .get(&name)
                            .cloned()
                            .unwrap_or_else(|| default_val.clone());
                        let start = out.len();
                        out.push_str(&rendered);
                        let end = out.len();

                        if let Some(&idx) = var_to_idx.get(&name) {
                            tabstops[idx].ranges.push(start..end);
                        } else {
                            let idx = tabstops.len();
                            var_to_idx.insert(name.clone(), idx);
                            #[allow(clippy::single_range_in_vec_init)]
                            let ranges = vec![start..end];
                            tabstops.push(TabStop {
                                name,
                                index: idx + 1,
                                ranges,
                                default_value: default_val,
                            });
                        }

                        i = i + 1 + close_rel + 1;
                        continue;
                    }
                }
            }
            let ch = raw_line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    let cursor_offset = end_offset.unwrap_or(out.len());
    ExpandedTemplate {
        text: out,
        cursor_offset,
        tabstops,
    }
}

fn builtin_live_templates() -> Vec<LiveTemplate> {
    vec![
        // Go
        LiveTemplate {
            trigger: "ife".into(),
            language: EditorLanguage::Go,
            description: "If error is not nil, return error".into(),
            body: "if $ERR=err$ != nil {\n\treturn $ERR$\n}$END$".into(),
        },
        LiveTemplate {
            trigger: "func".into(),
            language: EditorLanguage::Go,
            description: "Go function declaration".into(),
            body: "func $NAME=fn$($PARAMS=$) $RET=$ {\n\t$END$\n}".into(),
        },
        LiveTemplate {
            trigger: "forr".into(),
            language: EditorLanguage::Go,
            description: "Go for-range loop".into(),
            body: "for $KEY=_$, $VAL=item$ := range $ITER=items$ {\n\t$END$\n}".into(),
        },
        LiveTemplate {
            trigger: "tfunc".into(),
            language: EditorLanguage::Go,
            description: "Go unit test function".into(),
            body: "func Test$NAME=Case$(t *testing.T) {\n\t$END$\n}".into(),
        },
        // Rust
        LiveTemplate {
            trigger: "fn".into(),
            language: EditorLanguage::Rust,
            description: "Rust function".into(),
            body: "fn $NAME=func$($PARAMS=$) -> $RET=()$ {\n    $END$\n}".into(),
        },
        LiveTemplate {
            trigger: "test".into(),
            language: EditorLanguage::Rust,
            description: "Rust unit test".into(),
            body: "#[test]\nfn $NAME=test_case$() {\n    $END$\n}".into(),
        },
        LiveTemplate {
            trigger: "match".into(),
            language: EditorLanguage::Rust,
            description: "Rust match expression".into(),
            body: "match $EXPR=value$ {\n    $ARM=_$ => $END$,\n}".into(),
        },
        LiveTemplate {
            trigger: "impl".into(),
            language: EditorLanguage::Rust,
            description: "Rust impl block".into(),
            body: "impl $TYPE=Type$ {\n    $END$\n}".into(),
        },
        // TypeScript / JavaScript
        LiveTemplate {
            trigger: "fn".into(),
            language: EditorLanguage::TypeScript,
            description: "TypeScript function".into(),
            body: "function $NAME=fn$($PARAMS=$): $RET=void$ {\n  $END$\n}".into(),
        },
        LiveTemplate {
            trigger: "afn".into(),
            language: EditorLanguage::TypeScript,
            description: "Async arrow function".into(),
            body: "const $NAME=handler$ = async ($PARAMS=$) => {\n  $END$\n};".into(),
        },
        LiveTemplate {
            trigger: "imp".into(),
            language: EditorLanguage::TypeScript,
            description: "ES module import".into(),
            body: "import { $SYMBOL=name$ } from '$MODULE=module$';$END$".into(),
        },
        LiveTemplate {
            trigger: "clg".into(),
            language: EditorLanguage::TypeScript,
            description: "console.log expression".into(),
            body: "console.log($EXPR=value$);$END$".into(),
        },
        // Python
        LiveTemplate {
            trigger: "def".into(),
            language: EditorLanguage::Python,
            description: "Python function definition".into(),
            body: "def $NAME=func$($PARAMS=$) -> $RET=None$:\n    $END$".into(),
        },
        LiveTemplate {
            trigger: "cls".into(),
            language: EditorLanguage::Python,
            description: "Python class definition".into(),
            body: "class $NAME=MyClass$:\n    def __init__(self$PARAMS=$) -> None:\n        $END$"
                .into(),
        },
        LiveTemplate {
            trigger: "ifmain".into(),
            language: EditorLanguage::Python,
            description: "Python main entrypoint guard".into(),
            body: "if __name__ == \"__main__\":\n    $END$".into(),
        },
        // PHP
        LiveTemplate {
            trigger: "fn".into(),
            language: EditorLanguage::Php,
            description: "PHP method declaration".into(),
            body: "public function $NAME=handle$($PARAMS=$): $RET=void$\n{\n    $END$\n}".into(),
        },
        LiveTemplate {
            trigger: "cls".into(),
            language: EditorLanguage::Php,
            description: "PHP class declaration".into(),
            body: "final class $NAME=Service$\n{\n    $END$\n}".into(),
        },
        LiveTemplate {
            trigger: "fore".into(),
            language: EditorLanguage::Php,
            description: "PHP foreach loop".into(),
            body: "foreach ($ITER=$$items$ as $VAL=$$item$) {\n    $END$\n}".into(),
        },
    ]
}

/// Wrapper construct for `surround_with`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurroundKind {
    If,
    Try,
    For,
    Parens,
    Braces,
    Quotes,
    HtmlTag(String),
}

/// Output of `surround_with`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurroundResult {
    pub text: String,
    pub cursor_offset: usize,
}

/// Surrounds `selection` with the requested block or delimiter construct using
/// `language`-appropriate syntax and `indent`.
pub fn surround_with(
    selection: &str,
    kind: SurroundKind,
    language: EditorLanguage,
    indent: &str,
) -> SurroundResult {
    let step = if language == EditorLanguage::Go {
        "\t"
    } else if matches!(
        language,
        EditorLanguage::TypeScript | EditorLanguage::JavaScript | EditorLanguage::Html
    ) {
        "  "
    } else {
        "    "
    };
    let inner_indent = format!("{indent}{step}");
    let indented_body = indent_block(selection, &inner_indent);

    match kind {
        SurroundKind::Parens => {
            let text = format!("({selection})");
            let cursor_offset = text.len();
            SurroundResult {
                text,
                cursor_offset,
            }
        }
        SurroundKind::Quotes => {
            let text = format!("\"{selection}\"");
            let cursor_offset = text.len();
            SurroundResult {
                text,
                cursor_offset,
            }
        }
        SurroundKind::Braces => {
            if selection.contains('\n') {
                let text = format!("{{\n{indented_body}\n{indent}}}");
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            } else {
                let text = format!("{{ {selection} }}");
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
        }
        SurroundKind::HtmlTag(tag) => {
            let clean_tag = if tag.trim().is_empty() {
                "div"
            } else {
                tag.trim()
            };
            if selection.contains('\n') {
                let text = format!("<{clean_tag}>\n{indented_body}\n{indent}</{clean_tag}>");
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            } else {
                let text = format!("<{clean_tag}>{selection}</{clean_tag}>");
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
        }
        SurroundKind::If => match language {
            EditorLanguage::Python => {
                let prefix = "if ";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}cond:\n{indented_body}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Go | EditorLanguage::Rust => {
                let prefix = "if ";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}cond {{\n{indented_body}\n{indent}}}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            _ => {
                let prefix = "if (";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}cond) {{\n{indented_body}\n{indent}}}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
        },
        SurroundKind::Try => match language {
            EditorLanguage::Python => {
                let text = format!(
                    "try:\n{indented_body}\n{indent}except Exception as e:\n{inner_indent}raise"
                );
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Php => {
                let text = format!(
                    "try {{\n{indented_body}\n{indent}}} catch (\\Throwable $e) {{\n{inner_indent}\n{indent}}}"
                );
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Rust => {
                let text = format!("(|| -> Result<_, _> {{\n{indented_body}\n{indent}}})()");
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Go => {
                let text = format!(
                    "func() {{\n{inner_indent}defer func() {{ _ = recover() }}()\n{indented_body}\n{indent}}}()"
                );
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            _ => {
                let text = format!(
                    "try {{\n{indented_body}\n{indent}}} catch (err) {{\n{inner_indent}\n{indent}}}"
                );
                let cursor_offset = text.len();
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
        },
        SurroundKind::For => match language {
            EditorLanguage::Python => {
                let prefix = "for item in ";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}items:\n{indented_body}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Go => {
                let prefix = "for _, item := range ";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}items {{\n{indented_body}\n{indent}}}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Rust => {
                let prefix = "for item in ";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}items {{\n{indented_body}\n{indent}}}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            EditorLanguage::Php => {
                let prefix = "foreach (";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}$items as $item) {{\n{indented_body}\n{indent}}}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
            _ => {
                let prefix = "for (const item of ";
                let cursor_offset = prefix.len();
                let text = format!("{prefix}items) {{\n{indented_body}\n{indent}}}");
                SurroundResult {
                    text,
                    cursor_offset,
                }
            }
        },
    }
}

fn indent_block(selection: &str, inner_indent: &str) -> String {
    if selection.is_empty() {
        return inner_indent.to_string();
    }
    selection
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{inner_indent}{}", line.trim_start())
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Errors produced when parsing an invalid Emmet abbreviation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmmetError {
    pub message: String,
    pub position: usize,
}

impl fmt::Display for EmmetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "emmet parse error at byte {}: {}",
            self.position, self.message
        )
    }
}

impl std::error::Error for EmmetError {}

#[derive(Debug, Clone)]
enum EmmetItem {
    Element(EmmetElement),
    Group {
        items: Vec<EmmetItem>,
        repeat: usize,
    },
}

#[derive(Debug, Clone)]
struct EmmetElement {
    tag: String,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    text: Option<String>,
    repeat: usize,
    children: Vec<EmmetItem>,
}

/// Expands an Emmet abbreviation into formatted HTML/JSX markup.
///
/// Supports tag names, `#id`, `.class` chains, `[attr=val]` attributes, `{text}`,
/// `*N` multiplication (with `$` / `$$` numbering), `>` child, `+` sibling, `^` climb-up,
/// and `(...)` grouping.
pub fn expand_emmet(abbrev: &str) -> Result<String, EmmetError> {
    let trimmed = abbrev.trim();
    if trimmed.is_empty() {
        return Err(EmmetError {
            message: "empty Emmet abbreviation".to_string(),
            position: 0,
        });
    }
    let mut parser = EmmetParser::new(trimmed);
    let items = parser.parse_sequence(false, false)?;
    if parser.pos < parser.src.len() {
        return Err(EmmetError {
            message: format!("unexpected trailing token `{}`", &parser.src[parser.pos..]),
            position: parser.pos,
        });
    }
    let mut lines = Vec::new();
    render_emmet_items(&items, 0, None, &mut lines);
    Ok(lines.join("\n"))
}

struct EmmetParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    pending_climbs: usize,
}

impl<'a> EmmetParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            pending_climbs: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_sequence(
        &mut self,
        allow_close_paren: bool,
        is_group_root: bool,
    ) -> Result<Vec<EmmetItem>, EmmetError> {
        let mut items = Vec::new();
        loop {
            let item = if self.peek() == Some(b'(') {
                self.parse_group()?
            } else {
                self.parse_element(allow_close_paren)?
            };
            items.push(item);

            if self.pending_climbs > 0 {
                if !is_group_root {
                    self.pending_climbs -= 1;
                    if self.pending_climbs > 0 {
                        return Ok(items);
                    }
                    // Climbed to this level; if there is another item directly following `^`, keep parsing siblings!
                    if self.peek().is_some() && self.peek() != Some(b')') {
                        continue;
                    }
                }
                return Ok(items);
            }

            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                }
                Some(b'^') => {
                    let mut climbs = 0usize;
                    while self.peek() == Some(b'^') {
                        self.pos += 1;
                        climbs += 1;
                    }
                    self.pending_climbs = climbs;
                    return Ok(items);
                }
                Some(b')') if allow_close_paren => {
                    return Ok(items);
                }
                None => return Ok(items),
                Some(other) => {
                    return Err(EmmetError {
                        message: format!("unexpected character `{}`", other as char),
                        position: self.pos,
                    });
                }
            }
        }
    }

    fn parse_group(&mut self) -> Result<EmmetItem, EmmetError> {
        let open_pos = self.pos;
        self.pos += 1; // '('
        let items = self.parse_sequence(true, true)?;
        if self.peek() != Some(b')') {
            return Err(EmmetError {
                message: "unclosed group `(`".to_string(),
                position: open_pos,
            });
        }
        self.pos += 1; // ')'
        let repeat = self.parse_optional_multiplier()?;
        Ok(EmmetItem::Group { items, repeat })
    }

    fn parse_element(&mut self, allow_close_paren: bool) -> Result<EmmetItem, EmmetError> {
        let start_pos = self.pos;
        let mut tag = String::new();
        let mut id: Option<String> = None;
        let mut classes = Vec::new();
        let mut attrs = Vec::new();
        let mut text: Option<String> = None;
        let mut repeat = 1usize;

        // Optional leading tag name
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b':' {
                tag.push(b as char);
                self.pos += 1;
            } else {
                break;
            }
        }

        // Modifiers: #id, .class, [attrs], {text}, *N
        while let Some(b) = self.peek() {
            match b {
                b'#' => {
                    self.pos += 1;
                    let val = self.read_ident_value()?;
                    id = Some(val);
                }
                b'.' => {
                    self.pos += 1;
                    let val = self.read_ident_value()?;
                    classes.push(val);
                }
                b'[' => {
                    self.parse_attributes(&mut attrs)?;
                }
                b'{' => {
                    text = Some(self.parse_text_block()?);
                }
                b'*' => {
                    repeat = self.parse_optional_multiplier()?;
                }
                _ => break,
            }
        }

        if self.pos == start_pos {
            return Err(EmmetError {
                message: "expected Emmet element".to_string(),
                position: start_pos,
            });
        }

        if tag.is_empty() {
            tag = "div".to_string();
        }

        let children = if self.peek() == Some(b'>') {
            self.pos += 1;
            self.parse_sequence(allow_close_paren, false)?
        } else {
            Vec::new()
        };

        Ok(EmmetItem::Element(EmmetElement {
            tag,
            id,
            classes,
            attrs,
            text,
            repeat,
            children,
        }))
    }

    fn read_ident_value(&mut self) -> Result<String, EmmetError> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'$' | b':') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(EmmetError {
                message: "expected identifier after `#` or `.`".to_string(),
                position: start,
            });
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_attributes(
        &mut self,
        attrs: &mut Vec<(String, Option<String>)>,
    ) -> Result<(), EmmetError> {
        let open_pos = self.pos;
        self.pos += 1; // '['
        while let Some(b) = self.peek() {
            if b == b']' {
                self.pos += 1;
                return Ok(());
            }
            if b.is_ascii_whitespace() {
                self.pos += 1;
                continue;
            }
            let key_start = self.pos;
            while let Some(c) = self.peek() {
                if !c.is_ascii_whitespace() && c != b'=' && c != b']' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let key = self.src[key_start..self.pos].to_string();
            let val = if self.peek() == Some(b'=') {
                self.pos += 1;
                if let Some(q @ (b'"' | b'\'')) = self.peek() {
                    self.pos += 1;
                    let v_start = self.pos;
                    while let Some(c) = self.peek() {
                        if c == q {
                            break;
                        }
                        self.pos += 1;
                    }
                    let v = self.src[v_start..self.pos].to_string();
                    if self.peek() == Some(q) {
                        self.pos += 1;
                    }
                    Some(v)
                } else {
                    let v_start = self.pos;
                    while let Some(c) = self.peek() {
                        if !c.is_ascii_whitespace() && c != b']' {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    Some(self.src[v_start..self.pos].to_string())
                }
            } else {
                None
            };
            if !key.is_empty() {
                attrs.push((key, val));
            }
        }
        Err(EmmetError {
            message: "unclosed attribute list `[`".to_string(),
            position: open_pos,
        })
    }

    fn parse_text_block(&mut self) -> Result<String, EmmetError> {
        let open_pos = self.pos;
        self.pos += 1; // '{'
        let start = self.pos;
        let mut depth = 1usize;
        while let Some(b) = self.peek() {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    let content = self.src[start..self.pos].to_string();
                    self.pos += 1;
                    return Ok(content);
                }
            }
            self.pos += 1;
        }
        Err(EmmetError {
            message: "unclosed text block `{`".to_string(),
            position: open_pos,
        })
    }

    fn parse_optional_multiplier(&mut self) -> Result<usize, EmmetError> {
        if self.peek() != Some(b'*') {
            return Ok(1);
        }
        self.pos += 1;
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(EmmetError {
                message: "expected positive integer after `*`".to_string(),
                position: start,
            });
        }
        let n = self.src[start..self.pos]
            .parse::<usize>()
            .map_err(|_| EmmetError {
                message: "invalid multiplier".to_string(),
                position: start,
            })?;
        Ok(n.clamp(1, 1000))
    }
}

fn render_emmet_items(
    items: &[EmmetItem],
    depth: usize,
    item_number: Option<usize>,
    out_lines: &mut Vec<String>,
) {
    for item in items {
        match item {
            EmmetItem::Group {
                items: inner,
                repeat,
            } => {
                for n in 1..=*repeat {
                    let num = if *repeat > 1 { Some(n) } else { item_number };
                    render_emmet_items(inner, depth, num, out_lines);
                }
            }
            EmmetItem::Element(el) => {
                for n in 1..=el.repeat {
                    let num = if el.repeat > 1 { Some(n) } else { item_number };
                    render_emmet_element(el, depth, num, out_lines);
                }
            }
        }
    }
}

fn render_emmet_element(
    el: &EmmetElement,
    depth: usize,
    item_number: Option<usize>,
    out_lines: &mut Vec<String>,
) {
    let indent = "  ".repeat(depth);
    let mut open = format!("<{}", el.tag);
    if let Some(ref id) = el.id {
        open.push_str(&format!(
            " id=\"{}\"",
            substitute_numbering(id, item_number)
        ));
    }
    if !el.classes.is_empty() {
        let joined = el
            .classes
            .iter()
            .map(|c| substitute_numbering(c, item_number))
            .collect::<Vec<_>>()
            .join(" ");
        open.push_str(&format!(" class=\"{joined}\""));
    }
    for (k, v) in &el.attrs {
        match v {
            Some(val) => open.push_str(&format!(
                " {k}=\"{}\"",
                substitute_numbering(val, item_number)
            )),
            None => open.push_str(&format!(" {k}")),
        }
    }
    open.push('>');

    if is_void_html_tag(&el.tag) {
        out_lines.push(format!("{indent}{open}"));
        return;
    }

    let rendered_text = el
        .text
        .as_deref()
        .map(|t| substitute_numbering(t, item_number))
        .unwrap_or_default();

    if el.children.is_empty() {
        out_lines.push(format!("{indent}{open}{rendered_text}</{}>", el.tag));
    } else {
        out_lines.push(format!("{indent}{open}"));
        if !rendered_text.is_empty() {
            out_lines.push(format!("{}  {rendered_text}", indent));
        }
        render_emmet_items(&el.children, depth + 1, item_number, out_lines);
        out_lines.push(format!("{indent}</{}>", el.tag));
    }
}

fn substitute_numbering(s: &str, item_number: Option<usize>) -> String {
    let Some(num) = item_number else {
        return s.to_string();
    };
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let mut width = 0usize;
            while i < bytes.len() && bytes[i] == b'$' {
                width += 1;
                i += 1;
            }
            out.push_str(&format!("{num:0>width$}"));
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_void_html_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Embedded language region detected inside a host source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageInjection {
    pub language: EditorLanguage,
    pub start_byte: usize,
    pub end_byte: usize,
    pub content: String,
}

/// Detects embedded language injections inside `source`:
/// - SQL queries inside PHP, Python, Go, Rust, JS/TS, and Java strings / heredocs;
/// - HTML and CSS inside JS/TS template literals (tagged or untagged);
/// - Regex literals (JS/TS `/pattern/flags`, Python `re.*`, Go `regexp.*`, Rust `Regex::new`, PHP `preg_*`).
pub fn detect_language_injections(
    source: &str,
    host_language: EditorLanguage,
) -> Vec<LanguageInjection> {
    let mut injections = Vec::new();

    // 1. Detect regex calls / literals first so we know their spans.
    detect_regex_injections(source, host_language, &mut injections);

    // 2. Scan string literals & template literals for SQL, HTML, and CSS.
    for lit in scan_string_literals(source, host_language) {
        // Avoid duplicating a string already classified as a Regex argument.
        if injections
            .iter()
            .any(|inj| inj.start_byte == lit.content_start && inj.end_byte == lit.content_end)
        {
            continue;
        }
        let content = &source[lit.content_start..lit.content_end];

        // Tagged template literals in JS/TS (`html`...``, `css`...``, `sql`...``)
        if let Some(tag) = lit.template_tag.as_deref() {
            let lang = match tag.to_ascii_lowercase().as_str() {
                "html" | "svg" => Some(EditorLanguage::Html),
                "css" | "scss" => Some(EditorLanguage::Css),
                "sql" => Some(EditorLanguage::Sql),
                _ => None,
            };
            if let Some(language) = lang {
                injections.push(LanguageInjection {
                    language,
                    start_byte: lit.content_start,
                    end_byte: lit.content_end,
                    content: content.to_string(),
                });
                continue;
            }
        }

        // SQL detection in strings (PHP, Python, Go, Rust, JS/TS, Java)
        if looks_like_sql(content) {
            injections.push(LanguageInjection {
                language: EditorLanguage::Sql,
                start_byte: lit.content_start,
                end_byte: lit.content_end,
                content: content.to_string(),
            });
            continue;
        }

        // HTML / CSS detection in JS/TS template literals
        if lit.is_template_literal
            && matches!(
                host_language,
                EditorLanguage::JavaScript | EditorLanguage::TypeScript
            )
        {
            if looks_like_html(content) {
                injections.push(LanguageInjection {
                    language: EditorLanguage::Html,
                    start_byte: lit.content_start,
                    end_byte: lit.content_end,
                    content: content.to_string(),
                });
            } else if looks_like_css(content) {
                injections.push(LanguageInjection {
                    language: EditorLanguage::Css,
                    start_byte: lit.content_start,
                    end_byte: lit.content_end,
                    content: content.to_string(),
                });
            }
        }
    }

    injections.sort_by_key(|i| (i.start_byte, i.end_byte));
    injections
}

struct ScannedLiteral {
    content_start: usize,
    content_end: usize,
    is_template_literal: bool,
    template_tag: Option<String>,
}

fn scan_string_literals(source: &str, host: EditorLanguage) -> Vec<ScannedLiteral> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < len {
        // Skip line comments
        if host != EditorLanguage::Python && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/'
        {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if matches!(host, EditorLanguage::Python | EditorLanguage::Php) && bytes[i] == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Skip block comments
        if host != EditorLanguage::Python && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*'
        {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }

        // PHP heredoc <<<SQL ... SQL
        if host == EditorLanguage::Php && bytes[i..].starts_with(b"<<<") {
            let mut j = i + 3;
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\'' || bytes[j] == b'"') {
                j += 1;
            }
            let tag_start = j;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let tag = &source[tag_start..j];
            if !tag.is_empty() {
                if let Some(nl) = source[j..].find('\n') {
                    let content_start = j + nl + 1;
                    let end_marker = format!("\n{tag}");
                    if let Some(end_rel) = source[content_start..].find(&end_marker) {
                        let content_end = content_start + end_rel;
                        out.push(ScannedLiteral {
                            content_start,
                            content_end,
                            is_template_literal: false,
                            template_tag: Some(tag.to_string()),
                        });
                        i = content_end + end_marker.len();
                        continue;
                    }
                }
            }
        }

        // Python triple-quoted strings
        if host == EditorLanguage::Python
            && i + 2 < len
            && matches!(bytes[i], b'"' | b'\'')
            && bytes[i + 1] == bytes[i]
            && bytes[i + 2] == bytes[i]
        {
            let q = bytes[i];
            let content_start = i + 3;
            let mut j = content_start;
            while j + 2 < len {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(len);
                } else if bytes[j] == q && bytes[j + 1] == q && bytes[j + 2] == q {
                    out.push(ScannedLiteral {
                        content_start,
                        content_end: j,
                        is_template_literal: false,
                        template_tag: None,
                    });
                    j += 3;
                    break;
                } else {
                    j += 1;
                }
            }
            i = j;
            continue;
        }

        // Backtick string (Go raw string, JS/TS template literal)
        if bytes[i] == b'`'
            && matches!(
                host,
                EditorLanguage::Go | EditorLanguage::JavaScript | EditorLanguage::TypeScript
            )
        {
            let tag = if matches!(
                host,
                EditorLanguage::JavaScript | EditorLanguage::TypeScript
            ) {
                extract_preceding_ident(source, i)
            } else {
                None
            };
            let content_start = i + 1;
            let mut j = content_start;
            while j < len {
                if bytes[j] == b'\\' && host != EditorLanguage::Go {
                    j = (j + 2).min(len);
                } else if bytes[j] == b'`' {
                    out.push(ScannedLiteral {
                        content_start,
                        content_end: j,
                        is_template_literal: matches!(
                            host,
                            EditorLanguage::JavaScript | EditorLanguage::TypeScript
                        ),
                        template_tag: tag,
                    });
                    j += 1;
                    break;
                } else {
                    j += 1;
                }
            }
            i = j;
            continue;
        }

        // Standard "..." or '...'
        if bytes[i] == b'"' || (bytes[i] == b'\'' && host != EditorLanguage::Rust) {
            let q = bytes[i];
            let content_start = i + 1;
            let mut j = content_start;
            while j < len {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(len);
                } else if bytes[j] == q {
                    out.push(ScannedLiteral {
                        content_start,
                        content_end: j,
                        is_template_literal: false,
                        template_tag: None,
                    });
                    j += 1;
                    break;
                } else if bytes[j] == b'\n' && host == EditorLanguage::Go {
                    break;
                } else {
                    j += 1;
                }
            }
            i = j;
            continue;
        }

        i += 1;
    }

    out
}

fn extract_preceding_ident(source: &str, pos: usize) -> Option<String> {
    let bytes = source.as_bytes();
    let mut start = pos;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    if start < pos {
        Some(source[start..pos].to_string())
    } else {
        None
    }
}

fn looks_like_sql(content: &str) -> bool {
    let upper = content.trim().to_ascii_uppercase();
    if upper.len() < 12 {
        return false;
    }
    (upper.starts_with("SELECT ") && upper.contains(" FROM "))
        || upper.starts_with("INSERT INTO ")
        || (upper.starts_with("UPDATE ") && upper.contains(" SET "))
        || upper.starts_with("DELETE FROM ")
        || upper.starts_with("CREATE TABLE ")
        || upper.starts_with("ALTER TABLE ")
        || upper.starts_with("DROP TABLE ")
        || (upper.starts_with("WITH ") && upper.contains(" AS (") && upper.contains("SELECT "))
}

fn looks_like_html(content: &str) -> bool {
    static HTML_RE: OnceLock<Regex> = OnceLock::new();
    let trimmed = content.trim();
    if !trimmed.contains('<') || !trimmed.contains('>') {
        return false;
    }
    let re = HTML_RE.get_or_init(|| {
        Regex::new(r"<([a-zA-Z][a-zA-Z0-9-]*)\b[^>]*>(?:[\s\S]*?</[a-zA-Z][a-zA-Z0-9-]*>)?")
            .unwrap()
    });
    re.is_match(trimmed) && (trimmed.contains("</") || trimmed.contains("/>"))
}

fn looks_like_css(content: &str) -> bool {
    static CSS_RE: OnceLock<Regex> = OnceLock::new();
    let trimmed = content.trim();
    let re = CSS_RE.get_or_init(|| {
        Regex::new(r"[.#a-zA-Z][a-zA-Z0-9_:\s,>+~.-]*\{[^}]*[a-z-]+\s*:\s*[^;]+;[^}]*\}").unwrap()
    });
    re.is_match(trimmed)
}

fn detect_regex_injections(source: &str, host: EditorLanguage, out: &mut Vec<LanguageInjection>) {
    static PY_RE: OnceLock<Regex> = OnceLock::new();
    static GO_RE: OnceLock<Regex> = OnceLock::new();
    static RS_RE: OnceLock<Regex> = OnceLock::new();
    static PHP_RE: OnceLock<Regex> = OnceLock::new();

    match host {
        EditorLanguage::JavaScript | EditorLanguage::TypeScript => {
            detect_js_regex_literals(source, out);
        }
        EditorLanguage::Python => {
            let re = PY_RE.get_or_init(|| {
                Regex::new(
                    r#"re\.(?:compile|search|match|fullmatch|sub|findall|finditer|split)\(\s*[rRuUbB]?(?:'((?:\\.|[^'\\])*)'|"((?:\\.|[^"\\])*)")"#,
                )
                .unwrap()
            });
            for cap in re.captures_iter(source) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    out.push(LanguageInjection {
                        language: EditorLanguage::Regex,
                        start_byte: m.start(),
                        end_byte: m.end(),
                        content: m.as_str().to_string(),
                    });
                }
            }
        }
        EditorLanguage::Go => {
            let re = GO_RE.get_or_init(|| {
                Regex::new(
                    r#"regexp\.(?:MustCompile|Compile)\(\s*(?:`([^`]+)`|"((?:\\.|[^"\\])+)")"#,
                )
                .unwrap()
            });
            for cap in re.captures_iter(source) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    out.push(LanguageInjection {
                        language: EditorLanguage::Regex,
                        start_byte: m.start(),
                        end_byte: m.end(),
                        content: m.as_str().to_string(),
                    });
                }
            }
        }
        EditorLanguage::Rust => {
            let re = RS_RE.get_or_init(|| {
                Regex::new(r##"Regex::new\(\s*(?:r#"([^"]+)"#|r"([^"]+)"|"((?:\\.|[^"\\])+)")"##)
                    .unwrap()
            });
            for cap in re.captures_iter(source) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
                    out.push(LanguageInjection {
                        language: EditorLanguage::Regex,
                        start_byte: m.start(),
                        end_byte: m.end(),
                        content: m.as_str().to_string(),
                    });
                }
            }
        }
        EditorLanguage::Php => {
            let re = PHP_RE.get_or_init(|| {
                Regex::new(
                    r#"preg_(?:match|match_all|replace|split|grep)\(\s*(?:'((?:\\.|[^'\\])*)'|"((?:\\.|[^"\\])*)")"#,
                )
                .unwrap()
            });
            for cap in re.captures_iter(source) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                    out.push(LanguageInjection {
                        language: EditorLanguage::Regex,
                        start_byte: m.start(),
                        end_byte: m.end(),
                        content: m.as_str().to_string(),
                    });
                }
            }
        }
        _ => {}
    }
}

fn detect_js_regex_literals(source: &str, out: &mut Vec<LanguageInjection>) {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // Skip comments and strings
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        if matches!(bytes[i], b'"' | b'\'' | b'`') {
            let q = bytes[i];
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        if bytes[i] == b'/' && prev_allows_js_regex(source, i) {
            let content_start = i + 1;
            let mut j = content_start;
            let mut in_class = false;
            let mut found_end = None;
            while j < len && bytes[j] != b'\n' {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(len);
                    continue;
                }
                if bytes[j] == b'[' {
                    in_class = true;
                } else if bytes[j] == b']' {
                    in_class = false;
                } else if bytes[j] == b'/' && !in_class {
                    found_end = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(content_end) = found_end {
                if content_end > content_start {
                    out.push(LanguageInjection {
                        language: EditorLanguage::Regex,
                        start_byte: content_start,
                        end_byte: content_end,
                        content: source[content_start..content_end].to_string(),
                    });
                    // Skip flags like `gimsuy`
                    let mut after = content_end + 1;
                    while after < len && bytes[after].is_ascii_alphabetic() {
                        after += 1;
                    }
                    i = after;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn prev_allows_js_regex(source: &str, slash_pos: usize) -> bool {
    let before = source[..slash_pos].trim_end();
    if before.is_empty() {
        return true;
    }
    let last = *before.as_bytes().last().unwrap();
    if matches!(
        last,
        b'=' | b'(' | b',' | b'[' | b'!' | b'&' | b'|' | b'?' | b':' | b';' | b'{' | b'}' | b'~'
    ) {
        return true;
    }
    before.ends_with("return") || before.ends_with("case") || before.ends_with("throw")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_template_engine_expands_linked_tabstops_and_end_caret() {
        let engine = LiveTemplateEngine::new();
        let mut vals = HashMap::new();
        vals.insert("ERR".to_string(), "readErr".to_string());

        let expanded = engine
            .expand(EditorLanguage::Go, "ife", "\t", &vals)
            .unwrap();
        assert_eq!(
            expanded.text,
            "if readErr != nil {\n\t\treturn readErr\n\t}"
        );
        assert_eq!(expanded.cursor_offset, expanded.text.len());
        assert_eq!(expanded.tabstops.len(), 1);
        assert_eq!(expanded.tabstops[0].name, "ERR");
        assert_eq!(expanded.tabstops[0].ranges.len(), 2);
        for r in &expanded.tabstops[0].ranges {
            assert_eq!(&expanded.text[r.clone()], "readErr");
        }

        // Rust built-in template
        let rs_test = engine
            .expand(EditorLanguage::Rust, "test", "    ", &HashMap::new())
            .unwrap();
        assert!(rs_test.text.contains("#[test]\n    fn test_case()"));
        assert!(rs_test.cursor_offset < rs_test.text.len());
    }

    #[test]
    fn surround_with_handles_blocks_delimiters_and_html_tags() {
        let go_if = surround_with("doWork()", SurroundKind::If, EditorLanguage::Go, "\t");
        assert_eq!(go_if.text, "if cond {\n\t\tdoWork()\n\t}");

        let py_try = surround_with(
            "x = 1 / n",
            SurroundKind::Try,
            EditorLanguage::Python,
            "    ",
        );
        assert!(py_try
            .text
            .starts_with("try:\n        x = 1 / n\n    except Exception as e:"));

        let parens = surround_with("a + b", SurroundKind::Parens, EditorLanguage::Rust, "");
        assert_eq!(parens.text, "(a + b)");

        let quotes = surround_with("hello", SurroundKind::Quotes, EditorLanguage::Rust, "");
        assert_eq!(quotes.text, "\"hello\"");

        let tag = surround_with(
            "Title",
            SurroundKind::HtmlTag("h1".into()),
            EditorLanguage::Html,
            "",
        );
        assert_eq!(tag.text, "<h1>Title</h1>");
    }

    #[test]
    fn emmet_expands_nested_multiplied_attributes_text_and_siblings() {
        let expanded = expand_emmet("div.card>ul>li.item*3").unwrap();
        assert_eq!(
            expanded,
            "<div class=\"card\">\n  <ul>\n    <li class=\"item\"></li>\n    <li class=\"item\"></li>\n    <li class=\"item\"></li>\n  </ul>\n</div>"
        );

        let numbered =
            expand_emmet("nav#main>a.link-$[href=\"/page-$\"]{Page $$}*2+span.badge{New}").unwrap();
        assert!(numbered.contains("<nav id=\"main\">"));
        assert!(numbered.contains("<a class=\"link-1\" href=\"/page-1\">Page 01</a>"));
        assert!(numbered.contains("<a class=\"link-2\" href=\"/page-2\">Page 02</a>"));
        assert!(numbered.contains("<span class=\"badge\">New</span>"));

        let grouped = expand_emmet("(header>h1{GLCode})+(main>input[type=text])").unwrap();
        assert!(grouped.contains("<header>\n  <h1>GLCode</h1>\n</header>"));
        assert!(grouped.contains("<main>\n  <input type=\"text\">\n</main>"));

        let climbed = expand_emmet("div>p>a^span").unwrap();
        assert_eq!(
            climbed,
            "<div>\n  <p>\n    <a></a>\n  </p>\n  <span></span>\n</div>"
        );
    }

    #[test]
    fn detects_python_and_untagged_js_injections() {
        let py_src =
            "q = \"\"\"SELECT id FROM orders WHERE total > 10\"\"\"\np = re.compile(r\"[0-9]+\")\n";
        let py_inj = detect_language_injections(py_src, EditorLanguage::Python);
        assert!(py_inj.iter().any(|i| i.language == EditorLanguage::Sql));
        assert!(py_inj
            .iter()
            .any(|i| i.language == EditorLanguage::Regex && i.content == "[0-9]+"));

        let js_src = "const view = `<section><p>Hi</p></section>`;\nconst cssBlock = `.btn { display: flex; }`;\n";
        let js_inj = detect_language_injections(js_src, EditorLanguage::JavaScript);
        assert!(js_inj.iter().any(|i| i.language == EditorLanguage::Html));
        assert!(js_inj.iter().any(|i| i.language == EditorLanguage::Css));
    }

    #[test]
    fn detects_sql_html_css_and_regex_language_injections() {
        // SQL in Go + regex
        let go_src = r#"
query := "SELECT id, email FROM users WHERE active = true"
re := regexp.MustCompile(`^[a-z0-9_]+$`)
"#;
        let go_inj = detect_language_injections(go_src, EditorLanguage::Go);
        assert!(go_inj
            .iter()
            .any(|i| i.language == EditorLanguage::Sql && i.content.contains("SELECT id")));
        assert!(go_inj
            .iter()
            .any(|i| i.language == EditorLanguage::Regex && i.content == "^[a-z0-9_]+$"));

        // SQL in PHP
        let php_src = r#"<?php
$sql = "INSERT INTO sessions (user_id, token) VALUES (?, ?)";
preg_match('/^\d{4}-\d{2}-\d{2}$/', $date);
"#;
        let php_inj = detect_language_injections(php_src, EditorLanguage::Php);
        assert!(php_inj.iter().any(|i| i.language == EditorLanguage::Sql));
        assert!(php_inj.iter().any(|i| i.language == EditorLanguage::Regex));

        // HTML, CSS, and regex in TypeScript template literals
        let ts_src = r#"
const tpl = html`<div class="box"><span>Hello</span></div>`;
const style = css`.box { color: red; padding: 8px; }`;
const pattern = /^[A-Z][a-z]+$/gi;
const ratio = total / count;
"#;
        let ts_inj = detect_language_injections(ts_src, EditorLanguage::TypeScript);
        assert!(ts_inj.iter().any(|i| i.language == EditorLanguage::Html));
        assert!(ts_inj.iter().any(|i| i.language == EditorLanguage::Css));
        let regexes: Vec<_> = ts_inj
            .iter()
            .filter(|i| i.language == EditorLanguage::Regex)
            .collect();
        assert_eq!(regexes.len(), 1);
        assert_eq!(regexes[0].content, "^[A-Z][a-z]+$");
    }
}

#[cfg(test)]
mod dollar_escape_tests {
    use super::*;

    #[test]
    fn php_foreach_template_expands_to_valid_php() {
        let engine = LiveTemplateEngine::new();
        let out = engine
            .expand(
                EditorLanguage::Php,
                "fore",
                "",
                &std::collections::HashMap::new(),
            )
            .unwrap();
        assert!(
            out.text.starts_with("foreach ($items as $item) {"),
            "{}",
            out.text
        );
        let ts = &out.tabstops[0];
        assert_eq!(&out.text[ts.ranges[0].clone()], "$items");
    }
}
