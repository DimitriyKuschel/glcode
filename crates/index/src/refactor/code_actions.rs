//! Full JetBrains-grade polyglot code refactoring engine for GLCode.
//!
//! Supports Go, Rust, TypeScript, JavaScript, PHP, Python, and Java without requiring an
//! external language server (and blends seamlessly with live LSP edits when available):
//! - Rename Symbol (`Shift+F6`) — scope-aware & workspace-wide with conflict detection
//! - Change Signature (`Ctrl+F6`) — rename/add/remove/reorder parameters & return type across all call sites
//! - Extract Variable (`Ctrl+Alt+V`) — with optional "replace all occurrences in scope"
//! - Extract Constant (`Ctrl+Alt+C`) — module/class/package-level constant with occurrence replacement
//! - Extract Method / Function (`Ctrl+Alt+M`) — free-variable input/output flow analysis
//! - Extract Parameter (`Ctrl+Alt+P`) — promotes expression to function parameter & updates call sites
//! - Extract Field / Property (`Ctrl+Alt+F`) — promotes expression to struct/class field
//! - Extract Interface / Trait / Type (`Extract Interface`) — generates interface from type methods
//! - Inline Variable / Constant / Function (`Ctrl+Alt+N`) — replaces usages & removes declaration
//! - Safe Delete (`Alt+Delete`) — workspace usage verification + conflict reporting
//! - Move Symbol (`F6`) — moves top-level declaration to another file with import updates
//! - Copy File / Class (`F5`) — clones file/class with automatic symbol rename
//! - Invert Boolean — inverts boolean condition/operator or boolean variable/function + usages
//! - Introduce Parameter Object — wraps function parameters into a struct/interface/class/dataclass
//! - Encapsulate Fields — generates idiomatic getter/setter methods
//! - Pull Members Up / Push Members Down — moves members across inheritance/trait hierarchies
//! - Unwrap / Remove Statement (`Ctrl+Shift+Delete`) — unwraps `if`/`for`/`while`/`try`/block
//! - Optimize Imports (`Ctrl+Alt+O`) & Reformat Code (`Ctrl+Alt+L`)
//! - Quick Refactors / Intentions (`Alt+Enter`): Flip Binary Expression, Invert `if`,
//!   Convert `if/else` ↔ Ternary, Arrow ↔ Function, Split/Merge Declaration,
//!   Wrap/Unwrap Arguments, Generate Doc Comment.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::boolean_operand::{
    boolean_operand_span, existing_negation, is_code_at, python_not_fits, stands_alone,
};
use super::imports::{
    build_code_mask, format_code_edit, go_default_pkg_names, optimize_imports_edit,
};
use super::{ProjectSnapshot, ReferenceEdit, ReferenceKind};
use crate::symbols::Language;

/// Complete catalog of JetBrains-compatible refactoring & quick-transform actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RefactorActionId {
    RenameSymbol,
    ChangeSignature,
    ExtractVariable,
    ExtractConstant,
    ExtractMethod,
    ExtractParameter,
    ExtractField,
    ExtractInterface,
    InlineSymbol,
    SafeDelete,
    MoveSymbol,
    CopyFileOrClass,
    InvertBoolean,
    IntroduceParameterObject,
    EncapsulateFields,
    PullMembersUp,
    PushMembersDown,
    UnwrapStatement,
    OptimizeImports,
    ReformatCode,
    // Quick context refactors (also surfaced in Alt+Enter Intentions)
    FlipBinaryExpression,
    InvertIf,
    ConvertIfToTernary,
    ConvertArrowAndFunction,
    SplitOrMergeDeclaration,
    WrapUnwrapArguments,
    GenerateDocComment,
}

impl RefactorActionId {
    pub fn label(self) -> &'static str {
        match self {
            Self::RenameSymbol => "Rename…",
            Self::ChangeSignature => "Change Signature…",
            Self::ExtractVariable => "Extract Variable…",
            Self::ExtractConstant => "Extract Constant…",
            Self::ExtractMethod => "Extract Method / Function…",
            Self::ExtractParameter => "Extract Parameter…",
            Self::ExtractField => "Extract Field / Property…",
            Self::ExtractInterface => "Extract Interface / Trait…",
            Self::InlineSymbol => "Inline…",
            Self::SafeDelete => "Safe Delete…",
            Self::MoveSymbol => "Move Symbol…",
            Self::CopyFileOrClass => "Copy File / Class…",
            Self::InvertBoolean => "Invert Boolean",
            Self::IntroduceParameterObject => "Introduce Parameter Object…",
            Self::EncapsulateFields => "Encapsulate Fields…",
            Self::PullMembersUp => "Pull Members Up…",
            Self::PushMembersDown => "Push Members Down…",
            Self::UnwrapStatement => "Unwrap / Remove Statement",
            Self::OptimizeImports => "Optimize Imports",
            Self::ReformatCode => "Reformat Code",
            Self::FlipBinaryExpression => "Flip Binary Expression",
            Self::InvertIf => "Invert 'if' Condition",
            Self::ConvertIfToTernary => "Convert 'if/else' to Ternary",
            Self::ConvertArrowAndFunction => "Convert Arrow ↔ Function",
            Self::SplitOrMergeDeclaration => "Split / Merge Declaration & Assignment",
            Self::WrapUnwrapArguments => "Wrap / Unwrap Call Arguments",
            Self::GenerateDocComment => "Generate Documentation Comment",
        }
    }

    pub fn shortcut(self) -> &'static str {
        match self {
            Self::RenameSymbol => "Shift+F6",
            Self::ChangeSignature => "Ctrl+F6",
            Self::ExtractVariable => "Ctrl+Alt+V",
            Self::ExtractConstant => "Ctrl+Alt+C",
            Self::ExtractMethod => "Ctrl+Alt+M",
            Self::ExtractParameter => "Ctrl+Alt+P",
            Self::ExtractField => "Ctrl+Alt+F",
            Self::InlineSymbol => "Ctrl+Alt+N",
            Self::SafeDelete => "Alt+Delete",
            Self::MoveSymbol => "F6",
            Self::CopyFileOrClass => "F5",
            Self::UnwrapStatement => "Ctrl+Shift+Delete",
            Self::OptimizeImports => "Ctrl+Alt+O",
            Self::ReformatCode => "Ctrl+Alt+L",
            _ => "",
        }
    }

    pub fn is_quick_intention(self) -> bool {
        matches!(
            self,
            Self::FlipBinaryExpression
                | Self::InvertIf
                | Self::ConvertIfToTernary
                | Self::ConvertArrowAndFunction
                | Self::SplitOrMergeDeclaration
                | Self::WrapUnwrapArguments
                | Self::GenerateDocComment
                | Self::UnwrapStatement
                | Self::InvertBoolean
                | Self::OptimizeImports
        )
    }
}

/// An available refactoring at the current caret/selection (shown in `Refactor This…`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefactorItem {
    pub id: RefactorActionId,
    pub title: String,
    pub shortcut: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictSeverity {
    Warning,
    Error,
}

/// Detected collision or unsafe usage surfaced in the refactoring preview dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefactorConflict {
    pub severity: ConflictSeverity,
    pub rel_path: String,
    pub line: u32,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedFile {
    pub rel_path: String,
    pub content: String,
}

/// Unified multi-file refactoring plan ready for preview & atomic application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefactorPlan {
    pub title: String,
    pub edits: Vec<ReferenceEdit>,
    /// Edits that may be wrong: applied only if the user picks them in the preview.
    pub optional_edits: Vec<ReferenceEdit>,
    pub created_files: Vec<CreatedFile>,
    pub deleted_files: Vec<String>,
    pub conflicts: Vec<RefactorConflict>,
    pub notes: Vec<String>,
}

impl RefactorPlan {
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
            && self.optional_edits.is_empty()
            && self.created_files.is_empty()
            && self.deleted_files.is_empty()
            && self.conflicts.is_empty()
            && self.notes.is_empty()
    }

    pub fn files_affected(&self) -> usize {
        let mut set: HashSet<&str> = self.edits.iter().map(|e| e.rel_path.as_str()).collect();
        for f in &self.created_files {
            set.insert(f.rel_path.as_str());
        }
        for f in &self.deleted_files {
            set.insert(f.as_str());
        }
        set.len()
    }
}

/// One parameter in a parsed or edited function/method signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureParam {
    /// Original 0-based index in the old signature (`None` for newly added parameters).
    pub orig_index: Option<usize>,
    pub name: String,
    pub param_type: String,
    /// Value inserted at existing call sites when `orig_index` is `None`.
    pub default_value: String,
}

/// Parsed function/method signature for `Change Signature` (`Ctrl+F6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSignature {
    pub name: String,
    pub name_start: usize,
    pub name_end: usize,
    pub params_start: usize,
    pub params_end: usize,
    pub return_start: usize,
    pub return_end: usize,
    pub return_type: String,
    pub params: Vec<SignatureParam>,
    pub receiver_param: Option<String>,
    pub body_start: usize,
    pub body_end: usize,
    pub lang: Language,
}

/// User-edited target signature for `Change Signature`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSignatureSpec {
    pub new_name: String,
    pub params: Vec<SignatureParam>,
    pub new_return_type: String,
}

// ========================================================================================
// Lexical & Structural Analysis Helpers
// ========================================================================================

// Non-ASCII bytes count as identifier characters: Go, Rust, JS/TS, Python, Java and PHP all
// allow Unicode letters in identifiers (`naïve`, `имя`), and treating them as separators would
// make Rename operate on a fragment of the name (and slice inside a character).
pub(super) fn is_ident_byte(b: u8, lang: Language) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 || (lang == Language::Php && b == b'$')
}

fn is_ident_start(b: u8, lang: Language) -> bool {
    // `0xC0..` are lead bytes of multi-byte characters (never continuation bytes).
    b.is_ascii_alphabetic() || b == b'_' || b >= 0xC0 || (lang == Language::Php && b == b'$')
}

/// Extracts the identifier (and byte range) at `offset` in `src`.
pub fn identifier_at(src: &str, offset: usize, lang: Language) -> Option<(String, usize, usize)> {
    let (s, e) = word_at(src, offset, lang)?;
    let word = &src[s..e];
    (!is_keyword(word, lang)).then(|| (word.to_string(), s, e))
}

/// Byte range of the identifier or keyword at `offset` in `src`.
fn word_at(src: &str, offset: usize, lang: Language) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut pos = offset.min(bytes.len());
    if pos == bytes.len() || !is_ident_byte(bytes[pos], lang) {
        if pos > 0 && is_ident_byte(bytes[pos - 1], lang) {
            pos -= 1;
        } else {
            return None;
        }
    }
    let mut s = pos;
    while s > 0 && is_ident_byte(bytes[s - 1], lang) {
        if lang == Language::Php && bytes[s] == b'$' {
            break;
        }
        s -= 1;
    }
    let mut e = pos + 1;
    while e < bytes.len() && is_ident_byte(bytes[e], lang) {
        if lang == Language::Php && bytes[e] == b'$' {
            break;
        }
        e += 1;
    }
    let word = &src[s..e];
    (word != "$" && is_ident_start(word.as_bytes()[0], lang)).then_some((s, e))
}

/// Whether `word` cannot be a symbol's name in `lang`: a reserved word of that language, or
/// one of its built-in types and functions. Each language has its own list: `new` and
/// `default` are keywords in some languages and ordinary names (`fn new`, `def default`) in
/// others.
#[rustfmt::skip]
fn is_keyword(word: &str, lang: Language) -> bool {
    let words: &[&str] = match lang {
        Language::Go => &[
            "break", "case", "chan", "const", "continue", "default", "defer", "else",
            "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map",
            "package", "range", "return", "select", "struct", "switch", "type", "var",
            // Predeclared identifiers.
            "true", "false", "nil", "iota", "string", "int", "int64", "int32", "uint", "uint64",
            "float64", "bool", "byte", "rune", "error", "any", "new", "make", "len", "cap",
            "append", "delete", "copy", "close", "panic", "recover",
        ],
        Language::Rust => &[
            "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
            "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
            "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super",
            "trait", "true", "type", "unsafe", "use", "where", "while",
            "abstract", "final", "try", "yield",
            // Primitive types and the prelude.
            "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128",
            "usize", "f32", "f64", "bool", "char", "str", "String", "Vec", "Option", "Result",
            "Some", "None", "Ok", "Err", "Box", "Rc", "Arc",
        ],
        Language::TypeScript | Language::JavaScript => &[
            "break", "case", "catch", "class", "const", "continue", "default", "else", "enum",
            "export", "extends", "false", "finally", "for",
            "function", "if", "import", "in", "instanceof", "new", "null", "return", "super",
            "switch", "this", "throw", "true", "try", "typeof", "var", "void", "while", "with",
            "yield", "let", "static", "implements", "interface", "package", "private",
            "protected", "public", "await", "async", "of", "from", "as", "type", "namespace",
            "readonly", "abstract",
            // Built-in types and globals.
            "number", "string", "boolean", "unknown", "any", "never", "undefined", "Promise",
            "Array", "Record", "console",
        ],
        Language::Python => &[
            "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
            "continue", "def", "del", "elif", "else", "except", "finally", "for", "from",
            "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass",
            "raise", "return", "try", "while", "with", "yield", "self", "cls",
            // Built-in types and functions.
            "int", "str", "float", "bool", "list", "dict", "set", "tuple", "bytes", "print",
            "len", "range", "enumerate", "Exception",
        ],
        Language::Php => &[
            "abstract", "and", "array", "as", "break", "callable", "case", "catch", "class",
            "const", "continue", "default", "echo", "else", "enum", "extends", "final",
            "finally", "fn", "for", "foreach", "function", "if", "implements", "interface",
            "match", "namespace", "new", "or", "private", "protected", "public", "readonly",
            "return", "static", "switch", "throw", "trait", "try", "use", "var", "while",
            "yield", "true", "false", "null", "self", "this", "$this",
            // Built-in types.
            "int", "string", "float", "bool", "void", "mixed", "iterable", "object", "never",
        ],
        Language::Java => &[
            "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class",
            "const", "continue", "default", "do", "double", "else", "enum", "extends", "final",
            "finally", "float", "for", "goto", "if", "implements", "import", "instanceof", "int",
            "interface", "long", "native", "new", "package", "private", "protected", "public",
            "return", "short", "static", "strictfp", "super", "switch", "synchronized", "this",
            "throw", "throws", "transient", "try", "void", "volatile", "while", "true", "false",
            "null", "var", "record", "yield",
            // Common library types.
            "String", "Object", "List", "Map", "Set", "Optional", "System",
        ],
        _ => &["if", "else", "for", "while", "return", "true", "false", "null"],
    };
    // PHP keywords are case-insensitive, but only literals and word operators are matched in
    // any case: `NEW` or `DEFAULT` can still be a class constant or an enum case.
    words.contains(&word)
        || lang == Language::Php
            && ["true", "false", "null", "and", "or"]
                .iter()
                .any(|k| k.eq_ignore_ascii_case(word))
}

fn line_info_at(src: &str, offset: usize) -> (u32, usize, String) {
    let off = offset.min(src.len());
    let line = src[..off].matches('\n').count() as u32 + 1;
    let ls = src[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let le = src[off..].find('\n').map(|i| off + i).unwrap_or(src.len());
    (
        line,
        off - ls,
        src[ls..le].trim_end_matches('\r').to_string(),
    )
}

fn make_edit(
    rel_path: &str,
    src: &str,
    start: usize,
    end: usize,
    new_text: String,
    kind: ReferenceKind,
) -> ReferenceEdit {
    let (line, column, line_text) = line_info_at(src, start);
    ReferenceEdit {
        rel_path: rel_path.to_string(),
        start,
        end,
        old_text: src[start..end].to_string(),
        new_text,
        line,
        column,
        line_text,
        kind,
    }
}

fn sort_and_dedup_edits(mut edits: Vec<ReferenceEdit>) -> Vec<ReferenceEdit> {
    edits.sort_by(|a, b| {
        a.rel_path
            .cmp(&b.rel_path)
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| a.end.cmp(&b.end))
    });
    let mut out: Vec<ReferenceEdit> = Vec::with_capacity(edits.len());
    for e in edits {
        if e.old_text == e.new_text {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if last.rel_path == e.rel_path {
                // Merge a zero-width insertion at `pos` with a replacement starting at the same `pos`
                // so reverse-order edit application is always unambiguous.
                if last.start == last.end && e.start == last.start && e.end > e.start {
                    last.end = e.end;
                    last.old_text = e.old_text;
                    last.new_text.push_str(&e.new_text);
                    continue;
                }
                if e.start < last.end || (last.start == e.start && last.end == e.end) {
                    continue;
                }
            }
        }
        out.push(e);
    }
    out
}

/// Finds all whole-word real-code occurrences of `ident` in `src[range_start..range_end]`.
pub fn find_code_ident_occurrences(
    src: &str,
    ident: &str,
    lang: Language,
    range_start: usize,
    range_end: usize,
) -> Vec<(usize, usize)> {
    if ident.is_empty() {
        return Vec::new();
    }
    let mask = build_code_mask(src, lang);
    let bytes = src.as_bytes();
    let end_limit = range_end.min(bytes.len());
    let start_limit = range_start.min(end_limit);
    let mut out = Vec::new();
    let slice = &src[start_limit..end_limit];
    for (rel_idx, _) in slice.match_indices(ident) {
        let s = start_limit + rel_idx;
        let e = s + ident.len();
        if !mask[s..e].iter().all(|&m| m) {
            continue;
        }
        let before_ok = s == 0 || !is_ident_byte(bytes[s - 1], lang);
        let after_ok = e >= bytes.len() || !is_ident_byte(bytes[e], lang);
        if before_ok && after_ok {
            out.push((s, e));
        }
    }
    out
}

fn matching_brace(
    src: &str,
    mask: &[bool],
    open_pos: usize,
    open_ch: u8,
    close_ch: u8,
) -> Option<usize> {
    let bytes = src.as_bytes();
    if open_pos >= bytes.len() || bytes[open_pos] != open_ch {
        return None;
    }
    let mut depth = 0usize;
    for i in open_pos..bytes.len() {
        if !mask[i] {
            continue;
        }
        if bytes[i] == open_ch {
            depth += 1;
        } else if bytes[i] == close_ch {
            // Not the `>` of `->` and `=>` in `<F: Fn() -> u8>`.
            if close_ch == b'>' && matches!(bytes[i - 1], b'-' | b'=') {
                continue;
            }
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn line_indent(src: &str, line_start: usize) -> &str {
    let rest = &src[line_start..];
    let n = rest
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &rest[..n]
}

fn indent_unit(lang: Language) -> &'static str {
    match lang {
        Language::Go => "\t",
        Language::TypeScript | Language::JavaScript => "  ",
        _ => "    ",
    }
}

fn visual_indent_width(s: &str) -> usize {
    let mut w = 0usize;
    for b in s.bytes() {
        match b {
            b' ' => w += 1,
            b'\t' => w += 4,
            _ => break,
        }
    }
    w
}

/// Finds the enclosing function or method declaration around `offset`.
pub fn find_enclosing_function(
    src: &str,
    offset: usize,
    lang: Language,
) -> Option<ParsedSignature> {
    let mask = build_code_mask(src, lang);
    let mut best: Option<ParsedSignature> = None;
    for sig in scan_functions(src, &mask, lang) {
        if sig.name_start <= offset && offset <= sig.body_end {
            // Pick the innermost enclosing function.
            let tighter = best
                .as_ref()
                .is_none_or(|b| (sig.body_end - sig.name_start) < (b.body_end - b.name_start));
            if tighter {
                best = Some(sig);
            }
        }
    }
    best
}

/// Finds a function declaration either directly at `offset` (e.g. cursor on function name/header)
/// or enclosing `offset`.
pub fn parse_signature_at(src: &str, rel_path: &str, offset: usize) -> Option<ParsedSignature> {
    let lang = Language::from_path(rel_path);
    let mask = build_code_mask(src, lang);
    let funcs = scan_functions(src, &mask, lang);
    // First prefer a function whose header line contains `offset`.
    for f in &funcs {
        let ls = src[..f.name_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if offset >= ls && offset <= f.body_start + 1 {
            return Some(f.clone());
        }
    }
    // Or enclosing function.
    find_enclosing_function(src, offset, lang)
}

/// Scans all function / method declarations in `src` for Go, Rust, TS/JS, PHP, Python, Java.
fn scan_functions(src: &str, mask: &[bool], lang: Language) -> Vec<ParsedSignature> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    for line in src.split_inclusive('\n') {
        let line_start = pos;
        let line_end = pos + line.len();
        pos = line_end;
        let trimmed_lead = line.len() - line.trim_start().len();
        let code_start = line_start + trimmed_lead;
        if code_start >= mask.len() || !mask[code_start] {
            continue;
        }
        if let Some(sig) = try_parse_function_at_line(src, mask, line_start, line_end, lang) {
            out.push(sig);
        }
    }
    out
}

fn try_parse_function_at_line(
    src: &str,
    mask: &[bool],
    line_start: usize,
    line_end: usize,
    lang: Language,
) -> Option<ParsedSignature> {
    let raw_line = &src[line_start..line_end];
    let trimmed = raw_line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with('*')
        || trimmed.starts_with("/*")
    {
        return None;
    }

    let lead = raw_line.len() - raw_line.trim_start().len();
    let abs_trim = line_start + lead;

    let (name_start, name_end, receiver_param) = match lang {
        Language::Go => {
            let rest = trimmed.strip_prefix("func ")?;
            let after_func = abs_trim + 5;
            let mut cur = after_func + (rest.len() - rest.trim_start().len());
            let mut recv: Option<String> = None;
            if src.as_bytes().get(cur) == Some(&b'(') {
                let close = matching_brace(src, mask, cur, b'(', b')')?;
                recv = Some(src[cur + 1..close].trim().to_string());
                cur = close + 1;
                while cur < src.len() && src.as_bytes()[cur].is_ascii_whitespace() {
                    cur += 1;
                }
            }
            let ns = cur;
            let mut ne = ns;
            while ne < src.len()
                && (src.as_bytes()[ne].is_ascii_alphanumeric() || src.as_bytes()[ne] == b'_')
            {
                ne += 1;
            }
            if ne == ns {
                return None;
            }
            (ns, ne, recv)
        }
        Language::Rust => {
            let fn_rel = find_kw_in_line(trimmed, "fn ")?;
            let mut cur = abs_trim + fn_rel + 3;
            while cur < src.len() && src.as_bytes()[cur].is_ascii_whitespace() {
                cur += 1;
            }
            let ns = cur;
            let mut ne = ns;
            while ne < src.len()
                && (src.as_bytes()[ne].is_ascii_alphanumeric() || src.as_bytes()[ne] == b'_')
            {
                ne += 1;
            }
            if ne == ns {
                return None;
            }
            (ns, ne, None)
        }
        Language::Python => {
            let kw_len = if trimmed.starts_with("async def ") {
                10
            } else if trimmed.starts_with("def ") {
                4
            } else {
                return None;
            };
            let ns = abs_trim + kw_len;
            let mut ne = ns;
            while ne < src.len()
                && (src.as_bytes()[ne].is_ascii_alphanumeric() || src.as_bytes()[ne] == b'_')
            {
                ne += 1;
            }
            if ne == ns {
                return None;
            }
            (ns, ne, None)
        }
        Language::Php => {
            let fn_rel = find_kw_in_line(trimmed, "function ")?;
            let mut cur = abs_trim + fn_rel + 9;
            while cur < src.len()
                && (src.as_bytes()[cur].is_ascii_whitespace() || src.as_bytes()[cur] == b'&')
            {
                cur += 1;
            }
            let ns = cur;
            let mut ne = ns;
            while ne < src.len()
                && (src.as_bytes()[ne].is_ascii_alphanumeric() || src.as_bytes()[ne] == b'_')
            {
                ne += 1;
            }
            if ne == ns {
                return None;
            }
            (ns, ne, None)
        }
        Language::TypeScript | Language::JavaScript => {
            if let Some(fn_rel) = find_kw_in_line(trimmed, "function ") {
                let mut cur = abs_trim + fn_rel + 9;
                while cur < src.len()
                    && (src.as_bytes()[cur].is_ascii_whitespace() || src.as_bytes()[cur] == b'*')
                {
                    cur += 1;
                }
                let ns = cur;
                let mut ne = ns;
                while ne < src.len()
                    && (src.as_bytes()[ne].is_ascii_alphanumeric() || src.as_bytes()[ne] == b'_')
                {
                    ne += 1;
                }
                if ne == ns {
                    return None;
                }
                (ns, ne, None)
            } else if trimmed.contains('(')
                && (trimmed.ends_with('{') || trimmed.contains(") {") || trimmed.contains("): "))
                && !trimmed.starts_with("if")
                && !trimmed.starts_with("for")
                && !trimmed.starts_with("while")
                && !trimmed.starts_with("switch")
                && !trimmed.starts_with("catch")
                && !trimmed.starts_with("return")
                && !trimmed.contains("=>")
                && !trimmed.contains('=')
            {
                // Class method `async handleOrder(id: string): Promise<void> {`
                let paren_rel = trimmed.find('(')?;
                let before_paren = trimmed[..paren_rel].trim_end();
                let before_gen = before_paren
                    .split('<')
                    .next()
                    .unwrap_or(before_paren)
                    .trim_end();
                let name = before_gen.split_whitespace().last()?;
                if is_keyword(name, lang) {
                    return None;
                }
                let name_rel = before_gen.rfind(name)?;
                (abs_trim + name_rel, abs_trim + name_rel + name.len(), None)
            } else {
                return None;
            }
        }
        Language::Java => {
            if !trimmed.contains('(')
                || trimmed.starts_with("if")
                || trimmed.starts_with("for")
                || trimmed.starts_with("while")
                || trimmed.starts_with("switch")
                || trimmed.starts_with("catch")
                || trimmed.starts_with("return")
                || trimmed.starts_with("new ")
                || trimmed.contains('=')
                || !(trimmed.ends_with('{') || trimmed.ends_with(')'))
            {
                return None;
            }
            let paren_rel = trimmed.find('(')?;
            let before = trimmed[..paren_rel].trim_end();
            let words: Vec<&str> = before.split_whitespace().collect();
            if words.len() < 2 {
                return None;
            }
            let name = *words.last()?;
            if is_keyword(name, lang) {
                return None;
            }
            let name_rel = before.rfind(name)?;
            (abs_trim + name_rel, abs_trim + name_rel + name.len(), None)
        }
        _ => return None,
    };

    // Skip optional generic `<...>` or `[...]` after function name before `(`.
    let mut cur = name_end;
    while cur < src.len() && src.as_bytes()[cur].is_ascii_whitespace() {
        cur += 1;
    }
    if matches!(src.as_bytes().get(cur), Some(b'<') | Some(b'[')) {
        let open = src.as_bytes()[cur];
        let close = if open == b'<' { b'>' } else { b']' };
        cur = matching_brace(src, mask, cur, open, close)? + 1;
        while cur < src.len() && src.as_bytes()[cur].is_ascii_whitespace() {
            cur += 1;
        }
    }
    if src.as_bytes().get(cur) != Some(&b'(') {
        return None;
    }
    let open_paren = cur;
    let close_paren = matching_brace(src, mask, open_paren, b'(', b')')?;

    // Find body start & end.
    let (return_start, return_end, body_start, body_end) = if lang == Language::Python {
        // The `:` that ends the signature, not one in the return annotation's brackets
        // (`-> Annotated[int, {"min": 0}]:`).
        let mut depth = 0usize;
        let colon = (close_paren + 1..src.len()).find(|&i| {
            match src.as_bytes()[i] {
                _ if !is_code_at(mask, i) => {}
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b':' => return depth == 0,
                _ => {}
            }
            false
        })?;
        let ret_s = close_paren + 1;
        let ret_e = colon;
        let base_indent = visual_indent_width(raw_line);
        // The body is indented below the line that ends the signature, which may span lines.
        // A body on the `:` line (`): return x`) belongs to it too.
        let header_end = src[colon..].find('\n').map_or(src.len(), |i| colon + i + 1);
        let mut b_end = header_end;
        let mut scan_pos = header_end;
        for next_line in src[header_end..].split_inclusive('\n') {
            let nl_end = scan_pos + next_line.len();
            if next_line.trim().is_empty() {
                scan_pos = nl_end;
                continue;
            }
            if visual_indent_width(next_line) > base_indent {
                b_end = nl_end;
                scan_pos = nl_end;
            } else {
                break;
            }
        }
        (ret_s, ret_e, colon, b_end)
    } else {
        let open_brace = find_code_byte(src, mask, close_paren + 1, b'{')?;
        // Ensure there's no `;` before `{` (which would mean it's an interface/abstract decl).
        if src[close_paren + 1..open_brace].contains(';') {
            return None;
        }
        let close_brace = matching_brace(src, mask, open_brace, b'{', b'}')?;
        (close_paren + 1, open_brace, open_brace, close_brace + 1)
    };

    let raw_params = &src[open_paren + 1..close_paren];
    let params = parse_parameter_list(raw_params, lang);
    let return_type = extract_return_type(&src[return_start..return_end], lang);

    Some(ParsedSignature {
        name: src[name_start..name_end].to_string(),
        name_start,
        name_end,
        params_start: open_paren + 1,
        params_end: close_paren,
        return_start,
        return_end,
        return_type,
        params,
        receiver_param,
        body_start,
        body_end,
        lang,
    })
}

fn find_kw_in_line(line: &str, kw: &str) -> Option<usize> {
    line.match_indices(kw)
        .map(|(idx, _)| idx)
        .find(|&idx| idx == 0 || !line.as_bytes()[idx - 1].is_ascii_alphanumeric())
}

fn find_code_byte(src: &str, mask: &[bool], from: usize, needle: u8) -> Option<usize> {
    let bytes = src.as_bytes();
    (from..bytes.len()).find(|&i| mask[i] && bytes[i] == needle)
}

fn split_top_level_commas(raw: &str) -> Vec<(usize, usize)> {
    let bytes = raw.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut angle = 0i32;
    let mut in_str: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => in_str = Some(b),
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            b'{' => brace += 1,
            b'}' => brace -= 1,
            b'<' => angle += 1,
            b'>' if i > 0 && bytes[i - 1] != b'-' && bytes[i - 1] != b'=' => {
                angle = (angle - 1).max(0)
            }
            b',' if paren == 0 && bracket == 0 && brace == 0 && angle == 0 => {
                parts.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if (start < bytes.len() || !parts.is_empty()) && !raw[start..].trim().is_empty() {
        parts.push((start, bytes.len()));
    }
    parts
}

fn parse_parameter_list(raw: &str, lang: Language) -> Vec<SignatureParam> {
    let spans = split_top_level_commas(raw);
    let mut out = Vec::new();
    for (idx, (s, e)) in spans.into_iter().enumerate() {
        let seg = raw[s..e].trim();
        if seg.is_empty() {
            continue;
        }
        let (name, param_type, default_value) = match lang {
            Language::Rust => {
                if seg == "self" || seg == "&self" || seg == "&mut self" || seg == "mut self" {
                    (seg.to_string(), String::new(), String::new())
                } else if let Some((n, ty)) = seg.split_once(':') {
                    (n.trim().to_string(), ty.trim().to_string(), String::new())
                } else {
                    (seg.to_string(), String::new(), String::new())
                }
            }
            Language::TypeScript | Language::JavaScript | Language::Python => {
                let (before_def, def) = match seg.split_once('=') {
                    Some((a, b)) => (a.trim(), b.trim().to_string()),
                    None => (seg, String::new()),
                };
                if let Some((n, ty)) = before_def.split_once(':') {
                    (n.trim().to_string(), ty.trim().to_string(), def)
                } else {
                    (before_def.to_string(), String::new(), def)
                }
            }
            Language::Go => {
                let mut parts = seg.splitn(2, char::is_whitespace);
                let n = parts.next().unwrap_or("").trim().to_string();
                let ty = parts.next().unwrap_or("").trim().to_string();
                (n, ty, String::new())
            }
            Language::Php => {
                let (before_def, def) = match seg.split_once('=') {
                    Some((a, b)) => (a.trim(), b.trim().to_string()),
                    None => (seg, String::new()),
                };
                if let Some(dollar) = before_def.find('$') {
                    let ty = before_def[..dollar].trim().to_string();
                    let n = before_def[dollar..].trim().to_string();
                    (n, ty, def)
                } else {
                    (before_def.to_string(), String::new(), def)
                }
            }
            Language::Java => {
                let tokens: Vec<&str> = seg.split_whitespace().collect();
                if tokens.len() >= 2 {
                    let n = tokens.last().unwrap().to_string();
                    let ty = tokens[..tokens.len() - 1].join(" ");
                    (n, ty, String::new())
                } else {
                    (seg.to_string(), String::new(), String::new())
                }
            }
            _ => (seg.to_string(), String::new(), String::new()),
        };
        out.push(SignatureParam {
            orig_index: Some(idx),
            name,
            param_type,
            default_value,
        });
    }
    out
}

fn format_param(p: &SignatureParam, lang: Language) -> String {
    let ty = p.param_type.trim();
    let def = p.default_value.trim();
    match lang {
        Language::Go => {
            if ty.is_empty() {
                p.name.clone()
            } else {
                format!("{} {}", p.name, ty)
            }
        }
        Language::Rust => {
            if ty.is_empty() {
                p.name.clone()
            } else {
                format!("{}: {}", p.name, ty)
            }
        }
        Language::TypeScript | Language::JavaScript => {
            let mut s = p.name.clone();
            if !ty.is_empty() && lang == Language::TypeScript {
                s.push_str(&format!(": {ty}"));
            }
            if !def.is_empty() {
                s.push_str(&format!(" = {def}"));
            }
            s
        }
        Language::Python => {
            let mut s = p.name.clone();
            if !ty.is_empty() {
                s.push_str(&format!(": {ty}"));
            }
            if !def.is_empty() {
                s.push_str(&format!(" = {def}"));
            }
            s
        }
        Language::Php => {
            let name = if p.name.starts_with('$') {
                p.name.clone()
            } else {
                format!("${}", p.name)
            };
            let mut s = if ty.is_empty() {
                name
            } else {
                format!("{ty} {name}")
            };
            if !def.is_empty() {
                s.push_str(&format!(" = {def}"));
            }
            s
        }
        Language::Java => {
            if ty.is_empty() {
                format!("Object {}", p.name)
            } else {
                format!("{ty} {}", p.name)
            }
        }
        _ => p.name.clone(),
    }
}

fn extract_return_type(raw: &str, lang: Language) -> String {
    let t = raw.trim();
    match lang {
        Language::Rust | Language::Python => t.strip_prefix("->").unwrap_or(t).trim().to_string(),
        Language::TypeScript | Language::Php => t.strip_prefix(':').unwrap_or(t).trim().to_string(),
        Language::Go => t.to_string(),
        _ => t.to_string(),
    }
}

fn format_return_clause(ret: &str, lang: Language) -> String {
    let r = ret.trim();
    if r.is_empty() {
        return match lang {
            Language::Python => String::new(),
            _ => " ".to_string(),
        };
    }
    match lang {
        Language::Go => format!(" {r} "),
        Language::Rust => format!(" -> {r} "),
        Language::Python => format!(" -> {r}"),
        Language::TypeScript => format!(": {r} "),
        Language::Php => format!(": {r}\n"),
        _ => format!(" {r} "),
    }
}

/// Finds all call sites `func_name(arg0, arg1, ...)` in `src` (excluding declarations).
#[derive(Debug, Clone)]
struct CallSite {
    name_start: usize,
    name_end: usize,
    args_start: usize,
    args_end: usize,
    args: Vec<String>,
}

fn find_call_sites(
    src: &str,
    func_name: &str,
    lang: Language,
    decl_name_start: Option<usize>,
) -> Vec<CallSite> {
    let mask = build_code_mask(src, lang);
    let bytes = src.as_bytes();
    let mut sites = Vec::new();

    for (s, e) in find_code_ident_occurrences(src, func_name, lang, 0, src.len()) {
        if decl_name_start == Some(s) {
            continue;
        }
        // Skip function declarations themselves (`func Foo(`, `fn foo(`, `def foo(`, `function foo(`).
        let before = src[..s].trim_end();
        if before.ends_with("func")
            || before.ends_with("fn")
            || before.ends_with("def")
            || before.ends_with("function")
        {
            continue;
        }
        let mut cur = e;
        while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
            cur += 1;
        }
        // Optional generic call `foo::<T>(...)` or `foo<T>(...)`
        if bytes.get(cur) == Some(&b':')
            && bytes.get(cur + 1) == Some(&b':')
            && bytes.get(cur + 2) == Some(&b'<')
        {
            if let Some(gt) = matching_brace(src, &mask, cur + 2, b'<', b'>') {
                cur = gt + 1;
            }
        }
        if bytes.get(cur) != Some(&b'(') || !mask[cur] {
            continue;
        }
        let Some(close) = matching_brace(src, &mask, cur, b'(', b')') else {
            continue;
        };
        let raw_args = &src[cur + 1..close];
        let args = split_top_level_commas(raw_args)
            .into_iter()
            .map(|(a, b)| raw_args[a..b].trim().to_string())
            .collect();
        sites.push(CallSite {
            name_start: s,
            name_end: e,
            args_start: cur + 1,
            args_end: close,
            args,
        });
    }
    sites
}

// ========================================================================================
// Contextual Availability (`Refactor This…` & `Alt+Enter` Intentions)
// ========================================================================================

/// Returns all applicable refactoring actions for the current file, caret, and selection.
pub fn available_refactorings(
    content: &str,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
) -> Vec<RefactorItem> {
    let lang = Language::from_path(rel_path);
    let has_sel = sel_end > sel_start && !content[sel_start..sel_end].trim().is_empty();
    let ident = identifier_at(content, sel_start, lang);
    let func = parse_signature_at(content, rel_path, sel_start);
    let mut items = Vec::new();
    let mut push = |id: RefactorActionId, detail: String| {
        items.push(RefactorItem {
            id,
            title: id.label().to_string(),
            shortcut: id.shortcut().to_string(),
            detail,
        });
    };

    if let Some((ref name, _, _)) = ident {
        push(
            RefactorActionId::RenameSymbol,
            format!("Rename '{name}' across scope/workspace"),
        );
    }
    if let Some(ref f) = func {
        push(
            RefactorActionId::ChangeSignature,
            format!("Change signature of '{}'", f.name),
        );
    }
    if has_sel || ident.is_some() {
        push(
            RefactorActionId::ExtractVariable,
            "Introduce local variable".into(),
        );
        push(
            RefactorActionId::ExtractConstant,
            "Introduce constant".into(),
        );
    }
    if has_sel {
        push(
            RefactorActionId::ExtractMethod,
            "Extract selection into new function/method".into(),
        );
    }
    if func.is_some() && (has_sel || ident.is_some()) {
        push(
            RefactorActionId::ExtractParameter,
            "Promote expression to function parameter".into(),
        );
        push(
            RefactorActionId::ExtractField,
            "Promote expression to struct/class field".into(),
        );
    }
    if find_enclosing_type_block(content, sel_start, lang).is_some() {
        push(
            RefactorActionId::ExtractInterface,
            "Extract interface/trait from type methods".into(),
        );
    }
    if ident.is_some() {
        push(
            RefactorActionId::InlineSymbol,
            "Inline variable, constant, or function".into(),
        );
        push(
            RefactorActionId::SafeDelete,
            "Check usages and safely delete symbol".into(),
        );
        push(
            RefactorActionId::MoveSymbol,
            "Move top-level declaration to another file".into(),
        );
    }
    push(
        RefactorActionId::CopyFileOrClass,
        "Copy file/class with symbol rename".into(),
    );
    if plan_invert_boolean(content, rel_path, sel_start).is_some() {
        push(
            RefactorActionId::InvertBoolean,
            "Negate boolean condition / symbol".into(),
        );
    }
    if func.as_ref().is_some_and(|f| f.params.len() >= 2) {
        push(
            RefactorActionId::IntroduceParameterObject,
            "Wrap parameters into a struct/class".into(),
        );
    }
    if plan_encapsulate_field(content, rel_path, sel_start).is_some() {
        push(
            RefactorActionId::EncapsulateFields,
            "Generate getter & setter methods".into(),
        );
    }
    if func.is_some() {
        push(
            RefactorActionId::PullMembersUp,
            "Move member to parent class/interface".into(),
        );
        push(
            RefactorActionId::PushMembersDown,
            "Move member to subclass/implementation".into(),
        );
    }
    if plan_unwrap_statement(content, rel_path, sel_start).is_some() {
        push(
            RefactorActionId::UnwrapStatement,
            "Unwrap enclosing block statement".into(),
        );
    }
    if optimize_imports_edit(content, rel_path).is_some() {
        push(
            RefactorActionId::OptimizeImports,
            "Remove unused & sort imports".into(),
        );
    }
    push(RefactorActionId::ReformatCode, "Format current file".into());

    // Quick context actions / intentions
    for quick in [
        RefactorActionId::FlipBinaryExpression,
        RefactorActionId::InvertIf,
        RefactorActionId::ConvertIfToTernary,
        RefactorActionId::ConvertArrowAndFunction,
        RefactorActionId::SplitOrMergeDeclaration,
        RefactorActionId::WrapUnwrapArguments,
        RefactorActionId::GenerateDocComment,
    ] {
        if plan_quick_refactor(content, rel_path, sel_start, sel_end, quick).is_some() {
            push(quick, "Quick refactor".into());
        }
    }

    items
}

// ========================================================================================
// 1. Rename Symbol (`Shift+F6`) — Scope-Aware & Workspace-Wide
// ========================================================================================

pub fn plan_rename_symbol(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    offset: usize,
    new_name: &str,
) -> Result<RefactorPlan, String> {
    let lang = Language::from_path(rel_path);
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let (old_name, sym_start, _sym_end) =
        identifier_at(&content, offset, lang).ok_or("place caret on an identifier to rename")?;
    let (old_name, sym_start) = php_property_name(&content, old_name, sym_start, lang);

    let new_name = normalize_ident_for_lang(new_name.trim(), &old_name, lang)?;
    if new_name == old_name {
        return Err("new name is identical to the current name".into());
    }

    let mut plan = RefactorPlan {
        title: format!("Rename '{old_name}' to '{new_name}'"),
        ..Default::default()
    };

    // Determine whether this identifier is local to the enclosing function (param or local var).
    // `self.name` and the key in `T{name: x}` are members, even if there is a local `name`.
    let mask = build_code_mask(&content, lang);
    let local_scope = detect_local_scope(&content, &old_name, sym_start, lang).filter(|_| {
        !is_member_access(&content, sym_start, lang)
            && !is_literal_key(&content, &mask, sym_start, lang)
    });
    if let Some((scope_start, scope_end)) = local_scope {
        // Check for collision inside the same scope.
        let collisions =
            find_code_ident_occurrences(&content, &new_name, lang, scope_start, scope_end);
        for (cs, _) in collisions {
            let (line, _, _) = line_info_at(&content, cs);
            plan.conflicts.push(RefactorConflict {
                severity: ConflictSeverity::Warning,
                rel_path: rel_path.to_string(),
                line,
                message: format!("Identifier '{new_name}' is already used in this scope"),
            });
        }
        for (s, e) in find_code_ident_occurrences(&content, &old_name, lang, scope_start, scope_end)
        {
            // Skip field access `obj.old_name` unless PHP `$var`
            if is_member_access(&content, s, lang) {
                continue;
            }
            let edits = match (is_literal_key(&content, &mask, s, lang), lang) {
                (false, _) => &mut plan.edits,
                // A Go map can have variables for keys: `map[string]int{name: 1}`.
                (true, Language::Go) => &mut plan.optional_edits,
                (true, _) => continue,
            };
            edits.push(make_edit(
                rel_path,
                &content,
                s,
                e,
                new_name.clone(),
                ReferenceKind::Usage,
            ));
        }
        finish_rename_plan(&mut plan, rel_path, &content, &old_name, sym_start);
        return Ok(plan);
    }

    // Non-local symbol: scan all compatible-language files in workspace.
    //
    // Without type information only some references are certain: for a member of a type, those
    // inside that type (`self.name`); for a top-level symbol, the unqualified ones. Others
    // (`x.Name`, a method of another type) are offered in the preview, but not renamed by
    // default. References through another imported module (`http.Get`, `os.path`) are skipped.
    let declaration = member_declaration(&old_name, lang);
    let owner = TypeMembers::scan(&content, &old_name, lang, declaration.as_ref())
        .owner_of(sym_start)
        .map(str::to_string);
    let caret_qualifier = member_qualifier(&content, sym_start, lang);
    let is_member = |text: &str, mask: &[bool], at: usize| {
        (is_member_access(text, at, lang) && !is_import_line(text, at, lang))
            || is_literal_key(text, mask, at, lang)
    };
    let unknown_symbol = owner.is_none() && is_member(&content, &mask, sym_start);
    let (dir, file_name) = rel_path.rsplit_once('/').unwrap_or(("", rel_path));
    // Names under which other files may import the module of the symbol, or its type.
    let go_package = content
        .lines()
        .find_map(|l| l.strip_prefix("package ")?.split_whitespace().next());
    let own_module = [
        go_package,
        dir.rsplit('/').next(),
        file_name.split('.').next(),
        caret_qualifier,
        owner.as_deref(),
    ];
    // Module paths that may lead to a top-level symbol: its file and directories (an index file
    // re-exports them), or the module that the caret's file imports it from.
    let caret_imports = imports(&content, &mask, lang);
    let at_import = caret_imports
        .iter()
        .any(|i| i.statement.contains(&sym_start));
    let own_paths: Vec<&str> = dir
        .split('/')
        .chain(file_name.split('.').next())
        .chain(
            caret_imports
                .into_iter()
                .filter(|import| {
                    if at_import {
                        import.statement.contains(&sym_start)
                    } else {
                        import.binds(&old_name)
                    }
                })
                .filter_map(|import| import.module),
        )
        .collect();
    let target_files: Vec<&String> = snapshot
        .files
        .iter()
        .filter(|f| languages_compatible(Language::from_path(f), lang))
        .collect();

    for file in target_files {
        let Some(text) = (snapshot.read)(file) else {
            continue;
        };
        if !text.contains(&old_name) {
            continue;
        }
        let members = TypeMembers::scan(&text, &old_name, lang, declaration.as_ref());
        if members.occurrences.is_empty() {
            continue;
        }
        // Check if `new_name` already exists in the same file.
        if !find_code_ident_occurrences(&text, &new_name, lang, 0, text.len()).is_empty() {
            plan.conflicts.push(RefactorConflict {
                severity: ConflictSeverity::Warning,
                rel_path: file.clone(),
                line: 1,
                message: format!("'{new_name}' already exists in {file}"),
            });
        }
        let imported = imported_module_names(&text, Language::from_path(file));
        // A top-level name imported from another module is that module's symbol, and so is the
        // name in an import from there (`import { load as other } from 'lib'`).
        let file_imports = if owner.is_none() {
            imports(&text, &members.mask, Language::from_path(file))
        } else {
            Vec::new()
        };
        let is_foreign = |import: &Import| import.module.is_some_and(|m| !own_paths.contains(&m));
        let imported_elsewhere = file_imports
            .iter()
            .any(|i| i.binds(&old_name) && is_foreign(i))
            && !file_imports
                .iter()
                .any(|i| i.binds(&old_name) && !is_foreign(i));
        // A Go type has methods in any file of its package.
        let same_module = file == rel_path
            || lang == Language::Go && file.rsplit_once('/').map_or("", |(d, _)| d) == dir;
        // Functions with a parameter or a local variable of that name: inside them the name is
        // that variable, also before its declaration (Python, JS `var`) and in nested functions.
        let shadowing = if owner.is_none() && !unknown_symbol {
            functions_shadowing(&members, Language::from_path(file))
        } else {
            Vec::new()
        };
        for &(s, e) in &members.occurrences {
            let at_caret = file == rel_path && s == sym_start;
            let qualifier = member_qualifier(&text, s, lang);
            let is_member = is_member(&text, &members.mask, s);
            // An unqualified name in another Go package is another symbol.
            let is_top_level = owner.is_none() && !unknown_symbol;
            if lang == Language::Go && is_top_level && !same_module && !is_member {
                continue;
            }
            let found_owner = members.owner_of(s);
            let certain = at_caret
                || !unknown_symbol
                    && match &owner {
                        Some(ty) => {
                            same_module && [qualifier, found_owner].contains(&Some(ty.as_str()))
                        }
                        None => {
                            let in_import = |foreign: bool| {
                                file_imports
                                    .iter()
                                    .any(|i| is_foreign(i) == foreign && i.statement.contains(&s))
                            };
                            // An import from the symbol's module names it, also next to an
                            // import of the same name from elsewhere (`{ load as a } from './a'`).
                            found_owner.is_none()
                                && !is_member
                                && (!imported_elsewhere || in_import(false))
                                && !in_import(true)
                                && !shadowing.iter().any(|f| f.contains(&s))
                        }
                    };
            if !certain
                && qualifier.is_some_and(|q| imported.contains(q) && !own_module.contains(&Some(q)))
            {
                continue;
            }
            let edits = if certain {
                &mut plan.edits
            } else {
                &mut plan.optional_edits
            };
            edits.push(make_edit(
                file,
                &text,
                s,
                e,
                new_name.clone(),
                if at_caret {
                    ReferenceKind::Declaration
                } else {
                    ReferenceKind::Usage
                },
            ));
        }
    }
    finish_rename_plan(&mut plan, rel_path, &content, &old_name, sym_start);
    Ok(plan)
}

/// A PHP property is declared as `$count` but used as `$this->count`: with the caret on its
/// declaration or on `self::$count`, it is renamed by its bare name, which finds all uses.
fn php_property_name(content: &str, name: String, at: usize, lang: Language) -> (String, usize) {
    let Some(bare) = name.strip_prefix('$').filter(|_| lang == Language::Php) else {
        return (name, at);
    };
    let declaration = member_declaration(bare, lang);
    let members = TypeMembers::scan(content, bare, lang, declaration.as_ref());
    if members.occurrences.iter().any(|&(s, _)| s == at + 1) {
        (bare.to_string(), at + 1)
    } else {
        (name, at)
    }
}

/// An import statement: the last part of its module path (`./lib/loader.js` and `app.loader`
/// give `loader`, `./loader/index` and the alias `#loader` give `loader`; `None` for `'.'`), and
/// the names it binds in the file (`import { a as b }` binds `b`).
struct Import<'a> {
    module: Option<&'a str>,
    statement: Range<usize>,
    names: Vec<String>,
}

impl Import<'_> {
    fn binds(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }
}

/// The imports of names in `text`, for TypeScript/JavaScript and Python, where a module path
/// names the module's file. Other languages re-export or use namespaces that do not.
fn imports<'a>(text: &'a str, mask: &[bool], lang: Language) -> Vec<Import<'a>> {
    static JS: OnceLock<regex::Regex> = OnceLock::new();
    static PY: OnceLock<regex::Regex> = OnceLock::new();
    let (re, names_group, module_group) = match lang {
        Language::TypeScript | Language::JavaScript => (
            JS.get_or_init(|| {
                regex::Regex::new(
                    r#"\b(?:import|export)\s+(?:type\s+)?((?:[\w$]+\s*,?\s*)?(?:\{[^{}]*\}|\*\s*as\s+[\w$]+)?)\s*from\s*['"]([^'"]+)['"]"#,
                )
                .expect("valid regex")
            }),
            1,
            2,
        ),
        Language::Python => (
            PY.get_or_init(|| {
                regex::Regex::new(
                    r"(?m)^[ \t]*from[ \t]+([.\w]+)[ \t]+import[ \t]+(\([^)]*\)|[^\n#]*)",
                )
                .expect("valid regex")
            }),
            2,
            1,
        ),
        _ => return Vec::new(),
    };
    re.captures_iter(text)
        .filter(|caps| is_code_at(mask, caps.get(0).map_or(0, |m| m.start())))
        .map(|caps| {
            let module = caps.get(module_group).map_or("", |m| m.as_str());
            let module = if lang == Language::Python {
                module.rsplit('.').next()
            } else {
                let mut parts = module
                    .rsplit('/')
                    .map(|part| part.split('.').next().unwrap_or(part));
                match parts.next() {
                    Some("index") => parts.next(),
                    last => last,
                }
                .map(|part| part.trim_start_matches(['@', '~', '#']))
            };
            // The names clause without comments; each item binds its last word: `load`,
            // `x as load`, `* as load`, `type load`. A re-export (`export { load } from`) binds
            // nothing in the file.
            let reexport = caps
                .get(0)
                .is_some_and(|m| m.as_str().starts_with("export"));
            let clause: String =
                caps.get(names_group)
                    .filter(|_| !reexport)
                    .map_or(String::new(), |m| {
                        m.as_str()
                            .char_indices()
                            .map(|(i, c)| {
                                if is_code_at(mask, m.start() + i) {
                                    c
                                } else {
                                    ' '
                                }
                            })
                            .collect()
                    });
            Import {
                module: module.filter(|m| !m.is_empty()),
                statement: caps.get(0).map_or(0..0, |m| m.range()),
                names: clause
                    .split(',')
                    .filter_map(|item| {
                        let item =
                            item.trim_matches(|c: char| c.is_whitespace() || "(){}".contains(c));
                        item.split_whitespace().last().map(str::to_string)
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Sorts the edits and warns about the optional ones.
fn finish_rename_plan(
    plan: &mut RefactorPlan,
    rel_path: &str,
    content: &str,
    old_name: &str,
    sym_start: usize,
) {
    if !plan.optional_edits.is_empty() {
        plan.conflicts.push(RefactorConflict {
            severity: ConflictSeverity::Warning,
            rel_path: rel_path.to_string(),
            line: line_info_at(content, sym_start).0,
            message: format!(
                "{} more reference(s) to '{old_name}' were matched by name only and may be other \
                 symbols of that name; check those to rename (a language server gives exact \
                 results)",
                plan.optional_edits.len()
            ),
        });
    }

    plan.edits = sort_and_dedup_edits(std::mem::take(&mut plan.edits));
    plan.optional_edits = sort_and_dedup_edits(std::mem::take(&mut plan.optional_edits));
}

/// The uses of one identifier in a file, with the functions and types around them that tell which
/// type a method or field belongs to.
struct TypeMembers<'a> {
    src: &'a str,
    ident: &'a str,
    lang: Language,
    mask: Vec<bool>,
    /// See [`member_declaration`].
    declaration: Option<&'a regex::Regex>,
    occurrences: Vec<(usize, usize)>,
    functions: Vec<ParsedSignature>,
    types: Vec<TypeBlock>,
    /// Types in which `ident` is declared.
    declared_in: HashSet<String>,
}

impl<'a> TypeMembers<'a> {
    fn scan(
        src: &'a str,
        ident: &'a str,
        lang: Language,
        declaration: Option<&'a regex::Regex>,
    ) -> Self {
        let mask = build_code_mask(src, lang);
        let mut members = Self {
            src,
            ident,
            lang,
            declaration,
            occurrences: find_code_ident_occurrences(src, ident, lang, 0, src.len()),
            functions: scan_functions(src, &mask, lang),
            types: scan_type_blocks(src, &mask, lang),
            mask,
            declared_in: HashSet::new(),
        };
        if lang == Language::Php && !ident.starts_with('$') {
            // A property is declared as `$count` and used statically as `self::$count`; the name
            // after the `$` is the member. A `$count` anywhere else is a variable.
            let properties: Vec<_> =
                find_code_ident_occurrences(src, &format!("${ident}"), lang, 0, src.len())
                    .into_iter()
                    .map(|(s, e)| (s + 1, e))
                    .filter(|&(at, _)| is_member_access(src, at, lang) || members.declares(at))
                    .collect();
            members.occurrences.extend(properties);
            members.occurrences.sort_unstable();
        }
        members.declared_in = members
            .occurrences
            .iter()
            .filter(|&&(at, _)| members.declares(at))
            .filter_map(|&(at, _)| members.type_at(at).map(str::to_string))
            .collect();
        members
    }

    /// Type of which the identifier at `at` is a member: it declares the member there, or the
    /// member is accessed through `self`. `None` if it is no member or the type is unknown.
    fn owner_of(&self, at: usize) -> Option<&str> {
        if is_member_access(self.src, at, self.lang) {
            let qualifier = member_qualifier(self.src, at, self.lang)?;
            let is_self = match (self.lang, self.function_at(at)) {
                (Language::Go, f) => f.and_then(go_receiver).is_some_and(|r| r.0 == qualifier),
                _ => matches!(
                    qualifier,
                    "self" | "this" | "$this" | "Self" | "static" | "cls"
                ),
            };
            return if is_self { self.type_at(at) } else { None };
        }
        if self.declares(at) {
            return self.type_at(at);
        }
        // Java members are used without `this` too, unless a parameter hides them.
        let is_param = || {
            let params = self.function_at(at).map_or(&[][..], |f| &f.params);
            params.iter().any(|p| p.name == self.ident)
        };
        self.type_at(at).filter(|&ty| {
            self.lang == Language::Java && self.declared_in.contains(ty) && !is_param()
        })
    }

    /// Whether a method or field is declared at `at`.
    fn declares(&self, at: usize) -> bool {
        if let Some(f) = self.function_at(at) {
            return f.name_start == at;
        }
        let Some(block) = self.type_block_at(at) else {
            return false;
        };
        let line_start = self.src[..at].rfind('\n').map_or(0, |i| i + 1);
        let line = self.src[line_start..].lines().next().unwrap_or("");
        self.declaration
            .and_then(|re| re.captures(line)?.get(1))
            .is_some_and(|name| line_start + name.start() == at)
            && self.src[line_start..at].split_whitespace().last() != Some("new")
            && self.is_top_level_in(block, at)
    }

    /// Whether `at` is directly in the body of `block`, and not in the parentheses or body of a
    /// member that `scan_functions` does not know (`run = () => { ... }`, `static { ... }`).
    fn is_top_level_in(&self, block: &TypeBlock, at: usize) -> bool {
        let mut depth = 0i32;
        for i in block.body_start + 1..at {
            match self.src.as_bytes()[i] {
                b'(' | b'[' | b'{' if self.mask[i] => depth += 1,
                b')' | b']' | b'}' if self.mask[i] => depth -= 1,
                _ => {}
            }
        }
        depth == 0
    }

    fn type_at(&self, at: usize) -> Option<&str> {
        self.function_at(at)
            .and_then(go_receiver)
            .map(|(_, ty)| ty)
            .or_else(|| self.type_block_at(at).map(|t| t.name.as_str()))
    }

    /// Innermost function around `at`, unless `at` is in a type declared in that function.
    fn function_at(&self, at: usize) -> Option<&ParsedSignature> {
        let type_start = self.type_block_at(at).map_or(0, |t| t.body_start);
        self.functions
            .iter()
            .filter(|f| f.name_start <= at && at <= f.body_end)
            .min_by_key(|f| f.body_end - f.name_start)
            .filter(|f| f.name_start >= type_start)
    }

    fn type_block_at(&self, at: usize) -> Option<&TypeBlock> {
        self.types
            .iter()
            .filter(|t| t.body_start < at && at < t.body_end)
            .min_by_key(|t| t.body_end - t.body_start)
    }
}

/// Name and type of a Go receiver: `s *Store[T]` gives `("s", "Store")`.
fn go_receiver(f: &ParsedSignature) -> Option<(&str, &str)> {
    let recv = f.receiver_param.as_deref()?.trim();
    let (name, ty) = recv.split_once(char::is_whitespace).unwrap_or(("", recv));
    let ty = ty.trim_start().trim_start_matches('*');
    Some((name, ty.split('[').next().unwrap_or(ty).trim()))
}

/// Matches a line of a type body that declares the field or bodyless method `ident` (group 1), and
/// does not merely use a type of that name.
fn member_declaration(ident: &str, lang: Language) -> Option<regex::Regex> {
    let id = regex::escape(ident);
    let pattern = match lang {
        Language::Go => format!(r"^\s*(?:\w+\s*,\s*)*({id})(?:\(|(?:\s*,\s*\w+)*\s+[\w*\[(])"),
        Language::Rust => {
            format!(
                r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe|fn)\s+)*({id})\s*(?:[(<]|:[^:])"
            )
        }
        Language::TypeScript | Language::JavaScript => {
            format!(r"^\s*(?:[a-z]+\s+)*({id})\s*[?!]?\s*(?:[:=;(<]|$)")
        }
        Language::Java => format!(r"^[^=(]*[\w>\]]\s+({id})\s*[=;,(]"),
        Language::Python => format!(r"^\s*({id})\s*(?::|=[^=])"),
        // A method, or a property declared as `private ?int $count = 0;`. `declares` checks that
        // it is in a class body and not in a function (a `static $n` variable, a parameter).
        Language::Php => {
            let dollar = if ident.starts_with('$') { "" } else { r"\$" };
            format!(
                r"(?:\bfunction\s+&?|\b(?:(?:public|protected|private|var|static|readonly|final|abstract)\s+)+(?:[?\w\\|&()]+\s+)?{dollar})({id})\s*(?:[(=;,{{]|$)"
            )
        }
        _ => return None,
    };
    regex::Regex::new(&pattern).ok()
}

/// Position of the innermost bracket that is still open before `end`.
fn innermost_open_bracket(src: &str, mask: &[bool], end: usize) -> Option<usize> {
    let mut depth = 0usize;
    (0..end).rev().find(|&i| {
        match src.as_bytes()[i] {
            b')' | b']' | b'}' if mask[i] => depth += 1,
            b'(' | b'[' | b'{' if mask[i] && depth == 0 => return true,
            b'(' | b'[' | b'{' if mask[i] => depth -= 1,
            _ => {}
        }
        false
    })
}

/// Whether the identifier at `at` is a key in a literal, which names a field: `T{name: x}`.
fn is_literal_key(src: &str, mask: &[bool], at: usize, lang: Language) -> bool {
    if !matches!(
        lang,
        Language::Go | Language::Rust | Language::TypeScript | Language::JavaScript
    ) {
        return false;
    }
    let bytes = src.as_bytes();
    let end = (at..src.len()).find(|&i| !is_ident_byte(bytes[i], lang));
    let after = src[end.unwrap_or(src.len())..].trim_start_matches([' ', '\t']);
    if !after.starts_with(':') || after.starts_with(":=") || after.starts_with("::") {
        return false;
    }
    let previous = (0..at)
        .rev()
        .find(|&i| mask[i] && !bytes[i].is_ascii_whitespace())
        .filter(|&i| matches!(bytes[i], b'{' | b','));
    let Some(open) = previous.and_then(|i| innermost_open_bracket(src, mask, i + 1)) else {
        return false;
    };
    let line_start = src[..at].rfind('\n').map_or(0, |i| i + 1);
    // Not the parameters of a closure: `|a, b: u8|`.
    let bars = (line_start.max(open)..at)
        .filter(|&i| mask[i] && bytes[i] == b'|')
        .count();
    bytes[open] == b'{'
        && !(lang == Language::Rust && bars % 2 == 1)
        // `case A, B:`
        && !src[line_start..at].trim_start().starts_with("case ")
}

/// Whether `at` is in an import that names the symbol itself at the end of a path
/// (`use crate::m::name;`, `import com.x.Name;`): later uses in the file are unqualified.
fn is_import_line(src: &str, at: usize, lang: Language) -> bool {
    let (_, _, line) = line_info_at(src, at);
    let line = line.trim_start();
    match lang {
        Language::Rust => strip_rust_visibility(line).starts_with("use "),
        Language::Java => line.starts_with("import "),
        _ => false,
    }
}

/// Identifier before `.` / `->` / `::` that qualifies the identifier starting at `ident_start`.
fn member_qualifier(src: &str, ident_start: usize, lang: Language) -> Option<&str> {
    let before = code_before_member(src, ident_start, lang)?;
    let before = before
        .strip_suffix('.')
        .or_else(|| before.strip_suffix("->"))
        .or_else(|| before.strip_suffix("::"))?
        .trim_end();
    let bytes = before.as_bytes();
    let mut start = bytes.len();
    while start > 0 && is_ident_byte(bytes[start - 1], lang) {
        start -= 1;
    }
    (start < bytes.len()).then(|| &before[start..])
}

/// Names under which other modules/packages are imported in `text` (Go packages, Python
/// modules, JS/TS namespace and default imports, Rust `use` leaves).
fn imported_module_names(text: &str, lang: Language) -> HashSet<String> {
    let mut out = HashSet::new();
    match lang {
        Language::Go => {
            for line in text.lines() {
                let l = line.trim().trim_start_matches("import").trim();
                if let Some(q) = l.find('"') {
                    let alias = l[..q].trim();
                    let path = l[q + 1..].split('"').next().unwrap_or("");
                    if !alias.is_empty() && alias != "_" && alias != "." {
                        out.insert(alias.to_string());
                    } else if let Some(names) = go_default_pkg_names(path) {
                        out.extend(names.into_iter().map(str::to_string));
                    } else if let Some(last) = path.rsplit('/').next() {
                        let name = last.split(['.', '-']).next().unwrap_or(last);
                        out.insert(name.to_string());
                    }
                }
            }
        }
        Language::Python => {
            for line in text.lines() {
                let l = line.trim();
                if let Some(rest) = l.strip_prefix("import ") {
                    for part in rest.split(',') {
                        let part = part.trim();
                        let name = part
                            .rsplit_once(" as ")
                            .map(|(_, a)| a)
                            .unwrap_or_else(|| part.split('.').next().unwrap_or(part));
                        out.insert(name.trim().to_string());
                    }
                } else if l.starts_with("from ") {
                    if let Some((_, names)) = l.split_once(" import ") {
                        for part in names.trim_matches(['(', ')']).split(',') {
                            let part = part.trim();
                            let name = part.rsplit_once(" as ").map(|(_, a)| a).unwrap_or(part);
                            out.insert(name.trim().to_string());
                        }
                    }
                }
            }
        }
        Language::TypeScript | Language::JavaScript => {
            for line in text.lines() {
                let l = line.trim();
                if let Some(rest) = l.strip_prefix("import ") {
                    if let Some(ns) = rest.strip_prefix("* as ") {
                        out.insert(ns.split_whitespace().next().unwrap_or("").to_string());
                    } else if let Some(default) = rest.split([',', ' ']).next() {
                        if !default.starts_with('{') && !default.starts_with('"') {
                            out.insert(default.to_string());
                        }
                    }
                }
            }
        }
        Language::Rust => {
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("use ") {
                    let leaf = rest.trim_end_matches(';').rsplit("::").next().unwrap_or("");
                    if leaf.chars().next().is_some_and(char::is_lowercase) {
                        out.insert(leaf.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    out.retain(|n| !n.is_empty());
    out
}

fn normalize_ident_for_lang(
    new_name: &str,
    old_name: &str,
    lang: Language,
) -> Result<String, String> {
    if new_name.is_empty() {
        return Err("identifier name cannot be empty".into());
    }
    // In PHP the `$` follows the old name: `$total` would name a variable, not a property.
    let normalized = match (lang, old_name.starts_with('$')) {
        (Language::Php, true) if !new_name.starts_with('$') => format!("${new_name}"),
        (Language::Php, false) => new_name.strip_prefix('$').unwrap_or(new_name).to_string(),
        _ => new_name.to_string(),
    };
    let check = match (lang, old_name.starts_with('$')) {
        (Language::Php, false) => &normalized,
        _ => normalized.strip_prefix('$').unwrap_or(&normalized),
    };
    if check.is_empty()
        || !check
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
        || !check.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return Err(format!("'{normalized}' is not a valid identifier"));
    }
    Ok(normalized)
}

fn languages_compatible(a: Language, b: Language) -> bool {
    if a == b {
        return true;
    }
    matches!(
        (a, b),
        (Language::TypeScript, Language::JavaScript)
            | (Language::JavaScript, Language::TypeScript)
            | (Language::TypeScript, Language::Html)
            | (Language::JavaScript, Language::Html)
    )
}

/// The code before the identifier at `ident_start`, which ends with `.`, `->` or `::` if it is a
/// member. A PHP static property is `self::$count`: the code before `$count`, or before `count`
/// as its bare name, is `self::`. `None` for a PHP variable.
fn code_before_member(src: &str, ident_start: usize, lang: Language) -> Option<&str> {
    let before = src[..ident_start].trim_end();
    if lang != Language::Php {
        return Some(before);
    }
    if src.as_bytes().get(ident_start) == Some(&b'$') {
        return before.ends_with("::").then_some(before);
    }
    Some(
        before
            .strip_suffix('$')
            .map(str::trim_end)
            .filter(|b| b.ends_with("::"))
            .unwrap_or(before),
    )
}

fn is_member_access(src: &str, ident_start: usize, lang: Language) -> bool {
    let Some(before) = code_before_member(src, ident_start, lang) else {
        return false;
    };
    // `..` and `...` are a range and a spread: `0..len`, `f(...args)`.
    before.ends_with('.') && !before.ends_with("..")
        || before.ends_with("->")
        || before.ends_with("::")
}

fn detect_local_scope(
    src: &str,
    ident: &str,
    offset: usize,
    lang: Language,
) -> Option<(usize, usize)> {
    let func = find_enclosing_function(src, offset, lang)?;
    // If caret is on the function's own name, it's NOT local!
    if offset >= func.name_start && offset <= func.name_end {
        return None;
    }
    // Is it a parameter of this function?
    let is_param = func.params.iter().any(|p| {
        let clean = p.name.trim_start_matches("mut ").trim();
        clean == ident
    });
    if is_param {
        return Some((func.params_start, func.body_end));
    }
    // Check receiver name in Go `func (s *Server) ...`
    if let Some(ref recv) = func.receiver_param {
        if recv.split_whitespace().next() == Some(ident) {
            return Some((
                func.name_start.saturating_sub(recv.len() + 4),
                func.body_end,
            ));
        }
    }
    // Check local declaration inside function body (whole-identifier matches only: a
    // substring test would treat `let MAX_LEN` as a declaration of `MAX`).
    let body = &src[func.body_start..func.body_end];
    let declared_locally = declares_local(body, ident, lang);
    if declared_locally {
        Some((func.body_start, func.body_end))
    } else {
        None
    }
}

/// The outermost functions of `members.src` with an occurrence of `members.ident` that declare
/// it as a parameter, a Go receiver or a local variable, themselves or in a nested function, as
/// byte ranges from the end of their name (from the start of its line for a Go receiver of that
/// name) to the end of their body. All of a function is one unit: a local is never renamed apart
/// from its uses.
fn functions_shadowing(members: &TypeMembers<'_>, lang: Language) -> Vec<Range<usize>> {
    let (src, ident, functions) = (members.src, members.ident, &members.functions);
    let line_start = |at: usize| src[..at].rfind('\n').map_or(0, |i| i + 1);
    let receiver = |f: &ParsedSignature| go_receiver(f).is_some_and(|(name, _)| name == ident);
    let unit = |f: &ParsedSignature| {
        let start = if receiver(f) {
            line_start(f.name_start)
        } else {
            f.name_end
        };
        start..f.body_end
    };
    let inside = |outer: &ParsedSignature, f: &ParsedSignature| {
        outer.name_start <= f.name_start && f.body_end <= outer.body_end
    };
    let parameter = |f: &ParsedSignature| {
        // An unnamed Go parameter list (`func(Store, int)`) holds types.
        let unnamed =
            lang == Language::Go && f.params.last().is_some_and(|p| p.param_type.is_empty());
        !unnamed
            && f.params.iter().any(|p| {
                // `ref mut x`, `...x` and `*args` declare `x` and `args`; `x?` is optional.
                let name = p
                    .name
                    .trim()
                    .trim_start_matches("ref ")
                    .trim_start_matches("mut ");
                name.trim_start_matches(['.', '*', '&'])
                    .trim_end_matches('?')
                    == ident
            })
    };
    functions
        .iter()
        .filter(|f| {
            !functions
                .iter()
                .any(|o| !std::ptr::eq(o, *f) && inside(o, f))
        })
        .filter(|f| {
            let range = unit(f);
            members.occurrences.iter().any(|(s, _)| range.contains(s))
        })
        // The outer body holds the nested functions' bodies.
        .filter(|outer| {
            functions
                .iter()
                .filter(|f| inside(outer, f))
                .any(|f| parameter(f) || receiver(f))
                || declares_local(&src[outer.body_start..outer.body_end], ident, lang)
        })
        .map(unit)
        .collect()
}

/// `true` when `body` declares `ident` as a local variable/binding.
fn declares_local(body: &str, ident: &str, lang: Language) -> bool {
    if lang == Language::Php {
        return ident.starts_with('$') && ident != "$this";
    }
    let id = regex::escape(ident);
    let patterns: Vec<String> = match lang {
        Language::Go => vec![
            // `x :=`, `a, x :=`, `x, err :=`, `for _, x := range`
            format!(r"(?:^|[^\w.])(?:[A-Za-z_]\w*\s*,\s*)*{id}(?:\s*,\s*[A-Za-z_]\w*)*\s*:="),
            format!(r"\bvar\s+{id}\b"),
        ],
        Language::Rust => vec![
            format!(r"\blet\s+(?:mut\s+)?{id}\b"),
            format!(r"\bfor\s+(?:mut\s+)?{id}\s+in\b"),
            format!(r"\|\s*(?:mut\s+)?{id}\s*[|,:]"),
        ],
        Language::TypeScript | Language::JavaScript => vec![
            format!(r"\b(?:const|let|var)\s+{id}\b"),
            format!(r"\b(?:const|let|var)\s*[{{\[][^=]*\b{id}\b[^=]*[}}\]]\s*="),
        ],
        Language::Python => vec![
            format!(r"(?m)^\s*{id}\s*(?::[^=\n]+)?=[^=]"),
            format!(r"\bfor\s+(?:\w+\s*,\s*)*{id}\b[^\n]*\bin\b"),
            format!(r"\bas\s+{id}\b"),
        ],
        Language::Java => vec![
            format!(r"\b[A-Za-z_][\w<>\[\], ?]*\s+{id}\s*[=;:]"),
            format!(r"\bvar\s+{id}\b"),
        ],
        _ => Vec::new(),
    };
    patterns
        .iter()
        .filter_map(|p| regex::Regex::new(p).ok())
        .any(|re| re.is_match(body))
}

// ========================================================================================
// 2. Change Signature (`Ctrl+F6`)
// ========================================================================================

pub fn plan_change_signature(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    offset: usize,
    spec: &ChangeSignatureSpec,
) -> Result<RefactorPlan, String> {
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let sig = parse_signature_at(&content, rel_path, offset)
        .ok_or("place caret inside or on a function/method declaration")?;
    let lang = sig.lang;
    let new_name = spec.new_name.trim();
    if new_name.is_empty() {
        return Err("function name cannot be empty".into());
    }

    let mut plan = RefactorPlan {
        title: format!("Change Signature of '{}'", sig.name),
        ..Default::default()
    };

    // 1. Rename function name in declaration if changed.
    if new_name != sig.name {
        plan.edits.push(make_edit(
            rel_path,
            &content,
            sig.name_start,
            sig.name_end,
            new_name.to_string(),
            ReferenceKind::Declaration,
        ));
    }

    // 2. Rewrite parameter list in declaration.
    let new_params_str = spec
        .params
        .iter()
        .map(|p| format_param(p, lang))
        .collect::<Vec<_>>()
        .join(", ");
    plan.edits.push(make_edit(
        rel_path,
        &content,
        sig.params_start,
        sig.params_end,
        new_params_str,
        ReferenceKind::Declaration,
    ));

    // 3. Rewrite return type if changed.
    if spec.new_return_type.trim() != sig.return_type.trim() && sig.lang != Language::Java {
        let clause = format_return_clause(&spec.new_return_type, lang);
        plan.edits.push(make_edit(
            rel_path,
            &content,
            sig.return_start,
            sig.return_end,
            clause,
            ReferenceKind::Declaration,
        ));
    }

    // 4. Rename any renamed parameters inside the function body.
    for new_p in &spec.params {
        if let Some(orig_idx) = new_p.orig_index {
            if let Some(old_p) = sig.params.get(orig_idx) {
                let old_clean = old_p.name.trim_start_matches("mut ").trim();
                let new_clean = new_p.name.trim_start_matches("mut ").trim();
                if old_clean != new_clean && !old_clean.is_empty() && !new_clean.is_empty() {
                    for (s, e) in find_code_ident_occurrences(
                        &content,
                        old_clean,
                        lang,
                        sig.body_start,
                        sig.body_end,
                    ) {
                        if is_member_access(&content, s, lang) {
                            continue;
                        }
                        plan.edits.push(make_edit(
                            rel_path,
                            &content,
                            s,
                            e,
                            new_clean.to_string(),
                            ReferenceKind::Usage,
                        ));
                    }
                }
            }
        }
    }

    // Calculate offset for receiver parameters (`self` / `&self` in Rust/Python) which are omitted at call sites.
    let call_param_offset = if sig.params.first().is_some_and(|p| {
        matches!(
            p.name.as_str(),
            "self" | "&self" | "&mut self" | "mut self" | "cls"
        )
    }) {
        1usize
    } else {
        0usize
    };

    // 5. Update ALL call sites across the workspace!
    for file in snapshot
        .files
        .iter()
        .filter(|f| languages_compatible(Language::from_path(f), lang))
    {
        let Some(text) = (snapshot.read)(file) else {
            continue;
        };
        if !text.contains(&sig.name) {
            continue;
        }
        let decl_skip = (file == rel_path).then_some(sig.name_start);
        for site in find_call_sites(&text, &sig.name, lang, decl_skip) {
            if new_name != sig.name {
                plan.edits.push(make_edit(
                    file,
                    &text,
                    site.name_start,
                    site.name_end,
                    new_name.to_string(),
                    ReferenceKind::Usage,
                ));
            }
            let mut new_args: Vec<String> = Vec::new();
            for p in spec.params.iter().skip(call_param_offset) {
                match p.orig_index {
                    Some(orig_i) => {
                        let arg_i = orig_i.saturating_sub(call_param_offset);
                        if let Some(existing) = site.args.get(arg_i) {
                            new_args.push(existing.clone());
                        } else if !p.default_value.trim().is_empty() {
                            new_args.push(p.default_value.trim().to_string());
                        }
                    }
                    None => {
                        let val = if p.default_value.trim().is_empty() {
                            default_literal_for_lang(lang)
                        } else {
                            p.default_value.trim().to_string()
                        };
                        new_args.push(val);
                    }
                }
            }
            let rebuilt_args = new_args.join(", ");
            if rebuilt_args != text[site.args_start..site.args_end].trim() {
                plan.edits.push(make_edit(
                    file,
                    &text,
                    site.args_start,
                    site.args_end,
                    rebuilt_args,
                    ReferenceKind::Usage,
                ));
            }
        }
    }

    plan.edits = sort_and_dedup_edits(plan.edits);
    Ok(plan)
}

fn default_literal_for_lang(lang: Language) -> String {
    match lang {
        Language::Go => "nil".into(),
        Language::Rust => "Default::default()".into(),
        Language::Python => "None".into(),
        Language::TypeScript | Language::JavaScript => "undefined".into(),
        Language::Php | Language::Java => "null".into(),
        _ => "0".into(),
    }
}

// ========================================================================================
// 3. Extract Variable (`Ctrl+Alt+V`) & 4. Extract Constant (`Ctrl+Alt+C`)
// ========================================================================================

/// Resolves the target expression span `(start, end)` from selection or caret line.
pub fn resolve_expression_span(
    content: &str,
    sel_start: usize,
    sel_end: usize,
    lang: Language,
) -> Option<(usize, usize)> {
    if sel_end > sel_start {
        let raw = &content[sel_start..sel_end];
        let trim_lead = raw.len() - raw.trim_start().len();
        let trim_trail = raw.len() - raw.trim_end().len();
        let s = sel_start + trim_lead;
        let e = sel_end.saturating_sub(trim_trail);
        if e > s {
            return Some((s, e));
        }
    }
    // No explicit selection: pick expression on current line (RHS of `=` / `return`, or word at caret).
    let pos = sel_start.min(content.len());
    let ls = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let le = content[pos..]
        .find('\n')
        .map(|i| pos + i)
        .unwrap_or(content.len());
    let line = &content[ls..le];
    if let Some(ret) = line.find("return ") {
        let s = ls + ret + 7;
        let e = ls + line.trim_end().trim_end_matches(';').len();
        if e > s {
            return Some((s, e));
        }
    }
    identifier_at(content, pos, lang).map(|(_, s, e)| (s, e))
}

/// Counts occurrences of `expr` inside the current function scope (for "Replace all N occurrences").
pub fn count_expression_occurrences(
    content: &str,
    sel_start: usize,
    sel_end: usize,
    lang: Language,
) -> usize {
    let Some((s, e)) = resolve_expression_span(content, sel_start, sel_end, lang) else {
        return 0;
    };
    let expr = content[s..e].trim();
    let (scope_s, scope_e) = find_enclosing_function(content, s, lang)
        .map(|f| (f.body_start, f.body_end))
        .unwrap_or((0, content.len()));
    find_expr_occurrences(content, expr, lang, scope_s, scope_e).len()
}

fn find_expr_occurrences(
    src: &str,
    expr: &str,
    lang: Language,
    start: usize,
    end: usize,
) -> Vec<(usize, usize)> {
    if expr.is_empty() {
        return Vec::new();
    }
    let mask = build_code_mask(src, lang);
    let bytes = src.as_bytes();
    let end = end.min(bytes.len());
    let start = start.min(end);
    let expr_b = expr.as_bytes();
    let starts_ident = is_ident_byte(expr_b[0], lang);
    let ends_ident = is_ident_byte(*expr_b.last().unwrap(), lang);
    let mut out = Vec::new();
    for (rel, _) in src[start..end].match_indices(expr) {
        let s = start + rel;
        let e = s + expr.len();
        // Allow string literals themselves as expressions! Only require not inside a comment.
        if !(mask[s] || expr_b[0] == b'"' || expr_b[0] == b'\'' || expr_b[0] == b'`') {
            continue;
        }
        if starts_ident && s > 0 && is_ident_byte(bytes[s - 1], lang) {
            continue;
        }
        if ends_ident && e < bytes.len() && is_ident_byte(bytes[e], lang) {
            continue;
        }
        out.push((s, e));
    }
    out
}

pub fn plan_extract_variable(
    content: &str,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
    var_name: &str,
    replace_all: bool,
) -> Result<RefactorPlan, String> {
    let lang = Language::from_path(rel_path);
    let (es, ee) = resolve_expression_span(content, sel_start, sel_end, lang)
        .ok_or("select an expression to extract into a variable")?;
    let expr = content[es..ee].trim().to_string();
    let raw_name = var_name.trim();
    if raw_name.is_empty() {
        return Err("variable name cannot be empty".into());
    }
    let var_ident = if lang == Language::Php && !raw_name.starts_with('$') {
        format!("${raw_name}")
    } else {
        raw_name.to_string()
    };

    let (scope_s, scope_e) = find_enclosing_function(content, es, lang)
        .map(|f| (f.body_start, f.body_end))
        .unwrap_or((0, content.len()));
    let occurrences = if replace_all {
        let all = find_expr_occurrences(content, &expr, lang, scope_s, scope_e);
        if all.is_empty() {
            vec![(es, ee)]
        } else {
            all
        }
    } else {
        vec![(es, ee)]
    };

    let first_start = occurrences.first().map(|(s, _)| *s).unwrap_or(es);
    let stmt_line_start = content[..first_start]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let indent = line_indent(content, stmt_line_start);

    let decl = match lang {
        Language::Go => format!("{indent}{var_ident} := {expr}\n"),
        Language::Rust => format!("{indent}let {var_ident} = {expr};\n"),
        Language::TypeScript | Language::JavaScript => {
            format!("{indent}const {var_ident} = {expr};\n")
        }
        Language::Php => format!("{indent}{var_ident} = {expr};\n"),
        Language::Python => format!("{indent}{var_ident} = {expr}\n"),
        Language::Java => format!("{indent}var {var_ident} = {expr};\n"),
        _ => format!("{indent}let {var_ident} = {expr};\n"),
    };

    let mut edits = vec![make_edit(
        rel_path,
        content,
        stmt_line_start,
        stmt_line_start,
        decl,
        ReferenceKind::Declaration,
    )];
    for (s, e) in occurrences {
        edits.push(make_edit(
            rel_path,
            content,
            s,
            e,
            var_ident.clone(),
            ReferenceKind::Usage,
        ));
    }
    Ok(RefactorPlan {
        title: format!("Extract Variable '{var_ident}'"),
        edits: sort_and_dedup_edits(edits),
        ..Default::default()
    })
}

pub fn plan_extract_constant(
    content: &str,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
    const_name: &str,
    replace_all: bool,
) -> Result<RefactorPlan, String> {
    let lang = Language::from_path(rel_path);
    let (es, ee) = resolve_expression_span(content, sel_start, sel_end, lang)
        .ok_or("select an expression or literal to extract as constant")?;
    let expr = content[es..ee].trim().to_string();
    let name = const_name.trim().trim_start_matches('$');
    if name.is_empty() {
        return Err("constant name cannot be empty".into());
    }

    let occurrences = if replace_all {
        let all = find_expr_occurrences(content, &expr, lang, 0, content.len());
        if all.is_empty() {
            vec![(es, ee)]
        } else {
            all
        }
    } else {
        vec![(es, ee)]
    };

    // Determine insertion point (after imports or inside enclosing class for Java/PHP).
    let (insert_pos, indent, ref_expr, decl) = match lang {
        Language::Go => {
            let pos = top_level_insert_pos(content, lang);
            (
                pos,
                "",
                name.to_string(),
                format!("\nconst {name} = {expr}\n"),
            )
        }
        Language::Rust => {
            let pos = top_level_insert_pos(content, lang);
            let ty = infer_literal_rust_type(&expr);
            (
                pos,
                "",
                name.to_string(),
                format!("\nconst {name}: {ty} = {expr};\n"),
            )
        }
        Language::TypeScript | Language::JavaScript => {
            let pos = top_level_insert_pos(content, lang);
            (
                pos,
                "",
                name.to_string(),
                format!("\nconst {name} = {expr};\n"),
            )
        }
        Language::Python => {
            let pos = top_level_insert_pos(content, lang);
            (pos, "", name.to_string(), format!("\n{name} = {expr}\n"))
        }
        Language::Php => {
            if let Some(cls) = find_enclosing_type_block(content, es, lang) {
                let pos = cls.body_start + 1;
                let ind = format!(
                    "{}{}",
                    line_indent(content, cls.header_line_start),
                    indent_unit(lang)
                );
                (
                    pos,
                    "",
                    format!("self::{name}"),
                    format!("\n{ind}private const {name} = {expr};\n"),
                )
            } else {
                let pos = top_level_insert_pos(content, lang);
                (
                    pos,
                    "",
                    name.to_string(),
                    format!("\nconst {name} = {expr};\n"),
                )
            }
        }
        Language::Java => {
            if let Some(cls) = find_enclosing_type_block(content, es, lang) {
                let pos = cls.body_start + 1;
                let ind = format!(
                    "{}{}",
                    line_indent(content, cls.header_line_start),
                    indent_unit(lang)
                );
                let ty = infer_literal_java_type(&expr);
                (
                    pos,
                    "",
                    name.to_string(),
                    format!("\n{ind}private static final {ty} {name} = {expr};\n"),
                )
            } else {
                let pos = top_level_insert_pos(content, lang);
                (
                    pos,
                    "",
                    name.to_string(),
                    format!("\nstatic final var {name} = {expr};\n"),
                )
            }
        }
        _ => {
            let pos = top_level_insert_pos(content, lang);
            (
                pos,
                "",
                name.to_string(),
                format!("\nconst {name} = {expr};\n"),
            )
        }
    };
    let _ = indent;

    let mut edits = vec![make_edit(
        rel_path,
        content,
        insert_pos,
        insert_pos,
        decl,
        ReferenceKind::Declaration,
    )];
    for (s, e) in occurrences {
        edits.push(make_edit(
            rel_path,
            content,
            s,
            e,
            ref_expr.clone(),
            ReferenceKind::Usage,
        ));
    }

    Ok(RefactorPlan {
        title: format!("Extract Constant '{name}'"),
        edits: sort_and_dedup_edits(edits),
        ..Default::default()
    })
}

fn infer_literal_rust_type(expr: &str) -> &'static str {
    let t = expr.trim();
    if t.starts_with('"') {
        "&str"
    } else if t == "true" || t == "false" {
        "bool"
    } else if t.contains('.')
        && t.chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '_')
    {
        "f64"
    } else if t
        .chars()
        .all(|c| c.is_ascii_digit() || c == '_' || c == '-')
    {
        "i64"
    } else {
        "_"
    }
}

fn infer_literal_java_type(expr: &str) -> &'static str {
    let t = expr.trim();
    if t.starts_with('"') {
        "String"
    } else if t == "true" || t == "false" {
        "boolean"
    } else if t.contains('.') && t.chars().all(|c| c.is_ascii_digit() || c == '.') {
        "double"
    } else if t.chars().all(|c| c.is_ascii_digit() || c == '-') {
        "int"
    } else {
        "Object"
    }
}

fn top_level_insert_pos(content: &str, lang: Language) -> usize {
    let mut pos = 0usize;
    let mut after_header = 0usize;
    let mut in_go_import = false;
    for line in content.split_inclusive('\n') {
        let t = line.trim();
        let next = pos + line.len();
        if in_go_import {
            after_header = next;
            if t.starts_with(')') {
                in_go_import = false;
            }
            pos = next;
            continue;
        }
        let is_header = t.is_empty()
            || t.starts_with("package ")
            || t.starts_with("import ")
            || t.starts_with("from ")
            || t.starts_with("use ")
            || t.starts_with("namespace ")
            || t.starts_with("<?php")
            || t.starts_with("declare(")
            || t.starts_with("//")
            || t.starts_with('#');
        if lang == Language::Go && t.starts_with("import (") {
            in_go_import = true;
            after_header = next;
        } else if is_header {
            after_header = next;
        } else {
            break;
        }
        pos = next;
    }
    after_header
}

// ========================================================================================
// 5. Extract Method / Function (`Ctrl+Alt+M`)
// ========================================================================================

pub fn plan_extract_method(
    content: &str,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
    method_name: &str,
) -> Result<RefactorPlan, String> {
    if sel_end <= sel_start || content[sel_start..sel_end].trim().is_empty() {
        return Err("select statements or an expression to extract into a method/function".into());
    }
    let name = method_name.trim();
    if name.is_empty() {
        return Err("method/function name cannot be empty".into());
    }
    let lang = Language::from_path(rel_path);
    let selected = &content[sel_start..sel_end];
    let trimmed_sel = selected.trim();
    let is_expr_only =
        !trimmed_sel.contains('\n') && !trimmed_sel.ends_with(';') && !trimmed_sel.contains(" := ");

    // A selection in a signature (a default value, a return type) is not in the function.
    let enclosing =
        find_enclosing_function(content, sel_start, lang).filter(|f| sel_start >= f.body_start);
    let mask = build_code_mask(content, lang);

    // Collect identifiers used inside selection, declared before selection, and used after selection.
    let mut sel_idents = BTreeSet::new();
    let sel_bytes = content.as_bytes();
    let mut i = sel_start;
    while i < sel_end {
        if mask[i] && is_ident_start(sel_bytes[i], lang) {
            let s = i;
            i += 1;
            while i < sel_end && mask[i] && is_ident_byte(sel_bytes[i], lang) {
                i += 1;
            }
            let w = &content[s..i];
            if !is_keyword(w, lang) && !is_member_access(content, s, lang) {
                // Ignore function call names `foo(...)` as variable inputs.
                let next_non_ws = content[i..sel_end].trim_start().as_bytes().first().copied();
                if next_non_ws != Some(b'(') {
                    sel_idents.insert(w.to_string());
                }
            }
        } else {
            i += 1;
        }
    }

    // Determine declared-before identifiers (params + local vars before sel_start).
    let mut known_types: BTreeMap<String, String> = BTreeMap::new();
    let mut declared_before: HashSet<String> = HashSet::new();
    let mut used_after: HashSet<String> = HashSet::new();
    let mut assigned_in_sel: Vec<String> = Vec::new();

    if let Some(ref enc) = enclosing {
        for p in &enc.params {
            let clean = p.name.trim_start_matches("mut ").trim().to_string();
            if !matches!(
                clean.as_str(),
                "self" | "&self" | "&mut self" | "mut self" | "cls"
            ) {
                declared_before.insert(clean.clone());
                if !p.param_type.is_empty() {
                    known_types.insert(clean, p.param_type.clone());
                }
            }
        }
        // Scan local vars declared between body_start and sel_start.
        collect_local_decls(
            &content[enc.body_start..sel_start],
            lang,
            &mut declared_before,
        );
        // Scan vars assigned inside selection.
        let mut sel_decls = HashSet::new();
        collect_local_decls(selected, lang, &mut sel_decls);
        // Scan identifiers used after sel_end until enc.body_end.
        let mut j = sel_end;
        while j < enc.body_end {
            if mask[j] && is_ident_start(sel_bytes[j], lang) {
                let s = j;
                j += 1;
                while j < enc.body_end && mask[j] && is_ident_byte(sel_bytes[j], lang) {
                    j += 1;
                }
                used_after.insert(content[s..j].to_string());
            } else {
                j += 1;
            }
        }
        for v in sel_decls {
            if used_after.contains(&v) && !declared_before.contains(&v) {
                assigned_in_sel.push(v);
            }
        }
        assigned_in_sel.sort();
    }

    let input_params: Vec<SignatureParam> = sel_idents
        .into_iter()
        .filter(|id| declared_before.contains(id))
        .map(|id| {
            let ty = known_types
                .get(&id)
                .cloned()
                .unwrap_or_else(|| default_param_type(lang));
            SignatureParam {
                orig_index: None,
                name: id,
                param_type: ty,
                default_value: String::new(),
            }
        })
        .collect();

    let call_args = input_params
        .iter()
        .map(|p| p.name.clone())
        .collect::<Vec<_>>()
        .join(", ");

    // Determine whether we're inside a method (receiver / self / this).
    let inside_class = find_enclosing_type_block(content, sel_start, lang).is_some();
    let has_go_recv = enclosing.as_ref().and_then(|e| e.receiver_param.as_ref());
    let has_rust_self = enclosing
        .as_ref()
        .and_then(|e| e.params.first())
        .is_some_and(|p| p.name.contains("self"));
    let has_py_self = enclosing
        .as_ref()
        .and_then(|e| e.params.first())
        .is_some_and(|p| p.name == "self");

    let call_prefix = match lang {
        Language::Go => match has_go_recv {
            Some(r) => format!("{}.", r.split_whitespace().next().unwrap_or("s")),
            None => String::new(),
        },
        Language::Rust if has_rust_self => "self.".to_string(),
        Language::TypeScript | Language::JavaScript if inside_class => "this.".to_string(),
        Language::Php if inside_class => "$this->".to_string(),
        Language::Python if has_py_self => "self.".to_string(),
        _ => String::new(),
    };

    let call_expr = format!("{call_prefix}{name}({call_args})");
    let stmt_line_start = content[..sel_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let call_indent = line_indent(content, stmt_line_start);

    let replacement_call = if is_expr_only {
        call_expr.clone()
    } else if !assigned_in_sel.is_empty() {
        let lhs = assigned_in_sel.join(", ");
        match lang {
            Language::Go => format!("{lhs} := {call_expr}"),
            Language::Rust => {
                if assigned_in_sel.len() == 1 {
                    format!("let {lhs} = {call_expr};")
                } else {
                    format!("let ({lhs}) = {call_expr};")
                }
            }
            Language::TypeScript | Language::JavaScript => {
                if assigned_in_sel.len() == 1 {
                    format!("const {lhs} = {call_expr};")
                } else {
                    format!("const [{lhs}] = {call_expr};")
                }
            }
            Language::Php => format!("{lhs} = {call_expr};"),
            Language::Python => format!("{lhs} = {call_expr}"),
            Language::Java => format!("var {lhs} = {call_expr};"),
            _ => format!("{lhs} = {call_expr};"),
        }
    } else {
        match lang {
            Language::Go | Language::Python => call_expr.clone(),
            _ => format!("{call_expr};"),
        }
    };

    // Determine where to insert the extracted function (right after enclosing function).
    let (insert_pos, fn_indent) = match &enclosing {
        Some(enc) => {
            let header_ls = content[..enc.name_start]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            (enc.body_end, line_indent(content, header_ls).to_string())
        }
        None => (content.len(), String::new()),
    };
    let unit = indent_unit(lang);
    let body_indent = format!("{fn_indent}{unit}");
    let reindented_body = reindent_block(trimmed_sel, &body_indent);

    let mut body_lines = if is_expr_only {
        match lang {
            Language::Rust => format!("{body_indent}{trimmed_sel}"),
            Language::Go | Language::Python => format!("{body_indent}return {trimmed_sel}"),
            _ => format!("{body_indent}return {trimmed_sel};"),
        }
    } else {
        reindented_body
    };
    if !is_expr_only && !assigned_in_sel.is_empty() {
        let ret_vals = assigned_in_sel.join(", ");
        match lang {
            Language::Go | Language::Python => {
                body_lines.push_str(&format!("\n{body_indent}return {ret_vals}"))
            }
            Language::Rust => {
                if assigned_in_sel.len() == 1 {
                    body_lines.push_str(&format!("\n{body_indent}{ret_vals}"))
                } else {
                    body_lines.push_str(&format!("\n{body_indent}({ret_vals})"))
                }
            }
            Language::TypeScript | Language::JavaScript => {
                if assigned_in_sel.len() == 1 {
                    body_lines.push_str(&format!("\n{body_indent}return {ret_vals};"))
                } else {
                    body_lines.push_str(&format!("\n{body_indent}return [{ret_vals}];"))
                }
            }
            _ => body_lines.push_str(&format!("\n{body_indent}return {ret_vals};")),
        }
    }

    let formatted_params = input_params
        .iter()
        .map(|p| format_param(p, lang))
        .collect::<Vec<_>>()
        .join(", ");

    let fn_def = match lang {
        Language::Go => {
            let recv = has_go_recv.map(|r| format!("({r}) ")).unwrap_or_default();
            let ret = if is_expr_only || !assigned_in_sel.is_empty() {
                " any "
            } else {
                " "
            };
            format!("\n\n{fn_indent}func {recv}{name}({formatted_params}){ret}{{\n{body_lines}\n{fn_indent}}}")
        }
        Language::Rust => {
            let mut ps = Vec::new();
            if has_rust_self {
                ps.push("&self".to_string());
            }
            if !formatted_params.is_empty() {
                ps.push(formatted_params);
            }
            let p_str = ps.join(", ");
            format!("\n\n{fn_indent}fn {name}({p_str}) {{\n{body_lines}\n{fn_indent}}}")
        }
        Language::TypeScript | Language::JavaScript => {
            if inside_class {
                let priv_kw = if lang == Language::TypeScript {
                    "private "
                } else {
                    ""
                };
                format!("\n\n{fn_indent}{priv_kw}{name}({formatted_params}) {{\n{body_lines}\n{fn_indent}}}")
            } else {
                format!("\n\n{fn_indent}function {name}({formatted_params}) {{\n{body_lines}\n{fn_indent}}}")
            }
        }
        Language::Php => {
            let prefix = if inside_class {
                "private function "
            } else {
                "function "
            };
            format!("\n\n{fn_indent}{prefix}{name}({formatted_params})\n{fn_indent}{{\n{body_lines}\n{fn_indent}}}")
        }
        Language::Python => {
            let mut ps = Vec::new();
            if has_py_self {
                ps.push("self".to_string());
            }
            if !formatted_params.is_empty() {
                ps.push(formatted_params);
            }
            format!(
                "\n\n{fn_indent}def {name}({}):\n{body_lines}\n",
                ps.join(", ")
            )
        }
        Language::Java => {
            let ret = if is_expr_only || !assigned_in_sel.is_empty() {
                "Object"
            } else {
                "void"
            };
            format!("\n\n{fn_indent}private {ret} {name}({formatted_params}) {{\n{body_lines}\n{fn_indent}}}")
        }
        _ => format!(
            "\n\n{fn_indent}function {name}({formatted_params}) {{\n{body_lines}\n{fn_indent}}}"
        ),
    };

    // Keep original leading whitespace if the user selected from column 0.
    let leading_sel_ws: String = selected
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let call_text = if !leading_sel_ws.is_empty() {
        format!("{leading_sel_ws}{replacement_call}")
    } else if !is_expr_only && sel_start == stmt_line_start {
        format!("{call_indent}{replacement_call}")
    } else {
        replacement_call
    };

    let edits = sort_and_dedup_edits(vec![
        make_edit(
            rel_path,
            content,
            sel_start,
            sel_end,
            call_text,
            ReferenceKind::Usage,
        ),
        make_edit(
            rel_path,
            content,
            insert_pos,
            insert_pos,
            fn_def,
            ReferenceKind::Declaration,
        ),
    ]);

    Ok(RefactorPlan {
        title: format!("Extract Method '{name}'"),
        edits,
        ..Default::default()
    })
}

fn default_param_type(lang: Language) -> String {
    match lang {
        Language::Go => "any".into(),
        Language::Rust => "_".into(),
        Language::TypeScript => "any".into(),
        Language::Java => "Object".into(),
        _ => String::new(),
    }
}

fn collect_local_decls(snippet: &str, lang: Language, out: &mut HashSet<String>) {
    for line in snippet.lines() {
        let t = line.trim();
        match lang {
            Language::Go => {
                if let Some((lhs, _)) = t.split_once(":=") {
                    for v in lhs.split(',').map(str::trim) {
                        if !v.is_empty()
                            && v != "_"
                            && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        {
                            out.insert(v.to_string());
                        }
                    }
                } else if let Some(rest) = t.strip_prefix("var ") {
                    if let Some(v) = rest.split_whitespace().next() {
                        out.insert(v.to_string());
                    }
                }
            }
            Language::Rust => {
                if let Some(rest) = t.strip_prefix("let ") {
                    let rest = rest.trim_start_matches("mut ").trim();
                    let v: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !v.is_empty() {
                        out.insert(v);
                    }
                }
            }
            Language::TypeScript | Language::JavaScript => {
                for kw in ["const ", "let ", "var "] {
                    if let Some(rest) = t.strip_prefix(kw) {
                        let v: String = rest
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect();
                        if !v.is_empty() {
                            out.insert(v);
                        }
                    }
                }
            }
            Language::Php if t.starts_with('$') => {
                if let Some((lhs, _)) = t.split_once('=') {
                    let v = lhs.trim();
                    if v.starts_with('$') && !v.contains("->") && !v.contains('[') {
                        out.insert(v.to_string());
                    }
                }
            }
            Language::Python => {
                if let Some((lhs, _)) = t.split_once('=') {
                    let lhs = lhs.split(':').next().unwrap_or(lhs).trim();
                    if !lhs.is_empty()
                        && !lhs.contains('.')
                        && !lhs.contains('(')
                        && lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        out.insert(lhs.to_string());
                    }
                }
            }
            Language::Java => {
                if let Some((lhs, _)) = t.split_once('=') {
                    let words: Vec<&str> = lhs.split_whitespace().collect();
                    if words.len() >= 2 {
                        let v = words.last().unwrap();
                        if v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                            out.insert(v.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn reindent_block(block: &str, target_indent: &str) -> String {
    let lines: Vec<&str> = block.lines().collect();
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                let stripped = if l.len() >= min_indent {
                    &l[min_indent..]
                } else {
                    l.trim_start()
                };
                format!("{target_indent}{stripped}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ========================================================================================
// 6. Extract Parameter (`Ctrl+Alt+P`)
// ========================================================================================

pub fn plan_extract_parameter(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
    param_name: &str,
    param_type: &str,
) -> Result<RefactorPlan, String> {
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let lang = Language::from_path(rel_path);
    let (es, ee) = resolve_expression_span(&content, sel_start, sel_end, lang)
        .ok_or("select an expression inside a function body to extract as parameter")?;
    let expr = content[es..ee].trim().to_string();
    let enc = find_enclosing_function(&content, es, lang)
        .ok_or("caret must be inside a function or method body")?;

    let mut clean_name = param_name.trim().to_string();
    if clean_name.is_empty() {
        return Err("parameter name cannot be empty".into());
    }
    if lang == Language::Php && !clean_name.starts_with('$') {
        clean_name = format!("${clean_name}");
    }
    let ty = if param_type.trim().is_empty() {
        default_param_type(lang)
    } else {
        param_type.trim().to_string()
    };

    let mut new_params = enc.params.clone();
    new_params.push(SignatureParam {
        orig_index: None,
        name: clean_name.clone(),
        param_type: ty,
        default_value: expr,
    });
    let spec = ChangeSignatureSpec {
        new_name: enc.name.clone(),
        params: new_params,
        new_return_type: enc.return_type.clone(),
    };

    let mut plan = plan_change_signature(snapshot, rel_path, enc.name_start, &spec)?;
    plan.title = format!("Extract Parameter '{clean_name}' into '{}'", enc.name);
    plan.edits.push(make_edit(
        rel_path,
        &content,
        es,
        ee,
        clean_name,
        ReferenceKind::Usage,
    ));
    plan.edits = sort_and_dedup_edits(plan.edits);
    Ok(plan)
}

// ========================================================================================
// 7. Extract Field / Property (`Ctrl+Alt+F`) & 8. Extract Interface / Trait
// ========================================================================================

#[derive(Debug, Clone)]
struct TypeBlock {
    name: String,
    /// Class, struct or `impl`, as opposed to an interface, trait, enum or record.
    is_class: bool,
    header_line_start: usize,
    body_start: usize,
    body_end: usize,
}

fn find_enclosing_type_block(src: &str, offset: usize, lang: Language) -> Option<TypeBlock> {
    scan_type_blocks(src, &build_code_mask(src, lang), lang)
        .into_iter()
        .filter(|t| t.is_class)
        .filter(|t| t.header_line_start <= offset && offset <= t.body_end)
        .min_by_key(|t| t.body_end - t.header_line_start)
}

/// `pub(crate) struct A` gives `struct A`.
fn strip_rust_visibility(line: &str) -> &str {
    match line.strip_prefix("pub(") {
        Some(rest) => rest.split_once(") ").map_or(line, |(_, item)| item),
        None => line.strip_prefix("pub ").unwrap_or(line),
    }
}

fn scan_type_blocks(src: &str, mask: &[bool], lang: Language) -> Vec<TypeBlock> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    for line in src.split_inclusive('\n') {
        let ls = pos;
        let le = pos + line.len();
        pos = le;
        let t = line.trim();
        let code_start = ls + (line.len() - line.trim_start().len());
        if !mask.get(code_start).is_some_and(|&code| code) {
            continue;
        }
        let ident = |s: &str| {
            let s = s.trim_start();
            let end = s
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(s.len());
            (end > 0).then(|| s[..end].to_string())
        };
        let found = match lang {
            Language::Go => {
                // `type X struct {`, but also `X struct {` in a group and `var x = []struct {`.
                let body = (code_start..le).find(|&i| mask[i] && src.as_bytes()[i] == b'{');
                let head = body.map_or("", |body| src[code_start..body].trim_end());
                let is = |word| {
                    let before = head.strip_suffix(word);
                    before.is_some_and(|b| b.ends_with([' ', '\t', ']', '*']))
                };
                let is_struct = is("struct");
                let name = ["type ", "var "].iter().find_map(|kw| t.strip_prefix(kw));
                ident(name.unwrap_or(t))
                    .filter(|_| is_struct || is("interface"))
                    .map(|name| (name, is_struct && t.starts_with("type ")))
            }
            Language::Rust => {
                let s = strip_rust_visibility(t);
                if let Some(r) = s.strip_prefix("struct ") {
                    ident(r).map(|n| (n, true))
                } else if let Some(r) = s.strip_prefix("trait ") {
                    ident(r).map(|n| (n, false))
                } else if let Some(r) = s.strip_prefix("impl").filter(|r| r.starts_with([' ', '<']))
                {
                    // `impl<T: Clone> Display for fmt::Store<T> where ... {`
                    let head = r.split(['{', '\n']).next().unwrap_or(r);
                    let head = head.split(" where ").next().unwrap_or(head);
                    let generics = ls + line.len() - line.trim_start().len() + (t.len() - r.len());
                    let ty = match head.rsplit_once(" for ") {
                        Some((_, ty)) => ty,
                        None => matching_brace(src, mask, generics, b'<', b'>')
                            .and_then(|close| head.get(close + 1 - generics..))
                            .unwrap_or(head),
                    };
                    let path = ty.split('<').next().unwrap_or(ty);
                    ident(path.rsplit("::").next().unwrap_or(path)).map(|n| (n, true))
                } else {
                    None
                }
            }
            Language::TypeScript | Language::JavaScript | Language::Php | Language::Java => {
                let kinds = ["class ", "interface ", "trait ", "enum ", "record "];
                kinds.iter().find_map(|kw| {
                    let idx = find_kw_in_line(t, kw).filter(|idx| mask[code_start + idx])?;
                    let name = ident(&t[idx + kw.len()..])?;
                    // Not a type: `for (const record of list) {`, `if (x.class in map) {`.
                    let is_operator = matches!(
                        name.as_str(),
                        "in" | "of" | "as" | "is" | "instanceof" | "satisfies" | "and" | "or"
                    );
                    (!is_operator).then_some((name, *kw == "class "))
                })
            }
            Language::Python => t
                .strip_prefix("class ")
                .and_then(|r| Some((ident(r)?, true))),
            _ => None,
        };
        let Some((name, is_class)) = found else {
            continue;
        };
        let (body_start, body_end) = if lang == Language::Python {
            let Some(colon) = find_code_byte(src, mask, ls, b':') else {
                continue;
            };
            let base = visual_indent_width(line);
            let mut bend = colon + 1;
            let mut sp = le;
            for nl in src[le..].split_inclusive('\n') {
                let ne = sp + nl.len();
                if nl.trim().is_empty() {
                    sp = ne;
                    continue;
                }
                if visual_indent_width(nl) > base {
                    bend = ne;
                    sp = ne;
                } else {
                    break;
                }
            }
            (colon, bend)
        } else {
            let Some(ob) = find_code_byte(src, mask, ls, b'{') else {
                continue;
            };
            // `struct Id(u64);` has no body: the brace belongs to something after it.
            if find_code_byte(src, mask, ls, b';').is_some_and(|end| end < ob) {
                continue;
            }
            let Some(cb) = matching_brace(src, mask, ob, b'{', b'}') else {
                continue;
            };
            (ob, cb + 1)
        };
        out.push(TypeBlock {
            name,
            is_class,
            header_line_start: ls,
            body_start,
            body_end,
        });
    }
    out
}

pub fn plan_extract_field(
    content: &str,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
    field_name: &str,
    field_type: &str,
) -> Result<RefactorPlan, String> {
    let lang = Language::from_path(rel_path);
    let (es, ee) = resolve_expression_span(content, sel_start, sel_end, lang)
        .ok_or("select an expression to extract as a field/property")?;
    let expr = content[es..ee].trim().to_string();
    let name = field_name.trim().trim_start_matches('$');
    if name.is_empty() {
        return Err("field name cannot be empty".into());
    }
    let ty = if field_type.trim().is_empty() {
        default_param_type(lang)
    } else {
        field_type.trim().to_string()
    };

    let mut edits = Vec::new();
    match lang {
        Language::TypeScript | Language::JavaScript => {
            let cls = find_enclosing_type_block(content, es, lang)
                .ok_or("caret must be inside a class to extract a field")?;
            let ind = format!(
                "{}{}",
                line_indent(content, cls.header_line_start),
                indent_unit(lang)
            );
            let decl = if lang == Language::TypeScript {
                format!("\n{ind}private {name}: {ty} = {expr};")
            } else {
                format!("\n{ind}{name} = {expr};")
            };
            edits.push(make_edit(
                rel_path,
                content,
                cls.body_start + 1,
                cls.body_start + 1,
                decl,
                ReferenceKind::Declaration,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                es,
                ee,
                format!("this.{name}"),
                ReferenceKind::Usage,
            ));
        }
        Language::Php => {
            let cls = find_enclosing_type_block(content, es, lang)
                .ok_or("caret must be inside a PHP class to extract a property")?;
            let ind = format!(
                "{}{}",
                line_indent(content, cls.header_line_start),
                indent_unit(lang)
            );
            let ty_prefix = if ty.is_empty() {
                String::new()
            } else {
                format!("{ty} ")
            };
            let decl = format!("\n{ind}private {ty_prefix}${name} = {expr};");
            edits.push(make_edit(
                rel_path,
                content,
                cls.body_start + 1,
                cls.body_start + 1,
                decl,
                ReferenceKind::Declaration,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                es,
                ee,
                format!("$this->{name}"),
                ReferenceKind::Usage,
            ));
        }
        Language::Java => {
            let cls = find_enclosing_type_block(content, es, lang)
                .ok_or("caret must be inside a Java class to extract a field")?;
            let ind = format!(
                "{}{}",
                line_indent(content, cls.header_line_start),
                indent_unit(lang)
            );
            let decl = format!("\n{ind}private final {ty} {name} = {expr};");
            edits.push(make_edit(
                rel_path,
                content,
                cls.body_start + 1,
                cls.body_start + 1,
                decl,
                ReferenceKind::Declaration,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                es,
                ee,
                format!("this.{name}"),
                ReferenceKind::Usage,
            ));
        }
        Language::Python => {
            let cls = find_enclosing_type_block(content, es, lang)
                .ok_or("caret must be inside a Python class to extract an attribute")?;
            let stmt_ls = content[..es].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let ind = line_indent(content, stmt_ls);
            let _ = cls;
            edits.push(make_edit(
                rel_path,
                content,
                stmt_ls,
                stmt_ls,
                format!("{ind}self.{name} = {expr}\n"),
                ReferenceKind::Declaration,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                es,
                ee,
                format!("self.{name}"),
                ReferenceKind::Usage,
            ));
        }
        Language::Go => {
            let enc = find_enclosing_function(content, es, lang)
                .ok_or("caret must be inside a Go method to extract a struct field")?;
            let recv = enc
                .receiver_param
                .as_deref()
                .ok_or("method has no struct receiver")?;
            let mut parts = recv.split_whitespace();
            let recv_var = parts.next().unwrap_or("s");
            let struct_name = parts.next().unwrap_or("").trim_start_matches('*');
            let mask = build_code_mask(content, lang);
            // Locate `type StructName struct {` in file.
            let needle = format!("type {struct_name} struct");
            let pos = content
                .find(&needle)
                .ok_or("enclosing struct definition not found in file")?;
            let ob = find_code_byte(content, &mask, pos, b'{').ok_or("struct brace not found")?;
            let stmt_ls = content[..es].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let ind = line_indent(content, stmt_ls);
            edits.push(make_edit(
                rel_path,
                content,
                ob + 1,
                ob + 1,
                format!("\n\t{name} {ty}"),
                ReferenceKind::Declaration,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                stmt_ls,
                stmt_ls,
                format!("{ind}{recv_var}.{name} = {expr}\n"),
                ReferenceKind::Usage,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                es,
                ee,
                format!("{recv_var}.{name}"),
                ReferenceKind::Usage,
            ));
        }
        Language::Rust => {
            let enc = find_enclosing_type_block(content, es, lang)
                .ok_or("caret must be inside an impl block to extract a struct field")?;
            let needle = format!("struct {}", enc.name);
            let pos = content
                .find(&needle)
                .ok_or("struct definition not found in file")?;
            let mask = build_code_mask(content, lang);
            let ob = find_code_byte(content, &mask, pos, b'{').ok_or("struct brace not found")?;
            edits.push(make_edit(
                rel_path,
                content,
                ob + 1,
                ob + 1,
                format!("\n    {name}: {ty},"),
                ReferenceKind::Declaration,
            ));
            edits.push(make_edit(
                rel_path,
                content,
                es,
                ee,
                format!("self.{name}"),
                ReferenceKind::Usage,
            ));
        }
        _ => return Err("Extract Field is not supported for this file type".into()),
    }

    Ok(RefactorPlan {
        title: format!("Extract Field '{name}'"),
        edits: sort_and_dedup_edits(edits),
        ..Default::default()
    })
}

pub fn plan_extract_interface(
    content: &str,
    rel_path: &str,
    offset: usize,
    interface_name: &str,
) -> Result<RefactorPlan, String> {
    let lang = Language::from_path(rel_path);
    let iface = interface_name.trim();
    if iface.is_empty() {
        return Err("interface/trait name cannot be empty".into());
    }
    let mask = build_code_mask(content, lang);
    let funcs = scan_functions(content, &mask, lang);

    let tb = find_enclosing_type_block(content, offset, lang);
    let (insert_pos, methods): (usize, Vec<&ParsedSignature>) = match lang {
        Language::Go => {
            let type_name = tb
                .as_ref()
                .map(|t| t.name.clone())
                .or_else(|| identifier_at(content, offset, lang).map(|(n, _, _)| n))
                .ok_or("place caret on a struct or method to extract a Go interface")?;
            let ms: Vec<&ParsedSignature> = funcs
                .iter()
                .filter(|f| {
                    f.receiver_param.as_deref().is_some_and(|r| {
                        r.split_whitespace()
                            .nth(1)
                            .map(|t| t.trim_start_matches('*'))
                            == Some(type_name.as_str())
                    }) && f
                        .name
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_uppercase())
                })
                .collect();
            let pos = tb
                .as_ref()
                .map(|t| t.header_line_start)
                .unwrap_or_else(|| top_level_insert_pos(content, lang));
            (pos, ms)
        }
        _ => {
            let t =
                tb.ok_or("place caret inside a struct/impl/class to extract an interface/trait")?;
            let ms: Vec<&ParsedSignature> = funcs
                .iter()
                .filter(|f| f.name_start >= t.body_start && f.body_end <= t.body_end)
                .filter(|f| {
                    !matches!(
                        f.name.as_str(),
                        "constructor" | "__construct" | "__init__" | "new"
                    )
                })
                .collect();
            (t.header_line_start, ms)
        }
    };

    if methods.is_empty() {
        return Err("no extractable methods found on this type".into());
    }

    let unit = indent_unit(lang);
    let mut lines = Vec::new();
    match lang {
        Language::Go => {
            lines.push(format!("type {iface} interface {{"));
            for m in methods {
                let ps = m
                    .params
                    .iter()
                    .map(|p| format_param(p, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = if m.return_type.is_empty() {
                    String::new()
                } else {
                    format!(" {}", m.return_type)
                };
                lines.push(format!("{unit}{}({ps}){ret}", m.name));
            }
            lines.push("}\n\n".into());
        }
        Language::Rust => {
            lines.push(format!("pub trait {iface} {{"));
            for m in methods {
                let ps = m
                    .params
                    .iter()
                    .map(|p| format_param(p, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = if m.return_type.is_empty() {
                    String::new()
                } else {
                    format!(" -> {}", m.return_type)
                };
                lines.push(format!("{unit}fn {}({ps}){ret};", m.name));
            }
            lines.push("}\n\n".into());
        }
        Language::TypeScript | Language::JavaScript => {
            lines.push(format!("export interface {iface} {{"));
            for m in methods {
                let ps = m
                    .params
                    .iter()
                    .map(|p| format_param(p, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = if m.return_type.is_empty() {
                    "void"
                } else {
                    m.return_type.as_str()
                };
                lines.push(format!("{unit}{}({ps}): {ret};", m.name));
            }
            lines.push("}\n\n".into());
        }
        Language::Php => {
            lines.push(format!("interface {iface}\n{{"));
            for m in methods {
                let ps = m
                    .params
                    .iter()
                    .map(|p| format_param(p, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = if m.return_type.is_empty() {
                    String::new()
                } else {
                    format!(": {}", m.return_type)
                };
                lines.push(format!("{unit}public function {}({ps}){ret};", m.name));
            }
            lines.push("}\n\n".into());
        }
        Language::Python => {
            lines.push(format!("class {iface}(Protocol):"));
            for m in methods {
                let ps = m
                    .params
                    .iter()
                    .map(|p| format_param(p, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = if m.return_type.is_empty() {
                    String::new()
                } else {
                    format!(" -> {}", m.return_type)
                };
                lines.push(format!("{unit}def {}({ps}){ret}: ...", m.name));
            }
            lines.push("\n".into());
        }
        Language::Java => {
            lines.push(format!("public interface {iface} {{"));
            for m in methods {
                let ps = m
                    .params
                    .iter()
                    .map(|p| format_param(p, lang))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!("{unit}Object {}({ps});", m.name));
            }
            lines.push("}\n\n".into());
        }
        _ => return Err("Extract Interface is not supported for this language".into()),
    }

    let generated = lines.join("\n");
    Ok(RefactorPlan {
        title: format!("Extract Interface '{iface}'"),
        edits: vec![make_edit(
            rel_path,
            content,
            insert_pos,
            insert_pos,
            generated,
            ReferenceKind::Declaration,
        )],
        ..Default::default()
    })
}

// ========================================================================================
// 9. Inline Variable / Constant / Function (`Ctrl+Alt+N`)
// ========================================================================================

pub fn plan_inline_symbol(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    offset: usize,
) -> Result<RefactorPlan, String> {
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let lang = Language::from_path(rel_path);
    let (ident, _, _) = identifier_at(&content, offset, lang)
        .ok_or("place caret on a variable, constant, or function to inline")?;

    // Case A: Inline simple single-return function!
    let mask = build_code_mask(&content, lang);
    if let Some(func) = scan_functions(&content, &mask, lang)
        .into_iter()
        .find(|f| f.name == ident)
    {
        if let Some(return_expr) = extract_single_return_expr(&content, &func) {
            // A method body refers to its receiver/`self`, which call sites spell differently;
            // substituting it is not supported, so methods are not inlined textually.
            if func.receiver_param.is_some() || content[..func.name_start].trim_end().ends_with('.')
            {
                return Err(format!(
                    "'{ident}' is a method; inline it with a language server refactoring"
                ));
            }
            let mut plan = RefactorPlan {
                title: format!("Inline function '{ident}'"),
                ..Default::default()
            };
            let mut inlined_any = false;
            let mut remaining_refs = 0usize;
            for file in snapshot
                .files
                .iter()
                .filter(|f| languages_compatible(Language::from_path(f), lang))
            {
                let Some(text) = (snapshot.read)(file) else {
                    continue;
                };
                if !text.contains(&ident) {
                    continue;
                }
                let decl_skip = (file == rel_path).then_some(func.name_start);
                let sites: Vec<CallSite> = find_call_sites(&text, &ident, lang, decl_skip)
                    .into_iter()
                    // `other.Name()` is a different (method) symbol with the same name.
                    .filter(|site| member_qualifier(&text, site.name_start, lang).is_none())
                    .filter(|site| site.args.len() == func.params.len())
                    .collect();
                // References that are not inlinable calls (the function used as a value,
                // calls with a different arity) keep the declaration alive.
                let all_refs = find_code_ident_occurrences(&text, &ident, lang, 0, text.len())
                    .into_iter()
                    .filter(|(st, _)| decl_skip != Some(*st))
                    .count();
                remaining_refs += all_refs.saturating_sub(sites.len());
                for site in sites {
                    // Substitute all parameters at once (sequential replacement would turn
                    // `f(b, a)` with body `a - b` into `a - a`) and parenthesize compound
                    // arguments (`f(x + 1)` with body `a * 2` must give `(x + 1) * 2`).
                    let substitutions: Vec<(String, String)> = func
                        .params
                        .iter()
                        .zip(site.args.iter())
                        .map(|(param, arg)| {
                            let pname = param.name.trim_start_matches("mut ").trim().to_string();
                            let arg = arg.trim();
                            let arg = if is_atomic_expr(arg) {
                                arg.to_string()
                            } else {
                                format!("({arg})")
                            };
                            (pname, arg)
                        })
                        .collect();
                    let inlined = substitute_idents(&return_expr, &substitutions, lang);
                    let wrapped = if is_atomic_expr(&inlined) {
                        inlined
                    } else {
                        format!("({inlined})")
                    };
                    plan.edits.push(make_edit(
                        file,
                        &text,
                        site.name_start,
                        site.args_end + 1,
                        wrapped,
                        ReferenceKind::Usage,
                    ));
                    inlined_any = true;
                }
            }
            if inlined_any && remaining_refs > 0 {
                plan.conflicts.push(RefactorConflict {
                    severity: ConflictSeverity::Warning,
                    rel_path: rel_path.to_string(),
                    line: line_info_at(&content, func.name_start).0,
                    message: format!(
                        "'{ident}' is still referenced {remaining_refs} time(s) (not as a simple \
                         call); the declaration is kept"
                    ),
                });
                plan.edits = sort_and_dedup_edits(plan.edits);
                return Ok(plan);
            }
            if inlined_any {
                let header_ls = content[..func.name_start]
                    .rfind('\n')
                    .map(|i| i + 1)
                    .unwrap_or(0);
                let mut decl_end = func.body_end;
                while decl_end < content.len() && content.as_bytes()[decl_end] == b'\n' {
                    decl_end += 1;
                }
                plan.edits.push(make_edit(
                    rel_path,
                    &content,
                    header_ls,
                    decl_end,
                    String::new(),
                    ReferenceKind::Declaration,
                ));
                plan.edits = sort_and_dedup_edits(plan.edits);
                return Ok(plan);
            }
        }
    }

    // Case B: Inline local variable or constant!
    let (scope_start, scope_end) = find_enclosing_function(&content, offset, lang)
        .map(|f| (f.body_start, f.body_end))
        .unwrap_or((0, content.len()));

    let (decl_line_start, decl_line_end, init_expr) =
        find_var_declaration(&content, &ident, scope_start, scope_end, lang).ok_or_else(|| {
            format!("cannot find initializer declaration for '{ident}' to inline")
        })?;

    let mut plan = RefactorPlan {
        title: format!("Inline '{ident}'"),
        ..Default::default()
    };

    let wrapped = if !is_atomic_expr(&init_expr) {
        format!("({init_expr})")
    } else {
        init_expr.clone()
    };

    let occs = find_code_ident_occurrences(&content, &ident, lang, scope_start, scope_end);
    let mut usage_count = 0usize;
    for (s, e) in occs {
        if s >= decl_line_start && e <= decl_line_end {
            continue;
        }
        if is_member_access(&content, s, lang) {
            continue;
        }
        // Detect reassignment conflict (`x = ...`, `x += ...`).
        let after = content[e..].trim_start();
        if (after.starts_with('=') && !after.starts_with("=="))
            || after.starts_with("+=")
            || after.starts_with("-=")
            || after.starts_with("++")
            || after.starts_with("--")
        {
            let (line, _, _) = line_info_at(&content, s);
            plan.conflicts.push(RefactorConflict {
                severity: ConflictSeverity::Warning,
                rel_path: rel_path.to_string(),
                line,
                message: format!(
                    "'{ident}' is reassigned at line {line}; inlining may change behavior"
                ),
            });
            continue;
        }
        plan.edits.push(make_edit(
            rel_path,
            &content,
            s,
            e,
            wrapped.clone(),
            ReferenceKind::Usage,
        ));
        usage_count += 1;
    }

    if usage_count == 0 {
        return Err(format!("no usages of '{ident}' found to inline"));
    }

    // Remove the declaration line if no reassignment conflicts exist.
    if plan.conflicts.is_empty() {
        plan.edits.push(make_edit(
            rel_path,
            &content,
            decl_line_start,
            decl_line_end,
            String::new(),
            ReferenceKind::Declaration,
        ));
    }
    plan.edits = sort_and_dedup_edits(plan.edits);
    Ok(plan)
}

fn extract_single_return_expr(src: &str, func: &ParsedSignature) -> Option<String> {
    let inner = if func.lang == Language::Python {
        src[func.body_start + 1..func.body_end].trim()
    } else {
        src[func.body_start + 1..func.body_end.saturating_sub(1)].trim()
    };
    if inner.contains('\n') {
        return None;
    }
    let expr = inner
        .strip_prefix("return ")
        .unwrap_or(inner)
        .trim()
        .trim_end_matches(';')
        .trim();
    (!expr.is_empty()).then(|| expr.to_string())
}

fn find_var_declaration(
    src: &str,
    ident: &str,
    scope_start: usize,
    scope_end: usize,
    lang: Language,
) -> Option<(usize, usize, String)> {
    let mut pos = scope_start;
    for line in src[scope_start..scope_end].split_inclusive('\n') {
        let ls = pos;
        let le = pos + line.len();
        pos = le;
        let t = line.trim();
        let rhs = match lang {
            Language::Go => t
                .strip_prefix(&format!("{ident} :="))
                .or_else(|| t.strip_prefix(&format!("const {ident} =")))
                .or_else(|| t.strip_prefix(&format!("var {ident} ="))),
            Language::Rust => t
                .strip_prefix(&format!("let {ident} ="))
                .or_else(|| t.strip_prefix(&format!("let mut {ident} =")))
                .or_else(|| {
                    t.strip_prefix(&format!("const {ident}:"))
                        .and_then(|r| r.split_once('=').map(|(_, v)| v))
                }),
            Language::TypeScript | Language::JavaScript => t
                .strip_prefix(&format!("const {ident} ="))
                .or_else(|| t.strip_prefix(&format!("let {ident} =")))
                .or_else(|| t.strip_prefix(&format!("var {ident} =")))
                .or_else(|| {
                    t.strip_prefix(&format!("const {ident}:"))
                        .or_else(|| t.strip_prefix(&format!("let {ident}:")))
                        .and_then(|r| r.split_once('=').map(|(_, v)| v))
                }),
            Language::Php => t
                .strip_prefix(&format!("{ident} ="))
                .or_else(|| t.strip_prefix(&format!("const {ident} =")))
                .or_else(|| t.strip_prefix(&format!("private const {ident} ="))),
            Language::Python => t.strip_prefix(&format!("{ident} =")).or_else(|| {
                t.strip_prefix(&format!("{ident}:"))
                    .and_then(|r| r.split_once('=').map(|(_, v)| v))
            }),
            Language::Java => {
                if let Some((lhs, val)) = t.split_once('=') {
                    if lhs.split_whitespace().last() == Some(ident) && !val.starts_with('=') {
                        Some(val)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(expr) = rhs {
            let clean = expr.trim().trim_end_matches(';').trim().to_string();
            if !clean.is_empty() {
                return Some((ls, le, clean));
            }
        }
    }
    None
}

/// Replaces every whole-identifier occurrence of each `from` in one pass, so a replacement
/// text is never itself rewritten by a later substitution.
fn substitute_idents(expr: &str, subs: &[(String, String)], lang: Language) -> String {
    let mut hits: Vec<(usize, usize, &str)> = Vec::new();
    for (from, to) in subs {
        for (s, e) in find_code_ident_occurrences(expr, from, lang, 0, expr.len()) {
            hits.push((s, e, to.as_str()));
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    let mut out = expr.to_string();
    for (s, e, to) in hits {
        out.replace_range(s..e, to);
    }
    out
}

/// Expressions that never need parentheses when substituted into another expression:
/// identifiers, member chains, calls, indexing, literals, and already-parenthesized text.
fn is_atomic_expr(expr: &str) -> bool {
    let t = expr.trim();
    if t.is_empty() {
        return true;
    }
    let bytes = t.as_bytes();
    // Fully wrapped in one pair of parens / quotes.
    if (bytes[0] == b'(' && matching_close(t, 0) == Some(t.len() - 1))
        || (t.len() >= 2
            && matches!(bytes[0], b'"' | b'\'' | b'`')
            && bytes[t.len() - 1] == bytes[0]
            && !t[1..t.len() - 1].contains(bytes[0] as char))
    {
        return true;
    }
    // Identifier/member/call/index chain with no top-level operators or spaces.
    let mut depth = 0i32;
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ if depth > 0 => {}
            b'.' | b'_' | b'$' => {}
            b'-' if i == 0 => {}
            b if b.is_ascii_alphanumeric() || *b >= 0x80 => {}
            b':' if bytes.get(i + 1) == Some(&b':') || (i > 0 && bytes[i - 1] == b':') => {}
            _ => return false,
        }
    }
    depth == 0 && !t.starts_with('-')
}

fn matching_close(t: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, b) in t.bytes().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn replace_whole_ident(expr: &str, from: &str, to: &str, lang: Language) -> String {
    let occs = find_code_ident_occurrences(expr, from, lang, 0, expr.len());
    let mut out = expr.to_string();
    for (s, e) in occs.into_iter().rev() {
        out.replace_range(s..e, to);
    }
    out
}

// ========================================================================================
// 10. Safe Delete (`Alt+Delete`) — Symbol & File(s)
// ========================================================================================

pub fn plan_safe_delete_symbol(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    offset: usize,
) -> Result<RefactorPlan, String> {
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let lang = Language::from_path(rel_path);
    let (ident, sym_start, _sym_end) =
        identifier_at(&content, offset, lang).ok_or("place caret on a symbol to safely delete")?;

    // Find full declaration range in current file (function, type, or single declaration line).
    let mask = build_code_mask(&content, lang);
    let (decl_start, decl_end) = if let Some(func) =
        scan_functions(&content, &mask, lang).into_iter().find(|f| {
            f.name == ident
                && sym_start >= f.name_start.saturating_sub(2)
                && sym_start <= f.name_end + 2
        }) {
        let ls = content[..func.name_start]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let mut end = func.body_end;
        if content.as_bytes().get(end) == Some(&b'\n') {
            end += 1;
        }
        (ls, end)
    } else if let Some(tb) =
        find_enclosing_type_block(&content, offset, lang).filter(|t| t.name == ident)
    {
        let mut end = tb.body_end;
        if content.as_bytes().get(end) == Some(&b'\n') {
            end += 1;
        }
        (tb.header_line_start, end)
    } else {
        let ls = content[..sym_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let le = content[sym_start..]
            .find('\n')
            .map(|i| sym_start + i + 1)
            .unwrap_or(content.len());
        (ls, le)
    };

    let mut plan = RefactorPlan {
        title: format!("Safe Delete '{ident}'"),
        ..Default::default()
    };

    // Scan workspace for unsafe usages outside [decl_start..decl_end].
    for file in snapshot
        .files
        .iter()
        .filter(|f| languages_compatible(Language::from_path(f), lang))
    {
        let Some(text) = (snapshot.read)(file) else {
            continue;
        };
        if !text.contains(&ident) {
            continue;
        }
        for (s, e) in find_code_ident_occurrences(&text, &ident, lang, 0, text.len()) {
            if file == rel_path && s >= decl_start && e <= decl_end {
                continue;
            }
            let (line, _, line_text) = line_info_at(&text, s);
            plan.conflicts.push(RefactorConflict {
                severity: ConflictSeverity::Error,
                rel_path: file.clone(),
                line,
                message: format!("Unsafe usage of '{ident}': {}", line_text.trim()),
            });
        }
    }

    plan.edits.push(make_edit(
        rel_path,
        &content,
        decl_start,
        decl_end,
        String::new(),
        ReferenceKind::Declaration,
    ));

    Ok(plan)
}

pub fn plan_safe_delete_files(
    snapshot: &ProjectSnapshot<'_>,
    target_rels: &[String],
) -> RefactorPlan {
    let mut plan = RefactorPlan {
        title: format!("Safe Delete {} file(s)", target_rels.len()),
        deleted_files: target_rels.to_vec(),
        ..Default::default()
    };
    for target in target_rels {
        let stem = super::stem_of(target);
        if stem.len() < 2 {
            continue;
        }
        for file in snapshot.files {
            if target_rels
                .iter()
                .any(|t| file == t || file.starts_with(&format!("{t}/")))
            {
                continue;
            }
            let Some(text) = (snapshot.read)(file) else {
                continue;
            };
            if !text.contains(stem) {
                continue;
            }
            for (idx, line) in text.lines().enumerate() {
                if line.contains(stem)
                    && (line.contains("import")
                        || line.contains("require")
                        || line.contains("use ")
                        || line.contains("mod ")
                        || line.contains("from ")
                        || line.contains("include"))
                {
                    plan.conflicts.push(RefactorConflict {
                        severity: ConflictSeverity::Error,
                        rel_path: file.clone(),
                        line: idx as u32 + 1,
                        message: format!(
                            "File '{target}' appears to be referenced: {}",
                            line.trim()
                        ),
                    });
                }
            }
        }
    }
    plan
}

// ========================================================================================
// 11. Move Symbol (`F6`) & 12. Copy File / Class (`F5`)
// ========================================================================================

pub fn plan_move_symbol(
    snapshot: &ProjectSnapshot<'_>,
    src_rel: &str,
    offset: usize,
    target_rel: &str,
) -> Result<RefactorPlan, String> {
    let target_rel = target_rel.trim().trim_start_matches('/');
    if target_rel.is_empty() || target_rel == src_rel {
        return Err("provide a different target file path".into());
    }
    let content = (snapshot.read)(src_rel).ok_or_else(|| format!("cannot read {src_rel}"))?;
    let lang = Language::from_path(src_rel);
    let mask = build_code_mask(&content, lang);

    // Find declaration to move (function or type block).
    let (sym_name, decl_start, decl_end) =
        if let Some(f) = parse_signature_at(&content, src_rel, offset) {
            let ls = content[..f.name_start]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let mut end = f.body_end;
            if content.as_bytes().get(end) == Some(&b'\n') {
                end += 1;
            }
            (f.name, ls, end)
        } else if let Some(tb) = find_enclosing_type_block(&content, offset, lang) {
            let mut end = tb.body_end;
            if content.as_bytes().get(end) == Some(&b'\n') {
                end += 1;
            }
            (tb.name, tb.header_line_start, end)
        } else {
            let _ = mask;
            return Err("place caret on a function, struct, or class to move".into());
        };

    let moved_code = content[decl_start..decl_end].to_string();
    let mut plan = RefactorPlan {
        title: format!("Move '{sym_name}' to '{target_rel}'"),
        ..Default::default()
    };

    // Delete from source file.
    plan.edits.push(make_edit(
        src_rel,
        &content,
        decl_start,
        decl_end,
        String::new(),
        ReferenceKind::Declaration,
    ));

    // Append to existing target file or create a new one.
    if let Some(target_text) = (snapshot.read)(target_rel) {
        let end_pos = target_text.len();
        let sep = if target_text.ends_with("\n\n") || target_text.is_empty() {
            ""
        } else if target_text.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        plan.edits.push(make_edit(
            target_rel,
            &target_text,
            end_pos,
            end_pos,
            format!("{sep}{moved_code}"),
            ReferenceKind::Declaration,
        ));
    } else {
        let header = match lang {
            Language::Go => {
                let pkg = content
                    .lines()
                    .find(|l| l.trim_start().starts_with("package "))
                    .unwrap_or("package main");
                format!("{pkg}\n\n")
            }
            Language::Php => "<?php\n\ndeclare(strict_types=1);\n\n".to_string(),
            _ => String::new(),
        };
        plan.created_files.push(CreatedFile {
            rel_path: target_rel.to_string(),
            content: format!("{header}{moved_code}"),
        });
    }

    // If source file still uses `sym_name`, add an import for TS/JS/Python.
    let remaining_uses = find_code_ident_occurrences(&content, &sym_name, lang, 0, decl_start)
        .len()
        + find_code_ident_occurrences(&content, &sym_name, lang, decl_end, content.len()).len();
    if remaining_uses > 0 {
        match lang {
            Language::TypeScript | Language::JavaScript => {
                let rel_spec = super::relative_spec(
                    super::dir_of(src_rel),
                    &super::join(super::dir_of(target_rel), super::stem_of(target_rel)),
                );
                let imp = format!("import {{ {sym_name} }} from '{rel_spec}';\n");
                plan.edits.push(make_edit(
                    src_rel,
                    &content,
                    0,
                    0,
                    imp,
                    ReferenceKind::Import,
                ));
            }
            Language::Python => {
                let mod_path = target_rel.trim_end_matches(".py").replace('/', ".");
                let imp = format!("from {mod_path} import {sym_name}\n");
                plan.edits.push(make_edit(
                    src_rel,
                    &content,
                    0,
                    0,
                    imp,
                    ReferenceKind::Import,
                ));
            }
            _ => {
                plan.notes.push(format!(
                    "'{sym_name}' is still referenced in '{src_rel}' ({remaining_uses} time(s)); verify imports/visibility."
                ));
            }
        }
    }

    plan.edits = sort_and_dedup_edits(plan.edits);
    Ok(plan)
}

pub fn plan_copy_file_or_class(
    snapshot: &ProjectSnapshot<'_>,
    src_rel: &str,
    target_rel: &str,
    new_primary_name: Option<&str>,
) -> Result<RefactorPlan, String> {
    let target_rel = target_rel.trim().trim_start_matches('/');
    if target_rel.is_empty() || target_rel == src_rel {
        return Err("provide a different destination path".into());
    }
    let content = (snapshot.read)(src_rel).ok_or_else(|| format!("cannot read {src_rel}"))?;
    let lang = Language::from_path(src_rel);
    let old_stem = super::stem_of(src_rel);
    let new_stem = new_primary_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| super::stem_of(target_rel));

    let copied = if old_stem != new_stem
        && matches!(
            lang,
            Language::Php
                | Language::Java
                | Language::TypeScript
                | Language::JavaScript
                | Language::Python
                | Language::Rust
                | Language::Go
        ) {
        replace_whole_ident(&content, old_stem, new_stem, lang)
    } else {
        content
    };

    Ok(RefactorPlan {
        title: format!("Copy '{src_rel}' to '{target_rel}'"),
        created_files: vec![CreatedFile {
            rel_path: target_rel.to_string(),
            content: copied,
        }],
        ..Default::default()
    })
}

// ========================================================================================
// 13. Invert Boolean, 14. Introduce Parameter Object, 15. Encapsulate Fields,
// 16. Pull Up / Push Down, 17. Unwrap Statement, 18. Quick Intentions
// ========================================================================================

/// The other boolean literal, if `word` is one in `lang`. PHP literals are case-insensitive and
/// keep their spelling: `TRUE` becomes `FALSE`.
fn inverted_bool_literal(word: &str, lang: Language) -> Option<String> {
    let other = match lang {
        Language::Python => match word {
            "True" => "False",
            "False" => "True",
            _ => return None,
        },
        Language::Php if word.eq_ignore_ascii_case("true") => "false",
        Language::Php if word.eq_ignore_ascii_case("false") => "true",
        Language::Go
        | Language::Rust
        | Language::TypeScript
        | Language::JavaScript
        | Language::Java => match word {
            "true" => "false",
            "false" => "true",
            _ => return None,
        },
        _ => return None,
    };
    Some(if word.bytes().all(|b| b.is_ascii_uppercase()) {
        other.to_ascii_uppercase()
    } else if word.starts_with(|c: char| c.is_ascii_uppercase()) {
        other[..1].to_ascii_uppercase() + &other[1..]
    } else {
        other.to_string()
    })
}

/// Inverts the boolean construct *at the caret*: a `true`/`false` literal, a comparison
/// operator (`==` ↔ `!=`, `<` ↔ `>=`, ...), or the operand the identifier at the caret belongs
/// to (`cfg.enabled` ↔ `!cfg.enabled`).
/// `&&`/`||` are not flipped on their own: that is not an inversion without negating both
/// operands (De Morgan), so no action is offered there.
pub fn plan_invert_boolean(content: &str, rel_path: &str, offset: usize) -> Option<RefactorPlan> {
    let lang = Language::from_path(rel_path);
    let mut pos = offset.min(content.len());
    while pos > 0 && !content.is_char_boundary(pos) {
        pos -= 1;
    }
    let ls = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let le = content[pos..]
        .find('\n')
        .map(|i| pos + i)
        .unwrap_or(content.len());
    let line = &content[ls..le];
    let mask = build_code_mask(content, lang);

    // Words in strings and comments are not code to negate.
    let code_ident = identifier_at(content, pos, lang).filter(|&(_, s, _)| is_code_at(&mask, s));

    // Boolean literal: the whole word at the caret must be the literal (`isTrueValue` contains
    // "True" but is not a literal). Literals are keywords, which `identifier_at` skips.
    let literal = word_at(content, pos, lang).filter(|&(s, e)| {
        is_code_at(&mask, s) && stands_alone(content.as_bytes(), &mask, s, e, lang)
    });
    if let Some((s, e)) = literal {
        let word = &content[s..e];
        if let Some(b) = inverted_bool_literal(word, lang) {
            return Some(RefactorPlan {
                title: format!("Invert Boolean '{word}' → '{b}'"),
                edits: vec![make_edit(
                    rel_path,
                    content,
                    s,
                    e,
                    b.to_string(),
                    ReferenceKind::Usage,
                )],
                ..Default::default()
            });
        }
    }

    // Comparison operator touching the caret (in code, not in a string or comment).
    for (op, inv) in [
        ("===", "!=="),
        ("!==", "==="),
        ("==", "!="),
        ("!=", "=="),
        ("<=", ">"),
        (">=", "<"),
        (" < ", " >= "),
        (" > ", " <= "),
    ] {
        for (rel, _) in line.match_indices(op) {
            let s = ls + rel;
            let e = s + op.len();
            let at_caret = pos >= s && pos <= e;
            // `==` inside `===`/`!==`, `<=` inside `<=>` etc. are handled by the longer entry.
            let part_of_longer = matches!(content.as_bytes().get(e), Some(b'=') | Some(b'>'))
                || (s > 0 && matches!(content.as_bytes()[s - 1], b'=' | b'!' | b'<' | b'>'));
            if at_caret && !part_of_longer && mask.get(s).copied().unwrap_or(false) {
                return Some(RefactorPlan {
                    title: format!("Invert comparison '{}' → '{}'", op.trim(), inv.trim()),
                    edits: vec![make_edit(
                        rel_path,
                        content,
                        s,
                        e,
                        inv.to_string(),
                        ReferenceKind::Usage,
                    )],
                    ..Default::default()
                });
            }
        }
    }

    // Negate the operand the identifier under the caret belongs to (`x` <-> `!x`, Python
    // `x` <-> `not x`): the whole `cfg.enabled`, never just `enabled` (issue #19).
    let (_, s, e) = code_ident?;
    let (start, end) = boolean_operand_span(content, &mask, s, e, lang)?;
    let b = content.as_bytes();

    // Already negated (`!x.ok`, `!(x.ok)`, `not x.ok`): drop the negation.
    if let Some((neg, gs, ge)) = existing_negation(b, &mask, start, end, lang) {
        return Some(RefactorPlan {
            title: format!("Invert Boolean '{}'", operand_label(&content[neg..ge])),
            edits: vec![make_edit(
                rel_path,
                content,
                neg,
                ge,
                content[gs..ge].to_string(),
                ReferenceKind::Usage,
            )],
            ..Default::default()
        });
    }

    let text = &content[start..end];
    let new_text = if lang != Language::Python {
        format!("!{text}")
    } else {
        // `not` binds looser than comparisons and arithmetic: `not a.b == c` would negate
        // the comparison and `c == not a.b` does not parse.
        let negated = if python_not_fits(b, &mask, start, end, lang) {
            format!("not {text}")
        } else {
            format!("(not {text})")
        };
        // `if(x).ok` -> `if not (x).ok`, not `ifnot (x).ok`.
        let glued = start > 0 && is_ident_byte(b[start - 1], lang);
        if glued {
            format!(" {negated}")
        } else {
            negated
        }
    };
    Some(RefactorPlan {
        title: format!("Invert Boolean '{}'", operand_label(text)),
        edits: vec![make_edit(
            rel_path,
            content,
            start,
            end,
            new_text,
            ReferenceKind::Usage,
        )],
        ..Default::default()
    })
}

/// The operand as shown in the action title: whitespace collapsed, long chains shortened.
fn operand_label(text: &str) -> String {
    const MAX_CHARS: usize = 40;
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_CHARS {
        return compact;
    }
    let mut short: String = compact.chars().take(MAX_CHARS - 1).collect();
    short.push('…');
    short
}

pub fn plan_introduce_parameter_object(
    content: &str,
    rel_path: &str,
    offset: usize,
    object_name: &str,
) -> Result<RefactorPlan, String> {
    let sig = parse_signature_at(content, rel_path, offset)
        .ok_or("place caret on a function declaration with parameters")?;
    let obj = object_name.trim();
    if obj.is_empty() {
        return Err("parameter object name cannot be empty".into());
    }
    let lang = sig.lang;
    let data_params: Vec<&SignatureParam> = sig
        .params
        .iter()
        .filter(|p| {
            !matches!(
                p.name.as_str(),
                "self" | "&self" | "&mut self" | "mut self" | "cls"
            )
        })
        .collect();
    if data_params.is_empty() {
        return Err("function has no parameters to wrap".into());
    }

    let header_ls = content[..sig.name_start]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let unit = indent_unit(lang);
    let (param_var, struct_decl, new_param_list) = match lang {
        Language::Go => {
            let mut fields = String::new();
            for p in &data_params {
                let fname = capitalize(&p.name);
                let ty = if p.param_type.is_empty() {
                    "any"
                } else {
                    &p.param_type
                };
                fields.push_str(&format!("{unit}{fname} {ty}\n"));
            }
            (
                "params".to_string(),
                format!("type {obj} struct {{\n{fields}}}\n\n"),
                format!("params {obj}"),
            )
        }
        Language::Rust => {
            let mut fields = String::new();
            for p in &data_params {
                let n = p.name.trim_start_matches("mut ").trim();
                let ty = if p.param_type.is_empty() {
                    "_"
                } else {
                    &p.param_type
                };
                fields.push_str(&format!("{unit}pub {n}: {ty},\n"));
            }
            let has_self = sig
                .params
                .first()
                .filter(|p| p.name.contains("self"))
                .map(|p| format!("{}, ", p.name))
                .unwrap_or_default();
            (
                "params".to_string(),
                format!("pub struct {obj} {{\n{fields}}}\n\n"),
                format!("{has_self}params: {obj}"),
            )
        }
        Language::TypeScript | Language::JavaScript => {
            let mut fields = String::new();
            for p in &data_params {
                let ty = if p.param_type.is_empty() {
                    "any"
                } else {
                    &p.param_type
                };
                fields.push_str(&format!("{unit}{}: {ty};\n", p.name));
            }
            let decl = if lang == Language::TypeScript {
                format!("export interface {obj} {{\n{fields}}}\n\n")
            } else {
                String::new()
            };
            let plist = if lang == Language::TypeScript {
                format!("params: {obj}")
            } else {
                "params".to_string()
            };
            ("params".to_string(), decl, plist)
        }
        Language::Php => {
            let mut props = Vec::new();
            for p in &data_params {
                let ty = if p.param_type.is_empty() {
                    String::new()
                } else {
                    format!("{} ", p.param_type)
                };
                props.push(format!("{unit}{unit}public {ty}{},", p.name));
            }
            let decl = format!("final readonly class {obj}\n{{\n{unit}public function __construct(\n{}\n{unit}) {{}}\n}}\n\n", props.join("\n"));
            ("$params".to_string(), decl, format!("{obj} $params"))
        }
        Language::Python => {
            let mut fields = String::new();
            for p in &data_params {
                let ty = if p.param_type.is_empty() {
                    "object"
                } else {
                    &p.param_type
                };
                fields.push_str(&format!("{unit}{}: {ty}\n", p.name));
            }
            let has_self = sig
                .params
                .first()
                .filter(|p| p.name == "self")
                .map(|_| "self, ")
                .unwrap_or("");
            (
                "params".to_string(),
                format!("@dataclass\nclass {obj}:\n{fields}\n"),
                format!("{has_self}params: {obj}"),
            )
        }
        Language::Java => {
            let fields = data_params
                .iter()
                .map(|p| {
                    let ty = if p.param_type.is_empty() {
                        "Object"
                    } else {
                        &p.param_type
                    };
                    format!("{ty} {}", p.name)
                })
                .collect::<Vec<_>>()
                .join(", ");
            (
                "params".to_string(),
                format!("public record {obj}({fields}) {{}}\n\n"),
                format!("{obj} params"),
            )
        }
        _ => return Err("Introduce Parameter Object is not supported for this language".into()),
    };

    let mut edits = Vec::new();
    if !struct_decl.is_empty() {
        edits.push(make_edit(
            rel_path,
            content,
            header_ls,
            header_ls,
            struct_decl,
            ReferenceKind::Declaration,
        ));
    }
    edits.push(make_edit(
        rel_path,
        content,
        sig.params_start,
        sig.params_end,
        new_param_list,
        ReferenceKind::Declaration,
    ));

    // Rewrite parameter usages inside function body to `params.field` / `$params->field`.
    for p in data_params {
        let clean = p.name.trim_start_matches("mut ").trim();
        let access = match lang {
            Language::Go => format!("{param_var}.{}", capitalize(clean)),
            Language::Php => format!("{param_var}->{}", clean.trim_start_matches('$')),
            Language::Java => format!("{param_var}.{clean}()"),
            _ => format!("{param_var}.{clean}"),
        };
        for (s, e) in
            find_code_ident_occurrences(content, clean, lang, sig.body_start, sig.body_end)
        {
            if is_member_access(content, s, lang) {
                continue;
            }
            edits.push(make_edit(
                rel_path,
                content,
                s,
                e,
                access.clone(),
                ReferenceKind::Usage,
            ));
        }
    }

    Ok(RefactorPlan {
        title: format!("Introduce Parameter Object '{obj}' for '{}'", sig.name),
        edits: sort_and_dedup_edits(edits),
        ..Default::default()
    })
}

pub fn plan_encapsulate_field(
    content: &str,
    rel_path: &str,
    offset: usize,
) -> Option<RefactorPlan> {
    let lang = Language::from_path(rel_path);
    let tb = find_enclosing_type_block(content, offset, lang)?;
    let (raw_ident, _, _) = identifier_at(content, offset, lang)?;
    let field = raw_ident.trim_start_matches('$').to_string();
    let cap = capitalize(&field);
    let pos = offset.min(content.len());
    let ls = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let le = content[pos..]
        .find('\n')
        .map(|i| pos + i)
        .unwrap_or(content.len());
    let line = content[ls..le].trim();
    // Skip method declaration lines.
    if line.contains('(') && !line.contains('=') {
        return None;
    }

    let ind = format!(
        "{}{}",
        line_indent(content, tb.header_line_start),
        indent_unit(lang)
    );
    let unit = indent_unit(lang);
    let (insert_pos, methods) = match lang {
        Language::Go => {
            let recv = tb.name.chars().next().unwrap_or('s').to_ascii_lowercase();
            let ty = line.split_whitespace().nth(1).unwrap_or("any");
            let code = format!(
                "\n\nfunc ({recv} *{}) Get{cap}() {ty} {{\n\treturn {recv}.{field}\n}}\n\nfunc ({recv} *{}) Set{cap}(v {ty}) {{\n\t{recv}.{field} = v\n}}",
                tb.name, tb.name
            );
            (tb.body_end, code)
        }
        Language::Rust => {
            let ty = line
                .split_once(':')
                .map(|(_, r)| r.trim().trim_end_matches(','))
                .unwrap_or("_");
            let code = format!(
                "\n\nimpl {} {{\n{unit}pub fn {field}(&self) -> &{ty} {{\n{unit}{unit}&self.{field}\n{unit}}}\n\n{unit}pub fn set_{field}(&mut self, value: {ty}) {{\n{unit}{unit}self.{field} = value;\n{unit}}}\n}}",
                tb.name
            );
            (tb.body_end, code)
        }
        Language::TypeScript | Language::JavaScript => {
            let ty = line
                .split_once(':')
                .map(|(_, r)| {
                    r.split('=')
                        .next()
                        .unwrap_or(r)
                        .trim()
                        .trim_end_matches(';')
                })
                .unwrap_or("any");
            let code = if lang == Language::TypeScript {
                format!(
                    "\n\n{ind}get{cap}(): {ty} {{\n{ind}{unit}return this.{field};\n{ind}}}\n\n{ind}set{cap}(value: {ty}): void {{\n{ind}{unit}this.{field} = value;\n{ind}}}"
                )
            } else {
                format!(
                    "\n\n{ind}get{cap}() {{\n{ind}{unit}return this.{field};\n{ind}}}\n\n{ind}set{cap}(value) {{\n{ind}{unit}this.{field} = value;\n{ind}}}"
                )
            };
            (tb.body_end.saturating_sub(1), code)
        }
        Language::Php => {
            let code = format!(
                "\n\n{ind}public function get{cap}()\n{ind}{{\n{ind}{unit}return $this->{field};\n{ind}}}\n\n{ind}public function set{cap}($value): void\n{ind}{{\n{ind}{unit}$this->{field} = $value;\n{ind}}}"
            );
            (tb.body_end.saturating_sub(1), code)
        }
        Language::Python => {
            let code = format!(
                "\n{ind}@property\n{ind}def {field}(self):\n{ind}{unit}return self._{field}\n\n{ind}@{field}.setter\n{ind}def {field}(self, value):\n{ind}{unit}self._{field} = value\n"
            );
            (tb.body_end, code)
        }
        Language::Java => {
            let words: Vec<&str> = line
                .trim_end_matches(';')
                .split('=')
                .next()
                .unwrap_or(line)
                .split_whitespace()
                .collect();
            let ty = words.iter().rev().nth(1).copied().unwrap_or("Object");
            let code = format!(
                "\n\n{ind}public {ty} get{cap}() {{\n{ind}{unit}return this.{field};\n{ind}}}\n\n{ind}public void set{cap}({ty} value) {{\n{ind}{unit}this.{field} = value;\n{ind}}}"
            );
            (tb.body_end.saturating_sub(1), code)
        }
        _ => return None,
    };

    Some(RefactorPlan {
        title: format!("Encapsulate Field '{field}'"),
        edits: vec![make_edit(
            rel_path,
            content,
            insert_pos,
            insert_pos,
            methods,
            ReferenceKind::Declaration,
        )],
        ..Default::default()
    })
}

pub fn plan_pull_members_up(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    offset: usize,
) -> Result<RefactorPlan, String> {
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let lang = Language::from_path(rel_path);
    let func = parse_signature_at(&content, rel_path, offset)
        .ok_or("place caret inside a method to pull up")?;
    let tb = find_enclosing_type_block(&content, offset, lang)
        .ok_or("method must be inside a subclass")?;

    let header_end = content[tb.header_line_start..]
        .find('\n')
        .map(|i| tb.header_line_start + i)
        .unwrap_or(content.len());
    let header_line = &content[tb.header_line_start..header_end];
    let parent_name = extract_parent_type_name(header_line, lang)
        .ok_or_else(|| format!("no superclass/parent type found on '{}'", tb.name))?;

    let fn_ls = content[..func.name_start]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let member_text = content[fn_ls..func.body_end].to_string();

    for file in snapshot
        .files
        .iter()
        .filter(|f| languages_compatible(Language::from_path(f), lang))
    {
        let Some(text) = (snapshot.read)(file) else {
            continue;
        };
        let needle = format!("class {parent_name}");
        if let Some(p) = text.find(&needle) {
            if let Some(parent_tb) = find_enclosing_type_block(&text, p + 6, lang) {
                let insert_pos = if lang == Language::Python {
                    parent_tb.body_end
                } else {
                    parent_tb.body_end.saturating_sub(1)
                };
                let mut edits = vec![
                    make_edit(
                        rel_path,
                        &content,
                        fn_ls,
                        func.body_end,
                        String::new(),
                        ReferenceKind::Declaration,
                    ),
                    make_edit(
                        file,
                        &text,
                        insert_pos,
                        insert_pos,
                        format!("\n{member_text}\n"),
                        ReferenceKind::Declaration,
                    ),
                ];
                edits = sort_and_dedup_edits(edits);
                return Ok(RefactorPlan {
                    title: format!("Pull '{}' Up to '{parent_name}'", func.name),
                    edits,
                    ..Default::default()
                });
            }
        }
    }
    Err(format!(
        "parent class '{parent_name}' not found in workspace"
    ))
}

pub fn plan_push_members_down(
    snapshot: &ProjectSnapshot<'_>,
    rel_path: &str,
    offset: usize,
) -> Result<RefactorPlan, String> {
    let content = (snapshot.read)(rel_path).ok_or_else(|| format!("cannot read {rel_path}"))?;
    let lang = Language::from_path(rel_path);
    let func = parse_signature_at(&content, rel_path, offset)
        .ok_or("place caret inside a method to push down")?;
    let tb = find_enclosing_type_block(&content, offset, lang)
        .ok_or("method must be inside a parent class")?;

    let fn_ls = content[..func.name_start]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let member_text = content[fn_ls..func.body_end].to_string();

    let mut edits = Vec::new();
    let mut subclasses = Vec::new();
    for file in snapshot
        .files
        .iter()
        .filter(|f| languages_compatible(Language::from_path(f), lang))
    {
        let Some(text) = (snapshot.read)(file) else {
            continue;
        };
        if !text.contains(&tb.name) {
            continue;
        }
        let mut pos = 0usize;
        for line in text.split_inclusive('\n') {
            let ls = pos;
            pos += line.len();
            if extract_parent_type_name(line.trim(), lang).as_deref() == Some(tb.name.as_str()) {
                if let Some(sub_tb) = find_enclosing_type_block(&text, ls + 6, lang) {
                    let insert_pos = if lang == Language::Python {
                        sub_tb.body_end
                    } else {
                        sub_tb.body_end.saturating_sub(1)
                    };
                    edits.push(make_edit(
                        file,
                        &text,
                        insert_pos,
                        insert_pos,
                        format!("\n{member_text}\n"),
                        ReferenceKind::Declaration,
                    ));
                    subclasses.push(sub_tb.name);
                }
            }
        }
    }
    if subclasses.is_empty() {
        return Err(format!("no subclasses of '{}' found in workspace", tb.name));
    }
    edits.push(make_edit(
        rel_path,
        &content,
        fn_ls,
        func.body_end,
        String::new(),
        ReferenceKind::Declaration,
    ));
    Ok(RefactorPlan {
        title: format!("Push '{}' Down to {}", func.name, subclasses.join(", ")),
        edits: sort_and_dedup_edits(edits),
        ..Default::default()
    })
}

fn extract_parent_type_name(header: &str, lang: Language) -> Option<String> {
    match lang {
        Language::Python => {
            let open = header.find('(')?;
            let close = header[open..].find(')')? + open;
            let parent = header[open + 1..close].split(',').next()?.trim();
            (!parent.is_empty() && parent != "object").then(|| parent.to_string())
        }
        Language::TypeScript | Language::JavaScript | Language::Php | Language::Java => {
            let (_, after) = header.split_once(" extends ")?;
            let name: String = after
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            (!name.is_empty()).then_some(name)
        }
        _ => None,
    }
}

pub fn plan_unwrap_statement(content: &str, rel_path: &str, offset: usize) -> Option<RefactorPlan> {
    let lang = Language::from_path(rel_path);
    let mask = build_code_mask(content, lang);
    let pos = offset.min(content.len());
    if lang == Language::Python {
        return None;
    }
    // Walk backwards from `pos` to find the nearest enclosing control block (`if`/`for`/`while`/`try`).
    let bytes = content.as_bytes();
    let mut depth = 0i32;
    let mut open_brace = None;
    for i in (0..pos).rev() {
        if !mask[i] {
            continue;
        }
        if bytes[i] == b'}' {
            depth += 1;
        } else if bytes[i] == b'{' {
            if depth == 0 {
                open_brace = Some(i);
                break;
            }
            depth -= 1;
        }
    }
    let ob = open_brace?;
    let cb = matching_brace(content, &mask, ob, b'{', b'}')?;
    let header_ls = content[..ob].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let header_trim = content[header_ls..ob].trim();
    let is_unwrappable = header_trim.starts_with("if ")
        || header_trim.starts_with("if(")
        || header_trim.starts_with("for ")
        || header_trim.starts_with("for(")
        || header_trim.starts_with("foreach")
        || header_trim.starts_with("while ")
        || header_trim.starts_with("while(")
        || header_trim == "try"
        || header_trim == "else"
        || header_trim.is_empty();
    if !is_unwrappable {
        return None;
    }
    let outer_indent = line_indent(content, header_ls);
    let inner = content[ob + 1..cb].trim();
    let unwrapped = reindent_block(inner, outer_indent);
    Some(RefactorPlan {
        title: "Unwrap enclosing block statement".into(),
        edits: vec![make_edit(
            rel_path,
            content,
            header_ls,
            cb + 1,
            unwrapped,
            ReferenceKind::Usage,
        )],
        ..Default::default()
    })
}

/// Executes quick context refactorings / JetBrains intentions (`Alt+Enter`).
pub fn plan_quick_refactor(
    content: &str,
    rel_path: &str,
    sel_start: usize,
    sel_end: usize,
    action: RefactorActionId,
) -> Option<RefactorPlan> {
    let lang = Language::from_path(rel_path);
    let pos = sel_start.min(content.len());
    let ls = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let le = content[pos..]
        .find('\n')
        .map(|i| pos + i)
        .unwrap_or(content.len());
    let line = &content[ls..le];
    let _ = sel_end;

    match action {
        RefactorActionId::FlipBinaryExpression => {
            for (op, flipped) in [
                (" === ", " === "),
                (" !== ", " !== "),
                (" == ", " == "),
                (" != ", " != "),
                (" <= ", " >= "),
                (" >= ", " <= "),
                (" < ", " > "),
                (" > ", " < "),
                (" && ", " && "),
                (" || ", " || "),
            ] {
                if let Some(op_pos) = line.find(op) {
                    let before = &line[..op_pos];
                    let after = &line[op_pos + op.len()..];
                    // Isolate simple LHS and RHS around operator.
                    let lhs_start = before
                        .rfind(['(', '{', ';', ',', '=', ':'])
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    let lhs = before[lhs_start..].trim();
                    let rhs_end = after.find([')', '{', ';', ',', ':']).unwrap_or(after.len());
                    let rhs = after[..rhs_end].trim();
                    if lhs.is_empty() || rhs.is_empty() || lhs == rhs {
                        continue;
                    }
                    let abs_s = ls
                        + lhs_start
                        + (before[lhs_start..].len() - before[lhs_start..].trim_start().len());
                    let abs_e = ls + op_pos + op.len() + rhs_end
                        - (after[..rhs_end].len() - after[..rhs_end].trim_end().len());
                    return Some(RefactorPlan {
                        title: format!("Flip '{} {} {}'", lhs, op.trim(), rhs),
                        edits: vec![make_edit(
                            rel_path,
                            content,
                            abs_s,
                            abs_e,
                            format!("{rhs}{flipped}{lhs}"),
                            ReferenceKind::Usage,
                        )],
                        ..Default::default()
                    });
                }
            }
            None
        }
        RefactorActionId::InvertIf => {
            let trimmed = line.trim();
            if !(trimmed.starts_with("if ") || trimmed.starts_with("if(")) {
                return None;
            }
            let mask = build_code_mask(content, lang);
            let ob = find_code_byte(content, &mask, ls, b'{')?;
            let cb = matching_brace(content, &mask, ob, b'{', b'}')?;
            let after_cb = content[cb + 1..].trim_start();
            let else_body_rest = after_cb.strip_prefix("else")?.trim_start();
            if !else_body_rest.starts_with('{') {
                return None;
            }
            let else_ob = find_code_byte(content, &mask, cb + 1, b'{')?;
            let else_cb = matching_brace(content, &mask, else_ob, b'{', b'}')?;
            let cond_raw = content[ls..ob].trim().strip_prefix("if")?.trim();
            let inverted_cond = if cond_raw.starts_with('(') && cond_raw.ends_with(')') {
                let inner = &cond_raw[1..cond_raw.len() - 1];
                format!("(!({inner}))")
            } else if let Some(inner) = cond_raw.strip_prefix('!') {
                inner.to_string()
            } else {
                format!("!({cond_raw})")
            };
            let then_body = &content[ob..=cb];
            let else_body = &content[else_ob..=else_cb];
            let ind = line_indent(content, ls);
            let new_block = format!("{ind}if {inverted_cond} {else_body} else {then_body}");
            Some(RefactorPlan {
                title: "Invert 'if / else' branches".into(),
                edits: vec![make_edit(
                    rel_path,
                    content,
                    ls,
                    else_cb + 1,
                    new_block,
                    ReferenceKind::Usage,
                )],
                ..Default::default()
            })
        }
        RefactorActionId::ConvertIfToTernary => {
            if !matches!(
                lang,
                Language::TypeScript | Language::JavaScript | Language::Php | Language::Java
            ) {
                return None;
            }
            let trimmed = line.trim();
            if !(trimmed.starts_with("if ") || trimmed.starts_with("if(")) {
                return None;
            }
            let mask = build_code_mask(content, lang);
            let ob = find_code_byte(content, &mask, ls, b'{')?;
            let cb = matching_brace(content, &mask, ob, b'{', b'}')?;
            let after_cb = content[cb + 1..].trim_start();
            if !after_cb.starts_with("else") {
                return None;
            }
            let else_ob = find_code_byte(content, &mask, cb + 1, b'{')?;
            let else_cb = matching_brace(content, &mask, else_ob, b'{', b'}')?;
            let then_stmt = content[ob + 1..cb].trim();
            let else_stmt = content[else_ob + 1..else_cb].trim();
            let cond = content[ls..ob]
                .trim()
                .strip_prefix("if")?
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .trim();
            let ind = line_indent(content, ls);
            if let (Some(a), Some(b)) = (
                then_stmt.strip_prefix("return "),
                else_stmt.strip_prefix("return "),
            ) {
                let a = a.trim().trim_end_matches(';');
                let b = b.trim().trim_end_matches(';');
                let ternary = format!("{ind}return {cond} ? {a} : {b};");
                return Some(RefactorPlan {
                    title: "Convert 'if/else' to ternary return".into(),
                    edits: vec![make_edit(
                        rel_path,
                        content,
                        ls,
                        else_cb + 1,
                        ternary,
                        ReferenceKind::Usage,
                    )],
                    ..Default::default()
                });
            }
            None
        }
        RefactorActionId::ConvertArrowAndFunction => {
            if !matches!(lang, Language::TypeScript | Language::JavaScript) {
                return None;
            }
            let trimmed = line.trim();
            let ind = line_indent(content, ls);
            // `const foo = (a, b) => {` -> `function foo(a, b) {`
            if let Some(rest) = trimmed
                .strip_prefix("const ")
                .or_else(|| trimmed.strip_prefix("export const "))
            {
                let is_exp = trimmed.starts_with("export ");
                let (name, rhs) = rest.split_once('=')?;
                let name = name.trim();
                let rhs = rhs.trim();
                let (is_async, after_async) = match rhs.strip_prefix("async ") {
                    Some(r) => (true, r.trim()),
                    None => (false, rhs),
                };
                if after_async.starts_with('(') && after_async.contains("=>") {
                    let (params_ret, after_arrow) = after_async.split_once("=>")?;
                    let exp_s = if is_exp { "export " } else { "" };
                    let async_s = if is_async { "async " } else { "" };
                    let replaced = format!(
                        "{ind}{exp_s}{async_s}function {name}{} {}",
                        params_ret.trim(),
                        after_arrow.trim()
                    );
                    return Some(RefactorPlan {
                        title: format!("Convert arrow '{name}' to function declaration"),
                        edits: vec![make_edit(
                            rel_path,
                            content,
                            ls,
                            le,
                            replaced,
                            ReferenceKind::Declaration,
                        )],
                        ..Default::default()
                    });
                }
            }
            // `function foo(a, b) {` -> `const foo = (a, b) => {`
            if let Some(fn_pos) = find_kw_in_line(trimmed, "function ") {
                let prefix = trimmed[..fn_pos].trim();
                let after = trimmed[fn_pos + 9..].trim();
                let paren = after.find('(')?;
                let name = after[..paren].trim();
                let rest = &after[paren..];
                let brace = rest.rfind('{')?;
                let params_and_ret = rest[..brace].trim();
                let exp_s = if prefix.contains("export") {
                    "export "
                } else {
                    ""
                };
                let async_s = if prefix.contains("async") {
                    "async "
                } else {
                    ""
                };
                let replaced =
                    format!("{ind}{exp_s}const {name} = {async_s}{params_and_ret} => {{");
                return Some(RefactorPlan {
                    title: format!("Convert function '{name}' to arrow function"),
                    edits: vec![make_edit(
                        rel_path,
                        content,
                        ls,
                        le,
                        replaced,
                        ReferenceKind::Declaration,
                    )],
                    ..Default::default()
                });
            }
            None
        }
        RefactorActionId::SplitOrMergeDeclaration => {
            let trimmed = line.trim();
            let ind = line_indent(content, ls);
            match lang {
                Language::Go => {
                    if let Some((lhs, rhs)) = trimmed.split_once(":=") {
                        let lhs = lhs.trim();
                        let rhs = rhs.trim();
                        if !lhs.contains(',')
                            && lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        {
                            let split = format!("{ind}var {lhs} any\n{ind}{lhs} = {rhs}");
                            return Some(RefactorPlan {
                                title: format!("Split declaration & assignment of '{lhs}'"),
                                edits: vec![make_edit(
                                    rel_path,
                                    content,
                                    ls,
                                    le,
                                    split,
                                    ReferenceKind::Declaration,
                                )],
                                ..Default::default()
                            });
                        }
                    }
                    None
                }
                Language::Rust => {
                    if let Some(rest) = trimmed.strip_prefix("let ") {
                        let rest = rest.trim_end_matches(';');
                        let (lhs, rhs) = rest.split_once('=')?;
                        let lhs = lhs.trim();
                        let rhs = rhs.trim();
                        let name = lhs
                            .split(':')
                            .next()?
                            .trim()
                            .trim_start_matches("mut ")
                            .trim();
                        let split = format!("{ind}let {lhs};\n{ind}{name} = {rhs};");
                        return Some(RefactorPlan {
                            title: format!("Split declaration & assignment of '{name}'"),
                            edits: vec![make_edit(
                                rel_path,
                                content,
                                ls,
                                le,
                                split,
                                ReferenceKind::Declaration,
                            )],
                            ..Default::default()
                        });
                    }
                    None
                }
                Language::TypeScript | Language::JavaScript => {
                    if let Some(rest) = trimmed
                        .strip_prefix("let ")
                        .or_else(|| trimmed.strip_prefix("var "))
                    {
                        let rest = rest.trim_end_matches(';');
                        let (lhs, rhs) = rest.split_once('=')?;
                        let lhs = lhs.trim();
                        let name = lhs.split(':').next()?.trim();
                        let split = format!("{ind}let {lhs};\n{ind}{name} = {};", rhs.trim());
                        return Some(RefactorPlan {
                            title: format!("Split declaration & assignment of '{name}'"),
                            edits: vec![make_edit(
                                rel_path,
                                content,
                                ls,
                                le,
                                split,
                                ReferenceKind::Declaration,
                            )],
                            ..Default::default()
                        });
                    }
                    None
                }
                _ => None,
            }
        }
        RefactorActionId::WrapUnwrapArguments => {
            let mask = build_code_mask(content, lang);
            // Find enclosing `(...)` containing `pos` with >= 2 comma-separated items.
            let bytes = content.as_bytes();
            let mut depth = 0i32;
            let mut open = None;
            for i in (0..pos).rev() {
                if !mask[i] {
                    continue;
                }
                if bytes[i] == b')' {
                    depth += 1;
                } else if bytes[i] == b'(' {
                    if depth == 0 {
                        open = Some(i);
                        break;
                    }
                    depth -= 1;
                }
            }
            let ob = open?;
            let cb = matching_brace(content, &mask, ob, b'(', b')')?;
            let inner = &content[ob + 1..cb];
            let items = split_top_level_commas(inner);
            if items.len() < 2 {
                return None;
            }
            let args: Vec<&str> = items.into_iter().map(|(a, b)| inner[a..b].trim()).collect();
            if inner.contains('\n') {
                // Unwrap onto one line.
                let one_line = args.join(", ");
                Some(RefactorPlan {
                    title: "Put arguments on one line".into(),
                    edits: vec![make_edit(
                        rel_path,
                        content,
                        ob + 1,
                        cb,
                        one_line,
                        ReferenceKind::Usage,
                    )],
                    ..Default::default()
                })
            } else {
                // Wrap onto separate lines.
                let call_ls = content[..ob].rfind('\n').map(|i| i + 1).unwrap_or(0);
                let base_ind = line_indent(content, call_ls);
                let arg_ind = format!("{base_ind}{}", indent_unit(lang));
                let trailing = if matches!(
                    lang,
                    Language::Go | Language::Rust | Language::TypeScript | Language::Python
                ) {
                    ","
                } else {
                    ""
                };
                let wrapped = format!(
                    "\n{arg_ind}{}{trailing}\n{base_ind}",
                    args.join(&format!(",\n{arg_ind}"))
                );
                Some(RefactorPlan {
                    title: "Put arguments on separate lines".into(),
                    edits: vec![make_edit(
                        rel_path,
                        content,
                        ob + 1,
                        cb,
                        wrapped,
                        ReferenceKind::Usage,
                    )],
                    ..Default::default()
                })
            }
        }
        RefactorActionId::GenerateDocComment => {
            let sig = parse_signature_at(content, rel_path, pos)?;
            let header_ls = content[..sig.name_start]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            if pos > sig.body_start + 1 {
                return None;
            }
            let ind = line_indent(content, header_ls);
            let doc = match lang {
                Language::Go => format!("{ind}// {} ...\n", sig.name),
                Language::Rust => format!("{ind}/// {} ...\n", sig.name),
                Language::Python => {
                    let body_ind = format!("{ind}{}", indent_unit(lang));
                    let mut d = format!("\n{body_ind}\"\"\"{}\n", sig.name);
                    for p in &sig.params {
                        if p.name != "self" && p.name != "cls" {
                            d.push_str(&format!("{body_ind}:param {}:\n", p.name));
                        }
                    }
                    d.push_str(&format!("{body_ind}\"\"\""));
                    return Some(RefactorPlan {
                        title: format!("Generate docstring for '{}'", sig.name),
                        edits: vec![make_edit(
                            rel_path,
                            content,
                            sig.body_start + 1,
                            sig.body_start + 1,
                            d,
                            ReferenceKind::Declaration,
                        )],
                        ..Default::default()
                    });
                }
                Language::TypeScript | Language::JavaScript | Language::Php | Language::Java => {
                    let mut d = format!("{ind}/**\n{ind} * {}.\n", sig.name);
                    for p in &sig.params {
                        d.push_str(&format!("{ind} * @param {}\n", p.name));
                    }
                    if !sig.return_type.is_empty() && sig.return_type != "void" {
                        d.push_str(&format!("{ind} * @return {}\n", sig.return_type));
                    }
                    d.push_str(&format!("{ind} */\n"));
                    d
                }
                _ => return None,
            };
            Some(RefactorPlan {
                title: format!("Generate doc comment for '{}'", sig.name),
                edits: vec![make_edit(
                    rel_path,
                    content,
                    header_ls,
                    header_ls,
                    doc,
                    ReferenceKind::Declaration,
                )],
                ..Default::default()
            })
        }
        RefactorActionId::UnwrapStatement => plan_unwrap_statement(content, rel_path, pos),
        RefactorActionId::InvertBoolean => plan_invert_boolean(content, rel_path, pos),
        RefactorActionId::OptimizeImports => {
            optimize_imports_edit(content, rel_path).map(|e| RefactorPlan {
                title: "Optimize Imports".into(),
                edits: vec![e],
                ..Default::default()
            })
        }
        RefactorActionId::ReformatCode => {
            // gofmt indents with tabs.
            let spaces = Language::from_path(rel_path) != Language::Go;
            format_code_edit(content, rel_path, 4, spaces).map(|e| RefactorPlan {
                title: "Reformat Code".into(),
                edits: vec![e],
                ..Default::default()
            })
        }
        _ => None,
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}
