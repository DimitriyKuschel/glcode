//! Inline Git blame annotations parsed from `git blame --porcelain`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::repo::GitRepo;
use crate::VcsError;

/// Per-line blame annotation for editor inline display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlameLine {
    /// 1-based line number in the current file.
    pub line: u32,
    pub commit_hash: String,
    pub commit_short: String,
    pub author: String,
    pub author_mail: Option<String>,
    pub timestamp: i64,
    pub summary: String,
}

#[derive(Debug, Clone, Default)]
struct CommitMeta {
    author: String,
    author_mail: Option<String>,
    timestamp: i64,
    summary: String,
}

/// Parses `git blame --porcelain` output, caching repeated commit headers per commit SHA.
pub fn parse_blame_porcelain(output: &str) -> Vec<BlameLine> {
    let mut result = Vec::new();
    let mut cache: HashMap<String, CommitMeta> = HashMap::new();
    let mut lines_iter = output.lines().peekable();

    while let Some(header) = lines_iter.next() {
        let mut parts = header.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if hash.len() < 7 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let _orig_line = parts.next();
        let Some(final_line_str) = parts.next() else {
            continue;
        };
        let Ok(final_line) = final_line_str.parse::<u32>() else {
            continue;
        };

        let meta = cache.entry(hash.to_string()).or_default();

        // Read metadata lines until the content line starting with '\t'.
        for detail in lines_iter.by_ref() {
            if detail.starts_with('\t') {
                break;
            }
            if let Some(val) = detail.strip_prefix("author ") {
                meta.author = val.to_string();
            } else if let Some(val) = detail.strip_prefix("author-mail ") {
                meta.author_mail = Some(val.trim_matches(['<', '>']).to_string());
            } else if let Some(val) = detail.strip_prefix("author-time ") {
                if let Ok(ts) = val.trim().parse::<i64>() {
                    meta.timestamp = ts;
                }
            } else if let Some(val) = detail.strip_prefix("summary ") {
                meta.summary = val.to_string();
            }
        }

        let commit_short = hash.chars().take(7).collect::<String>();
        result.push(BlameLine {
            line: final_line,
            commit_hash: hash.to_string(),
            commit_short,
            author: meta.author.clone(),
            author_mail: meta.author_mail.clone(),
            timestamp: meta.timestamp,
            summary: meta.summary.clone(),
        });
    }

    result.sort_by_key(|b| b.line);
    result
}

impl GitRepo {
    /// Computes inline blame annotations for `rel_path` via `git blame --porcelain`.
    pub fn inline_blame(&self, rel_path: &str) -> Result<Vec<BlameLine>, VcsError> {
        let out = self.run_git(&["blame", "--porcelain", "--", rel_path])?;
        Ok(parse_blame_porcelain(&out))
    }
}
