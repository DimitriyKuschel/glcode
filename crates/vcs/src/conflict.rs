//! 3-Way Merge Conflict Resolver with non-overlapping auto-merge and conflict marker
//! parser supporting both standard 2-way and diff3 (`|||||||`) markers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::diff::{myers_diff, split_lines_logical, DiffOp};
use crate::VcsError;

/// A single conflict block extracted from conflict markers or 3-way auto-merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictRegion {
    pub id: usize,
    /// 1-based start line in the conflicted file (`<<<<<<<`).
    pub start_line: u32,
    /// 1-based end line in the conflicted file (`>>>>>>>`).
    pub end_line: u32,
    pub ours_label: String,
    pub base_label: Option<String>,
    pub theirs_label: String,
    pub ours: String,
    pub base: Option<String>,
    pub theirs: String,
}

/// Resolution decision chosen by the user (or automated rule) for a `ConflictRegion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionChoice {
    Ours,
    Theirs,
    Both,
    BothReverse,
    Custom(String),
}

/// Segment of a file containing conflict markers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictSegment {
    Clean(String),
    Conflict(ConflictRegion),
}

/// Structured representation of a conflicted document ready for 3-pane resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedConflictFile {
    pub segments: Vec<ConflictSegment>,
    pub trailing_newline: bool,
    /// The file's line terminator (`"\r\n"` for CRLF files); the resolved text uses it again.
    #[serde(default = "default_line_ending")]
    pub line_ending: String,
}

fn default_line_ending() -> String {
    "\n".to_string()
}

/// `true` for a Git conflict marker line made of exactly seven `ch` characters, optionally
/// followed by a space and a label. A Markdown/RST underline (`==========`) is not a marker.
fn is_marker(line: &str, ch: u8) -> bool {
    let b = line.as_bytes();
    b.len() >= 7 && b[..7].iter().all(|&c| c == ch) && (b.len() == 7 || b[7] == b' ')
}

impl ParsedConflictFile {
    /// Returns all conflict regions present in the document.
    pub fn conflicts(&self) -> Vec<&ConflictRegion> {
        self.segments
            .iter()
            .filter_map(|seg| match seg {
                ConflictSegment::Conflict(r) => Some(r),
                ConflictSegment::Clean(_) => None,
            })
            .collect()
    }

    /// Resolves every conflict region using `choices`, failing if any conflict id is missing.
    pub fn resolve(&self, choices: &BTreeMap<usize, ResolutionChoice>) -> Result<String, VcsError> {
        let mut out_lines: Vec<String> = Vec::new();
        for seg in &self.segments {
            match seg {
                // A clean segment is never empty; `""` is one blank line and must be kept.
                ConflictSegment::Clean(text) => {
                    out_lines.extend(text.split('\n').map(String::from));
                }
                ConflictSegment::Conflict(region) => {
                    let choice = choices.get(&region.id).ok_or_else(|| {
                        VcsError::ConflictResolution(format!(
                            "missing resolution choice for conflict id {}",
                            region.id
                        ))
                    })?;
                    let chosen = apply_choice(region, choice);
                    if !chosen.is_empty() {
                        out_lines.extend(chosen.split('\n').map(String::from));
                    }
                }
            }
        }
        let mut joined = out_lines.join("\n");
        if self.trailing_newline && !joined.is_empty() {
            joined.push('\n');
        }
        if self.line_ending == "\r\n" {
            // Also normalizes text typed into the resolver (which uses `\n`).
            joined = joined.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        Ok(joined)
    }
}

fn apply_choice(region: &ConflictRegion, choice: &ResolutionChoice) -> String {
    match choice {
        ResolutionChoice::Ours => region.ours.clone(),
        ResolutionChoice::Theirs => region.theirs.clone(),
        ResolutionChoice::Both => join_non_empty(&region.ours, &region.theirs),
        ResolutionChoice::BothReverse => join_non_empty(&region.theirs, &region.ours),
        ResolutionChoice::Custom(text) => text.clone(),
    }
}

fn join_non_empty(first: &str, second: &str) -> String {
    match (first.is_empty(), second.is_empty()) {
        (true, true) => String::new(),
        (false, true) => first.to_string(),
        (true, false) => second.to_string(),
        (false, false) => format!("{first}\n{second}"),
    }
}

/// Parses Git conflict markers (`<<<<<<<`, optional diff3 `|||||||`, `=======`, `>>>>>>>`).
pub fn parse_conflict_markers(content: &str) -> ParsedConflictFile {
    let trailing_newline = content.ends_with('\n');
    let line_ending = if content.matches("\r\n").count() * 2 > content.matches('\n').count() {
        "\r\n"
    } else {
        "\n"
    }
    .to_string();
    let raw_lines: Vec<&str> = content.lines().collect();

    let mut segments: Vec<ConflictSegment> = Vec::new();
    let mut clean_buf: Vec<&str> = Vec::new();
    let mut next_id = 0usize;
    let mut i = 0usize;

    let flush_clean = |segs: &mut Vec<ConflictSegment>, buf: &mut Vec<&str>| {
        if !buf.is_empty() {
            segs.push(ConflictSegment::Clean(buf.join("\n")));
            buf.clear();
        }
    };

    while i < raw_lines.len() {
        let line = raw_lines[i];
        if is_marker(line, b'<') {
            let ours_label = &line[7..];
            let start_idx = i;
            let mut ours_lines: Vec<&str> = Vec::new();
            let mut base_lines: Option<Vec<&str>> = None;
            let mut base_label: Option<String> = None;
            let mut theirs_lines: Vec<&str> = Vec::new();
            let mut state = 0u8; // 0 = ours, 1 = base, 2 = theirs
            let mut closed: Option<(usize, String)> = None;

            i += 1;
            while i < raw_lines.len() {
                let l = raw_lines[i];
                if state == 0 && is_marker(l, b'|') {
                    base_label = Some(l.trim_start_matches('|').trim().to_string());
                    base_lines = Some(Vec::new());
                    state = 1;
                } else if (state == 0 || state == 1) && l == "=======" {
                    state = 2;
                } else if state == 2 && is_marker(l, b'>') {
                    closed = Some((i, l.trim_start_matches('>').trim().to_string()));
                    i += 1;
                    break;
                } else {
                    match state {
                        0 => ours_lines.push(l),
                        1 => {
                            if let Some(ref mut bl) = base_lines {
                                bl.push(l);
                            }
                        }
                        _ => theirs_lines.push(l),
                    }
                }
                i += 1;
            }

            if let Some((end_idx, theirs_label)) = closed {
                flush_clean(&mut segments, &mut clean_buf);
                segments.push(ConflictSegment::Conflict(ConflictRegion {
                    id: next_id,
                    start_line: (start_idx + 1) as u32,
                    end_line: (end_idx + 1) as u32,
                    ours_label: ours_label.trim().to_string(),
                    base_label,
                    theirs_label,
                    ours: ours_lines.join("\n"),
                    base: base_lines.map(|b| b.join("\n")),
                    theirs: theirs_lines.join("\n"),
                }));
                next_id += 1;
            } else {
                // Unterminated marker: preserve literally as clean text.
                for &raw in &raw_lines[start_idx..i] {
                    clean_buf.push(raw);
                }
            }
        } else {
            clean_buf.push(line);
            i += 1;
        }
    }

    flush_clean(&mut segments, &mut clean_buf);
    ParsedConflictFile {
        segments,
        trailing_newline,
        line_ending,
    }
}

/// Output of `three_way_auto_merge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoMergeResult {
    pub merged_text: String,
    pub has_conflicts: bool,
    pub conflicts: Vec<ConflictRegion>,
    pub auto_merged_hunks: usize,
}

#[derive(Debug, Clone)]
struct EditSpan {
    base_start: usize,
    base_end: usize,
    replacement: Vec<String>,
}

fn extract_edit_spans(base: &[&str], side: &[&str]) -> Vec<EditSpan> {
    let ops = myers_diff(base, side);
    let mut spans = Vec::new();
    let mut i = 0usize;
    let mut base_pos = 0usize;

    while i < ops.len() {
        match ops[i] {
            DiffOp::Equal(_, _) => {
                base_pos += 1;
                i += 1;
            }
            DiffOp::Delete(_) | DiffOp::Insert(_) => {
                let start = base_pos;
                let mut replacement = Vec::new();
                while i < ops.len() {
                    match ops[i] {
                        DiffOp::Delete(_) => {
                            base_pos += 1;
                            i += 1;
                        }
                        DiffOp::Insert(side_idx) => {
                            replacement.push(side[side_idx].to_string());
                            i += 1;
                        }
                        DiffOp::Equal(_, _) => break,
                    }
                }
                spans.push(EditSpan {
                    base_start: start,
                    base_end: base_pos,
                    replacement,
                });
            }
        }
    }
    spans
}

fn apply_spans_to_slice(
    base: &[&str],
    range_start: usize,
    range_end: usize,
    spans: &[&EditSpan],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = range_start;
    for sp in spans {
        while pos < sp.base_start {
            out.push(base[pos].to_string());
            pos += 1;
        }
        out.extend(sp.replacement.iter().cloned());
        pos = sp.base_end;
    }
    while pos < range_end {
        out.push(base[pos].to_string());
        pos += 1;
    }
    out
}

/// Performs a 3-way merge of `ours` and `theirs` against common ancestor `base`.
///
/// Non-overlapping hunks from either side (and identical convergent edits) are merged
/// automatically. Only genuinely overlapping conflicting edits emit structured
/// `ConflictRegion`s and diff3 conflict markers.
pub fn three_way_auto_merge(base: &str, ours: &str, theirs: &str) -> AutoMergeResult {
    three_way_auto_merge_with_labels(base, ours, theirs, "HEAD", "incoming")
}

/// Variant of `three_way_auto_merge` allowing custom labels for conflict markers.
pub fn three_way_auto_merge_with_labels(
    base: &str,
    ours: &str,
    theirs: &str,
    ours_label: &str,
    theirs_label: &str,
) -> AutoMergeResult {
    // Our side is the file in the working tree: keep its final-newline convention.
    let trailing_newline = ours.ends_with('\n');
    let base_lines = split_lines_logical(base);
    let ours_lines = split_lines_logical(ours);
    let theirs_lines = split_lines_logical(theirs);

    let ours_spans = extract_edit_spans(&base_lines, &ours_lines);
    let theirs_spans = extract_edit_spans(&base_lines, &theirs_lines);

    let mut out_lines: Vec<String> = Vec::new();
    let mut conflicts: Vec<ConflictRegion> = Vec::new();
    let mut auto_merged_hunks = 0usize;

    let mut base_pos = 0usize;
    let mut oi = 0usize;
    let mut ti = 0usize;

    while oi < ours_spans.len() || ti < theirs_spans.len() {
        // Pick whichever side starts earlier on base coordinates.
        let next_start = match (ours_spans.get(oi), theirs_spans.get(ti)) {
            (Some(o), Some(t)) => o.base_start.min(t.base_start),
            (Some(o), None) => o.base_start,
            (None, Some(t)) => t.base_start,
            (None, None) => break,
        };

        while base_pos < next_start {
            out_lines.push(base_lines[base_pos].to_string());
            base_pos += 1;
        }

        // Seed cluster end from the earliest span(s) at `next_start`.
        let mut cluster_start = next_start;
        let mut cluster_end = next_start;
        let mut o_group: Vec<&EditSpan> = Vec::new();
        let mut t_group: Vec<&EditSpan> = Vec::new();

        // Coalesce all overlapping or boundary-touching edits across both sides.
        let mut progressed = true;
        while progressed {
            progressed = false;
            while oi < ours_spans.len() {
                let sp = &ours_spans[oi];
                let overlaps = if o_group.is_empty() && t_group.is_empty() {
                    sp.base_start == next_start
                } else {
                    sp.base_start <= cluster_end
                };
                if overlaps {
                    cluster_start = cluster_start.min(sp.base_start);
                    cluster_end = cluster_end.max(sp.base_end);
                    o_group.push(sp);
                    oi += 1;
                    progressed = true;
                } else {
                    break;
                }
            }
            while ti < theirs_spans.len() {
                let sp = &theirs_spans[ti];
                let overlaps = if o_group.is_empty() && t_group.is_empty() {
                    sp.base_start == next_start
                } else {
                    sp.base_start <= cluster_end
                };
                if overlaps {
                    cluster_start = cluster_start.min(sp.base_start);
                    cluster_end = cluster_end.max(sp.base_end);
                    t_group.push(sp);
                    ti += 1;
                    progressed = true;
                } else {
                    break;
                }
            }
        }

        match (!o_group.is_empty(), !t_group.is_empty()) {
            (true, false) => {
                let merged =
                    apply_spans_to_slice(&base_lines, cluster_start, cluster_end, &o_group);
                out_lines.extend(merged);
                auto_merged_hunks += 1;
            }
            (false, true) => {
                let merged =
                    apply_spans_to_slice(&base_lines, cluster_start, cluster_end, &t_group);
                out_lines.extend(merged);
                auto_merged_hunks += 1;
            }
            (true, true) => {
                let ours_chunk =
                    apply_spans_to_slice(&base_lines, cluster_start, cluster_end, &o_group);
                let theirs_chunk =
                    apply_spans_to_slice(&base_lines, cluster_start, cluster_end, &t_group);
                if ours_chunk == theirs_chunk {
                    // Both branches made the exact same edit: auto-merge cleanly.
                    out_lines.extend(ours_chunk);
                    auto_merged_hunks += 1;
                } else {
                    let base_chunk: Vec<String> = base_lines[cluster_start..cluster_end]
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect();
                    let start_line = (out_lines.len() + 1) as u32;
                    out_lines.push(format!("<<<<<<< {ours_label}"));
                    out_lines.extend(ours_chunk.iter().cloned());
                    out_lines.push("||||||| base".to_string());
                    out_lines.extend(base_chunk.iter().cloned());
                    out_lines.push("=======".to_string());
                    out_lines.extend(theirs_chunk.iter().cloned());
                    out_lines.push(format!(">>>>>>> {theirs_label}"));
                    let end_line = out_lines.len() as u32;

                    conflicts.push(ConflictRegion {
                        id: conflicts.len(),
                        start_line,
                        end_line,
                        ours_label: ours_label.to_string(),
                        base_label: Some("base".to_string()),
                        theirs_label: theirs_label.to_string(),
                        ours: ours_chunk.join("\n"),
                        base: Some(base_chunk.join("\n")),
                        theirs: theirs_chunk.join("\n"),
                    });
                }
            }
            (false, false) => {}
        }

        base_pos = cluster_end;
    }

    while base_pos < base_lines.len() {
        out_lines.push(base_lines[base_pos].to_string());
        base_pos += 1;
    }

    let mut merged_text = out_lines.join("\n");
    if trailing_newline && !merged_text.is_empty() {
        merged_text.push('\n');
    }

    AutoMergeResult {
        merged_text,
        has_conflicts: !conflicts.is_empty(),
        conflicts,
        auto_merged_hunks,
    }
}

#[cfg(test)]
mod crlf_and_marker_tests {
    use super::*;

    #[test]
    fn crlf_files_and_markdown_underlines_survive_resolution() {
        let content = "Title\r\n=====\r\n\r\n<<<<<<< ours\r\nHeading\r\n==========\r\nmine\r\n=======\r\ntheirs\r\n>>>>>>> branch\r\ntail\r\n";
        let parsed = parse_conflict_markers(content);
        let conflicts = parsed.conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].ours, "Heading\n==========\nmine");
        assert_eq!(conflicts[0].theirs, "theirs");
        let mut choices = BTreeMap::new();
        choices.insert(conflicts[0].id, ResolutionChoice::Ours);
        let out = parsed.resolve(&choices).unwrap();
        assert_eq!(
            out,
            "Title\r\n=====\r\n\r\nHeading\r\n==========\r\nmine\r\ntail\r\n"
        );
    }
}
