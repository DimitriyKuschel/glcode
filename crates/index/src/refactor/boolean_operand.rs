//! Lexical extent of the boolean operand at the caret, for Invert Boolean.
//!
//! Negating only the identifier under the caret puts the `!` inside a member chain
//! (`cfg.!enabled`, issue #19), so Invert Boolean widens it to the whole operand first. This is a
//! byte-level scan over the source and its code mask (`build_code_mask`: strings and comments
//! are not code); wherever it cannot delimit the operand it gives up, because offering no
//! action is better than producing invalid code.

use super::code_actions::is_ident_byte;
use crate::symbols::Language;

pub(super) fn is_code_at(mask: &[bool], i: usize) -> bool {
    mask.get(i).copied().unwrap_or(false)
}

/// Bytes of a name: identifier bytes plus `$`, which JS/TS/Java names may contain (`$store`,
/// `$(...)`, `foo$bar`) and which starts PHP variables.
fn is_name_byte(c: u8, lang: Language) -> bool {
    is_ident_byte(c, lang)
        || (c == b'$'
            && matches!(
                lang,
                Language::JavaScript | Language::TypeScript | Language::Java
            ))
}

fn is_ws_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_quote(b: u8) -> bool {
    matches!(b, b'"' | b'\'' | b'`')
}

/// First byte of a string literal (after any prefix); Rust raw strings start with `r`.
fn opens_string(b: u8, lang: Language) -> bool {
    is_quote(b) || (lang == Language::Rust && b == b'r')
}

/// Last byte of a string literal; Rust raw strings end with `#`.
fn closes_string(b: u8, lang: Language) -> bool {
    is_quote(b) || (lang == Language::Rust && b == b'#')
}

/// Position after the last non-whitespace byte before `pos`.
fn skip_ws_back(b: &[u8], mut pos: usize) -> usize {
    while pos > 0 && is_ws_byte(b[pos - 1]) {
        pos -= 1;
    }
    pos
}

/// Position of the first non-whitespace byte at or after `pos`.
fn skip_ws_fwd(b: &[u8], mut pos: usize) -> usize {
    while pos < b.len() && is_ws_byte(b[pos]) {
        pos += 1;
    }
    pos
}

/// Position after the last byte before `pos` that is not a space or tab (same line).
fn skip_spaces_back(b: &[u8], mut pos: usize) -> usize {
    while pos > 0 && matches!(b[pos - 1], b' ' | b'\t') {
        pos -= 1;
    }
    pos
}

/// Position of the first byte at or after `pos` that is not a space or tab (same line).
fn skip_spaces_fwd(b: &[u8], mut pos: usize) -> usize {
    while pos < b.len() && matches!(b[pos], b' ' | b'\t') {
        pos += 1;
    }
    pos
}

fn starts_line_comment(b: &[u8], pos: usize) -> bool {
    b[pos..].starts_with(b"//") || b[pos] == b'#'
}

/// Like [`skip_ws_back`], also skipping comments (`foo // why\n    .bar()`). A string literal
/// is not skipped, including one with a comment glued to it (`/*c*/"ab"`).
fn skip_trivia_back(b: &[u8], mask: &[bool], mut pos: usize) -> usize {
    loop {
        pos = skip_ws_back(b, pos);
        if pos == 0 || is_code_at(mask, pos - 1) {
            return pos;
        }
        let mut run = pos - 1;
        while run > 0 && !is_code_at(mask, run - 1) {
            run -= 1;
        }
        // A line comment runs to the end of the line, so it is the whole non-code run; a
        // block comment must end exactly where the run does.
        let whole_comment = starts_line_comment(b, run)
            || (b[run..].starts_with(b"/*")
                && pos - run >= 4
                && find(&b[run + 2..pos], b"*/") == Some(pos - run - 4));
        if !whole_comment {
            return pos;
        }
        pos = run;
    }
}

/// Like [`skip_ws_fwd`], also skipping comments.
fn skip_trivia_fwd(b: &[u8], mask: &[bool], mut pos: usize) -> usize {
    loop {
        pos = skip_ws_fwd(b, pos);
        if pos >= b.len() || is_code_at(mask, pos) {
            return pos;
        }
        if starts_line_comment(b, pos) {
            while pos < b.len() && !is_code_at(mask, pos) {
                pos += 1;
            }
        } else if b[pos..].starts_with(b"/*") {
            pos = find(&b[pos + 2..], b"*/").map_or(b.len(), |i| pos + 2 + i + 2);
        } else {
            return pos;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A word as keywords are spelled in the lists below: PHP keywords are case-insensitive
/// (`OR`, `AND`, `NEW`).
fn keyword_form(word: &str, lang: Language) -> std::borrow::Cow<'_, str> {
    if lang == Language::Php && word.bytes().any(|c| c.is_ascii_uppercase()) {
        word.to_ascii_lowercase().into()
    } else {
        word.into()
    }
}

/// Keywords of `lang` after which an expression starts: such a word is not a receiver, a callee
/// in front of `(` (`if (x)`, `not(x)`) or an operand in front of a binary `*`/`<-`.
fn is_expression_keyword(word: &str, lang: Language) -> bool {
    let word = &*keyword_form(word, lang);
    match lang {
        Language::Go => matches!(
            word,
            "if" | "else"
                | "for"
                | "range"
                | "return"
                | "switch"
                | "case"
                | "select"
                | "go"
                | "defer"
                | "func"
        ),
        Language::Rust => matches!(
            word,
            "if" | "else"
                | "while"
                | "for"
                | "in"
                | "return"
                | "break"
                | "match"
                | "let"
                | "mut"
                | "ref"
        ),
        Language::JavaScript | Language::TypeScript => matches!(
            word,
            "if" | "else"
                | "while"
                | "for"
                | "in"
                | "new"
                | "default"
                | "return"
                | "switch"
                | "case"
                | "do"
                | "catch"
                | "with"
                | "throw"
                | "typeof"
                | "instanceof"
                | "void"
                | "delete"
                | "await"
                | "yield"
        ),
        Language::Python => matches!(
            word,
            "if" | "elif"
                | "else"
                | "while"
                | "for"
                | "in"
                | "return"
                | "not"
                | "and"
                | "or"
                | "is"
                | "assert"
                | "yield"
                | "await"
                | "del"
                | "with"
                | "except"
                | "raise"
        ),
        Language::Php => matches!(
            word,
            "if" | "elseif"
                | "else"
                | "while"
                | "for"
                | "foreach"
                | "new"
                | "clone"
                | "return"
                | "switch"
                | "case"
                | "match"
                | "do"
                | "catch"
                | "throw"
                | "and"
                | "or"
                | "xor"
                | "echo"
                | "print"
                | "yield"
                | "instanceof"
                | "include"
                | "include_once"
                | "require"
                | "require_once"
        ),
        Language::Java => matches!(
            word,
            "if" | "else"
                | "while"
                | "for"
                | "return"
                | "switch"
                | "case"
                | "do"
                | "catch"
                | "throw"
                | "assert"
                | "yield"
                | "instanceof"
                | "synchronized"
                | "new"
        ),
        _ => false,
    }
}

/// Whether the word starting at `ws` is an expression keyword, and not a member name spelled
/// like one (`opt.or(x)`, `promise.catch(f)`, `re.match(p, s)`); a Rust label (`break 'l x`)
/// counts as one too.
fn is_keyword_at(b: &[u8], mask: &[bool], ws: usize, word: &str, lang: Language) -> bool {
    let label = lang == Language::Rust && ws > 0 && b[ws - 1] == b'\'';
    label
        || (is_expression_keyword(word, lang)
            && member_op_before(b, mask, skip_trivia_back(b, mask, ws), lang) == 0)
}

/// Whether the group opening at `open` is the condition of a statement (`if (x)`,
/// `while (x)`): what follows it is no call or index on it.
fn is_statement_header(b: &[u8], mask: &[bool], open: usize, lang: Language) -> bool {
    // Only C-style statements put their condition in parentheses; in Go, Rust and Python a
    // group after `if` belongs to the condition (`if (f)(x)`).
    if !matches!(
        lang,
        Language::JavaScript | Language::TypeScript | Language::Java | Language::Php
    ) {
        return false;
    }
    let Some((mut ws, mut w)) = word_before(b, mask, skip_trivia_back(b, mask, open), lang) else {
        return false;
    };
    // `for await (const x of xs)`
    if w == "await" {
        match word_before(b, mask, skip_trivia_back(b, mask, ws), lang) {
            Some(prev) => (ws, w) = prev,
            None => return false,
        }
    }
    matches!(
        &*keyword_form(w, lang),
        "if" | "elseif"
            | "while"
            | "for"
            | "foreach"
            | "switch"
            | "catch"
            | "with"
            | "synchronized"
    ) && is_keyword_at(b, mask, ws, w, lang)
}

/// Whether the name starting at `ws` directly follows a `/`: in JS/TS the flags of a regex
/// literal (`/a|b/i.test(s)`), which this scan cannot delimit.
fn after_regex(b: &[u8], mask: &[bool], ws: usize, lang: Language) -> bool {
    matches!(lang, Language::JavaScript | Language::TypeScript)
        && ws > 0
        && b[ws - 1] == b'/'
        && is_code_at(mask, ws - 1)
}

/// The name ending at `end` (exclusive), with its start. It includes what `identifier_at`
/// leaves out: a JS private `#`, a Rust raw identifier's `r#`, PHP's `$$`.
fn word_before<'a>(
    b: &'a [u8],
    mask: &[bool],
    end: usize,
    lang: Language,
) -> Option<(usize, &'a str)> {
    let mut i = end;
    while i > 0 && is_name_byte(b[i - 1], lang) && is_code_at(mask, i - 1) {
        i -= 1;
        if lang == Language::Php && b[i] == b'$' {
            // A variable starts at its `$`, or at the first of `$$name`.
            while i > 0 && b[i - 1] == b'$' {
                i -= 1;
            }
            break;
        }
    }
    if i == end {
        return None;
    }
    match lang {
        Language::Rust
            if i >= 2
                && b[i - 1] == b'#'
                && b[i - 2] == b'r'
                && (i == 2 || !is_name_byte(b[i - 3], lang)) =>
        {
            i -= 2;
        }
        Language::JavaScript | Language::TypeScript
            if i >= 1 && b[i - 1] == b'#' && is_code_at(mask, i - 1) =>
        {
            i -= 1;
        }
        _ => {}
    }
    Some((i, std::str::from_utf8(&b[i..end]).unwrap_or("")))
}

/// End of the name starting at `pos` (with a JS private `#` or a Rust raw `r#`).
fn name_end(b: &[u8], pos: usize, lang: Language) -> usize {
    let mut i = pos;
    match lang {
        Language::Rust
            if b[pos..].starts_with(b"r#")
                && b.get(pos + 2).is_some_and(|&c| is_name_byte(c, lang)) =>
        {
            i += 2;
        }
        Language::JavaScript | Language::TypeScript if b[pos] == b'#' => i += 1,
        _ => {}
    }
    while i < b.len() && is_name_byte(b[i], lang) {
        i += 1;
    }
    i
}

/// The name starting at `pos`.
fn word_at(b: &[u8], pos: usize, lang: Language) -> &str {
    std::str::from_utf8(&b[pos..name_end(b, pos, lang)]).unwrap_or("")
}

/// Whether the byte can end an operand (so a following `?`/`!` may be postfix and a following
/// `*`/`<-` is binary).
fn ends_operand(c: u8, lang: Language) -> bool {
    is_name_byte(c, lang) || matches!(c, b')' | b']') || (lang == Language::Rust && c == b'?')
}

/// Whether the `?`/`!` at `at` is a postfix operator on the operand before it: Rust's `?`
/// (`x?.y`, `f()?[0]`) and macro bang (`m!(x)`) and TypeScript's non-null `a!`. Elsewhere it is
/// a ternary (`c?(x):y`), part of `!=` or of optional chaining (a member operator).
fn is_postfix_mark(b: &[u8], mask: &[bool], at: usize, lang: Language) -> bool {
    if at == 0 || !is_code_at(mask, at) || !ends_operand(b[at - 1], lang) {
        return false;
    }
    let next = b.get(at + 1).copied();
    match (b[at], lang) {
        (b'?', Language::Rust) => true,
        (b'!', Language::Rust) => matches!(next, Some(b'(' | b'[' | b'{')),
        (b'!', Language::TypeScript) => next != Some(b'='),
        _ => false,
    }
}

/// The bracket matching the one at `pos` (`(`/`[`/`{` forward, `)`/`]`/`}` backward), skipping
/// brackets in strings and comments. `None` when unbalanced or mismatched.
fn matching_bracket(b: &[u8], mask: &[bool], pos: usize) -> Option<usize> {
    let partner = |c: u8| match c {
        b'(' => Some(b')'),
        b'[' => Some(b']'),
        b'{' => Some(b'}'),
        b')' => Some(b'('),
        b']' => Some(b'['),
        b'}' => Some(b'{'),
        _ => None,
    };
    let forward = matches!(*b.get(pos)?, b'(' | b'[' | b'{');
    partner(b[pos])?;
    // Brackets still to be closed (forward) / opened (backward), innermost last.
    let mut pending: Vec<u8> = Vec::new();
    let mut i = pos;
    loop {
        let c = b[i];
        if is_code_at(mask, i) {
            if let Some(p) = partner(c) {
                if matches!(c, b'(' | b'[' | b'{') == forward {
                    pending.push(p);
                } else {
                    if pending.pop()? != c {
                        return None;
                    }
                    if pending.is_empty() {
                        return Some(i);
                    }
                }
            }
        }
        if forward {
            i += 1;
            if i >= b.len() {
                return None;
            }
        } else {
            i = i.checked_sub(1)?;
        }
    }
}

/// Bytes a generic argument list may hold (between its `<` and `>`).
fn is_type_byte(c: u8, lang: Language) -> bool {
    let common = c.is_ascii_alphanumeric() || c >= 0x80 || matches!(c, b'_' | b',' | b' ');
    common
        || match lang {
            // `Vec<(u8, u8)>`, `[u8; 4]`, `&'a str`, `*const T`, `dyn A + Send`, `a::B`.
            Language::Rust => matches!(
                c,
                b':' | b'&' | b'\'' | b'[' | b']' | b';' | b'(' | b')' | b'*' | b'+'
            ),
            // `string | null`, `A & B`, `"a"`, `T[]`, `java.lang.String`, `? extends T`.
            Language::TypeScript | Language::Java => matches!(
                c,
                b'.' | b'[' | b']' | b'?' | b'|' | b'&' | b'\'' | b'"' | b'$'
            ),
            _ => false,
        }
}

/// Whether the generic argument list `b[open..=close]` is introduced as one: Rust only has
/// them in expressions after `::` (turbofish), TypeScript/Java after a name; other languages
/// have none. Logical operators mean a comparison chain (`a<b && c>(d)`), not types.
fn is_generic_list(b: &[u8], open: usize, close: usize, lang: Language) -> bool {
    let list = &b[open..=close];
    match lang {
        Language::Rust => open >= 2 && &b[open - 2..open] == b"::",
        Language::TypeScript | Language::Java => {
            open > 0
                && is_name_byte(b[open - 1], lang)
                && find(list, b"&&").is_none()
                && find(list, b"||").is_none()
        }
        _ => false,
    }
}

fn has_generics(lang: Language) -> bool {
    matches!(lang, Language::Rust | Language::TypeScript | Language::Java)
}

/// Opening `<` of the angle-bracketed type list that closes at `close`.
fn angle_open_back(b: &[u8], close: usize, lang: Language) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = close + 1;
    while i > 0 {
        i -= 1;
        match b[i] {
            b'>' => depth += 1,
            b'<' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            c if is_type_byte(c, lang) => {}
            _ => return None,
        }
    }
    None
}

/// Opening `<` of the generic argument list that closes at `close` (`collect::<Vec<_>>`,
/// `get<string | null>`).
fn generic_open_back(b: &[u8], close: usize, lang: Language) -> Option<usize> {
    angle_open_back(b, close, lang).filter(|&open| is_generic_list(b, open, close, lang))
}

/// Closing `>` of the generic argument list that opens at `open`.
fn generic_close_fwd(b: &[u8], open: usize, lang: Language) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return is_generic_list(b, open, i, lang).then_some(i);
                }
            }
            c if is_type_byte(c, lang) => {}
            _ => return None,
        }
    }
    None
}

/// Whether `::` is a path/member operator of `lang` (in Java it makes a method reference).
fn has_path_op(lang: Language) -> bool {
    matches!(lang, Language::Rust | Language::Php | Language::Java)
}

/// Length of the member/path operator ending at `end` (exclusive): `.` (not `..`/`...`; in PHP
/// it concatenates strings), PHP `->`, `::`, and optional chaining `?.` (JS/TS), `?->` (PHP).
fn member_op_before(b: &[u8], mask: &[bool], end: usize, lang: Language) -> usize {
    if end == 0 || !is_code_at(mask, end - 1) {
        return 0;
    }
    let optional = |len: usize| {
        if end > len && b[end - len - 1] == b'?' {
            len + 1
        } else {
            len
        }
    };
    match b[end - 1] {
        b'.' if matches!(lang, Language::JavaScript | Language::TypeScript)
            && (end < 2 || b[end - 2] != b'.') =>
        {
            optional(1)
        }
        b'.' if lang != Language::Php && (end < 2 || b[end - 2] != b'.') => 1,
        b'>' if lang == Language::Php && end >= 2 && b[end - 2] == b'-' => optional(2),
        b':' if has_path_op(lang) && end >= 2 && b[end - 2] == b':' => 2,
        _ => 0,
    }
}

/// Whether the word at `s..e` in code stands alone: it is no member (`obj.true`, `$o->true`,
/// `Status::TRUE`) and no part of a longer name (`this.#true`, `r#true`, `$true` in JS,
/// `App\TRUE` in PHP). PHP's global `\true` stands alone.
pub(super) fn stands_alone(b: &[u8], mask: &[bool], s: usize, e: usize, lang: Language) -> bool {
    let namespace = |at: usize| lang == Language::Php && b.get(at) == Some(&b'\\');
    let glued_before = s > 0
        && (is_name_byte(b[s - 1], lang)
            || b[s - 1] == b'#'
            || namespace(s - 1) && s > 1 && is_name_byte(b[s - 2], lang));
    let glued_after = b.get(e).is_some_and(|&c| is_name_byte(c, lang)) || namespace(e);
    !glued_before
        && !glued_after
        && member_op_before(b, mask, skip_trivia_back(b, mask, s), lang) == 0
}

/// Length of the member/path operator starting at `pos` (see [`member_op_before`]).
fn member_op_at(b: &[u8], mask: &[bool], pos: usize, lang: Language) -> usize {
    if pos >= b.len() || !is_code_at(mask, pos) {
        return 0;
    }
    match b[pos] {
        // `a?.5:1` is a ternary.
        b'?' if matches!(lang, Language::JavaScript | Language::TypeScript)
            && b.get(pos + 1) == Some(&b'.')
            && b.get(pos + 2).is_none_or(|c| !c.is_ascii_digit()) =>
        {
            2
        }
        b'?' if lang == Language::Php && b[pos + 1..].starts_with(b"->") => 3,
        b'.' if lang != Language::Php && b.get(pos + 1) != Some(&b'.') => 1,
        b'-' if lang == Language::Php && b.get(pos + 1) == Some(&b'>') => 2,
        b':' if has_path_op(lang) && b.get(pos + 1) == Some(&b':') => 2,
        _ => 0,
    }
}

/// End of what the bracket group (or template literal) opening at `open` applies to, when it
/// is a call, index or macro invocation (`f(x)`, `f (x)`, `a[i]`, `m!(x)`, `g::<T>(x)`,
/// `"s"[0]`, `f?.(x)`, `` t(l)`x` ``) rather than a parenthesized expression or a literal
/// (`if (x)`, `not(x)`, `[1, 2]`).
fn callee_end(b: &[u8], mask: &[bool], open: usize, lang: Language) -> Option<usize> {
    let p = skip_spaces_back(b, open);
    let prev = p.checked_sub(1)?;
    let c = b[prev];
    // An optional call or index `f?.(x)`, `a?.[i]`, a Go type assertion `x.(T)`: the group
    // applies to what precedes the operator.
    if c == b'.' && p == open && is_code_at(mask, prev) {
        return match lang {
            Language::JavaScript | Language::TypeScript if prev > 0 && b[prev - 1] == b'?' => {
                Some(skip_trivia_back(b, mask, prev - 1))
            }
            Language::Go if b[open] == b'(' => Some(skip_trivia_back(b, mask, prev)),
            _ => None,
        };
    }
    let applies = if !is_code_at(mask, prev) {
        closes_string(c, lang)
    } else {
        match c {
            // A cast applies to what follows it; Java calls nothing that is parenthesized.
            b')' if (lang == Language::Java && b[open] == b'(')
                || (lang == Language::Php && cast_before(b, mask, p, lang).is_some()) =>
            {
                false
            }
            b')' => matching_bracket(b, mask, prev)
                .is_some_and(|o| !is_statement_header(b, mask, o, lang)),
            b']' => true,
            b'?' | b'!' => is_postfix_mark(b, mask, prev, lang),
            b'>' => generic_open_back(b, prev, lang).is_some(),
            c if is_name_byte(c, lang) => word_before(b, mask, p, lang)
                .is_some_and(|(ws, w)| !is_keyword_at(b, mask, ws, w, lang)),
            _ => false,
        }
    };
    applies.then_some(p)
}

/// Whether a bracket group or literal starting at `start` that is no call or index may stand
/// on its own after what precedes it (whitespace and comments skipped): an operator, an opening
/// bracket, a keyword. After a name, a bracket, a string or a `}` on the same line
/// (`Cfg{..}[k]`, `items\n[i]`), or a generic `>` that is not understood, it cannot be told
/// apart from a receiver.
fn may_precede_group(b: &[u8], mask: &[bool], start: usize, lang: Language) -> bool {
    let p = skip_trivia_back(b, mask, start);
    let Some(prev) = p.checked_sub(1) else {
        return true;
    };
    if !is_code_at(mask, prev) {
        // The `{` opening an interpolation (`${(x).y}`, `f"{(x).y}"`).
        return b[prev] == b'{';
    }
    match b[prev] {
        // After `if (x)` a statement begins, after a cast its operand.
        b')' => {
            matching_bracket(b, mask, prev).is_some_and(|o| is_statement_header(b, mask, o, lang))
                || cast_before(b, mask, p, lang).is_some()
        }
        // A block that ends on an earlier line, not a literal (`Cfg{}.ok`).
        b'}' => b[p..start].contains(&b'\n'),
        b']' => false,
        // `=>`, `>=`, `->` are operators, and so is any `>` in languages without generics.
        b'>' => !has_generics(lang) || (prev > 0 && matches!(b[prev - 1], b'=' | b'-')),
        c if is_name_byte(c, lang) => {
            word_before(b, mask, p, lang).is_some_and(|(ws, w)| is_keyword_at(b, mask, ws, w, lang))
        }
        _ => true,
    }
}

/// Whether a string literal (with an optional prefix such as `f`) starts at `pos`.
fn starts_string_at(b: &[u8], mask: &[bool], pos: usize, lang: Language) -> bool {
    let quote = (pos..b.len().min(pos + 4)).find(|&i| !is_name_byte(b[i], lang));
    quote.is_some_and(|q| is_quote(b[q]) && !is_code_at(mask, q))
}

/// End (exclusive) of the string literal opening at `open`, interpolations (`f"{x}"`,
/// `` `${x}` ``, code in the mask) included.
fn string_literal_end(b: &[u8], mask: &[bool], open: usize) -> Option<usize> {
    let quote = b[open];
    let mut i = open + 1;
    loop {
        while i < b.len() && !is_code_at(mask, i) {
            i += 1;
        }
        match b[i - 1] {
            c if c == quote && i - 1 > open => return Some(i),
            // An interpolation: its code runs to the non-code `}` that closes it.
            b'{' if i < b.len() => {
                while i < b.len() && is_code_at(mask, i) {
                    i += 1;
                }
                if i >= b.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
}

/// Start of the string literal whose last byte is at `last`, interpolations included, with its
/// prefix (`b"…"`, `f'…'`) or JS template tag. `None` for Python's implicit concatenation
/// (`"a" "b".upper()`): one literal of several is not the receiver.
fn string_literal_start(b: &[u8], mask: &[bool], last: usize, lang: Language) -> Option<usize> {
    let mut i = last;
    loop {
        while i > 0 && !is_code_at(mask, i - 1) {
            i -= 1;
        }
        // The non-code run starts at the opening quote or at the `}` closing an interpolation.
        if b[i] != b'}' || i == 0 {
            break;
        }
        while i > 0 && is_code_at(mask, i - 1) {
            i -= 1;
        }
        if i == 0 {
            return None;
        }
    }
    if !opens_string(b[i], lang) {
        return None;
    }
    let start = match word_before(b, mask, i, lang) {
        Some((ws, word)) if !is_keyword_at(b, mask, ws, word, lang) => ws,
        _ => i,
    };
    (!follows_string(b, mask, start, lang)).then_some(start)
}

/// Whether a Python string literal starting at `start` continues one before it (implicit
/// concatenation `"a" "b"`).
fn follows_string(b: &[u8], mask: &[bool], start: usize, lang: Language) -> bool {
    let p = skip_trivia_back(b, mask, start);
    lang == Language::Python && p > 0 && !is_code_at(mask, p - 1)
}

/// Start of the receiver expression ending at `end` (exclusive), i.e. what stands before a
/// member operator: a name, string literal or bracketed group, with the calls, index
/// expressions, generic arguments and postfix `?`/`!` applied to it.
fn receiver_start(b: &[u8], mask: &[bool], mut end: usize, lang: Language) -> Option<usize> {
    loop {
        let last = end.checked_sub(1)?;
        let c = b[last];
        if !is_code_at(mask, last) {
            // A string literal (`"abc".len()`, Rust `r#"x"#.len()`); a comment is no receiver.
            if !closes_string(c, lang) {
                return None;
            }
            let start = string_literal_start(b, mask, last, lang)?;
            // A template literal tagged by a call, index, generic or non-null expression
            // (`t(lang)`x``, `sql<Row>`x``) belongs to it.
            if matches!(lang, Language::JavaScript | Language::TypeScript) && b[start] == b'`' {
                if let Some(tag) = callee_end(b, mask, start, lang) {
                    end = tag;
                    continue;
                }
            }
            return may_precede_group(b, mask, start, lang).then_some(start);
        }
        match c {
            b')' | b']' => {
                let open = matching_bracket(b, mask, last)?;
                if let Some(callee) = callee_end(b, mask, open, lang) {
                    end = callee;
                    continue;
                }
                return may_precede_group(b, mask, open, lang).then_some(open);
            }
            b'>' => {
                let open = angle_open_back(b, last, lang)?;
                if is_generic_list(b, open, last, lang) {
                    end = if lang == Language::Rust {
                        open - 2
                    } else {
                        open
                    };
                } else if lang == Language::Rust && may_precede_group(b, mask, open, lang) {
                    // A qualified path `<T as Trait>::f`.
                    return Some(open);
                } else {
                    return None;
                }
            }
            b'?' | b'!' if is_postfix_mark(b, mask, last, lang) => end = last,
            c if is_name_byte(c, lang) => {
                let (ws, word) = word_before(b, mask, end, lang)?;
                let receiver = (!is_keyword_at(b, mask, ws, word, lang) || word == "new") // `new.target`
                        && !after_regex(b, mask, ws, lang);
                return receiver.then_some(ws);
            }
            _ => return None,
        }
    }
}

/// Whether something before a Rust `::` ending at `end` is its qualifier; otherwise the path
/// starts at the crate root (`::my_crate::FLAG`).
fn has_qualifier(b: &[u8], mask: &[bool], end: usize, lang: Language) -> bool {
    if end == 0 || !is_code_at(mask, end - 1) {
        return false;
    }
    match b[end - 1] {
        // `Vec::<u8>::new`, `<T as Trait>::f`, not the `=>` of a match arm.
        b'>' => !(end >= 2 && matches!(b[end - 2], b'=' | b'-')),
        b')' | b']' => true,
        c if is_name_byte(c, lang) => word_before(b, mask, end, lang)
            .is_some_and(|(ws, w)| !is_keyword_at(b, mask, ws, w, lang)),
        _ => false,
    }
}

/// Start of a cast that ends at `p`, in front of an operand: Java `(boolean) map.get(k)`, PHP
/// `(bool) $x`. A cast binds at least as tight as `!`, so the negation goes before it.
fn cast_before(b: &[u8], mask: &[bool], p: usize, lang: Language) -> Option<usize> {
    if !matches!(lang, Language::Java | Language::Php)
        || p == 0
        || b[p - 1] != b')'
        || !is_code_at(mask, p - 1)
    {
        return None;
    }
    let open = matching_bracket(b, mask, p - 1)?;
    let inner = &b[open + 1..p - 1];
    let is_cast = if lang == Language::Php {
        let ty = std::str::from_utf8(inner)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        matches!(
            ty.as_str(),
            "bool"
                | "boolean"
                | "int"
                | "integer"
                | "float"
                | "double"
                | "real"
                | "string"
                | "binary"
                | "array"
                | "object"
                | "unset"
        )
    } else {
        inner.first().is_some_and(|&c| c.is_ascii_alphabetic())
            && inner.iter().all(|&c| {
                is_name_byte(c, lang)
                    || matches!(
                        c,
                        b'.' | b'<' | b'>' | b'[' | b']' | b',' | b' ' | b'?' | b'&'
                    )
            })
    };
    // Not a call's arguments (`get(STRING)`) or the condition of `if (x) a.b = c;`.
    let before = skip_trivia_back(b, mask, open);
    let follows_operator = before == 0
        || match b[before - 1] {
            // `(boolean) (Boolean) x`
            b')' => cast_before(b, mask, before, lang).is_some(),
            b']' | b'}' => false,
            c if is_name_byte(c, lang) => {
                word_before(b, mask, before, lang).is_some_and(|(_, w)| {
                    matches!(
                        &*keyword_form(w, lang),
                        "return"
                            | "yield"
                            | "assert"
                            | "case"
                            | "throw"
                            | "echo"
                            | "print"
                            | "and"
                            | "or"
                            | "xor"
                    )
                })
            }
            _ => true,
        };
    (is_cast && follows_operator).then_some(open)
}

/// Start of a prefix in front of `start` that binds tighter than the negation and so belongs to
/// the operand: `new` (JS/TS/Java/PHP), `clone` and `@` (PHP), `await` (JS/TS/Python), a cast, Go/Rust
/// dereference `*p` and Go receive `<-ch` (unary only: not `a * b`, `ch <- v`).
fn tighter_prefix(b: &[u8], mask: &[bool], start: usize, lang: Language) -> Option<usize> {
    let p = skip_trivia_back(b, mask, start);
    if let Some((ws, word)) = word_before(b, mask, p, lang) {
        let prefix = match &*keyword_form(word, lang) {
            "new" => matches!(
                lang,
                Language::JavaScript | Language::TypeScript | Language::Java | Language::Php
            ),
            "await" => matches!(
                lang,
                Language::JavaScript | Language::TypeScript | Language::Python
            ),
            "clone" => lang == Language::Php,
            _ => false,
        };
        // In JS/TS both words are also valid property names (`cfg.new`).
        let property = matches!(lang, Language::JavaScript | Language::TypeScript)
            && member_op_before(b, mask, skip_trivia_back(b, mask, ws), lang) > 0;
        return (prefix && !property).then_some(ws);
    }
    if let Some(cast) = cast_before(b, mask, p, lang) {
        return Some(cast);
    }
    if p == 0 || !is_code_at(mask, p - 1) {
        return None;
    }
    let op_start = match (b[p - 1], lang) {
        // PHP error suppression `@f()`.
        (b'@', Language::Php) => return Some(p - 1),
        (b'*', Language::Go | Language::Rust) => p - 1,
        (b'-', Language::Go) if p >= 2 && b[p - 2] == b'<' => p - 2,
        _ => return None,
    };
    let q = skip_trivia_back(b, mask, op_start);
    let unary = q == 0
        || !ends_operand(b[q - 1], lang)
        || word_before(b, mask, q, lang).is_some_and(|(ws, w)| is_keyword_at(b, mask, ws, w, lang));
    unary.then_some(op_start)
}

/// End of the postfix expression whose head ends at `end`: the calls, index expressions,
/// postfix `?`/`!` and further members that follow it. `None` when a string literal that
/// follows cannot be delimited.
fn operand_end(b: &[u8], mask: &[bool], mut end: usize, lang: Language) -> Option<usize> {
    loop {
        // A string literal right after a name: its prefix (`f"…"`, `b"…"`) or a JS tag, also
        // a call or index (`t(lang)`x``).
        if let Some(&c) = b.get(end) {
            let tag = end > 0
                && (is_name_byte(b[end - 1], lang)
                    || (c == b'`' && callee_end(b, mask, end, lang) == Some(end)));
            if is_quote(c) && !is_code_at(mask, end) && tag {
                end = string_literal_end(b, mask, end)?;
                if lang == Language::Python
                    && starts_string_at(b, mask, skip_trivia_fwd(b, mask, end), lang)
                {
                    return None; // implicit concatenation `f"a" "b"`
                }
                continue;
            }
        }
        // A call or index, also after spaces (`foo (x)`), but not after `if (x)`.
        let open = skip_spaces_fwd(b, end);
        if matches!(b.get(open), Some(b'(' | b'['))
            && is_code_at(mask, open)
            && callee_end(b, mask, open, lang) == Some(end)
        {
            match matching_bracket(b, mask, open) {
                Some(close) => {
                    end = close + 1;
                    continue;
                }
                None => return Some(end),
            }
        }
        if is_postfix_mark(b, mask, end, lang) {
            end += 1;
            continue;
        }
        // PHP namespace path `App\Config`.
        if lang == Language::Php
            && b.get(end) == Some(&b'\\')
            && is_code_at(mask, end)
            && b.get(end + 1).is_some_and(|&c| is_name_byte(c, lang))
        {
            end = name_end(b, end + 1, lang);
            continue;
        }
        // Whitespace and comments may surround the operator in chains split across lines.
        let op_pos = skip_trivia_fwd(b, mask, end);
        let op = member_op_at(b, mask, op_pos, lang);
        if op == 0 {
            return Some(end);
        }
        let name = skip_trivia_fwd(b, mask, op_pos + op);
        match b.get(name) {
            Some(&c)
                if (is_name_byte(c, lang) || c == b'#')
                    && is_code_at(mask, name)
                    && name_end(b, name, lang) > name + usize::from(c == b'#') =>
            {
                end = name_end(b, name, lang);
            }
            // Go type assertion `x.(T)`, JS `a?.(x)` / `a?.[i]`.
            Some(b'(' | b'[') if b[op_pos + op - 1] == b'.' && is_code_at(mask, name) => {
                match matching_bracket(b, mask, name) {
                    Some(close) => end = close + 1,
                    None => return Some(end),
                }
            }
            Some(b'<') if lang == Language::Rust && op == 2 => {
                match generic_close_fwd(b, name, lang) {
                    Some(close) => end = close + 1,
                    None => return Some(end),
                }
            }
            _ => return Some(end),
        }
    }
}

/// Start of the operand whose head starts at `start`, extended to the left: the receivers of
/// member operators in front (`cfg.` of `cfg.enabled`), a PHP namespace path and the prefixes
/// that bind tighter than the negation.
fn extend_left(b: &[u8], mask: &[bool], mut start: usize, lang: Language) -> Option<usize> {
    loop {
        let op_end = skip_trivia_back(b, mask, start);
        let op = member_op_before(b, mask, op_end, lang);
        if op > 0 {
            let recv_end = skip_trivia_back(b, mask, op_end - op);
            start = if lang == Language::Rust && op == 2 && !has_qualifier(b, mask, recv_end, lang)
            {
                op_end - op
            } else {
                receiver_start(b, mask, recv_end, lang)?
            };
            continue;
        }
        // PHP namespace path (`App\Config::$debug`, `\in_array($x)`): no spaces inside.
        if lang == Language::Php
            && start > 0
            && b[start - 1] == b'\\'
            && is_code_at(mask, start - 1)
        {
            start -= 1;
            if let Some((ws, _)) = word_before(b, mask, start, lang) {
                start = ws;
            }
            continue;
        }
        match tighter_prefix(b, mask, start, lang) {
            Some(p) => start = p,
            None => return Some(start),
        }
    }
}

/// Byte range of the operand that the identifier at `s..e` belongs to: the whole postfix
/// expression with its selector/path chain (`cfg.enabled`, `a?.b`, `$this->on`, `Mode::On`,
/// `App\Config::$debug`, chains split across lines), calls and index expressions
/// (`items[i].ok()`), and a prefix that binds tighter than the negation (`new`, `await`, `*p`,
/// `<-ch`, a Java cast). `None` when it cannot be delimited lexically (`Cfg{}.ok`,
/// `#x in obj`, a regex literal) or is no boolean (a Java method reference `String::isEmpty`).
pub(super) fn boolean_operand_span(
    src: &str,
    mask: &[bool],
    s: usize,
    e: usize,
    lang: Language,
) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    // The whole name at the caret (`identifier_at` stops at `#`, `r#`, `$` in a JS name).
    let (mut start, mut end) = match word_before(b, mask, e, lang) {
        Some((ws, _)) => (ws.min(s), name_end(b, ws, lang).max(e)),
        None => (s, e),
    };
    // A private name is only an operand as a member (`this.#x`), not in `#x in obj`.
    let bare_private = matches!(lang, Language::JavaScript | Language::TypeScript)
        && b[start] == b'#'
        && member_op_before(b, mask, skip_trivia_back(b, mask, start), lang) == 0;
    if bare_private || after_regex(b, mask, start, lang) {
        return None;
    }
    loop {
        start = extend_left(b, mask, start, lang)?;
        end = operand_end(b, mask, end, lang)?;
        // Parentheses that wrap exactly this operand while being a receiver themselves
        // (`(*p).ok`, `(await f()).ok`) or the operand of a prefix (`*(p.ok)`): the boolean is
        // the expression around them.
        let open = skip_ws_back(b, start);
        let close = skip_ws_fwd(b, end);
        let wrapped = open > 0
            && b[open - 1] == b'('
            && is_code_at(mask, open - 1)
            && b.get(close) == Some(&b')')
            && is_code_at(mask, close)
            && callee_end(b, mask, open - 1, lang).is_none()
            && !is_statement_header(b, mask, open - 1, lang);
        if !wrapped
            || (operand_end(b, mask, close + 1, lang)? == close + 1
                && tighter_prefix(b, mask, open - 1, lang).is_none())
        {
            break;
        }
        // After a callee this scan does not understand it is an argument list.
        if !may_precede_group(b, mask, open - 1, lang) {
            return None;
        }
        (start, end) = (open - 1, close + 1);
    }
    // `!String::isEmpty` is no boolean either (`xs.anyMatch(String::isEmpty)` is).
    let method_reference = lang == Language::Java && has_top_level_path_op(b, mask, start, end);
    // A string prefix at the caret (`f` of `"a" f"b"`) on a concatenated literal.
    let concatenated =
        starts_string_at(b, mask, start, lang) && follows_string(b, mask, start, lang);
    (!method_reference && !concatenated).then_some((start, end))
}

/// Whether `b[start..end]` has a `::` outside brackets.
fn has_top_level_path_op(b: &[u8], mask: &[bool], start: usize, end: usize) -> bool {
    let mut i = start;
    while i + 1 < end {
        if is_code_at(mask, i) {
            match b[i] {
                b'(' | b'[' | b'{' => i = matching_bracket(b, mask, i).unwrap_or(end),
                b':' if b[i + 1] == b':' => return true,
                _ => {}
            }
        }
        i += 1;
    }
    false
}

/// Start of a negation directly in front of `pos` (`!`, Python `not`), spaces allowed.
fn negation_before(b: &[u8], mask: &[bool], pos: usize, lang: Language) -> Option<usize> {
    let p = skip_spaces_back(b, pos);
    if lang == Language::Python {
        // Also when `not` covers more than the operand (`not a.b in items` is
        // `not (a.b in items)`): dropping it inverts the condition the caret is in, as
        // dropping a `!` does elsewhere.
        let (ws, word) = word_before(b, mask, p, lang)?;
        return (word == "not" && !is_not_operator(b, mask, ws, lang)).then_some(ws);
    }
    // A prefix `!`, not a postfix one (TS `x!`, Rust macro `m!`).
    (p > 0
        && b[p - 1] == b'!'
        && is_code_at(mask, p - 1)
        && !(p >= 2 && ends_operand(b[p - 2], lang)))
    .then(|| p - 1)
}

/// Whether the Python `not` starting at `not_start` belongs to the `is not` operator, which is
/// not a negation of its right operand.
fn is_not_operator(b: &[u8], mask: &[bool], not_start: usize, lang: Language) -> bool {
    word_before(b, mask, skip_ws_back(b, not_start), lang).is_some_and(|(_, w)| w == "is")
}

/// The negation that already applies to the operand `start..end` (`!x.ok`, `not x.ok`), also
/// through parentheses that wrap exactly the operand (`!(x.ok)`): `(negation start, start and
/// end of what it negates)`.
pub(super) fn existing_negation(
    b: &[u8],
    mask: &[bool],
    start: usize,
    end: usize,
    lang: Language,
) -> Option<(usize, usize, usize)> {
    let (mut gs, mut ge) = (start, end);
    loop {
        if let Some(neg) = negation_before(b, mask, gs, lang) {
            return Some((neg, gs, ge));
        }
        let open = skip_ws_back(b, gs);
        let close = skip_ws_fwd(b, ge);
        let wrapped = open > 0
            && b[open - 1] == b'('
            && is_code_at(mask, open - 1)
            && b.get(close) == Some(&b')')
            && is_code_at(mask, close)
            // Not a call's argument list (`f(x.ok)`, `assert!(x.ok)`), and not a group that
            // is itself a receiver (`!(a.b).c` negates `(a.b).c`).
            && callee_end(b, mask, open - 1, lang).is_none()
            && operand_end(b, mask, close + 1, lang) == Some(close + 1);
        if !wrapped {
            return None;
        }
        (gs, ge) = (open - 1, close + 1);
    }
}

/// Whether the code from `pos` on sits inside an unclosed bracket, where Python continues an
/// expression across line breaks.
fn inside_brackets(b: &[u8], mask: &[bool], pos: usize) -> bool {
    let mut depth = 0usize;
    for i in (0..pos).rev() {
        if !is_code_at(mask, i) {
            continue;
        }
        match b[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return true,
            },
            _ => {}
        }
    }
    false
}

/// Whether what follows a Python operand ending at `end` binds looser than `not` (end of the
/// statement, `)`, `,`, `:`, `and`, `or`, `if`, ...), so `not <operand>` negates just it.
fn python_loose_after(b: &[u8], mask: &[bool], end: usize, lang: Language) -> bool {
    let mut q = end;
    let mut in_brackets = None;
    loop {
        q = skip_spaces_fwd(b, q);
        // A trailing comment ends the line.
        if q < b.len() && b[q] == b'#' && !is_code_at(mask, q) {
            while q < b.len() && b[q] != b'\n' {
                q += 1;
            }
        }
        match b.get(q) {
            None => return true,
            Some(b'\r' | b'\n') => {
                // Inside brackets the expression goes on in the next line.
                if !*in_brackets.get_or_insert_with(|| inside_brackets(b, mask, end)) {
                    return true;
                }
                q += 1;
            }
            // An explicit line continuation.
            Some(b'\\') if is_code_at(mask, q) => {
                q += 1;
                while q < b.len() && matches!(b[q], b'\r' | b'\n') {
                    q += 1;
                }
            }
            Some(b')' | b']' | b'}' | b',' | b':' | b';') => return true,
            Some(&c) if is_name_byte(c, lang) && is_code_at(mask, q) => {
                return matches!(word_at(b, q, lang), "and" | "or" | "if" | "else" | "for");
            }
            _ => return false,
        }
    }
}

/// Whether `not <operand>` can stand at `start..end` as is: its neighbours bind looser than
/// `not` (an `if`, `and`, `(`, `,`, an assignment, ...). Otherwise it needs parentheses.
pub(super) fn python_not_fits(
    b: &[u8],
    mask: &[bool],
    start: usize,
    end: usize,
    lang: Language,
) -> bool {
    let mut p = start;
    while p > 0 && (is_ws_byte(b[p - 1]) || !is_code_at(mask, p - 1)) {
        p -= 1;
    }
    let left = p == 0
        || match b[p - 1] {
            b'(' | b'[' | b'{' | b',' | b':' | b';' => true,
            // Assignment (`=`, `+=`, `:=`), not a comparison (`==`, `!=`, `<=`, `>=`).
            b'=' => p < 2 || !matches!(b[p - 2], b'=' | b'!' | b'<' | b'>'),
            _ => word_before(b, mask, p, lang).is_some_and(|(ws, w)| match w {
                "if" | "elif" | "while" | "and" | "or" | "return" | "assert" | "yield" | "else" => {
                    true
                }
                "not" => !is_not_operator(b, mask, ws, lang),
                _ => false,
            }),
        };
    left && python_loose_after(b, mask, end, lang)
}
