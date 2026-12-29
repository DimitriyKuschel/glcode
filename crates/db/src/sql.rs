//! SQL script splitter, schema-aware SQL autocomplete, query history, and
//! EXPLAIN plan parser.

use crate::connection::DbEngineKind;
use crate::error::DbResult;
use crate::schema::SchemaTree;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

/// A single SQL statement sliced out of a script with exact byte offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlStatementSpan {
    pub sql: String,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Splits a SQL script into individual statements, accurately skipping `;`
/// inside single-quoted strings, double-quoted identifiers, backticks,
/// dollar-quoted blocks (`$$...$$`), `--` line comments, and nested `/* */`
/// block comments. Uses standard-SQL quoting (PostgreSQL / SQLite); see
/// [`split_sql_statements_for`] for MySQL rules.
pub fn split_sql_statements(script: &str) -> Vec<SqlStatementSpan> {
    split_with(script, SplitRules::STANDARD)
}

/// `true` when `expr` is one SQL expression with no statement separator and no comment
/// outside string literals (used for the table editor's WHERE filter box).
pub fn is_single_sql_expression(expr: &str, engine: DbEngineKind) -> bool {
    let rules = match engine {
        DbEngineKind::MySql | DbEngineKind::MariaDb => SplitRules::MYSQL,
        _ => SplitRules::STANDARD,
    };
    let bytes = expr.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if rules.backslash_escapes && b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b';' => return false,
            b'-' if bytes.get(i + 1) == Some(&b'-') => return false,
            b'/' if bytes.get(i + 1) == Some(&b'*') => return false,
            b'#' if rules.hash_comments => return false,
            _ => {}
        }
        i += 1;
    }
    quote.is_none()
}

/// Engine-aware variant of [`split_sql_statements`]. MySQL/MariaDB treat `\` as an escape
/// inside string literals (`'it\'s'`) and `#` as a line comment.
pub fn split_sql_statements_for(script: &str, engine: DbEngineKind) -> Vec<SqlStatementSpan> {
    let rules = match engine {
        DbEngineKind::Redis => return redis_commands(script),
        DbEngineKind::MySql | DbEngineKind::MariaDb => SplitRules::MYSQL,
        _ => SplitRules::STANDARD,
    };
    split_with(script, rules)
}

/// The commands of a Redis console: one per line, without blank lines and `#` comments.
fn redis_commands(script: &str) -> Vec<SqlStatementSpan> {
    let mut out = Vec::new();
    let mut line_start = 0;
    for line in script.split_inclusive('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            let start_byte = line_start + (line.len() - line.trim_start().len());
            out.push(SqlStatementSpan {
                sql: trimmed.to_string(),
                start_byte,
                end_byte: start_byte + trimmed.len(),
            });
        }
        line_start += line.len();
    }
    out
}

#[derive(Clone, Copy)]
struct SplitRules {
    backslash_escapes: bool,
    hash_comments: bool,
}

impl SplitRules {
    const STANDARD: Self = Self {
        backslash_escapes: false,
        hash_comments: false,
    };
    const MYSQL: Self = Self {
        backslash_escapes: true,
        hash_comments: true,
    };
}

fn split_with(script: &str, rules: SplitRules) -> Vec<SqlStatementSpan> {
    let bytes = script.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stmt_start = 0usize;
    let mut out = Vec::new();

    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut in_line_comment = false;
    let mut block_comment_depth: usize = 0;
    let mut dollar_tag: Option<String> = None;

    while i < len {
        let b = bytes[i];

        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }

        if block_comment_depth > 0 {
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                block_comment_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                block_comment_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if let Some(tag) = dollar_tag.as_ref() {
            // Byte comparison: `i` may point into a multi-byte character inside the block.
            if bytes[i..].starts_with(tag.as_bytes()) {
                i += tag.len();
                dollar_tag = None;
            } else {
                i += 1;
            }
            continue;
        }

        if in_single {
            if rules.backslash_escapes && b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'\'' {
                if i + 1 < len && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }

        if in_double {
            if rules.backslash_escapes && b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                if i + 1 < len && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
            i += 1;
            continue;
        }

        if in_backtick {
            if b == b'`' {
                if i + 1 < len && bytes[i + 1] == b'`' {
                    i += 2;
                    continue;
                }
                in_backtick = false;
            }
            i += 1;
            continue;
        }

        // Normal SQL code state.
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if rules.hash_comments && b == b'#' {
            in_line_comment = true;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            block_comment_depth = 1;
            i += 2;
            continue;
        }
        if b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = true;
            i += 1;
            continue;
        }
        // `$tag$` opens a dollar quote only at a token start: in `a$b$c` (a valid identifier
        // in several dialects) the `$` belongs to the identifier.
        let prev_is_ident =
            i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'_' | b'$'));
        if b == b'$' && !prev_is_ident {
            if let Some(tag) = parse_dollar_tag(&script[i..]) {
                i += tag.len();
                dollar_tag = Some(tag);
                continue;
            }
        }

        if b == b';' {
            push_trimmed_statement(script, stmt_start, i, rules, &mut out);
            stmt_start = i + 1;
        }
        i += 1;
    }

    if stmt_start < len {
        push_trimmed_statement(script, stmt_start, len, rules, &mut out);
    }

    out
}

fn parse_dollar_tag(slice: &str) -> Option<String> {
    let bytes = slice.as_bytes();
    if bytes.first() != Some(&b'$') {
        return None;
    }
    let mut j = 1usize;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'$' {
            return Some(slice[..=j].to_string());
        }
        if !(b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        j += 1;
    }
    None
}

fn push_trimmed_statement(
    script: &str,
    raw_start: usize,
    raw_end: usize,
    rules: SplitRules,
    out: &mut Vec<SqlStatementSpan>,
) {
    let slice = &script[raw_start..raw_end];
    let lead_ws = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() || is_only_comments(trimmed, rules) {
        return;
    }
    let start_byte = raw_start + lead_ws;
    let end_byte = start_byte + trimmed.len();
    out.push(SqlStatementSpan {
        sql: trimmed.to_string(),
        start_byte,
        end_byte,
    });
}

fn is_only_comments(sql: &str, rules: SplitRules) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-'
            || rules.hash_comments && bytes[i] == b'#'
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            return false;
        }
    }
    true
}

/// Returns the SQL statement at `cursor_byte` (for "Execute Current Statement").
pub fn statement_at_offset(script: &str, cursor_byte: usize) -> Option<SqlStatementSpan> {
    statement_at_offset_in(split_sql_statements(script), script, cursor_byte)
}

/// Engine-aware variant of [`statement_at_offset`].
pub fn statement_at_offset_for(
    script: &str,
    cursor_byte: usize,
    engine: DbEngineKind,
) -> Option<SqlStatementSpan> {
    let statements = split_sql_statements_for(script, engine);
    if engine == DbEngineKind::Redis {
        // The command on the caret's line; on a blank or comment line, the closest one above.
        let at = floor_char_boundary(script, cursor_byte);
        let line_start = script[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_end = script[at..].find('\n').map_or(script.len(), |i| at + i);
        if let Some(hit) = statements
            .iter()
            .find(|s| (line_start..=line_end).contains(&s.start_byte))
        {
            return Some(hit.clone());
        }
    }
    statement_at_offset_in(statements, script, cursor_byte)
}

fn statement_at_offset_in(
    statements: Vec<SqlStatementSpan>,
    script: &str,
    cursor_byte: usize,
) -> Option<SqlStatementSpan> {
    let clamped = cursor_byte.min(script.len());
    if statements.is_empty() {
        return None;
    }

    // Exact hit inside [start_byte, end_byte] (including cursor right after last char or on `;`).
    for stmt in &statements {
        if clamped >= stmt.start_byte && clamped <= stmt.end_byte + 1 {
            return Some(stmt.clone());
        }
    }

    // If cursor is in whitespace before the first statement, pick first; otherwise
    // pick the closest preceding statement.
    let mut best: Option<&SqlStatementSpan> = None;
    for stmt in &statements {
        if stmt.start_byte <= clamped {
            best = Some(stmt);
        }
    }
    best.or_else(|| statements.first()).cloned()
}

/// Completion item category for SQL editor popup rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SqlCompletionKind {
    Keyword,
    Table,
    View,
    Column,
    Function,
    Alias,
}

/// Single completion suggestion returned by [`complete_sql`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlCompletionItem {
    pub label: String,
    pub kind: SqlCompletionKind,
    pub detail: Option<String>,
    pub insert_text: String,
    pub score: i32,
}

const SQL_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "INNER JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "ON",
    "AS",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS NULL",
    "IS NOT NULL",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "EXISTS",
    "GROUP BY",
    "HAVING",
    "ORDER BY",
    "ASC",
    "DESC",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "UNION",
    "UNION ALL",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "RETURNING",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "CREATE INDEX",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "EXPLAIN",
    "EXPLAIN QUERY PLAN",
    "WITH",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
];

const SQL_FUNCTIONS: &[&str] = &[
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "COALESCE",
    "NULLIF",
    "LOWER",
    "UPPER",
    "LENGTH",
    "SUBSTR",
    "TRIM",
    "CAST",
    "CURRENT_TIMESTAMP",
    "CURRENT_DATE",
    "ROUND",
    "ABS",
];

/// Schema-aware SQL completion engine supporting SQL keywords, table/view names,
/// aliased qualified column completion (`u.em`), and columns for tables
/// referenced anywhere in the current statement.
pub fn complete_sql(
    script: &str,
    cursor_byte: usize,
    schema: &SchemaTree,
) -> Vec<SqlCompletionItem> {
    let clamped = floor_char_boundary(script, cursor_byte.min(script.len()));

    // Determine current statement text and cursor offset relative to it.
    let (stmt_text, rel_cursor) = match statement_at_offset(script, clamped) {
        Some(span) if clamped >= span.start_byte && clamped <= span.end_byte + 1 => {
            let rel = (clamped - span.start_byte).min(span.sql.len());
            (span.sql, rel)
        }
        _ => (script.to_string(), clamped),
    };

    let before_cursor = &stmt_text[..floor_char_boundary(&stmt_text, rel_cursor)];
    let (qualifier, prefix) = extract_completion_token(before_cursor);
    let prefix_lower = prefix.to_ascii_lowercase();

    // Parse table references and aliases from the entire statement (so `SELECT u.`
    // already knows `FROM users u` written further right!).
    let (referenced_tables, alias_map) = extract_table_references(&stmt_text, schema);

    let mut items = Vec::new();
    let mut seen: HashSet<(String, SqlCompletionKind)> = HashSet::new();

    // Case 1: Qualified dot completion (`alias.prefix` or `table.prefix`).
    if let Some(qual) = qualifier {
        let qual_lower = qual.to_ascii_lowercase();
        let target_table_name = alias_map
            .get(&qual_lower)
            .map(String::as_str)
            .unwrap_or(qual.as_str());

        if let Some(table) = schema.find_table(target_table_name) {
            for col in &table.columns {
                if let Some(match_bonus) = score_match(&col.name, &prefix_lower) {
                    push_unique(
                        &mut items,
                        &mut seen,
                        SqlCompletionItem {
                            label: col.name.clone(),
                            kind: SqlCompletionKind::Column,
                            detail: Some(format!(
                                "{}.{} ({}{})",
                                table.name,
                                col.name,
                                col.data_type,
                                if col.nullable { "" } else { " NOT NULL" }
                            )),
                            insert_text: col.name.clone(),
                            score: 1000 + match_bonus,
                        },
                    );
                }
            }
        } else if let Some(view) = schema.find_view(target_table_name) {
            for col in &view.columns {
                if let Some(match_bonus) = score_match(&col.name, &prefix_lower) {
                    push_unique(
                        &mut items,
                        &mut seen,
                        SqlCompletionItem {
                            label: col.name.clone(),
                            kind: SqlCompletionKind::Column,
                            detail: Some(format!("{}.{} ({})", view.name, col.name, col.data_type)),
                            insert_text: col.name.clone(),
                            score: 950 + match_bonus,
                        },
                    );
                }
            }
        }

        sort_completions(&mut items);
        return items;
    }

    let context = infer_clause_context(before_cursor, &prefix);

    // Case 2: Table / View suggestions (boosted after FROM / JOIN / INTO / UPDATE).
    let table_base_score = match context {
        ClauseContext::Table => 900,
        _ => 300,
    };
    for table in &schema.tables {
        if let Some(bonus) = score_match(&table.name, &prefix_lower) {
            push_unique(
                &mut items,
                &mut seen,
                SqlCompletionItem {
                    label: table.name.clone(),
                    kind: SqlCompletionKind::Table,
                    detail: Some(format!("table ({} columns)", table.columns.len())),
                    insert_text: table.name.clone(),
                    score: table_base_score + bonus,
                },
            );
        }
    }
    for view in &schema.views {
        if let Some(bonus) = score_match(&view.name, &prefix_lower) {
            push_unique(
                &mut items,
                &mut seen,
                SqlCompletionItem {
                    label: view.name.clone(),
                    kind: SqlCompletionKind::View,
                    detail: Some(format!("view ({} columns)", view.columns.len())),
                    insert_text: view.name.clone(),
                    score: table_base_score - 20 + bonus,
                },
            );
        }
    }

    // Case 3: Columns from referenced tables (boosted in SELECT/WHERE/ON/SET/ORDER/GROUP).
    let col_base_score = match context {
        ClauseContext::Column => 850,
        ClauseContext::Table => 100,
        ClauseContext::General => 450,
    };

    for (alias, real_table) in &alias_map {
        if let Some(bonus) = score_match(alias, &prefix_lower) {
            push_unique(
                &mut items,
                &mut seen,
                SqlCompletionItem {
                    label: alias.clone(),
                    kind: SqlCompletionKind::Alias,
                    detail: Some(format!("alias for {real_table}")),
                    insert_text: alias.clone(),
                    score: col_base_score + 40 + bonus,
                },
            );
        }
    }

    for table_name in &referenced_tables {
        if let Some(table) = schema.find_table(table_name) {
            for col in &table.columns {
                if let Some(bonus) = score_match(&col.name, &prefix_lower) {
                    push_unique(
                        &mut items,
                        &mut seen,
                        SqlCompletionItem {
                            label: col.name.clone(),
                            kind: SqlCompletionKind::Column,
                            detail: Some(format!(
                                "{}.{} ({})",
                                table.name, col.name, col.data_type
                            )),
                            insert_text: col.name.clone(),
                            score: col_base_score + bonus,
                        },
                    );
                }
            }
        } else if let Some(view) = schema.find_view(table_name) {
            for col in &view.columns {
                if let Some(bonus) = score_match(&col.name, &prefix_lower) {
                    push_unique(
                        &mut items,
                        &mut seen,
                        SqlCompletionItem {
                            label: col.name.clone(),
                            kind: SqlCompletionKind::Column,
                            detail: Some(format!("{}.{} ({})", view.name, col.name, col.data_type)),
                            insert_text: col.name.clone(),
                            score: col_base_score - 10 + bonus,
                        },
                    );
                }
            }
        }
    }

    // Case 4: SQL functions (in column/general contexts).
    if context != ClauseContext::Table {
        for &func in SQL_FUNCTIONS {
            if let Some(bonus) = score_match(func, &prefix_lower) {
                push_unique(
                    &mut items,
                    &mut seen,
                    SqlCompletionItem {
                        label: func.to_string(),
                        kind: SqlCompletionKind::Function,
                        detail: Some("SQL function".to_string()),
                        insert_text: format!("{func}()"),
                        score: 400 + bonus,
                    },
                );
            }
        }
    }

    // Case 5: SQL keywords.
    let kw_base = match context {
        ClauseContext::General => 700,
        ClauseContext::Column => 350,
        ClauseContext::Table => 200,
    };
    for &kw in SQL_KEYWORDS {
        if let Some(bonus) = score_match(kw, &prefix_lower) {
            push_unique(
                &mut items,
                &mut seen,
                SqlCompletionItem {
                    label: kw.to_string(),
                    kind: SqlCompletionKind::Keyword,
                    detail: Some("SQL keyword".to_string()),
                    insert_text: kw.to_string(),
                    score: kw_base + bonus,
                },
            );
        }
    }

    sort_completions(&mut items);
    items
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseContext {
    Table,
    Column,
    General,
}

fn infer_clause_context(before_cursor: &str, current_prefix: &str) -> ClauseContext {
    let without_prefix = before_cursor
        .strip_suffix(current_prefix)
        .unwrap_or(before_cursor)
        .trim_end();

    if without_prefix.is_empty() {
        return ClauseContext::General;
    }

    let tokens: Vec<String> = without_prefix
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_uppercase())
        .collect();

    let last = tokens.last().map(String::as_str).unwrap_or("");
    let prev = tokens
        .len()
        .checked_sub(2)
        .and_then(|idx| tokens.get(idx))
        .map(String::as_str)
        .unwrap_or("");

    if matches!(
        last,
        "FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE" | "TRUNCATE" | "DESCRIBE"
    ) {
        return ClauseContext::Table;
    }

    if matches!(
        last,
        "SELECT" | "DISTINCT" | "WHERE" | "ON" | "SET" | "HAVING" | "AND" | "OR"
    ) || (last == "BY" && matches!(prev, "ORDER" | "GROUP"))
    {
        return ClauseContext::Column;
    }

    // Look back at the most recent major clause keyword.
    for tok in tokens.iter().rev() {
        match tok.as_str() {
            "SELECT" | "WHERE" | "ON" | "SET" | "HAVING" | "ORDER" | "GROUP" => {
                return ClauseContext::Column;
            }
            "FROM" | "JOIN" | "INTO" | "UPDATE" => {
                if without_prefix.ends_with(',') {
                    return ClauseContext::Table;
                }
                return ClauseContext::General;
            }
            _ => {}
        }
    }

    ClauseContext::General
}

fn extract_completion_token(before_cursor: &str) -> (Option<String>, String) {
    let bytes = before_cursor.as_bytes();
    let mut start = bytes.len();
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'"' || b == b'`' {
            start -= 1;
        } else {
            break;
        }
    }
    let token = &before_cursor[start..];
    if let Some((qual, pref)) = token.rsplit_once('.') {
        let clean_qual = qual.trim_matches(|c| c == '"' || c == '`').to_string();
        let clean_pref = pref.trim_matches(|c| c == '"' || c == '`').to_string();
        (
            if clean_qual.is_empty() {
                None
            } else {
                Some(clean_qual)
            },
            clean_pref,
        )
    } else {
        (
            None,
            token.trim_matches(|c| c == '"' || c == '`').to_string(),
        )
    }
}

fn extract_table_references(
    stmt: &str,
    schema: &SchemaTree,
) -> (Vec<String>, BTreeMap<String, String>) {
    let re = Regex::new(
        r#"(?i)\b(?:FROM|JOIN|UPDATE|INTO)\s+["`]?([A-Za-z_][A-Za-z0-9_.]*)["`]?(?:\s+(?:AS\s+)?["`]?([A-Za-z_][A-Za-z0-9_]*)["`]?)?"#,
    )
    .expect("valid SQL table reference regex");

    let reserved_after_table: HashSet<&str> = [
        "WHERE",
        "ON",
        "SET",
        "JOIN",
        "INNER",
        "LEFT",
        "RIGHT",
        "FULL",
        "CROSS",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "UNION",
        "VALUES",
        "SELECT",
        "RETURNING",
        "AS",
        "AND",
        "OR",
    ]
    .into_iter()
    .collect();

    let mut tables = Vec::new();
    let mut seen_tables = HashSet::new();
    let mut aliases = BTreeMap::new();

    for caps in re.captures_iter(stmt) {
        let raw_table = caps[1].to_string();
        let bare_table = raw_table
            .rsplit('.')
            .next()
            .unwrap_or(&raw_table)
            .to_string();
        if seen_tables.insert(bare_table.to_ascii_lowercase()) {
            tables.push(bare_table.clone());
        }
        if let Some(alias_m) = caps.get(2) {
            let alias = alias_m.as_str();
            if !reserved_after_table.contains(alias.to_ascii_uppercase().as_str()) {
                aliases.insert(alias.to_ascii_lowercase(), bare_table.clone());
            }
        }
    }

    // Also include explicit table names in alias lookup if user types `users.email`.
    for t in &tables {
        if schema.find_table(t).is_some() || schema.find_view(t).is_some() {
            aliases
                .entry(t.to_ascii_lowercase())
                .or_insert_with(|| t.clone());
        }
    }

    (tables, aliases)
}

fn score_match(candidate: &str, prefix_lower: &str) -> Option<i32> {
    if prefix_lower.is_empty() {
        return Some(0);
    }
    let cand_lower = candidate.to_ascii_lowercase();
    if cand_lower == prefix_lower {
        Some(120)
    } else if cand_lower.starts_with(prefix_lower) {
        Some(80)
    } else if cand_lower.contains(prefix_lower) {
        Some(30)
    } else {
        None
    }
}

fn push_unique(
    items: &mut Vec<SqlCompletionItem>,
    seen: &mut HashSet<(String, SqlCompletionKind)>,
    item: SqlCompletionItem,
) {
    if seen.insert((item.label.to_ascii_lowercase(), item.kind)) {
        items.push(item);
    }
}

fn sort_completions(items: &mut [SqlCompletionItem]) {
    items.sort_by(|a, b| {
        b.score.cmp(&a.score).then_with(|| {
            a.label
                .to_ascii_lowercase()
                .cmp(&b.label.to_ascii_lowercase())
        })
    });
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Recorded SQL execution entry in [`QueryHistory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHistoryEntry {
    pub id: u64,
    pub connection_id: String,
    pub sql: String,
    pub executed_at_unix_ms: u64,
    pub elapsed_ms: u64,
    pub row_count: usize,
    pub success: bool,
    pub error: Option<String>,
}

/// Persistent searchable history of executed SQL queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHistory {
    entries: Vec<QueryHistoryEntry>,
    next_id: u64,
    max_entries: usize,
}

impl QueryHistory {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            next_id: 1,
            max_entries: max_entries.max(1),
        }
    }

    pub fn record(
        &mut self,
        connection_id: impl Into<String>,
        sql: impl Into<String>,
        elapsed_ms: u64,
        row_count: usize,
        success: bool,
        error: Option<String>,
    ) -> &QueryHistoryEntry {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let id = self.next_id;
        self.next_id += 1;

        self.entries.push(QueryHistoryEntry {
            id,
            connection_id: connection_id.into(),
            sql: sql.into(),
            executed_at_unix_ms: now_ms,
            elapsed_ms,
            row_count,
            success,
            error,
        });

        if self.entries.len() > self.max_entries {
            let overflow = self.entries.len() - self.max_entries;
            self.entries.drain(0..overflow);
        }

        self.entries.last().expect("entry was just pushed")
    }

    pub fn entries(&self) -> &[QueryHistoryEntry] {
        &self.entries
    }

    /// Case-insensitive substring search across SQL text and connection IDs,
    /// returning newest matches first.
    pub fn search(&self, query: &str) -> Vec<&QueryHistoryEntry> {
        let needle = query.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .rev()
            .filter(|e| {
                needle.is_empty()
                    || e.sql.to_ascii_lowercase().contains(&needle)
                    || e.connection_id.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn filter_by_connection(&self, connection_id: &str) -> Vec<&QueryHistoryEntry> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.connection_id == connection_id)
            .collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn to_json(&self) -> DbResult<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> DbResult<Self> {
        Ok(serde_json::from_str(json)?)
    }
}

/// Tree node representing a step in a graphical query execution plan (`EXPLAIN`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplainNode {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub operation: String,
    pub detail: String,
    pub estimated_cost: Option<f64>,
    pub estimated_rows: Option<u64>,
    pub children: Vec<ExplainNode>,
}

/// Parses rows returned by SQLite `EXPLAIN QUERY PLAN` (4 columns: `id`,
/// `parent`, `notused`, `detail`) or PostgreSQL text `EXPLAIN` (1 column
/// indented tree) into a hierarchical [`ExplainNode`] forest.
pub fn parse_explain_rows(rows: &[Vec<String>]) -> Vec<ExplainNode> {
    if rows.is_empty() {
        return Vec::new();
    }

    // Format A: SQLite `EXPLAIN QUERY PLAN` -> [id, parent, notused, detail].
    if rows.iter().all(|r| {
        r.len() >= 4 && r[0].trim().parse::<i64>().is_ok() && r[1].trim().parse::<i64>().is_ok()
    }) {
        return parse_sqlite_explain_rows(rows);
    }

    // Format B: PostgreSQL `EXPLAIN` indented text lines (1 column).
    if rows.iter().all(|r| r.len() == 1) {
        return parse_postgres_explain_lines(rows);
    }

    // Format C: Generic tabular EXPLAIN fallback (e.g. MySQL EXPLAIN).
    rows.iter()
        .enumerate()
        .map(|(idx, row)| ExplainNode {
            id: (idx + 1) as i64,
            parent_id: None,
            operation: row.first().cloned().unwrap_or_else(|| "PLAN".to_string()),
            detail: row.join(" | "),
            estimated_cost: None,
            estimated_rows: None,
            children: Vec::new(),
        })
        .collect()
}

fn parse_sqlite_explain_rows(rows: &[Vec<String>]) -> Vec<ExplainNode> {
    let mut nodes: Vec<ExplainNode> = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row[0].trim().parse::<i64>().unwrap_or(0);
        let parent_raw = row[1].trim().parse::<i64>().unwrap_or(0);
        let detail = row[3].trim().to_string();
        let operation = detail
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        nodes.push(ExplainNode {
            id,
            parent_id: if parent_raw == 0 {
                None
            } else {
                Some(parent_raw)
            },
            operation,
            detail,
            estimated_cost: None,
            estimated_rows: None,
            children: Vec::new(),
        });
    }

    build_explain_tree(nodes)
}

fn build_explain_tree(nodes: Vec<ExplainNode>) -> Vec<ExplainNode> {
    let mut children_map: BTreeMap<Option<i64>, Vec<ExplainNode>> = BTreeMap::new();
    let known_ids: HashSet<i64> = nodes.iter().map(|n| n.id).collect();

    for node in nodes {
        let parent_key = node.parent_id.filter(|pid| known_ids.contains(pid));
        children_map.entry(parent_key).or_default().push(node);
    }

    fn attach(
        parent_key: Option<i64>,
        map: &mut BTreeMap<Option<i64>, Vec<ExplainNode>>,
    ) -> Vec<ExplainNode> {
        let mut list = map.remove(&parent_key).unwrap_or_default();
        for node in &mut list {
            node.children = attach(Some(node.id), map);
        }
        list
    }

    attach(None, &mut children_map)
}

fn parse_postgres_explain_lines(rows: &[Vec<String>]) -> Vec<ExplainNode> {
    let cost_re =
        Regex::new(r"\(cost=[0-9.]+\.\.([0-9.]+)\s+rows=([0-9]+)").expect("valid cost regex");
    let mut flat: Vec<(usize, ExplainNode)> = Vec::new();
    let mut stack: Vec<(usize, i64)> = Vec::new();

    for (idx, row) in rows.iter().enumerate() {
        let raw = &row[0];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let cleaned = trimmed.strip_prefix("->").map(str::trim).unwrap_or(trimmed);

        while let Some(&(top_indent, _)) = stack.last() {
            if top_indent >= indent {
                stack.pop();
            } else {
                break;
            }
        }
        let parent_id = stack.last().map(|&(_, id)| id);
        let id = (idx + 1) as i64;

        let (estimated_cost, estimated_rows) = cost_re
            .captures(cleaned)
            .map(|c| (c[1].parse::<f64>().ok(), c[2].parse::<u64>().ok()))
            .unwrap_or((None, None));

        let operation = cleaned
            .split(" on ")
            .next()
            .unwrap_or(cleaned)
            .split('(')
            .next()
            .unwrap_or(cleaned)
            .trim()
            .to_string();

        flat.push((
            indent,
            ExplainNode {
                id,
                parent_id,
                operation,
                detail: cleaned.to_string(),
                estimated_cost,
                estimated_rows,
                children: Vec::new(),
            },
        ));
        stack.push((indent, id));
    }

    let nodes = flat.into_iter().map(|(_, n)| n).collect();
    build_explain_tree(nodes)
}

#[cfg(test)]
mod splitter_tests {
    use super::*;

    fn sqls(v: Vec<SqlStatementSpan>) -> Vec<String> {
        v.into_iter().map(|s| s.sql).collect()
    }

    /// A Redis console runs one command per line (#31): the command at the caret is the
    /// line under it, never the lines below it as extra arguments.
    #[test]
    fn redis_commands_are_lines() {
        let console = "# session cleanup\nDEL session:1\n\n  GET \"user 1\"\nINCR n";
        assert_eq!(
            sqls(split_sql_statements_for(console, DbEngineKind::Redis)),
            ["DEL session:1", "GET \"user 1\"", "INCR n"]
        );
        let at = |needle: &str| {
            let offset = console.find(needle).unwrap();
            statement_at_offset_for(console, offset, DbEngineKind::Redis).map(|s| s.sql)
        };
        assert_eq!(at("DEL").as_deref(), Some("DEL session:1"));
        assert_eq!(at("session:1").as_deref(), Some("DEL session:1"));
        // The start of an indented line, and the end of the last one.
        assert_eq!(at("  GET").as_deref(), Some("GET \"user 1\""));
        let end = statement_at_offset_for(console, console.len(), DbEngineKind::Redis);
        assert_eq!(end.map(|s| s.sql).as_deref(), Some("INCR n"));
        // A blank line takes the command above it; the comment line above all, the first.
        let blank = console.find("\n\n").unwrap() + 1;
        let on_blank = statement_at_offset_for(console, blank, DbEngineKind::Redis);
        assert_eq!(on_blank.map(|s| s.sql).as_deref(), Some("DEL session:1"));
        // An offset inside a multi-byte character does not panic.
        let utf8 = "GET ключ";
        let inside = statement_at_offset_for(utf8, 5, DbEngineKind::Redis);
        assert_eq!(inside.map(|s| s.sql).as_deref(), Some("GET ключ"));
        assert_eq!(at("# session").as_deref(), Some("DEL session:1"));
    }

    #[test]
    fn non_ascii_inside_dollar_quotes_does_not_panic() {
        let script = "CREATE FUNCTION f() RETURNS void AS $$ -- привет; мир\nBEGIN END $$ LANGUAGE plpgsql; SELECT 1;";
        assert_eq!(split_sql_statements(script).len(), 2);
    }

    #[test]
    fn mysql_backslash_escapes_and_hash_comments() {
        let script = "SELECT 'it\\'s; x'; # note; here\nSELECT 2;";
        assert_eq!(
            sqls(split_sql_statements_for(script, DbEngineKind::MySql)),
            vec!["SELECT 'it\\'s; x'", "# note; here\nSELECT 2"]
        );
        // A trailing `#` comment is not a statement.
        assert_eq!(
            sqls(split_sql_statements_for(
                "SELECT 1; # note",
                DbEngineKind::MySql
            )),
            vec!["SELECT 1"]
        );
        // PostgreSQL: backslash is literal, so `'C:\'` ends the string.
        assert_eq!(
            sqls(split_sql_statements("SELECT 'C:\\'; SELECT 2;")),
            vec!["SELECT 'C:\\'", "SELECT 2"]
        );
    }

    #[test]
    fn mysql_statement_at_offset_uses_engine_rules() {
        // An apostrophe in a `#` comment must not swallow the next statements:
        // Run Statement on the SELECT must not also send the DELETE.
        let script = "SELECT 1; # it's a note\nSELECT * FROM t;\nDELETE FROM t;\n";
        let cursor = script.find("SELECT *").unwrap();
        let stmt = statement_at_offset_for(script, cursor, DbEngineKind::MySql).unwrap();
        assert!(stmt.sql.contains("SELECT * FROM t"), "{}", stmt.sql);
        assert!(!stmt.sql.contains("DELETE"), "{}", stmt.sql);

        // A backslash-escaped quote must not cut the first statement short.
        let script = "SELECT 'a\\';b';\nSELECT 3;\n";
        let cursor = script.find("SELECT 3").unwrap();
        let stmt = statement_at_offset_for(script, cursor, DbEngineKind::MySql).unwrap();
        assert_eq!(stmt.sql, "SELECT 3");
    }

    #[test]
    fn dollar_inside_identifier_is_not_a_quote() {
        assert_eq!(
            sqls(split_sql_statements("SELECT a$b$c FROM t; SELECT 2;")),
            vec!["SELECT a$b$c FROM t", "SELECT 2"]
        );
    }
}
