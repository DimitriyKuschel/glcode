//! Unified Hybrid Code Sense Engine (Live LSP 3.17+ + Instant Built-in Polyglot Intelligence).
//!
//! Backend-agnostic and 100% serializable (zero GUI toolkit dependencies):
//! - Code Completion (`Ctrl+Space` & auto-popup): LSP + local scope + workspace symbols +
//!   postfix templates (`.if`, `.nn`, `.forr`, `.err`, `.rr`, …) + live templates +
//!   CodeIgniter 3/4 & Swoole stubs + language keywords, ranked with CamelHump scoring.
//! - Quick Documentation / Hover (`Ctrl+Q` & mouse hover): diagnostics + LSP hover + doc comment extraction.
//! - Parameter Info (`Ctrl+P` & inside call parens): LSP signatureHelp + built-in signature parser.
//! - Navigation: Go to Declaration or Usages (`Ctrl+B` / `Ctrl+Click`), Type Declaration (`Ctrl+Shift+B`),
//!   Implementation(s) (`Ctrl+Alt+B`), Find/Show Usages (`Alt+F7` / `Ctrl+Alt+F7`).
//! - Context Actions / Intentions (`Alt+Enter`): LSP CodeActions + built-in quick refactors.
//! - Live Occurrence Highlighting for the symbol under caret.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use glcode_core::linters::DiagnosticSeverity;
use glcode_editor::{EditorLanguage, LiveTemplateEngine, PostfixLanguage, PostfixRegistry};
use glcode_index::refactor::{
    available_refactorings, build_code_mask, find_code_ident_occurrences, find_enclosing_function,
    identifier_at, parse_signature_at, plan_quick_refactor, RefactorActionId, RefactorPlan,
    ReferenceEdit, ReferenceKind,
};
use glcode_index::search::camel_hump_match;
use glcode_index::symbols::{Language, SymbolKind};
use glcode_lsp::{LspTextEdit, LspWorkspaceEdit};

use crate::workbench::WorkbenchState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompletionKind {
    Function,
    Method,
    Class,
    Struct,
    Interface,
    Trait,
    Enum,
    Variable,
    Field,
    Constant,
    Module,
    Keyword,
    Postfix,
    Template,
    Snippet,
}

impl CompletionKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Function => "ƒ",
            Self::Method => "m",
            Self::Class => "C",
            Self::Struct => "S",
            Self::Interface => "I",
            Self::Trait => "T",
            Self::Enum => "E",
            Self::Variable => "v",
            Self::Field => "f",
            Self::Constant => "c",
            Self::Module => "M",
            Self::Keyword => "k",
            Self::Postfix => ".p",
            Self::Template => "t",
            Self::Snippet => "s",
        }
    }

    pub fn from_lsp_kind(kind: i64) -> Self {
        match kind {
            2 => Self::Method,
            3 => Self::Function,
            4 => Self::Method,
            5 | 10 => Self::Field,
            6 => Self::Variable,
            7 => Self::Class,
            8 => Self::Interface,
            9 => Self::Module,
            13 | 20 => Self::Enum,
            14 => Self::Keyword,
            15 => Self::Snippet,
            21 => Self::Constant,
            22 => Self::Struct,
            _ => Self::Variable,
        }
    }

    pub fn from_symbol_kind(kind: SymbolKind) -> Self {
        match kind {
            SymbolKind::Function
            | SymbolKind::Test
            | SymbolKind::Benchmark
            | SymbolKind::Fuzz
            | SymbolKind::Example => Self::Function,
            SymbolKind::Method => Self::Method,
            SymbolKind::Class => Self::Class,
            SymbolKind::Struct => Self::Struct,
            SymbolKind::Interface => Self::Interface,
            SymbolKind::Trait => Self::Trait,
            SymbolKind::Enum => Self::Enum,
            SymbolKind::Constant => Self::Constant,
            SymbolKind::Variable => Self::Variable,
            SymbolKind::Package => Self::Module,
            SymbolKind::TypeAlias => Self::Struct,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionCandidate {
    pub label: String,
    pub insert_text: String,
    pub detail: String,
    pub documentation: Option<String>,
    pub kind: CompletionKind,
    pub score: i32,
    pub match_positions: Vec<usize>,
    pub replace_start: usize,
    pub replace_end: usize,
    pub is_postfix: bool,
    pub is_live_template: bool,
    pub additional_edits: Vec<LspTextEdit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoverInfo {
    pub title: String,
    pub signature: Option<String>,
    pub documentation: Option<String>,
    pub location: Option<String>,
    pub diagnostics: Vec<(DiagnosticSeverity, String)>,
}

impl HoverInfo {
    pub fn is_empty(&self) -> bool {
        self.signature.is_none() && self.documentation.is_none() && self.diagnostics.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignatureHint {
    pub label: String,
    pub parameters: Vec<String>,
    pub active_parameter: usize,
    pub documentation: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageKind {
    Declaration,
    Call,
    Write,
    Read,
    Import,
}

impl UsageKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Declaration => "DECL",
            Self::Call => "CALL",
            Self::Write => "WRITE",
            Self::Read => "READ",
            Self::Import => "IMPORT",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageHit {
    pub rel_path: String,
    pub line: u32,
    pub column: u32,
    pub length: usize,
    pub line_text: String,
    pub kind: UsageKind,
}

#[derive(Debug, Clone)]
pub enum GotoResult {
    Location {
        rel_path: String,
        line: u32,
        column: u32,
    },
    Multiple(Vec<UsageHit>),
    ShowUsages {
        symbol: String,
        usages: Vec<UsageHit>,
    },
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextActionKind {
    QuickFix,
    Refactor,
    Intention,
}

#[derive(Debug, Clone)]
pub struct ContextAction {
    pub title: String,
    pub detail: String,
    pub kind: ContextActionKind,
    pub lsp_edit: Option<LspWorkspaceEdit>,
    pub refactor_plan: Option<RefactorPlan>,
    pub refactor_action: Option<RefactorActionId>,
}

/// Maps `EditorLanguage` to standard LSP `languageId`.
pub fn editor_lang_to_lsp_id(lang: EditorLanguage) -> &'static str {
    match lang {
        EditorLanguage::Go => "go",
        EditorLanguage::Rust => "rust",
        EditorLanguage::TypeScript => "typescript",
        EditorLanguage::JavaScript => "javascript",
        EditorLanguage::Python => "python",
        EditorLanguage::Php => "php",
        EditorLanguage::Java => "java",
        EditorLanguage::Html => "html",
        EditorLanguage::Css => "css",
        EditorLanguage::Yaml => "yaml",
        EditorLanguage::Toml => "toml",
        _ => "",
    }
}

fn editor_lang_to_index_lang(lang: EditorLanguage) -> Language {
    match lang {
        EditorLanguage::Go => Language::Go,
        EditorLanguage::Rust => Language::Rust,
        EditorLanguage::TypeScript => Language::TypeScript,
        EditorLanguage::JavaScript => Language::JavaScript,
        EditorLanguage::Php => Language::Php,
        EditorLanguage::Python => Language::Python,
        EditorLanguage::Java => Language::Java,
        EditorLanguage::Html => Language::Html,
        EditorLanguage::Css => Language::Css,
        EditorLanguage::Json => Language::Json,
        EditorLanguage::Yaml => Language::Yaml,
        EditorLanguage::Toml => Language::Toml,
        EditorLanguage::Sql => Language::Sql,
        EditorLanguage::Markdown => Language::Markdown,
        _ => Language::Other,
    }
}

/// Computes merged, CamelHump-ranked completions at the active tab's primary caret.
pub fn complete_at_caret(wb: &WorkbenchState, allow_lsp_wait_ms: u64) -> Vec<CompletionCandidate> {
    let Some(tab) = wb.active_tab() else {
        return Vec::new();
    };
    let head = tab.doc.cursors.primary().head;
    let line0 = tab.doc.buffer.byte_to_line(head);
    let line_start = tab.doc.buffer.line_to_byte(line0);
    let raw_line = tab.doc.buffer.line(line0);
    let mut rel = head.saturating_sub(line_start).min(raw_line.len());
    while rel > 0 && !raw_line.is_char_boundary(rel) {
        rel -= 1;
    }
    let before = &raw_line[..rel];
    let lang = tab.doc.language;
    let idx_lang = editor_lang_to_index_lang(lang);

    // Extract current identifier prefix before caret.
    let is_id = |b: u8| {
        b.is_ascii_alphanumeric() || b == b'_' || (lang == EditorLanguage::Php && b == b'$')
    };
    let mut pref_start = rel;
    while pref_start > 0 && is_id(before.as_bytes()[pref_start - 1]) {
        pref_start -= 1;
        if lang == EditorLanguage::Php && before.as_bytes()[pref_start] == b'$' {
            break;
        }
    }
    let prefix = &before[pref_start..rel];
    let replace_start = line_start + pref_start;
    let replace_end = head;
    let before_prefix = before[..pref_start].trim_end();
    let is_member_trigger = before_prefix.ends_with('.')
        || before_prefix.ends_with("->")
        || before_prefix.ends_with("::");

    let mut items: Vec<CompletionCandidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Live LSP completions (bounded timeout so UI stays snappy).
    let lsp_lang = editor_lang_to_lsp_id(lang);
    if allow_lsp_wait_ms > 0 && !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        let (_, col0) = tab.doc.buffer.byte_to_line_col(head);
        if let Some(lsp_items) = wb.lsp.completion_sync(
            &abs,
            lsp_lang,
            line0 as u32 + 1,
            col0 as u32 + 1,
            Duration::from_millis(allow_lsp_wait_ms),
        ) {
            for li in lsp_items.into_iter().take(120) {
                let filter_str = li.filter_text.as_deref().unwrap_or(&li.label);
                let ms = if prefix.is_empty() {
                    Some((40, Vec::new()))
                } else {
                    camel_hump_match(prefix, filter_str).map(|m| (m.score + 55, m.positions))
                };
                if let Some((score, positions)) = ms {
                    let insert = li.insert_text.unwrap_or_else(|| li.label.clone());
                    if seen.insert(li.label.clone()) {
                        items.push(CompletionCandidate {
                            label: li.label,
                            insert_text: insert,
                            detail: li.detail.unwrap_or_else(|| "LSP".into()),
                            documentation: li.documentation,
                            kind: CompletionKind::from_lsp_kind(li.kind),
                            score,
                            match_positions: positions,
                            replace_start,
                            replace_end,
                            is_postfix: false,
                            is_live_template: false,
                            additional_edits: li.additional_text_edits,
                        });
                    }
                }
            }
        }
    }

    // 2. Postfix templates after `.` (JetBrains signature feature!).
    if before_prefix.ends_with('.') {
        if let Some(pf_lang) = PostfixLanguage::from_editor_language(lang) {
            let reg = PostfixRegistry::for_language(pf_lang);
            for cand in reg.suggest(&raw_line, rel) {
                let label = format!(".{}", cand.key);
                let ms_pos = if prefix.is_empty() {
                    Vec::new()
                } else {
                    (1..=prefix.len()).collect()
                };
                if seen.insert(format!("postfix:{label}")) {
                    items.push(CompletionCandidate {
                        label,
                        insert_text: cand.key.to_string(),
                        detail: cand.description.to_string(),
                        documentation: Some(cand.preview),
                        kind: CompletionKind::Postfix,
                        score: 36,
                        match_positions: ms_pos,
                        replace_start,
                        replace_end,
                        is_postfix: true,
                        is_live_template: false,
                        additional_edits: Vec::new(),
                    });
                }
            }
        }
    }

    // 3. Framework-specific smart completions (CodeIgniter 3/4, Swoole).
    if lang == EditorLanguage::Php {
        add_php_framework_completions(
            before_prefix,
            prefix,
            replace_start,
            replace_end,
            &mut items,
            &mut seen,
        );
    }

    // 4. Local scope identifiers (parameters + variables + functions in active document).
    if !is_member_trigger || lang == EditorLanguage::Php {
        let full_text = tab.doc.buffer.to_string();
        let mask = build_code_mask(&full_text, idx_lang);
        let bytes = full_text.as_bytes();
        let mut i = 0usize;
        let mut local_words = HashSet::new();
        while i < bytes.len() {
            if mask[i]
                && (bytes[i].is_ascii_alphabetic()
                    || bytes[i] == b'_'
                    || (lang == EditorLanguage::Php && bytes[i] == b'$'))
            {
                let s = i;
                i += 1;
                while i < bytes.len()
                    && mask[i]
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                {
                    i += 1;
                }
                if s != replace_start && i - s >= 2 {
                    local_words.insert(&full_text[s..i]);
                }
            } else {
                i += 1;
            }
        }
        for w in local_words {
            if w == prefix {
                continue;
            }
            if let Some(ms) = camel_hump_match(prefix, w) {
                if seen.insert(w.to_string()) {
                    items.push(CompletionCandidate {
                        label: w.to_string(),
                        insert_text: w.to_string(),
                        detail: "local".into(),
                        documentation: None,
                        kind: CompletionKind::Variable,
                        score: ms.score + 28,
                        match_positions: ms.positions,
                        replace_start,
                        replace_end,
                        is_postfix: false,
                        is_live_template: false,
                        additional_edits: Vec::new(),
                    });
                }
            }
        }
    }

    // 5. Workspace index symbols (same language; includes methods on member trigger!).
    for sym in wb.index.symbols() {
        let Some(rel_p) = wb.index.file_path(sym.file_id) else {
            continue;
        };
        let sym_lang = Language::from_path(rel_p);
        if sym_lang != idx_lang
            && !matches!(
                (sym_lang, idx_lang),
                (Language::TypeScript, Language::JavaScript)
                    | (Language::JavaScript, Language::TypeScript)
            )
        {
            continue;
        }
        if is_member_trigger
            && !matches!(
                sym.kind,
                SymbolKind::Method | SymbolKind::Function | SymbolKind::Constant
            )
        {
            continue;
        }
        if let Some(ms) = camel_hump_match(prefix, &sym.name) {
            if seen.insert(sym.name.clone()) {
                let detail = sym
                    .container
                    .as_deref()
                    .or(sym.package.as_deref())
                    .map(|c| format!("{} · {c}", sym.kind.label()))
                    .unwrap_or_else(|| format!("{} · {}", sym.kind.label(), rel_p));
                let bonus = if sym.exported { 22 } else { 14 };
                items.push(CompletionCandidate {
                    label: sym.name.clone(),
                    insert_text: sym.name.clone(),
                    detail,
                    documentation: Some(format!("Defined in `{rel_p}:{}`", sym.line)),
                    kind: CompletionKind::from_symbol_kind(sym.kind),
                    score: ms.score + bonus,
                    match_positions: ms.positions,
                    replace_start,
                    replace_end,
                    is_postfix: false,
                    is_live_template: false,
                    additional_edits: Vec::new(),
                });
            }
        }
    }

    // 6. Live Templates (when not after `.` member access).
    if !is_member_trigger {
        let engine = LiveTemplateEngine::new();
        for tpl in engine.suggest(lang, prefix) {
            if seen.insert(format!("tpl:{}", tpl.trigger)) {
                let positions: Vec<usize> = (0..prefix.len()).collect();
                items.push(CompletionCandidate {
                    label: tpl.trigger.clone(),
                    insert_text: tpl.trigger.clone(),
                    detail: format!("Live Template · {}", tpl.description),
                    documentation: Some(tpl.body.clone()),
                    kind: CompletionKind::Template,
                    score: 30 + if tpl.trigger == prefix { 35 } else { 0 },
                    match_positions: positions,
                    replace_start,
                    replace_end,
                    is_postfix: false,
                    is_live_template: true,
                    additional_edits: Vec::new(),
                });
            }
        }

        // 7. Language keywords.
        for kw in keywords_for_language(lang) {
            if let Some(ms) = camel_hump_match(prefix, kw) {
                if seen.insert((*kw).to_string()) {
                    items.push(CompletionCandidate {
                        label: (*kw).to_string(),
                        insert_text: (*kw).to_string(),
                        detail: "keyword".into(),
                        documentation: None,
                        kind: CompletionKind::Keyword,
                        score: ms.score + 6,
                        match_positions: ms.positions,
                        replace_start,
                        replace_end,
                        is_postfix: false,
                        is_live_template: false,
                        additional_edits: Vec::new(),
                    });
                }
            }
        }
    }

    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.cmp(&b.label)));
    items.truncate(60);
    items
}

fn add_php_framework_completions(
    before_prefix: &str,
    prefix: &str,
    replace_start: usize,
    replace_end: usize,
    items: &mut Vec<CompletionCandidate>,
    seen: &mut HashSet<String>,
) {
    let entries: &[(&str, &str, &str)] = if before_prefix.ends_with("$this->db->") {
        &[
            (
                "select",
                "select(string $select = '*')",
                "CodeIgniter Query Builder",
            ),
            ("from", "from(string $from)", "CodeIgniter Query Builder"),
            (
                "where",
                "where($key, $value = null)",
                "CodeIgniter Query Builder",
            ),
            (
                "or_where",
                "or_where($key, $value = null)",
                "CodeIgniter Query Builder",
            ),
            (
                "join",
                "join(string $table, string $cond, string $type = '')",
                "CodeIgniter Query Builder",
            ),
            (
                "order_by",
                "order_by(string $orderby, string $direction = '')",
                "CodeIgniter Query Builder",
            ),
            (
                "limit",
                "limit(int $value, int $offset = 0)",
                "CodeIgniter Query Builder",
            ),
            (
                "get",
                "get(?string $table = null): CI_DB_result",
                "CodeIgniter Query Builder",
            ),
            (
                "insert",
                "insert(string $table, array $set)",
                "CodeIgniter Query Builder",
            ),
            (
                "update",
                "update(string $table, array $set, $where = null)",
                "CodeIgniter Query Builder",
            ),
            (
                "delete",
                "delete(string $table, $where = '')",
                "CodeIgniter Query Builder",
            ),
            ("result", "result(): array", "CodeIgniter DB Result"),
            ("row", "row(): ?object", "CodeIgniter DB Result"),
        ]
    } else if before_prefix.ends_with("$this->input->") {
        &[
            (
                "post",
                "post(?string $index = null, bool $xss_clean = false)",
                "CodeIgniter Input",
            ),
            (
                "get",
                "get(?string $index = null, bool $xss_clean = false)",
                "CodeIgniter Input",
            ),
            (
                "cookie",
                "cookie(?string $index = null)",
                "CodeIgniter Input",
            ),
            (
                "server",
                "server(?string $index = null)",
                "CodeIgniter Input",
            ),
            ("ip_address", "ip_address(): string", "CodeIgniter Input"),
            (
                "method",
                "method(bool $upper = false): string",
                "CodeIgniter Input",
            ),
        ]
    } else if before_prefix.ends_with("$this->load->") {
        &[
            (
                "model",
                "model(string $model, string $name = '')",
                "CodeIgniter Loader",
            ),
            (
                "view",
                "view(string $view, array $vars = [], bool $return = false)",
                "CodeIgniter Loader",
            ),
            (
                "library",
                "library(string $library, ?array $params = null)",
                "CodeIgniter Loader",
            ),
            (
                "helper",
                "helper(string|array $helpers)",
                "CodeIgniter Loader",
            ),
            (
                "database",
                "database($params = '', bool $return = false)",
                "CodeIgniter Loader",
            ),
        ]
    } else if before_prefix.ends_with("$this->") {
        &[
            ("load", "CI_Loader", "CodeIgniter"),
            ("db", "CI_DB_query_builder", "CodeIgniter"),
            ("input", "CI_Input", "CodeIgniter"),
            ("session", "CI_Session", "CodeIgniter"),
            ("output", "CI_Output", "CodeIgniter"),
            ("config", "CI_Config", "CodeIgniter"),
            ("uri", "CI_URI", "CodeIgniter"),
        ]
    } else if before_prefix.ends_with("Coroutine::") || before_prefix.ends_with("Co::") {
        &[
            (
                "create",
                "create(callable $fn, ...$args): int|false",
                "Swoole Coroutine",
            ),
            (
                "run",
                "run(callable $fn, ...$args): bool",
                "Swoole Coroutine",
            ),
            ("sleep", "sleep(float $seconds): void", "Swoole Coroutine"),
            ("defer", "defer(callable $cb): void", "Swoole Coroutine"),
            ("getCid", "getCid(): int", "Swoole Coroutine"),
        ]
    } else {
        &[]
    };
    for &(name, sig, fw) in entries {
        if let Some(ms) = camel_hump_match(prefix, name) {
            if seen.insert(name.to_string()) {
                items.push(CompletionCandidate {
                    label: name.to_string(),
                    insert_text: name.to_string(),
                    detail: format!("{fw} · {sig}"),
                    documentation: Some(format!("{fw}: `{sig}`")),
                    kind: CompletionKind::Method,
                    score: ms.score + 50,
                    match_positions: ms.positions,
                    replace_start,
                    replace_end,
                    is_postfix: false,
                    is_live_template: false,
                    additional_edits: Vec::new(),
                });
            }
        }
    }
}

fn keywords_for_language(lang: EditorLanguage) -> &'static [&'static str] {
    match lang {
        EditorLanguage::Go => &[
            "break",
            "case",
            "chan",
            "const",
            "continue",
            "default",
            "defer",
            "else",
            "error",
            "fallthrough",
            "false",
            "for",
            "func",
            "go",
            "goto",
            "if",
            "import",
            "interface",
            "make",
            "map",
            "nil",
            "package",
            "range",
            "return",
            "select",
            "string",
            "struct",
            "switch",
            "true",
            "type",
            "var",
        ],
        EditorLanguage::Rust => &[
            "async", "await", "break", "const", "continue", "crate", "else", "enum", "extern",
            "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
            "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
            "type", "unsafe", "use", "where", "while", "Option", "Result", "String", "Vec",
        ],
        EditorLanguage::TypeScript | EditorLanguage::JavaScript => &[
            "async",
            "await",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "default",
            "delete",
            "else",
            "enum",
            "export",
            "extends",
            "false",
            "finally",
            "for",
            "from",
            "function",
            "if",
            "implements",
            "import",
            "in",
            "instanceof",
            "interface",
            "let",
            "new",
            "null",
            "number",
            "private",
            "protected",
            "public",
            "readonly",
            "return",
            "static",
            "string",
            "super",
            "switch",
            "this",
            "throw",
            "true",
            "try",
            "type",
            "typeof",
            "undefined",
            "void",
            "while",
            "Promise",
        ],
        EditorLanguage::Python => &[
            "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
            "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
            "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return",
            "self", "True", "try", "while", "with", "yield",
        ],
        EditorLanguage::Php => &[
            "abstract",
            "array",
            "as",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "declare",
            "default",
            "echo",
            "else",
            "elseif",
            "enum",
            "extends",
            "false",
            "final",
            "finally",
            "fn",
            "for",
            "foreach",
            "function",
            "if",
            "implements",
            "interface",
            "match",
            "namespace",
            "new",
            "null",
            "private",
            "protected",
            "public",
            "readonly",
            "require",
            "return",
            "static",
            "switch",
            "throw",
            "trait",
            "true",
            "try",
            "use",
            "while",
        ],
        EditorLanguage::Java => &[
            "abstract",
            "boolean",
            "break",
            "case",
            "catch",
            "class",
            "continue",
            "default",
            "else",
            "enum",
            "extends",
            "false",
            "final",
            "finally",
            "for",
            "if",
            "implements",
            "import",
            "instanceof",
            "interface",
            "new",
            "null",
            "package",
            "private",
            "protected",
            "public",
            "record",
            "return",
            "static",
            "super",
            "switch",
            "this",
            "throw",
            "throws",
            "true",
            "try",
            "var",
            "void",
            "while",
        ],
        _ => &[],
    }
}

/// Computes Quick Documentation / Hover info at 0-based `(line0, col0)` in the active tab.
pub fn hover_at(wb: &WorkbenchState, line0: usize, col0: usize) -> HoverInfo {
    let Some(tab) = wb.active_tab() else {
        return HoverInfo {
            title: String::new(),
            signature: None,
            documentation: None,
            location: None,
            diagnostics: Vec::new(),
        };
    };

    let line1 = line0 as u32 + 1;
    let mut diagnostics: Vec<(DiagnosticSeverity, String)> = wb
        .diagnostics
        .iter()
        .filter(|d| d.rel_path == tab.rel_path && d.line == line1)
        .map(|d| (d.severity, format!("[{}] {}", d.source, d.message)))
        .collect();
    for d in &tab.doc.diagnostics {
        if d.start_line == line0 {
            let src = d.source.as_deref().unwrap_or("LSP");
            let msg = format!("[{src}] {}", d.message);
            if !diagnostics.iter().any(|(_, m)| m == &msg) {
                let sev = match d.severity {
                    glcode_editor::DiagnosticSeverity::Error => DiagnosticSeverity::Error,
                    glcode_editor::DiagnosticSeverity::Warning => DiagnosticSeverity::Warning,
                    glcode_editor::DiagnosticSeverity::Info => DiagnosticSeverity::Info,
                    glcode_editor::DiagnosticSeverity::Hint => DiagnosticSeverity::Hint,
                };
                diagnostics.push((sev, msg));
            }
        }
    }

    let offset = tab.doc.buffer.line_col_to_byte(line0, col0);
    let content = tab.doc.buffer.to_string();
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);
    let ident = identifier_at(&content, offset, idx_lang).map(|(n, _, _)| n);

    // 1. Live LSP hover
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(md) = wb.lsp.hover_sync(
            &abs,
            lsp_lang,
            line1,
            col0 as u32 + 1,
            Duration::from_millis(160),
        ) {
            let clean = md.trim().to_string();
            if !clean.is_empty() {
                return HoverInfo {
                    title: ident.unwrap_or_else(|| "Documentation".into()),
                    signature: None,
                    documentation: Some(clean),
                    location: None,
                    diagnostics,
                };
            }
        }
    }

    // 2. Built-in symbol + doc-comment resolution from workspace index or current file!
    let Some(name) = ident else {
        return HoverInfo {
            title: String::new(),
            signature: None,
            documentation: None,
            location: None,
            diagnostics,
        };
    };

    if let Some((sig_line, doc_comment, loc)) =
        find_symbol_doc_in_workspace(wb, &tab.rel_path, &content, &name, idx_lang)
    {
        return HoverInfo {
            title: name,
            signature: Some(sig_line),
            documentation: doc_comment,
            location: Some(loc),
            diagnostics,
        };
    }

    HoverInfo {
        title: name,
        signature: None,
        documentation: None,
        location: None,
        diagnostics,
    }
}

fn find_symbol_doc_in_workspace(
    wb: &WorkbenchState,
    active_rel: &str,
    active_content: &str,
    name: &str,
    lang: Language,
) -> Option<(String, Option<String>, String)> {
    // Check workspace index symbols first (exact match).
    for sym in wb.index.symbols() {
        if sym.name != name {
            continue;
        }
        let Some(rel) = wb.index.file_path(sym.file_id) else {
            continue;
        };
        let text = if rel == active_rel {
            active_content.to_string()
        } else {
            wb.index.read_file_text(sym.file_id).unwrap_or_default()
        };
        let lines: Vec<&str> = text.lines().collect();
        let idx = sym.line.saturating_sub(1) as usize;
        if let Some(decl_line) = lines.get(idx) {
            let doc = extract_preceding_doc_comment(&lines, idx);
            return Some((
                decl_line.trim().to_string(),
                doc,
                format!("{rel}:{}", sym.line),
            ));
        }
    }

    // Fallback: local declaration in active file.
    if let Some(func) =
        find_enclosing_function(active_content, active_content.find(name).unwrap_or(0), lang)
    {
        for p in &func.params {
            if p.name.trim_start_matches("mut ").trim() == name {
                let sig = if p.param_type.is_empty() {
                    format!("parameter {}", p.name)
                } else {
                    format!("parameter {}: {}", p.name, p.param_type)
                };
                return Some((
                    sig,
                    Some(format!("Parameter of `{}`", func.name)),
                    active_rel.to_string(),
                ));
            }
        }
    }
    None
}

fn extract_preceding_doc_comment(lines: &[&str], decl_idx: usize) -> Option<String> {
    let mut collected = Vec::new();
    let mut i = decl_idx;
    while i > 0 {
        i -= 1;
        let t = lines[i].trim();
        if t.starts_with("///")
            || t.starts_with("//")
            || t.starts_with('#')
            || t.starts_with('*')
            || t.starts_with("/*")
            || t.ends_with("*/")
        {
            let clean = t
                .trim_start_matches("///")
                .trim_start_matches("//")
                .trim_start_matches("/**")
                .trim_start_matches("/*")
                .trim_end_matches("*/")
                .trim_start_matches('*')
                .trim_start_matches('#')
                .trim();
            if !clean.is_empty() {
                collected.push(clean.to_string());
            }
        } else if t.starts_with('@') || t.starts_with("#[") {
            continue;
        } else {
            break;
        }
    }
    if collected.is_empty() {
        None
    } else {
        collected.reverse();
        Some(collected.join("\n"))
    }
}

/// Computes Parameter Info (`Ctrl+P`) at the active caret inside a call `foo(a, b|)`.
pub fn signature_help_at_caret(wb: &WorkbenchState) -> Option<SignatureHint> {
    let tab = wb.active_tab()?;
    let head = tab.doc.cursors.primary().head;
    let (line0, col0) = tab.doc.buffer.byte_to_line_col(head);

    // 1. Live LSP signatureHelp
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(sh) = wb.lsp.signature_help_sync(
            &abs,
            lsp_lang,
            line0 as u32 + 1,
            col0 as u32 + 1,
            Duration::from_millis(120),
        ) {
            if let Some(sig) = sh
                .signatures
                .get(sh.active_signature)
                .or_else(|| sh.signatures.first())
            {
                return Some(SignatureHint {
                    label: sig.label.clone(),
                    parameters: sig.parameters.iter().map(|p| p.label.clone()).collect(),
                    active_parameter: sh.active_parameter,
                    documentation: sig.documentation.clone(),
                });
            }
        }
    }

    // 2. Built-in call-site parser + workspace signature lookup.
    let text = tab.doc.buffer.to_string();
    let (callee, active_param) = find_enclosing_call(&text, head)?;
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);

    // Look up matching function in current file or workspace index.
    let candidate_files: Vec<(String, String)> = {
        let mut out = vec![(tab.rel_path.clone(), text.clone())];
        for sym in wb.index.symbols() {
            if sym.name == callee && matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
                if let Some(rel) = wb.index.file_path(sym.file_id) {
                    if rel != tab.rel_path {
                        if let Some(t) = wb.index.read_file_text(sym.file_id) {
                            out.push((rel.to_string(), t));
                        }
                    }
                }
            }
        }
        out
    };

    for (rel, src) in candidate_files {
        for (pos, _) in src.match_indices(&callee) {
            if let Some(sig) = parse_signature_at(&src, &rel, pos) {
                if sig.name == callee {
                    let params: Vec<String> = sig
                        .params
                        .iter()
                        .filter(|p| {
                            !matches!(
                                p.name.as_str(),
                                "self" | "&self" | "&mut self" | "mut self" | "cls"
                            )
                        })
                        .map(|p| {
                            if p.param_type.is_empty() {
                                p.name.clone()
                            } else if idx_lang == Language::Go {
                                format!("{} {}", p.name, p.param_type)
                            } else {
                                format!("{}: {}", p.name, p.param_type)
                            }
                        })
                        .collect();
                    let ret = if sig.return_type.is_empty() {
                        String::new()
                    } else {
                        format!(" -> {}", sig.return_type)
                    };
                    let label = format!("{}({}){ret}", sig.name, params.join(", "));
                    return Some(SignatureHint {
                        label,
                        parameters: params,
                        active_parameter: active_param,
                        documentation: Some(format!("Defined in `{rel}`")),
                    });
                }
            }
        }
    }
    None
}

fn find_enclosing_call(src: &str, offset: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let pos = offset.min(bytes.len());
    let mut depth = 0i32;
    let mut commas = 0usize;
    let mut open_pos = None;
    let mut i = pos;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' => {
                if depth == 0 {
                    open_pos = Some(i);
                    break;
                }
                depth -= 1;
            }
            b'[' | b'{' => depth -= 1,
            b',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    let ob = open_pos?;
    let before = src[..ob].trim_end();
    let name: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    (!name.is_empty()).then_some((name, commas))
}

/// JetBrains `Ctrl+B` / `Ctrl+Click` — Go to Declaration, or Show Usages when already at declaration!
pub fn goto_definition(wb: &WorkbenchState, offset: usize) -> GotoResult {
    let Some(tab) = wb.active_tab() else {
        return GotoResult::NotFound;
    };
    let (line0, col0) = tab.doc.buffer.byte_to_line_col(offset);
    let line1 = line0 as u32 + 1;
    let col1 = col0 as u32 + 1;
    let content = tab.doc.buffer.to_string();
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);
    let ident_info = identifier_at(&content, offset, idx_lang);

    // 1. Live LSP definition
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(locs) =
            wb.lsp
                .definition_sync(&abs, lsp_lang, line1, col1, Duration::from_millis(350))
        {
            if let Some(first) = locs.first() {
                if let Some(ref path) = first.path {
                    if let Some(rel) = wb.rel_path_of(path) {
                        // JetBrains "Go to Declaration or Usages": if target IS current line, show usages!
                        if rel == tab.rel_path && first.start_line == line1 {
                            let sym = ident_info.map(|(n, _, _)| n).unwrap_or_default();
                            let usages = find_usages(wb, offset);
                            if !usages.is_empty() {
                                return GotoResult::ShowUsages {
                                    symbol: sym,
                                    usages,
                                };
                            }
                        }
                        return GotoResult::Location {
                            rel_path: rel,
                            line: first.start_line,
                            column: first.start_col,
                        };
                    }
                }
            }
        }
    }

    // 2. Built-in symbol & local declaration resolver
    let Some((name, sym_start, _)) = ident_info else {
        return GotoResult::NotFound;
    };

    // Check local declaration inside enclosing function first.
    if let Some(func) = find_enclosing_function(&content, offset, idx_lang) {
        if sym_start < func.name_start || sym_start > func.name_end {
            // Parameter?
            if let Some(p) = func
                .params
                .iter()
                .find(|p| p.name.trim_start_matches("mut ").trim() == name)
            {
                if let Some(rel_p) = content[func.params_start..func.params_end].find(&p.name) {
                    let target = func.params_start + rel_p;
                    let (tl, tc) = tab.doc.buffer.byte_to_line_col(target);
                    if tl == line0 {
                        let usages = find_usages(wb, offset);
                        return GotoResult::ShowUsages {
                            symbol: name,
                            usages,
                        };
                    }
                    return GotoResult::Location {
                        rel_path: tab.rel_path.clone(),
                        line: tl as u32 + 1,
                        column: tc as u32 + 1,
                    };
                }
            }
        }
    }

    // Check workspace symbol index (exact name match, preferring same language).
    let mut matches: Vec<UsageHit> = Vec::new();
    for sym in wb.index.symbols() {
        if sym.name != name {
            continue;
        }
        let Some(rel) = wb.index.file_path(sym.file_id) else {
            continue;
        };
        let line_text = wb
            .index
            .read_file_text(sym.file_id)
            .and_then(|t| {
                t.lines()
                    .nth(sym.line.saturating_sub(1) as usize)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| sym.qualified_name.clone());
        matches.push(UsageHit {
            rel_path: rel.to_string(),
            line: sym.line,
            column: sym.column,
            length: name.len(),
            line_text,
            kind: UsageKind::Declaration,
        });
    }

    // If caret is already ON the declaration, switch to Show Usages (JetBrains behavior!).
    if matches.len() == 1 && matches[0].rel_path == tab.rel_path && matches[0].line == line1 {
        let usages = find_usages(wb, offset);
        if !usages.is_empty() {
            return GotoResult::ShowUsages {
                symbol: name,
                usages,
            };
        }
    }

    match matches.len() {
        0 => GotoResult::NotFound,
        1 => GotoResult::Location {
            rel_path: matches[0].rel_path.clone(),
            line: matches[0].line,
            column: matches[0].column,
        },
        _ => GotoResult::Multiple(matches),
    }
}

/// JetBrains `Ctrl+Shift+B`: Go to Type Declaration.
pub fn goto_type_definition(wb: &WorkbenchState, offset: usize) -> GotoResult {
    let Some(tab) = wb.active_tab() else {
        return GotoResult::NotFound;
    };
    let (line0, col0) = tab.doc.buffer.byte_to_line_col(offset);
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(locs) = wb.lsp.type_definition_sync(
            &abs,
            lsp_lang,
            line0 as u32 + 1,
            col0 as u32 + 1,
            Duration::from_millis(350),
        ) {
            if let Some(first) = locs.first() {
                if let Some(rel) = first.path.as_deref().and_then(|p| wb.rel_path_of(p)) {
                    return GotoResult::Location {
                        rel_path: rel,
                        line: first.start_line,
                        column: first.start_col,
                    };
                }
            }
        }
    }
    // Fallback: look up type symbol by name.
    let content = tab.doc.buffer.to_string();
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);
    let Some((name, _, _)) = identifier_at(&content, offset, idx_lang) else {
        return GotoResult::NotFound;
    };
    for sym in wb.index.symbols() {
        if sym.kind.is_type_like() && sym.name == name {
            if let Some(rel) = wb.index.file_path(sym.file_id) {
                return GotoResult::Location {
                    rel_path: rel.to_string(),
                    line: sym.line,
                    column: sym.column,
                };
            }
        }
    }
    GotoResult::NotFound
}

/// JetBrains `Ctrl+Alt+B`: Go to Implementation(s).
pub fn goto_implementation(wb: &WorkbenchState, offset: usize) -> GotoResult {
    let Some(tab) = wb.active_tab() else {
        return GotoResult::NotFound;
    };
    let (line0, col0) = tab.doc.buffer.byte_to_line_col(offset);
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(locs) = wb.lsp.implementation_sync(
            &abs,
            lsp_lang,
            line0 as u32 + 1,
            col0 as u32 + 1,
            Duration::from_millis(350),
        ) {
            let hits: Vec<UsageHit> = locs
                .into_iter()
                .filter_map(|l| {
                    let rel = wb.rel_path_of(l.path.as_deref()?)?;
                    Some(UsageHit {
                        rel_path: rel,
                        line: l.start_line,
                        column: l.start_col,
                        length: 1,
                        line_text: String::new(),
                        kind: UsageKind::Declaration,
                    })
                })
                .collect();
            if hits.len() == 1 {
                return GotoResult::Location {
                    rel_path: hits[0].rel_path.clone(),
                    line: hits[0].line,
                    column: hits[0].column,
                };
            } else if !hits.is_empty() {
                return GotoResult::Multiple(hits);
            }
        }
    }

    // Fallback: search workspace for `impl <Name> for`, `implements <Name>`, `extends <Name>`, `(<Name>):`.
    let content = tab.doc.buffer.to_string();
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);
    let Some((name, _, _)) = identifier_at(&content, offset, idx_lang) else {
        return GotoResult::NotFound;
    };
    let mut hits = Vec::new();
    for f in wb.index.files() {
        let Some(text) = wb.index.read_file_text(f.id) else {
            continue;
        };
        if !text.contains(&name) {
            continue;
        }
        for (idx, line) in text.lines().enumerate() {
            let t = line.trim();
            let is_impl = (t.starts_with("impl ") && t.contains(&format!("{name} for ")))
                || t.contains(&format!("implements {name}"))
                || t.contains(&format!("extends {name}"))
                || (t.starts_with("class ") && t.contains(&format!("({name})")));
            if is_impl {
                hits.push(UsageHit {
                    rel_path: f.rel_path.clone(),
                    line: idx as u32 + 1,
                    column: 1,
                    length: name.len(),
                    line_text: t.to_string(),
                    kind: UsageKind::Declaration,
                });
            }
        }
    }
    match hits.len() {
        0 => GotoResult::NotFound,
        1 => GotoResult::Location {
            rel_path: hits[0].rel_path.clone(),
            line: hits[0].line,
            column: hits[0].column,
        },
        _ => GotoResult::Multiple(hits),
    }
}

/// JetBrains `Alt+F7` / `Ctrl+Alt+F7`: Finds all usages of symbol at `offset` across workspace.
pub fn find_usages(wb: &WorkbenchState, offset: usize) -> Vec<UsageHit> {
    let Some(tab) = wb.active_tab() else {
        return Vec::new();
    };
    let (line0, col0) = tab.doc.buffer.byte_to_line_col(offset);
    let content = tab.doc.buffer.to_string();
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);
    let ident_len = identifier_at(&content, offset, idx_lang)
        .map(|(n, _, _)| n.len())
        .unwrap_or(1);

    // 1. Live LSP references
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(locs) = wb.lsp.references_sync(
            &abs,
            lsp_lang,
            line0 as u32 + 1,
            col0 as u32 + 1,
            true,
            Duration::from_millis(400),
        ) {
            if !locs.is_empty() {
                let mut hits = Vec::new();
                for l in locs {
                    let Some(rel) = l.path.as_deref().and_then(|p| wb.rel_path_of(p)) else {
                        continue;
                    };
                    let line_text = read_line_for_preview(wb, &rel, l.start_line);
                    let kind = classify_usage_line(&line_text, l.start_col);
                    hits.push(UsageHit {
                        rel_path: rel,
                        line: l.start_line,
                        column: l.start_col,
                        length: (l.end_col.saturating_sub(l.start_col) as usize).max(ident_len),
                        line_text,
                        kind,
                    });
                }
                if !hits.is_empty() {
                    return hits;
                }
            }
        }
    }

    // 2. Built-in trigram/code-masked usage finder across workspace.
    let Some((name, _, _)) = identifier_at(&content, offset, idx_lang) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for f in wb.index.files() {
        let text = if let Some(open) = wb.open_tabs.iter().find(|t| t.rel_path == f.rel_path) {
            open.doc.buffer.to_string()
        } else if let Some(t) = wb.index.read_file_text(f.id) {
            t
        } else {
            continue;
        };
        if !text.contains(&name) {
            continue;
        }
        let flang = Language::from_path(&f.rel_path);
        for (s, e) in find_code_ident_occurrences(&text, &name, flang, 0, text.len()) {
            let line_num = text[..s].matches('\n').count() as u32 + 1;
            let ls = text[..s].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let le = text[s..].find('\n').map(|i| s + i).unwrap_or(text.len());
            let line_text = text[ls..le].trim_end_matches('\r').to_string();
            let col = text[ls..s].chars().count() as u32 + 1;
            let kind = classify_usage(&text, s, e, &line_text);
            hits.push(UsageHit {
                rel_path: f.rel_path.clone(),
                line: line_num,
                column: col,
                length: name.len(),
                line_text,
                kind,
            });
            if hits.len() >= 500 {
                return hits;
            }
        }
    }
    hits
}

fn read_line_for_preview(wb: &WorkbenchState, rel: &str, line1: u32) -> String {
    if let Some(tab) = wb.open_tabs.iter().find(|t| t.rel_path == rel) {
        let l0 = line1.saturating_sub(1) as usize;
        if l0 < tab.doc.buffer.line_count() {
            return tab
                .doc
                .buffer
                .line(l0)
                .trim_end_matches(['\r', '\n'])
                .to_string();
        }
    }
    let abs = wb.workspace_root.join(rel);
    std::fs::read_to_string(abs)
        .ok()
        .and_then(|s| {
            s.lines()
                .nth(line1.saturating_sub(1) as usize)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

fn classify_usage(src: &str, s: usize, e: usize, line_text: &str) -> UsageKind {
    let t = line_text.trim();
    if t.starts_with("import ") || t.starts_with("use ") || t.starts_with("from ") {
        return UsageKind::Import;
    }
    let before = src[..s].trim_end();
    if before.ends_with("func")
        || before.ends_with("fn")
        || before.ends_with("def")
        || before.ends_with("function")
        || before.ends_with("class")
        || before.ends_with("struct")
        || before.ends_with("interface")
        || before.ends_with("trait")
        || before.ends_with("enum")
        || before.ends_with("type")
    {
        return UsageKind::Declaration;
    }
    let after = src[e..].trim_start();
    if after.starts_with('(') {
        return UsageKind::Call;
    }
    if (after.starts_with('=') && !after.starts_with("==")) || after.starts_with(":=") {
        return UsageKind::Write;
    }
    UsageKind::Read
}

fn classify_usage_line(line_text: &str, _col1: u32) -> UsageKind {
    let t = line_text.trim();
    if t.starts_with("import ") || t.starts_with("use ") || t.starts_with("from ") {
        UsageKind::Import
    } else if t.starts_with("func ")
        || t.starts_with("fn ")
        || t.starts_with("pub fn ")
        || t.starts_with("def ")
        || t.starts_with("class ")
        || t.starts_with("type ")
    {
        UsageKind::Declaration
    } else if t.contains('(') {
        UsageKind::Call
    } else {
        UsageKind::Read
    }
}

/// JetBrains `Alt+Enter`: returns all Quick Fixes, LSP Code Actions, Intentions, and quick refactors at caret.
pub fn context_actions_at_caret(wb: &WorkbenchState) -> Vec<ContextAction> {
    let Some(tab) = wb.active_tab() else {
        return Vec::new();
    };
    let primary = tab.doc.cursors.primary();
    let content = tab.doc.buffer.to_string();
    let mut actions = Vec::new();

    // 1. Live LSP CodeActions (quick fixes, source actions, LSP refactorings).
    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
    if !lsp_lang.is_empty() {
        let (sl, sc) = tab.doc.buffer.byte_to_line_col(primary.start());
        let (el, ec) = tab.doc.buffer.byte_to_line_col(primary.end());
        let abs = wb.workspace_root.join(&tab.rel_path);
        if let Some(lsp_acts) = wb.lsp.code_actions_sync(
            &abs,
            lsp_lang,
            sl as u32 + 1,
            sc as u32 + 1,
            el as u32 + 1,
            ec as u32 + 1,
            Duration::from_millis(180),
        ) {
            for a in lsp_acts {
                if a.edit.is_some() {
                    let kind = if a.kind.as_deref().is_some_and(|k| k.starts_with("quickfix")) {
                        ContextActionKind::QuickFix
                    } else {
                        ContextActionKind::Refactor
                    };
                    actions.push(ContextAction {
                        title: a.title,
                        detail: a.kind.unwrap_or_else(|| "LSP".into()),
                        kind,
                        lsp_edit: a.edit,
                        refactor_plan: None,
                        refactor_action: None,
                    });
                }
            }
        }
    }

    // 2. Built-in instant intentions & quick refactors.
    for quick in [
        RefactorActionId::FlipBinaryExpression,
        RefactorActionId::InvertIf,
        RefactorActionId::ConvertIfToTernary,
        RefactorActionId::ConvertArrowAndFunction,
        RefactorActionId::SplitOrMergeDeclaration,
        RefactorActionId::WrapUnwrapArguments,
        RefactorActionId::GenerateDocComment,
        RefactorActionId::InvertBoolean,
        RefactorActionId::UnwrapStatement,
        RefactorActionId::OptimizeImports,
    ] {
        if let Some(plan) = plan_quick_refactor(
            &content,
            &tab.rel_path,
            primary.start(),
            primary.end(),
            quick,
        ) {
            actions.push(ContextAction {
                title: plan.title.clone(),
                detail: "Intention".into(),
                kind: ContextActionKind::Intention,
                lsp_edit: None,
                refactor_plan: Some(plan),
                refactor_action: Some(quick),
            });
        }
    }

    // 3. Top contextual refactorings right inside Alt+Enter (just like JetBrains!).
    for item in available_refactorings(&content, &tab.rel_path, primary.start(), primary.end()) {
        if matches!(
            item.id,
            RefactorActionId::RenameSymbol
                | RefactorActionId::ExtractVariable
                | RefactorActionId::ExtractMethod
                | RefactorActionId::InlineSymbol
                | RefactorActionId::EncapsulateFields
        ) {
            actions.push(ContextAction {
                title: item.title,
                detail: if item.shortcut.is_empty() {
                    "Refactor".into()
                } else {
                    format!("Refactor · {}", item.shortcut)
                },
                kind: ContextActionKind::Refactor,
                lsp_edit: None,
                refactor_plan: None,
                refactor_action: Some(item.id),
            });
        }
    }

    actions
}

/// Fast occurrence highlights `(start_byte, end_byte)` for the identifier under the active caret.
pub fn occurrences_in_active_file(wb: &WorkbenchState) -> Vec<(usize, usize)> {
    let Some(tab) = wb.active_tab() else {
        return Vec::new();
    };
    if tab.doc.is_large_file() || tab.doc.buffer.len_bytes() > 256 * 1024 {
        return Vec::new();
    }
    let head = tab.doc.cursors.primary().head;
    let content = tab.doc.buffer.to_string();
    let idx_lang = editor_lang_to_index_lang(tab.doc.language);
    let Some((ident, _, _)) = identifier_at(&content, head, idx_lang) else {
        return Vec::new();
    };
    let occs = find_code_ident_occurrences(&content, &ident, idx_lang, 0, content.len());
    if occs.len() < 2 {
        return Vec::new();
    }
    occs
}

/// Converts an LSP `LspWorkspaceEdit` (1-based line/col) into a GLCode `RefactorPlan`.
pub fn lsp_workspace_edit_to_refactor_plan(
    wb: &WorkbenchState,
    title: &str,
    edit: &LspWorkspaceEdit,
) -> RefactorPlan {
    let mut plan = RefactorPlan {
        title: title.to_string(),
        ..Default::default()
    };
    for (uri, lsp_edits) in &edit.changes {
        let Some(abs_path) = glcode_lsp::client::file_uri_to_path(uri) else {
            continue;
        };
        let Some(rel_path) = wb.rel_path_of(&abs_path) else {
            continue;
        };
        let content = if let Some(tab) = wb.open_tabs.iter().find(|t| t.rel_path == rel_path) {
            tab.doc.buffer.to_string()
        } else if let Ok(txt) = std::fs::read_to_string(&abs_path) {
            txt
        } else {
            continue;
        };
        for te in lsp_edits {
            let start = line_col_1based_to_byte(&content, te.start_line, te.start_col);
            let end = line_col_1based_to_byte(&content, te.end_line, te.end_col);
            if start > end || end > content.len() {
                continue;
            }
            let ls = content[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let le = content[start..]
                .find('\n')
                .map(|i| start + i)
                .unwrap_or(content.len());
            plan.edits.push(ReferenceEdit {
                rel_path: rel_path.clone(),
                start,
                end,
                old_text: content[start..end].to_string(),
                new_text: te.new_text.clone(),
                line: te.start_line,
                column: start - ls,
                line_text: content[ls..le].trim_end_matches('\r').to_string(),
                kind: ReferenceKind::Usage,
            });
        }
    }
    plan
}

/// Converts 1-based `(line, col)` (UTF-16/char offset) into a byte offset inside `text`.
pub fn line_col_1based_to_byte(text: &str, line1: u32, col1: u32) -> usize {
    let target_line = line1.saturating_sub(1) as usize;
    let target_col = col1.saturating_sub(1) as usize;
    let mut pos = 0usize;
    for (cur_line, chunk) in text.split_inclusive('\n').enumerate() {
        if cur_line == target_line {
            let clean = chunk.trim_end_matches(['\r', '\n']);
            let mut utf16 = 0usize;
            for (b_idx, ch) in clean.char_indices() {
                if utf16 >= target_col {
                    return pos + b_idx;
                }
                utf16 += ch.len_utf16();
            }
            return pos + clean.len();
        }
        pos += chunk.len();
    }
    text.len()
}

/// Formats `content` using a system formatter (`gofmt`, `rustfmt`, etc.) when LSP formatting is unavailable.
/// Already formatted content is returned as it is.
///
/// `file` is the formatted file's path: the formatter runs in its directory, so it finds the
/// configuration next to the file (`rustfmt.toml`, `pyproject.toml`), and `rustfmt` gets the
/// edition of the file's crate, as `cargo fmt` passes it. `None`: no formatter for the
/// language, or it is not installed. `Err`: the formatter rejected the file (usually a syntax
/// error), with its first message; the file is then left as it is.
pub fn try_external_formatter(
    file: &Path,
    lang: EditorLanguage,
    content: &str,
) -> Option<Result<String, String>> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let edition;
    let (bin, args): (&str, Vec<&str>) = match lang {
        EditorLanguage::Go => ("gofmt", Vec::new()),
        EditorLanguage::Rust => {
            edition = rust_edition(file);
            ("rustfmt", vec!["--edition", edition.as_str()])
        }
        EditorLanguage::Python => ("ruff", vec!["format", "-"]),
        _ => return None,
    };
    let exe = glcode_lsp::resolve_server_binary(bin)?;
    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The nearest existing directory, without the `\\?\` prefix that `cmd.exe` wrappers
    // reject as a working directory.
    if let Some(dir) = file.ancestors().skip(1).find(|d| d.is_dir()) {
        cmd.current_dir(glcode_common::paths::strip_verbatim_prefix(
            dir.to_path_buf(),
        ));
    }
    let mut child = cmd.spawn().ok()?;
    let stdin = child.stdin.take();
    // The input goes in on its own thread: a formatter that writes before it has read
    // everything would otherwise wait for us while we wait for it.
    let out = std::thread::scope(|scope| {
        if let Some(mut stdin) = stdin {
            scope.spawn(move || {
                let _ = stdin.write_all(content.as_bytes());
            });
        }
        child.wait_with_output()
    })
    .ok()?;
    if !out.status.success() {
        return Some(Err(formatter_error(bin, &out)));
    }
    Some(String::from_utf8(out.stdout).map_err(|_| format!("{bin} wrote invalid UTF-8")))
}

/// The line of a failed formatter's stderr that says what is wrong: the first error, else the
/// first line that is not a warning (`rustfmt` warns about nightly options first, `gofmt`
/// prints `<standard input>:3:5: ...`), else the exit status.
fn formatter_error(bin: &str, out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let starts = |line: &str, word: &str| {
        line.get(..word.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(word))
    };
    lines
        .iter()
        .find(|l| starts(l, "error"))
        .or_else(|| lines.iter().find(|l| !starts(l, "warning")))
        .map(|l| l.to_string())
        .unwrap_or_else(|| format!("{bin} exited with {}", out.status))
}

/// The Rust edition of the crate `file` belongs to: `package.edition` of the nearest
/// `Cargo.toml` above it, or for `edition.workspace = true` the `workspace.package.edition`
/// of the workspace manifest. A package without an edition is 2015, as in Cargo; a file
/// outside any crate gets 2021.
fn rust_edition(file: &Path) -> String {
    let mut inherited = false;
    for dir in file.ancestors().skip(1) {
        let manifest = match std::fs::read_to_string(dir.join("Cargo.toml")) {
            Ok(text) => text.parse::<toml::Table>(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            // An unreadable manifest belongs to this crate: don't take an outer one's.
            Err(_) => break,
        };
        // A manifest being edited may not parse.
        let Ok(manifest) = manifest else {
            break;
        };
        if !inherited {
            let Some(package) = manifest.get("package") else {
                // A virtual workspace above the file: no package of it holds the file.
                if manifest.contains_key("workspace") {
                    break;
                }
                continue;
            };
            match package.get("edition") {
                Some(toml::Value::String(edition)) => return edition.clone(),
                // The workspace manifest has it; that may be this very file.
                Some(edition)
                    if edition.get("workspace").and_then(toml::Value::as_bool) == Some(true) =>
                {
                    inherited = true;
                }
                _ => return "2015".to_string(),
            }
        }
        if let Some(workspace) = manifest.get("workspace") {
            let edition = workspace
                .get("package")
                .and_then(|p| p.get("edition"))
                .and_then(toml::Value::as_str);
            // The workspace the crate inherits from: an outer manifest is not it.
            return edition.unwrap_or("2021").to_string();
        }
    }
    "2021".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_editor::{CursorSet, EditorDocument};

    #[cfg(unix)]
    #[test]
    fn formatter_error_names_the_error_not_a_warning() {
        use std::os::unix::process::ExitStatusExt;
        let failed = |stderr: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(256),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let rustfmt = "Warning: can't set `imports_granularity = Crate`, unstable features are \
                       only available in nightly channel.\n\
                       error: this file contains an unclosed delimiter\n --> <stdin>:3:12\n";
        assert_eq!(
            formatter_error("rustfmt", &failed(rustfmt)),
            "error: this file contains an unclosed delimiter"
        );
        let gofmt = "<standard input>:6:2: expected '}', found 'EOF'\n";
        assert_eq!(
            formatter_error("gofmt", &failed(gofmt)),
            "<standard input>:6:2: expected '}', found 'EOF'"
        );
        assert_eq!(
            formatter_error("ruff", &failed("")),
            "ruff exited with exit status: 1"
        );
    }

    #[test]
    fn rust_edition_comes_from_the_crate_or_its_workspace() {
        let root = std::env::temp_dir().join(format!("glcode-edition-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |rel: &str, text: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[package]\nname = \"root\"\nedition.workspace = true\n\n\
             [workspace]\nmembers = [\"own\", \"inherits\"]\n\n\
             [workspace.package]\nedition = \"2024\"\n",
        );
        write(
            "own/Cargo.toml",
            "[package]\nname = \"own\"\nedition = \"2018\"\n",
        );
        write(
            "inherits/Cargo.toml",
            "[package]\nname = \"i\"\nedition = { workspace = true }\n",
        );
        write("old/Cargo.toml", "[package]\nname = \"old\"\n");
        let edition = |rel: &str| rust_edition(&root.join(rel));
        assert_eq!(edition("own/src/lib.rs"), "2018");
        assert_eq!(edition("inherits/src/deep/mod.rs"), "2024");
        // The root package inherits from the workspace table of its own manifest.
        assert_eq!(edition("src/main.rs"), "2024");
        assert_eq!(edition("old/src/lib.rs"), "2015");
        // Neither a manifest that does not parse nor a virtual workspace hands the file to
        // the enclosing crate.
        write("broken/Cargo.toml", "[package\nname = \"broken\"\n");
        write("virtual/Cargo.toml", "[workspace]\nmembers = []\n");
        assert_eq!(edition("broken/src/lib.rs"), "2021");
        assert_eq!(edition("virtual/tools/gen.rs"), "2021");
        assert_eq!(rust_edition(Path::new("/nonexistent/glcode/x.rs")), "2021");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn php_completion_at_end_of_line_does_not_panic() {
        let dir =
            std::env::temp_dir().join(format!("glcode-php-sense-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let php_path = dir.join("index.php");
        std::fs::write(&php_path, "<?php\n$userName = 'a';\necho").expect("write php");

        let mut wb = WorkbenchState::open_workspace(&dir).expect("open workspace");
        wb.open_file("index.php", Some(3)).expect("open index.php");

        // Test every tricky PHP caret position (especially end of line where rel == raw_line.len()).
        for (src, caret_offset) in [
            ("echo", 4usize),
            ("$us", 3),
            ("$userName = 1;\n$us", 18),
            ("$a$b", 4),
            ("$", 1),
            ("$this->db->sel", 14),
            ("$this->", 7),
            ("// привет\n$us", "// привет\n$us".len()),
        ] {
            let mut doc = EditorDocument::from_text(src, EditorLanguage::Php);
            doc.cursors = CursorSet::new(caret_offset);
            wb.active_tab_mut().unwrap().doc = doc;
            let cands = complete_at_caret(&wb, 0);
            if src == "echo" {
                assert!(cands.iter().any(|c| c.label == "echo"));
            } else if src == "$this->db->sel" {
                assert!(cands.iter().any(|c| c.label == "select"));
            } else if src == "$userName = 1;\n$us" {
                assert!(cands.iter().any(|c| c.label == "$userName"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
