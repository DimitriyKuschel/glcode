//! JavaScript / TypeScript regex literals, for the byte-level scanners of the other crates.

/// Finds the end of the regex literal opened by the `/` at `open`: the position of its closing
/// `/` and the end of its flags. Returns `None` if that `/` is a division, a comment, or part of
/// a JSX tag or text.
///
/// `code_end` is the end of the code before it, without comments. After `}`, `)` and arithmetic
/// operators a regex is taken for a division: telling them apart needs a parser.
pub fn js_regex_end(src: &[u8], code_end: usize, open: usize) -> Option<(usize, usize)> {
    if matches!(src.get(open + 1)?, b'/' | b'*') || !starts_expression(&src[..code_end]) {
        return None;
    }
    let mut in_class = false;
    let mut close = open + 1;
    loop {
        match src.get(close)? {
            b'\n' => return None,
            // A line break cannot be escaped.
            b'\\' if src.get(close + 1) != Some(&b'\n') => close += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => break,
            _ => {}
        }
        close += 1;
    }
    let after = &src[close + 1..];
    // `<td>Rate: /s</td>` and `<td>Rate: /s <br/></td>`: JSX text up to the next tag's `/`.
    let name = after
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
        .count();
    if after.get(name) == Some(&b'>') && (name == 0 || src[close - 1] == b'<') {
        return None;
    }
    let flags = after.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    Some((close, close + 1 + flags))
}

/// Whether an expression, and not an operator, follows the code `before`.
fn starts_expression(before: &[u8]) -> bool {
    let mut before = before.trim_ascii_end();
    // `!/re/` negates a regex; in `x! / 2` the `!` is a TypeScript non-null assertion.
    while let Some(rest) = before.strip_suffix(b"!") {
        before = rest.trim_ascii_end();
    }
    let is_word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.');
    match before {
        [] | [.., b'=', b'>'] => true,
        [.., b] if is_word(b) => matches!(
            before.rsplit(|b| !is_word(b)).next(),
            Some(b"return" | b"case" | b"throw" | b"default" | b"else" | b"typeof")
        ),
        [.., b] => matches!(
            b,
            b'=' | b'(' | b',' | b'[' | b'&' | b'|' | b'?' | b':' | b';' | b'{' | b'~'
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_regex_literals_from_divisions_and_jsx() {
        // The first `/` of `src` opens `regex`.
        for (src, regex) in [
            ("/a/", "/a/"),
            ("x = /a\\/b/gi;", "/a\\/b/gi"),
            ("f(/[/\"']/g, '/')", "/[/\"']/g"),
            ("f(/</g, '&lt;')", "/</g"),
            ("if (!/(/.test(s)) {", "/(/"),
            ("return!!/a/.test(s)", "/a/"),
            ("s => /a/.test(s)", "/a/"),
            ("export default /a/;", "/a/"),
        ] {
            let open = src.find('/').unwrap();
            let end = js_regex_end(src.as_bytes(), open, open).map(|(_, end)| end);
            assert_eq!(end.map(|end| &src[open..end]), Some(regex), "{src}");
        }
        for src in [
            "a / b / c",
            "(a) / b / c",
            "a[0] / b / c",
            "a! / b / c",
            "π! / b / c",
            "x.return / b / c",
            "<b>x</b> <i>y</i>",
            "<A b={c} /> <A b={c} />",
            ">(/s) {a}</h1>",
            ">: /s <A b={c}/>",
            "x = // a/",
            "x = /a\n/",
            "x = /a\\\n/",
            "x = /a",
            "x = /a\\",
            "x = /",
        ] {
            let open = src.find('/').unwrap();
            assert_eq!(js_regex_end(src.as_bytes(), open, open), None, "{src}");
        }
    }
}
