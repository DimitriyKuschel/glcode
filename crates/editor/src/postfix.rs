//! Multi-language postfix completion engine.
//!
//! Transforms `<expr>.<suffix>` at the cursor into an expanded statement or
//! expression (e.g. Go `svc.IssueToken("alice").rr`, `items.forr`, `user.nn`;
//! Rust `val.some`, `res.ok`, `expr.dbg`, `fut.try`; TypeScript `items.forr`,
//! `val.log`; Python `items.for`, `user.nn`; PHP `$items.forr`, `$user.nn`),
//! preserving indentation and balancing parentheses, brackets, and string literals
//! when isolating `<expr>`.

use serde::{Deserialize, Serialize};

use crate::highlight::EditorLanguage;

/// Target language for postfix template expansion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PostfixLanguage {
    #[default]
    Go,
    Rust,
    TypeScript,
    Python,
    Php,
}

impl PostfixLanguage {
    /// Maps an `EditorLanguage` to its corresponding `PostfixLanguage`, if supported.
    pub fn from_editor_language(lang: EditorLanguage) -> Option<Self> {
        match lang {
            EditorLanguage::Go => Some(Self::Go),
            EditorLanguage::Rust => Some(Self::Rust),
            EditorLanguage::TypeScript | EditorLanguage::JavaScript => Some(Self::TypeScript),
            EditorLanguage::Python => Some(Self::Python),
            EditorLanguage::Php => Some(Self::Php),
            _ => None,
        }
    }
}

/// Declarative specification of a postfix template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostfixTemplateSpec {
    pub key: &'static str,
    pub description: &'static str,
    pub example: &'static str,
}

/// Completion item offered when the user types `<expr>.<partial>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostfixCandidate {
    pub key: &'static str,
    pub description: &'static str,
    pub expression: String,
    pub preview: String,
}

/// Transactional text replacement produced by expanding a postfix template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostfixEdit {
    /// Byte offset inside the line where the expression begins.
    pub replace_start: usize,
    /// Byte offset inside the line where the postfix trigger ends (usually cursor).
    pub replace_end: usize,
    /// Replacement text to splice into `[replace_start..replace_end]`.
    pub replacement: String,
    /// Byte offset inside `replacement` where the editor should place the caret.
    pub cursor_offset: usize,
    pub template_key: &'static str,
    pub expression: String,
}

impl PostfixEdit {
    /// Applies this edit to `line` and returns `(updated_text, new_caret_byte_offset)`.
    pub fn apply_to_line(&self, line: &str) -> (String, usize) {
        let mut out = String::with_capacity(line.len() + self.replacement.len());
        out.push_str(&line[..self.replace_start]);
        out.push_str(&self.replacement);
        out.push_str(&line[self.replace_end..]);
        (out, self.replace_start + self.cursor_offset)
    }
}

/// Registry of language-aware postfix templates.
///
/// `PostfixRegistry::default()` and `PostfixRegistry::new()` construct the Go registry
/// for backwards compatibility; use `PostfixRegistry::for_language(...)` for other languages.
#[derive(Debug, Clone)]
pub struct PostfixRegistry {
    language: PostfixLanguage,
    specs: Vec<PostfixTemplateSpec>,
}

impl Default for PostfixRegistry {
    fn default() -> Self {
        Self::for_language(PostfixLanguage::Go)
    }
}

impl PostfixRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry populated with postfix templates for `language`.
    pub fn for_language(language: PostfixLanguage) -> Self {
        let specs = match language {
            PostfixLanguage::Go => go_specs(),
            PostfixLanguage::Rust => rust_specs(),
            PostfixLanguage::TypeScript => typescript_specs(),
            PostfixLanguage::Python => python_specs(),
            PostfixLanguage::Php => php_specs(),
        };
        Self { language, specs }
    }

    pub fn language(&self) -> PostfixLanguage {
        self.language
    }

    pub fn templates(&self) -> &[PostfixTemplateSpec] {
        &self.specs
    }

    /// Lists matching postfix candidates for `<expr>.<partial_key>` at `cursor_byte`.
    pub fn suggest(&self, line: &str, cursor_byte: usize) -> Vec<PostfixCandidate> {
        let Some(parsed) = parse_postfix_context(line, cursor_byte, self.language) else {
            return Vec::new();
        };
        let indent = leading_indent(line);
        let mut out = Vec::new();
        for spec in &self.specs {
            if spec.key.starts_with(parsed.suffix) {
                let (preview, _) = render_template(self.language, spec.key, parsed.expr, indent);
                out.push(PostfixCandidate {
                    key: spec.key,
                    description: spec.description,
                    expression: parsed.expr.to_string(),
                    preview,
                });
            }
        }
        out
    }

    /// Expands an exact postfix trigger `<expr>.<key>` at `cursor_byte`.
    pub fn expand(&self, line: &str, cursor_byte: usize) -> Option<PostfixEdit> {
        let parsed = parse_postfix_context(line, cursor_byte, self.language)?;
        let spec = self.specs.iter().find(|s| s.key == parsed.suffix)?;
        let indent = leading_indent(line);
        let (replacement, cursor_offset) =
            render_template(self.language, spec.key, parsed.expr, indent);
        Some(PostfixEdit {
            replace_start: parsed.expr_start,
            replace_end: parsed.suffix_end,
            replacement,
            cursor_offset,
            template_key: spec.key,
            expression: parsed.expr.to_string(),
        })
    }
}

/// Convenience helper using default Go postfix registry.
pub fn suggest_postfix(line: &str, cursor_byte: usize) -> Vec<PostfixCandidate> {
    PostfixRegistry::new().suggest(line, cursor_byte)
}

/// Convenience helper expanding an exact Go postfix template at `cursor_byte`.
pub fn expand_postfix(line: &str, cursor_byte: usize) -> Option<PostfixEdit> {
    PostfixRegistry::new().expand(line, cursor_byte)
}

/// Expands and applies the Go postfix template at the end of `line`.
pub fn apply_postfix(line: &str) -> Option<(String, usize, PostfixEdit)> {
    let edit = expand_postfix(line, line.len())?;
    let (updated, caret) = edit.apply_to_line(line);
    Some((updated, caret, edit))
}

/// Suggests postfix candidates for `language` at `cursor_byte`.
pub fn suggest_postfix_for(
    language: PostfixLanguage,
    line: &str,
    cursor_byte: usize,
) -> Vec<PostfixCandidate> {
    PostfixRegistry::for_language(language).suggest(line, cursor_byte)
}

/// Expands an exact postfix template for `language` at `cursor_byte`.
pub fn expand_postfix_for(
    language: PostfixLanguage,
    line: &str,
    cursor_byte: usize,
) -> Option<PostfixEdit> {
    PostfixRegistry::for_language(language).expand(line, cursor_byte)
}

/// Expands and applies a postfix template for `language` at the end of `line`.
pub fn apply_postfix_for(
    language: PostfixLanguage,
    line: &str,
) -> Option<(String, usize, PostfixEdit)> {
    let edit = expand_postfix_for(language, line, line.len())?;
    let (updated, caret) = edit.apply_to_line(line);
    Some((updated, caret, edit))
}

fn go_specs() -> Vec<PostfixTemplateSpec> {
    vec![
        PostfixTemplateSpec {
            key: "if",
            description: "Wrap boolean expression in if statement",
            example: "expr.if -> if expr { ... }",
        },
        PostfixTemplateSpec {
            key: "not",
            description: "Negate boolean expression",
            example: "expr.not -> !expr",
        },
        PostfixTemplateSpec {
            key: "nn",
            description: "Check expression is not nil",
            example: "expr.nn -> if expr != nil { ... }",
        },
        PostfixTemplateSpec {
            key: "nil",
            description: "Check expression is nil",
            example: "expr.nil -> if expr == nil { ... }",
        },
        PostfixTemplateSpec {
            key: "err",
            description: "Return early when error is non-nil",
            example: "err.err -> if err != nil { return err }",
        },
        PostfixTemplateSpec {
            key: "rr",
            description: "Capture result and error with immediate error check",
            example: "call().rr -> res, err := call(); if err != nil { return err }",
        },
        PostfixTemplateSpec {
            key: "var",
            description: "Introduce short variable declaration",
            example: "expr.var -> v := expr",
        },
        PostfixTemplateSpec {
            key: "for",
            description: "Iterate with index loop",
            example: "items.for -> for i := 0; i < len(items); i++ { ... }",
        },
        PostfixTemplateSpec {
            key: "forr",
            description: "Iterate with for-range loop",
            example: "items.forr -> for _, item := range items { ... }",
        },
        PostfixTemplateSpec {
            key: "ret",
            description: "Return expression",
            example: "expr.ret -> return expr",
        },
        PostfixTemplateSpec {
            key: "return",
            description: "Return expression",
            example: "expr.return -> return expr",
        },
        PostfixTemplateSpec {
            key: "log",
            description: "Print expression with fmt.Println",
            example: "expr.log -> fmt.Println(expr)",
        },
        PostfixTemplateSpec {
            key: "len",
            description: "Wrap expression in len(...)",
            example: "expr.len -> len(expr)",
        },
        PostfixTemplateSpec {
            key: "par",
            description: "Wrap expression in parentheses",
            example: "expr.par -> (expr)",
        },
    ]
}

fn rust_specs() -> Vec<PostfixTemplateSpec> {
    vec![
        PostfixTemplateSpec {
            key: "if",
            description: "Wrap boolean expression in if block",
            example: "expr.if -> if expr { ... }",
        },
        PostfixTemplateSpec {
            key: "not",
            description: "Negate boolean expression",
            example: "expr.not -> !expr",
        },
        PostfixTemplateSpec {
            key: "nn",
            description: "Unwrap Option with if let Some",
            example: "opt.nn -> if let Some(v) = opt { ... }",
        },
        PostfixTemplateSpec {
            key: "var",
            description: "Bind expression with let",
            example: "expr.var -> let v = expr;",
        },
        PostfixTemplateSpec {
            key: "let",
            description: "Bind expression with let",
            example: "expr.let -> let v = expr;",
        },
        PostfixTemplateSpec {
            key: "for",
            description: "Iterate over expression",
            example: "items.for -> for item in items { ... }",
        },
        PostfixTemplateSpec {
            key: "forr",
            description: "Iterate by reference over expression",
            example: "items.forr -> for item in &items { ... }",
        },
        PostfixTemplateSpec {
            key: "match",
            description: "Match on expression",
            example: "expr.match -> match expr { ... }",
        },
        PostfixTemplateSpec {
            key: "some",
            description: "Wrap expression in Some(...)",
            example: "expr.some -> Some(expr)",
        },
        PostfixTemplateSpec {
            key: "ok",
            description: "Wrap expression in Ok(...)",
            example: "expr.ok -> Ok(expr)",
        },
        PostfixTemplateSpec {
            key: "err",
            description: "Wrap expression in Err(...)",
            example: "expr.err -> Err(expr)",
        },
        PostfixTemplateSpec {
            key: "dbg",
            description: "Wrap expression in dbg!(...)",
            example: "expr.dbg -> dbg!(expr)",
        },
        PostfixTemplateSpec {
            key: "log",
            description: "Print expression with println!",
            example: "expr.log -> println!(\"{:?}\", expr);",
        },
        PostfixTemplateSpec {
            key: "try",
            description: "Propagate error with ? operator",
            example: "expr.try -> expr?",
        },
        PostfixTemplateSpec {
            key: "ret",
            description: "Return expression",
            example: "expr.ret -> return expr;",
        },
        PostfixTemplateSpec {
            key: "return",
            description: "Return expression",
            example: "expr.return -> return expr;",
        },
        PostfixTemplateSpec {
            key: "par",
            description: "Wrap expression in parentheses",
            example: "expr.par -> (expr)",
        },
    ]
}

fn typescript_specs() -> Vec<PostfixTemplateSpec> {
    vec![
        PostfixTemplateSpec {
            key: "if",
            description: "Wrap boolean expression in if statement",
            example: "expr.if -> if (expr) { ... }",
        },
        PostfixTemplateSpec {
            key: "not",
            description: "Negate boolean expression",
            example: "expr.not -> !expr",
        },
        PostfixTemplateSpec {
            key: "nn",
            description: "Check expression is not null/undefined",
            example: "expr.nn -> if (expr != null) { ... }",
        },
        PostfixTemplateSpec {
            key: "null",
            description: "Check expression is null/undefined",
            example: "expr.null -> if (expr == null) { ... }",
        },
        PostfixTemplateSpec {
            key: "var",
            description: "Introduce const binding",
            example: "expr.var -> const v = expr;",
        },
        PostfixTemplateSpec {
            key: "let",
            description: "Introduce mutable let binding",
            example: "expr.let -> let v = expr;",
        },
        PostfixTemplateSpec {
            key: "for",
            description: "Iterate with index loop",
            example: "items.for -> for (let i = 0; i < items.length; i++) { ... }",
        },
        PostfixTemplateSpec {
            key: "forr",
            description: "Iterate with for-of loop",
            example: "items.forr -> for (const item of items) { ... }",
        },
        PostfixTemplateSpec {
            key: "log",
            description: "Log expression with console.log",
            example: "expr.log -> console.log(expr);",
        },
        PostfixTemplateSpec {
            key: "await",
            description: "Await promise expression",
            example: "expr.await -> await expr",
        },
        PostfixTemplateSpec {
            key: "try",
            description: "Wrap expression in try/catch",
            example: "expr.try -> try { expr; } catch (err) { ... }",
        },
        PostfixTemplateSpec {
            key: "ret",
            description: "Return expression",
            example: "expr.ret -> return expr;",
        },
        PostfixTemplateSpec {
            key: "return",
            description: "Return expression",
            example: "expr.return -> return expr;",
        },
        PostfixTemplateSpec {
            key: "par",
            description: "Wrap expression in parentheses",
            example: "expr.par -> (expr)",
        },
    ]
}

fn python_specs() -> Vec<PostfixTemplateSpec> {
    vec![
        PostfixTemplateSpec {
            key: "if",
            description: "Wrap expression in if block",
            example: "expr.if -> if expr:",
        },
        PostfixTemplateSpec {
            key: "not",
            description: "Negate expression with not",
            example: "expr.not -> not expr",
        },
        PostfixTemplateSpec {
            key: "nn",
            description: "Check expression is not None",
            example: "expr.nn -> if expr is not None:",
        },
        PostfixTemplateSpec {
            key: "none",
            description: "Check expression is None",
            example: "expr.none -> if expr is None:",
        },
        PostfixTemplateSpec {
            key: "var",
            description: "Assign expression to variable",
            example: "expr.var -> v = expr",
        },
        PostfixTemplateSpec {
            key: "for",
            description: "Iterate with for-in loop",
            example: "items.for -> for item in items:",
        },
        PostfixTemplateSpec {
            key: "forr",
            description: "Iterate with enumerate loop",
            example: "items.forr -> for idx, item in enumerate(items):",
        },
        PostfixTemplateSpec {
            key: "log",
            description: "Print expression",
            example: "expr.log -> print(expr)",
        },
        PostfixTemplateSpec {
            key: "len",
            description: "Wrap expression in len(...)",
            example: "expr.len -> len(expr)",
        },
        PostfixTemplateSpec {
            key: "try",
            description: "Wrap expression in try/except",
            example: "expr.try -> try: expr except Exception as e:",
        },
        PostfixTemplateSpec {
            key: "ret",
            description: "Return expression",
            example: "expr.ret -> return expr",
        },
        PostfixTemplateSpec {
            key: "return",
            description: "Return expression",
            example: "expr.return -> return expr",
        },
        PostfixTemplateSpec {
            key: "par",
            description: "Wrap expression in parentheses",
            example: "expr.par -> (expr)",
        },
    ]
}

fn php_specs() -> Vec<PostfixTemplateSpec> {
    vec![
        PostfixTemplateSpec {
            key: "if",
            description: "Wrap expression in if statement",
            example: "$cond.if -> if ($cond) { ... }",
        },
        PostfixTemplateSpec {
            key: "not",
            description: "Negate boolean expression",
            example: "$cond.not -> !$cond",
        },
        PostfixTemplateSpec {
            key: "nn",
            description: "Check expression is not null",
            example: "$user.nn -> if ($user !== null) { ... }",
        },
        PostfixTemplateSpec {
            key: "null",
            description: "Check expression is null",
            example: "$user.null -> if ($user === null) { ... }",
        },
        PostfixTemplateSpec {
            key: "var",
            description: "Assign expression to PHP variable",
            example: "expr.var -> $v = expr;",
        },
        PostfixTemplateSpec {
            key: "for",
            description: "Iterate with indexed for loop",
            example: "$items.for -> for ($i = 0; $i < count($items); $i++) { ... }",
        },
        PostfixTemplateSpec {
            key: "forr",
            description: "Iterate with foreach loop",
            example: "$items.forr -> foreach ($items as $item) { ... }",
        },
        PostfixTemplateSpec {
            key: "log",
            description: "Dump expression with var_dump",
            example: "$val.log -> var_dump($val);",
        },
        PostfixTemplateSpec {
            key: "try",
            description: "Wrap expression in try/catch",
            example: "$call.try -> try { $call; } catch (\\Throwable $e) { ... }",
        },
        PostfixTemplateSpec {
            key: "ret",
            description: "Return expression",
            example: "$val.ret -> return $val;",
        },
        PostfixTemplateSpec {
            key: "return",
            description: "Return expression",
            example: "$val.return -> return $val;",
        },
        PostfixTemplateSpec {
            key: "par",
            description: "Wrap expression in parentheses",
            example: "$expr.par -> ($expr)",
        },
    ]
}

struct ParsedContext<'a> {
    expr_start: usize,
    expr: &'a str,
    suffix: &'a str,
    suffix_end: usize,
}

fn parse_postfix_context<'a>(
    line: &'a str,
    cursor_byte: usize,
    language: PostfixLanguage,
) -> Option<ParsedContext<'a>> {
    let end = cursor_byte.min(line.len());
    if !line.is_char_boundary(end) {
        return None;
    }
    let before = &line[..end];
    let bytes = before.as_bytes();

    // 1. Scan backwards across alphabetic suffix after `.`
    let mut i = bytes.len();
    while i > 0 && bytes[i - 1].is_ascii_alphabetic() {
        i -= 1;
    }
    if i == 0 || bytes[i - 1] != b'.' {
        return None;
    }
    let suffix = &before[i..];
    let dot_pos = i - 1;
    if dot_pos == 0 {
        return None;
    }

    // 2. Scan backwards from `dot_pos` across the target expression.
    let expr_start = find_expr_start(before, dot_pos, language)?;
    let expr = before[expr_start..dot_pos].trim();
    if expr.is_empty() {
        return None;
    }

    Some(ParsedContext {
        expr_start,
        expr,
        suffix,
        suffix_end: end,
    })
}

fn find_expr_start(before: &str, dot_pos: usize, language: PostfixLanguage) -> Option<usize> {
    let bytes = before.as_bytes();
    let mut i = dot_pos;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut in_dquote = false;
    let mut in_squote = false;
    let mut in_raw_str = false;

    while i > 0 {
        let b = bytes[i - 1];
        if in_dquote {
            if b == b'"' && !(i >= 2 && bytes[i - 2] == b'\\') {
                in_dquote = false;
            }
            i -= 1;
            continue;
        }
        if in_squote {
            if b == b'\'' && !(i >= 2 && bytes[i - 2] == b'\\') {
                in_squote = false;
            }
            i -= 1;
            continue;
        }
        if in_raw_str {
            if b == b'`' {
                in_raw_str = false;
            }
            i -= 1;
            continue;
        }

        match b {
            b'"' => {
                in_dquote = true;
                i -= 1;
            }
            b'\'' if language != PostfixLanguage::Rust => {
                in_squote = true;
                i -= 1;
            }
            b'`' => {
                in_raw_str = true;
                i -= 1;
            }
            b')' => {
                paren_depth += 1;
                i -= 1;
            }
            b'(' => {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
                i -= 1;
            }
            b']' => {
                bracket_depth += 1;
                i -= 1;
            }
            b'[' => {
                if bracket_depth == 0 {
                    break;
                }
                bracket_depth -= 1;
                i -= 1;
            }
            _ if paren_depth > 0 || bracket_depth > 0 => {
                i -= 1;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'*' | b'&' | b'!' => {
                i -= 1;
            }
            b'$' if language == PostfixLanguage::Php || language == PostfixLanguage::TypeScript => {
                i -= 1;
            }
            // Allow `::` path separator in Rust / PHP
            b':' if matches!(language, PostfixLanguage::Rust | PostfixLanguage::Php)
                && i >= 2
                && bytes[i - 2] == b':' =>
            {
                i -= 2;
            }
            // Allow `->` member operator in PHP
            b'>' if language == PostfixLanguage::Php && i >= 2 && bytes[i - 2] == b'-' => {
                i -= 2;
            }
            _ => break,
        }
    }

    if paren_depth > 0 || bracket_depth > 0 || in_dquote || in_squote || in_raw_str {
        return None;
    }

    while i < dot_pos && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < dot_pos {
        Some(i)
    } else {
        None
    }
}

fn leading_indent(line: &str) -> &str {
    let n = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &line[..n]
}

fn render_template(
    language: PostfixLanguage,
    key: &str,
    expr: &str,
    indent: &str,
) -> (String, usize) {
    match language {
        PostfixLanguage::Go => render_go_template(key, expr, indent),
        PostfixLanguage::Rust => render_rust_template(key, expr, indent),
        PostfixLanguage::TypeScript => render_ts_template(key, expr, indent),
        PostfixLanguage::Python => render_python_template(key, expr, indent),
        PostfixLanguage::Php => render_php_template(key, expr, indent),
    }
}

fn render_go_template(key: &str, expr: &str, indent: &str) -> (String, usize) {
    let inner = format!("{indent}\t");
    match key {
        "if" => {
            let prefix = format!("if {expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "not" => {
            let out = match expr.strip_prefix('!') {
                Some(unnegated) => unnegated.to_string(),
                None => format!("!{expr}"),
            };
            let caret = out.len();
            (out, caret)
        }
        "nn" => {
            let prefix = format!("if {expr} != nil {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "nil" => {
            let prefix = format!("if {expr} == nil {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "err" => {
            let out = format!("if {expr} != nil {{\n{inner}return {expr}\n{indent}}}");
            let caret = out.len();
            (out, caret)
        }
        "rr" => {
            let out = format!(
                "res, err := {expr}\n{indent}if err != nil {{\n{inner}return err\n{indent}}}"
            );
            let caret = out.len();
            (out, caret)
        }
        "var" => {
            let out = format!("v := {expr}");
            (out, 1) // Caret right after `v` for immediate rename.
        }
        "for" => {
            let prefix = format!("for i := 0; i < len({expr}); i++ {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "forr" => {
            let prefix = format!("for _, item := range {expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "ret" | "return" => {
            let out = format!("return {expr}");
            let caret = out.len();
            (out, caret)
        }
        "log" => {
            let out = format!("fmt.Println({expr})");
            let caret = out.len();
            (out, caret)
        }
        "len" => {
            let out = format!("len({expr})");
            let caret = out.len();
            (out, caret)
        }
        "par" => {
            let out = format!("({expr})");
            let caret = out.len();
            (out, caret)
        }
        _ => (expr.to_string(), expr.len()),
    }
}

fn render_rust_template(key: &str, expr: &str, indent: &str) -> (String, usize) {
    let inner = format!("{indent}    ");
    match key {
        "if" => {
            let prefix = format!("if {expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "not" => {
            let out = expr
                .strip_prefix('!')
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("!{expr}"));
            let caret = out.len();
            (out, caret)
        }
        "nn" => {
            let prefix = format!("if let Some(v) = {expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "var" | "let" => {
            let out = format!("let v = {expr};");
            (out, 5) // right after `let v`
        }
        "for" => {
            let prefix = format!("for item in {expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "forr" => {
            let prefix = format!("for item in &{expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "match" => {
            let prefix = format!("match {expr} {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "some" => {
            let out = format!("Some({expr})");
            let caret = out.len();
            (out, caret)
        }
        "ok" => {
            let out = format!("Ok({expr})");
            let caret = out.len();
            (out, caret)
        }
        "err" => {
            let out = format!("Err({expr})");
            let caret = out.len();
            (out, caret)
        }
        "dbg" => {
            let out = format!("dbg!({expr})");
            let caret = out.len();
            (out, caret)
        }
        "log" => {
            let out = format!("println!(\"{{:?}}\", {expr});");
            let caret = out.len();
            (out, caret)
        }
        "try" => {
            let out = format!("{expr}?");
            let caret = out.len();
            (out, caret)
        }
        "ret" | "return" => {
            let out = format!("return {expr};");
            let caret = out.len();
            (out, caret)
        }
        "par" => {
            let out = format!("({expr})");
            let caret = out.len();
            (out, caret)
        }
        _ => (expr.to_string(), expr.len()),
    }
}

fn render_ts_template(key: &str, expr: &str, indent: &str) -> (String, usize) {
    let inner = format!("{indent}  ");
    match key {
        "if" => {
            let prefix = format!("if ({expr}) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "not" => {
            let out = expr
                .strip_prefix('!')
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("!{expr}"));
            let caret = out.len();
            (out, caret)
        }
        "nn" => {
            let prefix = format!("if ({expr} != null) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "null" => {
            let prefix = format!("if ({expr} == null) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "var" => {
            let out = format!("const v = {expr};");
            (out, 7)
        }
        "let" => {
            let out = format!("let v = {expr};");
            (out, 5)
        }
        "for" => {
            let prefix = format!("for (let i = 0; i < {expr}.length; i++) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "forr" => {
            let prefix = format!("for (const item of {expr}) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "log" => {
            let out = format!("console.log({expr});");
            let caret = out.len();
            (out, caret)
        }
        "await" => {
            let out = format!("await {expr}");
            let caret = out.len();
            (out, caret)
        }
        "try" => {
            let prefix = format!("try {{\n{inner}{expr};\n{indent}}} catch (err) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "ret" | "return" => {
            let out = format!("return {expr};");
            let caret = out.len();
            (out, caret)
        }
        "par" => {
            let out = format!("({expr})");
            let caret = out.len();
            (out, caret)
        }
        _ => (expr.to_string(), expr.len()),
    }
}

fn render_python_template(key: &str, expr: &str, indent: &str) -> (String, usize) {
    let inner = format!("{indent}    ");
    match key {
        "if" => {
            let out = format!("if {expr}:\n{inner}");
            let caret = out.len();
            (out, caret)
        }
        "not" => {
            let out = expr
                .strip_prefix("not ")
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("not {expr}"));
            let caret = out.len();
            (out, caret)
        }
        "nn" => {
            let out = format!("if {expr} is not None:\n{inner}");
            let caret = out.len();
            (out, caret)
        }
        "none" => {
            let out = format!("if {expr} is None:\n{inner}");
            let caret = out.len();
            (out, caret)
        }
        "var" => {
            let out = format!("v = {expr}");
            (out, 1)
        }
        "for" => {
            let out = format!("for item in {expr}:\n{inner}");
            let caret = out.len();
            (out, caret)
        }
        "forr" => {
            let out = format!("for idx, item in enumerate({expr}):\n{inner}");
            let caret = out.len();
            (out, caret)
        }
        "log" => {
            let out = format!("print({expr})");
            let caret = out.len();
            (out, caret)
        }
        "len" => {
            let out = format!("len({expr})");
            let caret = out.len();
            (out, caret)
        }
        "try" => {
            let out = format!("try:\n{inner}{expr}\n{indent}except Exception as e:\n{inner}");
            let caret = out.len();
            (out, caret)
        }
        "ret" | "return" => {
            let out = format!("return {expr}");
            let caret = out.len();
            (out, caret)
        }
        "par" => {
            let out = format!("({expr})");
            let caret = out.len();
            (out, caret)
        }
        _ => (expr.to_string(), expr.len()),
    }
}

fn render_php_template(key: &str, expr: &str, indent: &str) -> (String, usize) {
    let inner = format!("{indent}    ");
    match key {
        "if" => {
            let prefix = format!("if ({expr}) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "not" => {
            let out = expr
                .strip_prefix('!')
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("!{expr}"));
            let caret = out.len();
            (out, caret)
        }
        "nn" => {
            let prefix = format!("if ({expr} !== null) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "null" => {
            let prefix = format!("if ({expr} === null) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "var" => {
            let out = format!("$v = {expr};");
            (out, 2)
        }
        "for" => {
            let prefix = format!("for ($i = 0; $i < count({expr}); $i++) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "forr" => {
            let prefix = format!("foreach ({expr} as $item) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "log" => {
            let out = format!("var_dump({expr});");
            let caret = out.len();
            (out, caret)
        }
        "try" => {
            let prefix =
                format!("try {{\n{inner}{expr};\n{indent}}} catch (\\Throwable $e) {{\n{inner}");
            let caret = prefix.len();
            (format!("{prefix}\n{indent}}}"), caret)
        }
        "ret" | "return" => {
            let out = format!("return {expr};");
            let caret = out.len();
            (out, caret)
        }
        "par" => {
            let out = format!("({expr})");
            let caret = out.len();
            (out, caret)
        }
        _ => (expr.to_string(), expr.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_chained_call_postfix_with_indentation() {
        let line = "\tsvc.IssueToken(\"alice\").rr";
        let (out, _caret, edit) = apply_postfix(line).unwrap();
        assert_eq!(edit.expression, "svc.IssueToken(\"alice\")");
        assert_eq!(
            out,
            "\tres, err := svc.IssueToken(\"alice\")\n\tif err != nil {\n\t\treturn err\n\t}"
        );
    }

    #[test]
    fn expands_nil_checks_loops_and_negation() {
        let (nn, _, _) = apply_postfix("    user.nn").unwrap();
        assert_eq!(nn, "    if user != nil {\n    \t\n    }");

        let (forr, _, _) = apply_postfix("\titems.forr").unwrap();
        assert_eq!(forr, "\tfor _, item := range items {\n\t\t\n\t}");

        let (not1, _, _) = apply_postfix("ready.not").unwrap();
        assert_eq!(not1, "!ready");

        let (not2, _, _) = apply_postfix("!ready.not").unwrap();
        assert_eq!(not2, "ready");
    }

    #[test]
    fn suggests_matching_prefixes_for_partial_trigger() {
        let cands = suggest_postfix("\titems.f", 8);
        let keys: Vec<&str> = cands.iter().map(|c| c.key).collect();
        assert_eq!(keys, vec!["for", "forr"]);
    }

    #[test]
    fn expands_rust_typescript_python_and_php_postfix_templates() {
        // Rust
        let (rs_dbg, _, _) =
            apply_postfix_for(PostfixLanguage::Rust, "    Foo::bar().dbg").unwrap();
        assert_eq!(rs_dbg, "    dbg!(Foo::bar())");
        let (rs_some, _, _) = apply_postfix_for(PostfixLanguage::Rust, "value.some").unwrap();
        assert_eq!(rs_some, "Some(value)");
        let (rs_ok, _, _) = apply_postfix_for(PostfixLanguage::Rust, "res.ok").unwrap();
        assert_eq!(rs_ok, "Ok(res)");
        let (rs_try, _, _) = apply_postfix_for(PostfixLanguage::Rust, "parse().try").unwrap();
        assert_eq!(rs_try, "parse()?");

        // TypeScript
        let (ts_log, _, _) =
            apply_postfix_for(PostfixLanguage::TypeScript, "  user.name.log").unwrap();
        assert_eq!(ts_log, "  console.log(user.name);");
        let (ts_forr, _, _) = apply_postfix_for(PostfixLanguage::TypeScript, "items.forr").unwrap();
        assert_eq!(ts_forr, "for (const item of items) {\n  \n}");

        // Python
        let (py_nn, _, _) = apply_postfix_for(PostfixLanguage::Python, "    result.nn").unwrap();
        assert_eq!(py_nn, "    if result is not None:\n        ");
        let (py_for, _, _) = apply_postfix_for(PostfixLanguage::Python, "rows.for").unwrap();
        assert_eq!(py_for, "for item in rows:\n    ");

        // PHP
        let (php_forr, _, _) =
            apply_postfix_for(PostfixLanguage::Php, "    $this->users.forr").unwrap();
        assert_eq!(
            php_forr,
            "    foreach ($this->users as $item) {\n        \n    }"
        );
        let (php_nn, _, _) = apply_postfix_for(PostfixLanguage::Php, "$user->profile.nn").unwrap();
        assert_eq!(php_nn, "if ($user->profile !== null) {\n    \n}");
    }
}
