//! Real `git init` integration tests covering all `glcode-vcs` features.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use glcode_vcs::{
    build_partial_stage_patch, compute_gutter_changes, find_gutter_change, parse_conflict_markers,
    parse_unified_diff, three_way_auto_merge, ChangelistManager, CommitOptions, DiffLineKind,
    GitRepo, GutterChangeKind, InteractiveRebasePlan, LogFilter, RebaseAction, RebaseStep,
    ResetMode, ResolutionChoice, VcsError,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("glcode-vcs-{prefix}-{pid}-{id}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn init_temp_repo(prefix: &str) -> (TempDir, GitRepo) {
    let dir = TempDir::new(prefix);
    let status = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir.path())
        .output()
        .expect("git init");
    assert!(
        status.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let repo = GitRepo::open(dir.path()).expect("open repo");
    repo.run_git(&["config", "user.name", "Alice Dev"]).unwrap();
    repo.run_git(&["config", "user.email", "alice@example.com"])
        .unwrap();
    repo.run_git(&["config", "commit.gpgsign", "false"])
        .unwrap();
    // Git for Windows converts LF to CRLF on checkout by default; tests compare exact bytes.
    repo.run_git(&["config", "core.autocrlf", "false"]).unwrap();
    (dir, repo)
}

#[test]
fn status_commit_amend_stash_and_history() {
    let (_dir, repo) = init_temp_repo("status");
    let file = repo.root().join("app.rs");
    fs::write(&file, "fn main() {\n    println!(\"v1\");\n}\n").unwrap();

    // Untracked
    let st = repo.status().unwrap();
    assert_eq!(st.len(), 1);
    assert!(st[0].is_untracked);
    assert_eq!(st[0].path, "app.rs");

    // Stage & unstage on unborn HEAD
    repo.stage_file("app.rs").unwrap();
    let st = repo.status().unwrap();
    assert!(st[0].is_staged);
    repo.unstage_file("app.rs").unwrap();
    let st = repo.status().unwrap();
    assert!(st[0].is_untracked);

    // Stage & commit v1
    repo.stage_file("app.rs").unwrap();
    let c1 = repo.commit(&CommitOptions::new("init app")).unwrap();
    assert_eq!(c1.len(), 40);
    assert_eq!(repo.current_branch().unwrap(), "main");

    // Modify & stash push/list/pop
    fs::write(&file, "fn main() {\n    println!(\"v2\");\n}\n").unwrap();
    let st = repo.status().unwrap();
    assert!(st[0].is_unstaged);
    repo.stash_push(Some("wip v2"), false).unwrap();
    assert!(repo.status().unwrap().is_empty());
    let stashes = repo.stash_list().unwrap();
    assert_eq!(stashes.len(), 1);
    assert!(stashes[0].message.contains("wip v2"));
    repo.stash_pop(None).unwrap();
    assert_eq!(repo.status().unwrap().len(), 1);

    // Commit v2 then amend message
    repo.stage_file("app.rs").unwrap();
    let _c2 = repo.commit(&CommitOptions::new("draft msg")).unwrap();
    let mut amend_opts = CommitOptions::new("update println to v2");
    amend_opts.amend = true;
    let c2_amended = repo.commit(&amend_opts).unwrap();
    assert_eq!(c2_amended.len(), 40);

    // File history & selection history
    let fhist = repo.file_history("app.rs", 10).unwrap();
    assert_eq!(fhist.len(), 2);
    assert_eq!(fhist[0].subject, "update println to v2");
    assert_eq!(fhist[1].subject, "init app");

    let shist = repo.selection_history("app.rs", 2, 2).unwrap();
    assert_eq!(shist.len(), 2);
    assert_eq!(shist[0].subject, "update println to v2");
}

#[test]
fn gutter_diff_and_partial_line_and_hunk_staging() {
    let (_dir, repo) = init_temp_repo("partial");
    let base_text = "\
line 1
line 2
line 3
line 4
line 5
line 6
line 7
line 8
line 9
line 10
line 11
line 12
";
    let file = repo.root().join("notes.txt");
    fs::write(&file, base_text).unwrap();
    repo.stage_file("notes.txt").unwrap();
    repo.commit(&CommitOptions::new("base notes")).unwrap();

    // Edit two distant regions:
    // Hunk 1 around line 2: replace line 2 with two new lines (2a, 2b)
    // Hunk 2 around line 11: delete line 11 and add line 12b after line 12
    let current_text = "\
line 1
line 2a
line 2b
line 3
line 4
line 5
line 6
line 7
line 8
line 9
line 10
line 12
line 12b
";
    fs::write(&file, current_text).unwrap();

    // Verify Myers gutter diff markers
    let head_blob = repo.show_head_file("notes.txt").unwrap();
    let gutter = compute_gutter_changes(&head_blob, current_text);
    assert_eq!(gutter.len(), 3);
    assert_eq!(gutter[0].kind, GutterChangeKind::Modified);
    assert_eq!((gutter[0].start_line, gutter[0].end_line), (2, 3));
    assert_eq!(gutter[1].kind, GutterChangeKind::Deleted);
    assert_eq!(gutter[1].old_count, 1);
    assert_eq!(gutter[2].kind, GutterChangeKind::Added);
    assert_eq!(gutter[2].start_line, 13);

    // Parse unified diff -> expect 2 hunks
    let diff_raw = repo.diff_file("notes.txt", false).unwrap();
    let parsed = parse_unified_diff(&diff_raw);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].hunks.len(), 2);

    // Stage ONLY the first Added line (`line 2a`) from Hunk 0 (leaving `line 2` intact and `line 2b` unstaged!)
    let hunk0 = &parsed[0].hunks[0];
    let add_2a_idx = hunk0
        .lines
        .iter()
        .position(|l| l.kind == DiffLineKind::Added && l.content == "line 2a")
        .expect("find line 2a");
    let patch_preview = build_partial_stage_patch("notes.txt", hunk0, Some(&[add_2a_idx])).unwrap();
    assert!(patch_preview.contains("+line 2a"));
    assert!(!patch_preview.contains("+line 2b"));
    assert!(patch_preview.contains(" line 2\n"));

    repo.stage_hunk("notes.txt", hunk0, Some(&[add_2a_idx]))
        .unwrap();

    let staged_diff = repo.diff_file("notes.txt", true).unwrap();
    assert!(staged_diff.contains("+line 2a"));
    assert!(!staged_diff.contains("+line 2b"));
    assert!(!staged_diff.contains("+line 12b"));

    // Now stage the ENTIRE second hunk from the remaining unstaged diff!
    let remaining_raw = repo.diff_file("notes.txt", false).unwrap();
    let remaining = parse_unified_diff(&remaining_raw);
    assert_eq!(remaining[0].hunks.len(), 2);
    repo.stage_hunk("notes.txt", &remaining[0].hunks[1], None)
        .unwrap();

    let staged_after = repo.diff_file("notes.txt", true).unwrap();
    assert!(staged_after.contains("+line 2a"));
    assert!(staged_after.contains("-line 11"));
    assert!(staged_after.contains("+line 12b"));
    assert!(!staged_after.contains("+line 2b"));

    let unstaged_after = repo.diff_file("notes.txt", false).unwrap();
    assert!(unstaged_after.contains("+line 2b"));
    assert!(unstaged_after.contains("-line 2"));
    assert!(!unstaged_after.contains("+line 12b"));
}

/// Stages gutter change `idx` (gutter diffed against `HEAD`) the way the editor's gutter popup
/// does. Returns `false` when no unstaged change matches it.
fn stage_gutter_change(repo: &GitRepo, path: &str, idx: usize) -> bool {
    let head = repo.show_head_file(path).unwrap();
    let worktree = fs::read_to_string(repo.root().join(path)).unwrap();
    let gutter = compute_gutter_changes(&head, &worktree);
    let parsed = parse_unified_diff(&repo.diff_file(path, false).unwrap());
    let matched = parsed
        .first()
        .and_then(|f| find_gutter_change(&f.hunks, &gutter[idx], &head, &worktree));
    match matched {
        Some((h, lines)) => {
            repo.stage_hunk(path, h, Some(&lines)).unwrap();
            true
        }
        None => false,
    }
}

fn index_text(repo: &GitRepo, path: &str) -> String {
    repo.run_git(&["show", &format!(":{path}")]).unwrap()
}

fn commit_and_edit(repo: &GitRepo, path: &str, head: &str, worktree: &str) {
    fs::write(repo.root().join(path), head).unwrap();
    repo.stage_file(path).unwrap();
    repo.commit(&CommitOptions::new("base")).unwrap();
    fs::write(repo.root().join(path), worktree).unwrap();
}

#[test]
fn gutter_stage_takes_only_the_clicked_change() {
    let (_dir, repo) = init_temp_repo("gutter-stage");
    let numbered = |changed: &[usize]| -> String {
        (1..=20)
            .map(|n| match changed.contains(&n) {
                true => format!("line {n} changed\n"),
                false => format!("line {n}\n"),
            })
            .collect()
    };
    commit_and_edit(&repo, "a.txt", &numbered(&[]), &numbered(&[10, 15]));
    // Two gutter changes, one git hunk.
    let parsed = parse_unified_diff(&repo.diff_file("a.txt", false).unwrap());
    assert_eq!(parsed[0].hunks.len(), 1);

    assert!(stage_gutter_change(&repo, "a.txt", 1));
    assert_eq!(index_text(&repo, "a.txt"), numbered(&[15]));
    // Already staged: the gutter (against HEAD) still shows it; the other change is not taken.
    assert!(!stage_gutter_change(&repo, "a.txt", 1));
    assert_eq!(index_text(&repo, "a.txt"), numbered(&[15]));
    assert!(stage_gutter_change(&repo, "a.txt", 0));
    assert_eq!(index_text(&repo, "a.txt"), numbered(&[10, 15]));

    // Two insertions two lines apart: staging one leaves the other, and clicking the staged
    // one again does not take its same-size neighbour.
    commit_and_edit(&repo, "b.txt", "a\nb\nc\nd\ne\n", "a\nX\nb\nc\nY\nd\ne\n");
    assert!(stage_gutter_change(&repo, "b.txt", 0));
    assert_eq!(index_text(&repo, "b.txt"), "a\nX\nb\nc\nd\ne\n");
    assert!(!stage_gutter_change(&repo, "b.txt", 0));
    assert_eq!(index_text(&repo, "b.txt"), "a\nX\nb\nc\nd\ne\n");
}

#[test]
fn gutter_stage_takes_only_the_clicked_deletion() {
    let (_dir, repo) = init_temp_repo("gutter-delete");
    // Deletions one line apart; clicking the staged one again takes nothing.
    commit_and_edit(&repo, "a.txt", "a\nb\nc\nd\ne\n", "a\nc\ne\n");
    assert!(stage_gutter_change(&repo, "a.txt", 1));
    assert_eq!(index_text(&repo, "a.txt"), "a\nb\nc\ne\n");
    assert!(!stage_gutter_change(&repo, "a.txt", 1));
    assert_eq!(index_text(&repo, "a.txt"), "a\nb\nc\ne\n");

    // A deletion at the top of the file and one after line 1 both have their marker on line 1.
    commit_and_edit(&repo, "b.txt", "d1\nkeep\nd2\nend\n", "keep\nend\n");
    assert!(stage_gutter_change(&repo, "b.txt", 1));
    assert_eq!(index_text(&repo, "b.txt"), "d1\nkeep\nend\n");
    assert!(stage_gutter_change(&repo, "b.txt", 0));
    assert_eq!(index_text(&repo, "b.txt"), "keep\nend\n");

    // A staged deletion clicked again does not take a deleted blank line further down.
    let head = "a\nX\n\nk\n\n\n\nb\n";
    commit_and_edit(&repo, "c.txt", head, "a\n\nk\n\n\nb\n");
    assert!(stage_gutter_change(&repo, "c.txt", 0));
    assert_eq!(index_text(&repo, "c.txt"), "a\n\nk\n\n\n\nb\n");
    assert!(!stage_gutter_change(&repo, "c.txt", 0));
    assert_eq!(index_text(&repo, "c.txt"), "a\n\nk\n\n\n\nb\n");
}

#[test]
fn gutter_stage_finds_a_change_git_placed_elsewhere() {
    let (_dir, repo) = init_temp_repo("gutter-moved");
    // The gutter places the added blank line at line 3, git at line 4.
    commit_and_edit(&repo, "a.txt", "q\na\n\nb\nz\n", "Q\na\n\n\nb\nz\n");
    let gutter = compute_gutter_changes("q\na\n\nb\nz\n", "Q\na\n\n\nb\nz\n");
    assert_eq!(
        (gutter[1].kind, gutter[1].start_line),
        (GutterChangeKind::Added, 3)
    );
    assert!(repo
        .diff_file("a.txt", false)
        .unwrap()
        .contains("@@ -1,5 +1,6 @@"));
    assert!(stage_gutter_change(&repo, "a.txt", 1));
    assert_eq!(index_text(&repo, "a.txt"), "q\na\n\n\nb\nz\n");
    assert!(stage_gutter_change(&repo, "a.txt", 0));
    assert_eq!(index_text(&repo, "a.txt"), "Q\na\n\n\nb\nz\n");

    // A deleted function: the gutter deletes lines 3-5, git lines 5-7.
    let head = "q\nfn a() {\n}\n\nfn b() {\n}\n\nfn c() {\n}\nz\n";
    commit_and_edit(&repo, "b.txt", head, "Q\nfn a() {\n}\n\nfn c() {\n}\nz\n");
    assert!(stage_gutter_change(&repo, "b.txt", 1));
    assert_eq!(
        index_text(&repo, "b.txt"),
        "q\nfn a() {\n}\n\nfn c() {\n}\nz\n"
    );

    // The same with CRLF line endings.
    let crlf = |s: &str| s.replace('\n', "\r\n");
    let worktree = crlf("Q\nfn a() {\n}\n\nfn c() {\n}\nz\n");
    commit_and_edit(&repo, "c.txt", &crlf(head), &worktree);
    assert!(stage_gutter_change(&repo, "c.txt", 1));
    assert_eq!(
        index_text(&repo, "c.txt"),
        crlf("q\nfn a() {\n}\n\nfn c() {\n}\nz\n")
    );

    // With `core.autocrlf`, the repository and `git diff` have LF lines, the file CRLF ones.
    repo.run_git(&["config", "core.autocrlf", "true"]).unwrap();
    commit_and_edit(&repo, "d.txt", &crlf(head), &worktree);
    assert!(stage_gutter_change(&repo, "d.txt", 1));
    assert_eq!(
        index_text(&repo, "d.txt"),
        "q\nfn a() {\n}\n\nfn c() {\n}\nz\n"
    );
}

#[test]
fn inline_blame_caches_commit_metadata_across_lines() {
    let (_dir, repo) = init_temp_repo("blame");
    let path = repo.root().join("lib.rs");
    fs::write(&path, "pub fn a() {}\npub fn b() {}\npub fn c() {}\n").unwrap();
    repo.stage_file("lib.rs").unwrap();
    repo.commit(&CommitOptions::new("initial lib")).unwrap();

    repo.run_git(&["config", "user.name", "Bob Reviewer"])
        .unwrap();
    repo.run_git(&["config", "user.email", "bob@example.com"])
        .unwrap();
    fs::write(
        &path,
        "pub fn a() {}\npub fn b_updated() {}\npub fn c() {}\n",
    )
    .unwrap();
    repo.stage_file("lib.rs").unwrap();
    repo.commit(&CommitOptions::new("rename b")).unwrap();

    let blame = repo.inline_blame("lib.rs").unwrap();
    assert_eq!(blame.len(), 3);
    assert_eq!(blame[0].line, 1);
    assert_eq!(blame[0].author, "Alice Dev");
    assert_eq!(blame[0].summary, "initial lib");
    assert_eq!(blame[1].line, 2);
    assert_eq!(blame[1].author, "Bob Reviewer");
    assert_eq!(blame[1].summary, "rename b");
    // Line 3 shares commit with line 1 — verifies porcelain cache reuse!
    assert_eq!(blame[2].line, 3);
    assert_eq!(blame[2].author, "Alice Dev");
    assert_eq!(blame[2].summary, "initial lib");
    assert_eq!(blame[2].commit_short, blame[0].commit_short);
}

#[test]
fn branches_merge_cherry_pick_log_graph_and_interactive_rebase_plan() {
    let (_dir, repo) = init_temp_repo("graph");
    fs::write(repo.root().join("a.txt"), "base\n").unwrap();
    repo.stage_file("a.txt").unwrap();
    repo.commit(&CommitOptions::new("root commit")).unwrap();

    repo.create_branch("feature/auth", None).unwrap();
    repo.checkout("feature/auth").unwrap();
    assert_eq!(repo.current_branch().unwrap(), "feature/auth");

    fs::write(repo.root().join("auth.txt"), "jwt\n").unwrap();
    repo.stage_file("auth.txt").unwrap();
    let feat_c1 = repo.commit(&CommitOptions::new("add jwt auth")).unwrap();

    repo.checkout("main").unwrap();
    fs::write(repo.root().join("main.txt"), "home\n").unwrap();
    repo.stage_file("main.txt").unwrap();
    repo.commit(&CommitOptions::new("add home page")).unwrap();

    // Merge feature/auth into main
    repo.merge("feature/auth").unwrap();

    let branches = repo.branches(false).unwrap();
    assert_eq!(branches.len(), 2);
    assert!(branches.iter().any(|b| b.name == "main" && b.is_current));
    assert!(branches
        .iter()
        .any(|b| b.name == "feature/auth" && !b.is_current));

    // Cherry-pick onto a separate hotfix branch from root
    repo.create_branch("hotfix", Some("HEAD~2")).unwrap();
    repo.checkout("hotfix").unwrap();
    repo.cherry_pick(&feat_c1).unwrap();
    assert!(repo.root().join("auth.txt").exists());
    repo.checkout("main").unwrap();

    // Log graph with filters
    let all_nodes = repo
        .commit_log_graph(&LogFilter {
            all_branches: true,
            ..Default::default()
        })
        .unwrap();
    assert!(all_nodes.len() >= 4);
    let merge_node = all_nodes.iter().find(|n| n.parents.len() == 2);
    assert!(merge_node.is_some(), "expected a merge commit in graph");

    let filtered = repo
        .commit_log_graph(&LogFilter {
            text: Some("jwt".into()),
            branch: Some("main".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].subject, "add jwt auth");

    // Interactive rebase plan
    let mut plan = InteractiveRebasePlan::new(
        "main~3",
        vec![
            RebaseStep {
                action: RebaseAction::Pick,
                commit_short: "aaaa111".into(),
                subject: "first".into(),
                new_message: None,
            },
            RebaseStep {
                action: RebaseAction::Pick,
                commit_short: "bbbb222".into(),
                subject: "second".into(),
                new_message: None,
            },
            RebaseStep {
                action: RebaseAction::Pick,
                commit_short: "cccc333".into(),
                subject: "third".into(),
                new_message: None,
            },
        ],
    );
    plan.reorder(2, 1).unwrap();
    plan.set_action(1, RebaseAction::Fixup).unwrap();
    plan.set_action(2, RebaseAction::Reword).unwrap();
    plan.validate().unwrap();
    assert_eq!(
        plan.render_todo(),
        "pick aaaa111 first\nfixup cccc333 third\nreword bbbb222 second\n"
    );

    // Invalid plan with leading squash must fail validation
    plan.set_action(0, RebaseAction::Squash).unwrap();
    assert!(plan.validate().is_err());
}

#[test]
fn checkout_and_reset_accept_revisions_and_refuse_options() {
    let (_dir, repo) = init_temp_repo("revs");
    let file = repo.root().join("a.txt");
    fs::write(&file, "1\n").unwrap();
    repo.stage_file("a.txt").unwrap();
    let first = repo.commit(&CommitOptions::new("first")).unwrap();
    fs::write(&file, "2\n").unwrap();
    repo.stage_file("a.txt").unwrap();
    repo.commit(&CommitOptions::new("second")).unwrap();

    repo.checkout_new_branch("from-first", Some(&first))
        .unwrap();
    assert_eq!(repo.current_branch().unwrap(), "from-first");
    assert_eq!(fs::read_to_string(&file).unwrap(), "1\n");

    repo.checkout("main").unwrap();
    repo.reset("HEAD~1", ResetMode::Hard).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "1\n");

    let clone_dir = TempDir::new("revs-clone");
    let clone = GitRepo::clone_repo(
        &repo.root().to_string_lossy(),
        &clone_dir.path().join("clone"),
    )
    .unwrap();
    clone
        .checkout_remote_branch("origin/from-first", None)
        .unwrap();
    assert_eq!(clone.current_branch().unwrap(), "from-first");
    assert_eq!(
        clone
            .run_git(&["rev-parse", "--abbrev-ref", "@{upstream}"])
            .unwrap()
            .trim(),
        "origin/from-first"
    );

    // `checkout -f --` would discard the local edit.
    fs::write(&file, "local edit\n").unwrap();
    let refused = |r: Result<(), VcsError>| matches!(r, Err(VcsError::InvalidRevision(_)));
    assert!(refused(repo.checkout("-f")));
    assert!(refused(repo.checkout_new_branch("forced", Some("-f"))));
    assert!(refused(clone.checkout_remote_branch("-f", Some("forced"))));
    assert!(refused(repo.reset("--hard", ResetMode::Soft).map(drop)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "local edit\n");
}

#[test]
fn three_way_auto_merge_and_conflict_resolution() {
    let base = "\
header
section_a = 1
middle_1
middle_2
section_b = 10
divider
footer
";
    // Ours edits section_a and footer; theirs edits section_b and footer (overlapping on footer only!)
    let ours = "\
header
section_a = 2
middle_1
middle_2
section_b = 10
divider
footer_ours
";
    let theirs = "\
header
section_a = 1
middle_1
middle_2
section_b = 20
divider
footer_theirs
";

    let merged = three_way_auto_merge(base, ours, theirs);
    assert!(merged.has_conflicts);
    assert_eq!(merged.auto_merged_hunks, 2); // section_a and section_b auto-merged!
    assert_eq!(merged.conflicts.len(), 1);
    assert_eq!(merged.conflicts[0].ours, "footer_ours");
    assert_eq!(merged.conflicts[0].base.as_deref(), Some("footer"));
    assert_eq!(merged.conflicts[0].theirs, "footer_theirs");
    assert!(merged.merged_text.contains("section_a = 2"));
    assert!(merged.merged_text.contains("section_b = 20"));

    // Parse generated diff3 markers and resolve with Both
    let parsed = parse_conflict_markers(&merged.merged_text);
    assert_eq!(parsed.conflicts().len(), 1);
    assert_eq!(parsed.conflicts()[0].base.as_deref(), Some("footer"));

    let mut choices = BTreeMap::new();
    choices.insert(0, ResolutionChoice::Both);
    let resolved = parsed.resolve(&choices).unwrap();
    assert_eq!(
        resolved,
        "header\nsection_a = 2\nmiddle_1\nmiddle_2\nsection_b = 20\ndivider\nfooter_ours\nfooter_theirs\n"
    );

    // Non-overlapping 3-way merge should succeed with zero conflicts
    let theirs_clean = "\
header
section_a = 1
middle_1
middle_2
section_b = 99
divider
footer
";
    let clean = three_way_auto_merge(base, ours, theirs_clean);
    assert!(!clean.has_conflicts);
    assert_eq!(clean.conflicts.len(), 0);
    assert_eq!(clean.auto_merged_hunks, 3);
    assert!(clean.merged_text.contains("section_a = 2"));
    assert!(clean.merged_text.contains("section_b = 99"));
    assert!(clean.merged_text.contains("footer_ours"));
}

#[test]
fn worktrees_lifecycle_and_changelists() {
    let (dir, repo) = init_temp_repo("worktree");
    fs::write(repo.root().join("README.md"), "# GLCode\n").unwrap();
    repo.stage_file("README.md").unwrap();
    repo.commit(&CommitOptions::new("init")).unwrap();

    let initial = repo.list_worktrees().unwrap();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].branch.as_deref(), Some("main"));

    let wt_path = dir.path().parent().unwrap().join(format!(
        "{}-agent-wt",
        dir.path().file_name().unwrap().to_string_lossy()
    ));
    let _ = fs::remove_dir_all(&wt_path);

    let wt_info = repo
        .add_worktree(&wt_path, "agent/task-1", true)
        .expect("add worktree");
    assert_eq!(wt_info.branch.as_deref(), Some("agent/task-1"));
    assert_eq!(repo.list_worktrees().unwrap().len(), 2);

    // Opening the linked worktree directly must detect its branch cleanly via `.git` file!
    let wt_repo = GitRepo::open(&wt_path).unwrap();
    assert_eq!(wt_repo.current_branch().unwrap(), "agent/task-1");

    repo.remove_worktree(&wt_path, true)
        .expect("remove worktree");
    assert_eq!(repo.list_worktrees().unwrap().len(), 1);
    let _ = fs::remove_dir_all(&wt_path);

    // ChangelistManager unit check
    let mut clm = ChangelistManager::new();
    clm.create("Auth Refactor", "Split JWT middleware").unwrap();
    clm.assign_file("src/auth.rs", "Auth Refactor").unwrap();
    clm.assign_file("src/main.rs", ChangelistManager::DEFAULT_NAME)
        .unwrap();
    assert_eq!(
        clm.changelist_for_file("src/auth.rs"),
        Some("Auth Refactor")
    );
    clm.delete("Auth Refactor").unwrap();
    // Deleting moves files back to default changelist.
    assert_eq!(
        clm.changelist_for_file("src/auth.rs"),
        Some(ChangelistManager::DEFAULT_NAME)
    );
}

#[test]
fn semantic_graph_layout_merge_flow_details_tags_and_mutations() {
    let (_dir, repo) = init_temp_repo("semantic-graph");
    fs::write(repo.root().join("base.txt"), "v1\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit(&CommitOptions::new("initial base")).unwrap();

    // Branch off `feature/seo` and make 2 commits
    repo.checkout_new_branch("feature/seo", None).unwrap();
    fs::write(repo.root().join("seo.txt"), "rule1\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit(&CommitOptions::new("add seo rule 1")).unwrap();
    fs::write(repo.root().join("seo.txt"), "rule1\nrule2\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit(&CommitOptions::new("add seo rule 2")).unwrap();

    // Advance `main` concurrently so merge creates a real merge commit
    repo.checkout("main").unwrap();
    fs::write(repo.root().join("main.txt"), "home\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit(&CommitOptions::new("update main")).unwrap();

    // Merge feature/seo into main with --no-ff, then delete feature/seo to prove hint retention!
    repo.merge_with_options(
        "feature/seo",
        &glcode_vcs::MergeOptions {
            no_ff: true,
            ..Default::default()
        },
    )
    .unwrap();
    repo.delete_branch("feature/seo", false).unwrap();

    // Tag the merge commit
    repo.create_tag("v1.0.0", None, Some("First release"))
        .unwrap();

    let layout = repo
        .commit_graph_layout(&LogFilter {
            all_branches: true,
            limit: Some(50),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(layout.rows.len(), 5);
    assert_eq!(layout.head_row, Some(0));

    // Merge commit at row 0 must sit on mainline lane 0 and carry MergeInfo with 2 merged commits!
    let merge_row = &layout.rows[0];
    assert!(merge_row.is_merge);
    assert!(merge_row.is_head);
    assert_eq!(merge_row.lane, 0);
    let mi = merge_row.merge_info.as_ref().expect("merge_info populated");
    assert_eq!(mi.source_label, "feature/seo");
    assert_eq!(mi.target_label, "main");
    assert_eq!(mi.merged_commit_count, 2);
    assert!(merge_row
        .edges_out
        .iter()
        .any(|e| e.kind == glcode_vcs::EdgeKind::MergeIn));

    // Merged commits retain `feature/seo` branch_hint even after the branch was deleted!
    for &mr in &mi.merged_rows {
        assert_eq!(layout.rows[mr].branch_hint.as_deref(), Some("feature/seo"));
        assert_ne!(layout.rows[mr].lane, 0);
    }

    // Lineage highlight on merge commit captures the exact 2 merged commits!
    let hl = layout.lineage_of(0);
    assert_eq!(hl.merge_loop_rows.len(), 2);

    // Commit details on merge commit must report `seo.txt` via `-m --first-parent`!
    let detail = repo.commit_details(&merge_row.hash).unwrap();
    assert!(detail.files.iter().any(|f| f.path == "seo.txt"));

    // Tags, detailed branches, rename, reset, revert, remotes
    let tags = repo.tags().unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].name, "v1.0.0");
    repo.delete_tag("v1.0.0").unwrap();
    assert!(repo.tags().unwrap().is_empty());

    let branches = repo.branches_detailed(true).unwrap();
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].name, "main");
    assert!(branches[0].is_current);

    repo.add_remote("origin", "https://example.com/repo.git")
        .unwrap();
    assert_eq!(repo.remotes().unwrap().len(), 1);
    repo.remove_remote("origin").unwrap();
    assert!(repo.remotes().unwrap().is_empty());

    assert_eq!(repo.repo_state(), glcode_vcs::RepoOpState::Clean);
}

#[test]
fn interactive_rebase_covers_whole_range_and_rewords() {
    let (_dir, repo) = init_temp_repo("irebase");
    let commit = |name: &str| {
        fs::write(repo.root().join(name), name).unwrap();
        repo.run_git(&["add", name]).unwrap();
        repo.run_git(&["commit", "-m", &format!("add {name}")])
            .unwrap();
    };
    commit("base.txt");
    let base = repo
        .run_git(&["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    for i in 0..60 {
        commit(&format!("f{i}.txt"));
    }

    // More than the 50 commits the old dialog loaded: every commit must be in the plan.
    let steps = repo.interactive_rebase_steps(&base).unwrap();
    assert_eq!(steps.len(), 60);
    assert_eq!(steps[0].subject, "add f0.txt");

    // A plan that silently omits commits is refused instead of dropping them.
    let truncated = InteractiveRebasePlan::new(base.clone(), steps[10..].to_vec());
    assert!(repo.execute_interactive_rebase(&truncated).is_err());
    assert_eq!(
        repo.run_git(&["rev-list", "--count", &format!("{base}..HEAD")])
            .unwrap()
            .trim(),
        "60"
    );

    // Reword with a real new message.
    let mut plan = InteractiveRebasePlan::new(base.clone(), steps);
    plan.set_action(59, RebaseAction::Reword).unwrap();
    plan.steps[59].new_message = Some("renamed last commit".into());
    plan.set_action(0, RebaseAction::Drop).unwrap();
    repo.execute_interactive_rebase(&plan).unwrap();
    assert_eq!(
        repo.run_git(&["log", "-1", "--format=%s"]).unwrap().trim(),
        "renamed last commit"
    );
    assert!(
        !repo.root().join("f0.txt").exists(),
        "dropped commit removed"
    );
    assert_eq!(
        repo.run_git(&["rev-list", "--count", &format!("{base}..HEAD")])
            .unwrap()
            .trim(),
        "59"
    );

    // Revisions are never parsed as options or pathspecs.
    fs::write(repo.root().join("f1.txt"), "local edit").unwrap();
    assert!(repo.checkout(".").is_err());
    assert_eq!(
        fs::read_to_string(repo.root().join("f1.txt")).unwrap(),
        "local edit"
    );
}

#[test]
fn partial_unstage_revert_and_diff_lines_that_look_like_headers() {
    use glcode_vcs::parse_unified_diff;
    let (_dir, repo) = init_temp_repo("partial-rev");
    let file = repo.root().join("q.sql");
    fs::write(&file, "-- keep\nSELECT 1;\n-- note\nSELECT 2;\nSELECT 3;\n").unwrap();
    repo.run_git(&["add", "q.sql"]).unwrap();
    repo.run_git(&["commit", "-m", "init"]).unwrap();

    // Remove the `-- note` comment line and change two statements.
    fs::write(&file, "-- keep\nSELECT 1;\nSELECT 20;\nSELECT 30;\n").unwrap();
    let raw = repo.diff_file("q.sql", false).unwrap();
    let parsed = parse_unified_diff(&raw);
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        parsed[0].old_path, "q.sql",
        "`--- note` must not be read as a header"
    );
    let hunk = &parsed[0].hunks[0];
    assert!(hunk.lines.iter().any(|l| l.content == "-- note"));

    // Stage everything, then unstage only the `SELECT 3` -> `SELECT 30` change.
    repo.run_git(&["add", "q.sql"]).unwrap();
    let staged = parse_unified_diff(&repo.diff_file("q.sql", true).unwrap());
    let h = &staged[0].hunks[0];
    let pick: Vec<usize> = h
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.content.contains("SELECT 3"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(pick.len(), 2);
    repo.unstage_hunk("q.sql", h, Some(&pick)).unwrap();
    let index_text = repo.run_git(&["show", ":q.sql"]).unwrap();
    // Removed lines precede added ones in the hunk, so the restored line lands before
    // `SELECT 20` (the same result as `git reset -p` line selection).
    assert_eq!(index_text, "-- keep\nSELECT 1;\nSELECT 3;\nSELECT 20;\n");

    // Revert only the `SELECT 20` line in the worktree back to the index version.
    fs::write(&file, "-- keep\nSELECT 1;\nSELECT 20;\nSELECT 30;\n").unwrap();
    repo.run_git(&["add", "q.sql"]).unwrap();
    fs::write(&file, "-- keep\nSELECT 1;\nSELECT 200;\nSELECT 300;\n").unwrap();
    let wt = parse_unified_diff(&repo.diff_file("q.sql", false).unwrap());
    let h = &wt[0].hunks[0];
    let pick: Vec<usize> = h
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.content.starts_with("SELECT 20"))
        .map(|(i, _)| i)
        .collect();
    repo.revert_hunk("q.sql", h, Some(&pick)).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "-- keep\nSELECT 1;\nSELECT 20;\nSELECT 300;\n"
    );
}

#[test]
fn non_ascii_and_spaced_paths_survive_status_diff_and_renames() {
    let (_dir, repo) = init_temp_repo("unicode-paths");
    let name = "докs/мой файл.go";
    fs::create_dir_all(repo.root().join("докs")).unwrap();
    fs::write(repo.root().join(name), "package a\n").unwrap();
    repo.run_git(&["add", "-A"]).unwrap();
    repo.run_git(&["commit", "-m", "add"]).unwrap();
    fs::write(repo.root().join(name), "package a\n// more\n").unwrap();
    // ` => ` is how git abbreviates renames; Windows file names cannot contain `>`.
    let target = if cfg!(windows) {
        "докs/a = b.go"
    } else {
        "докs/a => b.go"
    };
    repo.run_git(&["mv", "докs/мой файл.go", target]).unwrap();
    repo.run_git(&["commit", "-am", "rename"]).unwrap();

    let files = repo.diff_refs("HEAD~1", Some("HEAD"), None).unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].path, target);
    assert_eq!(files[0].orig_path.as_deref(), Some(name));
    assert_eq!(files[0].additions, Some(1));
    let st = repo.status().unwrap();
    assert!(st.is_empty(), "{st:?}");
}
