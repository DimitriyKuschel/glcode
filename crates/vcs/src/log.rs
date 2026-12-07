//! Commit log graph with semantic branch lanes, merge flow analysis, lineage queries,
//! filters, and interactive rebase todo planner.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::repo::GitRepo;
use crate::VcsError;

/// A single commit vertex in the repository log graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitGraphNode {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub refs: Vec<String>,
    pub author: String,
    pub date: String,
    pub subject: String,
    /// Visual column lane assigned for DAG rendering in the UI.
    pub lane: usize,
}

/// Filter criteria for `GitRepo::commit_log_graph` and `GitRepo::commit_graph_layout`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFilter {
    pub author: Option<String>,
    pub branch: Option<String>,
    pub path: Option<String>,
    pub text: Option<String>,
    pub limit: Option<usize>,
    pub all_branches: bool,
    #[serde(default)]
    pub first_parent: bool,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
}

/// Classified Git ref badge attached to a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
    /// Active checked-out local branch (`HEAD -> main`).
    HeadBranch,
    /// Detached `HEAD` pointer.
    HeadDetached,
    /// Local branch synced with one or more remote-tracking refs at the same commit.
    SyncedBranch { remotes: Vec<String> },
    /// Local-only branch.
    LocalBranch,
    /// Remote-tracking branch (`origin/feature/x`).
    RemoteBranch { remote: String },
    /// Git tag (`v1.2.3`).
    Tag,
}

/// Parsed ref badge ready for crisp UI pill rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRef {
    pub label: String,
    pub full_name: String,
    pub kind: RefKind,
    pub is_head: bool,
}

/// Explicit merge direction & scope metadata for merge commits (`parents.len() >= 2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeInfo {
    pub source_label: String,
    pub target_label: String,
    pub source_hash: String,
    pub target_hash: String,
    pub merged_commit_count: usize,
    pub merged_rows: Vec<usize>,
}

/// Active lane metadata for a row (used to draw rails and sticky lane headers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneSlot {
    pub lane: usize,
    pub color_idx: usize,
    pub branch_label: Option<String>,
}

/// Visual edge kind inside a graph row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    /// Straight continuation on the same lane.
    Straight,
    /// Merge parent flowing UP from `to_lane` INTO the merge commit at `from_lane` (draw arrowhead!).
    MergeIn,
    /// Branch forking out from a parent commit on `to_lane` into `from_lane`.
    BranchOut,
    /// Another incoming lane converging onto this commit (fork point).
    Converge,
}

/// One directed visual edge inside a single commit row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from_lane: usize,
    pub to_lane: usize,
    pub color_idx: usize,
    pub kind: EdgeKind,
    /// Target commit row index when known inside this layout (used for lineage highlighting).
    pub target_row: Option<usize>,
}

/// One visual row in the semantic commit graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRow {
    pub row_index: usize,
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub parent_rows: Vec<Option<usize>>,
    pub refs: Vec<CommitRef>,
    pub raw_refs: Vec<String>,
    pub author: String,
    pub author_email: String,
    pub date: String,
    pub timestamp: i64,
    pub subject: String,
    pub is_head: bool,
    pub is_merge: bool,
    pub is_mainline: bool,
    pub branch_hint: Option<String>,
    pub merge_info: Option<MergeInfo>,
    pub lane: usize,
    pub color_idx: usize,
    /// Edges from top edge of row (`y_top`) to commit center (`y_mid`).
    pub edges_in: Vec<GraphEdge>,
    /// Edges from commit center (`y_mid`) to bottom edge of row (`y_bot`).
    pub edges_out: Vec<GraphEdge>,
    /// All active lanes across the bottom of this row (for sticky lane headers).
    pub active_lanes: Vec<LaneSlot>,
    /// `true` if the commit has a parent outside the loaded graph window (draw subtle stub).
    pub has_truncated_parent: bool,
}

/// Highlight mask computed when a user selects or hovers a commit / branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineageHighlight {
    pub focus_row: Option<usize>,
    pub highlighted_rows: HashSet<usize>,
    pub merge_loop_rows: HashSet<usize>,
}

/// Complete deterministic DAG layout ready for Cairo rendering or headless testing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphLayout {
    pub rows: Vec<GraphRow>,
    pub max_lanes: usize,
    pub head_row: Option<usize>,
    pub mainline_label: Option<String>,
    pub hash_to_row: HashMap<String, usize>,
}

impl GraphLayout {
    /// Finds a row index by full or short hash prefix.
    pub fn find_row_by_hash(&self, hash: &str) -> Option<usize> {
        if let Some(&idx) = self.hash_to_row.get(hash) {
            return Some(idx);
        }
        self.rows
            .iter()
            .position(|r| r.hash.starts_with(hash) || r.short_hash == hash)
    }

    /// Finds the tip row index of a branch or tag ref name.
    pub fn find_row_by_ref(&self, ref_name: &str) -> Option<usize> {
        self.rows.iter().position(|r| {
            r.refs
                .iter()
                .any(|rf| rf.full_name == ref_name || rf.label == ref_name)
                || r.raw_refs.iter().any(|raw| {
                    let clean = raw
                        .strip_prefix("HEAD -> ")
                        .or_else(|| raw.strip_prefix("tag: "))
                        .unwrap_or(raw);
                    clean == ref_name
                })
        })
    }

    /// Computes sticky lane headers visible at scroll offset `top_row`.
    pub fn sticky_lanes_at(&self, top_row: usize) -> Vec<LaneSlot> {
        let Some(row) = self.rows.get(top_row) else {
            return Vec::new();
        };
        let mut by_lane: HashMap<usize, LaneSlot> = HashMap::new();
        // Start with the current row's own lane + active lanes.
        by_lane.insert(
            row.lane,
            LaneSlot {
                lane: row.lane,
                color_idx: row.color_idx,
                branch_label: row.branch_hint.clone(),
            },
        );
        for slot in &row.active_lanes {
            by_lane.entry(slot.lane).or_insert_with(|| slot.clone());
        }
        // Look slightly below `top_row` (up to 18 visible rows) to fill any missing label on visible lanes.
        for r in self.rows.iter().skip(top_row).take(18) {
            if let Some(existing) = by_lane.get_mut(&r.lane) {
                if existing.branch_label.is_none() && r.branch_hint.is_some() {
                    existing.branch_label = r.branch_hint.clone();
                }
            }
        }
        let mut out: Vec<LaneSlot> = by_lane.into_values().collect();
        out.sort_by_key(|s| s.lane);
        out
    }

    /// Computes the full ancestry/descendant & merge-loop highlight set for `focus_row`.
    pub fn lineage_of(&self, focus_row: usize) -> LineageHighlight {
        let mut hl = LineageHighlight {
            focus_row: Some(focus_row),
            ..Default::default()
        };
        let Some(row) = self.rows.get(focus_row) else {
            return hl;
        };
        hl.highlighted_rows.insert(focus_row);

        // If this is a merge commit, highlight its exact merged branch loop!
        if let Some(ref mi) = row.merge_info {
            for &r in &mi.merged_rows {
                hl.merge_loop_rows.insert(r);
                hl.highlighted_rows.insert(r);
            }
            // Also include immediate first parent and fork point(s) of the merged rows.
            for &p in row.parent_rows.iter().flatten() {
                hl.highlighted_rows.insert(p);
            }
            for &mr in &mi.merged_rows {
                if let Some(mnode) = self.rows.get(mr) {
                    for &p in mnode.parent_rows.iter().flatten() {
                        hl.highlighted_rows.insert(p);
                    }
                }
            }
            return hl;
        }

        // For regular commits: walk first-parent spine downwards + direct children upwards (same branch feel).
        let mut cur = focus_row;
        let mut steps = 0usize;
        while steps < 250 {
            let Some(node) = self.rows.get(cur) else {
                break;
            };
            let Some(Some(p0)) = node.parent_rows.first() else {
                break;
            };
            if !hl.highlighted_rows.insert(*p0) {
                break;
            }
            cur = *p0;
            steps += 1;
        }

        // Walk upward to immediate/chain children.
        let mut children_map: HashMap<usize, Vec<usize>> = HashMap::new();
        for (idx, r) in self.rows.iter().enumerate() {
            for &p in r.parent_rows.iter().flatten() {
                children_map.entry(p).or_default().push(idx);
            }
        }
        let mut q = VecDeque::new();
        q.push_back(focus_row);
        let mut up_budget = 250usize;
        while let Some(n) = q.pop_front() {
            if up_budget == 0 {
                break;
            }
            if let Some(ch) = children_map.get(&n) {
                for &c in ch {
                    if hl.highlighted_rows.insert(c) {
                        up_budget = up_budget.saturating_sub(1);
                        q.push_back(c);
                    }
                }
            }
        }
        hl
    }

    /// Computes all rows reachable from a specific branch tip (for left-tree branch highlighting).
    pub fn reachable_from_ref(&self, ref_name: &str) -> LineageHighlight {
        let mut hl = LineageHighlight::default();
        let Some(tip) = self.find_row_by_ref(ref_name) else {
            return hl;
        };
        hl.focus_row = Some(tip);
        let mut q = VecDeque::new();
        q.push_back(tip);
        hl.highlighted_rows.insert(tip);
        while let Some(idx) = q.pop_front() {
            let Some(row) = self.rows.get(idx) else {
                continue;
            };
            for &p in row.parent_rows.iter().flatten() {
                if hl.highlighted_rows.insert(p) {
                    q.push_back(p);
                }
            }
        }
        hl
    }

    /// Finds the nearest child row (newer commit whose parent is `row_idx`).
    pub fn child_of(&self, row_idx: usize) -> Option<usize> {
        self.rows
            .iter()
            .take(row_idx)
            .rev()
            .find(|r| r.parent_rows.contains(&Some(row_idx)))
            .map(|r| r.row_index)
    }

    /// Finds the first parent row of `row_idx` inside this layout.
    pub fn first_parent_of(&self, row_idx: usize) -> Option<usize> {
        self.rows
            .get(row_idx)
            .and_then(|r| r.parent_rows.first().copied().flatten())
    }
}

impl GitRepo {
    /// Queries the topological commit graph filtered by author, branch, path, text, and limit.
    pub fn commit_log_graph(&self, filter: &LogFilter) -> Result<Vec<CommitGraphNode>, VcsError> {
        let mut args: Vec<String> = vec![
            "log".into(),
            "--topo-order".into(),
            "--format=%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%aI\x1f%s\x1e".into(),
        ];

        if filter.first_parent {
            args.push("--first-parent".into());
        }
        if filter.all_branches && filter.branch.is_none() {
            args.push("--all".into());
        }
        if let Some(limit) = filter.limit {
            args.push("-n".into());
            args.push(limit.max(1).to_string());
        }
        if let Some(ref author) = filter.author {
            args.push(format!("--author={author}"));
        }
        if let Some(ref since) = filter.since {
            args.push(format!("--since={since}"));
        }
        if let Some(ref until) = filter.until {
            args.push(format!("--until={until}"));
        }
        if let Some(ref text) = filter.text {
            args.push(format!("--grep={text}"));
            args.push("-i".into());
        }
        if let Some(ref branch) = filter.branch {
            args.push("--end-of-options".into());
            args.push(branch.clone());
        }
        if let Some(ref path) = filter.path {
            args.push("--".into());
            args.push(path.clone());
        }

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run_git(&arg_refs)?;
        let mut nodes = Vec::new();
        for record in out.split('\x1e') {
            let trimmed = record.trim_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\x1f').collect();
            if parts.len() < 7 {
                continue;
            }
            let parents = parts[2]
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>();
            let refs = parts[3]
                .split(',')
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(String::from)
                .collect::<Vec<_>>();

            nodes.push(CommitGraphNode {
                hash: parts[0].to_string(),
                short_hash: parts[1].to_string(),
                parents,
                refs,
                author: parts[4].to_string(),
                date: parts[5].to_string(),
                subject: parts[6].to_string(),
                lane: 0,
            });
        }

        assign_graph_lanes(&mut nodes);
        Ok(nodes)
    }

    /// Computes the full semantic commit graph layout with mainline pinning, branch lane ownership,
    /// parsed ref badges, directional merge edges, and merge-loop metadata.
    pub fn commit_graph_layout(&self, filter: &LogFilter) -> Result<GraphLayout, VcsError> {
        let mut args: Vec<String> = vec![
            "log".into(),
            "--topo-order".into(),
            "--format=%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%ae\x1f%aI\x1f%at\x1f%s\x1e".into(),
        ];

        if filter.first_parent {
            args.push("--first-parent".into());
        }
        if filter.all_branches && filter.branch.is_none() {
            args.push("--all".into());
        }
        if let Some(limit) = filter.limit {
            args.push("-n".into());
            args.push(limit.max(1).to_string());
        }
        if let Some(author) = filter.author.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push(format!("--author={author}"));
        }
        if let Some(since) = filter.since.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push(format!("--since={since}"));
        }
        if let Some(until) = filter.until.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push(format!("--until={until}"));
        }
        // Support searching by commit hash prefix as well as commit message!
        let text_query = filter
            .text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let is_hex_hash = text_query.is_some_and(|q| {
            q.len() >= 4 && q.len() <= 40 && q.chars().all(|c| c.is_ascii_hexdigit())
        });
        if let Some(q) = text_query {
            if !is_hex_hash {
                args.push(format!("--grep={q}"));
                args.push("-i".into());
            }
        }
        if let Some(branch) = filter.branch.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push("--end-of-options".into());
            args.push(branch.to_string());
        }
        if let Some(path) = filter.path.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push("--".into());
            args.push(path.to_string());
        }

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = match self.run_git(&arg_refs) {
            Ok(o) => o,
            Err(VcsError::GitCommandFailed { ref stderr, .. })
                if stderr.contains("does not have any commits yet") =>
            {
                return Ok(GraphLayout::default());
            }
            Err(e) => return Err(e),
        };

        let mut raw_commits = Vec::new();
        for record in out.split('\x1e') {
            let trimmed = record.trim_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\x1f').collect();
            if parts.len() < 9 {
                continue;
            }
            let hash = parts[0].to_string();
            let short_hash = parts[1].to_string();
            let subject = parts[8].to_string();
            if let Some(q) = text_query {
                if is_hex_hash {
                    let ql = q.to_ascii_lowercase();
                    if !hash.to_ascii_lowercase().starts_with(&ql)
                        && !subject.to_ascii_lowercase().contains(&ql)
                    {
                        continue;
                    }
                }
            }
            let parents: Vec<String> = parts[2].split_whitespace().map(String::from).collect();
            let raw_refs: Vec<String> = parts[3]
                .split(',')
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(String::from)
                .collect();
            raw_commits.push(RawCommit {
                hash,
                short_hash,
                parents,
                raw_refs,
                author: parts[4].to_string(),
                author_email: parts[5].to_string(),
                date: parts[6].to_string(),
                timestamp: parts[7].trim().parse().unwrap_or(0),
                subject,
            });
        }

        Ok(build_semantic_graph_layout(raw_commits))
    }
}

#[derive(Debug, Clone)]
struct RawCommit {
    hash: String,
    short_hash: String,
    parents: Vec<String>,
    raw_refs: Vec<String>,
    author: String,
    author_email: String,
    date: String,
    timestamp: i64,
    subject: String,
}

#[derive(Debug, Clone)]
struct ActiveTrack {
    expected_hash: String,
    color_idx: usize,
    branch_label: Option<String>,
}

/// Parses raw `%D` decoration entries into classified, deduplicated `CommitRef` pills.
pub fn parse_commit_refs(raw_refs: &[String]) -> (Vec<CommitRef>, bool) {
    let mut is_head = false;
    let mut head_branch: Option<String> = None;
    let mut locals: Vec<String> = Vec::new();
    let mut remotes: Vec<(String, String, String)> = Vec::new(); // (remote, short_branch, full)
    let mut tags: Vec<String> = Vec::new();

    for raw in raw_refs {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(branch) = s.strip_prefix("HEAD -> ") {
            is_head = true;
            head_branch = Some(branch.to_string());
            locals.push(branch.to_string());
        } else if s == "HEAD" {
            is_head = true;
        } else if let Some(tag) = s.strip_prefix("tag: ") {
            tags.push(tag.to_string());
        } else if s.ends_with("/HEAD") {
            // Skip symbolic `origin/HEAD` noise.
            continue;
        } else if let Some((remote, rest)) = split_known_remote(s) {
            remotes.push((remote.to_string(), rest.to_string(), s.to_string()));
        } else {
            locals.push(s.to_string());
        }
    }

    let mut out = Vec::new();
    let mut consumed_remotes: HashSet<String> = HashSet::new();

    if is_head && head_branch.is_none() {
        out.push(CommitRef {
            label: "HEAD".into(),
            full_name: "HEAD".into(),
            kind: RefKind::HeadDetached,
            is_head: true,
        });
    }

    for loc in &locals {
        let matching_remotes: Vec<String> = remotes
            .iter()
            .filter(|(_, branch, _)| branch == loc)
            .map(|(remote, _, full)| {
                consumed_remotes.insert(full.clone());
                remote.clone()
            })
            .collect();
        let is_hb = head_branch.as_deref() == Some(loc.as_str());
        if is_hb {
            let label = if matching_remotes.is_empty() {
                loc.clone()
            } else {
                format!("{} & {}", matching_remotes.join("/"), loc)
            };
            out.push(CommitRef {
                label,
                full_name: loc.clone(),
                kind: RefKind::HeadBranch,
                is_head: true,
            });
        } else if !matching_remotes.is_empty() {
            out.push(CommitRef {
                label: format!("{} & {}", matching_remotes.join("/"), loc),
                full_name: loc.clone(),
                kind: RefKind::SyncedBranch {
                    remotes: matching_remotes,
                },
                is_head: false,
            });
        } else {
            out.push(CommitRef {
                label: loc.clone(),
                full_name: loc.clone(),
                kind: RefKind::LocalBranch,
                is_head: false,
            });
        }
    }

    for (remote, _, full) in remotes {
        if consumed_remotes.contains(&full) {
            continue;
        }
        out.push(CommitRef {
            label: full.clone(),
            full_name: full,
            kind: RefKind::RemoteBranch { remote },
            is_head: false,
        });
    }

    for tag in tags {
        out.push(CommitRef {
            label: tag.clone(),
            full_name: tag,
            kind: RefKind::Tag,
            is_head: false,
        });
    }

    (out, is_head)
}

fn split_known_remote(s: &str) -> Option<(&str, &str)> {
    let (prefix, rest) = s.split_once('/')?;
    if matches!(
        prefix,
        "origin" | "upstream" | "gitlab" | "github" | "bitbucket" | "fork" | "remote"
    ) && !rest.is_empty()
    {
        Some((prefix, rest))
    } else {
        None
    }
}

/// Parses standard Git/GitHub/GitLab merge commit messages into `(source_branch, optional_target_branch)`.
pub fn parse_merge_subject(subject: &str) -> (Option<String>, Option<String>) {
    let s = subject.trim();
    // "Merge branch 'feature/foo' into 'master'" or "Merge branch 'feature/foo' into master"
    for prefix in [
        "Merge branch '",
        "Merge remote-tracking branch '",
        "Merge tag '",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if let Some((src, after)) = rest.split_once('\'') {
                let target = after
                    .split_once(" into ")
                    .map(|(_, t)| t.trim().trim_matches(['\'', '"']).to_string())
                    .filter(|t| !t.is_empty());
                return (Some(src.to_string()), target);
            }
        }
    }
    // "Merge pull request #123 from user/branch"
    if let Some(rest) = s.strip_prefix("Merge pull request ") {
        if let Some((pr, from)) = rest.split_once(" from ") {
            let branch = from
                .split_whitespace()
                .next()
                .unwrap_or(from)
                .split_once('/')
                .map(|(_, b)| b)
                .unwrap_or(from);
            return (Some(format!("{} ({branch})", pr.trim())), None);
        }
    }
    (None, None)
}

fn primary_ref_branch_name(refs: &[CommitRef]) -> Option<String> {
    refs.iter()
        .find(|r| {
            matches!(
                r.kind,
                RefKind::HeadBranch | RefKind::SyncedBranch { .. } | RefKind::LocalBranch
            )
        })
        .or_else(|| {
            refs.iter()
                .find(|r| matches!(r.kind, RefKind::RemoteBranch { .. }))
        })
        .map(|r| r.full_name.clone())
}

fn stable_branch_color(
    label: Option<&str>,
    avoid_a: Option<usize>,
    avoid_b: Option<usize>,
    fallback: usize,
) -> usize {
    const PALETTE_NON_MAIN: usize = 7; // indices 1..=7 (0 is reserved for mainline!)
    let mut c = if let Some(name) = label {
        let mut h: u64 = 5381;
        for b in name.bytes() {
            h = h.wrapping_mul(33).wrapping_add(u64::from(b));
        }
        1 + (h as usize % PALETTE_NON_MAIN)
    } else {
        1 + (fallback % PALETTE_NON_MAIN)
    };
    for _ in 0..PALETTE_NON_MAIN {
        if Some(c) != avoid_a && Some(c) != avoid_b {
            return c;
        }
        c = 1 + (c % PALETTE_NON_MAIN);
    }
    c
}

/// Pure, UI-independent layout compiler turning raw topological commits into a `GraphLayout`.
fn build_semantic_graph_layout(raw: Vec<RawCommit>) -> GraphLayout {
    if raw.is_empty() {
        return GraphLayout::default();
    }

    let n = raw.len();
    let mut hash_to_row: HashMap<String, usize> = HashMap::with_capacity(n);
    for (i, c) in raw.iter().enumerate() {
        hash_to_row.insert(c.hash.clone(), i);
    }

    let mut parsed_refs: Vec<Vec<CommitRef>> = Vec::with_capacity(n);
    let mut is_head_flags: Vec<bool> = Vec::with_capacity(n);
    let mut head_row: Option<usize> = None;

    for (i, c) in raw.iter().enumerate() {
        let (refs, is_head) = parse_commit_refs(&c.raw_refs);
        if is_head && head_row.is_none() {
            head_row = Some(i);
        }
        parsed_refs.push(refs);
        is_head_flags.push(is_head);
    }

    // 1. Identify Mainline Spine (pinned to Lane 0, color 0):
    // Prefer `main` or `master` (local or origin), falling back to `HEAD`, else row 0.
    let mainline_tip = raw
        .iter()
        .enumerate()
        .find(|(i, _)| {
            parsed_refs[*i].iter().any(|r| {
                matches!(
                    r.full_name.as_str(),
                    "main" | "master" | "origin/main" | "origin/master"
                )
            })
        })
        .map(|(i, _)| i)
        .or(head_row)
        .unwrap_or(0);

    let mainline_label =
        primary_ref_branch_name(&parsed_refs[mainline_tip]).or_else(|| Some("main".to_string()));

    let mut spine_set: HashSet<usize> = HashSet::new();
    {
        let mut cur = Some(mainline_tip);
        while let Some(idx) = cur {
            if !spine_set.insert(idx) {
                break;
            }
            cur = raw[idx]
                .parents
                .first()
                .and_then(|p| hash_to_row.get(p).copied());
        }
    }

    // 2. Pre-pass: Propagate branch hints + compute MergeInfo for every merge commit!
    let mut branch_hints: Vec<Option<String>> = vec![None; n];
    for i in 0..n {
        if spine_set.contains(&i) {
            branch_hints[i] = mainline_label.clone();
        }
        if let Some(ref_name) = primary_ref_branch_name(&parsed_refs[i]) {
            branch_hints[i] = Some(ref_name);
        }
    }

    let parent_rows_all: Vec<Vec<Option<usize>>> = raw
        .iter()
        .map(|c| {
            c.parents
                .iter()
                .map(|p| hash_to_row.get(p).copied())
                .collect()
        })
        .collect();

    let mut merge_infos: Vec<Option<MergeInfo>> = vec![None; n];
    for i in 0..n {
        if raw[i].parents.len() < 2 {
            continue;
        }
        let p0_hash = raw[i].parents[0].clone();
        let p1_hash = raw[i].parents[1].clone();
        let p0_row = parent_rows_all[i][0];
        let p1_row = parent_rows_all[i][1];

        let (parsed_src, parsed_tgt) = parse_merge_subject(&raw[i].subject);
        let target_label = parsed_tgt
            .or_else(|| branch_hints[i].clone())
            .or_else(|| p0_row.and_then(|r| branch_hints[r].clone()))
            .unwrap_or_else(|| p0_hash.chars().take(7).collect());
        let source_label = parsed_src
            .or_else(|| p1_row.and_then(|r| primary_ref_branch_name(&parsed_refs[r])))
            .or_else(|| p1_row.and_then(|r| branch_hints[r].clone()))
            .unwrap_or_else(|| p1_hash.chars().take(7).collect());

        // Compute commits uniquely brought in by `p1` (reachable from p1, not from p0).
        let merged_rows = match (p0_row, p1_row) {
            (Some(r0), Some(r1)) => compute_exclusive_ancestors(&parent_rows_all, r1, r0, 250),
            (None, Some(r1)) => vec![r1],
            _ => Vec::new(),
        };

        // Tag those merged commits with `source_label` so they inherit clear branch identity!
        for &mr in &merged_rows {
            if branch_hints[mr].is_none() && !spine_set.contains(&mr) {
                branch_hints[mr] = Some(source_label.clone());
            }
        }
        if branch_hints[i].is_none() {
            branch_hints[i] = Some(target_label.clone());
        }

        merge_infos[i] = Some(MergeInfo {
            source_label,
            target_label,
            source_hash: p1_hash,
            target_hash: p0_hash,
            merged_commit_count: merged_rows.len(),
            merged_rows,
        });
    }

    // Propagate remaining branch hints down first-parent chains for unmerged feature branches.
    for i in 0..n {
        if let Some(hint) = branch_hints[i].clone() {
            if let Some(Some(p0)) = parent_rows_all[i].first() {
                if branch_hints[*p0].is_none() && !spine_set.contains(p0) {
                    branch_hints[*p0] = Some(hint);
                }
            }
        }
    }

    // 3. Main lane & edge layout pass!
    let mut slots: Vec<Option<ActiveTrack>> = Vec::new();
    let mut rows: Vec<GraphRow> = Vec::with_capacity(n);
    let mut max_lanes: usize = 1;
    let mut next_fallback_color: usize = 0;

    // Reserve slot 0 if any mainline spine commits exist in this layout.
    let has_spine = !spine_set.is_empty();
    if has_spine {
        slots.push(None);
    }

    for i in 0..n {
        let c = &raw[i];
        let is_mainline = spine_set.contains(&i);
        let p_rows = &parent_rows_all[i];

        // Determine which lane this commit sits on.
        let matching_lanes: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                s.as_ref()
                    .filter(|t| t.expected_hash == c.hash)
                    .map(|_| idx)
            })
            .collect();

        let (lane, color_idx, track_label) = if is_mainline {
            if slots.is_empty() {
                slots.push(None);
            }
            let lbl = branch_hints[i].clone().or_else(|| mainline_label.clone());
            (0usize, 0usize, lbl)
        } else if let Some(&first_match) = matching_lanes.first() {
            let track = slots[first_match].as_ref().expect("matched slot exists");
            let lbl = branch_hints[i]
                .clone()
                .or_else(|| track.branch_label.clone());
            (first_match, track.color_idx, lbl)
        } else {
            // New branch tip: pick first free slot >= 1 (keeping slot 0 for spine if active).
            let min_slot = usize::from(has_spine);
            let chosen = slots
                .iter()
                .enumerate()
                .skip(min_slot)
                .find_map(|(idx, s)| s.is_none().then_some(idx))
                .unwrap_or_else(|| {
                    slots.push(None);
                    slots.len() - 1
                });
            let left_col = chosen
                .checked_sub(1)
                .and_then(|l| slots.get(l).and_then(|s| s.as_ref()).map(|t| t.color_idx));
            let right_col = slots
                .get(chosen + 1)
                .and_then(|s| s.as_ref())
                .map(|t| t.color_idx);
            next_fallback_color += 1;
            let lbl = branch_hints[i].clone();
            let col = stable_branch_color(lbl.as_deref(), left_col, right_col, next_fallback_color);
            (chosen, col, lbl)
        };

        // Build `edges_in` (from top of row `y_top` to center `y_mid`):
        let mut edges_in: Vec<GraphEdge> = Vec::new();
        for (s_idx, slot) in slots.iter().enumerate() {
            let Some(track) = slot else { continue };
            if track.expected_hash == c.hash {
                if s_idx == lane {
                    edges_in.push(GraphEdge {
                        from_lane: s_idx,
                        to_lane: lane,
                        color_idx: track.color_idx,
                        kind: EdgeKind::Straight,
                        target_row: Some(i),
                    });
                } else {
                    // Another rail converges into this commit (fork point!).
                    edges_in.push(GraphEdge {
                        from_lane: s_idx,
                        to_lane: lane,
                        color_idx: track.color_idx,
                        kind: EdgeKind::Converge,
                        target_row: Some(i),
                    });
                }
            } else if s_idx != lane {
                // Pass-through rail in upper half of row.
                let target_row = hash_to_row.get(&track.expected_hash).copied();
                edges_in.push(GraphEdge {
                    from_lane: s_idx,
                    to_lane: s_idx,
                    color_idx: track.color_idx,
                    kind: EdgeKind::Straight,
                    target_row,
                });
            }
        }

        // Clear all slots that were waiting for `c.hash` (they all arrived here).
        for slot in slots.iter_mut() {
            if slot.as_ref().is_some_and(|t| t.expected_hash == c.hash) {
                *slot = None;
            }
        }

        // Build `edges_out` (from center `y_mid` to bottom of row `y_bot`):
        // First emit straight pass-through edges for rails that continue untouched across this row.
        let mut edges_out: Vec<GraphEdge> = Vec::new();
        for (s_idx, slot) in slots.iter().enumerate() {
            let Some(track) = slot else { continue };
            if s_idx != lane {
                let target_row = hash_to_row.get(&track.expected_hash).copied();
                edges_out.push(GraphEdge {
                    from_lane: s_idx,
                    to_lane: s_idx,
                    color_idx: track.color_idx,
                    kind: EdgeKind::Straight,
                    target_row,
                });
            }
        }

        let mut has_truncated_parent = false;

        // First parent `p0`
        if let Some(p0_hash) = c.parents.first() {
            if let Some(p0_row) = p_rows[0] {
                let p0_is_spine = spine_set.contains(&p0_row);
                // Check if another slot is already expecting `p0_hash`.
                let existing_slot = slots
                    .iter()
                    .position(|s| s.as_ref().is_some_and(|t| t.expected_hash == *p0_hash));

                if p0_is_spine && lane == 0 {
                    slots[0] = Some(ActiveTrack {
                        expected_hash: p0_hash.clone(),
                        color_idx: 0,
                        branch_label: mainline_label.clone(),
                    });
                    edges_out.push(GraphEdge {
                        from_lane: 0,
                        to_lane: 0,
                        color_idx: 0,
                        kind: EdgeKind::Straight,
                        target_row: Some(p0_row),
                    });
                } else if p0_is_spine && lane != 0 {
                    // Side branch curves directly back onto mainline lane 0!
                    if slots[0].is_none() {
                        slots[0] = Some(ActiveTrack {
                            expected_hash: p0_hash.clone(),
                            color_idx: 0,
                            branch_label: mainline_label.clone(),
                        });
                    }
                    edges_out.push(GraphEdge {
                        from_lane: lane,
                        to_lane: 0,
                        color_idx,
                        kind: EdgeKind::BranchOut,
                        target_row: Some(p0_row),
                    });
                } else if let Some(target_lane) = existing_slot {
                    edges_out.push(GraphEdge {
                        from_lane: lane,
                        to_lane: target_lane,
                        color_idx,
                        kind: EdgeKind::BranchOut,
                        target_row: Some(p0_row),
                    });
                } else {
                    if lane >= slots.len() {
                        slots.resize(lane + 1, None);
                    }
                    slots[lane] = Some(ActiveTrack {
                        expected_hash: p0_hash.clone(),
                        color_idx,
                        branch_label: track_label.clone().or_else(|| branch_hints[p0_row].clone()),
                    });
                    edges_out.push(GraphEdge {
                        from_lane: lane,
                        to_lane: lane,
                        color_idx,
                        kind: EdgeKind::Straight,
                        target_row: Some(p0_row),
                    });
                }
            } else {
                has_truncated_parent = true;
            }
        }

        // Additional parents `p1, p2, ...` (merge parents!)
        for (k, pm_hash) in c.parents.iter().enumerate().skip(1) {
            let Some(pm_row) = p_rows[k] else {
                has_truncated_parent = true;
                continue;
            };
            let existing_slot = slots
                .iter()
                .position(|s| s.as_ref().is_some_and(|t| t.expected_hash == *pm_hash));

            if let Some(target_lane) = existing_slot {
                let col = slots[target_lane]
                    .as_ref()
                    .map(|t| t.color_idx)
                    .unwrap_or(color_idx);
                edges_out.push(GraphEdge {
                    from_lane: lane,
                    to_lane: target_lane,
                    color_idx: col,
                    kind: EdgeKind::MergeIn,
                    target_row: Some(pm_row),
                });
            } else {
                let min_slot = if spine_set.contains(&pm_row) {
                    0
                } else {
                    usize::from(has_spine)
                };
                // Prefer slot immediately to the right of `lane` for tidy short merge arcs!
                let preferred = (lane + 1).max(min_slot);
                let target_lane = if preferred < slots.len() && slots[preferred].is_none() {
                    preferred
                } else if let Some(free) = slots
                    .iter()
                    .enumerate()
                    .skip(min_slot)
                    .find_map(|(idx, s)| (idx != lane && s.is_none()).then_some(idx))
                {
                    free
                } else {
                    slots.push(None);
                    slots.len() - 1
                };
                let src_label = if k == 1 {
                    merge_infos[i]
                        .as_ref()
                        .map(|m| m.source_label.clone())
                        .or_else(|| branch_hints[pm_row].clone())
                } else {
                    branch_hints[pm_row].clone()
                };
                let left_col = target_lane
                    .checked_sub(1)
                    .and_then(|l| slots.get(l).and_then(|s| s.as_ref()).map(|t| t.color_idx));
                let right_col = slots
                    .get(target_lane + 1)
                    .and_then(|s| s.as_ref())
                    .map(|t| t.color_idx);
                next_fallback_color += 1;
                let pm_color = if spine_set.contains(&pm_row) && target_lane == 0 {
                    0
                } else {
                    stable_branch_color(
                        src_label.as_deref(),
                        left_col.or(Some(color_idx)),
                        right_col,
                        next_fallback_color,
                    )
                };
                slots[target_lane] = Some(ActiveTrack {
                    expected_hash: pm_hash.clone(),
                    color_idx: pm_color,
                    branch_label: src_label,
                });
                edges_out.push(GraphEdge {
                    from_lane: lane,
                    to_lane: target_lane,
                    color_idx: pm_color,
                    kind: EdgeKind::MergeIn,
                    target_row: Some(pm_row),
                });
            }
        }

        // Trim trailing empty slots to keep graph width compact.
        while slots.len() > usize::from(has_spine) && slots.last().is_some_and(Option::is_none) {
            slots.pop();
        }

        let row_max = slots.len().max(lane + 1).max(
            edges_in
                .iter()
                .chain(edges_out.iter())
                .map(|e| e.from_lane.max(e.to_lane) + 1)
                .max()
                .unwrap_or(1),
        );
        max_lanes = max_lanes.max(row_max);

        let active_lanes: Vec<LaneSlot> = slots
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                s.as_ref().map(|t| LaneSlot {
                    lane: idx,
                    color_idx: t.color_idx,
                    branch_label: t.branch_label.clone(),
                })
            })
            .collect();

        rows.push(GraphRow {
            row_index: i,
            hash: c.hash.clone(),
            short_hash: c.short_hash.clone(),
            parents: c.parents.clone(),
            parent_rows: p_rows.clone(),
            refs: parsed_refs[i].clone(),
            raw_refs: c.raw_refs.clone(),
            author: c.author.clone(),
            author_email: c.author_email.clone(),
            date: c.date.clone(),
            timestamp: c.timestamp,
            subject: c.subject.clone(),
            is_head: is_head_flags[i],
            is_merge: c.parents.len() >= 2,
            is_mainline,
            branch_hint: track_label.or_else(|| branch_hints[i].clone()),
            merge_info: merge_infos[i].clone(),
            lane,
            color_idx,
            edges_in,
            edges_out,
            active_lanes,
            has_truncated_parent,
        });
    }

    GraphLayout {
        rows,
        max_lanes,
        head_row,
        mainline_label,
        hash_to_row,
    }
}

/// Computes rows reachable from `source_row` that are NOT reachable from `target_row`.
fn compute_exclusive_ancestors(
    parent_rows: &[Vec<Option<usize>>],
    source_row: usize,
    target_row: usize,
    budget: usize,
) -> Vec<usize> {
    let mut target_anc: HashSet<usize> = HashSet::new();
    let mut q = VecDeque::new();
    q.push_back(target_row);
    target_anc.insert(target_row);
    let mut t_budget = budget * 2;
    while let Some(u) = q.pop_front() {
        if t_budget == 0 {
            break;
        }
        if let Some(ps) = parent_rows.get(u) {
            for &p in ps.iter().flatten() {
                if target_anc.insert(p) {
                    t_budget = t_budget.saturating_sub(1);
                    q.push_back(p);
                }
            }
        }
    }

    let mut exclusive = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut sq = VecDeque::new();
    if !target_anc.contains(&source_row) {
        sq.push_back(source_row);
        seen.insert(source_row);
    }
    while let Some(u) = sq.pop_front() {
        exclusive.push(u);
        if exclusive.len() >= budget {
            break;
        }
        if let Some(ps) = parent_rows.get(u) {
            for &p in ps.iter().flatten() {
                if !target_anc.contains(&p) && seen.insert(p) {
                    sq.push_back(p);
                }
            }
        }
    }
    exclusive.sort_unstable();
    exclusive
}

/// Assigns compact visual column lanes to commits in topological order for UI graph rendering.
fn assign_graph_lanes(nodes: &mut [CommitGraphNode]) {
    let mut active_lanes: Vec<Option<String>> = Vec::new();

    for node in nodes.iter_mut() {
        let lane = if let Some(pos) = active_lanes
            .iter()
            .position(|slot| slot.as_deref() == Some(node.hash.as_str()))
        {
            pos
        } else if let Some(empty) = active_lanes.iter().position(Option::is_none) {
            active_lanes[empty] = Some(node.hash.clone());
            empty
        } else {
            active_lanes.push(Some(node.hash.clone()));
            active_lanes.len() - 1
        };

        node.lane = lane;

        for (idx, slot) in active_lanes.iter_mut().enumerate() {
            if idx != lane && slot.as_deref() == Some(node.hash.as_str()) {
                *slot = None;
            }
        }

        active_lanes[lane] = node.parents.first().cloned();
        for parent in node.parents.iter().skip(1) {
            if active_lanes
                .iter()
                .any(|slot| slot.as_deref() == Some(parent.as_str()))
            {
                continue;
            }
            if let Some(empty) = active_lanes.iter().position(Option::is_none) {
                active_lanes[empty] = Some(parent.clone());
            } else {
                active_lanes.push(Some(parent.clone()));
            }
        }
    }
}

/// Action assigned to a commit in an interactive rebase plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseAction {
    Pick,
    Reword,
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Reword => "reword",
            Self::Edit => "edit",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }
}

/// One commit row inside an interactive rebase plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseStep {
    pub action: RebaseAction,
    pub commit_short: String,
    pub subject: String,
    /// New full commit message for a `reword` step (ignored for other actions).
    #[serde(default)]
    pub new_message: Option<String>,
}

/// Editable interactive rebase sequence ready to render into a Git rebase todo file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveRebasePlan {
    pub onto: String,
    pub steps: Vec<RebaseStep>,
}

impl InteractiveRebasePlan {
    pub fn new(onto: impl Into<String>, steps: Vec<RebaseStep>) -> Self {
        Self {
            onto: onto.into(),
            steps,
        }
    }

    /// Reorders a commit step via drag-and-drop index movement.
    pub fn reorder(&mut self, from_idx: usize, to_idx: usize) -> Result<(), VcsError> {
        if from_idx >= self.steps.len() || to_idx >= self.steps.len() {
            return Err(VcsError::InvalidRebasePlan(format!(
                "reorder indices ({from_idx} -> {to_idx}) out of bounds for {} steps",
                self.steps.len()
            )));
        }
        let step = self.steps.remove(from_idx);
        self.steps.insert(to_idx, step);
        Ok(())
    }

    /// Changes the rebase action of the commit at `idx`.
    pub fn set_action(&mut self, idx: usize, action: RebaseAction) -> Result<(), VcsError> {
        let step = self.steps.get_mut(idx).ok_or_else(|| {
            VcsError::InvalidRebasePlan(format!("step index {idx} out of bounds"))
        })?;
        step.action = action;
        Ok(())
    }

    /// Validates that the plan has no leading `squash`/`fixup` without a preceding commit.
    pub fn validate(&self) -> Result<(), VcsError> {
        if let Some(first_active) = self.steps.iter().find(|s| s.action != RebaseAction::Drop) {
            if matches!(
                first_active.action,
                RebaseAction::Squash | RebaseAction::Fixup
            ) {
                return Err(VcsError::InvalidRebasePlan(
                    "first non-dropped commit cannot be squash or fixup".into(),
                ));
            }
        }
        Ok(())
    }

    /// Renders standard `git rebase -i` todo file lines.
    pub fn render_todo(&self) -> String {
        let mut out = String::new();
        for step in &self.steps {
            out.push_str(step.action.keyword());
            out.push(' ');
            out.push_str(&step.commit_short);
            if !step.subject.is_empty() {
                out.push(' ');
                out.push_str(&step.subject);
            }
            out.push('\n');
        }
        out
    }
}
