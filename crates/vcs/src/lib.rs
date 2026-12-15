//! Git VCS integration for GLCode.
//!
//! Uses lightweight repository queries combined with the system `git` CLI for
//! mutating operations so repository hooks, GPG/SSH commit signing, and user
//! gitconfig are faithfully respected.

pub mod blame;
pub mod conflict;
pub mod diff;
pub mod log;
pub mod repo;
pub mod worktree;

use thiserror::Error;

pub use blame::{parse_blame_porcelain, BlameLine};
pub use conflict::{
    parse_conflict_markers, three_way_auto_merge, three_way_auto_merge_with_labels,
    AutoMergeResult, ConflictRegion, ConflictSegment, ParsedConflictFile, ResolutionChoice,
};
pub use diff::{
    build_partial_stage_patch, compute_gutter_changes, find_gutter_change, parse_unified_diff,
    Changelist, ChangelistManager, DiffHunk, DiffLine, DiffLineKind, FileDiff, GutterChangeKind,
    GutterDiffHunk,
};
pub use log::{
    parse_commit_refs, parse_merge_subject, CommitGraphNode, CommitRef, EdgeKind, GraphEdge,
    GraphLayout, GraphRow, InteractiveRebasePlan, LaneSlot, LineageHighlight, LogFilter, MergeInfo,
    RebaseAction, RebaseStep, RefKind,
};
pub use repo::{
    BranchDetail, BranchInfo, CommitDetail, CommitFileChange, CommitOptions, CommitSignMode,
    FileHistoryEntry, FileStatus, FileStatusKind, GitRepo, MergeOptions, PullOptions, PushOptions,
    RemoteInfo, RemoteOpResult, RepoOpState, ResetMode, StashEntry, TagInfo,
};
pub use worktree::{parse_worktree_porcelain, WorktreeInfo};

/// Errors returned by Git VCS queries, diff/patch generation, or CLI mutations.
#[derive(Debug, Error)]
pub enum VcsError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("not a git repository: {0}")]
    NotARepository(String),

    #[error("git command `{command}` failed (exit {code:?}): {stderr}")]
    GitCommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },

    #[error("invalid patch or hunk selection: {0}")]
    InvalidPatch(String),

    #[error("conflict resolution error: {0}")]
    ConflictResolution(String),

    #[error("invalid rebase plan: {0}")]
    InvalidRebasePlan(String),

    #[error("invalid revision `{0}`: a revision cannot start with `-`")]
    InvalidRevision(String),

    #[error("changelist error: {0}")]
    Changelist(String),
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
