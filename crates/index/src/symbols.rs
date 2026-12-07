//! Structural stub-style symbol extractor (clean-room equivalent of GoLand's Stub Builder).
//!
//! For Go files, uses a real lexical tokenizer (ignoring comments, raw strings,
//! and quoted strings) and brace-skips non-test function bodies so declarations
//! are indexed without building full expression ASTs — the same core insight
//! behind IntelliJ's PSI Stub Trees. For `Test*`/`Fuzz*` functions, inspects the
//! body to discover direct `t.Run(...)` calls and table-driven subtests.

use serde::{Deserialize, Serialize};

use crate::trigram::FileId;

/// Language detected from file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Language {
    Go,
    Rust,
    TypeScript,
    JavaScript,
    Php,
    Python,
    Java,
    Html,
    Css,
    Json,
    Yaml,
    Toml,
    Sql,
    Markdown,
    Other,
}

impl Language {
    pub fn from_path(rel_path: &str) -> Self {
        let ext = rel_path
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "go" => Self::Go,
            "rs" => Self::Rust,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "php" => Self::Php,
            "py" => Self::Python,
            "java" => Self::Java,
            "html" | "htm" | "vue" | "svelte" => Self::Html,
            "css" | "scss" | "less" => Self::Css,
            "json" | "jsonc" | "json5" => Self::Json,
            "yaml" | "yml" => Self::Yaml,
            "toml" => Self::Toml,
            "sql" => Self::Sql,
            "md" | "markdown" => Self::Markdown,
            _ => Self::Other,
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::Go => 1,
            Self::Rust => 2,
            Self::TypeScript => 3,
            Self::JavaScript => 4,
            Self::Php => 5,
            Self::Python => 6,
            Self::Java => 7,
            Self::Html => 8,
            Self::Css => 9,
            Self::Json => 10,
            Self::Yaml => 11,
            Self::Toml => 12,
            Self::Sql => 13,
            Self::Markdown => 14,
            Self::Other => 0,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Go,
            2 => Self::Rust,
            3 => Self::TypeScript,
            4 => Self::JavaScript,
            5 => Self::Php,
            6 => Self::Python,
            7 => Self::Java,
            8 => Self::Html,
            9 => Self::Css,
            10 => Self::Json,
            11 => Self::Yaml,
            12 => Self::Toml,
            13 => Self::Sql,
            14 => Self::Markdown,
            _ => Self::Other,
        }
    }
}

/// Kind of indexed symbol (parallels IntelliJ StubElement categories & LSP SymbolKind).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolKind {
    Package,
    Struct,
    Interface,
    TypeAlias,
    Function,
    Method,
    Constant,
    Variable,
    Test,
    Benchmark,
    Fuzz,
    Example,
    Class,
    Trait,
    Enum,
}

impl SymbolKind {
    pub fn is_type_like(self) -> bool {
        matches!(
            self,
            Self::Struct
                | Self::Interface
                | Self::TypeAlias
                | Self::Class
                | Self::Trait
                | Self::Enum
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::Struct => "struct",
            Self::Interface => "interface",
            Self::TypeAlias => "type",
            Self::Function => "func",
            Self::Method => "method",
            Self::Constant => "const",
            Self::Variable => "var",
            Self::Test => "test",
            Self::Benchmark => "bench",
            Self::Fuzz => "fuzz",
            Self::Example => "example",
            Self::Class => "class",
            Self::Trait => "trait",
            Self::Enum => "enum",
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::Package => 1,
            Self::Struct => 2,
            Self::Interface => 3,
            Self::TypeAlias => 4,
            Self::Function => 5,
            Self::Method => 6,
            Self::Constant => 7,
            Self::Variable => 8,
            Self::Test => 9,
            Self::Benchmark => 10,
            Self::Fuzz => 11,
            Self::Example => 12,
            Self::Class => 13,
            Self::Trait => 14,
            Self::Enum => 15,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Package,
            2 => Self::Struct,
            3 => Self::Interface,
            4 => Self::TypeAlias,
            5 => Self::Function,
            6 => Self::Method,
            7 => Self::Constant,
            8 => Self::Variable,
            9 => Self::Test,
            10 => Self::Benchmark,
            11 => Self::Fuzz,
            12 => Self::Example,
            13 => Self::Class,
            14 => Self::Trait,
            15 => Self::Enum,
            _ => Self::Function,
        }
    }
}

/// Lightweight stub record stored in the symbol index (no full AST retained).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolRecord {
    pub file_id: FileId,
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    pub package: Option<String>,
    pub exported: bool,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
}

/// A discovered Go subtest (`t.Run(...)` or table-driven entry) inside a `Test*` function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoSubtestDiscovery {
    pub parent_test: String,
    pub subtest_name: String,
    pub line: u32,
    pub column: u32,
    pub is_table_driven: bool,
}

/// Complete structural extraction result for a single file.
#[derive(Debug, Default, Clone)]
pub struct FileExtraction {
    pub language: Option<Language>,
    pub package_name: Option<String>,
    pub symbols: Vec<SymbolRecord>,
    pub go_subtests: Vec<GoSubtestDiscovery>,
    pub has_go_main: Option<u32>,
}

/// Extracts stub symbols and Go runnable metadata from a source file.
pub fn extract_file(file_id: FileId, rel_path: &str, content: &str) -> FileExtraction {
    let lang = Language::from_path(rel_path);
    match lang {
        Language::Go => extract_go_file(file_id, rel_path, content),
        Language::Rust => extract_rust_file(file_id, content),
        Language::TypeScript | Language::JavaScript => extract_ts_js_file(file_id, lang, content),
        Language::Php => extract_php_file(file_id, content),
        Language::Python => extract_python_file(file_id, content),
        Language::Java => extract_java_file(file_id, content),
        other => FileExtraction {
            language: Some(other),
            ..Default::default()
        },
    }
}

// ============================================================================
// Go Lexer & Structural Stub Extractor
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Ident(String),
    StringLit(String),
    Punct(char),
    Newline,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    line: u32,
    col: u32,
}

fn tokenize_go(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;
    let mut tokens = Vec::with_capacity(len / 8 + 16);

    while i < len {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' => {
                i += 1;
                col += 1;
            }
            b'\n' => {
                tokens.push(Token {
                    kind: TokKind::Newline,
                    line,
                    col,
                });
                i += 1;
                line += 1;
                col = 1;
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                // Line comment.
                i += 2;
                col += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                    col += 1;
                }
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                // Block comment.
                i += 2;
                col += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        line += 1;
                        col = 1;
                    } else {
                        col += 1;
                    }
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                    col += 2;
                } else {
                    i = len;
                }
            }
            b'"' => {
                let start_line = line;
                let start_col = col;
                i += 1;
                col += 1;
                let mut val = String::new();
                while i < len {
                    let ch = bytes[i];
                    if ch == b'\\' && i + 1 < len {
                        // Decode the escaped character as a whole `char`: stepping a fixed two
                        // bytes would land inside a multi-byte character (`"\é"`) and the next
                        // `&src[i..]` would panic.
                        let esc = src[i + 1..].chars().next().unwrap_or('\\');
                        match esc {
                            'n' => val.push('\n'),
                            't' => val.push('\t'),
                            other => val.push(other),
                        }
                        i += 1 + esc.len_utf8();
                        col += 2;
                        continue;
                    }
                    if ch == b'"' {
                        i += 1;
                        col += 1;
                        break;
                    }
                    if ch == b'\n' {
                        line += 1;
                        col = 1;
                        i += 1;
                        break;
                    }
                    // Decode UTF-8 char safely.
                    let rest = &src[i..];
                    if let Some(c) = rest.chars().next() {
                        val.push(c);
                        i += c.len_utf8();
                        col += 1;
                    } else {
                        i += 1;
                    }
                }
                tokens.push(Token {
                    kind: TokKind::StringLit(val),
                    line: start_line,
                    col: start_col,
                });
            }
            b'`' => {
                let start_line = line;
                let start_col = col;
                i += 1;
                col += 1;
                let mut val = String::new();
                while i < len {
                    if bytes[i] == b'`' {
                        i += 1;
                        col += 1;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        val.push('\n');
                        line += 1;
                        col = 1;
                        i += 1;
                        continue;
                    }
                    let rest = &src[i..];
                    if let Some(c) = rest.chars().next() {
                        val.push(c);
                        i += c.len_utf8();
                        col += 1;
                    } else {
                        i += 1;
                    }
                }
                tokens.push(Token {
                    kind: TokKind::StringLit(val),
                    line: start_line,
                    col: start_col,
                });
            }
            b'\'' => {
                // Rune literal: skip safely.
                i += 1;
                col += 1;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        let esc_len = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                        i += 1 + esc_len;
                        col += 2;
                        continue;
                    }
                    let done = bytes[i] == b'\'' || bytes[i] == b'\n';
                    if bytes[i] == b'\n' {
                        line += 1;
                        col = 1;
                    } else {
                        col += 1;
                    }
                    i += 1;
                    if done {
                        break;
                    }
                }
            }
            _ => {
                let rest = &src[i..];
                if let Some(c) = rest.chars().next() {
                    if c.is_alphabetic() || c == '_' {
                        let start_line = line;
                        let start_col = col;
                        let start_i = i;
                        while i < len {
                            let r = &src[i..];
                            match r.chars().next() {
                                Some(nc) if nc.is_alphanumeric() || nc == '_' => {
                                    i += nc.len_utf8();
                                    col += 1;
                                }
                                _ => break,
                            }
                        }
                        tokens.push(Token {
                            kind: TokKind::Ident(src[start_i..i].to_string()),
                            line: start_line,
                            col: start_col,
                        });
                    } else if c.is_ascii_digit() {
                        while i < len {
                            let ch = bytes[i];
                            if ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'.' {
                                i += 1;
                                col += 1;
                            } else {
                                break;
                            }
                        }
                    } else {
                        tokens.push(Token {
                            kind: TokKind::Punct(c),
                            line,
                            col,
                        });
                        i += c.len_utf8();
                        col += 1;
                    }
                } else {
                    i += 1;
                }
            }
        }
    }

    tokens
}

fn is_go_exported(name: &str) -> bool {
    name.chars()
        .next()
        .map(|c| c.is_uppercase())
        .unwrap_or(false)
}

fn extract_go_file(file_id: FileId, rel_path: &str, content: &str) -> FileExtraction {
    let tokens = tokenize_go(content);
    let is_test_file = rel_path.ends_with("_test.go");
    let mut out = FileExtraction {
        language: Some(Language::Go),
        ..Default::default()
    };

    let mut i = 0usize;
    let mut brace_depth = 0usize;

    while i < tokens.len() {
        match &tokens[i].kind {
            TokKind::Punct('{') => {
                brace_depth += 1;
                i += 1;
            }
            TokKind::Punct('}') => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            TokKind::Ident(kw) if brace_depth == 0 => match kw.as_str() {
                "package" => {
                    if let Some((idx, name, line, col)) = next_ident(&tokens, i + 1) {
                        out.package_name = Some(name.clone());
                        out.symbols.push(SymbolRecord {
                            file_id,
                            name: name.clone(),
                            qualified_name: name.clone(),
                            kind: SymbolKind::Package,
                            container: None,
                            package: Some(name),
                            exported: true,
                            line,
                            column: col,
                        });
                        i = idx + 1;
                    } else {
                        i += 1;
                    }
                }
                "type" => {
                    i = parse_go_type_decl(
                        file_id,
                        &tokens,
                        i + 1,
                        out.package_name.as_deref(),
                        &mut out.symbols,
                    );
                }
                "func" => {
                    i = parse_go_func_decl(file_id, is_test_file, &tokens, i + 1, &mut out);
                }
                "const" => {
                    i = parse_go_value_decl(
                        file_id,
                        &tokens,
                        i + 1,
                        SymbolKind::Constant,
                        out.package_name.as_deref(),
                        &mut out.symbols,
                    );
                }
                "var" => {
                    i = parse_go_value_decl(
                        file_id,
                        &tokens,
                        i + 1,
                        SymbolKind::Variable,
                        out.package_name.as_deref(),
                        &mut out.symbols,
                    );
                }
                _ => i += 1,
            },
            _ => i += 1,
        }
    }

    out
}

fn skip_newlines(tokens: &[Token], mut i: usize) -> usize {
    while i < tokens.len() && matches!(tokens[i].kind, TokKind::Newline) {
        i += 1;
    }
    i
}

fn next_ident(tokens: &[Token], start: usize) -> Option<(usize, String, u32, u32)> {
    let i = skip_newlines(tokens, start);
    if let Some(tok) = tokens.get(i) {
        if let TokKind::Ident(name) = &tok.kind {
            return Some((i, name.clone(), tok.line, tok.col));
        }
    }
    None
}

fn skip_balanced(tokens: &[Token], start: usize, open: char, close: char) -> usize {
    let mut i = start;
    if !matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct(c)) if *c == open) {
        return i;
    }
    let mut depth = 0usize;
    while i < tokens.len() {
        if let TokKind::Punct(c) = tokens[i].kind {
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
        }
        i += 1;
    }
    i
}

fn parse_go_type_decl(
    file_id: FileId,
    tokens: &[Token],
    start: usize,
    pkg: Option<&str>,
    symbols: &mut Vec<SymbolRecord>,
) -> usize {
    let mut i = skip_newlines(tokens, start);
    if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('('))) {
        i += 1;
        while i < tokens.len() {
            i = skip_newlines(tokens, i);
            if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct(')'))) {
                return i + 1;
            }
            let next = parse_single_go_type_spec(file_id, tokens, i, pkg, symbols);
            if next <= i {
                i += 1;
            } else {
                i = next;
            }
        }
        i
    } else {
        parse_single_go_type_spec(file_id, tokens, i, pkg, symbols)
    }
}

fn parse_single_go_type_spec(
    file_id: FileId,
    tokens: &[Token],
    start: usize,
    pkg: Option<&str>,
    symbols: &mut Vec<SymbolRecord>,
) -> usize {
    let mut i = skip_newlines(tokens, start);
    let (name, line, col) = match tokens.get(i) {
        Some(Token {
            kind: TokKind::Ident(n),
            line,
            col,
        }) => (n.clone(), *line, *col),
        _ => return i + 1,
    };
    i += 1;

    // Optional generic type parameters: `type Box[T any] struct { ... }`
    if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('['))) {
        i = skip_balanced(tokens, i, '[', ']');
    }

    // Optional alias `=`
    let mut kind = SymbolKind::TypeAlias;
    if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('='))) {
        i += 1;
    }

    if let Some(Token {
        kind: TokKind::Ident(ty_kw),
        ..
    }) = tokens.get(i)
    {
        if ty_kw == "struct" {
            kind = SymbolKind::Struct;
            i += 1;
        } else if ty_kw == "interface" {
            kind = SymbolKind::Interface;
            i += 1;
        }
    }

    let qualified_name = match pkg {
        Some(p) => format!("{p}.{name}"),
        None => name.clone(),
    };
    symbols.push(SymbolRecord {
        file_id,
        name: name.clone(),
        qualified_name,
        kind,
        container: None,
        package: pkg.map(|s| s.to_string()),
        exported: is_go_exported(&name),
        line,
        column: col,
    });

    // Skip struct/interface body or rest of type spec line.
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::Punct('{') => {
                i = skip_balanced(tokens, i, '{', '}');
                return i;
            }
            TokKind::Newline | TokKind::Punct(')') => return i,
            _ => i += 1,
        }
    }
    i
}

fn parse_go_func_decl(
    file_id: FileId,
    is_test_file: bool,
    tokens: &[Token],
    start: usize,
    out: &mut FileExtraction,
) -> usize {
    let pkg_owned = out.package_name.clone();
    let pkg = pkg_owned.as_deref();
    let mut i = skip_newlines(tokens, start);
    let mut receiver: Option<String> = None;

    // Method receiver: `func (s *TokenService) IssueToken(...)`
    if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('('))) {
        let recv_end = skip_balanced(tokens, i, '(', ')');
        receiver = extract_receiver_type(&tokens[i..recv_end]);
        i = skip_newlines(tokens, recv_end);
    }

    let (name, line, col) = match tokens.get(i) {
        Some(Token {
            kind: TokKind::Ident(n),
            line,
            col,
        }) => (n.clone(), *line, *col),
        _ => return i,
    };
    i += 1;

    // Optional generic type parameters: `func Map[T any, U any](...)`
    if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('['))) {
        i = skip_balanced(tokens, i, '[', ']');
    }

    // Parameter list
    let params_start = i;
    let params_end = if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('('))) {
        skip_balanced(tokens, i, '(', ')')
    } else {
        i
    };
    i = params_end;

    // Classify Go runnable functions when free function (no receiver).
    let kind = if receiver.is_some() {
        SymbolKind::Method
    } else if is_test_file && name.starts_with("Test") && name != "TestMain" {
        SymbolKind::Test
    } else if is_test_file && name.starts_with("Benchmark") {
        SymbolKind::Benchmark
    } else if is_test_file && name.starts_with("Fuzz") {
        SymbolKind::Fuzz
    } else if is_test_file && name.starts_with("Example") {
        SymbolKind::Example
    } else {
        SymbolKind::Function
    };

    if receiver.is_none() && name == "main" && pkg == Some("main") {
        out.has_go_main = Some(line);
    }

    let qualified_name = match (&receiver, pkg) {
        (Some(r), Some(p)) => format!("{p}.{r}.{name}"),
        (Some(r), None) => format!("{r}.{name}"),
        (None, Some(p)) => format!("{p}.{name}"),
        (None, None) => name.clone(),
    };

    out.symbols.push(SymbolRecord {
        file_id,
        name: name.clone(),
        qualified_name,
        kind,
        container: receiver.clone(),
        package: pkg.map(|s| s.to_string()),
        exported: is_go_exported(&name),
        line,
        column: col,
    });

    // Advance to function body `{` (if not a bodyless forward declaration).
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::Punct('{') => {
                let body_start = i;
                let body_end = skip_balanced(tokens, body_start, '{', '}');
                if matches!(kind, SymbolKind::Test | SymbolKind::Fuzz) {
                    let t_param = extract_first_param_name(&tokens[params_start..params_end])
                        .unwrap_or_else(|| "t".to_string());
                    discover_go_subtests(
                        &name,
                        &t_param,
                        &tokens[body_start..body_end],
                        &mut out.go_subtests,
                    );
                }
                return body_end;
            }
            TokKind::Newline => {
                // In Go, `{` must be on the same line as the signature.
                return i + 1;
            }
            _ => i += 1,
        }
    }

    i
}

fn extract_receiver_type(recv_tokens: &[Token]) -> Option<String> {
    // Handles `(s *TokenService)`, `(*TokenService)`, `(s TokenService[T])`.
    let mut last_ident: Option<String> = None;
    let mut i = 0usize;
    while i < recv_tokens.len() {
        match &recv_tokens[i].kind {
            TokKind::Punct('[') => {
                i = skip_balanced(recv_tokens, i, '[', ']');
            }
            TokKind::Ident(id) => {
                last_ident = Some(id.clone());
                i += 1;
            }
            _ => i += 1,
        }
    }
    last_ident
}

fn extract_first_param_name(param_tokens: &[Token]) -> Option<String> {
    for tok in param_tokens {
        if let TokKind::Ident(id) = &tok.kind {
            return Some(id.clone());
        }
    }
    None
}

fn parse_go_value_decl(
    file_id: FileId,
    tokens: &[Token],
    start: usize,
    kind: SymbolKind,
    pkg: Option<&str>,
    symbols: &mut Vec<SymbolRecord>,
) -> usize {
    let mut i = skip_newlines(tokens, start);
    if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct('('))) {
        i += 1;
        while i < tokens.len() {
            i = skip_newlines(tokens, i);
            if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct(')'))) {
                return i + 1;
            }
            i = parse_value_spec_line(file_id, tokens, i, kind, pkg, symbols, true);
        }
        i
    } else {
        parse_value_spec_line(file_id, tokens, i, kind, pkg, symbols, false)
    }
}

fn parse_value_spec_line(
    file_id: FileId,
    tokens: &[Token],
    start: usize,
    kind: SymbolKind,
    pkg: Option<&str>,
    symbols: &mut Vec<SymbolRecord>,
    in_group: bool,
) -> usize {
    let mut i = start;
    // Collect comma-separated identifiers before type or `=`.
    loop {
        match tokens.get(i) {
            Some(Token {
                kind: TokKind::Ident(name),
                line,
                col,
            }) if name != "_" => {
                let qualified_name = match pkg {
                    Some(p) => format!("{p}.{name}"),
                    None => name.clone(),
                };
                symbols.push(SymbolRecord {
                    file_id,
                    name: name.clone(),
                    qualified_name,
                    kind,
                    container: None,
                    package: pkg.map(|s| s.to_string()),
                    exported: is_go_exported(name),
                    line: *line,
                    column: *col,
                });
                i += 1;
                if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Punct(','))) {
                    i += 1;
                    continue;
                }
                break;
            }
            _ => break,
        }
    }

    // Advance to end of declaration (respecting balanced braces/parens for struct/func literals).
    while i < tokens.len() {
        match tokens[i].kind {
            TokKind::Punct('{') => i = skip_balanced(tokens, i, '{', '}'),
            TokKind::Punct('(') => i = skip_balanced(tokens, i, '(', ')'),
            TokKind::Punct(')') if in_group => return i,
            TokKind::Newline => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// Discovers direct `t.Run("literal", ...)` calls and GoLand-style table-driven subtests
/// (`[]struct{ name string ... }{ {name: "case", ...} }` or `map[string]struct{...}{ "case": {...} }`).
fn discover_go_subtests(
    parent_test: &str,
    t_param: &str,
    body: &[Token],
    out: &mut Vec<GoSubtestDiscovery>,
) {
    let mut has_dynamic_t_run = false;
    let mut name_field_hints: Vec<String> = Vec::new();

    // Pass 1: find direct `t.Run("literal", ...)` and detect dynamic `t.Run(tc.name, ...)`.
    let mut i = 0usize;
    while i + 4 < body.len() {
        let is_t_run = matches!(&body[i].kind, TokKind::Ident(id) if id == t_param)
            && matches!(body[i + 1].kind, TokKind::Punct('.'))
            && matches!(&body[i + 2].kind, TokKind::Ident(m) if m == "Run")
            && matches!(body[i + 3].kind, TokKind::Punct('('));

        if is_t_run {
            let arg_idx = skip_newlines(body, i + 4);
            match body.get(arg_idx) {
                Some(Token {
                    kind: TokKind::StringLit(sub_name),
                    line,
                    col,
                }) => {
                    out.push(GoSubtestDiscovery {
                        parent_test: parent_test.to_string(),
                        subtest_name: sub_name.clone(),
                        line: *line,
                        column: *col,
                        is_table_driven: false,
                    });
                }
                Some(Token {
                    kind: TokKind::Ident(_),
                    ..
                }) => {
                    has_dynamic_t_run = true;
                    // Check `tc.name` pattern to record the exact struct field name used for subtests.
                    if matches!(
                        body.get(arg_idx + 1).map(|t| &t.kind),
                        Some(TokKind::Punct('.'))
                    ) {
                        if let Some(Token {
                            kind: TokKind::Ident(field),
                            ..
                        }) = body.get(arg_idx + 2)
                        {
                            if !name_field_hints.contains(field) {
                                name_field_hints.push(field.clone());
                            }
                        }
                    }
                }
                _ => {
                    has_dynamic_t_run = true;
                }
            }
            i += 4;
        } else {
            i += 1;
        }
    }

    if !has_dynamic_t_run {
        return;
    }

    if name_field_hints.is_empty() {
        name_field_hints.push("name".to_string());
    }

    // Pass 2: find slice-of-struct or map[string]struct table literals in the same function.
    i = 0;
    while i < body.len() {
        // Pattern A: `[]struct { ... } { {name: "...", ...}, ... }`
        if matches!(body[i].kind, TokKind::Punct('['))
            && matches!(body.get(i + 1).map(|t| &t.kind), Some(TokKind::Punct(']')))
            && matches!(body.get(i + 2).map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "struct")
        {
            let mut j = skip_newlines(body, i + 3);
            if matches!(body.get(j).map(|t| &t.kind), Some(TokKind::Punct('{'))) {
                j = skip_balanced(body, j, '{', '}');
                j = skip_newlines(body, j);
                if matches!(body.get(j).map(|t| &t.kind), Some(TokKind::Punct('{'))) {
                    let lit_end = skip_balanced(body, j, '{', '}');
                    extract_slice_table_cases(
                        parent_test,
                        inner_tokens(body, j, lit_end),
                        &name_field_hints,
                        out,
                    );
                    i = lit_end;
                    continue;
                }
            }
        }

        // Pattern B: `map[string]struct { ... } { "case": { ... }, ... }`
        if matches!(&body[i].kind, TokKind::Ident(s) if s == "map")
            && matches!(body.get(i + 1).map(|t| &t.kind), Some(TokKind::Punct('[')))
            && matches!(body.get(i + 2).map(|t| &t.kind), Some(TokKind::Ident(k)) if k == "string")
            && matches!(body.get(i + 3).map(|t| &t.kind), Some(TokKind::Punct(']')))
            && matches!(body.get(i + 4).map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "struct")
        {
            let mut j = skip_newlines(body, i + 5);
            if matches!(body.get(j).map(|t| &t.kind), Some(TokKind::Punct('{'))) {
                j = skip_balanced(body, j, '{', '}');
                j = skip_newlines(body, j);
                if matches!(body.get(j).map(|t| &t.kind), Some(TokKind::Punct('{'))) {
                    let lit_end = skip_balanced(body, j, '{', '}');
                    extract_map_table_cases(parent_test, inner_tokens(body, j, lit_end), out);
                    i = lit_end;
                    continue;
                }
            }
        }

        i += 1;
    }
}

/// Tokens strictly between the opening brace at `open` and the end index returned by
/// `skip_balanced` (one past the closing brace). Safe for unterminated literals while the user
/// is still typing, where `end` may be `open + 1`.
fn inner_tokens(tokens: &[Token], open: usize, end: usize) -> &[Token] {
    let start = (open + 1).min(tokens.len());
    let stop = end.saturating_sub(1).clamp(start, tokens.len());
    &tokens[start..stop]
}

fn extract_slice_table_cases(
    parent_test: &str,
    entries: &[Token],
    name_fields: &[String],
    out: &mut Vec<GoSubtestDiscovery>,
) {
    let mut i = 0usize;
    while i < entries.len() {
        if matches!(entries[i].kind, TokKind::Punct('{')) {
            let entry_end = skip_balanced(entries, i, '{', '}');
            let inner = inner_tokens(entries, i, entry_end);
            if let Some((case_name, line, col)) = extract_struct_entry_name(inner, name_fields) {
                out.push(GoSubtestDiscovery {
                    parent_test: parent_test.to_string(),
                    subtest_name: case_name,
                    line,
                    column: col,
                    is_table_driven: true,
                });
            }
            i = entry_end;
        } else {
            i += 1;
        }
    }
}

fn extract_struct_entry_name(
    inner: &[Token],
    name_fields: &[String],
) -> Option<(String, u32, u32)> {
    // Prefer keyed field matching `name_fields`, e.g., `name: "valid user"`.
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < inner.len() {
        match &inner[i].kind {
            TokKind::Punct('{') | TokKind::Punct('(') | TokKind::Punct('[') => depth += 1,
            TokKind::Punct('}') | TokKind::Punct(')') | TokKind::Punct(']') => {
                depth = depth.saturating_sub(1);
            }
            TokKind::Ident(field) if depth == 0 && name_fields.iter().any(|f| f == field) => {
                if matches!(inner.get(i + 1).map(|t| &t.kind), Some(TokKind::Punct(':'))) {
                    let val_idx = skip_newlines(inner, i + 2);
                    if let Some(Token {
                        kind: TokKind::StringLit(val),
                        line,
                        col,
                    }) = inner.get(val_idx)
                    {
                        return Some((val.clone(), *line, *col));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    // Fallback: positional first field string literal `{ "valid user", ... }`.
    let first = skip_newlines(inner, 0);
    if let Some(Token {
        kind: TokKind::StringLit(val),
        line,
        col,
    }) = inner.get(first)
    {
        return Some((val.clone(), *line, *col));
    }

    None
}

fn extract_map_table_cases(
    parent_test: &str,
    entries: &[Token],
    out: &mut Vec<GoSubtestDiscovery>,
) {
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < entries.len() {
        match &entries[i].kind {
            TokKind::Punct('{') => depth += 1,
            TokKind::Punct('}') => depth = depth.saturating_sub(1),
            TokKind::StringLit(case_name) if depth == 0 => {
                if matches!(
                    entries.get(i + 1).map(|t| &t.kind),
                    Some(TokKind::Punct(':'))
                ) {
                    out.push(GoSubtestDiscovery {
                        parent_test: parent_test.to_string(),
                        subtest_name: case_name.clone(),
                        line: entries[i].line,
                        column: entries[i].col,
                        is_table_driven: true,
                    });
                }
            }
            _ => {}
        }
        i += 1;
    }
}

// ============================================================================
// Lightweight Polyglot Extractors (Rust / TS / JS / PHP / Python)
// ============================================================================

fn extract_rust_file(file_id: FileId, content: &str) -> FileExtraction {
    let mut out = FileExtraction {
        language: Some(Language::Rust),
        ..Default::default()
    };
    let mut next_is_test = false;
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed == "#[test]" || trimmed == "#[tokio::test]" || trimmed.starts_with("#[test]") {
            next_is_test = true;
            continue;
        }
        let exported = trimmed.starts_with("pub ");
        let rest = strip_rust_vis(trimmed);
        let pairs: &[(&str, SymbolKind)] = &[
            ("struct ", SymbolKind::Struct),
            ("enum ", SymbolKind::Enum),
            ("trait ", SymbolKind::Trait),
            ("fn ", SymbolKind::Function),
            ("async fn ", SymbolKind::Function),
            ("const ", SymbolKind::Constant),
            ("type ", SymbolKind::TypeAlias),
        ];
        for &(prefix, mut kind) in pairs {
            if let Some(after) = rest.strip_prefix(prefix) {
                if kind == SymbolKind::Function && next_is_test {
                    kind = SymbolKind::Test;
                    next_is_test = false;
                }
                if let Some(name) = take_ident(after) {
                    let col = line.find(name).unwrap_or(0) as u32 + 1;
                    out.symbols.push(SymbolRecord {
                        file_id,
                        name: name.to_string(),
                        qualified_name: name.to_string(),
                        kind,
                        container: None,
                        package: None,
                        exported,
                        line: idx as u32 + 1,
                        column: col,
                    });
                }
                break;
            }
        }
        if !trimmed.starts_with("#[") && !trimmed.is_empty() && !trimmed.starts_with("//") {
            next_is_test = false;
        }
    }
    out
}

fn extract_java_file(file_id: FileId, content: &str) -> FileExtraction {
    let mut out = FileExtraction {
        language: Some(Language::Java),
        ..Default::default()
    };
    let mut next_is_test = false;
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(pkg) = trimmed
            .strip_prefix("package ")
            .and_then(|s| s.strip_suffix(';'))
        {
            out.package_name = Some(pkg.trim().to_string());
            continue;
        }
        if trimmed == "@Test" || trimmed.starts_with("@Test(") {
            next_is_test = true;
            continue;
        }
        let exported = trimmed.starts_with("public ");
        for (kw, kind) in [
            ("class ", SymbolKind::Class),
            ("interface ", SymbolKind::Interface),
            ("enum ", SymbolKind::Enum),
            ("record ", SymbolKind::Struct),
        ] {
            if let Some(pos) = trimmed.find(kw) {
                let after = &trimmed[pos + kw.len()..];
                if let Some(name) = take_ident(after) {
                    out.symbols.push(SymbolRecord {
                        file_id,
                        name: name.to_string(),
                        qualified_name: name.to_string(),
                        kind,
                        container: None,
                        package: out.package_name.clone(),
                        exported,
                        line: idx as u32 + 1,
                        column: line.find(name).unwrap_or(0) as u32 + 1,
                    });
                }
            }
        }
        if next_is_test && trimmed.contains('(') && !trimmed.starts_with('@') {
            if let Some(before_paren) = trimmed.split('(').next() {
                if let Some(method_name) = before_paren.split_whitespace().last() {
                    if let Some(name) = take_ident(method_name) {
                        out.symbols.push(SymbolRecord {
                            file_id,
                            name: name.to_string(),
                            qualified_name: name.to_string(),
                            kind: SymbolKind::Test,
                            container: None,
                            package: out.package_name.clone(),
                            exported,
                            line: idx as u32 + 1,
                            column: line.find(name).unwrap_or(0) as u32 + 1,
                        });
                    }
                }
            }
            next_is_test = false;
        }
    }
    out
}

fn strip_rust_vis(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("pub(") {
        if let Some(end) = rest.find(')') {
            return rest[end + 1..].trim_start();
        }
    }
    s.strip_prefix("pub ").map(|r| r.trim_start()).unwrap_or(s)
}

fn extract_ts_js_file(file_id: FileId, lang: Language, content: &str) -> FileExtraction {
    let mut out = FileExtraction {
        language: Some(lang),
        ..Default::default()
    };
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let exported = trimmed.starts_with("export ");
        let rest = trimmed
            .strip_prefix("export ")
            .unwrap_or(trimmed)
            .strip_prefix("default ")
            .unwrap_or_else(|| trimmed.strip_prefix("export ").unwrap_or(trimmed))
            .strip_prefix("async ")
            .unwrap_or_else(|| {
                trimmed
                    .strip_prefix("export ")
                    .unwrap_or(trimmed)
                    .strip_prefix("default ")
                    .unwrap_or_else(|| trimmed.strip_prefix("export ").unwrap_or(trimmed))
            });
        let pairs: &[(&str, SymbolKind)] = &[
            ("interface ", SymbolKind::Interface),
            ("class ", SymbolKind::Class),
            ("type ", SymbolKind::TypeAlias),
            ("enum ", SymbolKind::Enum),
            ("function ", SymbolKind::Function),
        ];
        for &(prefix, kind) in pairs {
            if let Some(after) = rest.strip_prefix(prefix) {
                if let Some(name) = take_ident(after) {
                    let col = line.find(name).unwrap_or(0) as u32 + 1;
                    out.symbols.push(SymbolRecord {
                        file_id,
                        name: name.to_string(),
                        qualified_name: name.to_string(),
                        kind,
                        container: None,
                        package: None,
                        exported,
                        line: idx as u32 + 1,
                        column: col,
                    });
                }
                break;
            }
        }
    }
    out
}

fn extract_php_file(file_id: FileId, content: &str) -> FileExtraction {
    let mut out = FileExtraction {
        language: Some(Language::Php),
        ..Default::default()
    };
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let pairs: &[(&str, SymbolKind)] = &[
            ("class ", SymbolKind::Class),
            ("final class ", SymbolKind::Class),
            ("abstract class ", SymbolKind::Class),
            ("interface ", SymbolKind::Interface),
            ("trait ", SymbolKind::Trait),
            ("function ", SymbolKind::Function),
            ("public function ", SymbolKind::Method),
            ("protected function ", SymbolKind::Method),
            ("private function ", SymbolKind::Method),
        ];
        for &(prefix, kind) in pairs {
            if let Some(after) = trimmed.strip_prefix(prefix) {
                if let Some(name) = take_ident(after) {
                    let col = line.find(name).unwrap_or(0) as u32 + 1;
                    out.symbols.push(SymbolRecord {
                        file_id,
                        name: name.to_string(),
                        qualified_name: name.to_string(),
                        kind,
                        container: None,
                        package: None,
                        exported: !trimmed.starts_with("private "),
                        line: idx as u32 + 1,
                        column: col,
                    });
                }
                break;
            }
        }
    }
    out
}

fn extract_python_file(file_id: FileId, content: &str) -> FileExtraction {
    let mut out = FileExtraction {
        language: Some(Language::Python),
        ..Default::default()
    };
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let pairs: &[(&str, SymbolKind)] = &[
            ("class ", SymbolKind::Class),
            ("def ", SymbolKind::Function),
            ("async def ", SymbolKind::Function),
        ];
        for &(prefix, kind) in pairs {
            if let Some(after) = trimmed.strip_prefix(prefix) {
                if let Some(name) = take_ident(after) {
                    let col = line.find(name).unwrap_or(0) as u32 + 1;
                    out.symbols.push(SymbolRecord {
                        file_id,
                        name: name.to_string(),
                        qualified_name: name.to_string(),
                        kind,
                        container: None,
                        package: None,
                        exported: !name.starts_with('_'),
                        line: idx as u32 + 1,
                        column: col,
                    });
                }
                break;
            }
        }
    }
    out
}

fn take_ident(s: &str) -> Option<&str> {
    let end = s
        .char_indices()
        .take_while(|&(idx, c)| {
            if idx == 0 {
                c.is_alphabetic() || c == '_'
            } else {
                c.is_alphanumeric() || c == '_'
            }
        })
        .last()
        .map(|(idx, c)| idx + c.len_utf8())?;
    Some(&s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_go_declarations_and_skips_commented_fakes() {
        let src = r#"package auth

// func FakeInComment() {}
/* type FakeStruct struct {} */

const (
    TokenPrefix = "glc_"
    maxLen      = 64
)

type Authenticator interface {
    Verify(tok string) error
}

type TokenService struct {
    secret string
}

func (s *TokenService) IssueToken(user string) string {
    s2 := "func FakeInString() {}"
    return s2
}
"#;
        let ext = extract_file(0, "internal/auth/service.go", src);
        assert_eq!(ext.package_name.as_deref(), Some("auth"));
        let names: Vec<(&str, SymbolKind)> = ext
            .symbols
            .iter()
            .map(|s| (s.name.as_str(), s.kind))
            .collect();
        assert!(names.contains(&("TokenPrefix", SymbolKind::Constant)));
        assert!(names.contains(&("Authenticator", SymbolKind::Interface)));
        assert!(names.contains(&("TokenService", SymbolKind::Struct)));
        assert!(names.contains(&("IssueToken", SymbolKind::Method)));
        assert!(!names.iter().any(|(n, _)| n.contains("Fake")));
    }

    #[test]
    fn discovers_table_driven_and_direct_go_subtests() {
        let src = r#"package auth
import "testing"

func TestAuth(t *testing.T) {
    cases := []struct {
        name string
    }{
        {name: "valid user"},
        {name: "empty user"},
    }
    for _, tc := range cases {
        t.Run(tc.name, func(t *testing.T) {})
    }
    t.Run("direct case", func(t *testing.T) {})
}
"#;
        let ext = extract_file(0, "internal/auth/auth_test.go", src);
        assert_eq!(ext.go_subtests.len(), 3);
        assert_eq!(ext.go_subtests[0].subtest_name, "direct case");
        assert!(!ext.go_subtests[0].is_table_driven);
        assert_eq!(ext.go_subtests[1].subtest_name, "valid user");
        assert!(ext.go_subtests[1].is_table_driven);
        assert_eq!(ext.go_subtests[2].subtest_name, "empty user");
        assert!(ext.go_subtests[2].is_table_driven);
    }
}
