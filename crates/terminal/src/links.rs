//! Clickable terminal link extraction for URLs and Rust/Go/Python/Node/PHP
//! stack-trace file locations.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// A clickable hyperlink or source file location detected in terminal output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalLink {
    FileLocation {
        path: String,
        line: Option<u32>,
        column: Option<u32>,
    },
    Url(String),
}

/// Detected terminal link along with its 0-based character column span on the line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedLink {
    pub link: TerminalLink,
    pub start_col: usize,
    pub end_col: usize,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"https?://[^\s<>"'`\]]+"#).expect("valid URL regex"))
}

fn python_trace_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"File "([^"]+)", line (\d+)"#).expect("valid Python traceback regex")
    })
}

fn php_on_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"in ([^\s:]+\.php) on line (\d+)"#).expect("valid PHP error regex")
    })
}

fn php_paren_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"((?:[A-Za-z]:)?(?:\.{0,2}/)?[\w@./-]+\.php)\((\d+)\)"#)
            .expect("valid PHP stack frame regex")
    })
}

fn colon_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Matches Rust/Go/Node/TypeScript/GCC/Python/PHP file:line[:col] locations.
        Regex::new(r#"((?:[A-Za-z]:)?(?:\.{1,2}/|/)?[\w@./-]+\.[A-Za-z0-9]{1,8}):(\d+)(?::(\d+))?"#)
            .expect("valid file:line:col regex")
    })
}

/// Detects all clickable URLs and file:line[:col] links in a terminal line, in left-to-right order.
pub fn detect_links(line: &str) -> Vec<TerminalLink> {
    detect_links_with_spans(line)
        .into_iter()
        .map(|d| d.link)
        .collect()
}

/// Detects clickable links along with their character column spans (non-overlapping, sorted left-to-right).
pub fn detect_links_with_spans(line: &str) -> Vec<DetectedLink> {
    let mut occupied: Vec<(usize, usize)> = Vec::new();
    let mut raw_hits: Vec<(usize, usize, TerminalLink)> = Vec::new();

    // 1. URLs first so `http://host:8080/foo.js:12` doesn't produce false file matches inside URLs.
    for m in url_regex().find_iter(line) {
        let trimmed = trim_url_trailing_punct(m.as_str());
        if trimmed.is_empty() {
            continue;
        }
        let start = m.start();
        let end = start + trimmed.len();
        occupied.push((start, end));
        raw_hits.push((start, end, TerminalLink::Url(trimmed.to_string())));
    }

    // 2. Python tracebacks: `File "app.py", line 17`
    for caps in python_trace_regex().captures_iter(line) {
        let full = caps.get(0).unwrap();
        if overlaps(&occupied, full.start(), full.end()) {
            continue;
        }
        let path = caps[1].to_string();
        let line_no = caps[2].parse::<u32>().ok();
        occupied.push((full.start(), full.end()));
        raw_hits.push((
            full.start(),
            full.end(),
            TerminalLink::FileLocation {
                path,
                line: line_no,
                column: None,
            },
        ));
    }

    // 3. PHP fatal/warning format: `in /var/www/index.php on line 23`
    for caps in php_on_line_regex().captures_iter(line) {
        let full = caps.get(0).unwrap();
        if overlaps(&occupied, full.start(), full.end()) {
            continue;
        }
        let path = caps[1].to_string();
        let line_no = caps[2].parse::<u32>().ok();
        occupied.push((full.start(), full.end()));
        raw_hits.push((
            full.start(),
            full.end(),
            TerminalLink::FileLocation {
                path,
                line: line_no,
                column: None,
            },
        ));
    }

    // 4. PHP stack trace format: `/var/www/Controller.php(88):`
    for caps in php_paren_regex().captures_iter(line) {
        let full = caps.get(0).unwrap();
        if overlaps(&occupied, full.start(), full.end()) {
            continue;
        }
        let path = caps[1].to_string();
        let line_no = caps[2].parse::<u32>().ok();
        occupied.push((full.start(), full.end()));
        raw_hits.push((
            full.start(),
            full.end(),
            TerminalLink::FileLocation {
                path,
                line: line_no,
                column: None,
            },
        ));
    }

    // 5. Generic `path/to/file.ext:line[:col]` (Rust, Go, Node, TypeScript, C/C++, Java, etc.)
    for caps in colon_path_regex().captures_iter(line) {
        let full = caps.get(0).unwrap();
        if overlaps(&occupied, full.start(), full.end()) {
            continue;
        }
        let path = caps[1].to_string();
        let line_no = caps[2].parse::<u32>().ok();
        let col_no = caps.get(3).and_then(|c| c.as_str().parse::<u32>().ok());
        occupied.push((full.start(), full.end()));
        raw_hits.push((
            full.start(),
            full.end(),
            TerminalLink::FileLocation {
                path,
                line: line_no,
                column: col_no,
            },
        ));
    }

    raw_hits.sort_by_key(|(start, _, _)| *start);
    raw_hits
        .into_iter()
        .map(|(start_byte, end_byte, link)| DetectedLink {
            link,
            start_col: line[..start_byte].chars().count(),
            end_col: line[..end_byte].chars().count(),
        })
        .collect()
}

fn overlaps(occupied: &[(usize, usize)], start: usize, end: usize) -> bool {
    occupied.iter().any(|&(s, e)| start < e && s < end)
}

fn trim_url_trailing_punct(url: &str) -> &str {
    let mut end = url.len();
    let bytes = url.as_bytes();
    while end > 0 {
        let ch = bytes[end - 1];
        if matches!(ch, b'.' | b',' | b';' | b':' | b'!' | b'?') {
            end -= 1;
        } else if ch == b')' {
            // Only strip unmatched closing parenthesis (e.g. "(see https://example.com)").
            let prefix = &url[..end];
            let opens = prefix.bytes().filter(|&b| b == b'(').count();
            let closes = prefix.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                end -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    &url[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_rust_go_python_node_php_and_url_links() {
        assert_eq!(
            detect_links("  --> src/main.rs:42:10"),
            vec![TerminalLink::FileLocation {
                path: "src/main.rs".into(),
                line: Some(42),
                column: Some(10),
            }]
        );

        assert_eq!(
            detect_links("\tpkg/http/server.go:108 +0x44"),
            vec![TerminalLink::FileLocation {
                path: "pkg/http/server.go".into(),
                line: Some(108),
                column: None,
            }]
        );

        assert_eq!(
            detect_links(r#"  File "app.py", line 17, in run_job"#),
            vec![TerminalLink::FileLocation {
                path: "app.py".into(),
                line: Some(17),
                column: None,
            }]
        );

        assert_eq!(
            detect_links("    at handleReq (/srv/api/index.js:91:14)"),
            vec![TerminalLink::FileLocation {
                path: "/srv/api/index.js".into(),
                line: Some(91),
                column: Some(14),
            }]
        );

        assert_eq!(
            detect_links("#0 /var/www/app/Controller.php(88): App\\Svc->run()"),
            vec![TerminalLink::FileLocation {
                path: "/var/www/app/Controller.php".into(),
                line: Some(88),
                column: None,
            }]
        );

        assert_eq!(
            detect_links(
                "Docs at (https://glcode.dev/docs/dap), see http://127.0.0.1:8080/health."
            ),
            vec![
                TerminalLink::Url("https://glcode.dev/docs/dap".into()),
                TerminalLink::Url("http://127.0.0.1:8080/health".into()),
            ]
        );
    }
}
