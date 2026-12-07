//! `.env` file parsing shared by run configurations and database auto-discovery.
//!
//! Supported syntax (the common subset of docker compose, python-dotenv and Node dotenv):
//! - `KEY=value`, `export KEY=value`, blank lines and `# comment` lines;
//! - unquoted values: surrounding whitespace trimmed, ` #` starts an inline comment;
//! - `'single quoted'`: literal, may contain `#`;
//! - `"double quoted"`: `\n`, `\r`, `\t`, `\"`, `\\` escapes, may span several lines,
//!   text after the closing quote (an inline comment) is ignored.

use std::collections::BTreeMap;

/// Parses `.env` content into an ordered map. Later duplicates override earlier ones.
pub fn parse_dotenv(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut lines = content.lines();
    while let Some(raw_line) = lines.next() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let line = trimmed
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let Some((key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            continue;
        }
        let raw_val = raw_val.trim_start();
        let value = if let Some(rest) = raw_val.strip_prefix('"') {
            parse_double_quoted(rest, &mut lines)
        } else if let Some(rest) = raw_val.strip_prefix('\'') {
            match rest.find('\'') {
                Some(end) => rest[..end].to_string(),
                None => rest.to_string(),
            }
        } else {
            strip_inline_comment(raw_val).trim_end().to_string()
        };
        map.insert(key.to_string(), value);
    }
    map
}

fn parse_double_quoted<'a>(first: &str, more: &mut impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    let mut current = first.to_string();
    loop {
        let mut chars = current.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return out,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('$') => out.push('$'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                _ => out.push(c),
            }
        }
        // No closing quote on this line: the value continues on the next one.
        match more.next() {
            Some(next) => {
                out.push('\n');
                current = next.to_string();
            }
            None => return out,
        }
    }
}

fn strip_inline_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &raw[..i];
        }
    }
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quotes_comments_and_escapes() {
        let env = parse_dotenv(
            "# header\n\
             export A=1\n\
             B = two words # note\n\
             C=\"quoted # not a comment\" # note\n\
             D='single $x # kept'\n\
             E=\"line1\\nline2\\t\\\"q\\\"\"\n\
             F=pa#ss\n\
             G=\"multi\n\
             line\"\n\
             H=\n\
             bad line\n",
        );
        assert_eq!(env["A"], "1");
        assert_eq!(env["B"], "two words");
        assert_eq!(env["C"], "quoted # not a comment");
        assert_eq!(env["D"], "single $x # kept");
        assert_eq!(env["E"], "line1\nline2\t\"q\"");
        assert_eq!(env["F"], "pa#ss");
        assert_eq!(env["G"], "multi\nline");
        assert_eq!(env["H"], "");
        assert_eq!(env.len(), 8);
    }
}
