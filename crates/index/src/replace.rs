//! Advanced Find in Files (regex + glob masks), Replace in Files with preview,
//! and TODO/FIXME/HACK panel scanner.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use globset::{Glob, GlobMatcher};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::trigram::{FileId, FindOptions, FindReport, TextMatch};
use crate::WorkspaceIndex;

/// Extended Find/Replace in Files query supporting regex, glob masks, and caps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindInFilesQuery {
    pub pattern: String,
    pub is_regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub include_glob: Option<String>,
    pub exclude_glob: Option<String>,
    pub max_matches: usize,
}

impl Default for FindInFilesQuery {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            is_regex: false,
            case_sensitive: false,
            whole_word: false,
            include_glob: None,
            exclude_glob: None,
            max_matches: 1000,
        }
    }
}

/// Preview of a single line replacement before writing to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceLinePreview {
    pub rel_path: String,
    pub line: u32,
    pub before: String,
    pub after: String,
}

/// Aggregated Replace in Files preview across the workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReplacePreview {
    pub files_affected: usize,
    pub total_replacements: usize,
    pub items: Vec<ReplaceLinePreview>,
    /// Full proposed file text per relative path for atomic apply.
    pub proposed_files: BTreeMap<String, String>,
    /// Fingerprint of each file's bytes when the preview was computed; apply refuses to
    /// overwrite a file that changed on disk in the meantime.
    #[serde(default)]
    pub original_fingerprints: BTreeMap<String, u64>,
    /// Files that matched but were left alone, with the reason (e.g. not valid UTF-8).
    #[serde(default)]
    pub skipped: Vec<(String, String)>,
}

/// A TODO / FIXME / HACK / NOTE comment discovered across the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub tag: String,
    pub text: String,
    pub rel_path: String,
    pub line: u32,
}

fn compile_glob(pat: &Option<String>) -> Result<Option<GlobMatcher>, String> {
    match pat {
        Some(p) if !p.trim().is_empty() => Glob::new(p.trim())
            .map(|g| Some(g.compile_matcher()))
            .map_err(|e| format!("invalid glob `{p}`: {e}")),
        _ => Ok(None),
    }
}

fn build_regex(q: &FindInFilesQuery) -> Result<Regex, String> {
    let raw = if q.is_regex {
        q.pattern.clone()
    } else {
        regex::escape(&q.pattern)
    };
    let expr = if q.whole_word {
        format!(r"\b(?:{raw})\b")
    } else {
        raw
    };
    RegexBuilder::new(&expr)
        .case_insensitive(!q.case_sensitive)
        .build()
        .map_err(|e| format!("invalid search pattern: {e}"))
}

/// Performs Find in Files supporting regex, include/exclude glob masks, and trigram pruning.
pub fn find_advanced(
    index: &WorkspaceIndex,
    query: &FindInFilesQuery,
) -> Result<FindReport, String> {
    if query.pattern.is_empty() {
        return Ok(FindReport {
            matches: Vec::new(),
            total_files: index.files().len(),
            candidate_files: 0,
            used_trigrams: false,
            truncated: false,
        });
    }

    // Fast path: plain substring without glob masks uses pure trigram Find in Files.
    if !query.is_regex && query.include_glob.is_none() && query.exclude_glob.is_none() {
        return Ok(index.find_in_files(
            &query.pattern,
            &FindOptions {
                case_sensitive: query.case_sensitive,
                whole_word: query.whole_word,
                path_filter: None,
                max_matches: query.max_matches,
            },
        ));
    }

    let inc = compile_glob(&query.include_glob)?;
    let exc = compile_glob(&query.exclude_glob)?;
    let re = build_regex(query)?;

    // Use trigram pre-filtering when query is literal or has a literal >= 3 char prefix.
    let literal_seed = if !query.is_regex {
        Some(query.pattern.as_str())
    } else {
        extract_literal_seed(&query.pattern)
    };
    let (candidate_ids, used_trigrams): (Vec<FileId>, bool) =
        match literal_seed.and_then(|s| index.trigrams.candidate_files(s)) {
            Some(cands) => (cands, true),
            None => (index.files().iter().map(|f| f.id).collect(), false),
        };

    let mut matches = Vec::new();
    let mut candidate_files = 0usize;
    let mut truncated = false;

    for fid in candidate_ids {
        let Some(rel_path) = index.file_path(fid) else {
            continue;
        };
        if let Some(ref g) = inc {
            if !g.is_match(rel_path) {
                continue;
            }
        }
        if let Some(ref g) = exc {
            if g.is_match(rel_path) {
                continue;
            }
        }
        candidate_files += 1;
        let Some(content) = index.read_file_text(fid) else {
            continue;
        };
        for (idx, line) in content.lines().enumerate() {
            for m in re.find_iter(line) {
                if matches.len() >= query.max_matches {
                    truncated = true;
                    break;
                }
                let col = line[..m.start()].chars().count() as u32 + 1;
                matches.push(TextMatch {
                    file_id: fid,
                    rel_path: rel_path.to_string(),
                    line: idx as u32 + 1,
                    column: col,
                    length: m.as_str().chars().count(),
                    line_text: line.to_string(),
                });
            }
            if truncated {
                break;
            }
        }
        if truncated {
            break;
        }
    }

    Ok(FindReport {
        matches,
        total_files: index.files().len(),
        candidate_files,
        used_trigrams,
        truncated,
    })
}

/// Computes a non-destructive Replace in Files preview with per-line diffs.
///
/// Matching files are re-read from disk as raw bytes (not from the index cache), so the
/// proposed text is based on the current content. Files that are not valid UTF-8 are skipped
/// instead of being rewritten with replacement characters, and every line keeps its own line
/// terminator (`\r\n` stays `\r\n`).
pub fn preview_replace(
    index: &WorkspaceIndex,
    query: &FindInFilesQuery,
    replacement: &str,
) -> Result<ReplacePreview, String> {
    if query.pattern.is_empty() {
        return Ok(ReplacePreview::default());
    }
    let inc = compile_glob(&query.include_glob)?;
    let exc = compile_glob(&query.exclude_glob)?;
    let re = build_regex(query)?;

    let mut preview = ReplacePreview::default();

    for entry in index.files() {
        if let Some(ref g) = inc {
            if !g.is_match(&entry.rel_path) {
                continue;
            }
        }
        if let Some(ref g) = exc {
            if g.is_match(&entry.rel_path) {
                continue;
            }
        }
        // Cheap pre-filter on the (possibly cached) text before touching the disk.
        let Some(cached) = index.read_file_text(entry.id) else {
            continue;
        };
        if !re.is_match(&cached) {
            continue;
        }
        let abs = index.root().join(&entry.rel_path);
        let bytes = match fs::read(&abs) {
            Ok(b) => b,
            Err(e) => {
                preview
                    .skipped
                    .push((entry.rel_path.clone(), e.to_string()));
                continue;
            }
        };
        let Ok(content) = std::str::from_utf8(&bytes) else {
            preview
                .skipped
                .push((entry.rel_path.clone(), "not valid UTF-8".to_string()));
            continue;
        };

        let mut items = Vec::new();
        if let Some((new_text, count)) = replace_lines(
            &re,
            query.is_regex,
            replacement,
            content,
            |line, before, after| {
                items.push(ReplaceLinePreview {
                    rel_path: entry.rel_path.clone(),
                    line,
                    before: before.to_string(),
                    after: after.to_string(),
                })
            },
        ) {
            preview.total_replacements += count;
            preview.items.extend(items);
            preview.files_affected += 1;
            preview
                .original_fingerprints
                .insert(entry.rel_path.clone(), fingerprint(&bytes));
            preview
                .proposed_files
                .insert(entry.rel_path.clone(), new_text);
        }
    }

    Ok(preview)
}

/// Applies `query` → `replacement` to an in-memory text (e.g. an open editor buffer) with the
/// same line-by-line semantics as [`preview_replace`]. Returns `None` when nothing changes.
pub fn replace_in_text(
    query: &FindInFilesQuery,
    replacement: &str,
    content: &str,
) -> Result<Option<(String, usize)>, String> {
    if query.pattern.is_empty() {
        return Ok(None);
    }
    let re = build_regex(query)?;
    Ok(replace_lines(
        &re,
        query.is_regex,
        replacement,
        content,
        |_, _, _| {},
    ))
}

/// Line-wise replacement that preserves each line's terminator. Calls `on_change(line_no,
/// before, after)` for every changed line and returns the new text plus the match count.
fn replace_lines(
    re: &Regex,
    is_regex: bool,
    replacement: &str,
    content: &str,
    mut on_change: impl FnMut(u32, &str, &str),
) -> Option<(String, usize)> {
    let mut changed = false;
    let mut total = 0usize;
    let mut out = String::with_capacity(content.len());
    for (idx, raw) in content.split_inclusive('\n').enumerate() {
        let (line, term) = if let Some(l) = raw.strip_suffix("\r\n") {
            (l, "\r\n")
        } else if let Some(l) = raw.strip_suffix('\n') {
            (l, "\n")
        } else {
            (raw, "")
        };
        let count = re.find_iter(line).count();
        if count > 0 {
            let after = if is_regex {
                re.replace_all(line, replacement).into_owned()
            } else {
                re.replace_all(line, regex::NoExpand(replacement))
                    .into_owned()
            };
            if after != line {
                changed = true;
                total += count;
                on_change(idx as u32 + 1, line, &after);
            }
            out.push_str(&after);
        } else {
            out.push_str(line);
        }
        out.push_str(term);
    }
    changed.then_some((out, total))
}

fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.len().hash(&mut h);
    bytes.hash(&mut h);
    h.finish()
}

/// Writes a generated [`ReplacePreview`] to files under `workspace_root`.
///
/// Every target is first checked against the fingerprint taken at preview time; if any file
/// changed on disk since then nothing is written and an error names the file. Each file is
/// then replaced atomically (temp file + fsync + rename), keeping its permissions.
pub fn apply_replace_preview(workspace_root: &Path, preview: &ReplacePreview) -> io::Result<usize> {
    for rel_path in preview.proposed_files.keys() {
        let Some(expected) = preview.original_fingerprints.get(rel_path) else {
            continue;
        };
        let current = fs::read(workspace_root.join(rel_path))?;
        if fingerprint(&current) != *expected {
            return Err(io::Error::other(format!(
                "{rel_path} changed on disk after the preview was computed; run Replace again"
            )));
        }
    }
    let mut written = 0usize;
    for (rel_path, new_text) in &preview.proposed_files {
        let abs = workspace_root.join(rel_path);
        glcode_common::atomic_write(&abs, new_text.as_bytes()).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("{rel_path}: {e} ({written} file(s) already written)"),
            )
        })?;
        written += 1;
    }
    Ok(written)
}

/// Scans indexed text files for `TODO`, `FIXME`, `HACK`, and `XXX` markers.
pub fn scan_todos(index: &WorkspaceIndex) -> Vec<TodoItem> {
    // Use the trigram index to prune ~97%+ of files that cannot contain any TODO tag!
    let mut candidate_ids: HashSet<FileId> = HashSet::new();
    for tag in ["todo", "fixme", "hack", "xxx"] {
        if let Some(ids) = index.trigrams.candidate_files(tag) {
            candidate_ids.extend(ids);
        }
    }

    let mut items = Vec::new();
    for entry in index.files() {
        if !candidate_ids.contains(&entry.id) {
            continue;
        }
        let owned;
        let content: &str = match index.file_content_ref(entry.id) {
            Some(s) => s,
            None => match index.read_file_text(entry.id) {
                Some(s) => {
                    owned = s;
                    &owned
                }
                None => continue,
            },
        };
        for (idx, line) in content.lines().enumerate() {
            for tag in ["TODO", "FIXME", "HACK", "XXX"] {
                if let Some(pos) = line.find(tag) {
                    let after = &line[pos + tag.len()..];
                    let valid_delim = after.is_empty()
                        || after.starts_with(':')
                        || after.starts_with('(')
                        || after.starts_with(' ');
                    if valid_delim {
                        items.push(TodoItem {
                            tag: tag.to_string(),
                            text: line[pos..].trim().to_string(),
                            rel_path: entry.rel_path.clone(),
                            line: idx as u32 + 1,
                        });
                        break;
                    }
                }
            }
        }
    }
    items
}

/// A literal substring that every match of `regex_pat` must contain, used to prefilter files
/// with the trigram index. Returns `None` whenever that cannot be guaranteed, so the search
/// falls back to scanning all files instead of silently missing matches:
/// - alternation (`TODO|FIXME`) or groups (`(a|b)c`) anywhere: no seed;
/// - a character before `?`, `*` or `{` is optional (`colou?r` needs only `colo`);
/// - character classes (`[abc]`), escapes (`\d`, `\p{Greek}`, `\.`) and counted repeats
///   (`x{10,20}`) end a literal run instead of being read as text.
fn extract_literal_seed(regex_pat: &str) -> Option<&str> {
    if regex_pat.contains('|') || regex_pat.contains('(') {
        return None;
    }
    let bytes = regex_pat.as_bytes();
    // Best run as a byte range into `regex_pat`.
    let mut best: (usize, usize) = (0, 0);
    let mut run_start: Option<usize> = None;
    let mut i = 0usize;
    let close_run = |start: Option<usize>, end: usize, best: &mut (usize, usize)| {
        if let Some(s) = start {
            if end > s && end - s > best.1 - best.0 {
                *best = (s, end);
            }
        }
    };
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'?' | b'*' | b'{' => {
                // The previous character is optional/repeatable-zero: drop it from the run.
                let end = if run_start.is_some_and(|s| i > s) {
                    let mut j = i - 1;
                    while j > 0 && !regex_pat.is_char_boundary(j) {
                        j -= 1;
                    }
                    j
                } else {
                    i
                };
                close_run(run_start.take(), end, &mut best);
                if b == b'{' {
                    while i < bytes.len() && bytes[i] != b'}' {
                        i += 1;
                    }
                }
                i += 1;
            }
            b'[' => {
                close_run(run_start.take(), i, &mut best);
                i += 1;
                if i < bytes.len() && bytes[i] == b']' {
                    i += 1;
                }
                while i < bytes.len() && bytes[i] != b']' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'\\' => {
                close_run(run_start.take(), i, &mut best);
                i += 1;
                if i < bytes.len() && matches!(bytes[i], b'p' | b'P') {
                    while i < bytes.len() && bytes[i] != b'}' {
                        i += 1;
                    }
                }
                i += regex_pat[i.min(bytes.len())..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            }
            b'.' | b'+' | b'^' | b'$' | b')' | b']' | b'}' => {
                close_run(run_start.take(), i, &mut best);
                i += 1;
            }
            _ => {
                if run_start.is_none() {
                    run_start = Some(i);
                }
                i += 1;
            }
        }
    }
    close_run(run_start, bytes.len(), &mut best);
    (best.1 - best.0 >= 3).then(|| &regex_pat[best.0..best.1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_in_text_keeps_line_terminators() {
        let q = FindInFilesQuery {
            pattern: "foo".into(),
            ..Default::default()
        };
        let (out, n) = replace_in_text(&q, "bar", "foo\r\nx foo foo\r\nlast foo")
            .unwrap()
            .unwrap();
        assert_eq!(out, "bar\r\nx bar bar\r\nlast bar");
        assert_eq!(n, 4);
        assert!(replace_in_text(&q, "bar", "nothing here\n")
            .unwrap()
            .is_none());
    }
}

#[cfg(test)]
mod seed_tests {
    use super::extract_literal_seed;

    #[test]
    fn seeds_are_always_required_substrings() {
        assert_eq!(extract_literal_seed("TODO|FIXME"), None);
        assert_eq!(extract_literal_seed("(foo|bar)baz"), None);
        assert_eq!(extract_literal_seed("colou?r"), Some("colo"));
        assert_eq!(extract_literal_seed("[abc]def"), Some("def"));
        assert_eq!(extract_literal_seed("x{10,20}yyy"), Some("yyy"));
        assert_eq!(extract_literal_seed("\\p{Greek}+"), None);
        assert_eq!(extract_literal_seed("old_\\w+"), Some("old_"));
        assert_eq!(extract_literal_seed("fooo*"), Some("foo"));
        assert_eq!(extract_literal_seed("func\\s+Handle"), Some("Handle"));
    }
}
