//! Multi-language Optimize Imports (`Ctrl+Alt+O`) and structural Reformat Code (`Ctrl+Alt+L`)
//! supporting Go, Rust, TypeScript, JavaScript, PHP, Python, and Java.

use std::collections::{BTreeSet, HashSet};

use crate::refactor::{ReferenceEdit, ReferenceKind};
use crate::symbols::Language;

/// Builds a boolean code mask where `true` means byte `i` is executable code (not inside a
/// string literal or comment). Works for Go, Rust, TS/JS, PHP, Python, Java, CSS, SQL.
pub fn build_code_mask(src: &str, lang: Language) -> Vec<bool> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut mask = vec![true; len];
    let mut i = 0usize;

    let has_hash_comments = matches!(
        lang,
        Language::Python | Language::Php | Language::Yaml | Language::Toml
    );
    let has_slash_comments = !matches!(lang, Language::Python | Language::Yaml | Language::Toml);
    let has_backtick_strings = matches!(
        lang,
        Language::Go | Language::TypeScript | Language::JavaScript
    );
    let has_triple_quotes = matches!(lang, Language::Python);

    // End of the code before `i`: what a `/` means in JS depends on it. Comments do not count.
    let mut code_end = 0usize;
    let mut comment_end = 0usize;

    while i < len {
        let b = bytes[i];
        if i != comment_end && !bytes[i - 1].is_ascii_whitespace() {
            code_end = i;
        }

        // Line comment `//`, but not the one in an unquoted CSS `url(https://...)`
        if has_slash_comments
            && b == b'/'
            && i + 1 < len
            && bytes[i + 1] == b'/'
            && !(lang == Language::Css && i > 0 && matches!(bytes[i - 1], b':' | b'('))
        {
            while i < len && bytes[i] != b'\n' {
                mask[i] = false;
                i += 1;
            }
            comment_end = i;
            continue;
        }
        // Block comment `/* ... */`
        if has_slash_comments && b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            mask[i] = false;
            mask[i + 1] = false;
            i += 2;
            while i < len {
                if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    mask[i] = false;
                    mask[i + 1] = false;
                    i += 2;
                    break;
                }
                mask[i] = false;
                i += 1;
            }
            comment_end = i;
            continue;
        }
        // JS/TS regex literal
        if b == b'/' && matches!(lang, Language::TypeScript | Language::JavaScript) {
            if let Some((_, end)) = glcode_common::js::js_regex_end(bytes, code_end, i) {
                mask[i..end].fill(false);
                i = end;
                continue;
            }
        }
        // Hash line comment `#` (skip PHP attributes `#[...]` and Rust `#[...]`)
        if has_hash_comments
            && b == b'#'
            && !(lang == Language::Php && i + 1 < len && bytes[i + 1] == b'[')
        {
            while i < len && bytes[i] != b'\n' {
                mask[i] = false;
                i += 1;
            }
            continue;
        }
        // Python triple-quoted strings `"""..."""` or `'''...'''`
        if has_triple_quotes
            && (b == b'"' || b == b'\'')
            && i + 2 < len
            && bytes[i + 1] == b
            && bytes[i + 2] == b
        {
            let q = b;
            mask[i] = false;
            mask[i + 1] = false;
            mask[i + 2] = false;
            i += 3;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    mask[i] = false;
                    mask[i + 1] = false;
                    i += 2;
                    continue;
                }
                if i + 2 < len && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    mask[i] = false;
                    mask[i + 1] = false;
                    mask[i + 2] = false;
                    i += 3;
                    break;
                }
                mask[i] = false;
                i += 1;
            }
            continue;
        }
        // Rust raw strings `r#"..."#`
        if lang == Language::Rust
            && b == b'r'
            && i + 1 < len
            && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#')
        {
            let mut j = i + 1;
            let mut hashes = 0usize;
            while j < len && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                for m in &mut mask[i..=j] {
                    *m = false;
                }
                i = j + 1;
                while i < len {
                    mask[i] = false;
                    if bytes[i] == b'"' {
                        let mut k = i + 1;
                        let mut h = 0usize;
                        while h < hashes && k < len && bytes[k] == b'#' {
                            h += 1;
                            k += 1;
                        }
                        if h == hashes {
                            for m in &mut mask[i..k] {
                                *m = false;
                            }
                            i = k;
                            break;
                        }
                    }
                    i += 1;
                }
                continue;
            }
        }
        // Double-quoted strings
        if b == b'"' {
            let fstring = lang == Language::Python && is_python_fstring_prefix(bytes, i);
            mask[i] = false;
            i += 1;
            while i < len {
                // f"...{expr}...": the interpolated expression is code (its identifiers count
                // as usages, e.g. for Optimize Imports and Rename).
                if fstring && bytes[i] == b'{' {
                    if i + 1 < len && bytes[i + 1] == b'{' {
                        mask[i] = false;
                        mask[i + 1] = false;
                        i += 2;
                        continue;
                    }
                    i = skip_interpolation(bytes, &mut mask, i, false);
                    continue;
                }
                mask[i] = false;
                if bytes[i] == b'\\' && i + 1 < len {
                    mask[i + 1] = false;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Single-quoted strings (skip Rust lifetimes like `'a` or `'static`)
        if b == b'\'' {
            if lang == Language::Rust {
                // Char literal `'x'` or `'\n'` only.
                if i + 2 < len && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                    mask[i] = false;
                    mask[i + 1] = false;
                    mask[i + 2] = false;
                    i += 3;
                    continue;
                } else if i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                    for m in &mut mask[i..i + 4] {
                        *m = false;
                    }
                    i += 4;
                    continue;
                }
                i += 1;
                continue;
            }
            let fstring = lang == Language::Python && is_python_fstring_prefix(bytes, i);
            mask[i] = false;
            i += 1;
            while i < len {
                if fstring && bytes[i] == b'{' {
                    if i + 1 < len && bytes[i + 1] == b'{' {
                        mask[i] = false;
                        mask[i + 1] = false;
                        i += 2;
                        continue;
                    }
                    i = skip_interpolation(bytes, &mut mask, i, false);
                    continue;
                }
                mask[i] = false;
                if bytes[i] == b'\\' && i + 1 < len {
                    mask[i + 1] = false;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Backtick raw/template strings
        if has_backtick_strings && b == b'`' {
            mask[i] = false;
            i += 1;
            while i < len {
                // JS/TS template literal `${expr}`: the expression is code.
                if lang != Language::Go && bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                    mask[i] = false;
                    i = skip_interpolation(bytes, &mut mask, i + 1, true);
                    continue;
                }
                mask[i] = false;
                if lang != Language::Go && bytes[i] == b'\\' && i + 1 < len {
                    mask[i + 1] = false;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'`' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    mask
}

/// Collects all identifiers present in real code (excluding comments and strings) inside `src[range]`.
fn collect_code_identifiers(src: &str, mask: &[bool], start: usize, end: usize) -> HashSet<String> {
    let bytes = src.as_bytes();
    let end = end.min(bytes.len());
    let mut idents = HashSet::new();
    let mut i = start.min(end);
    while i < end {
        if mask[i] && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            let s = i;
            i += 1;
            while i < end && mask[i] && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            idents.insert(src[s..i].to_string());
        } else {
            i += 1;
        }
    }
    idents
}

/// Optimizes imports in `content` for `rel_path`: removes unused imports, deduplicates,
/// and sorts/groups them idiomatically for Go, Rust, TypeScript/JavaScript, PHP, Python, Java.
/// Returns `None` if imports are already optimal.
pub fn optimize_imports_text(content: &str, rel_path: &str) -> Option<String> {
    let lang = Language::from_path(rel_path);
    let updated = match lang {
        Language::Go => optimize_go_imports(content),
        Language::Rust => optimize_rust_imports(content),
        Language::TypeScript | Language::JavaScript => optimize_js_ts_imports(content),
        Language::Php => optimize_php_imports(content),
        // Imports in a package `__init__.py` are usually re-exports: never drop them.
        Language::Python if rel_path.rsplit('/').next() == Some("__init__.py") => return None,
        Language::Python => optimize_python_imports(content),
        Language::Java => optimize_java_imports(content),
        _ => return None,
    }?;
    (updated != content).then_some(updated)
}

/// Produces a `ReferenceEdit` replacing the whole document with optimized imports.
pub fn optimize_imports_edit(content: &str, rel_path: &str) -> Option<ReferenceEdit> {
    let updated = optimize_imports_text(content, rel_path)?;
    Some(whole_file_edit(
        content,
        rel_path,
        updated,
        ReferenceKind::Import,
    ))
}

fn whole_file_edit(
    content: &str,
    rel_path: &str,
    updated: String,
    kind: ReferenceKind,
) -> ReferenceEdit {
    // Trim common prefix & suffix so the diff preview shows only the changed region!
    let old_bytes = content.as_bytes();
    let new_bytes = updated.as_bytes();
    let mut prefix = 0usize;
    let min_len = old_bytes.len().min(new_bytes.len());
    while prefix < min_len && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    // Snap prefix back to a line start for clean diffs.
    while prefix > 0 && old_bytes[prefix - 1] != b'\n' {
        prefix -= 1;
    }
    let mut old_end = old_bytes.len();
    let mut new_end = new_bytes.len();
    while old_end > prefix && new_end > prefix && old_bytes[old_end - 1] == new_bytes[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while old_end < old_bytes.len() && old_bytes[old_end] != b'\n' {
        old_end += 1;
        if new_end < new_bytes.len() {
            new_end += 1;
        }
    }
    while !content.is_char_boundary(prefix) && prefix > 0 {
        prefix -= 1;
    }
    while !content.is_char_boundary(old_end) && old_end < content.len() {
        old_end += 1;
    }
    while !updated.is_char_boundary(new_end) && new_end < updated.len() {
        new_end += 1;
    }
    let line = content[..prefix].matches('\n').count() as u32 + 1;
    let line_start = content[..prefix].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = content[prefix..]
        .find('\n')
        .map(|i| prefix + i)
        .unwrap_or(content.len());
    ReferenceEdit {
        rel_path: rel_path.to_string(),
        start: prefix,
        end: old_end,
        old_text: content[prefix..old_end].to_string(),
        new_text: updated[prefix..new_end].to_string(),
        line,
        column: prefix - line_start,
        line_text: content[line_start..line_end]
            .trim_end_matches('\r')
            .to_string(),
        kind,
    }
}

fn line_offsets(src: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    for chunk in src.split_inclusive('\n') {
        let len = chunk.len();
        out.push((pos, pos + len));
        pos += len;
    }
    if pos < src.len() {
        out.push((pos, src.len()));
    }
    out
}

fn optimize_go_imports(content: &str) -> Option<String> {
    let lines = line_offsets(content);
    let mut block_start: Option<usize> = None;
    let mut block_end: usize = 0;
    let mut imports: Vec<(Option<String>, String)> = Vec::new();

    let mut idx = 0usize;
    while idx < lines.len() {
        let (s, e) = lines[idx];
        let trimmed = content[s..e].trim();
        if let Some(rest) = trimmed.strip_prefix("import ") {
            let rest = rest.trim();
            if rest.starts_with('(') {
                block_start.get_or_insert(s);
                idx += 1;
                while idx < lines.len() {
                    let (ls, le) = lines[idx];
                    let lt = content[ls..le].trim();
                    block_end = le;
                    if lt.starts_with(')') {
                        break;
                    }
                    if let Some(parsed) = parse_go_import_spec(lt) {
                        imports.push(parsed);
                    }
                    idx += 1;
                }
            } else if let Some(parsed) = parse_go_import_spec(rest) {
                block_start.get_or_insert(s);
                block_end = e;
                imports.push(parsed);
            }
        }
        idx += 1;
    }

    let start = block_start?;
    if imports.is_empty() {
        return None;
    }

    let mask = build_code_mask(content, Language::Go);
    let used = collect_code_identifiers(content, &mask, block_end, content.len());

    let mut std_group: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    let mut ext_group: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    for (alias, path) in imports {
        let keep = match alias.as_deref() {
            Some("_") | Some(".") => true,
            Some(a) => used.contains(a),
            // Unknown package name: keep the import rather than risk breaking the build.
            // A `/vN` path may be referenced by either candidate name, so it stays
            // only when one of them actually appears in the code.
            None => go_default_pkg_names(&path)
                .is_none_or(|pkgs| pkgs.iter().any(|pkg| used.contains(*pkg))),
        };
        if !keep {
            continue;
        }
        let first_seg = path.split('/').next().unwrap_or("");
        if first_seg.contains('.') {
            ext_group.insert((path, alias));
        } else {
            std_group.insert((path, alias));
        }
    }

    let format_spec = |(path, alias): &(String, Option<String>)| -> String {
        match alias {
            Some(a) => format!("{a} \"{path}\""),
            None => format!("\"{path}\""),
        }
    };

    let total = std_group.len() + ext_group.len();
    let replacement = if total == 0 {
        String::new()
    } else if total == 1 {
        let spec = std_group.iter().chain(ext_group.iter()).next().unwrap();
        format!("import {}\n", format_spec(spec))
    } else {
        let mut out = String::from("import (\n");
        for spec in &std_group {
            out.push_str(&format!("\t{}\n", format_spec(spec)));
        }
        if !std_group.is_empty() && !ext_group.is_empty() {
            out.push('\n');
        }
        for spec in &ext_group {
            out.push_str(&format!("\t{}\n", format_spec(spec)));
        }
        out.push_str(")\n");
        out
    };

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..start]);
    result.push_str(&replacement);
    result.push_str(&content[block_end..]);
    Some(result)
}

/// `true` when the quote at `quote_pos` starts a Python f-string (`f"`, `rf'`, `Fr"`, ...).
fn is_python_fstring_prefix(bytes: &[u8], quote_pos: usize) -> bool {
    let mut j = quote_pos;
    let mut has_f = false;
    let mut n = 0;
    while j > 0 && n < 2 {
        let c = bytes[j - 1];
        match c {
            b'f' | b'F' => has_f = true,
            b'r' | b'R' | b'b' | b'B' | b'u' | b'U' => {}
            _ => break,
        }
        j -= 1;
        n += 1;
    }
    // The prefix must not be the tail of a longer identifier (`elif"` is not an f-string).
    has_f && (j == 0 || !(bytes[j - 1].is_ascii_alphanumeric() || bytes[j - 1] == b'_'))
}

/// Skips an interpolation that starts with `{` at `open` (inside a string), leaving the
/// expression marked as code and the braces as non-code. Returns the index after the
/// matching `}` (or the end of input). `js` tells a JS/TS template from a Python f-string.
fn skip_interpolation(bytes: &[u8], mask: &mut [bool], open: usize, js: bool) -> usize {
    mask[open] = false;
    let mut i = open + 1;
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    mask[i] = false;
                    return i + 1;
                }
            }
            // Quotes and braces inside a regex literal are not code either.
            b'/' if js => {
                if let Some((_, end)) = glcode_common::js::js_regex_end(bytes, i, i) {
                    mask[i..end].fill(false);
                    i = end;
                    continue;
                }
            }
            // A brace inside a string literal (`${fmt("}", B)}`) must not close the
            // interpolation early, or the identifiers after it look unused. The literal
            // itself is not code, so mask it out while skipping.
            q @ (b'\'' | b'"' | b'`') => {
                // A quote that does not open a string — a Python format-spec fill
                // character (`f"{x:'<10}"`) — has no closing quote on its line.
                // Scanning past the line for one would mask everything up to the
                // next matching quote in the file as non-code, so treat such a quote
                // as a plain character. Backtick template literals may span lines,
                // so they keep the unbounded scan below.
                if q != b'`' {
                    let mut j = i + 1;
                    let mut closed = false;
                    while j < bytes.len() && bytes[j] != b'\n' {
                        match bytes[j] {
                            b'\\' => j += 1,
                            c if c == q => {
                                closed = true;
                                break;
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    if !closed {
                        i += 1;
                        continue;
                    }
                }
                mask[i] = false;
                i += 1;
                while i < bytes.len() {
                    mask[i] = false;
                    match bytes[i] {
                        b'\\' if i + 1 < bytes.len() => {
                            mask[i + 1] = false;
                            i += 2;
                        }
                        // Nested template literal: its `${...}` is code again.
                        b'$' if q == b'`' && i + 1 < bytes.len() && bytes[i + 1] == b'{' => {
                            i = skip_interpolation(bytes, mask, i + 1, js);
                        }
                        c if c == q => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    i
}

fn parse_go_import_spec(line: &str) -> Option<(Option<String>, String)> {
    let line = line.split("//").next().unwrap_or(line).trim();
    if line.is_empty() {
        return None;
    }
    let first_q = line.find('"')?;
    let last_q = line.rfind('"')?;
    if last_q <= first_q {
        return None;
    }
    let alias = line[..first_q].trim();
    let alias = (!alias.is_empty()).then(|| alias.to_string());
    let path = line[first_q + 1..last_q].to_string();
    Some((alias, path))
}

/// Package name(s) a Go import path may be referenced by, when they can be derived without
/// reading the package's sources. Returns `None` when the name is ambiguous
/// (`gopkg.in/yaml.v3` is package `yaml`, `github.com/segmentio/kafka-go` is `kafka`,
/// `nats.go` is `nats` — but nothing in the path guarantees that); callers must then keep
/// the import.
pub(super) fn go_default_pkg_names(path: &str) -> Option<Vec<&str>> {
    fn is_ident(s: &str) -> bool {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !s.as_bytes()[0].is_ascii_digit()
    }
    let mut segments = path.rsplit('/');
    let last = segments.next().unwrap_or(path);
    // Major-version suffix directory (`.../v2`): the package may be named after the
    // previous segment (`github.com/go-chi/chi/v5` is package `chi`) or after the
    // version itself (`k8s.io/api/core/v1` is package `v1`), so accept either. When
    // the previous segment is not a plain identifier the name stays unknowable.
    if last.len() >= 2 && last.starts_with('v') && last[1..].bytes().all(|b| b.is_ascii_digit()) {
        let prev = segments.next()?;
        return is_ident(prev).then_some(vec![prev, last]);
    }
    is_ident(last).then_some(vec![last])
}

fn optimize_rust_imports(content: &str) -> Option<String> {
    let lines = line_offsets(content);
    let mut first_use: Option<usize> = None;
    let mut last_use: usize = 0;
    let mut use_lines: Vec<String> = Vec::new();
    let mut kept_non_use_inside: Vec<String> = Vec::new();

    // Only optimize top-level contiguous/header `use ...;` lines (not `pub use`, not multiline `{...}`).
    for &(s, e) in &lines {
        let raw = &content[s..e];
        let trimmed = raw.trim();
        if trimmed.starts_with("use ") && trimmed.ends_with(';') && !trimmed.contains('{') {
            first_use.get_or_insert(s);
            last_use = e;
            use_lines.push(trimmed.to_string());
        } else if first_use.is_some() {
            if trimmed.is_empty() {
                last_use = e;
            } else if trimmed.starts_with("//") {
                kept_non_use_inside.push(raw.to_string());
                last_use = e;
            } else {
                break;
            }
        }
    }
    let start = first_use?;
    if use_lines.is_empty() {
        return None;
    }

    let mask = build_code_mask(content, Language::Rust);
    let used = collect_code_identifiers(content, &mask, last_use, content.len());

    let mut std_g = BTreeSet::new();
    let mut ext_g = BTreeSet::new();
    let mut crate_g = BTreeSet::new();

    for u in use_lines {
        let body = u.trim_start_matches("use ").trim_end_matches(';').trim();
        let keep = if body.ends_with("::*") || body.ends_with(" as _") {
            true
        } else if let Some((path, alias)) = body.rsplit_once(" as ") {
            // An aliased CamelCase import may still be a trait
            // (`use std::io::Write as IoWrite;`): its methods are used without ever
            // naming the alias, so keep it like the unaliased form below.
            let leaf = path.rsplit("::").next().unwrap_or(path).trim();
            let maybe_trait = leaf.chars().next().is_some_and(char::is_uppercase);
            maybe_trait || used.contains(alias.trim())
        } else {
            let leaf = body.rsplit("::").next().unwrap_or(body).trim();
            // A CamelCase import may be a trait (`use std::io::Write;`) whose methods are used
            // without ever naming it; without type information it must be kept.
            let maybe_trait = leaf.chars().next().is_some_and(char::is_uppercase);
            maybe_trait || used.contains(leaf)
        };
        if !keep {
            continue;
        }
        if body.starts_with("std::") || body.starts_with("core::") || body.starts_with("alloc::") {
            std_g.insert(u);
        } else if body.starts_with("crate::")
            || body.starts_with("super::")
            || body.starts_with("self::")
        {
            crate_g.insert(u);
        } else {
            ext_g.insert(u);
        }
    }

    let mut groups: Vec<Vec<String>> = Vec::new();
    for g in [std_g, ext_g, crate_g] {
        if !g.is_empty() {
            groups.push(g.into_iter().collect());
        }
    }

    let mut rendered = String::new();
    for (gi, g) in groups.iter().enumerate() {
        if gi > 0 {
            rendered.push('\n');
        }
        for line in g {
            rendered.push_str(line);
            rendered.push('\n');
        }
    }
    for c in kept_non_use_inside {
        rendered.push_str(&c);
    }
    if !rendered.is_empty() && last_use < content.len() {
        rendered.push('\n');
    }

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..start]);
    result.push_str(&rendered);
    result.push_str(&content[last_use..]);
    Some(result)
}

fn optimize_js_ts_imports(content: &str) -> Option<String> {
    let lines = line_offsets(content);
    let mut first_imp: Option<usize> = None;
    let mut last_imp: usize = 0;
    let mut import_lines: Vec<String> = Vec::new();

    for &(s, e) in &lines {
        let trimmed = content[s..e].trim();
        if trimmed.starts_with("import ")
            && (trimmed.ends_with(';') || trimmed.ends_with('\'') || trimmed.ends_with('"'))
        {
            first_imp.get_or_insert(s);
            last_imp = e;
            import_lines.push(trimmed.to_string());
        } else if first_imp.is_some() {
            if trimmed.is_empty() {
                last_imp = e;
            } else {
                break;
            }
        }
    }
    let start = first_imp?;
    if import_lines.is_empty() {
        return None;
    }

    let mask = build_code_mask(content, Language::TypeScript);
    let used = collect_code_identifiers(content, &mask, last_imp, content.len());

    let mut ext_g = BTreeSet::new();
    let mut rel_g = BTreeSet::new();

    for line in import_lines {
        // Side-effect import `import './styles.css';` — always keep.
        if !line.contains(" from ") {
            if line.contains("./") || line.contains("../") {
                rel_g.insert(line);
            } else {
                ext_g.insert(line);
            }
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(" from ") else {
            continue;
        };
        let is_rel = rhs.contains("'./")
            || rhs.contains("'../")
            || rhs.contains("\"./")
            || rhs.contains("\"../");
        let after_kw = lhs.trim_start_matches("import ").trim();
        let (type_prefix, binding_part) = if let Some(rest) = after_kw.strip_prefix("type ") {
            ("type ", rest.trim())
        } else {
            ("", after_kw)
        };

        let rebuilt =
            if let (Some(ob), Some(cb)) = (binding_part.find('{'), binding_part.rfind('}')) {
                let default_part = binding_part[..ob].trim().trim_end_matches(',').trim();
                let keep_default = !default_part.is_empty() && used.contains(default_part);
                let inner = &binding_part[ob + 1..cb];
                let mut kept_named: Vec<String> = Vec::new();
                for spec in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let local = spec.split(" as ").last().unwrap_or(spec).trim();
                    let clean = local.strip_prefix("type ").unwrap_or(local).trim();
                    if used.contains(clean) {
                        kept_named.push(spec.to_string());
                    }
                }
                kept_named.sort();
                kept_named.dedup();
                if !keep_default && kept_named.is_empty() {
                    continue;
                }
                let mut decl = format!("import {type_prefix}");
                if keep_default {
                    decl.push_str(default_part);
                    if !kept_named.is_empty() {
                        decl.push_str(", ");
                    }
                }
                if !kept_named.is_empty() {
                    decl.push_str(&format!("{{ {} }}", kept_named.join(", ")));
                }
                format!("{decl} from {rhs}")
            } else if let Some(rest) = binding_part.strip_prefix("* as ") {
                let alias = rest.trim();
                if !used.contains(alias) {
                    continue;
                }
                line
            } else {
                if !used.contains(binding_part) {
                    continue;
                }
                line
            };

        if is_rel {
            rel_g.insert(rebuilt);
        } else {
            ext_g.insert(rebuilt);
        }
    }

    let mut rendered = String::new();
    for l in &ext_g {
        rendered.push_str(l);
        rendered.push('\n');
    }
    if !ext_g.is_empty() && !rel_g.is_empty() {
        rendered.push('\n');
    }
    for l in &rel_g {
        rendered.push_str(l);
        rendered.push('\n');
    }
    if !rendered.is_empty() && last_imp < content.len() {
        rendered.push('\n');
    }

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..start]);
    result.push_str(&rendered);
    result.push_str(&content[last_imp..]);
    Some(result)
}

fn optimize_php_imports(content: &str) -> Option<String> {
    let lines = line_offsets(content);
    let mut first_use: Option<usize> = None;
    let mut last_use: usize = 0;
    let mut uses: Vec<String> = Vec::new();

    for &(s, e) in &lines {
        let trimmed = content[s..e].trim();
        if trimmed.starts_with("use ") && trimmed.ends_with(';') && !trimmed.contains('(') {
            first_use.get_or_insert(s);
            last_use = e;
            uses.push(trimmed.to_string());
        } else if first_use.is_some() {
            if trimmed.is_empty() {
                last_use = e;
            } else {
                break;
            }
        }
    }
    let start = first_use?;
    if uses.is_empty() {
        return None;
    }

    let mask = build_code_mask(content, Language::Php);
    let used = collect_code_identifiers(content, &mask, last_use, content.len());
    // Also check docblocks (`@param Foo`, `@return Bar`) since PHPStorm keeps PHPDoc-referenced imports!
    let doc_idents: HashSet<&str> = content[last_use..]
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|s| !s.is_empty())
        .collect();

    let mut kept = BTreeSet::new();
    for u in uses {
        let body = u
            .trim_start_matches("use ")
            .trim_start_matches("function ")
            .trim_start_matches("const ")
            .trim_end_matches(';')
            .trim();
        let short = if let Some((_, alias)) = body.rsplit_once(" as ") {
            alias.trim()
        } else {
            body.rsplit('\\').next().unwrap_or(body).trim()
        };
        if used.contains(short) || doc_idents.contains(short) {
            kept.insert(u);
        }
    }

    let mut rendered = String::new();
    for u in &kept {
        rendered.push_str(u);
        rendered.push('\n');
    }
    if !rendered.is_empty() && last_use < content.len() {
        rendered.push('\n');
    }

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..start]);
    result.push_str(&rendered);
    result.push_str(&content[last_use..]);
    Some(result)
}

/// String entries of a module-level `__all__ = [...]` / `(...)` declaration.
fn python_all_exports(content: &str) -> Vec<String> {
    let Some(pos) = content.find("__all__") else {
        return Vec::new();
    };
    let rest = &content[pos..];
    let Some(open) = rest.find(['[', '(']) else {
        return Vec::new();
    };
    let close = rest[open..]
        .find([']', ')'])
        .map(|c| open + c)
        .unwrap_or(rest.len());
    rest[open + 1..close]
        .split(',')
        .map(|item| item.trim().trim_matches(['"', '\'']).to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

fn optimize_python_imports(content: &str) -> Option<String> {
    let lines = line_offsets(content);
    let mut first_imp: Option<usize> = None;
    let mut last_imp: usize = 0;
    let mut imports: Vec<String> = Vec::new();

    for &(s, e) in &lines {
        let raw = &content[s..e];
        let trimmed = raw.trim();
        // Only top-level (unindented) single-line imports.
        if !raw.starts_with([' ', '\t'])
            && (trimmed.starts_with("import ") || trimmed.starts_with("from "))
            && !trimmed.ends_with('(')
            && !trimmed.ends_with('\\')
        {
            first_imp.get_or_insert(s);
            last_imp = e;
            imports.push(trimmed.to_string());
        } else if first_imp.is_some() {
            if trimmed.is_empty() {
                last_imp = e;
            } else {
                break;
            }
        }
    }
    let start = first_imp?;
    if imports.is_empty() {
        return None;
    }

    let mask = build_code_mask(content, Language::Python);
    let mut used = collect_code_identifiers(content, &mask, last_imp, content.len());
    // Names exported through `__all__ = ["a", "b"]` are strings, but they are usages.
    used.extend(python_all_exports(content));

    let mut future_g = BTreeSet::new();
    let mut std_g = BTreeSet::new();
    let mut rel_g = BTreeSet::new();

    for line in imports {
        if line.starts_with("from __future__ ") {
            future_g.insert(line);
            continue;
        }
        if let Some(rest) = line.strip_prefix("from ") {
            let Some((module, names_part)) = rest.split_once(" import ") else {
                continue;
            };
            let module = module.trim();
            if names_part.trim() == "*" {
                if module.starts_with('.') {
                    rel_g.insert(line);
                } else {
                    std_g.insert(line);
                }
                continue;
            }
            let mut kept: Vec<String> = Vec::new();
            for spec in names_part
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let local = spec.split(" as ").last().unwrap_or(spec).trim();
                if used.contains(local) {
                    kept.push(spec.to_string());
                }
            }
            kept.sort();
            kept.dedup();
            if kept.is_empty() {
                continue;
            }
            let rebuilt = format!("from {module} import {}", kept.join(", "));
            if module.starts_with('.') {
                rel_g.insert(rebuilt);
            } else {
                std_g.insert(rebuilt);
            }
        } else if let Some(rest) = line.strip_prefix("import ") {
            let mut kept: Vec<String> = Vec::new();
            for spec in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let local = if let Some((_, alias)) = spec.split_once(" as ") {
                    alias.trim()
                } else {
                    spec.split('.').next().unwrap_or(spec).trim()
                };
                if used.contains(local) {
                    kept.push(spec.to_string());
                }
            }
            if !kept.is_empty() {
                std_g.insert(format!("import {}", kept.join(", ")));
            }
        }
    }

    let mut groups: Vec<Vec<String>> = Vec::new();
    for g in [future_g, std_g, rel_g] {
        if !g.is_empty() {
            groups.push(g.into_iter().collect());
        }
    }
    let mut rendered = String::new();
    for (gi, g) in groups.iter().enumerate() {
        if gi > 0 {
            rendered.push('\n');
        }
        for l in g {
            rendered.push_str(l);
            rendered.push('\n');
        }
    }
    if !rendered.is_empty() && last_imp < content.len() {
        rendered.push('\n');
    }

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..start]);
    result.push_str(&rendered);
    result.push_str(&content[last_imp..]);
    Some(result)
}

fn optimize_java_imports(content: &str) -> Option<String> {
    let lines = line_offsets(content);
    let mut first_imp: Option<usize> = None;
    let mut last_imp: usize = 0;
    let mut imports: Vec<String> = Vec::new();

    for &(s, e) in &lines {
        let trimmed = content[s..e].trim();
        if trimmed.starts_with("import ") && trimmed.ends_with(';') {
            first_imp.get_or_insert(s);
            last_imp = e;
            imports.push(trimmed.to_string());
        } else if first_imp.is_some() {
            if trimmed.is_empty() {
                last_imp = e;
            } else {
                break;
            }
        }
    }
    let start = first_imp?;
    if imports.is_empty() {
        return None;
    }

    let mask = build_code_mask(content, Language::Java);
    let used = collect_code_identifiers(content, &mask, last_imp, content.len());

    let mut app_g = BTreeSet::new();
    let mut javax_g = BTreeSet::new();
    let mut static_g = BTreeSet::new();

    for line in imports {
        let body = line
            .trim_start_matches("import ")
            .trim_end_matches(';')
            .trim();
        let is_static = body.starts_with("static ");
        let path = body.strip_prefix("static ").unwrap_or(body).trim();
        let keep = path.ends_with(".*") || {
            let leaf = path.rsplit('.').next().unwrap_or(path);
            used.contains(leaf)
        };
        if !keep {
            continue;
        }
        if is_static {
            static_g.insert(line);
        } else if path.starts_with("java.") || path.starts_with("javax.") {
            javax_g.insert(line);
        } else {
            app_g.insert(line);
        }
    }

    let mut groups: Vec<Vec<String>> = Vec::new();
    for g in [app_g, javax_g, static_g] {
        if !g.is_empty() {
            groups.push(g.into_iter().collect());
        }
    }
    let mut rendered = String::new();
    for (gi, g) in groups.iter().enumerate() {
        if gi > 0 {
            rendered.push('\n');
        }
        for l in g {
            rendered.push_str(l);
            rendered.push('\n');
        }
    }
    if !rendered.is_empty() && last_imp < content.len() {
        rendered.push('\n');
    }

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..start]);
    result.push_str(&rendered);
    result.push_str(&content[last_imp..]);
    Some(result)
}

/// Built-in structural code formatter fallback (`Ctrl+Alt+L`) when no LSP/external formatter runs.
/// Normalizes brace-block indentation, trims trailing whitespace, collapses blank lines,
/// and ensures a single trailing newline.
///
/// The text inside string literals and block comments is never touched: the lines of a
/// multi-line string (Go raw strings, JS template literals, Rust raw strings) keep their
/// whitespace, and only braces in code change the depth. The file's dominant line ending is
/// kept. Files with constructs this heuristic cannot see (PHP heredoc/nowdoc, Java text blocks)
/// are left alone, and so are languages without brace blocks: they have no structure to indent
/// by, and blank lines and trailing spaces can be content there (shell heredocs, YAML block
/// scalars, Markdown line breaks).
pub fn format_code_builtin(
    content: &str,
    rel_path: &str,
    tab_size: usize,
    insert_spaces: bool,
) -> Option<String> {
    let lang = Language::from_path(rel_path);
    let is_brace_lang = matches!(
        lang,
        Language::Go
            | Language::Rust
            | Language::TypeScript
            | Language::JavaScript
            | Language::Php
            | Language::Java
            | Language::Css
            | Language::Json
    );
    if !is_brace_lang
        || (lang == Language::Php && content.contains("<<<"))
        || (lang == Language::Java && content.contains("\"\"\""))
    {
        return None;
    }
    let unit = if !insert_spaces {
        "\t".to_string()
    } else {
        " ".repeat(tab_size.max(1))
    };
    let crlf = content.matches("\r\n").count() * 2 > content.matches('\n').count();
    let newline = if crlf { "\r\n" } else { "\n" };
    let mask = build_code_mask(content, lang);
    if has_markup(content, &mask, rel_path, lang) {
        return None;
    }
    let indent_of = |width: usize| match unit.as_str() {
        "\t" => "\t".repeat(width / tab_size.max(1)) + &" ".repeat(width % tab_size.max(1)),
        _ => " ".repeat(width),
    };

    // A line that opens brackets opens a block: the lines in it are indented one unit more than
    // that line, and the line that closes it as much as that line. A continuation line (a
    // method chain, an operator, Rust `where` bounds) keeps its extra indentation over the line
    // that starts its statement in the block.
    let mut blocks = vec![Block::root()];
    let mut out_lines: Vec<String> = Vec::new();
    let mut blank_run = 0usize;
    let mut offset = 0usize;
    // Comment lines take the indentation of the code line after them.
    let mut pending_comments: Vec<usize> = Vec::new();
    let chains = !matches!(lang, Language::Css | Language::Json);
    let mut asks_continuation = false;
    let mut can_continue = false;
    let mut in_where = false;

    for raw_with_end in content.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_with_end.len();
        let raw = raw_with_end
            .strip_suffix('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .unwrap_or(raw_with_end);
        // The line starts inside a string/comment when the preceding newline is not code.
        let starts_in_literal = line_start > 0 && !mask[line_start - 1];
        if starts_in_literal {
            out_lines.push(raw.to_string());
            blank_run = 0;
            let inner = blocks.last().map_or(String::new(), |b| b.inner.clone());
            let tail = code_tail(raw, line_start, &mask, lang);
            // Code after the end of a literal or comment (`*/ if (a) {`, `` `) ``).
            if tail.is_some() {
                for i in pending_comments.drain(..) {
                    out_lines[i] = format!("{inner}{}", out_lines[i]);
                }
            }
            let opened = apply_brackets(
                &mut blocks,
                content,
                &mask,
                line_start,
                line_start + raw.len(),
                &inner,
                &unit,
            );
            if let Some(tail) = tail {
                asks_continuation = ends_continuation(tail, lang);
                can_continue = !opened && !tail.ends_with([';', ',', '{', '(', '[']);
                in_where &= !tail.ends_with([';', '{', '}']);
            }
            continue;
        }

        // The spaces at the end of the line are part of a literal that continues on the next one.
        let ends_in_literal = raw_with_end.ends_with('\n') && !mask[offset - 1];
        let line = if ends_in_literal { raw } else { raw.trim_end() };
        if line.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out_lines.is_empty() {
                out_lines.push(String::new());
            }
            continue;
        }
        blank_run = 0;

        let trimmed = line.trim_start();
        let trimmed_start = line_start + (raw.len() - raw.trim_start().len());
        // A comment line has no code (`/* a */ if (b) {` has).
        let is_comment = (trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || lang == Language::Php && trimmed.starts_with('#') && !trimmed.starts_with("#["))
            && !(trimmed_start..line_start + raw.len())
                .any(|i| mask[i] && !content.as_bytes()[i].is_ascii_whitespace());
        if is_comment {
            pending_comments.push(out_lines.len());
            out_lines.push(trimmed.to_string());
            continue;
        }
        // Leading closing delimiters (in code) close blocks.
        let leading_closes = trimmed
            .bytes()
            .enumerate()
            .take_while(|&(k, b)| matches!(b, b'}' | b']' | b')') && mask[trimmed_start + k])
            .count();
        if leading_closes > 0 {
            while out_lines.last().is_some_and(|l| l.is_empty()) {
                out_lines.pop();
            }
        }
        let inner_before = blocks.last().map_or(String::new(), |b| b.inner.clone());
        // Closing blocks of several lines (`)) {`), the line takes the outermost one's indentation.
        let mut closed_indent = None;
        for _ in 0..leading_closes {
            closed_indent = close_block(&mut blocks).or(closed_indent);
        }
        let block = blocks.last_mut().expect("the root block is never closed");
        let is_case = trimmed.starts_with("case ") || trimmed.starts_with("default:");
        let original_width = indent_width(raw, tab_size);
        // Rust `where` bounds go on after a `,`.
        let continues = chains
            && leading_closes == 0
            && !is_case
            && !trimmed.starts_with('{')
            && (in_where
                || can_continue && (asks_continuation || starts_continuation(trimmed, lang)));
        let indent = match (&closed_indent, &block.statement) {
            (Some(opener), _) => opener.clone(),
            (None, _) if is_case => block.indent.clone(),
            (None, Some((width, start))) if continues => {
                format!(
                    "{start}{}",
                    indent_of(original_width.saturating_sub(*width))
                )
            }
            _ => block.inner.clone(),
        };
        if !continues && leading_closes == 0 && !is_case {
            block.statement = Some((original_width, indent.clone()));
        }
        // A comment before a closing line stays in the block.
        let comment_indent = if leading_closes > 0 {
            &inner_before
        } else {
            &indent
        };
        for i in pending_comments.drain(..) {
            out_lines[i] = format!("{comment_indent}{}", out_lines[i]);
        }
        out_lines.push(format!("{indent}{trimmed}"));

        let line_end = line_start + raw.len();
        let opened = apply_brackets(
            &mut blocks,
            content,
            &mask,
            trimmed_start + leading_closes,
            line_end,
            &indent,
            &unit,
        );
        let tail = code_tail(raw, line_start, &mask, lang);
        asks_continuation = tail.is_some_and(|t| ends_continuation(t, lang));
        can_continue = !opened && !tail.is_some_and(|t| t.ends_with([';', ',', '{', '(', '[']));
        let word = |s: Option<&str>| is_rust_where(s);
        // A `where` clause goes on, over the brackets of its bounds, to its `{` or `;`.
        in_where = lang == Language::Rust
            && !tail.is_some_and(|t| t.ends_with([';', '{', '}']))
            && !trimmed.starts_with('{')
            && (in_where
                || leading_closes == 0 && word(trimmed.split(|c: char| !is_word_char(c)).next())
                || word(tail.and_then(|t| t.rsplit(|c: char| !is_word_char(c)).next())));
    }
    let inner = blocks.last().map_or(String::new(), |b| b.inner.clone());
    for i in pending_comments {
        out_lines[i] = format!("{inner}{}", out_lines[i]);
    }

    while out_lines.last().is_some_and(|l| l.is_empty()) {
        out_lines.pop();
    }
    let mut formatted = out_lines.join(newline);
    if !formatted.is_empty() {
        formatted.push_str(newline);
    }
    (formatted != content).then_some(formatted)
}

/// A block of lines opened by a line with brackets in [`format_code_builtin`].
struct Block {
    /// Indentation of the line that opened the block, which its closing line takes.
    indent: String,
    /// Indentation of the lines in the block.
    inner: String,
    /// Brackets of the opening line that are still open.
    open: usize,
    /// The line that starts the current statement in the block: its original indentation width
    /// and its new indentation.
    statement: Option<(usize, String)>,
}

impl Block {
    fn root() -> Self {
        Self {
            indent: String::new(),
            inner: String::new(),
            open: usize::MAX,
            statement: None,
        }
    }
}

/// Closes one bracket of the innermost block, and the block with its last one. Returns the
/// indentation of that block's opening line; `None` at the top level.
fn close_block(blocks: &mut Vec<Block>) -> Option<String> {
    let block = blocks.last_mut()?;
    if block.open == usize::MAX {
        return None;
    }
    let indent = block.indent.clone();
    block.open -= 1;
    if block.open == 0 {
        blocks.pop();
    }
    Some(indent)
}

/// Opens and closes the blocks of the brackets in `content[start..end]` (code bytes only), for a
/// line indented by `indent`. Returns whether the line leaves a block of its own open.
fn apply_brackets(
    blocks: &mut Vec<Block>,
    content: &str,
    mask: &[bool],
    start: usize,
    end: usize,
    indent: &str,
    unit: &str,
) -> bool {
    let mut own: Option<usize> = None;
    // After closing a block of an earlier line, a bracket opens from that block's opening line
    // (`if (a &&\n    b) {`).
    let mut open_indent = indent.to_string();
    for (k, b) in content.as_bytes()[start..end].iter().enumerate() {
        if !mask[start + k] {
            continue;
        }
        match b {
            b'{' | b'[' | b'(' => match own {
                Some(i) if i + 1 == blocks.len() => blocks[i].open += 1,
                _ => {
                    blocks.push(Block {
                        indent: open_indent.clone(),
                        inner: format!("{open_indent}{unit}"),
                        open: 1,
                        statement: None,
                    });
                    own = Some(blocks.len() - 1);
                }
            },
            b'}' | b']' | b')' => {
                let closed = close_block(blocks);
                match own {
                    None => open_indent = closed.unwrap_or(open_indent),
                    Some(i) if i >= blocks.len() => own = None,
                    Some(_) => {}
                }
            }
            _ => {}
        }
    }
    own.is_some()
}

/// The code at the end of `raw`, a line starting at `line_start`, before a trailing comment;
/// `None` if the line ends in a literal.
fn code_tail<'a>(
    raw: &'a str,
    line_start: usize,
    mask: &[bool],
    lang: Language,
) -> Option<&'a str> {
    let mut end = raw.trim_end().len();
    while end > 0 {
        if mask[line_start + end - 1] {
            return Some(&raw[..end]);
        }
        let mut start = end;
        while start > 0 && !mask[line_start + start - 1] {
            start -= 1;
        }
        let run = &raw[start..end];
        let comment = run.starts_with("//")
            || run.starts_with("/*")
            || lang == Language::Php && run.starts_with('#');
        if !comment {
            return None;
        }
        end = raw[..start].trim_end().len();
    }
    None
}

/// Whether the brackets cannot tell the indentation of `content`: JSX, or HTML around PHP code.
fn has_markup(content: &str, mask: &[bool], rel_path: &str, lang: Language) -> bool {
    let in_code = |at: usize| mask.get(at).copied().unwrap_or(false);
    match lang {
        Language::TypeScript | Language::JavaScript => {
            rel_path.rsplit('.').next().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("tsx") || ext.eq_ignore_ascii_case("jsx")
            }) || ["</", "/>"].iter().any(|tag| {
                content
                    .match_indices(tag)
                    .any(|(i, _)| in_code(i) && in_code(i + 1))
            })
        }
        Language::Php => {
            let before_php = &content[..content.find("<?").unwrap_or(content.len())];
            let before_php = before_php.strip_prefix('\u{feff}').unwrap_or(before_php);
            before_php
                .lines()
                .any(|line| !line.trim().is_empty() && !line.starts_with("#!"))
                || content.match_indices("?>").any(|(i, _)| {
                    let html = &content[i + 2..];
                    in_code(i)
                        && !html[..html.find("<?").unwrap_or(html.len())]
                            .trim()
                            .is_empty()
                })
        }
        _ => false,
    }
}

/// Width of the indentation of `line`, with tabs `tab_size` wide.
fn indent_width(line: &str, tab_size: usize) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { tab_size.max(1) } else { 1 })
        .sum()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_rust_where(word: Option<&str>) -> bool {
    word == Some("where")
}

/// Whether a line starting with `trimmed` continues the expression of the line before: a
/// method chain (`.b()`, `->b()`), a binary or ternary operator, or Rust `where`.
fn starts_continuation(trimmed: &str, lang: Language) -> bool {
    let chained = trimmed.strip_prefix('.').is_some_and(|rest| {
        !rest.starts_with('.')
            && (lang == Language::Rust || !rest.starts_with(|c: char| c.is_ascii_digit()))
    });
    chained
        || lang == Language::Rust && is_rust_where(trimmed.split(|c: char| !is_word_char(c)).next())
        || [
            "?.", "->", "&&", "||", "??", "|>", "? ", ": ", "+ ", "- ", "* ", "/ ", "% ", "= ",
            "== ", "!= ", "=== ", "!== ", "<= ", ">= ",
        ]
        .iter()
        .any(|op| trimmed.starts_with(op))
}

/// Whether a line ending with `tail` (in code) asks for a continuation on the next one: it
/// ends with an operator (`=`, `==`, `+`, `&&`, `?`, `=>`, `.`) or with Rust `where`.
fn ends_continuation(tail: &str, lang: Language) -> bool {
    lang == Language::Rust && is_rust_where(tail.rsplit(|c: char| !is_word_char(c)).next())
        || ["=>", "&&", "||", "??", "->"]
            .iter()
            .any(|op| tail.ends_with(op))
        || tail.ends_with(['=', '+', '-', '*', '/', '%', '?', '.', '|', '&'])
            && !["++", "--", "*/", "//", "..."]
                .iter()
                .any(|op| tail.ends_with(op))
}

pub fn format_code_edit(
    content: &str,
    rel_path: &str,
    tab_size: usize,
    insert_spaces: bool,
) -> Option<ReferenceEdit> {
    let formatted = format_code_builtin(content, rel_path, tab_size, insert_spaces)?;
    Some(whole_file_edit(
        content,
        rel_path,
        formatted,
        ReferenceKind::Usage,
    ))
}

#[cfg(test)]
mod optimize_imports_safety_tests {
    use super::*;

    fn optimized(content: &str, path: &str) -> String {
        optimize_imports_text(content, path).unwrap_or_else(|| content.to_string())
    }

    #[test]
    fn keeps_imports_used_only_in_interpolations() {
        let ts = "import { API_URL } from './config';\nimport { unused } from './x';\n\nfetch(`${API_URL}/users`);\n";
        let out = optimized(ts, "app.ts");
        assert!(out.contains("API_URL } from './config'"), "{out}");
        assert!(!out.contains("unused"), "{out}");

        let py = "import os\nimport json\n\nprint(f\"{os.getcwd()}\")\n";
        let out = optimized(py, "main.py");
        assert!(out.contains("import os"), "{out}");
        assert!(!out.contains("import json"), "{out}");
    }

    #[test]
    fn keeps_rust_trait_imports_and_go_imports_with_unknown_package_names() {
        let rs = "use std::io::Write;\nuse std::fmt::Display;\nuse std::collections::btree_map;\n\nfn f(out: &mut Vec<u8>) { out.write_all(b\"x\").unwrap(); }\n";
        let out = optimized(rs, "lib.rs");
        assert!(out.contains("use std::io::Write;"), "{out}");
        assert!(
            out.contains("use std::fmt::Display;"),
            "may be a trait: {out}"
        );
        assert!(!out.contains("btree_map"), "{out}");

        let go = "package main\n\nimport (\n\t\"fmt\"\n\t\"os\"\n\t\"gopkg.in/yaml.v3\"\n\t\"github.com/segmentio/kafka-go\"\n)\n\nfunc main() { fmt.Println(yaml.Marshal, kafka.Writer{}) }\n";
        let out = optimized(go, "main.go");
        assert!(out.contains("gopkg.in/yaml.v3"), "{out}");
        assert!(out.contains("kafka-go"), "{out}");
        assert!(!out.contains("\"os\""), "{out}");
    }

    #[test]
    fn keeps_aliased_traits_versioned_go_packages_and_template_idents_after_strings() {
        // Aliased trait: only the method name appears in the body.
        let rs = "use std::io::Write as IoWrite;\nuse std::collections::btree_map as bm;\n\nfn f(out: &mut Vec<u8>) { out.write_all(b\"x\").unwrap(); }\n";
        let out = optimized(rs, "lib.rs");
        assert!(out.contains("use std::io::Write as IoWrite;"), "{out}");
        assert!(!out.contains("btree_map"), "{out}");

        // `k8s.io/api/core/v1` is package `v1`, not `core`, so either candidate
        // name counts as a use; an unused `/vN` import is still removed.
        let go = "package main\n\nimport (\n\t\"fmt\"\n\t\"os\"\n\t\"k8s.io/api/core/v1\"\n\t\"github.com/go-chi/chi/v5\"\n\t\"github.com/unused/unused/v2\"\n)\n\nfunc main() { fmt.Println(v1.Pod{}, chi.NewRouter()) }\n";
        let out = optimized(go, "main.go");
        assert!(out.contains("k8s.io/api/core/v1"), "{out}");
        assert!(out.contains("github.com/go-chi/chi/v5"), "{out}");
        assert!(!out.contains("unused/v2"), "{out}");
        assert!(!out.contains("\"os\""), "{out}");

        // The `}` inside the string must not end the interpolation before `B`.
        let ts = "import { A, B, unused } from './x';\n\nconst s = `${fmt(\"}\", B)} ${A}`;\n";
        let out = optimized(ts, "app.ts");
        assert!(out.contains("{ A, B }"), "{out}");
        assert!(!out.contains("unused"), "{out}");
    }

    #[test]
    fn stray_quote_inside_interpolation_does_not_mask_the_rest_of_the_file() {
        // The `'` is a format-spec fill character, not a string opener: it must not
        // mask everything up to the next `'` in the file.
        let py = "import os\nimport sys\n\nprint(f\"{x:'<10}\")\nprint(os.getcwd(), sys.argv)\n";
        let out = optimized(py, "main.py");
        assert!(out.contains("import os"), "{out}");
        assert!(out.contains("import sys"), "{out}");

        // The `"` sits inside a regex literal, not a string; `A` and `B` after the
        // interpolation are still uses.
        let ts = "import { A, B } from './x';\n\nconst s = `${v.replace(/\"/g, '&quot;')}`;\nconsole.log(A, B);\n";
        let out = optimized(ts, "app.ts");
        assert!(out.contains("{ A, B }"), "{out}");
    }

    #[test]
    fn imports_used_next_to_slashes_are_kept() {
        for usage in [
            "const r = t.replace(/'/g, '');\nf(A, B);",
            "const r = t // units:\n  / A / B;",
            "const r = A! / B / 2;",
            "const v = <td>Rate: /s ({A}) {B}</td>;",
            "const v = `${s.replace(/}/g, A)} ${B}`;",
        ] {
            let ts = format!("import {{ A, B, unused }} from './x';\n\n{usage}\n");
            let out = optimized(&ts, "app.tsx");
            assert!(out.contains("import { A, B } from './x';"), "{out}");
        }
    }

    #[test]
    fn python_reexports_are_kept() {
        let init = "from .models import User\nfrom .views import index\n";
        assert!(optimize_imports_text(init, "pkg/__init__.py").is_none());
        let module =
            "from .models import User, Admin\nimport sys\n\n__all__ = [\"User\", 'Admin']\n";
        let out = optimized(module, "pkg/api.py");
        assert!(out.contains("User"), "{out}");
        assert!(!out.contains("import sys"), "{out}");
    }
}

#[cfg(test)]
mod builtin_formatter_safety_tests {
    use super::*;

    #[test]
    fn multiline_literals_are_copied_verbatim() {
        let go = "package main\n\nfunc q() string {\nreturn `\n    SELECT *\n  FROM t\n`\n}\n";
        let out = format_code_builtin(go, "a.go", 4, false).unwrap();
        assert!(out.contains("`\n    SELECT *\n  FROM t\n`"), "{out}");
        assert!(out.contains("\treturn `"), "{out}");

        let ts = "function f() {\nconst s = `a ${x}\n   keep   \n`;\n}\n";
        let out = format_code_builtin(ts, "a.ts", 2, true).unwrap();
        assert!(out.contains("\n   keep   \n"), "{out}");
    }

    #[test]
    fn rust_lifetimes_and_crlf_are_handled() {
        let rs = "struct S<'a> {\r\nx: &'a str,\r\n}\r\n";
        let out = format_code_builtin(rs, "lib.rs", 4, true).unwrap();
        assert_eq!(out, "struct S<'a> {\r\n    x: &'a str,\r\n}\r\n");
    }

    #[test]
    fn literals_keep_trailing_spaces_on_their_first_line() {
        for (path, literal) in [
            ("a.ts", "`abc  \n  x`"),
            ("a.go", "`abc  \n  x`"),
            ("a.rs", "r#\"abc  \n  x\"#"),
            ("a.php", "'abc  \n  x'"),
        ] {
            let open_tag = if path.ends_with(".php") {
                "<?php\n"
            } else {
                ""
            };
            let src = format!("{open_tag}f({{\ns: {literal},\n}})\n");
            let out = format_code_builtin(&src, path, 2, !path.ends_with(".go")).unwrap();
            assert!(
                out.contains(&format!("s: {literal},\n}})")),
                "{path}: {out}"
            );
        }
    }

    #[test]
    fn regex_literals_and_css_urls_do_not_shift_the_lines_after_them() {
        let js = "function f(s) {\nif (/[\"'({]/.test(s)) {\ng(a / b, '/');\n}\n}\n";
        let out = format_code_builtin(js, "a.js", 2, true).unwrap();
        assert_eq!(
            out,
            "function f(s) {\n  if (/[\"'({]/.test(s)) {\n    g(a / b, '/');\n  }\n}\n"
        );

        // After a comment and inside `${...}`.
        let ts = "function f(s) {\nconst a = // quotes:\n/[\"'({]/;\nconst b = `${s.replace(/[\"'`{]/g, '')}`;\n}\n";
        let out = format_code_builtin(ts, "a.ts", 2, true).unwrap();
        assert_eq!(
            out,
            "function f(s) {\n  const a = // quotes:\n  /[\"'({]/;\n  const b = `${s.replace(/[\"'`{]/g, '')}`;\n}\n"
        );

        let css = "a {\nbackground: url(https://x.y/z.png);\n}\nb {\ncolor: red;\n}\n";
        let out = format_code_builtin(css, "a.css", 2, true).unwrap();
        assert_eq!(
            out,
            "a {\n  background: url(https://x.y/z.png);\n}\nb {\n  color: red;\n}\n"
        );
    }

    /// JSX and HTML around PHP code are indented by their own structure, and a continuation
    /// line by its expression: the brackets alone do not tell (#52).
    #[test]
    fn markup_and_continuation_lines_keep_their_indentation() {
        let jsx = "const a = (\n    <ul>\n        <li>x</li>\n    </ul>\n);\n";
        assert_eq!(format_code_builtin(jsx, "a.tsx", 4, true), None);
        assert_eq!(format_code_builtin(jsx, "a.js", 4, true), None);
        let template = "<ul>\n<?php foreach ($xs as $x): ?>\n    <li><?= $x ?></li>\n<?php endforeach; ?>\n</ul>\n";
        assert_eq!(format_code_builtin(template, "a.php", 4, true), None);
        // PHP code that only ends with `?>` is still formatted.
        let php = "<?php\nfunction f() {\nreturn 1;\n}\n?>\n";
        assert_eq!(
            format_code_builtin(php, "a.php", 4, true).as_deref(),
            Some("<?php\nfunction f() {\n    return 1;\n}\n?>\n")
        );

        for (path, tab, src) in [
            (
                "a.js",
                2,
                "function f() {\n  return a\n    .b()\n    .c();\n}\n",
            ),
            ("a.ts", 4, "const total = a\n    + b\n    - c;\n"),
            (
                "a.php",
                4,
                "<?php\n$q = DB::table('t')\n    ->where('a', 1)\n    ->get();\n",
            ),
            ("a.go", 4, "func f() {\n\tx := a.\n\t\tB()\n}\n"),
            (
                "lib.rs",
                4,
                "impl<T> Foo for Bar<T>\nwhere\n    T: Clone,\n    T: Copy,\n{\n    fn f() {}\n}\n",
            ),
        ] {
            // Go indents with tabs, as the settings give it.
            let spaces = !path.ends_with(".go");
            assert_eq!(format_code_builtin(src, path, tab, spaces), None, "{path}");
        }

        // The statement is re-indented and its continuation keeps its extra indentation.
        let js = "function f() {\nreturn a\n  .b();\n}\n";
        assert_eq!(
            format_code_builtin(js, "a.js", 2, true).as_deref(),
            Some("function f() {\n  return a\n    .b();\n}\n")
        );
        // Without `;`, after a `,`, a `case`, in CSS: no continuation goes on.
        for (path, tab, src, formatted) in [
            (
                "a.go",
                4,
                "func f() {\nx := a.\n\tB()\n\ty := 1\n}\n",
                "func f() {\n\tx := a.\n\t\tB()\n\ty := 1\n}\n",
            ),
            (
                "a.js",
                2,
                "function f() {\nreturn a\n  .b()\n  const c = 1\n}\n",
                "function f() {\n  return a\n    .b()\n  const c = 1\n}\n",
            ),
            (
                "lib.rs",
                4,
                "fn f(x: i32) -> i32 {\n    match x {\n    1 =>\n        foo(),\n        2 => bar(),\n    }\n}\n",
                "fn f(x: i32) -> i32 {\n    match x {\n        1 =>\n            foo(),\n        2 => bar(),\n    }\n}\n",
            ),
            (
                "lib.rs",
                4,
                "fn f() {\nspawn(\n\"job\",\n    || {\n        work();\n    },\n);\n}\n",
                "fn f() {\n    spawn(\n        \"job\",\n        || {\n            work();\n        },\n    );\n}\n",
            ),
            (
                "a.css",
                2,
                ".parent {\ncolor: red;\n  .child {\n    color: blue;\n  }\n}\n",
                ".parent {\n  color: red;\n  .child {\n    color: blue;\n  }\n}\n",
            ),
            (
                "a.css",
                2,
                "a {\n  color: red;\n}\n    .b {\n  color: blue;\n}\n",
                "a {\n  color: red;\n}\n.b {\n  color: blue;\n}\n",
            ),
        ] {
            let spaces = !path.ends_with(".go");
            assert_eq!(
                format_code_builtin(src, path, tab, spaces).as_deref(),
                Some(formatted),
                "{path}"
            );
        }
        // A chain around a multi-line callback, with a comment, a comparison at the end of a
        // line, a BOM before `<?php`, an upper-case `.TSX`.
        for (path, src) in [
            (
                "a.js",
                "function f() {\n  return a\n    // only active\n    .map((x) => {\n      return x + 1;\n    })\n    .filter((x) => x > 0);\n}\n",
            ),
            ("a.ts", "const ok = a ===\n    b;\n"),
            ("a.TSX", "const a = (\n    <ul>\n        <li>x</li>\n    </ul>\n);\n"),
        ] {
            assert_eq!(format_code_builtin(src, path, 2, !path.ends_with(".go")), None, "{path}");
        }
        let bom = "\u{feff}<?php\nfunction f() {\nreturn 1;\n}\n";
        assert_eq!(
            format_code_builtin(bom, "a.php", 4, true).as_deref(),
            Some("\u{feff}<?php\nfunction f() {\n    return 1;\n}\n")
        );
        // Blocks opened by a continuation line, comments, trailing comments, nested
        // continuations, `) where`, `where ... {}`.
        for (path, tab, src) in [
            ("lib.rs", 4, "fn f() {\n    xs.into_iter()\n        .foo(\n            a,\n            b,\n        )\n        .bar();\n}\n"),
            ("a.php", 4, "<?php\n$q = DB::table('t')\n    ->where(\n        'a',\n        1,\n    )\n    ->get();\n"),
            ("a.js", 2, "function f() {\n  return a\n    .map((x) => {\n      return x + 1;\n    }).filter((x) => {\n      return x > 0;\n    });\n}\n"),
            ("a.js", 2, "function f() {\n  return a\n    .filter((x) => x > 0)\n    // double each item\n    .map((x) => x * 2);\n}\n"),
            ("lib.rs", 4, "impl<T> Foo for Bar<T>\nwhere\n    T: Clone,\n    // also copyable\n    T: Copy,\n{\n    fn f() {}\n}\n"),
            ("a.php", 4, "<?php\n$q = DB::table('t')\n    # active\n    ->where('a', 1);\n"),
            ("lib.rs", 4, "trait Foo {\n    fn f<T>()\n    where\n        T: Clone; // trait item\n    fn g();\n    fn h();\n}\n"),
            ("lib.rs", 4, "impl<T, U> Foo for Bar<T, U>\nwhere\n    T: Clone\n        + Send,\n    U: Copy,\n{\n    fn f() {}\n}\n"),
            ("a.ts", 4, "const ok = a\n    && b\n        .trim()\n        .length > 0\n    || c;\n"),
            ("lib.rs", 4, "fn foo<T>(\n    x: T,\n) where\n    T: Clone,\n    T: Copy,\n{\n    x\n}\n"),
            ("lib.rs", 4, "trait Foo {\n    fn f<T>()\n    where T: Clone {}\n    fn g() {}\n}\n"),
            ("lib.rs", 4, "fn f<T>()\nwhere\n    T: Fn(\n        u8,\n    ) -> u8,\n    T: Copy,\n{\n}\n"),
            // A block opened after closing one of an earlier line, code after `/* */`, code after
            // a multi-line literal.
            ("a.js", 4, "function f() {\n    if (a &&\n        b) {\n        x();\n    } else {\n        y();\n    }\n}\n"),
            ("a.js", 4, "function foo(\n    a,\n    b) {\n    return a + b;\n}\n"),
            ("a.js", 4, "function f() {\n    if (\n        foo(\n            a\n    )) {\n        x();\n    }\n}\n"),
            ("a.json", 4, "{\n    \"a\": [\n        {\n            \"b\": 1\n    }]\n}\n"),
            ("a.js", 4, "function f() {\n    /* note */ if (a) {\n        x();\n    }\n    y();\n}\n"),
            ("a.js", 4, "function f() {\n    /*\n     * note\n     */ if (a) {\n        x();\n    }\n}\n"),
            ("a.js", 4, "function f() {\n    const s = foo(`\n        hello\n    `)\n        .trim();\n}\n"),
            ("a.js", 4, "function f() {\n    const s = `\n        hello\n    ` +\n        \"world\";\n}\n"),
        ] {
            assert_eq!(format_code_builtin(src, path, tab, !path.ends_with(".go")), None, "{path}: {src}");
        }
        for (path, src, formatted) in [
            (
                "a.go",
                "func f() {\nx := 1\n\t// next step\n\ty := 2\n}\n",
                "func f() {\n\tx := 1\n\t// next step\n\ty := 2\n}\n",
            ),
            (
                "lib.rs",
                "fn f() {\nif true {\n    a();\n}\n    // next step\n    b();\n}\n",
                "fn f() {\n    if true {\n        a();\n    }\n    // next step\n    b();\n}\n",
            ),
            (
                "lib.rs",
                "fn f() {\nspawn(\n\"job\", // name\n    || {\n        work();\n    },\n);\n}\n",
                "fn f() {\n    spawn(\n        \"job\", // name\n        || {\n            work();\n        },\n    );\n}\n",
            ),
            // A line opening several brackets indents its block once.
            ("a.js", "foo(function() {\nbar();\n});\n", "foo(function() {\n    bar();\n});\n"),
            (
                "a.php",
                "<?php\n$a = array_map(function ($x) {\nreturn $x;\n}, $xs);\n",
                "<?php\n$a = array_map(function ($x) {\n    return $x;\n}, $xs);\n",
            ),
        ] {
            assert_eq!(
                format_code_builtin(src, path, 4, !path.ends_with(".go")).as_deref(),
                Some(formatted),
                "{path}"
            );
        }
        // A statement that is no continuation is still fixed.
        let rs = "fn f() {\nlet a = 1;\n        let b = 2;\n}\n";
        assert_eq!(
            format_code_builtin(rs, "lib.rs", 4, true).as_deref(),
            Some("fn f() {\n    let a = 1;\n    let b = 2;\n}\n")
        );
    }

    #[test]
    fn files_without_brace_structure_are_left_alone() {
        for (path, src) in [
            ("a.sh", "cat <<EOF\nline   \n\n\n\n  indented\nEOF\n"),
            ("a.yaml", "run: |\n  a  \n\n\n  b\n"),
            ("a.md", "one  \ntwo\n"),
            ("a.py", "def f():\n    pass\n\n\ndef g():\n    pass\n"),
        ] {
            assert_eq!(
                format_code_builtin(src, path, 4, !path.ends_with(".go")),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn php_heredoc_is_left_alone() {
        let php = "<?php\nfunction f() {\n$s = <<<EOT\n  text\nEOT;\n}\n";
        assert!(format_code_builtin(php, "a.php", 4, true).is_none());
    }
}
