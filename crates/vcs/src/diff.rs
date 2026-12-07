//! Myers line diff for gutter change indicators, unified diff parser, partial
//! hunk/line staging patch generator (`git apply --cached`), and changelists.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::repo::GitRepo;
use crate::VcsError;

/// Internal shortest-edit-script line operation produced by Myers diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Largest edit distance computed exactly. Myers keeps O(D²) trace memory; beyond this the
/// middle part is reported as one replaced block (still a correct, just coarser, script).
const MAX_EXACT_EDIT_DISTANCE: usize = 1500;

/// Computes a shortest edit script between `base` and `current` line slices.
///
/// The common prefix and suffix are matched first (a keystroke changes a line or two, so the
/// Myers O((N + M)D) core runs on a tiny middle part), and the edit distance is capped so a
/// rewritten file cannot make the gutter allocate gigabytes on every keystroke.
pub(crate) fn myers_diff(base: &[&str], current: &[&str]) -> Vec<DiffOp> {
    let prefix = base
        .iter()
        .zip(current.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = base[prefix..]
        .iter()
        .rev()
        .zip(current[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mid_base = &base[prefix..base.len() - suffix];
    let mid_cur = &current[prefix..current.len() - suffix];

    let mut ops: Vec<DiffOp> = (0..prefix).map(|i| DiffOp::Equal(i, i)).collect();
    let middle = myers_core(mid_base, mid_cur).unwrap_or_else(|| {
        (0..mid_base.len())
            .map(DiffOp::Delete)
            .chain((0..mid_cur.len()).map(DiffOp::Insert))
            .collect()
    });
    ops.extend(middle.into_iter().map(|op| match op {
        DiffOp::Equal(x, y) => DiffOp::Equal(x + prefix, y + prefix),
        DiffOp::Delete(x) => DiffOp::Delete(x + prefix),
        DiffOp::Insert(y) => DiffOp::Insert(y + prefix),
    }));
    let base_tail = base.len() - suffix;
    let cur_tail = current.len() - suffix;
    ops.extend((0..suffix).map(|i| DiffOp::Equal(base_tail + i, cur_tail + i)));
    ops
}

/// Exact Myers diff; `None` when the edit distance exceeds [`MAX_EXACT_EDIT_DISTANCE`].
fn myers_core(base: &[&str], current: &[&str]) -> Option<Vec<DiffOp>> {
    let n = base.len();
    let m = current.len();

    if n == 0 {
        return Some((0..m).map(DiffOp::Insert).collect());
    }
    if m == 0 {
        return Some((0..n).map(DiffOp::Delete).collect());
    }

    let max = n + m;
    let offset = max as isize;
    let mut v = vec![0usize; 2 * max + 1];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut final_d = 0usize;

    'outer: for d in 0..=max {
        if d > MAX_EXACT_EDIT_DISTANCE {
            return None;
        }
        let d_i = d as isize;
        for k in (-d_i..=d_i).step_by(2) {
            let k_idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[k_idx - 1] < v[k_idx + 1]) {
                v[k_idx + 1]
            } else {
                v[k_idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;

            while x < n && y < m && base[x] == current[y] {
                x += 1;
                y += 1;
            }
            v[k_idx] = x;

            if x >= n && y >= m {
                final_d = d;
                break 'outer;
            }
        }
        // Snapshot only the active band [-d..=d] after step d for O(D^2) memory.
        trace.push(v[(max - d)..=(max + d)].to_vec());
    }

    let mut ops = Vec::with_capacity(n + m);
    let mut x = n;
    let mut y = m;

    for d in (1..=final_d).rev() {
        let d_i = d as isize;
        let prev_d = d - 1;
        let prev_d_i = prev_d as isize;
        let prev_v = &trace[prev_d];
        let v_at = |diag: isize| -> usize { prev_v[(diag + prev_d_i) as usize] };

        let k = x as isize - y as isize;
        let prev_k = if k == -d_i || (k != d_i && v_at(k - 1) < v_at(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v_at(prev_k);
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(DiffOp::Equal(x, y));
        }

        if x == prev_x {
            y -= 1;
            ops.push(DiffOp::Insert(y));
        } else {
            x -= 1;
            ops.push(DiffOp::Delete(x));
        }
    }

    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops.push(DiffOp::Equal(x, y));
    }

    ops.reverse();
    Some(ops)
}

pub(crate) fn split_lines_logical(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().collect()
}

/// Type of gutter marker rendered beside editor line numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GutterChangeKind {
    Added,
    Modified,
    Deleted,
}

/// Contiguous block of changed lines for editor gutter annotations (1-based line numbers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GutterDiffHunk {
    pub kind: GutterChangeKind,
    pub start_line: u32,
    pub end_line: u32,
    pub old_start_line: u32,
    pub old_count: u32,
    pub new_count: u32,
}

/// Computes editor gutter diff markers between `base` (HEAD/index) and `current` buffer text.
pub fn compute_gutter_changes(base: &str, current: &str) -> Vec<GutterDiffHunk> {
    let base_lines = split_lines_logical(base);
    let curr_lines = split_lines_logical(current);
    let ops = myers_diff(&base_lines, &curr_lines);

    let mut hunks = Vec::new();
    let mut i = 0usize;
    let mut cur_old = 0usize;
    let mut cur_new = 0usize;

    while i < ops.len() {
        match ops[i] {
            DiffOp::Equal(_, _) => {
                cur_old += 1;
                cur_new += 1;
                i += 1;
            }
            DiffOp::Delete(_) | DiffOp::Insert(_) => {
                let old_start = cur_old;
                let new_start = cur_new;
                let mut del_count = 0usize;
                let mut ins_count = 0usize;

                while i < ops.len() {
                    match ops[i] {
                        DiffOp::Delete(_) => {
                            del_count += 1;
                            cur_old += 1;
                            i += 1;
                        }
                        DiffOp::Insert(_) => {
                            ins_count += 1;
                            cur_new += 1;
                            i += 1;
                        }
                        DiffOp::Equal(_, _) => break,
                    }
                }

                let (kind, start_line, end_line) = match (del_count > 0, ins_count > 0) {
                    (false, true) => (
                        GutterChangeKind::Added,
                        (new_start + 1) as u32,
                        (new_start + ins_count) as u32,
                    ),
                    (true, true) => (
                        GutterChangeKind::Modified,
                        (new_start + 1) as u32,
                        (new_start + ins_count) as u32,
                    ),
                    (true, false) => {
                        // Anchor deletion triangle at the adjacent surviving line (or line 1 at top).
                        let anchor = if new_start == 0 { 1 } else { new_start as u32 };
                        (GutterChangeKind::Deleted, anchor, anchor)
                    }
                    (false, false) => continue,
                };

                hunks.push(GutterDiffHunk {
                    kind,
                    start_line,
                    end_line,
                    old_start_line: (old_start + 1) as u32,
                    old_count: del_count as u32,
                    new_count: ins_count as u32,
                });
            }
        }
    }

    hunks
}

/// Line classification inside a unified diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// Single line inside a unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub content: String,
    pub no_newline_at_eof: bool,
}

/// Parsed unified diff hunk (`@@ -a,b +c,d @@`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// Parsed unified diff for a single file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    pub hunks: Vec<DiffHunk>,
}

/// Parses standard `git diff` unified diff output into structured `FileDiff`s and `DiffHunk`s.
pub fn parse_unified_diff(diff_text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut current_file: Option<FileDiff> = None;
    let mut current_hunk: Option<DiffHunk> = None;
    let mut old_cursor = 0u32;
    let mut new_cursor = 0u32;
    // Lines still expected in the current hunk (from its `@@ -a,b +c,d @@` header). While any
    // are pending, a line such as `--- note` is a removed `-- note` line (SQL/Lua comment), not
    // a file header.
    let mut old_left = 0u32;
    let mut new_left = 0u32;

    let flush_hunk = |file: &mut Option<FileDiff>, hunk: &mut Option<DiffHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h);
        }
    };

    // Split on `\n` only: a `\r` belongs to the content of CRLF files and must survive into
    // patches built from this structure.
    let mut pieces: Vec<&str> = diff_text.split('\n').collect();
    if pieces.last() == Some(&"") {
        pieces.pop();
    }
    for raw_line in pieces {
        // A truncated hunk must not swallow the next file's header.
        let in_hunk_body = current_hunk.is_some()
            && (old_left > 0 || new_left > 0)
            && !raw_line.starts_with("diff --git ");
        if in_hunk_body {
            if let Some(ref mut hunk) = current_hunk {
                let (kind, content) = match raw_line.as_bytes().first() {
                    Some(b'+') => (DiffLineKind::Added, &raw_line[1..]),
                    Some(b'-') => (DiffLineKind::Removed, &raw_line[1..]),
                    Some(b' ') => (DiffLineKind::Context, &raw_line[1..]),
                    // An empty line in a hunk is an empty context line (some tools strip
                    // the leading space).
                    None => (DiffLineKind::Context, ""),
                    Some(b'\\') => {
                        if let Some(last) = hunk.lines.last_mut() {
                            last.no_newline_at_eof = true;
                        }
                        continue;
                    }
                    _ => (DiffLineKind::Context, raw_line),
                };
                let (old_line, new_line) = match kind {
                    DiffLineKind::Added => {
                        new_left = new_left.saturating_sub(1);
                        new_cursor += 1;
                        (None, Some(new_cursor - 1))
                    }
                    DiffLineKind::Removed => {
                        old_left = old_left.saturating_sub(1);
                        old_cursor += 1;
                        (Some(old_cursor - 1), None)
                    }
                    DiffLineKind::Context => {
                        old_left = old_left.saturating_sub(1);
                        new_left = new_left.saturating_sub(1);
                        old_cursor += 1;
                        new_cursor += 1;
                        (Some(old_cursor - 1), Some(new_cursor - 1))
                    }
                };
                hunk.lines.push(DiffLine {
                    kind,
                    old_line,
                    new_line,
                    content: content.to_string(),
                    no_newline_at_eof: false,
                });
            }
            continue;
        }
        if raw_line.starts_with("diff --git ") {
            flush_hunk(&mut current_file, &mut current_hunk);
            if let Some(f) = current_file.take() {
                files.push(f);
            }
            let (old_p, new_p) = parse_diff_git_header(raw_line);
            current_file = Some(FileDiff {
                old_path: old_p,
                new_path: new_p,
                hunks: Vec::new(),
            });
            continue;
        }

        if let Some(rest) = raw_line.strip_prefix("--- ") {
            if current_file.is_none() {
                current_file = Some(FileDiff {
                    old_path: String::new(),
                    new_path: String::new(),
                    hunks: Vec::new(),
                });
            }
            if let Some(ref mut f) = current_file {
                f.old_path = strip_ab_prefix(rest).to_string();
            }
            continue;
        }

        if let Some(rest) = raw_line.strip_prefix("+++ ") {
            if let Some(ref mut f) = current_file {
                f.new_path = strip_ab_prefix(rest).to_string();
            }
            continue;
        }

        if raw_line.starts_with("@@ ") {
            flush_hunk(&mut current_file, &mut current_hunk);
            if let Some((os, oc, ns, nc)) = parse_hunk_header(raw_line) {
                old_cursor = os;
                new_cursor = ns;
                old_left = oc;
                new_left = nc;
                current_hunk = Some(DiffHunk {
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    header: raw_line.to_string(),
                    lines: Vec::new(),
                });
            }
            continue;
        }

        if let Some(ref mut hunk) = current_hunk {
            if raw_line.starts_with("\\ No newline at end of file") {
                if let Some(last) = hunk.lines.last_mut() {
                    last.no_newline_at_eof = true;
                }
            } else if let Some(content) = raw_line.strip_prefix('+') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(new_cursor),
                    content: content.to_string(),
                    no_newline_at_eof: false,
                });
                new_cursor += 1;
            } else if let Some(content) = raw_line.strip_prefix('-') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    old_line: Some(old_cursor),
                    new_line: None,
                    content: content.to_string(),
                    no_newline_at_eof: false,
                });
                old_cursor += 1;
            } else if let Some(content) = raw_line.strip_prefix(' ') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_cursor),
                    new_line: Some(new_cursor),
                    content: content.to_string(),
                    no_newline_at_eof: false,
                });
                old_cursor += 1;
                new_cursor += 1;
            }
        }
    }

    flush_hunk(&mut current_file, &mut current_hunk);
    if let Some(f) = current_file.take() {
        files.push(f);
    }

    files
}

fn parse_diff_git_header(line: &str) -> (String, String) {
    let rest = line.strip_prefix("diff --git ").unwrap_or("");
    let mut parts = rest.split_whitespace();
    let old = parts.next().map(strip_ab_prefix).unwrap_or("").to_string();
    let new = parts.next().map(strip_ab_prefix).unwrap_or("").to_string();
    (old, new)
}

fn strip_ab_prefix(p: &str) -> &str {
    let p = p.trim();
    p.strip_prefix("a/")
        .or_else(|| p.strip_prefix("b/"))
        .unwrap_or(p)
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    // Format: @@ -old_start[,old_count] +new_start[,new_count] @@ ...
    let inner = line.strip_prefix("@@ ")?;
    let end = inner.find(" @@")?;
    let ranges = &inner[..end];
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let (os, oc) = parse_range_pair(old_part)?;
    let (ns, nc) = parse_range_pair(new_part)?;
    Some((os, oc, ns, nc))
}

fn parse_range_pair(spec: &str) -> Option<(u32, u32)> {
    if let Some((s, c)) = spec.split_once(',') {
        Some((s.parse().ok()?, c.parse().ok()?))
    } else {
        Some((spec.parse().ok()?, 1))
    }
}

/// Which side of a hunk the generated patch is applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatchSide {
    /// `git apply` onto the hunk's old side (staging a worktree change into the index).
    Forward,
    /// `git apply --reverse` onto the hunk's new side (unstaging, reverting the worktree).
    Reverse,
}

/// Generates a valid unified patch for staging either an entire `DiffHunk` (`selected_line_indices = None`)
/// or an arbitrary subset of changed lines within `hunk` (`Some(indices)`).
///
/// Unselected `Added` lines are omitted; unselected `Removed` lines become context lines so
/// the patch cleanly applies onto the current Git index via `git apply --cached`.
pub fn build_partial_stage_patch(
    file_path: &str,
    hunk: &DiffHunk,
    selected_line_indices: Option<&[usize]>,
) -> Result<String, VcsError> {
    build_partial_patch(file_path, hunk, selected_line_indices, PatchSide::Forward)
}

/// Patch to `git apply --reverse` onto the hunk's *new* side (unstage from the index, revert
/// in the worktree). It mirrors [`build_partial_stage_patch`]: unselected `Added` lines exist
/// in the target and become context; unselected `Removed` lines do not and are omitted.
pub fn build_partial_reverse_patch(
    file_path: &str,
    hunk: &DiffHunk,
    selected_line_indices: Option<&[usize]>,
) -> Result<String, VcsError> {
    build_partial_patch(file_path, hunk, selected_line_indices, PatchSide::Reverse)
}

fn build_partial_patch(
    file_path: &str,
    hunk: &DiffHunk,
    selected_line_indices: Option<&[usize]>,
    side: PatchSide,
) -> Result<String, VcsError> {
    let selected_set: Option<BTreeSet<usize>> =
        selected_line_indices.map(|slice| slice.iter().copied().collect());

    let mut rendered_lines: Vec<String> = Vec::with_capacity(hunk.lines.len());
    let mut old_count = 0u32;
    let mut new_count = 0u32;
    let mut change_count = 0usize;
    let push = |rendered: &mut Vec<String>, prefix: char, line: &DiffLine| {
        rendered.push(format!("{prefix}{}", line.content));
        if line.no_newline_at_eof {
            rendered.push("\\ No newline at end of file".to_string());
        }
    };

    for (idx, line) in hunk.lines.iter().enumerate() {
        let is_selected = selected_set.as_ref().is_none_or(|set| set.contains(&idx));
        match (line.kind, is_selected, side) {
            (DiffLineKind::Context, _, _) => {
                push(&mut rendered_lines, ' ', line);
                old_count += 1;
                new_count += 1;
            }
            (DiffLineKind::Removed, true, _) => {
                push(&mut rendered_lines, '-', line);
                old_count += 1;
                change_count += 1;
            }
            (DiffLineKind::Added, true, _) => {
                push(&mut rendered_lines, '+', line);
                new_count += 1;
                change_count += 1;
            }
            // Unselected change present in the patch target: keep it as context.
            (DiffLineKind::Removed, false, PatchSide::Forward)
            | (DiffLineKind::Added, false, PatchSide::Reverse) => {
                push(&mut rendered_lines, ' ', line);
                old_count += 1;
                new_count += 1;
            }
            // Unselected change absent from the patch target: leave it out.
            (DiffLineKind::Added, false, PatchSide::Forward)
            | (DiffLineKind::Removed, false, PatchSide::Reverse) => {}
        }
    }

    if change_count == 0 {
        return Err(VcsError::InvalidPatch(
            "selected line indices contain no added or removed lines".to_string(),
        ));
    }

    // Unified-diff convention: an empty side's start is the line *before* the change.
    let side_start = |start: u32, orig_count: u32, count: u32| -> u32 {
        if count > 0 {
            start.max(1)
        } else if orig_count == 0 {
            start
        } else {
            start.saturating_sub(1)
        }
    };
    let old_start = side_start(hunk.old_start, hunk.old_count, old_count);
    let new_start = side_start(hunk.new_start, hunk.new_count, new_count);
    // A file that does not exist on one side (new or deleted file) is `/dev/null` there;
    // `--- a/<path>` for a file absent from the index makes `git apply` fail.
    let whole_new_file = hunk.old_start == 0 && hunk.old_count == 0;
    let whole_deleted_file = hunk.new_start == 0 && hunk.new_count == 0;

    let mut patch = String::new();
    patch.push_str(&format!("diff --git a/{file_path} b/{file_path}\n"));
    if whole_new_file {
        patch.push_str("--- /dev/null\n");
    } else {
        patch.push_str(&format!("--- a/{file_path}\n"));
    }
    if whole_deleted_file && side == PatchSide::Forward && selected_line_indices.is_none() {
        patch.push_str("+++ /dev/null\n");
    } else {
        patch.push_str(&format!("+++ b/{file_path}\n"));
    }
    patch.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        old_start, old_count, new_start, new_count
    ));
    for l in rendered_lines {
        patch.push_str(&l);
        patch.push('\n');
    }
    Ok(patch)
}

impl GitRepo {
    /// Stages a single hunk or selected subset of lines within a hunk via `git apply --cached`.
    pub fn stage_hunk(
        &self,
        file_path: &str,
        hunk: &DiffHunk,
        selected_line_indices: Option<&[usize]>,
    ) -> Result<(), VcsError> {
        let patch = build_partial_stage_patch(file_path, hunk, selected_line_indices)?;
        self.run_git_with_stdin(
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            patch.as_bytes(),
        )?;
        Ok(())
    }

    /// Unstages a single hunk (or selected lines) from the index via `git apply --cached --reverse`.
    pub fn unstage_hunk(
        &self,
        file_path: &str,
        hunk: &DiffHunk,
        selected_line_indices: Option<&[usize]>,
    ) -> Result<(), VcsError> {
        let patch = build_partial_reverse_patch(file_path, hunk, selected_line_indices)?;
        self.run_git_with_stdin(
            &["apply", "--cached", "--reverse", "--whitespace=nowarn", "-"],
            patch.as_bytes(),
        )?;
        Ok(())
    }

    /// Reverts an unstaged hunk in the working tree via `git apply --reverse`.
    pub fn revert_hunk(
        &self,
        file_path: &str,
        hunk: &DiffHunk,
        selected_line_indices: Option<&[usize]>,
    ) -> Result<(), VcsError> {
        let patch = build_partial_reverse_patch(file_path, hunk, selected_line_indices)?;
        self.run_git_with_stdin(
            &["apply", "--reverse", "--whitespace=nowarn", "-"],
            patch.as_bytes(),
        )?;
        Ok(())
    }
}

/// Named group of modified files for organized commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changelist {
    pub name: String,
    pub comment: String,
    pub is_default: bool,
    pub files: Vec<String>,
}

/// Manages IDE changelists grouping modified workspace paths into logical buckets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelistManager {
    changelists: BTreeMap<String, Changelist>,
    default_name: String,
}

impl Default for ChangelistManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ChangelistManager {
    pub const DEFAULT_NAME: &'static str = "Changes";

    pub fn new() -> Self {
        let mut changelists = BTreeMap::new();
        changelists.insert(
            Self::DEFAULT_NAME.to_string(),
            Changelist {
                name: Self::DEFAULT_NAME.to_string(),
                comment: String::new(),
                is_default: true,
                files: Vec::new(),
            },
        );
        Self {
            changelists,
            default_name: Self::DEFAULT_NAME.to_string(),
        }
    }

    pub fn create(
        &mut self,
        name: impl Into<String>,
        comment: impl Into<String>,
    ) -> Result<&Changelist, VcsError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(VcsError::Changelist(
                "changelist name cannot be empty".into(),
            ));
        }
        if self.changelists.contains_key(&name) {
            return Err(VcsError::Changelist(format!(
                "changelist '{name}' already exists"
            )));
        }
        self.changelists.insert(
            name.clone(),
            Changelist {
                name: name.clone(),
                comment: comment.into(),
                is_default: false,
                files: Vec::new(),
            },
        );
        Ok(&self.changelists[&name])
    }

    pub fn set_default(&mut self, name: &str) -> Result<(), VcsError> {
        if !self.changelists.contains_key(name) {
            return Err(VcsError::Changelist(format!("unknown changelist '{name}'")));
        }
        for cl in self.changelists.values_mut() {
            cl.is_default = cl.name == name;
        }
        self.default_name = name.to_string();
        Ok(())
    }

    /// Removes a non-default changelist, migrating its files back into the default changelist.
    pub fn delete(&mut self, name: &str) -> Result<(), VcsError> {
        if name == self.default_name {
            return Err(VcsError::Changelist(
                "cannot delete the active default changelist".into(),
            ));
        }
        let removed = self
            .changelists
            .remove(name)
            .ok_or_else(|| VcsError::Changelist(format!("unknown changelist '{name}'")))?;
        if let Some(def) = self.changelists.get_mut(&self.default_name) {
            for f in removed.files {
                if !def.files.contains(&f) {
                    def.files.push(f);
                }
            }
            def.files.sort();
        }
        Ok(())
    }

    /// Assigns `file` exclusively to `changelist_name` (removing it from any prior changelist).
    pub fn assign_file(&mut self, file: &str, changelist_name: &str) -> Result<(), VcsError> {
        if !self.changelists.contains_key(changelist_name) {
            return Err(VcsError::Changelist(format!(
                "unknown changelist '{changelist_name}'"
            )));
        }
        for cl in self.changelists.values_mut() {
            cl.files.retain(|f| f != file);
        }
        let target = self
            .changelists
            .get_mut(changelist_name)
            .expect("verified key");
        target.files.push(file.to_string());
        target.files.sort();
        Ok(())
    }

    pub fn remove_file(&mut self, file: &str) {
        for cl in self.changelists.values_mut() {
            cl.files.retain(|f| f != file);
        }
    }

    pub fn changelist_for_file(&self, file: &str) -> Option<&str> {
        self.changelists
            .values()
            .find(|cl| cl.files.iter().any(|f| f == file))
            .map(|cl| cl.name.as_str())
    }

    pub fn get(&self, name: &str) -> Option<&Changelist> {
        self.changelists.get(name)
    }

    pub fn list(&self) -> Vec<&Changelist> {
        self.changelists.values().collect()
    }
}

#[cfg(test)]
mod myers_bounds_tests {
    use super::*;

    fn apply(base: &[&str], cur: &[&str], ops: &[DiffOp]) -> Vec<String> {
        let mut out = Vec::new();
        for op in ops {
            match op {
                DiffOp::Equal(x, _) => out.push(base[*x].to_string()),
                DiffOp::Insert(y) => out.push(cur[*y].to_string()),
                DiffOp::Delete(_) => {}
            }
        }
        out
    }

    #[test]
    fn huge_rewrites_stay_bounded_and_correct() {
        let base: Vec<String> = (0..20_000).map(|i| format!("old line {i}")).collect();
        let cur: Vec<String> = (0..20_000).map(|i| format!("new line {i}")).collect();
        let b: Vec<&str> = base.iter().map(String::as_str).collect();
        let c: Vec<&str> = cur.iter().map(String::as_str).collect();
        let t = std::time::Instant::now();
        let ops = myers_diff(&b, &c);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(apply(&b, &c, &ops), cur);
    }

    #[test]
    fn prefix_suffix_trimming_keeps_scripts_exact() {
        let b = ["a", "b", "c", "d", "e"];
        let c = ["a", "b", "X", "d", "e"];
        let ops = myers_diff(&b, &c);
        assert_eq!(
            apply(&b, &c, &ops),
            c.iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            ops.iter()
                .filter(|o| !matches!(o, DiffOp::Equal(..)))
                .count(),
            2
        );
    }
}
