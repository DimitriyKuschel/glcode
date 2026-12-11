//! Repository handle and Git operations using fast queries plus system `git` CLI
//! for mutating commands.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::VcsError;

/// Base `git` invocation used for every command GLCode runs.
///
/// The GUI can neither answer prompts nor parse translated messages, so the command is
/// non-interactive and locale independent:
/// - stdin is closed and `GIT_TERMINAL_PROMPT=0` makes HTTPS credential prompts fail fast
///   instead of hanging the IDE;
/// - `GIT_EDITOR=true` / `GIT_MERGE_AUTOEDIT=no` accept default messages for
///   `merge/rebase/cherry-pick --continue` instead of launching `$EDITOR`;
/// - `LC_ALL=C` keeps stderr in English so error classification works on localized systems.
pub(crate) fn git_command(dir: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    // Raw UTF-8 paths in all output (`"\320\277.go"` octal escapes otherwise).
    cmd.args(["-c", "core.quotePath=false"]);
    cmd.stdin(Stdio::null())
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no");
    cmd
}

/// Checks a revision passed to `git checkout` or `git reset`, followed by `--`.
///
/// Those commands get no `--end-of-options`: git before 2.44 kept the marker among their
/// arguments, so `checkout --end-of-options <rev> --` failed with "only one reference expected"
/// and `reset` failed too. Without the marker a revision that starts with `-` would be parsed
/// as an option, so it is refused; branch and tag names cannot start with `-` and commit ids
/// never do.
fn revision_arg(rev: &str) -> Result<&str, VcsError> {
    if rev.starts_with('-') {
        return Err(VcsError::InvalidRevision(rev.to_string()));
    }
    Ok(rev)
}

/// Extra environment for network operations. When the IDE was started from a terminal, ssh
/// would ask for a passphrase or host-key confirmation on that terminal and the GUI would hang;
/// in that case ssh runs in batch mode (unless the user configured their own ssh command).
fn apply_network_env(cmd: &mut Command, dir: Option<&Path>) {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal()
        || std::env::var_os("GIT_SSH_COMMAND").is_some()
        || std::env::var_os("GIT_SSH").is_some()
    {
        return;
    }
    let configured = git_command(dir)
        .args(["config", "--get", "core.sshCommand"])
        .output()
        .map(|o| o.status.success() && !o.stdout.trim_ascii().is_empty())
        .unwrap_or(false);
    if !configured {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
}

/// Classification of a file's index or working-tree status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileStatusKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    Untracked,
    Conflicted,
    TypeChanged,
}

/// Per-file status entry parsed from `git status --porcelain=v1 -z`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStatus {
    pub path: String,
    pub orig_path: Option<String>,
    pub index_status: Option<FileStatusKind>,
    pub worktree_status: Option<FileStatusKind>,
    pub is_staged: bool,
    pub is_unstaged: bool,
    pub is_untracked: bool,
    pub is_conflicted: bool,
}

/// Local or remote branch metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub commit_short: String,
    pub upstream: Option<String>,
}

/// Entry from `git stash list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    pub index: usize,
    pub reference: String,
    pub message: String,
}

/// Commit signing configuration supporting GPG and SSH keys.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CommitSignMode {
    #[default]
    None,
    /// Use the repository/user default signing configuration (`git commit -S`).
    DefaultKey,
    /// Sign using a specific GPG key id (`git commit -S<key_id>`).
    GpgKey(String),
    /// Sign using an SSH key (`git -c gpg.format=ssh -c user.signingkey=<key> commit -S`).
    SshKey(String),
}

/// Parameters for `GitRepo::commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitOptions {
    pub message: String,
    pub amend: bool,
    pub sign_gpg_or_ssh: CommitSignMode,
}

impl CommitOptions {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            amend: false,
            sign_gpg_or_ssh: CommitSignMode::None,
        }
    }
}

/// Output captured from a remote operation (`push`, `pull`, `fetch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteOpResult {
    pub operation: String,
    pub stdout: String,
    pub stderr: String,
}

/// Detailed branch metadata including ahead/behind tracking counts and last commit info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchDetail {
    pub name: String,
    pub full_ref: String,
    pub remote_name: Option<String>,
    pub is_current: bool,
    pub is_remote: bool,
    pub commit_hash: String,
    pub commit_short: String,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub upstream_gone: bool,
    pub committer_unix: i64,
    pub subject: String,
}

/// Git tag metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
    pub commit_hash: String,
    pub commit_short: String,
    pub date: String,
    pub message: String,
}

/// Configured Git remote metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteInfo {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

/// Active multi-step repository operation state (merge, rebase, cherry-pick, revert).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepoOpState {
    Clean,
    Merging,
    Rebasing,
    CherryPicking,
    Reverting,
}

/// Mode for `git reset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

impl ResetMode {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }
}

/// Options for `GitRepo::merge_with_options`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOptions {
    pub no_ff: bool,
    pub squash: bool,
    pub no_commit: bool,
    pub message: Option<String>,
}

/// Options for `GitRepo::push_with_options`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushOptions {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub set_upstream: bool,
    pub force_with_lease: bool,
    pub tags: bool,
}

/// Options for `GitRepo::pull_with_options`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullOptions {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub rebase: bool,
    pub ff_only: bool,
    pub autostash: bool,
}

/// File entry changed in a commit, diff range, or stash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFileChange {
    pub status: FileStatusKind,
    pub path: String,
    pub orig_path: Option<String>,
    pub additions: Option<usize>,
    pub deletions: Option<usize>,
}

/// Full commit metadata and changed file list for commit inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub refs: Vec<String>,
    pub author: String,
    pub author_email: String,
    pub date: String,
    pub committer: String,
    pub subject: String,
    pub body: String,
    pub files: Vec<CommitFileChange>,
}

/// Commit history record for a file or selected line range (`git log -L`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHistoryEntry {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub patch: Option<String>,
}

/// Handle to a Git repository (or linked worktree) rooted at `root`.
#[derive(Debug, Clone)]
pub struct GitRepo {
    root: PathBuf,
}

impl GitRepo {
    /// Opens an existing Git repository containing `path` (resolving its top-level directory).
    /// Uses a zero-subprocess `.git` ancestor walk fast-path for standard repositories, falling
    /// back to `git rev-parse --show-toplevel` for linked worktrees or unusual setups.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, VcsError> {
        let p = path.as_ref();
        if !p.exists() {
            return Err(VcsError::NotARepository(p.display().to_string()));
        }
        let dir = if p.is_file() {
            p.parent().unwrap_or(p)
        } else {
            p
        };
        // Plain form on Windows: the root is passed to `git` in arguments (rebase scripts,
        // worktree paths), and git cannot open `\\?\C:\...` verbatim paths.
        let canonical =
            glcode_common::paths::canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut cur: Option<&Path> = Some(&canonical);
        while let Some(c) = cur {
            let dot_git = c.join(".git");
            if let Ok(meta) = fs::metadata(&dot_git) {
                if meta.is_dir() && dot_git.join("HEAD").is_file() {
                    return Ok(Self {
                        root: c.to_path_buf(),
                    });
                }
                if meta.is_file() {
                    // Linked worktree / submodule `.git` file: delegate to `git rev-parse`.
                    break;
                }
            }
            cur = c.parent();
        }
        let out = git_command(Some(dir))
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        if !out.status.success() {
            return Err(VcsError::NotARepository(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        let root_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(Self {
            root: PathBuf::from(root_str),
        })
    }

    /// Returns the resolved repository top-level directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Runs a `git` command in `self.root` and returns UTF-8 stdout on success.
    pub fn run_git(&self, args: &[&str]) -> Result<String, VcsError> {
        let out = git_command(Some(&self.root)).args(args).output()?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs a `git` command returning raw stdout bytes.
    pub(crate) fn run_git_bytes(&self, args: &[&str]) -> Result<Vec<u8>, VcsError> {
        let out = git_command(Some(&self.root)).args(args).output()?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(out.stdout)
    }

    /// Runs a `git` command with bytes piped to stdin (e.g. `git apply --cached`).
    pub fn run_git_with_stdin(
        &self,
        args: &[&str],
        stdin_bytes: &[u8],
    ) -> Result<String, VcsError> {
        let mut child = git_command(Some(&self.root))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes)?;
        }

        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Returns working-tree and staging-area status entries.
    pub fn status(&self) -> Result<Vec<FileStatus>, VcsError> {
        let raw = self.run_git_bytes(&["status", "--porcelain=v1", "-z", "-uall"])?;
        Ok(parse_porcelain_status(&raw))
    }

    /// Returns the current branch name, or short HEAD commit hash if detached.
    ///
    /// Fast path reads `.git/HEAD` directly before falling back to `git`.
    pub fn current_branch(&self) -> Result<String, VcsError> {
        let dot_git = self.root.join(".git");
        if let Some(head_content) = read_head_fast(&dot_git) {
            let trimmed = head_content.trim();
            if let Some(ref_path) = trimmed.strip_prefix("ref: ") {
                if let Some(branch) = ref_path.strip_prefix("refs/heads/") {
                    return Ok(branch.to_string());
                }
                return Ok(ref_path.to_string());
            }
            if trimmed.len() >= 7 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                return Ok(trimmed[..7].to_string());
            }
        }

        if let Ok(branch) = self.run_git(&["symbolic-ref", "--short", "HEAD"]) {
            let b = branch.trim();
            if !b.is_empty() {
                return Ok(b.to_string());
            }
        }
        let sha = self.run_git(&["rev-parse", "--short", "HEAD"])?;
        Ok(sha.trim().to_string())
    }

    /// Lists local branches (and optionally remote-tracking branches).
    pub fn branches(&self, include_remote: bool) -> Result<Vec<BranchInfo>, VcsError> {
        let fmt =
            "%(HEAD)\x1f%(refname:short)\x1f%(objectname:short)\x1f%(upstream:short)\x1f%(refname)";
        let mut args = vec!["branch", "--format", fmt];
        if include_remote {
            args.push("-a");
        }
        let out = self.run_git(&args)?;
        let mut result = Vec::new();
        for line in out.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 5 {
                continue;
            }
            let is_current = parts[0].trim() == "*";
            let name = parts[1].to_string();
            let commit_short = parts[2].to_string();
            let upstream = if parts[3].is_empty() {
                None
            } else {
                Some(parts[3].to_string())
            };
            let is_remote = parts[4].starts_with("refs/remotes/");
            result.push(BranchInfo {
                name,
                is_current,
                is_remote,
                commit_short,
                upstream,
            });
        }
        Ok(result)
    }

    /// Creates a new branch at `start_point` (or HEAD if `None`).
    pub fn create_branch(&self, name: &str, start_point: Option<&str>) -> Result<(), VcsError> {
        let mut args = vec!["branch", "--end-of-options", name];
        if let Some(sp) = start_point {
            args.push(sp);
        }
        self.run_git(&args)?;
        Ok(())
    }

    /// Checks out a branch, tag, or commit.
    pub fn checkout(&self, target: &str) -> Result<(), VcsError> {
        // The trailing `--` keeps `target` from being read as a pathspec (`.` would otherwise
        // discard local changes).
        self.run_git(&["checkout", revision_arg(target)?, "--"])?;
        Ok(())
    }

    /// Merges `branch` into the current branch.
    pub fn merge(&self, branch: &str) -> Result<String, VcsError> {
        self.run_git(&["merge", "--end-of-options", branch])
    }

    /// Rebases the current branch onto `upstream`.
    pub fn rebase(&self, upstream: &str) -> Result<String, VcsError> {
        self.run_git(&["rebase", "--end-of-options", upstream])
    }

    /// Cherry-picks a commit onto the current branch.
    pub fn cherry_pick(&self, commit: &str) -> Result<String, VcsError> {
        self.run_git(&["cherry-pick", "--end-of-options", commit])
    }

    /// Saves working-tree changes onto the stash stack.
    pub fn stash_push(
        &self,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<String, VcsError> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("-u");
        }
        if let Some(msg) = message {
            args.push("-m");
            args.push(msg);
        }
        self.run_git(&args)
    }

    /// Pops a stash entry (top entry when `index` is `None`).
    pub fn stash_pop(&self, index: Option<usize>) -> Result<String, VcsError> {
        if let Some(idx) = index {
            let spec = format!("stash@{{{idx}}}");
            self.run_git(&["stash", "pop", &spec])
        } else {
            self.run_git(&["stash", "pop"])
        }
    }

    /// Lists all stash entries.
    pub fn stash_list(&self) -> Result<Vec<StashEntry>, VcsError> {
        let out = self.run_git(&["stash", "list", "--format=%gd\x1f%gs"])?;
        let mut entries = Vec::new();
        for (idx, line) in out.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let (reference, message) = line.split_once('\x1f').unwrap_or((line, ""));
            entries.push(StashEntry {
                index: idx,
                reference: reference.to_string(),
                message: message.to_string(),
            });
        }
        Ok(entries)
    }

    /// Stages a file relative to repository root.
    pub fn stage_file(&self, rel_path: &str) -> Result<(), VcsError> {
        self.run_git(&["add", "--", rel_path])?;
        Ok(())
    }

    /// Unstages a file from the index (works both with existing commits and on an unborn HEAD).
    pub fn unstage_file(&self, rel_path: &str) -> Result<(), VcsError> {
        let has_head = self.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
        if has_head {
            self.run_git(&["reset", "HEAD", "--", rel_path])?;
        } else {
            self.run_git(&["rm", "--cached", "--", rel_path])?;
        }
        Ok(())
    }

    /// Creates a commit honoring hooks, amend, and GPG/SSH signing options.
    ///
    /// Returns the full commit hash of the newly created commit.
    pub fn commit(&self, opts: &CommitOptions) -> Result<String, VcsError> {
        let mut args: Vec<String> = Vec::new();
        match &opts.sign_gpg_or_ssh {
            CommitSignMode::None => {}
            CommitSignMode::DefaultKey => {}
            CommitSignMode::GpgKey(_) => {}
            CommitSignMode::SshKey(key_path) => {
                args.push("-c".into());
                args.push("gpg.format=ssh".into());
                args.push("-c".into());
                args.push(format!("user.signingkey={key_path}"));
            }
        }

        args.push("commit".into());
        if opts.amend {
            args.push("--amend".into());
        }
        match &opts.sign_gpg_or_ssh {
            CommitSignMode::None => {}
            CommitSignMode::DefaultKey | CommitSignMode::SshKey(_) => {
                args.push("-S".into());
            }
            CommitSignMode::GpgKey(key_id) => {
                args.push(format!("-S{key_id}"));
            }
        }
        args.push("-m".into());
        args.push(opts.message.clone());

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_git(&arg_refs)?;
        let hash = self.run_git(&["rev-parse", "HEAD"])?;
        Ok(hash.trim().to_string())
    }

    /// Executes `git push` against a remote/branch.
    pub fn push(
        &self,
        remote: Option<&str>,
        branch: Option<&str>,
    ) -> Result<RemoteOpResult, VcsError> {
        let mut args = vec!["push"];
        if let Some(r) = remote {
            args.push("--end-of-options");
            args.push(r);
            if let Some(b) = branch {
                args.push(b);
            }
        }
        self.run_remote_op("push", &args)
    }

    /// Executes `git pull` from a remote/branch.
    pub fn pull(
        &self,
        remote: Option<&str>,
        branch: Option<&str>,
    ) -> Result<RemoteOpResult, VcsError> {
        let mut args = vec!["pull"];
        if let Some(r) = remote {
            args.push("--end-of-options");
            args.push(r);
            if let Some(b) = branch {
                args.push(b);
            }
        }
        self.run_remote_op("pull", &args)
    }

    /// Executes `git fetch` from a remote (or `--all`).
    pub fn fetch(&self, remote: Option<&str>, prune: bool) -> Result<RemoteOpResult, VcsError> {
        let mut args = vec!["fetch"];
        if prune {
            args.push("--prune");
        }
        if let Some(r) = remote {
            args.push("--end-of-options");
            args.push(r);
        } else {
            args.push("--all");
        }
        self.run_remote_op("fetch", &args)
    }

    fn run_remote_op(&self, op: &str, args: &[&str]) -> Result<RemoteOpResult, VcsError> {
        let mut cmd = git_command(Some(&self.root));
        apply_network_env(&mut cmd, Some(&self.root));
        let out = cmd.args(args).output()?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(RemoteOpResult {
            operation: op.to_string(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Returns commit history for a single file (following renames).
    pub fn file_history(
        &self,
        rel_path: &str,
        limit: usize,
    ) -> Result<Vec<FileHistoryEntry>, VcsError> {
        let limit_str = limit.max(1).to_string();
        let out = self.run_git(&[
            "log",
            "--follow",
            "-n",
            &limit_str,
            "--format=%H\x1f%h\x1f%an\x1f%aI\x1f%s",
            "--",
            rel_path,
        ])?;
        let mut entries = Vec::new();
        for line in out.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 5 {
                continue;
            }
            entries.push(FileHistoryEntry {
                hash: parts[0].to_string(),
                short_hash: parts[1].to_string(),
                author: parts[2].to_string(),
                date: parts[3].to_string(),
                subject: parts[4].to_string(),
                patch: None,
            });
        }
        Ok(entries)
    }

    /// Returns evolution history for a 1-based inclusive line selection (`git log -L`).
    pub fn selection_history(
        &self,
        rel_path: &str,
        start_line: u32,
        end_line: u32,
    ) -> Result<Vec<FileHistoryEntry>, VcsError> {
        let range = format!(
            "{},{}:{}",
            start_line.max(1),
            end_line.max(start_line.max(1)),
            rel_path
        );
        let out = self.run_git(&[
            "log",
            "-L",
            &range,
            "--format=\x1e%H\x1f%h\x1f%an\x1f%aI\x1f%s\x1f",
        ])?;
        let mut entries = Vec::new();
        for record in out.split('\x1e') {
            if record.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = record.splitn(6, '\x1f').collect();
            if parts.len() < 5 {
                continue;
            }
            let patch = parts
                .get(5)
                .map(|p| p.trim_start_matches('\n').to_string())
                .filter(|p| !p.is_empty());
            entries.push(FileHistoryEntry {
                hash: parts[0].trim().to_string(),
                short_hash: parts[1].trim().to_string(),
                author: parts[2].trim().to_string(),
                date: parts[3].trim().to_string(),
                subject: parts[4].trim().to_string(),
                patch,
            });
        }
        Ok(entries)
    }

    /// Reads the `HEAD` blob contents of `rel_path` (useful for editor gutter diff markers).
    pub fn show_head_file(&self, rel_path: &str) -> Result<String, VcsError> {
        let spec = format!("HEAD:{rel_path}");
        self.run_git(&["show", &spec])
    }

    /// Returns the unified diff for `rel_path` (working tree vs index, or staged index vs HEAD).
    pub fn diff_file(&self, rel_path: &str, staged: bool) -> Result<String, VcsError> {
        if staged {
            self.run_git(&["diff", "--cached", "--", rel_path])
        } else {
            self.run_git(&["diff", "--", rel_path])
        }
    }

    /// Resolves the `.git` directory for this repository (following worktree `gitdir:` pointers).
    pub fn git_dir(&self) -> Option<PathBuf> {
        resolve_dot_git_dir(&self.root.join(".git"))
    }

    /// Returns the full 40-char SHA of `HEAD` (or error on an unborn branch).
    pub fn head_hash(&self) -> Result<String, VcsError> {
        let out = self.run_git(&["rev-parse", "HEAD"])?;
        Ok(out.trim().to_string())
    }

    /// Returns `true` when `HEAD` is detached (not pointing at a symbolic branch ref).
    pub fn is_detached_head(&self) -> bool {
        self.run_git(&["symbolic-ref", "-q", "HEAD"]).is_err()
    }

    /// Detects whether a merge, rebase, cherry-pick, or revert is currently in progress.
    pub fn repo_state(&self) -> RepoOpState {
        let Some(gd) = self.git_dir() else {
            return RepoOpState::Clean;
        };
        if gd.join("rebase-merge").exists() || gd.join("rebase-apply").exists() {
            RepoOpState::Rebasing
        } else if gd.join("MERGE_HEAD").exists() {
            RepoOpState::Merging
        } else if gd.join("CHERRY_PICK_HEAD").exists() {
            RepoOpState::CherryPicking
        } else if gd.join("REVERT_HEAD").exists() {
            RepoOpState::Reverting
        } else {
            RepoOpState::Clean
        }
    }

    /// Lists local (and optionally remote) branches with ahead/behind counts and latest commit info.
    pub fn branches_detailed(&self, include_remote: bool) -> Result<Vec<BranchDetail>, VcsError> {
        let fmt = "%(HEAD)\x1f%(refname)\x1f%(refname:short)\x1f%(objectname)\x1f%(objectname:short)\x1f%(upstream:short)\x1f%(upstream:track)\x1f%(committerdate:unix)\x1f%(subject)\x1f%(symref)";
        let mut args = vec![
            "for-each-ref",
            "--sort=-committerdate",
            "--format",
            fmt,
            "refs/heads",
        ];
        if include_remote {
            args.push("refs/remotes");
        }
        let out = self.run_git(&args)?;
        let mut list = Vec::new();
        for line in out.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 10 {
                continue;
            }
            // Skip symbolic aliases like `refs/remotes/origin/HEAD`.
            if !parts[9].trim().is_empty() {
                continue;
            }
            let is_current = parts[0].trim() == "*";
            let full_ref = parts[1].to_string();
            let name = parts[2].to_string();
            let is_remote = full_ref.starts_with("refs/remotes/");
            let remote_name = if is_remote {
                name.split_once('/').map(|(r, _)| r.to_string())
            } else {
                None
            };
            let upstream = if parts[5].is_empty() {
                None
            } else {
                Some(parts[5].to_string())
            };
            let (ahead, behind, upstream_gone) = parse_upstream_track(parts[6]);
            let committer_unix = parts[7].trim().parse::<i64>().unwrap_or(0);
            list.push(BranchDetail {
                name,
                full_ref,
                remote_name,
                is_current,
                is_remote,
                commit_hash: parts[3].to_string(),
                commit_short: parts[4].to_string(),
                upstream,
                ahead,
                behind,
                upstream_gone,
                committer_unix,
                subject: parts[8].to_string(),
            });
        }
        Ok(list)
    }

    /// Lists all tags sorted by creation date (newest first).
    pub fn tags(&self) -> Result<Vec<TagInfo>, VcsError> {
        let fmt = "%(refname:short)\x1f%(objectname)\x1f%(objectname:short)\x1f%(creatordate:iso-strict)\x1f%(subject)";
        let out = self.run_git(&[
            "for-each-ref",
            "--sort=-creatordate",
            "--format",
            fmt,
            "refs/tags",
        ])?;
        let mut tags = Vec::new();
        for line in out.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 5 {
                continue;
            }
            tags.push(TagInfo {
                name: parts[0].to_string(),
                commit_hash: parts[1].to_string(),
                commit_short: parts[2].to_string(),
                date: parts[3].to_string(),
                message: parts[4].to_string(),
            });
        }
        Ok(tags)
    }

    /// Lists configured remotes (`git remote -v`).
    pub fn remotes(&self) -> Result<Vec<RemoteInfo>, VcsError> {
        let out = self.run_git(&["remote", "-v"])?;
        let mut map: std::collections::BTreeMap<String, (String, String)> =
            std::collections::BTreeMap::new();
        for line in out.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut ws = trimmed.split_whitespace();
            let Some(name) = ws.next() else { continue };
            let Some(url) = ws.next() else { continue };
            let kind = ws.next().unwrap_or("");
            let entry = map
                .entry(name.to_string())
                .or_insert_with(|| (url.to_string(), url.to_string()));
            if kind.contains("fetch") {
                entry.0 = url.to_string();
            } else if kind.contains("push") {
                entry.1 = url.to_string();
            }
        }
        Ok(map
            .into_iter()
            .map(|(name, (fetch_url, push_url))| RemoteInfo {
                name,
                fetch_url,
                push_url,
            })
            .collect())
    }

    /// Adds a new remote (`git remote add <name> <url>`).
    pub fn add_remote(&self, name: &str, url: &str) -> Result<(), VcsError> {
        self.run_git(&["remote", "add", name, url])?;
        Ok(())
    }

    /// Updates an existing remote's URL (`git remote set-url <name> <url>`).
    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<(), VcsError> {
        self.run_git(&["remote", "set-url", name, url])?;
        Ok(())
    }

    /// Removes a remote (`git remote remove <name>`).
    pub fn remove_remote(&self, name: &str) -> Result<(), VcsError> {
        self.run_git(&["remote", "remove", name])?;
        Ok(())
    }

    /// Creates a new branch and immediately checks it out (`git checkout -b <name> [<start>]`).
    pub fn checkout_new_branch(
        &self,
        name: &str,
        start_point: Option<&str>,
    ) -> Result<(), VcsError> {
        let mut args = vec!["checkout", "-b", name];
        if let Some(sp) = start_point {
            args.extend([revision_arg(sp)?, "--"]);
        }
        self.run_git(&args)?;
        Ok(())
    }

    /// Checks out a remote-tracking branch as a new tracking local branch.
    pub fn checkout_remote_branch(
        &self,
        remote_branch: &str,
        local_name: Option<&str>,
    ) -> Result<(), VcsError> {
        let derived = local_name.map(str::to_string).unwrap_or_else(|| {
            remote_branch
                .split_once('/')
                .map(|(_, rest)| rest.to_string())
                .unwrap_or_else(|| remote_branch.to_string())
        });
        self.run_git(&[
            "checkout",
            "-b",
            &derived,
            "--track",
            revision_arg(remote_branch)?,
            "--",
        ])?;
        Ok(())
    }

    /// Deletes a local branch (`git branch -d` or `-D`).
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<String, VcsError> {
        let flag = if force { "-D" } else { "-d" };
        self.run_git(&["branch", flag, "--end-of-options", name])
    }

    /// Deletes a branch on a remote (`git push <remote> --delete <branch>`).
    pub fn delete_remote_branch(
        &self,
        remote: &str,
        branch: &str,
    ) -> Result<RemoteOpResult, VcsError> {
        self.run_remote_op(
            "delete-remote-branch",
            &["push", "--delete", "--end-of-options", remote, branch],
        )
    }

    /// Renames a local branch (`git branch -m <old> <new>`).
    pub fn rename_branch(&self, old_name: &str, new_name: &str) -> Result<(), VcsError> {
        self.run_git(&["branch", "-m", "--end-of-options", old_name, new_name])?;
        Ok(())
    }

    /// Creates a lightweight or annotated tag at `target` (or `HEAD`).
    pub fn create_tag(
        &self,
        name: &str,
        target: Option<&str>,
        message: Option<&str>,
    ) -> Result<(), VcsError> {
        let mut args: Vec<&str> = vec!["tag"];
        if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
            args.push("-a");
            args.push("-m");
            args.push(msg);
        }
        args.push("--end-of-options");
        args.push(name);
        if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
            args.push(t);
        }
        self.run_git(&args)?;
        Ok(())
    }

    /// Deletes a local tag (`git tag -d <name>`).
    pub fn delete_tag(&self, name: &str) -> Result<(), VcsError> {
        self.run_git(&["tag", "-d", "--end-of-options", name])?;
        Ok(())
    }

    /// Resets `HEAD` to `target` using `mode` (`--soft`, `--mixed`, or `--hard`).
    pub fn reset(&self, target: &str, mode: ResetMode) -> Result<String, VcsError> {
        self.run_git(&["reset", mode.flag(), revision_arg(target)?, "--"])
    }

    /// Reverts a commit (`git revert [--no-commit] <commit>`).
    pub fn revert_commit(&self, commit: &str, no_commit: bool) -> Result<String, VcsError> {
        let mut args = vec!["revert"];
        if no_commit {
            args.push("--no-commit");
        } else {
            args.push("--no-edit");
        }
        args.push("--end-of-options");
        args.push(commit);
        self.run_git(&args)
    }

    /// Merges `branch` into the current branch with explicit flags.
    pub fn merge_with_options(
        &self,
        branch: &str,
        opts: &MergeOptions,
    ) -> Result<String, VcsError> {
        let mut args: Vec<&str> = vec!["merge"];
        if opts.no_ff {
            args.push("--no-ff");
        }
        if opts.squash {
            args.push("--squash");
        }
        if opts.no_commit {
            args.push("--no-commit");
        }
        if let Some(msg) = opts.message.as_deref().filter(|m| !m.trim().is_empty()) {
            args.push("-m");
            args.push(msg);
        }
        args.push("--end-of-options");
        args.push(branch);
        self.run_git(&args)
    }

    pub fn merge_abort(&self) -> Result<String, VcsError> {
        self.run_git(&["merge", "--abort"])
    }

    pub fn merge_continue(&self) -> Result<String, VcsError> {
        self.run_git(&["merge", "--continue"])
    }

    /// Rebases the current branch onto `onto`, optionally with `--autostash`.
    pub fn rebase_with_options(&self, onto: &str, autostash: bool) -> Result<String, VcsError> {
        let mut args = vec!["rebase"];
        if autostash {
            args.push("--autostash");
        }
        args.push("--end-of-options");
        args.push(onto);
        self.run_git(&args)
    }

    pub fn rebase_abort(&self) -> Result<String, VcsError> {
        self.run_git(&["rebase", "--abort"])
    }

    pub fn rebase_continue(&self) -> Result<String, VcsError> {
        self.run_git(&["rebase", "--continue"])
    }

    pub fn rebase_skip(&self) -> Result<String, VcsError> {
        self.run_git(&["rebase", "--skip"])
    }

    pub fn cherry_pick_abort(&self) -> Result<String, VcsError> {
        self.run_git(&["cherry-pick", "--abort"])
    }

    pub fn cherry_pick_continue(&self) -> Result<String, VcsError> {
        self.run_git(&["cherry-pick", "--continue"])
    }

    /// Builds the default (all `pick`) interactive rebase steps for `onto..HEAD`, oldest
    /// first. There is no commit limit: a todo list that misses commits would make git drop
    /// them. Ranges with merge commits are rejected (they need `--rebase-merges`).
    pub fn interactive_rebase_steps(
        &self,
        onto: &str,
    ) -> Result<Vec<crate::log::RebaseStep>, VcsError> {
        let range = format!("{onto}..HEAD");
        self.ensure_no_merges(&range)?;
        let out = self.run_git(&[
            "log",
            "--reverse",
            "--format=%h%x00%s",
            "--end-of-options",
            &range,
            "--",
        ])?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let (hash, subject) = l.split_once('\0')?;
                Some(crate::log::RebaseStep {
                    action: crate::log::RebaseAction::Pick,
                    commit_short: hash.to_string(),
                    subject: subject.to_string(),
                    new_message: None,
                })
            })
            .collect())
    }

    fn ensure_no_merges(&self, range: &str) -> Result<(), VcsError> {
        let merges = self.run_git(&[
            "rev-list",
            "--merges",
            "--count",
            "--end-of-options",
            range,
            "--",
        ])?;
        if merges.trim() != "0" {
            return Err(VcsError::InvalidRebasePlan(format!(
                "{range} contains {} merge commit(s); interactive rebase of merges is not supported",
                merges.trim()
            )));
        }
        Ok(())
    }

    /// Executes an `InteractiveRebasePlan` non-interactively via `GIT_SEQUENCE_EDITOR`.
    ///
    /// The plan must list every commit of `onto..HEAD` exactly once (git silently drops commits
    /// missing from the todo list); `drop` is the explicit way to remove one. `reword` steps
    /// with a `new_message` are applied with `git commit --amend`. When an `edit` step or a
    /// conflict pauses the rebase, `Ok` is returned and [`Self::repo_state`] reports
    /// `Rebasing`.
    pub fn execute_interactive_rebase(
        &self,
        plan: &crate::log::InteractiveRebasePlan,
    ) -> Result<String, VcsError> {
        plan.validate()?;
        let range = format!("{}..HEAD", plan.onto);
        self.ensure_no_merges(&range)?;
        let all = self.run_git(&["rev-list", "--end-of-options", &range, "--"])?;
        let all: Vec<&str> = all
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        for full in &all {
            let covered = plan
                .steps
                .iter()
                .filter(|s| !s.commit_short.is_empty() && full.starts_with(s.commit_short.as_str()))
                .count();
            if covered != 1 {
                return Err(VcsError::InvalidRebasePlan(format!(
                    "the plan must list commit {} exactly once (found {covered}); refusing to run \
                     because git would drop or duplicate it",
                    &full[..full.len().min(12)]
                )));
            }
        }
        if let Some(stray) = plan.steps.iter().find(|s| {
            !all.iter()
                .any(|f| !s.commit_short.is_empty() && f.starts_with(s.commit_short.as_str()))
        }) {
            return Err(VcsError::InvalidRebasePlan(format!(
                "commit {} is not part of {range}",
                stray.commit_short
            )));
        }

        // Reword messages live under .git so a paused rebase can still use them later.
        let msg_dir = self
            .git_dir()
            .unwrap_or_else(|| self.root.join(".git"))
            .join("glcode-reword");
        let _ = fs::remove_dir_all(&msg_dir);
        let mut todo = String::new();
        for (i, step) in plan.steps.iter().enumerate() {
            let reword_msg = step.new_message.as_deref().filter(|m| {
                step.action == crate::log::RebaseAction::Reword && !m.trim().is_empty()
            });
            if let Some(msg) = reword_msg {
                fs::create_dir_all(&msg_dir)?;
                let msg_path = msg_dir.join(format!("{i}.txt"));
                fs::write(&msg_path, msg)?;
                todo.push_str(&format!("pick {} {}\n", step.commit_short, step.subject));
                todo.push_str(&format!(
                    "exec git commit --amend --allow-empty --only --no-verify -F {}\n",
                    glcode_common::shell_quote(&msg_path.to_string_lossy())
                ));
            } else {
                let action = if step.action == crate::log::RebaseAction::Reword {
                    // Without a new message, reword is a plain pick (GIT_EDITOR is `true`).
                    "pick"
                } else {
                    step.action.keyword()
                };
                todo.push_str(&format!(
                    "{action} {} {}\n",
                    step.commit_short, step.subject
                ));
            }
        }

        let todo_path = std::env::temp_dir().join(format!(
            "glcode-rebase-todo-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::write(&todo_path, todo)?;
        // git runs `$GIT_SEQUENCE_EDITOR "<todo file>"` through the shell.
        let seq_editor = format!(
            "cp {}",
            glcode_common::shell_quote(&todo_path.to_string_lossy())
        );
        let out = git_command(Some(&self.root))
            .args(["rebase", "-i", "--end-of-options", &plan.onto])
            .env("GIT_SEQUENCE_EDITOR", &seq_editor)
            .output();
        let _ = fs::remove_file(&todo_path);
        let out = out?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                command: format!("git rebase -i {}", plan.onto),
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Executes `git push` with full options (upstream, force-with-lease, tags).
    pub fn push_with_options(&self, opts: &PushOptions) -> Result<RemoteOpResult, VcsError> {
        let mut args: Vec<&str> = vec!["push"];
        if opts.set_upstream {
            args.push("--set-upstream");
        }
        if opts.force_with_lease {
            args.push("--force-with-lease");
        }
        if opts.tags {
            args.push("--tags");
        }
        if let Some(r) = opts.remote.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push("--end-of-options");
            args.push(r);
            if let Some(b) = opts.branch.as_deref().filter(|s| !s.trim().is_empty()) {
                args.push(b);
            }
        }
        self.run_remote_op("push", &args)
    }

    /// Executes `git pull` with strategy options (`--rebase`, `--ff-only`, `--autostash`).
    pub fn pull_with_options(&self, opts: &PullOptions) -> Result<RemoteOpResult, VcsError> {
        let mut args: Vec<&str> = vec!["pull"];
        if opts.rebase {
            args.push("--rebase");
        } else if opts.ff_only {
            args.push("--ff-only");
        }
        if opts.autostash {
            args.push("--autostash");
        }
        if let Some(r) = opts.remote.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push("--end-of-options");
            args.push(r);
            if let Some(b) = opts.branch.as_deref().filter(|s| !s.trim().is_empty()) {
                args.push(b);
            }
        }
        self.run_remote_op("pull", &args)
    }

    /// Lists outgoing commits on the current branch that are not yet on the upstream remote.
    pub fn outgoing_commits(
        &self,
        remote: Option<&str>,
        branch: Option<&str>,
    ) -> Result<Vec<crate::log::CommitGraphNode>, VcsError> {
        let upstream = match (remote, branch) {
            (Some(r), Some(b)) if !r.is_empty() && !b.is_empty() => format!("{r}/{b}"),
            _ => "@{upstream}".to_string(),
        };
        let range = if self.run_git(&["rev-parse", "--verify", &upstream]).is_ok() {
            format!("{upstream}..HEAD")
        } else {
            "HEAD".to_string()
        };
        self.commit_log_graph(&crate::log::LogFilter {
            branch: Some(range),
            limit: Some(50),
            ..Default::default()
        })
    }

    /// Stages all changes in the repository (`git add -A`).
    pub fn stage_all(&self) -> Result<(), VcsError> {
        self.run_git(&["add", "-A"])?;
        Ok(())
    }

    /// Unstages all staged entries (`git reset HEAD`, handling unborn HEAD).
    pub fn unstage_all(&self) -> Result<(), VcsError> {
        let has_head = self.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
        if has_head {
            self.run_git(&["reset", "HEAD"])?;
        } else {
            self.run_git(&["rm", "-r", "--cached", "."])?;
        }
        Ok(())
    }

    /// Discards local working-tree and staged changes for a single path (removes untracked files).
    pub fn discard_file(&self, rel_path: &str, is_untracked: bool) -> Result<(), VcsError> {
        if is_untracked {
            // `starts_with` on an unnormalized `root.join("../x")` is always true: reject
            // anything but plain relative components, and symlinks are removed as links.
            use std::path::Component;
            let rel = Path::new(rel_path);
            if rel_path.is_empty()
                || rel
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            {
                return Err(VcsError::GitCommandFailed {
                    command: "discard".into(),
                    code: None,
                    stderr: format!("refusing to delete `{rel_path}` outside the repository"),
                });
            }
            let abs = self.root.join(rel);
            match fs::symlink_metadata(&abs) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&abs)?,
                Ok(_) => fs::remove_file(&abs)?,
                Err(_) => {}
            }
            return Ok(());
        }
        if self
            .run_git(&[
                "restore",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--",
                rel_path,
            ])
            .is_err()
        {
            self.run_git(&["checkout", "HEAD", "--", rel_path])?;
        }
        Ok(())
    }

    /// Reads the blob contents of `rel_path` at arbitrary revision `rev`.
    pub fn show_file_at_ref(&self, rev: &str, rel_path: &str) -> Result<String, VcsError> {
        let spec = format!("{rev}:{rel_path}");
        self.run_git(&["show", &spec])
    }

    /// Restores `rel_path` in the working tree to its contents at `rev`.
    pub fn restore_file_from_ref(&self, rev: &str, rel_path: &str) -> Result<(), VcsError> {
        self.run_git(&["checkout", rev, "--", rel_path])?;
        Ok(())
    }

    /// Returns detailed commit metadata and changed files (with `+ins/-del` stats).
    pub fn commit_details(&self, hash: &str) -> Result<CommitDetail, VcsError> {
        let meta = self.run_git(&[
            "show",
            "--no-patch",
            "--format=%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%ae\x1f%aI\x1f%cn\x1f%s\x1f%b",
            hash,
        ])?;
        let parts: Vec<&str> = meta.splitn(10, '\x1f').collect();
        if parts.len() < 9 {
            return Err(VcsError::GitCommandFailed {
                command: format!("git show {hash}"),
                code: None,
                stderr: "unexpected git show output".into(),
            });
        }
        let parents: Vec<String> = parts[2].split_whitespace().map(String::from).collect();
        let refs: Vec<String> = parts[3]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let body = parts.get(9).copied().unwrap_or("").trim().to_string();

        let status_out = self
            .run_git(&[
                "diff-tree",
                "--no-commit-id",
                "-r",
                "--root",
                "-m",
                "--first-parent",
                "-M",
                "-z",
                "--name-status",
                hash,
            ])
            .unwrap_or_default();
        let numstat_out = self
            .run_git(&[
                "diff-tree",
                "--no-commit-id",
                "-r",
                "--root",
                "-m",
                "--first-parent",
                "-M",
                "-z",
                "--numstat",
                hash,
            ])
            .unwrap_or_default();
        let files = merge_name_status_and_numstat(&status_out, &numstat_out);

        Ok(CommitDetail {
            hash: parts[0].trim().to_string(),
            short_hash: parts[1].trim().to_string(),
            parents,
            refs,
            author: parts[4].trim().to_string(),
            author_email: parts[5].trim().to_string(),
            date: parts[6].trim().to_string(),
            committer: parts[7].trim().to_string(),
            subject: parts[8].trim().to_string(),
            body,
            files,
        })
    }

    /// Returns the unified diff of a single file in commit `hash`.
    pub fn commit_file_diff(&self, hash: &str, rel_path: &str) -> Result<String, VcsError> {
        self.run_git(&[
            "show",
            "--format=",
            "-m",
            "--first-parent",
            "--patch",
            hash,
            "--",
            rel_path,
        ])
    }

    /// Returns the full unified diff for commit `hash`.
    pub fn commit_full_diff(&self, hash: &str) -> Result<String, VcsError> {
        self.run_git(&["show", "--format=", "-m", "--first-parent", "--patch", hash])
    }

    /// Lists changed files between `base_ref` and `target_ref` (or working tree when `None`).
    pub fn diff_refs(
        &self,
        base_ref: &str,
        target_ref: Option<&str>,
        rel_path: Option<&str>,
    ) -> Result<Vec<CommitFileChange>, VcsError> {
        let mut s_args = vec!["diff", "-M", "-z", "--name-status", base_ref];
        let mut n_args = vec!["diff", "-M", "-z", "--numstat", base_ref];
        if let Some(t) = target_ref {
            s_args.push(t);
            n_args.push(t);
        }
        if let Some(p) = rel_path.filter(|s| !s.is_empty()) {
            s_args.push("--");
            s_args.push(p);
            n_args.push("--");
            n_args.push(p);
        }
        let status_out = self.run_git(&s_args)?;
        let numstat_out = self.run_git(&n_args).unwrap_or_default();
        Ok(merge_name_status_and_numstat(&status_out, &numstat_out))
    }

    /// Returns the unified diff patch between `base_ref` and `target_ref` (or working tree).
    pub fn diff_refs_patch(
        &self,
        base_ref: &str,
        target_ref: Option<&str>,
        rel_path: Option<&str>,
    ) -> Result<String, VcsError> {
        let mut args = vec!["diff", base_ref];
        if let Some(t) = target_ref {
            args.push(t);
        }
        if let Some(p) = rel_path.filter(|s| !s.is_empty()) {
            args.push("--");
            args.push(p);
        }
        self.run_git(&args)
    }

    /// Stashes changes with full options (`include_untracked`, `keep_index`).
    pub fn stash_push_options(
        &self,
        message: Option<&str>,
        include_untracked: bool,
        keep_index: bool,
    ) -> Result<String, VcsError> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("-u");
        }
        if keep_index {
            args.push("--keep-index");
        }
        if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
            args.push("-m");
            args.push(msg);
        }
        self.run_git(&args)
    }

    /// Applies a stash without dropping it.
    pub fn stash_apply(&self, index: Option<usize>) -> Result<String, VcsError> {
        if let Some(idx) = index {
            let spec = format!("stash@{{{idx}}}");
            self.run_git(&["stash", "apply", &spec])
        } else {
            self.run_git(&["stash", "apply"])
        }
    }

    /// Drops a stash entry by index.
    pub fn stash_drop(&self, index: usize) -> Result<String, VcsError> {
        let spec = format!("stash@{{{index}}}");
        self.run_git(&["stash", "drop", &spec])
    }

    /// Creates and checks out a new branch from a stash entry (`git stash branch`).
    pub fn stash_branch(&self, branch_name: &str, index: usize) -> Result<String, VcsError> {
        let spec = format!("stash@{{{index}}}");
        self.run_git(&["stash", "branch", branch_name, &spec])
    }

    /// Lists changed files inside `stash@{index}`.
    pub fn stash_show_files(&self, index: usize) -> Result<Vec<CommitFileChange>, VcsError> {
        let spec = format!("stash@{{{index}}}");
        let status_out = self
            .run_git(&[
                "stash",
                "show",
                "--include-untracked",
                "-z",
                "--name-status",
                &spec,
            ])
            .or_else(|_| self.run_git(&["stash", "show", "-z", "--name-status", &spec]))?;
        let numstat_out = self
            .run_git(&[
                "stash",
                "show",
                "--include-untracked",
                "-z",
                "--numstat",
                &spec,
            ])
            .or_else(|_| self.run_git(&["stash", "show", "-z", "--numstat", &spec]))
            .unwrap_or_default();
        Ok(merge_name_status_and_numstat(&status_out, &numstat_out))
    }

    /// Returns the unified diff patch for `stash@{index}` (optionally filtered to `rel_path`).
    pub fn stash_show_patch(
        &self,
        index: usize,
        rel_path: Option<&str>,
    ) -> Result<String, VcsError> {
        let spec = format!("stash@{{{index}}}");
        let mut args = vec!["stash", "show", "-p", "--include-untracked", &spec];
        if let Some(p) = rel_path.filter(|s| !s.is_empty()) {
            args.push("--");
            args.push(p);
        }
        self.run_git(&args).or_else(|_| {
            let mut fallback = vec!["stash", "show", "-p", &spec];
            if let Some(p) = rel_path.filter(|s| !s.is_empty()) {
                fallback.push("--");
                fallback.push(p);
            }
            self.run_git(&fallback)
        })
    }

    /// Returns commit history for either a file (`--follow`) or a directory.
    pub fn path_history(
        &self,
        rel_path: &str,
        limit: usize,
    ) -> Result<Vec<FileHistoryEntry>, VcsError> {
        if !rel_path.is_empty() && !self.root.join(rel_path).is_dir() {
            return self.file_history(rel_path, limit);
        }
        let limit_str = limit.max(1).to_string();
        let mut args = vec![
            "log",
            "-n",
            &limit_str,
            "--format=%H\x1f%h\x1f%an\x1f%aI\x1f%s",
        ];
        if !rel_path.is_empty() {
            args.push("--");
            args.push(rel_path);
        }
        let out = self.run_git(&args)?;
        let mut entries = Vec::new();
        for line in out.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 5 {
                continue;
            }
            entries.push(FileHistoryEntry {
                hash: parts[0].to_string(),
                short_hash: parts[1].to_string(),
                author: parts[2].to_string(),
                date: parts[3].to_string(),
                subject: parts[4].to_string(),
                patch: None,
            });
        }
        Ok(entries)
    }

    /// Extracts recently checked-out local branch names from `git reflog` (most recent first).
    pub fn recent_branches(&self, limit: usize) -> Vec<String> {
        let local_names: std::collections::HashSet<String> = self
            .branches(false)
            .unwrap_or_default()
            .into_iter()
            .map(|b| b.name)
            .collect();
        self.recent_branches_with_locals(&local_names, limit)
    }

    /// Extracts recently checked-out local branches from `git reflog` reusing an already-known
    /// set of local branch names (avoids spawning a redundant `git branch` subprocess).
    pub fn recent_branches_with_locals(
        &self,
        local_names: &std::collections::HashSet<String>,
        limit: usize,
    ) -> Vec<String> {
        let Ok(out) = self.run_git(&["reflog", "-n", "120", "--format=%gs"]) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut recent = Vec::new();
        for line in out.lines() {
            let Some(rest) = line.strip_prefix("checkout: moving from ") else {
                continue;
            };
            let Some((from, to)) = rest.split_once(" to ") else {
                continue;
            };
            for cand in [to.trim(), from.trim()] {
                if local_names.contains(cand) && seen.insert(cand.to_string()) {
                    recent.push(cand.to_string());
                    if recent.len() >= limit {
                        return recent;
                    }
                }
            }
        }
        recent
    }

    /// Returns distinct commit authors in recent repository history (for Log author filter).
    pub fn authors(&self, limit: usize) -> Vec<String> {
        let Ok(out) = self.run_git(&["log", "--all", "-n", "400", "--format=%an"]) else {
            return Vec::new();
        };
        let mut seen = std::collections::BTreeSet::new();
        for line in out.lines() {
            let name = line.trim();
            if !name.is_empty() {
                seen.insert(name.to_string());
                if seen.len() >= limit {
                    break;
                }
            }
        }
        seen.into_iter().collect()
    }

    /// Clones a repository from `url` into `dest` and opens it.
    pub fn clone_repo(url: &str, dest: &Path) -> Result<Self, VcsError> {
        let dest_str = dest.to_string_lossy().to_string();
        let mut cmd = git_command(None);
        apply_network_env(&mut cmd, None);
        let out = cmd
            .args(["clone", "--end-of-options", url, &dest_str])
            .output()?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                command: format!("git clone {url} {dest_str}"),
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Self::open(dest)
    }
}

fn resolve_dot_git_dir(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(dot_git.to_path_buf());
    }
    if dot_git.is_file() {
        let content = fs::read_to_string(dot_git).ok()?;
        let gitdir = content.trim().strip_prefix("gitdir: ")?;
        let dir = PathBuf::from(gitdir);
        return Some(if dir.is_absolute() {
            dir
        } else {
            dot_git.parent()?.join(dir)
        });
    }
    None
}

fn parse_upstream_track(track: &str) -> (usize, usize, bool) {
    let trimmed = track.trim().trim_matches(['[', ']']);
    if trimmed.is_empty() {
        return (0, 0, false);
    }
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut gone = false;
    for part in trimmed.split(',') {
        let p = part.trim();
        if let Some(n) = p.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = p.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        } else if p == "gone" {
            gone = true;
        }
    }
    (ahead, behind, gone)
}

/// Merges `--name-status -z` and `--numstat -z` output (NUL-separated, so paths with spaces,
/// tabs, quotes or ` => ` are unambiguous).
///
/// name-status: `M\0path\0`, renames/copies `R100\0old\0new\0`.
/// numstat: `add\tdel\tpath\0`, renames `add\tdel\t\0old\0new\0`.
fn merge_name_status_and_numstat(status_out: &str, numstat_out: &str) -> Vec<CommitFileChange> {
    let mut stats: std::collections::HashMap<String, (Option<usize>, Option<usize>)> =
        std::collections::HashMap::new();
    let mut fields = numstat_out.split('\0').filter(|f| !f.is_empty());
    while let Some(head) = fields.next() {
        let head = head.trim_start_matches('\n');
        let mut parts = head.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            // Rename: the old and new paths follow as separate fields.
            let _old = fields.next();
            fields.next().unwrap_or("").to_string()
        } else {
            path.to_string()
        };
        stats.insert(path, (a.parse().ok(), d.parse().ok()));
    }

    let mut files = Vec::new();
    let mut fields = status_out.split('\0');
    while let Some(code_field) = fields.next() {
        let code_field = code_field.trim_start_matches('\n');
        if code_field.is_empty() {
            continue;
        }
        let code = code_field.as_bytes()[0];
        let status = map_status_char(code).unwrap_or(FileStatusKind::Modified);
        let (path, orig_path) = if matches!(code, b'R' | b'C') {
            let old = fields.next().unwrap_or("").to_string();
            let new = fields.next().unwrap_or("").to_string();
            (new, Some(old))
        } else {
            (fields.next().unwrap_or("").to_string(), None)
        };
        if path.is_empty() {
            continue;
        }
        let (additions, deletions) = stats.get(&path).copied().unwrap_or((None, None));
        files.push(CommitFileChange {
            status,
            path,
            orig_path,
            additions,
            deletions,
        });
    }
    files
}

fn read_head_fast(dot_git: &Path) -> Option<String> {
    if dot_git.is_dir() {
        return fs::read_to_string(dot_git.join("HEAD")).ok();
    }
    if dot_git.is_file() {
        // Worktree `.git` file points via `gitdir: <path>`.
        let content = fs::read_to_string(dot_git).ok()?;
        let gitdir = content.trim().strip_prefix("gitdir: ")?;
        let dir = PathBuf::from(gitdir);
        let resolved = if dir.is_absolute() {
            dir
        } else {
            dot_git.parent()?.join(dir)
        };
        return fs::read_to_string(resolved.join("HEAD")).ok();
    }
    None
}

fn map_status_char(c: u8) -> Option<FileStatusKind> {
    match c {
        b'M' => Some(FileStatusKind::Modified),
        b'A' => Some(FileStatusKind::Added),
        b'D' => Some(FileStatusKind::Deleted),
        b'R' => Some(FileStatusKind::Renamed),
        b'C' => Some(FileStatusKind::Copied),
        b'T' => Some(FileStatusKind::TypeChanged),
        b'?' => Some(FileStatusKind::Untracked),
        b'U' => Some(FileStatusKind::Conflicted),
        _ => None,
    }
}

fn is_conflict_pair(x: u8, y: u8) -> bool {
    matches!(
        (x, y),
        (b'D', b'D')
            | (b'A', b'U')
            | (b'U', b'D')
            | (b'U', b'A')
            | (b'D', b'U')
            | (b'A', b'A')
            | (b'U', b'U')
    )
}

pub(crate) fn parse_porcelain_status(raw: &[u8]) -> Vec<FileStatus> {
    let mut entries = Vec::new();
    let mut tokens = raw.split(|&b| b == 0).peekable();

    while let Some(tok) = tokens.next() {
        if tok.len() < 4 {
            continue;
        }
        let x = tok[0];
        let y = tok[1];
        if tok[2] != b' ' {
            continue;
        }
        let path = String::from_utf8_lossy(&tok[3..]).into_owned();
        let orig_path = if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            tokens
                .next()
                .map(|orig| String::from_utf8_lossy(orig).into_owned())
        } else {
            None
        };

        if x == b'?' && y == b'?' {
            entries.push(FileStatus {
                path,
                orig_path,
                index_status: None,
                worktree_status: Some(FileStatusKind::Untracked),
                is_staged: false,
                is_unstaged: false,
                is_untracked: true,
                is_conflicted: false,
            });
            continue;
        }

        if is_conflict_pair(x, y) {
            entries.push(FileStatus {
                path,
                orig_path,
                index_status: Some(FileStatusKind::Conflicted),
                worktree_status: Some(FileStatusKind::Conflicted),
                is_staged: false,
                is_unstaged: true,
                is_untracked: false,
                is_conflicted: true,
            });
            continue;
        }

        let index_status = if x == b' ' { None } else { map_status_char(x) };
        let worktree_status = if y == b' ' { None } else { map_status_char(y) };

        entries.push(FileStatus {
            path,
            orig_path,
            index_status,
            worktree_status,
            is_staged: index_status.is_some(),
            is_unstaged: worktree_status.is_some(),
            is_untracked: false,
            is_conflicted: false,
        });
    }

    entries
}
