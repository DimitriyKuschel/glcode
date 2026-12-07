//! Git worktree management (used to isolate parallel AI agent sessions).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::repo::GitRepo;
use crate::VcsError;

/// Metadata for a Git worktree parsed from `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub prunable: Option<String>,
}

/// Parses `git worktree list --porcelain` blocks into structured `WorktreeInfo` records.
pub fn parse_worktree_porcelain(output: &str) -> Vec<WorktreeInfo> {
    let mut worktrees = Vec::new();
    let mut current: Option<WorktreeInfo> = None;

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some(wt) = current.take() {
                worktrees.push(wt);
            }
            continue;
        }
        if let Some(path) = trimmed.strip_prefix("worktree ") {
            if let Some(wt) = current.take() {
                worktrees.push(wt);
            }
            current = Some(WorktreeInfo {
                path: PathBuf::from(path),
                head: None,
                branch: None,
                is_bare: false,
                is_detached: false,
                is_locked: false,
                prunable: None,
            });
        } else if let Some(ref mut wt) = current {
            if let Some(head) = trimmed.strip_prefix("HEAD ") {
                wt.head = Some(head.to_string());
            } else if let Some(branch) = trimmed.strip_prefix("branch ") {
                let short = branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string();
                wt.branch = Some(short);
            } else if trimmed == "bare" {
                wt.is_bare = true;
            } else if trimmed == "detached" {
                wt.is_detached = true;
            } else if trimmed == "locked" || trimmed.starts_with("locked ") {
                wt.is_locked = true;
            } else if let Some(reason) = trimmed.strip_prefix("prunable") {
                wt.prunable = Some(reason.trim().to_string());
            }
        }
    }

    if let Some(wt) = current.take() {
        worktrees.push(wt);
    }
    worktrees
}

impl GitRepo {
    /// Lists all worktrees linked to this repository.
    pub fn list_worktrees(&self) -> Result<Vec<WorktreeInfo>, VcsError> {
        let out = self.run_git(&["worktree", "list", "--porcelain"])?;
        Ok(parse_worktree_porcelain(&out))
    }

    /// Creates a new worktree at `path` checked out to `branch` (creating the branch if `create_branch`).
    pub fn add_worktree(
        &self,
        path: &Path,
        branch: &str,
        create_branch: bool,
    ) -> Result<WorktreeInfo, VcsError> {
        let path_str = path.to_string_lossy().into_owned();
        if create_branch {
            self.run_git(&["worktree", "add", "-b", branch, &path_str])?;
        } else {
            self.run_git(&["worktree", "add", &path_str, branch])?;
        }

        let canonical_target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let list = self.list_worktrees()?;
        list.into_iter()
            .find(|wt| {
                let wt_canon = std::fs::canonicalize(&wt.path).unwrap_or_else(|_| wt.path.clone());
                wt_canon == canonical_target
            })
            .ok_or_else(|| VcsError::GitCommandFailed {
                command: format!("git worktree add {path_str}"),
                code: None,
                stderr: "worktree created but not found in `git worktree list`".into(),
            })
    }

    /// Removes a linked worktree (`--force` if `force` is true).
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<(), VcsError> {
        let path_str = path.to_string_lossy().into_owned();
        if force {
            self.run_git(&["worktree", "remove", "--force", &path_str])?;
        } else {
            self.run_git(&["worktree", "remove", &path_str])?;
        }
        Ok(())
    }
}
