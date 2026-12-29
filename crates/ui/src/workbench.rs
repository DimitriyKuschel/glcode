//! Backend-agnostic IDE workbench state & controller.
//!
//! Zero GUI toolkit dependencies — drives both the headless snapshot test engine
//! and pluggable native frontends (GTK3/Cairo today, GPUI/Slint drop-in seam per ADR-0001).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use glcode_common::paths::verbatim_to_plain;
use glcode_core::agents::{detect_ai_harnesses_fast, AgentSessionManager, DetectedHarness};
use glcode_core::gitlab::{lint_gitlab_ci, parse_gitlab_ci_yml, CiLintIssue, GitLabCiConfig};
use glcode_core::http_client::{
    execute_http_plain, parse_http_file, HttpRequestSpec, HttpResponse,
};
use glcode_core::idea_import::import_from_idea_dir;
use glcode_core::keymaps::{DoubleShiftDetector, Keymap, KeymapPreset, VimState};
use glcode_core::l10n::{Locale, Localizer};
use glcode_core::linters::{Diagnostic, DiagnosticSeverity};
use glcode_core::profiler::ProfileSnapshot;
use glcode_core::project::{detect_project, ProjectDetection};
use glcode_core::run_config::{
    auto_discover_run_configs, delete_run_config, execute_run_config, load_run_configs,
    save_run_config, RunConfiguration,
};
use glcode_core::security::PerfMonitor;
use glcode_core::settings::{EditorSettings, Settings, TerminalSettings};
use glcode_core::state::{
    Bookmark, ProjectTrustState, SavedTabGroup, SavedWorkspaceLayout, WorkspaceStateDb,
};
use glcode_core::themes::{builtin_themes, find_theme, Theme};
use glcode_dap::BreakpointManager;
use glcode_db::{
    db_secret_key_for, discover_datasources_from_workspace, load_saved_datasources,
    save_datasources, ConnectionConfig, DatabaseManager, QueryResult,
};
use glcode_docker::{
    discover_compose_files, parse_compose_file, ComposeProject, ContainerRuntime, DockerClient,
};
use glcode_editor::{
    apply_markdown_format, find_all_in_buffer, surround_with, toggle_task_checkbox, CursorSet,
    DiskStamp, DocumentFindOptions, DocumentMatch, EditorDocument, EditorLanguage, GenerateKind,
    InlayHint, InlayHintKind, LiveTemplateEngine, MarkdownViewMode, MdFormatAction, MoveDirection,
    Selection, SurroundKind, TextEdit,
};
use glcode_index::frameworks::InspectionSeverity;
use glcode_index::metadata::RunLineMarker;
#[cfg(not(test))]
use glcode_index::persistence::{serialize_index, write_cache_bytes_atomic};
use glcode_index::refactor::{
    format_code_builtin, optimize_imports_text, plan_reference_updates, plan_rename_symbol,
    MovePlan, PathMove, ProjectSnapshot, RefactorPlan,
};
use glcode_index::replace::{FindInFilesQuery, ReplacePreview, TodoItem};
use glcode_index::scanner::{ManifestResult, ScanConfig};
use glcode_index::search::{IndexState, SearchResponse, SearchScope};
use glcode_index::trigram::FindReport;
use glcode_index::watcher::{WatchDelta, WorkspaceWatcher};
use glcode_index::{IndexReport, WorkspaceIndex};
use glcode_k8s::KubeConfig;
use glcode_lsp::{FileChangeKind, GoTestRunner, LspEvent, LspManager, TestTree, WatchedFileChange};
use glcode_plugin_host::{HostError, PluginHost, PluginState, MARKDOWN_PLUGIN_ID};
use glcode_vcs::{
    compute_gutter_changes, BlameLine, BranchDetail, CommitGraphNode, FileStatus, FileStatusKind,
    GitRepo, GraphLayout, GutterDiffHunk, LogFilter, RemoteInfo, RepoOpState, StashEntry, TagInfo,
};

use crate::code_sense::{
    self, editor_lang_to_lsp_id, line_col_1based_to_byte, lsp_workspace_edit_to_refactor_plan,
    try_external_formatter, CompletionCandidate, ContextAction, UsageHit,
};

use crate::fileops::{
    self, is_same_or_inside, move_path, remap_rel_path, remove_recursive, validate_entry_name,
    NameError, TransferMode,
};
use crate::layout::{DockLayout, SplitOrientation, ToolWindowId};
pub use crate::tabs::compute_tab_drop_index;
use crate::tabs::{
    assign_tab_to_group as assign_tab_to_group_impl, default_group_color, move_tab_with_groups,
    normalize_tab_order, remove_tab_from_group as remove_tab_from_group_impl, TabGroup, TabMeta,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectTreeMode {
    Files,
    Changed,
    OpenOnly,
}

/// How a gutter run marker is executed.
pub enum GutterRun {
    /// `go test -json` for a test/benchmark marker (blocking: run it off the UI thread).
    GoTest {
        runner: GoTestRunner,
        workspace_root: PathBuf,
        marker: RunLineMarker,
    },
    /// Anything else runs as a regular (streaming) run configuration.
    Config(RunConfiguration),
}

/// Maximum size of the Run tool window output kept in memory.
pub const RUN_OUTPUT_CAP_BYTES: usize = 2 * 1024 * 1024;

/// What formatting a file did.
#[derive(Debug, PartialEq, Eq)]
enum FormatOutcome {
    Changed,
    Unchanged,
    /// The external formatter rejected the file (a syntax error); it stays as it is.
    Rejected(String),
    /// No tab, a read-only tab or a large file preview.
    Skipped,
}

/// The edits that turn `old` into `new` line by line. A formatter returns the whole text, and
/// one edit replacing all of it would move every caret; with line edits a caret outside the
/// changed lines keeps its place, and one on a changed line stays on it. Falls back to that one
/// edit when lines cannot express the change (a final line break added or removed).
///
/// Line breaks in the edits are `\n`: the document writes inserted text with its own line
/// break, so the file keeps its line endings whatever the formatter prints. Lines that differ
/// only in their line break are left alone.
fn line_edits(old: &str, new: &str) -> Vec<TextEdit> {
    let new = new.replace("\r\n", "\n");
    let old_starts: Vec<usize> = std::iter::once(0)
        .chain(old.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let start_of = |line: usize| old_starts.get(line).copied().unwrap_or(old.len());
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let mut edits = Vec::new();
    for hunk in glcode_vcs::compute_gutter_changes(old, &new) {
        let old_from = hunk.old_start_line as usize - 1;
        let new_from = hunk.start_line as usize - 1;
        let mut text = match hunk.new_count as usize {
            0 => String::new(),
            n => new_lines
                .get(new_from..new_from + n)
                .map(|lines| lines.concat())
                .unwrap_or_default(),
        };
        let start = start_of(old_from);
        let mut end = start_of(old_from + hunk.old_count as usize);
        // A caret inside a replaced range lands at its end: keep the last line break out of
        // both sides, so a caret on a reformatted line stays on it.
        let old_break = [&b"\r\n"[..], b"\n"]
            .into_iter()
            .find(|br| old.as_bytes()[start..end].ends_with(br))
            .map_or(0, <[u8]>::len);
        if old_break > 0 && text.ends_with('\n') {
            end -= old_break;
            text.pop();
        }
        edits.push(TextEdit::new(start, end, text));
    }
    let mut applied = old.to_string();
    for edit in edits.iter().rev() {
        applied.replace_range(edit.start..edit.end, &edit.new_text);
    }
    if applied.replace("\r\n", "\n") == new {
        edits
    } else {
        vec![TextEdit::new(0, old.len(), new)]
    }
}

/// Outcome of [`WorkbenchState::save_all_dirty_files`] and [`WorkbenchState::save_all_files`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveAllReport {
    /// Relative paths that were written successfully.
    pub saved: Vec<String>,
    /// `(relative path, error)` for every dirty tab that could not be written.
    pub failed: Vec<(String, String)>,
    /// The status message for a file Save All wrote without reformatting it because its
    /// formatter rejected it.
    pub not_reformatted: Option<String>,
}

/// An open editor buffer tab inside the workbench.
pub struct OpenTab {
    pub rel_path: String,
    pub doc: EditorDocument,
    /// Cached `HEAD` file text (or `""` for new/untracked files inside a Git repo) for instant
    /// live in-memory gutter/minimap diffs and single-hunk rollback without spawning `git`.
    pub vcs_base_text: Option<String>,
    pub gutter_diff: Vec<GutterDiffHunk>,
    pub blame: Vec<BlameLine>,
    pub scroll_line: usize,
    pub noticed_external_stamp: Option<DiskStamp>,
    pub pinned: bool,
    pub group_id: Option<String>,
}

impl TabMeta for OpenTab {
    fn is_pinned(&self) -> bool {
        self.pinned
    }
    fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
    }
    fn group_id(&self) -> Option<&str> {
        self.group_id.as_deref()
    }
    fn set_group_id(&mut self, gid: Option<String>) {
        self.group_id = gid;
    }
}

/// Summary of external filesystem and Git changes synchronized into the workbench.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskSyncReport {
    pub reloaded_tabs: Vec<String>,
    pub closed_tabs: Vec<String>,
    pub dirty_conflicts: Vec<String>,
    pub git_changed: bool,
    pub fs_changed: bool,
}

impl DiskSyncReport {
    pub fn any_change(&self) -> bool {
        !self.reloaded_tabs.is_empty()
            || !self.closed_tabs.is_empty()
            || !self.dirty_conflicts.is_empty()
            || self.git_changed
            || self.fs_changed
    }
}

/// State of the Double-Shift Search Everywhere modal overlay.
#[derive(Debug, Clone)]
pub struct SearchModalState {
    pub open: bool,
    pub query: String,
    pub scope: SearchScope,
    pub selected: usize,
    pub response: Option<SearchResponse>,
}

impl Default for SearchModalState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            scope: SearchScope::All,
            selected: 0,
            response: None,
        }
    }
}

/// State of Find & Replace in Files modal/panel.
#[derive(Debug, Clone, Default)]
pub struct FindModalState {
    pub open: bool,
    pub query: FindInFilesQuery,
    pub replacement: String,
    pub report: Option<FindReport>,
    pub replace_preview: Option<ReplacePreview>,
}

/// A saved navigation point for JetBrains Back/Forward (`Ctrl+Alt+Left/Right`) and Last Edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavLocation {
    pub rel_path: String,
    pub line: u32,
    pub column: u32,
}

/// Progress update emitted while loading a workspace (used by the GUI loading splash window).
#[derive(Debug, Clone)]
pub struct WorkspaceLoadProgress {
    pub fraction: f64,
    pub stage_key: &'static str,
    pub detail: String,
}

/// Complete live IDE workbench state bridging all 13 backend crates.
pub struct WorkbenchState {
    pub workspace_root: PathBuf,
    pub detection: ProjectDetection,
    pub default_project_name: String,
    pub custom_project_title: Option<String>,
    pub settings: Settings,
    pub theme: Theme,
    pub keymap: Keymap,
    pub double_shift: DoubleShiftDetector,
    pub vim: VimState,
    pub l10n: Localizer,
    pub layout: DockLayout,
    pub trust_state: ProjectTrustState,
    pub state_db: WorkspaceStateDb,
    pub perf: PerfMonitor,

    pub index: WorkspaceIndex,
    pub index_state: IndexState,
    pub last_index_ms: f64,
    /// Total wall-clock time taken to open and hydrate this workspace (in milliseconds).
    pub startup_load_ms: f64,
    fs_watcher: WorkspaceWatcher,
    pub run_configs: Vec<RunConfiguration>,
    pub auto_run_configs: Vec<RunConfiguration>,
    pub active_run_config_id: Option<String>,
    pub todos: Vec<TodoItem>,
    pub lsp: LspManager,

    pub open_tabs: Vec<OpenTab>,
    pub tab_groups: Vec<TabGroup>,
    next_tab_group_seq: u64,
    pub active_tab: usize,
    pub secondary_tab: Option<usize>,
    pub project_tree_mode: ProjectTreeMode,
    pub markdown_view_mode: MarkdownViewMode,

    // JetBrains Navigation, Bookmarks, Usages & In-File Find
    pub bookmarks: Vec<Bookmark>,
    pub nav_back: Vec<NavLocation>,
    pub nav_forward: Vec<NavLocation>,
    pub edit_locations: Vec<NavLocation>,
    pub recent_files: Vec<String>,
    pub last_usages_symbol: String,
    pub last_usages: Vec<UsageHit>,
    pub in_file_find_query: String,
    pub in_file_find_opts: DocumentFindOptions,
    pub in_file_matches: Vec<DocumentMatch>,
    /// `(tab path, content version)` that `in_file_matches` was computed for. Byte offsets
    /// from another tab or an older buffer revision must never be applied.
    in_file_matches_key: Option<(String, u64)>,
    /// Content version of each tab last sent to the language servers.
    lsp_synced_versions: HashMap<String, u64>,
    /// HEAD commit the tabs' cached `vcs_base_text` was read from.
    vcs_head_oid: Option<String>,

    pub search_modal: SearchModalState,
    pub find_modal: FindModalState,

    pub diagnostics: Vec<Diagnostic>,
    pub breakpoints: BreakpointManager,
    pub last_test_tree: Option<TestTree>,
    pub last_run_output: String,

    pub git_repo: Option<GitRepo>,
    pub git_branch: Option<String>,
    pub git_status: Vec<FileStatus>,
    pub git_log: Vec<CommitGraphNode>,
    pub git_graph: GraphLayout,
    pub git_log_filter: LogFilter,
    pub git_branches: Vec<BranchDetail>,
    pub git_tags: Vec<TagInfo>,
    pub git_remotes: Vec<RemoteInfo>,
    pub git_stashes: Vec<StashEntry>,
    pub git_recent_branches: Vec<String>,
    pub git_favorite_branches: BTreeSet<String>,
    pub git_repo_state: RepoOpState,
    pub show_git_blame: bool,
    git_state_stamp: Vec<Option<DiskStamp>>,
    /// The workspace was opened from the index cache without verification (see
    /// [`WorkbenchState::open_workspace_deferred_with_progress`]).
    verify_pending: bool,

    pub db_manager: DatabaseManager,
    pub db_datasources: Vec<ConnectionConfig>,
    pub active_db_id: String,
    pub last_db_result: Option<QueryResult>,

    pub docker_client: DockerClient,
    pub docker_compose: Option<ComposeProject>,
    pub k8s_config: Option<KubeConfig>,

    pub gitlab_ci: Option<GitLabCiConfig>,
    pub gitlab_ci_issues: Vec<CiLintIssue>,

    pub plugins_dir: PathBuf,
    pub plugin_host: PluginHost,
    pub ai_harnesses: Vec<DetectedHarness>,
    pub ai_sessions: AgentSessionManager,

    pub http_requests: Vec<HttpRequestSpec>,
    pub last_http_response: Option<HttpResponse>,
    pub profiler_snapshot: Option<ProfileSnapshot>,

    pub status_message: String,
    /// Directories created from the Project view that hold no indexed files yet (shown as empty folders).
    pub extra_dirs: BTreeSet<String>,
    /// Added to the editor and terminal font sizes by Ctrl+mouse wheel and Increase / Decrease
    /// Font Size, in pixels. Not saved: Reset Font Size or a restart returns to the set sizes.
    pub font_zoom: f32,
}

impl WorkbenchState {
    /// Opens a workspace directory and hydrates index, settings, state DB, Git, DB, Docker, K8s, plugins, and AI harnesses.
    pub fn open_workspace(root: &Path) -> Result<Self, String> {
        Self::open_workspace_with_progress(root, |_| {})
    }

    /// Opens a workspace directory while reporting incremental [`WorkspaceLoadProgress`] updates.
    pub fn open_workspace_with_progress<F>(root: &Path, on_progress: F) -> Result<Self, String>
    where
        F: FnMut(WorkspaceLoadProgress),
    {
        Self::open_workspace_with_progress_mode(root, on_progress, false)
    }

    /// Instant-open variant used by the desktop GUI: when `.glcode/index.bin` is valid, the
    /// workspace opens from it without walking the tree, and `git status`/graph and the TODO
    /// scan are skipped. The caller must then run [`Self::deferred_verification_job`] off the
    /// UI thread and hand its result to [`Self::apply_deferred_verification`]. On a spinning
    /// disk with a cold cache this turns seconds of seeks into one file read.
    pub fn open_workspace_deferred_with_progress<F>(
        root: &Path,
        on_progress: F,
    ) -> Result<Self, String>
    where
        F: FnMut(WorkspaceLoadProgress),
    {
        Self::open_workspace_with_progress_mode(root, on_progress, true)
    }

    fn open_workspace_with_progress_mode<F>(
        root: &Path,
        on_progress: F,
        defer: bool,
    ) -> Result<Self, String>
    where
        F: FnMut(WorkspaceLoadProgress),
    {
        let state_db = user_state_db_path()
            .and_then(|p| WorkspaceStateDb::open(&p).ok())
            .or_else(|| WorkspaceStateDb::open_in_memory().ok())
            .ok_or("failed to initialize workspace state SQLite")?;
        Self::open_workspace_with_state_db_progress(root, state_db, on_progress, defer)
    }

    /// Opens a workspace directory backed by an explicit [`WorkspaceStateDb`] (used by tests and isolated sessions).
    pub fn open_workspace_with_state_db(
        root: &Path,
        state_db: WorkspaceStateDb,
    ) -> Result<Self, String> {
        Self::open_workspace_with_state_db_progress(root, state_db, |_| {}, false)
    }

    fn open_workspace_with_state_db_progress<F>(
        root: &Path,
        state_db: WorkspaceStateDb,
        mut on_progress: F,
        defer: bool,
    ) -> Result<Self, String>
    where
        F: FnMut(WorkspaceLoadProgress),
    {
        let t0 = Instant::now();
        let report_step = |cb: &mut F, fraction: f64, stage_key: &'static str, detail: String| {
            startup_trace(t0, stage_key);
            cb(WorkspaceLoadProgress {
                fraction,
                stage_key,
                detail,
            });
        };

        report_step(
            &mut on_progress,
            0.06,
            "load-stage-init",
            root.display().to_string(),
        );
        let canonical = fs::canonicalize(root).map_err(|e| format!("open workspace: {e}"))?;
        let user_settings = user_settings_path();
        // Restricted Mode: until the user trusts the project, nothing the repository ships is
        // applied or executed — not its `.glcode/settings.toml`, not its saved data sources
        // (which may reference `env:` secrets and point at foreign hosts), not language
        // servers (rust-analyzer runs build scripts and proc-macros on open).
        let trust_state = state_db.trust_state(&canonical);
        let trusted = trust_state == ProjectTrustState::Trusted;
        let settings = Settings::load_layered(
            user_settings.as_deref(),
            trusted.then_some(canonical.as_path()),
        );
        let theme = find_theme(&settings.theme);
        let keymap = Keymap::with_overrides(
            KeymapPreset::parse(&settings.keymap),
            &settings.keymap_overrides,
        );
        let l10n = Localizer::new(Locale::parse(&settings.locale));
        let markdown_view_mode = MarkdownViewMode::parse(&settings.markdown_view_mode);
        let _ = state_db.record_recent_project(&canonical);

        report_step(&mut on_progress, 0.16, "load-stage-detect", String::new());
        let mut detection = detect_project(&canonical);
        let default_project_name = detection.name.clone();
        let custom_project_title = state_db.project_title(&canonical);
        if let Some(ref custom) = custom_project_title {
            detection.name = custom.clone();
        }

        report_step(
            &mut on_progress,
            0.22,
            "load-stage-index",
            detection.name.clone(),
        );
        let scan_cfg = ScanConfig {
            max_file_bytes: settings.indexer.max_file_size_mb * 1024 * 1024,
            excluded_dirs: settings.indexer.excluded_dirs.clone(),
            respect_gitignore: settings.indexer.respect_gitignore,
        };
        let cache_path = canonical.join(".glcode/index.bin");
        let git_log_filter = LogFilter {
            all_branches: true,
            limit: Some(250),
            ..Default::default()
        };

        let plugins_dir = default_user_plugins_dir();

        // Run the 3 heaviest independent startup lanes concurrently:
        //   Lane A (this thread + rayon pool): stat-fast incremental 3-layer index + trigram-pruned TODOs + `.http`
        //   Lane B (scoped thread + nested parallel git queries): Git repo, status, commit graph, branches, tags, remotes, stashes, reflog
        //   Lane C (scoped thread): Run/Build configs, DB datasources, Docker Compose, K8s kubeconfig, GitLab CI, built-in + installed plugins, fast AI harness detection
        let (index_bundle, git_bundle, services_bundle) = std::thread::scope(|scope| {
            let root_git = &canonical;
            let filter_git = &git_log_filter;
            let git_handle = scope.spawn(move || {
                let repo = GitRepo::open(root_git).ok();
                let snap = match repo.as_ref() {
                    // Branch and merge/rebase state are a few small reads; status, the graph
                    // and the branch list come from the deferred verification.
                    Some(r) if defer => GitSnapshot {
                        branch: r.current_branch().ok(),
                        repo_state: r.repo_state(),
                        ..GitSnapshot::default()
                    },
                    Some(r) => fetch_git_snapshot_parallel(r, filter_git),
                    None => GitSnapshot::default(),
                };
                startup_trace(t0, "lane git done");
                (repo, snap)
            });

            let root_svc = &canonical;
            let det_svc = &detection;
            let plugins_dir_svc = &plugins_dir;
            let disabled_plugins_svc = &settings.disabled_plugins;
            let svc_handle = scope.spawn(move || {
                let run_configs = load_run_configs(root_svc);
                let auto_run_configs = auto_discover_run_configs(root_svc, det_svc);
                startup_trace(t0, "lane services: run configs");

                let mut db_manager = DatabaseManager::new();
                db_manager.set_workspace_root(root_svc);
                let mut db_datasources = if trusted {
                    load_saved_datasources(root_svc)
                } else {
                    Vec::new()
                };
                for ds in discover_datasources_from_workspace(root_svc) {
                    if !db_datasources.iter().any(|existing| existing.id == ds.id) {
                        db_datasources.push(ds);
                    }
                }
                let scratch =
                    ConnectionConfig::sqlite_memory("scratch-sqlite", "SQLite Scratch Console");
                if !db_datasources.iter().any(|c| c.id == scratch.id) {
                    db_datasources.push(scratch);
                }
                for ds in &db_datasources {
                    db_manager.add_connection(ds.clone());
                }
                let active_db_id = db_datasources
                    .first()
                    .map(|d| d.id.clone())
                    .unwrap_or_else(|| "scratch-sqlite".to_string());

                startup_trace(t0, "lane services: datasources");
                let docker_client = DockerClient::new(ContainerRuntime::DockerEngine);
                let docker_compose = discover_compose_files(root_svc)
                    .into_iter()
                    .next()
                    .and_then(|p| parse_compose_file(&p).ok());

                startup_trace(t0, "lane services: docker compose");
                let k8s_config = KubeConfig::discover_default().ok();
                startup_trace(t0, "lane services: kubeconfig");

                let (gitlab_ci, gitlab_ci_issues) =
                    match fs::read_to_string(root_svc.join(".gitlab-ci.yml")) {
                        Ok(raw) => {
                            let parsed = parse_gitlab_ci_yml(&raw);
                            let issues = lint_gitlab_ci(&parsed);
                            (Some(parsed), issues)
                        }
                        Err(_) => (None, Vec::new()),
                    };

                let plugin_host = PluginHost::with_builtins()
                    .map(|mut host| {
                        #[cfg(not(test))]
                        {
                            let _ = host.load_installed_dir(plugins_dir_svc);
                        }
                        #[cfg(test)]
                        let _ = plugins_dir_svc;
                        host.apply_disabled_plugins(disabled_plugins_svc);
                        host
                    })
                    .map_err(|e| e.to_string());
                startup_trace(t0, "lane services: gitlab ci + plugins");
                let ai_harnesses = detect_ai_harnesses_fast();
                startup_trace(t0, "lane services: ai harnesses (done)");

                (
                    run_configs,
                    auto_run_configs,
                    db_manager,
                    db_datasources,
                    active_db_id,
                    docker_client,
                    docker_compose,
                    k8s_config,
                    gitlab_ci,
                    gitlab_ci_issues,
                    plugin_host,
                    ai_harnesses,
                )
            });

            // Lane A: Index + trigram-pruned TODOs + `.http` discovery + watcher seeded from manifest (0 extra walks)
            let cached = if defer {
                WorkspaceIndex::open_cached(&canonical, &cache_path).ok()
            } else {
                None
            };
            let idx_res = match cached {
                Some((index, report)) => Ok((index, report, None)),
                None => {
                    WorkspaceIndex::open_or_build_with_manifest(&canonical, &cache_path, &scan_cfg)
                        .map(|(index, report, manifest)| (index, report, Some(manifest)))
                }
            }
            .inspect(|_| startup_trace(t0, "lane index: open"))
            .map_err(|e| format!("index workspace: {e}"))
            .map(|(index, report, manifest)| {
                let verify_pending = manifest.is_none();
                // From an unverified cache the TODO scan would read every candidate file
                // from disk: it runs with the deferred verification instead.
                let todos = if verify_pending {
                    Vec::new()
                } else {
                    index.todos()
                };
                let http_requests = collect_http_requests(&index);
                let fs_watcher = match &manifest {
                    Some(m) => {
                        WorkspaceWatcher::from_manifest(canonical.clone(), Duration::ZERO, m)
                    }
                    None => WorkspaceWatcher::unseeded(canonical.clone(), Duration::ZERO),
                };
                let Some(manifest) = manifest else {
                    return (
                        index,
                        report,
                        todos,
                        http_requests,
                        fs_watcher,
                        verify_pending,
                    );
                };
                let _ = &manifest;

                // Persist `.glcode/index.bin` asynchronously on a background thread so subsequent
                // project opens reuse the stat-fast binary cache with 0 ms startup I/O penalty!
                #[cfg(not(test))]
                if report.indexed_files > 0 || report.removed_files > 0 || !cache_path.exists() {
                    let bytes = serialize_index(&index);
                    let path_owned = cache_path.clone();
                    let _ = std::thread::Builder::new()
                        .name("glcode-index-save".into())
                        .spawn(move || {
                            let _ = write_cache_bytes_atomic(&bytes, &path_owned);
                        });
                }

                (
                    index,
                    report,
                    todos,
                    http_requests,
                    fs_watcher,
                    verify_pending,
                )
            });

            report_step(&mut on_progress, 0.68, "load-stage-git", String::new());
            let git_out = git_handle
                .join()
                .unwrap_or_else(|_| (None, GitSnapshot::default()));
            report_step(&mut on_progress, 0.84, "load-stage-services", String::new());
            let svc_out = svc_handle.join().expect("services loader thread panicked");
            (idx_res, git_out, svc_out)
        });

        let (index, report, todos, http_requests, fs_watcher, verify_pending) = index_bundle?;
        let last_index_ms = report.elapsed.as_secs_f64() * 1000.0;
        let (git_repo, git_snap) = git_bundle;
        let (
            run_configs,
            auto_run_configs,
            db_manager,
            db_datasources,
            active_db_id,
            docker_client,
            docker_compose,
            k8s_config,
            gitlab_ci,
            gitlab_ci_issues,
            plugin_host_res,
            ai_harnesses,
        ) = services_bundle;
        let plugin_host = plugin_host_res?;

        let mut diagnostics: Vec<Diagnostic> = index
            .metadata()
            .framework_inspections
            .iter()
            .map(|fi| Diagnostic {
                rel_path: fi.rel_path.clone(),
                line: fi.line,
                column: 1,
                severity: match fi.severity {
                    InspectionSeverity::Error => DiagnosticSeverity::Error,
                    InspectionSeverity::Warning => DiagnosticSeverity::Warning,
                    InspectionSeverity::Info => DiagnosticSeverity::Info,
                },
                code: Some(fi.code.clone()),
                source: fi.framework.clone(),
                message: fi.message.clone(),
                quick_fix_hint: None,
            })
            .collect();
        for iss in &gitlab_ci_issues {
            diagnostics.push(Diagnostic {
                rel_path: ".gitlab-ci.yml".into(),
                line: iss.line,
                column: 1,
                severity: DiagnosticSeverity::Warning,
                code: Some("GITLAB-CI".into()),
                source: "GitLab CI Lint".into(),
                message: iss.message.clone(),
                quick_fix_hint: None,
            });
        }

        let active_run_config_id = run_configs
            .first()
            .map(|c| c.id.clone())
            .or_else(|| auto_run_configs.first().map(|c| c.id.clone()))
            .or_else(|| index.run_markers().first().map(|m| m.id.clone()));

        let git_branch = git_snap.branch;
        let git_status = git_snap.status;
        let git_graph = git_snap.graph;
        let git_log = git_snap.log;
        let git_branches = git_snap.branches;
        let git_tags = git_snap.tags;
        let git_remotes = git_snap.remotes;
        let git_stashes = git_snap.stashes;
        let git_recent_branches = git_snap.recent_branches;
        let git_repo_state = git_snap.repo_state;

        let ai_sessions = AgentSessionManager::new(
            settings.ai.excluded_file_globs.clone(),
            settings.ai.offline_mode,
        );

        let perf = PerfMonitor::default();
        let status_message = l10n.t_args(
            "status-indexed",
            &[
                ("files", &report.total_files.to_string()),
                ("symbols", &report.total_symbols.to_string()),
                ("ms", &format!("{:.1}", last_index_ms)),
            ],
        );

        let bookmarks = state_db.list_bookmarks(&canonical).unwrap_or_default();
        let lsp_enabled = !cfg!(test) && trusted;
        let lsp = LspManager::new(
            canonical.clone(),
            settings.lsp.php_server.clone(),
            lsp_enabled,
        );

        report_step(&mut on_progress, 0.94, "load-stage-restore", String::new());
        let mut wb = Self {
            workspace_root: canonical,
            detection,
            default_project_name,
            custom_project_title,
            settings,
            theme,
            keymap,
            double_shift: DoubleShiftDetector::default(),
            vim: VimState::default(),
            l10n,
            layout: DockLayout::default(),
            trust_state,
            state_db,
            perf,
            index,
            index_state: IndexState::Smart,
            last_index_ms,
            startup_load_ms: 0.0,
            fs_watcher,
            run_configs,
            auto_run_configs,
            active_run_config_id,
            todos,
            lsp,
            open_tabs: Vec::new(),
            tab_groups: Vec::new(),
            next_tab_group_seq: 1,
            active_tab: 0,
            secondary_tab: None,
            project_tree_mode: ProjectTreeMode::Files,
            markdown_view_mode,
            bookmarks,
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            edit_locations: Vec::new(),
            recent_files: Vec::new(),
            last_usages_symbol: String::new(),
            last_usages: Vec::new(),
            in_file_find_query: String::new(),
            in_file_find_opts: DocumentFindOptions::default(),
            in_file_matches: Vec::new(),
            in_file_matches_key: None,
            lsp_synced_versions: HashMap::new(),
            vcs_head_oid: None,
            search_modal: SearchModalState::default(),
            find_modal: FindModalState::default(),
            diagnostics,
            breakpoints: BreakpointManager::new(),
            last_test_tree: None,
            last_run_output: String::new(),
            git_state_stamp: compute_git_state_stamp(git_repo.as_ref()),
            verify_pending: verify_pending || (defer && git_repo.is_some()),
            git_repo,
            git_branch,
            git_status,
            git_log,
            git_graph,
            git_log_filter,
            git_branches,
            git_tags,
            git_remotes,
            git_stashes,
            git_recent_branches,
            git_favorite_branches: BTreeSet::new(),
            git_repo_state,
            show_git_blame: false,
            db_manager,
            db_datasources,
            active_db_id,
            last_db_result: None,
            docker_client,
            docker_compose,
            k8s_config,
            gitlab_ci,
            gitlab_ci_issues,
            plugins_dir,
            plugin_host,
            ai_harnesses,
            ai_sessions,
            http_requests,
            last_http_response: None,
            profiler_snapshot: None,
            status_message,
            extra_dirs: BTreeSet::new(),
            font_zoom: 0.0,
        };

        // Restore saved tabs, pinned state, and tab groups if available; otherwise auto-open first file.
        let saved_layout = wb.state_db.load_layout(&wb.workspace_root);
        let mut restored_any = false;
        if let Some(saved) = saved_layout {
            for rel in &saved.open_tabs {
                if wb.workspace_root.join(rel).is_file()
                    && wb.open_file_no_history(rel, None, None).is_ok()
                {
                    restored_any = true;
                }
            }
            if restored_any {
                wb.tab_groups = saved
                    .tab_groups
                    .into_iter()
                    .map(|g| TabGroup {
                        id: g.id,
                        name: g.name,
                        color: g.color,
                        collapsed: g.collapsed,
                    })
                    .collect();
                let max_seq = wb
                    .tab_groups
                    .iter()
                    .filter_map(|g| g.id.strip_prefix('g').and_then(|n| n.parse::<u64>().ok()))
                    .max()
                    .unwrap_or(0);
                wb.next_tab_group_seq = max_seq + 1;
                for tab in &mut wb.open_tabs {
                    if saved.pinned_tabs.iter().any(|p| p == &tab.rel_path) {
                        tab.pinned = true;
                    }
                    if let Some(gid) = saved.tab_group_assignments.get(&tab.rel_path) {
                        tab.group_id = Some(gid.clone());
                    }
                }
                if let Some(ref active_rel) = saved.active_tab {
                    if let Some(pos) = wb.open_tabs.iter().position(|t| &t.rel_path == active_rel) {
                        wb.active_tab = pos;
                    }
                }
                wb.normalize_editor_tabs();
                wb.ensure_active_tab_group_expanded();
            }
        }
        if !restored_any {
            if let Some(first_file) = wb.pick_initial_file() {
                let _ = wb.open_file(&first_file, Some(1));
            }
        }

        wb.startup_load_ms = t0.elapsed().as_secs_f64() * 1000.0;
        startup_trace(t0, "workspace ready");
        wb.perf.record_frame_ms(wb.startup_load_ms);
        report_step(&mut on_progress, 1.0, "load-stage-ready", String::new());
        Ok(wb)
    }

    /// Sets or clears (`None` / empty) a custom display title for the current project, persisting it in SQLite.
    pub fn set_project_title(&mut self, title: Option<&str>) -> Result<String, String> {
        let cleaned = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.state_db
            .set_project_title(&self.workspace_root, cleaned.as_deref())
            .map_err(|e| e.to_string())?;
        self.custom_project_title = cleaned.clone();
        self.detection.name = cleaned.unwrap_or_else(|| self.default_project_name.clone());
        let name = self.detection.name.clone();
        self.status_message = self.l10n.t_args("project-renamed", &[("name", &name)]);
        Ok(name)
    }

    fn pick_initial_file(&self) -> Option<String> {
        self.index
            .files()
            .iter()
            .find(|f| {
                matches!(
                    f.rel_path.rsplit('.').next(),
                    Some("go" | "rs" | "ts" | "tsx" | "php" | "py" | "java")
                )
            })
            .or_else(|| self.index.files().first())
            .map(|f| f.rel_path.clone())
    }

    /// Returns the current cursor location as a `NavLocation`.
    pub fn current_nav_location(&self) -> Option<NavLocation> {
        let tab = self.active_tab()?;
        let (ln, col) = tab
            .doc
            .buffer
            .byte_to_line_col(tab.doc.cursors.primary().head);
        Some(NavLocation {
            rel_path: tab.rel_path.clone(),
            line: ln as u32 + 1,
            column: col as u32 + 1,
        })
    }

    pub fn push_nav_location(&mut self) {
        if let Some(loc) = self.current_nav_location() {
            if self.nav_back.last().is_none_or(|prev| {
                prev.rel_path != loc.rel_path || prev.line.abs_diff(loc.line) > 3
            }) {
                self.nav_back.push(loc);
                if self.nav_back.len() > 200 {
                    self.nav_back.remove(0);
                }
                self.nav_forward.clear();
            }
        }
    }

    pub fn record_edit_location(&mut self) {
        if let Some(loc) = self.current_nav_location() {
            if self
                .edit_locations
                .last()
                .is_none_or(|prev| prev.rel_path != loc.rel_path || prev.line != loc.line)
            {
                self.edit_locations.push(loc);
                if self.edit_locations.len() > 100 {
                    self.edit_locations.remove(0);
                }
            }
        }
    }

    fn record_recent_file(&mut self, rel_path: &str) {
        self.recent_files.retain(|p| p != rel_path);
        self.recent_files.insert(0, rel_path.to_string());
        if self.recent_files.len() > 50 {
            self.recent_files.truncate(50);
        }
    }

    pub fn navigate_back(&mut self) -> bool {
        let Some(target) = self.nav_back.pop() else {
            return false;
        };
        if let Some(cur) = self.current_nav_location() {
            self.nav_forward.push(cur);
        }
        let _ = self.open_file_no_history(&target.rel_path, Some(target.line), Some(target.column));
        true
    }

    pub fn navigate_forward(&mut self) -> bool {
        let Some(target) = self.nav_forward.pop() else {
            return false;
        };
        if let Some(cur) = self.current_nav_location() {
            self.nav_back.push(cur);
        }
        let _ = self.open_file_no_history(&target.rel_path, Some(target.line), Some(target.column));
        true
    }

    pub fn goto_last_edit_location(&mut self) -> bool {
        let Some(target) = self.edit_locations.last().cloned() else {
            return false;
        };
        self.push_nav_location();
        let _ = self.open_file_no_history(&target.rel_path, Some(target.line), Some(target.column));
        true
    }

    /// Opens `rel_path` in a tab (or activates existing tab) and optionally jumps to 1-based `line`.
    pub fn open_file(
        &mut self,
        rel_path: &str,
        jump_line_1based: Option<u32>,
    ) -> Result<(), String> {
        self.push_nav_location();
        self.open_file_no_history(rel_path, jump_line_1based, None)
    }

    /// Opens `rel_path` at 1-based `(line, column)` recording navigation history.
    pub fn open_file_at(&mut self, rel_path: &str, line: u32, column: u32) -> Result<(), String> {
        self.push_nav_location();
        self.open_file_no_history(rel_path, Some(line), Some(column))
    }

    fn open_file_no_history(
        &mut self,
        rel_path: &str,
        jump_line_1based: Option<u32>,
        jump_col_1based: Option<u32>,
    ) -> Result<(), String> {
        let t0 = Instant::now();
        self.record_recent_file(rel_path);
        if let Some(pos) = self.open_tabs.iter().position(|t| t.rel_path == rel_path) {
            self.active_tab = pos;
            self.ensure_active_tab_group_expanded();
            if let Some(ln) = jump_line_1based {
                self.jump_active_to_line_col(ln, jump_col_1based.unwrap_or(1));
            }
            return Ok(());
        }

        let abs = self.workspace_root.join(rel_path);
        let threshold = self.settings.indexer.max_file_size_mb * 1024 * 1024;
        let doc = EditorDocument::open_file_with_threshold(&abs, threshold)
            .map_err(|e| format!("open `{rel_path}`: {e}"))?;
        if let Some(info) = &doc.large_file {
            let size = format!("{:.1}", info.size_bytes as f64 / (1024.0 * 1024.0));
            self.status_message = self.l10n.t_args(
                "editor-large-preview",
                &[("file", rel_path), ("size", &size)],
            );
        } else if doc.decode_lossy {
            self.status_message = self.l10n.t_args(
                "editor-lossy-readonly",
                &[("file", rel_path), ("encoding", doc.encoding.label())],
            );
        }

        let (vcs_base_text, gutter_diff, blame) = self.vcs_annotations(rel_path, &doc);
        if !doc.is_large_file() {
            let lsp_lang = editor_lang_to_lsp_id(doc.language);
            if !lsp_lang.is_empty() {
                let text = doc.buffer.to_string();
                self.lsp.notify_open(&abs, lsp_lang, &text);
                self.lsp_synced_versions
                    .insert(rel_path.to_string(), doc.content_version());
                let end_ln = doc.buffer.line_count().min(400) as u32;
                if self.settings.editor.inlay_hints {
                    self.lsp
                        .request_inlay_hints_async(rel_path, &abs, lsp_lang, 1, end_ln.max(1));
                }
            }
        }

        self.open_tabs.push(OpenTab {
            rel_path: rel_path.to_string(),
            doc,
            vcs_base_text,
            gutter_diff,
            blame,
            scroll_line: 0,
            noticed_external_stamp: None,
            pinned: false,
            group_id: None,
        });
        self.active_tab = self.open_tabs.len() - 1;
        if let Some(ln) = jump_line_1based {
            self.jump_active_to_line_col(ln, jump_col_1based.unwrap_or(1));
        }
        self.perf
            .record_frame_ms(t0.elapsed().as_secs_f64() * 1000.0);
        self.status_message = format!("Opened {rel_path}");
        Ok(())
    }

    pub fn jump_active_to_line_col(&mut self, line_1based: u32, col_1based: u32) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            let line0 = (line_1based.saturating_sub(1) as usize)
                .min(tab.doc.buffer.line_count().saturating_sub(1));
            let offset = tab
                .doc
                .buffer
                .line_col_to_byte(line0, col_1based.saturating_sub(1) as usize);
            tab.doc.cursors = CursorSet::from_selections(vec![Selection::caret(offset)]);
            tab.doc.reset_selection_history();
            tab.scroll_line = line0.saturating_sub(5);
        }
    }

    /// Computes cached `HEAD` text, gutter diff hunks (vs `HEAD`), and inline blame for an open document.
    fn vcs_annotations(
        &self,
        rel_path: &str,
        doc: &EditorDocument,
    ) -> (Option<String>, Vec<GutterDiffHunk>, Vec<BlameLine>) {
        let mut base_text = None;
        let mut gutter_diff = Vec::new();
        let mut blame = Vec::new();
        if !doc.is_large_file() {
            if let Some(ref repo) = self.git_repo {
                let repo_rel = self.git_repo_rel_path(rel_path);
                match repo.show_head_file(&repo_rel) {
                    Ok(head_txt) => {
                        gutter_diff = compute_gutter_changes(&head_txt, &doc.buffer.to_string());
                        base_text = Some(head_txt);
                    }
                    Err(_) => {
                        let is_new_in_status = self.git_status.iter().any(|s| {
                            s.path == repo_rel
                                && (s.is_untracked
                                    || s.index_status == Some(glcode_vcs::FileStatusKind::Added))
                        });
                        if is_new_in_status {
                            gutter_diff = compute_gutter_changes("", &doc.buffer.to_string());
                            base_text = Some(String::new());
                        }
                    }
                }
                // `git blame` can take seconds on long histories: only when annotations are
                // shown (otherwise it ran on every file open, save and git refresh).
                if self.show_git_blame {
                    if let Ok(b) = repo.inline_blame(&repo_rel) {
                        blame = b;
                    }
                }
            }
        }
        (base_text, gutter_diff, blame)
    }

    /// Loads `git blame` for the active tab when blame annotations are on and it has none yet.
    pub fn ensure_active_blame(&mut self) {
        if !self.show_git_blame {
            return;
        }
        let Some(tab) = self.open_tabs.get(self.active_tab) else {
            return;
        };
        if !tab.blame.is_empty() || tab.doc.is_large_file() {
            return;
        }
        let Some(repo) = self.git_repo.clone() else {
            return;
        };
        let repo_rel = self.git_repo_rel_path(&tab.rel_path);
        if let Ok(b) = repo.inline_blame(&repo_rel) {
            if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
                tab.blame = b;
            }
        }
    }

    /// Recomputes gutter & minimap diff markers purely in memory against cached `HEAD` text
    /// (zero `git` subprocess spawns — safe to call on every edit!).
    pub fn recompute_tab_gutter_diff(&mut self, idx: usize) {
        let Some(tab) = self.open_tabs.get_mut(idx) else {
            return;
        };
        if tab.doc.is_large_file() {
            return;
        }
        if let Some(ref base) = tab.vcs_base_text {
            tab.gutter_diff = compute_gutter_changes(base, &tab.doc.buffer.to_string());
        }
    }

    /// Live in-memory gutter diff recomputation for the active tab (and split tab if present).
    pub fn recompute_active_gutter_diff(&mut self) {
        let active = self.active_tab;
        self.recompute_tab_gutter_diff(active);
        if let Some(sec) = self.secondary_tab {
            if sec != active {
                self.recompute_tab_gutter_diff(sec);
            }
        }
    }

    /// Extracts the original `HEAD` lines covered by `hunk` (empty for pure `Added` hunks).
    pub fn gutter_hunk_old_lines(&self, tab_idx: usize, hunk: &GutterDiffHunk) -> Vec<String> {
        let Some(tab) = self.open_tabs.get(tab_idx) else {
            return Vec::new();
        };
        let Some(ref base) = tab.vcs_base_text else {
            return Vec::new();
        };
        if hunk.old_count == 0 {
            return Vec::new();
        }
        let start = hunk.old_start_line.saturating_sub(1) as usize;
        base.lines()
            .skip(start)
            .take(hunk.old_count as usize)
            .map(String::from)
            .collect()
    }

    /// Reverts a single `GutterDiffHunk` inside `tab_idx`'s buffer back to its `HEAD` text
    /// through the editor's undo stack (undoable via `Ctrl+Z` and works on unsaved edits!).
    pub fn rollback_gutter_hunk(
        &mut self,
        tab_idx: usize,
        hunk_idx: usize,
    ) -> Result<bool, String> {
        let Some(tab) = self.open_tabs.get(tab_idx) else {
            return Ok(false);
        };
        if tab.doc.read_only || tab.doc.is_large_file() {
            return Ok(false);
        }
        let Some(hunk) = tab.gutter_diff.get(hunk_idx).cloned() else {
            return Ok(false);
        };
        let old_lines = self.gutter_hunk_old_lines(tab_idx, &hunk);
        let tab = &mut self.open_tabs[tab_idx];
        let buf_text = tab.doc.buffer.to_string();
        let total_lines = tab.doc.buffer.line_count();
        let edit = match hunk.kind {
            glcode_vcs::GutterChangeKind::Added => {
                let s0 =
                    (hunk.start_line.saturating_sub(1) as usize).min(total_lines.saturating_sub(1));
                let e0 =
                    (hunk.end_line.saturating_sub(1) as usize).min(total_lines.saturating_sub(1));
                let mut start_byte = tab.doc.buffer.line_to_byte(s0);
                let end_byte = if e0 + 1 < total_lines {
                    tab.doc.buffer.line_to_byte(e0 + 1)
                } else {
                    if s0 > 0
                        && start_byte > 0
                        && buf_text.as_bytes().get(start_byte - 1) == Some(&b'\n')
                        && !buf_text.ends_with('\n')
                    {
                        start_byte -= 1;
                    }
                    buf_text.len()
                };
                TextEdit::new(start_byte, end_byte, String::new())
            }
            glcode_vcs::GutterChangeKind::Modified => {
                let s0 =
                    (hunk.start_line.saturating_sub(1) as usize).min(total_lines.saturating_sub(1));
                let e0 =
                    (hunk.end_line.saturating_sub(1) as usize).min(total_lines.saturating_sub(1));
                let start_byte = tab.doc.buffer.line_to_byte(s0);
                let end_byte = if e0 + 1 < total_lines {
                    tab.doc.buffer.line_to_byte(e0 + 1)
                } else {
                    buf_text.len()
                };
                let slice_had_nl = buf_text[start_byte..end_byte].ends_with('\n');
                let mut replacement = old_lines.join("\n");
                if slice_had_nl && !replacement.is_empty() {
                    replacement.push('\n');
                }
                TextEdit::new(start_byte, end_byte, replacement)
            }
            glcode_vcs::GutterChangeKind::Deleted => {
                let mut block = old_lines.join("\n");
                if hunk.old_start_line == 1 {
                    if !buf_text.is_empty()
                        || tab
                            .vcs_base_text
                            .as_deref()
                            .is_some_and(|b| b.ends_with('\n'))
                    {
                        block.push('\n');
                    }
                    TextEdit::new(0, 0, block)
                } else {
                    let anchor0 = (hunk.start_line.saturating_sub(1) as usize)
                        .min(total_lines.saturating_sub(1));
                    let insert_pos = if anchor0 + 1 < total_lines {
                        tab.doc.buffer.line_to_byte(anchor0 + 1)
                    } else {
                        buf_text.len()
                    };
                    if insert_pos > 0 && buf_text.as_bytes().get(insert_pos - 1) != Some(&b'\n') {
                        block.insert(0, '\n');
                    } else {
                        block.push('\n');
                    }
                    TextEdit::new(insert_pos, insert_pos, block)
                }
            }
        };

        let ts = now_ms();
        tab.doc
            .apply_edits("Rollback Git Hunk", vec![edit], ts)
            .map_err(|e| e.to_string())?;
        tab.doc.cursors.clamp_to_buffer(&tab.doc.buffer);
        self.recompute_tab_gutter_diff(tab_idx);
        self.sync_active_to_lsp();
        self.status_message = self.l10n.t("git-hunk-rolled-back");
        Ok(true)
    }

    pub fn jump_active_to_line(&mut self, line_1based: u32) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            let line0 = (line_1based.saturating_sub(1) as usize)
                .min(tab.doc.buffer.line_count().saturating_sub(1));
            let offset = tab.doc.buffer.line_to_byte(line0);
            tab.doc.cursors = CursorSet::from_selections(vec![Selection::caret(offset)]);
            tab.scroll_line = line0.saturating_sub(5);
        }
    }

    /// Selects `len_chars` characters starting at 1-based (`line`, `column`) in the active tab.
    pub fn select_in_active(&mut self, line_1based: u32, column_1based: u32, len_chars: usize) {
        self.jump_active_to_line(line_1based);
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            let buf = &tab.doc.buffer;
            let line0 =
                (line_1based.saturating_sub(1) as usize).min(buf.line_count().saturating_sub(1));
            let line_start = buf.line_to_byte(line0);
            let line_text = buf.line(line0);
            let line_text = line_text.trim_end_matches(['\n', '\r']);
            let char_byte = |chars: usize| {
                line_text
                    .char_indices()
                    .nth(chars)
                    .map(|(b, _)| b)
                    .unwrap_or(line_text.len())
            };
            let start_chars = column_1based.saturating_sub(1) as usize;
            let anchor = line_start + char_byte(start_chars);
            let head = line_start + char_byte(start_chars + len_chars);
            tab.doc.cursors = CursorSet::from_selections(vec![Selection { anchor, head }]);
        }
    }

    pub fn active_tab(&self) -> Option<&OpenTab> {
        self.open_tabs.get(self.active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut OpenTab> {
        self.open_tabs.get_mut(self.active_tab)
    }

    /// Tells the language servers that a tab's document is closed. A tab dropped because its
    /// file vanished needs this too, or the server keeps the deleted file open with its old text.
    fn notify_lsp_tab_closed(&mut self, tab: &OpenTab) {
        let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
        if !lsp_lang.is_empty() {
            self.lsp
                .notify_close(&self.workspace_root.join(&tab.rel_path), lsp_lang);
        }
    }

    pub fn close_tab(&mut self, idx: usize) {
        if idx < self.open_tabs.len() {
            let removed = self.open_tabs.remove(idx);
            self.notify_lsp_tab_closed(&removed);
            if self.secondary_tab == Some(idx) {
                self.secondary_tab = None;
            } else if let Some(sec) = self.secondary_tab {
                if sec > idx {
                    self.secondary_tab = Some(sec - 1);
                }
            }
            if self.open_tabs.is_empty() {
                self.active_tab = 0;
            } else if idx < self.active_tab {
                self.active_tab -= 1;
            } else if self.active_tab >= self.open_tabs.len() {
                self.active_tab = self.open_tabs.len() - 1;
            }
            self.normalize_editor_tabs();
        }
    }

    /// Normalizes editor tab ordering (pinned first, contiguous groups, prune empty groups)
    /// while keeping `active_tab` and `secondary_tab` pointing to the exact same tabs.
    fn normalize_editor_tabs(&mut self) {
        let active = (!self.open_tabs.is_empty()).then_some(self.active_tab);
        let mut tracked = [active, self.secondary_tab];
        normalize_tab_order(&mut self.open_tabs, &mut self.tab_groups, &mut tracked);
        self.active_tab = tracked[0].unwrap_or(0);
        self.secondary_tab = tracked[1];
    }

    /// Expands the group containing `self.active_tab` if it is currently collapsed.
    pub fn ensure_active_tab_group_expanded(&mut self) {
        if let Some(gid) = self.active_tab().and_then(|t| t.group_id.clone()) {
            if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == gid) {
                g.collapsed = false;
            }
        }
    }

    /// Reorders an open editor tab from `from` to `to`, keeping `active_tab` and `secondary_tab`
    /// pointing to the exact same documents. Returns `true` if the order actually changed.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        self.move_tab_with_group(from, to, None)
    }

    /// Reorders an open editor tab from `from` to `to`, optionally adopting `adopt_group`
    /// (e.g. when dragging a tab into or out of a tab group).
    pub fn move_tab_with_group(
        &mut self,
        from: usize,
        to: usize,
        adopt_group: Option<Option<String>>,
    ) -> bool {
        let active = (!self.open_tabs.is_empty()).then_some(self.active_tab);
        let mut tracked = [active, self.secondary_tab];
        let moved = move_tab_with_groups(
            &mut self.open_tabs,
            &mut self.tab_groups,
            from,
            to,
            adopt_group,
            &mut tracked,
        );
        if moved {
            self.active_tab = tracked[0].unwrap_or(0);
            self.secondary_tab = tracked[1];
        }
        moved
    }

    /// Pins or unpins editor tab `idx`, keeping pinned tabs at the front of their section.
    pub fn set_tab_pinned(&mut self, idx: usize, pinned: bool) -> bool {
        let Some(tab) = self.open_tabs.get_mut(idx) else {
            return false;
        };
        if tab.pinned == pinned {
            return false;
        }
        tab.pinned = pinned;
        self.normalize_editor_tabs();
        true
    }

    /// Toggles pinned state of editor tab `idx`. Returns the new pinned state.
    pub fn toggle_pin_tab(&mut self, idx: usize) -> Option<bool> {
        let next = !self.open_tabs.get(idx)?.pinned;
        self.set_tab_pinned(idx, next);
        Some(next)
    }

    /// Creates a new editor tab group with `name` and `color` and assigns tab `tab_idx` to it.
    pub fn create_tab_group(
        &mut self,
        tab_idx: usize,
        name: &str,
        color: Option<&str>,
    ) -> Option<String> {
        if tab_idx >= self.open_tabs.len() {
            return None;
        }
        let clean_name = name.trim();
        let final_name = if clean_name.is_empty() {
            format!("Group {}", self.next_tab_group_seq)
        } else {
            clean_name.to_string()
        };
        let id = format!("g{}", self.next_tab_group_seq);
        self.next_tab_group_seq += 1;
        let hex = color
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_group_color(self.tab_groups.len()))
            .to_string();
        self.tab_groups.push(TabGroup {
            id: id.clone(),
            name: final_name,
            color: hex,
            collapsed: false,
        });
        self.assign_tab_to_group(tab_idx, &id);
        Some(id)
    }

    /// Assigns editor tab `tab_idx` to existing group `gid`.
    pub fn assign_tab_to_group(&mut self, tab_idx: usize, gid: &str) -> bool {
        let active = (!self.open_tabs.is_empty()).then_some(self.active_tab);
        let mut tracked = [active, self.secondary_tab];
        let ok = assign_tab_to_group_impl(
            &mut self.open_tabs,
            &mut self.tab_groups,
            tab_idx,
            gid,
            &mut tracked,
        );
        if ok {
            self.active_tab = tracked[0].unwrap_or(0);
            self.secondary_tab = tracked[1];
        }
        ok
    }

    /// Removes editor tab `tab_idx` from its current group (pruning empty groups).
    pub fn remove_tab_from_group(&mut self, tab_idx: usize) -> bool {
        let active = (!self.open_tabs.is_empty()).then_some(self.active_tab);
        let mut tracked = [active, self.secondary_tab];
        let ok = remove_tab_from_group_impl(
            &mut self.open_tabs,
            &mut self.tab_groups,
            tab_idx,
            &mut tracked,
        );
        if ok {
            self.active_tab = tracked[0].unwrap_or(0);
            self.secondary_tab = tracked[1];
        }
        ok
    }

    /// Renames editor tab group `gid`.
    pub fn rename_tab_group(&mut self, gid: &str, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == gid) {
            g.name = trimmed.to_string();
            true
        } else {
            false
        }
    }

    /// Changes the color hex of editor tab group `gid`.
    pub fn recolor_tab_group(&mut self, gid: &str, color_hex: &str) -> bool {
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == gid) {
            g.color = color_hex.to_string();
            true
        } else {
            false
        }
    }

    /// Toggles collapsed state of editor tab group `gid`.
    pub fn toggle_tab_group_collapsed(&mut self, gid: &str) -> Option<bool> {
        let g = self.tab_groups.iter_mut().find(|g| g.id == gid)?;
        g.collapsed = !g.collapsed;
        Some(g.collapsed)
    }

    /// Dissolves group `gid`, keeping all its tabs open as ungrouped tabs.
    pub fn ungroup_tab_group(&mut self, gid: &str) -> bool {
        if !self.tab_groups.iter().any(|g| g.id == gid) {
            return false;
        }
        for tab in &mut self.open_tabs {
            if tab.group_id.as_deref() == Some(gid) {
                tab.group_id = None;
            }
        }
        self.tab_groups.retain(|g| g.id != gid);
        self.normalize_editor_tabs();
        true
    }

    /// Returns indices of all open editor tabs belonging to group `gid`.
    pub fn tab_indices_in_group(&self, gid: &str) -> Vec<usize> {
        self.open_tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.group_id.as_deref() == Some(gid))
            .map(|(i, _)| i)
            .collect()
    }

    /// Returns all gutter `RunLineMarker`s anchored to the currently active file.
    pub fn active_file_run_markers(&self) -> Vec<RunLineMarker> {
        let Some(tab) = self.active_tab() else {
            return Vec::new();
        };
        self.index
            .run_markers()
            .iter()
            .filter(|m| m.rel_path == tab.rel_path)
            .cloned()
            .collect()
    }

    /// Save: the file is first reformatted and cleaned up as the On Save settings ask
    /// ([`Self::prepare_save`]).
    pub fn save_active_file(&mut self) -> Result<(), String> {
        let idx = self.active_tab;
        let not_reformatted = self.prepare_save(idx);
        self.save_tab(idx)?;
        if let (Some(error), Some(tab)) = (not_reformatted, self.open_tabs.get(idx)) {
            self.status_message = self.l10n.t_args(
                "status-saved-not-reformatted",
                &[("file", &tab.rel_path), ("error", &error)],
            );
        }
        Ok(())
    }

    /// Save All: every modified file is first reformatted and cleaned up as the On Save settings
    /// ask ([`Self::prepare_save`]). Auto-save calls [`Self::save_all_dirty_files`] and changes
    /// nothing: it runs while you type.
    pub fn save_all_files(&mut self) -> SaveAllReport {
        let mut not_reformatted = None;
        for idx in 0..self.open_tabs.len() {
            if !self.open_tabs[idx].doc.dirty {
                continue;
            }
            if let Some(error) = self.prepare_save(idx) {
                not_reformatted.get_or_insert((self.open_tabs[idx].rel_path.clone(), error));
            }
        }
        let mut report = self.save_all_dirty_files();
        if let Some((file, error)) = not_reformatted.filter(|_| report.failed.is_empty()) {
            let msg = self.l10n.t_args(
                "status-saved-not-reformatted",
                &[("file", &file), ("error", &error)],
            );
            self.status_message = msg.clone();
            report.not_reformatted = Some(msg);
        }
        report
    }

    /// Saves the tab at `idx` (no-op when out of range), then refreshes LSP, gutter, index
    /// and git status for it. Errors are returned (and put into the status bar) so callers
    /// never close or discard a tab whose save failed.
    pub fn save_tab(&mut self, idx: usize) -> Result<(), String> {
        let Some(tab) = self.open_tabs.get_mut(idx) else {
            return Ok(());
        };
        if let Err(e) = tab.doc.save() {
            let msg = self.l10n.t_args(
                "ui-save-failed",
                &[("file", &tab.rel_path), ("error", &e.to_string())],
            );
            self.status_message = msg.clone();
            return Err(msg);
        }
        tab.noticed_external_stamp = None;
        let rel = tab.rel_path.clone();
        let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
        let text = tab.doc.buffer.to_string();
        let abs = self.workspace_root.join(&rel);
        if !lsp_lang.is_empty() {
            self.lsp.notify_change(&abs, lsp_lang, &text);
            self.lsp.notify_save(&abs, lsp_lang);
        }
        // Refresh gutter diff and index incrementally after save.
        if let Some(tab) = self.open_tabs.get(idx) {
            let (base, diff, blame) = self.vcs_annotations(&rel, &tab.doc);
            if let Some(tab) = self.open_tabs.get_mut(idx) {
                tab.vcs_base_text = base;
                tab.gutter_diff = diff;
                tab.blame = blame;
            }
        }
        let cfg = self.scan_config();
        let delta = WatchDelta {
            modified: vec![rel.clone()],
            ..Default::default()
        };
        let _ = self.index.apply_delta(&delta, &cfg);
        self.fs_watcher.record_file(&rel);
        self.todos = self.index.todos();
        if let Some(ref repo) = self.git_repo {
            self.git_status = repo.status().unwrap_or_default();
        }
        self.status_message = format!("Saved {rel}");
        Ok(())
    }

    /// Saves every open modified writable tab to disk, syncing LSP, gutter diffs, and index.
    /// Used by Auto-Save (on idle / window focus-out / before Run) and `Save All`.
    pub fn save_all_dirty_files(&mut self) -> SaveAllReport {
        let mut saved = Vec::new();
        let mut failed: Vec<(String, String)> = Vec::new();
        let mut lsp_saves: Vec<(PathBuf, &'static str, String)> = Vec::new();
        for tab in &mut self.open_tabs {
            if !tab.doc.dirty
                || tab.doc.read_only
                || tab.doc.is_large_file()
                || tab.doc.path.is_none()
            {
                continue;
            }
            match tab.doc.save() {
                Ok(()) => {
                    tab.noticed_external_stamp = None;
                    let rel = tab.rel_path.clone();
                    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
                    if !lsp_lang.is_empty() {
                        let abs = self.workspace_root.join(&rel);
                        lsp_saves.push((abs, lsp_lang, tab.doc.buffer.to_string()));
                    }
                    saved.push(rel);
                }
                Err(e) => failed.push((tab.rel_path.clone(), e.to_string())),
            }
        }
        if let Some((file, error)) = failed.first() {
            self.status_message = self
                .l10n
                .t_args("ui-save-failed", &[("file", file), ("error", error)]);
        }
        if saved.is_empty() {
            return SaveAllReport {
                saved,
                failed,
                ..Default::default()
            };
        }
        for (abs, lsp_lang, text) in lsp_saves {
            self.lsp.notify_change(&abs, lsp_lang, &text);
            self.lsp.notify_save(&abs, lsp_lang);
        }
        for idx in 0..self.open_tabs.len() {
            if saved.iter().any(|r| r == &self.open_tabs[idx].rel_path) {
                let rel = self.open_tabs[idx].rel_path.clone();
                let (base, diff, blame) = self.vcs_annotations(&rel, &self.open_tabs[idx].doc);
                self.open_tabs[idx].vcs_base_text = base;
                self.open_tabs[idx].gutter_diff = diff;
                self.open_tabs[idx].blame = blame;
            }
        }
        let cfg = self.scan_config();
        let delta = WatchDelta {
            modified: saved.clone(),
            ..Default::default()
        };
        let _ = self.index.apply_delta(&delta, &cfg);
        for rel in &saved {
            self.fs_watcher.record_file(rel);
        }
        self.todos = self.index.todos();
        if let Some(ref repo) = self.git_repo {
            self.git_status = repo.status().unwrap_or_default();
        }
        self.git_state_stamp = compute_git_state_stamp(self.git_repo.as_ref());
        SaveAllReport {
            saved,
            failed,
            ..Default::default()
        }
    }

    /// Relative paths of open tabs with unsaved changes.
    pub fn dirty_tab_paths(&self) -> Vec<String> {
        self.open_tabs
            .iter()
            .filter(|t| t.doc.dirty)
            .map(|t| t.rel_path.clone())
            .collect()
    }

    /// Notifies the active LSP server of edits in the active tab (call after edits / debounce).
    pub fn sync_active_to_lsp(&mut self) {
        self.sync_tab_to_lsp(self.active_tab);
    }

    /// Sends every open document that changed since its last sync (the debounced `didChange`).
    ///
    /// The split pane edits its tab by pointing `active_tab` at it only while a key is handled;
    /// the debounced sync fires later, after the primary tab is active again, so syncing only
    /// the active tab silently dropped every edit made in the split pane.
    pub fn sync_changed_tabs_to_lsp(&mut self) {
        let stale: Vec<usize> = self
            .open_tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                self.lsp_synced_versions.get(&t.rel_path) != Some(&t.doc.content_version())
            })
            .map(|(i, _)| i)
            .collect();
        for idx in stale {
            self.sync_tab_to_lsp(idx);
        }
    }

    /// Asks the language servers for the inlay hints of every open file, as opening it does
    /// when `editor.inlay_hints` is on: turning the option on shows them without an edit.
    pub fn request_inlay_hints(&self) {
        for tab in self.open_tabs.iter().filter(|t| !t.doc.is_large_file()) {
            let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
            if !lsp_lang.is_empty() {
                let abs = self.workspace_root.join(&tab.rel_path);
                let end_ln = tab.doc.buffer.line_count().min(400) as u32;
                self.lsp
                    .request_inlay_hints_async(&tab.rel_path, &abs, lsp_lang, 1, end_ln.max(1));
            }
        }
    }

    fn sync_tab_to_lsp(&mut self, idx: usize) {
        let Some(tab) = self.open_tabs.get(idx) else {
            return;
        };
        if tab.doc.is_large_file() {
            return;
        }
        let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
        if lsp_lang.is_empty() {
            return;
        }
        let abs = self.workspace_root.join(&tab.rel_path);
        let text = tab.doc.buffer.to_string();
        self.lsp_synced_versions
            .insert(tab.rel_path.clone(), tab.doc.content_version());
        self.lsp.notify_change(&abs, lsp_lang, &text);
        if self.settings.editor.inlay_hints {
            let end_ln = tab.doc.buffer.line_count().min(400) as u32;
            self.lsp
                .request_inlay_hints_async(&tab.rel_path, &abs, lsp_lang, 1, end_ln.max(1));
        }
    }

    /// Appends one line to the Run tool window output, keeping at most
    /// [`RUN_OUTPUT_CAP_BYTES`]: a chatty server must not grow memory (and the re-render cost)
    /// without bound. The oldest lines are dropped first, at a line boundary.
    pub fn append_run_output(&mut self, line: &str) {
        self.last_run_output.push_str(line);
        self.last_run_output.push('\n');
        if self.last_run_output.len() > RUN_OUTPUT_CAP_BYTES {
            let keep_from = self.last_run_output.len() - RUN_OUTPUT_CAP_BYTES * 3 / 4;
            let cut = self.last_run_output[keep_from..]
                .find('\n')
                .map(|i| keep_from + i + 1)
                .unwrap_or(keep_from);
            let cut = (0..=cut)
                .rev()
                .find(|&i| self.last_run_output.is_char_boundary(i))
                .unwrap_or(0);
            self.last_run_output
                .replace_range(..cut, "[… earlier output truncated …]\n");
        }
    }

    /// Sends the active document to the language server if it changed since the last sync.
    ///
    /// `didChange` is debounced while typing; every request that depends on the document
    /// (completion, hover, formatting, rename, ...) must call this first, otherwise the server
    /// answers for stale text and edits are applied at wrong offsets.
    pub fn ensure_lsp_synced(&mut self) {
        let Some(tab) = self.open_tabs.get(self.active_tab) else {
            return;
        };
        if self.lsp_synced_versions.get(&tab.rel_path) == Some(&tab.doc.content_version()) {
            return;
        }
        self.sync_active_to_lsp();
    }

    /// Drains pending asynchronous LSP events (diagnostics, inlay hints, status changes).
    /// Returns `true` if UI chrome / editor needs a redraw.
    pub fn poll_lsp_events(&mut self) -> bool {
        let events = self.lsp.poll_events();
        if events.is_empty() {
            return false;
        }
        let mut changed = false;
        for ev in events {
            match ev {
                LspEvent::StatusChanged(_) => {
                    changed = true;
                }
                LspEvent::Diagnostics {
                    server_id,
                    published,
                } => {
                    // Each update replaces the diagnostics of exactly one document from this
                    // server; other documents keep theirs, and an empty update clears one.
                    for update in published {
                        let Some(rel) = glcode_lsp::client::file_uri_to_path(&update.uri)
                            .and_then(|p| self.rel_path_of(&p))
                        else {
                            continue;
                        };
                        self.diagnostics
                            .retain(|d| !(d.source == server_id && d.rel_path == rel));
                        let tab = self.open_tabs.iter_mut().find(|t| t.rel_path == rel);
                        let mut editor_diags = Vec::new();
                        for d in update.diagnostics {
                            let sev = match d.severity {
                                1 => DiagnosticSeverity::Error,
                                2 => DiagnosticSeverity::Warning,
                                3 => DiagnosticSeverity::Info,
                                _ => DiagnosticSeverity::Hint,
                            };
                            self.diagnostics.push(Diagnostic {
                                rel_path: rel.clone(),
                                line: d.line,
                                column: d.column,
                                severity: sev,
                                code: d.code.clone(),
                                source: server_id.clone(),
                                message: d.message.clone(),
                                quick_fix_hint: None,
                            });
                            editor_diags.push(glcode_editor::EditorDiagnostic {
                                start_line: d.line.saturating_sub(1) as usize,
                                start_col: d.column.saturating_sub(1) as usize,
                                end_line: d.end_line.saturating_sub(1) as usize,
                                end_col: d.end_col.saturating_sub(1) as usize,
                                severity: match d.severity {
                                    1 => glcode_editor::DiagnosticSeverity::Error,
                                    2 => glcode_editor::DiagnosticSeverity::Warning,
                                    3 => glcode_editor::DiagnosticSeverity::Info,
                                    _ => glcode_editor::DiagnosticSeverity::Hint,
                                },
                                message: d.message,
                                source: Some(server_id.clone()),
                                code: d.code,
                            });
                        }
                        if let Some(tab) = tab {
                            tab.doc
                                .diagnostics
                                .retain(|d| d.source.as_deref() != Some(server_id.as_str()));
                            tab.doc.diagnostics.extend(editor_diags);
                        }
                    }
                    changed = true;
                }
                LspEvent::InlayHints { rel_path, hints } => {
                    if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.rel_path == rel_path) {
                        tab.doc.inlay_hints = hints
                            .into_iter()
                            .map(|h| InlayHint {
                                line: h.line.saturating_sub(1) as usize,
                                col: h.column.saturating_sub(1) as usize,
                                label: h.label,
                                kind: if h.kind == 2 {
                                    InlayHintKind::Parameter
                                } else {
                                    InlayHintKind::Type
                                },
                            })
                            .collect();
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        changed
    }

    /// Inserts text in active document, tracking keystroke latency in `PerfMonitor`.
    pub fn type_text(&mut self, text: &str) -> Result<(), String> {
        let t0 = Instant::now();
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.insert_text(text, ts).map_err(|e| e.to_string())?;
        }
        self.perf
            .record_frame_ms(t0.elapsed().as_secs_f64() * 1000.0);
        Ok(())
    }

    pub fn backspace(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.delete_backward(ts).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The Delete key: removes selections, or the character after each caret.
    pub fn delete_forward(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.delete_forward(ts).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn move_cursor(&mut self, dir: MoveDirection, extend_selection: bool) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .cursors
                .move_cursors(&tab.doc.buffer, dir, extend_selection);
        }
    }

    /// Expands postfix template, live template, or Emmet abbreviation at primary cursor;
    /// indents multi-line selections; otherwise inserts indentation.
    pub fn handle_tab_or_postfix(&mut self) -> Result<bool, String> {
        let ts = now_ms();
        let tab_size = self.settings.editor.tab_size;
        let insert_spaces = self.settings.editor.insert_spaces;
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            if let Ok(Some(edit)) = tab.doc.expand_postfix_at_primary(ts) {
                self.status_message = format!(
                    "Expanded postfix .{} on `{}`",
                    edit.template_key, edit.expression
                );
                self.record_edit_location();
                self.sync_active_to_lsp();
                return Ok(true);
            }
            if let Ok(Some(trigger)) = tab.doc.expand_live_template_or_emmet(ts) {
                self.status_message = format!("Expanded template `{trigger}`");
                self.record_edit_location();
                self.sync_active_to_lsp();
                return Ok(true);
            }
            let primary = tab.doc.cursors.primary();
            if !primary.is_empty()
                && tab.doc.buffer.byte_to_line(primary.start())
                    != tab.doc.buffer.byte_to_line(primary.end())
            {
                tab.doc
                    .indent_lines(false, tab_size, insert_spaces, ts)
                    .map_err(|e| e.to_string())?;
                self.record_edit_location();
                self.sync_active_to_lsp();
                return Ok(true);
            }
            let indent = if insert_spaces {
                " ".repeat(tab_size)
            } else {
                "\t".to_string()
            };
            tab.doc
                .insert_text(&indent, ts)
                .map_err(|e| e.to_string())?;
            self.record_edit_location();
        }
        Ok(false)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            return tab.doc.undo().map_err(|e| e.to_string());
        }
        Ok(false)
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            return tab.doc.redo().map_err(|e| e.to_string());
        }
        Ok(false)
    }

    /// Opens / updates Search Everywhere (Double Shift).
    pub fn query_search_everywhere(&mut self, query: &str, scope: SearchScope) {
        self.search_modal.open = true;
        self.search_modal.query = query.to_string();
        self.search_modal.scope = scope;
        self.search_modal.selected = 0;
        let resp = self
            .index
            .search_everywhere(query, scope, self.index_state, 30);
        self.search_modal.response = Some(resp);
    }

    /// Confirms the currently selected Search Everywhere hit (navigates to file/line or invokes action).
    pub fn accept_search_hit(&mut self) -> Result<Option<String>, String> {
        let hit = self
            .search_modal
            .response
            .as_ref()
            .and_then(|r| r.hits.get(self.search_modal.selected))
            .cloned();
        self.search_modal.open = false;
        let Some(hit) = hit else {
            return Ok(None);
        };
        if let Some(ref rel) = hit.file_path {
            self.open_file(rel, hit.line)?;
            return Ok(Some(format!("Opened {rel}:{}", hit.line.unwrap_or(1))));
        }
        if let Some(ref act_id) = hit.action_id {
            if let Some(msg) = self.dispatch_action(act_id) {
                return Ok(Some(msg));
            }
            return Ok(Some(format!("action:{act_id}")));
        }
        Ok(Some(format!("Action: {}", hit.title)))
    }

    /// Returns the `action_id` of the currently selected Search Everywhere hit (if it is an action).
    pub fn selected_search_action_id(&self) -> Option<String> {
        self.search_modal
            .response
            .as_ref()
            .and_then(|r| r.hits.get(self.search_modal.selected))
            .and_then(|h| h.action_id.clone())
    }

    /// Executes Find in Files with regex and glob filters.
    pub fn run_find_in_files(&mut self, q: FindInFilesQuery) -> Result<(), String> {
        let rep = self.index.find_advanced(&q)?;
        self.find_modal.open = true;
        self.find_modal.query = q;
        self.find_modal.report = Some(rep);
        Ok(())
    }

    /// Runs a gutter `RunLineMarker` (checking Project Trust first).
    /// What running a gutter marker means; see [`Self::prepare_gutter_run`].
    pub fn prepare_gutter_run(&self, marker_id: &str) -> Result<GutterRun, String> {
        if self.trust_state != ProjectTrustState::Trusted {
            return Err(self.l10n.t("trust-banner"));
        }
        let marker = self
            .index
            .run_markers()
            .iter()
            .find(|m| m.id == marker_id)
            .cloned()
            .ok_or_else(|| format!("marker `{marker_id}` not found"))?;
        if marker.kind.label().starts_with("go-") && marker.kind.label() != "go-main" {
            return Ok(GutterRun::GoTest {
                runner: GoTestRunner::new(),
                workspace_root: self.workspace_root.clone(),
                marker,
            });
        }
        Ok(GutterRun::Config(RunConfiguration {
            id: marker.id.clone(),
            name: marker.display_name.clone(),
            kind: marker.kind.label().to_string(),
            program: marker.command.first().cloned().unwrap_or_default(),
            args: marker.command.iter().skip(1).cloned().collect(),
            working_dir: ".".into(),
            env: BTreeMap::new(),
            env_files: vec![],
            before_launch: vec![],
            compound_members: vec![],
            source_file: Some(marker.rel_path),
            source_line: Some(marker.line),
            ..RunConfiguration::default()
        }))
    }

    /// Records the outcome of a `go test` gutter run (computed off the UI thread).
    pub fn finish_go_test_run(
        &mut self,
        marker: &RunLineMarker,
        result: Result<glcode_lsp::test_runner::TestRunOutput, String>,
    ) -> Result<String, String> {
        let out = result?;
        let summary = format!(
            "{} -> exit={} (pass={} fail={} skip={})",
            marker.display_name, out.exit_code, out.tree.passed, out.tree.failed, out.tree.skipped
        );
        self.last_test_tree = Some(out.tree);
        self.last_run_output = format!("{}\n{}", summary, out.stderr);
        self.layout.bottom_active = Some(ToolWindowId::RunTests);
        self.status_message = summary.clone();
        Ok(summary)
    }

    /// Synchronous gutter run (headless/CLI). The GUI uses [`Self::prepare_gutter_run`] and
    /// runs the work in the background instead.
    pub fn run_gutter_marker(&mut self, marker_id: &str) -> Result<String, String> {
        match self.prepare_gutter_run(marker_id)? {
            GutterRun::GoTest {
                runner,
                workspace_root,
                marker,
            } => {
                let res = runner
                    .run_marker(&workspace_root, &marker)
                    .map_err(|e| e.to_string());
                self.finish_go_test_run(&marker, res)
            }
            GutterRun::Config(cfg) => {
                let outs = execute_run_config(&self.workspace_root, &cfg, &self.run_configs)
                    .map_err(|e| e.to_string())?;
                let text = outs
                    .iter()
                    .map(|o| {
                        format!(
                            "[exit {} in {}ms]\n{}{}",
                            o.exit_code, o.elapsed_ms, o.stdout, o.stderr
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.last_run_output = text.clone();
                self.layout.bottom_active = Some(ToolWindowId::RunTests);
                self.status_message = format!("Finished {}", cfg.name);
                Ok(text)
            }
        }
    }

    /// Returns all available Run/Build configurations: saved `.glcode/run/*.toml` configs first,
    /// followed by auto-discovered build/run targets and gutter markers not shadowed by saved IDs.
    pub fn all_run_configurations(&self) -> Vec<RunConfiguration> {
        let mut all = self.run_configs.clone();
        let mut seen: BTreeSet<String> = all.iter().map(|c| c.id.clone()).collect();
        for cfg in &self.auto_run_configs {
            if seen.insert(cfg.id.clone()) {
                all.push(cfg.clone());
            }
        }
        for m in self.index.run_markers().iter().take(60) {
            if seen.insert(m.id.clone()) {
                all.push(RunConfiguration {
                    id: m.id.clone(),
                    name: m.display_name.clone(),
                    kind: m.kind.label().to_string(),
                    program: m.command.first().cloned().unwrap_or_default(),
                    args: m.command.iter().skip(1).cloned().collect(),
                    working_dir: ".".into(),
                    source_file: Some(m.rel_path.clone()),
                    source_line: Some(m.line),
                    store_as_project_file: false,
                    ..RunConfiguration::default()
                });
            }
        }
        all
    }

    pub fn is_saved_run_config(&self, id: &str) -> bool {
        self.run_configs.iter().any(|c| c.id == id)
    }

    pub fn find_run_configuration(&self, id: &str) -> Option<RunConfiguration> {
        self.all_run_configurations()
            .into_iter()
            .find(|c| c.id == id)
    }

    /// Selects the best Build configuration for `Build Project` (`Ctrl+F9`).
    pub fn default_build_configuration(&self) -> Option<RunConfiguration> {
        if let Some(ref active_id) = self.active_run_config_id {
            if let Some(cfg) = self.find_run_configuration(active_id) {
                if cfg.is_build_target {
                    return Some(cfg);
                }
            }
        }
        if let Some(cfg) = self.run_configs.iter().find(|c| c.is_build_target) {
            return Some(cfg.clone());
        }
        if let Some(cfg) = self.auto_run_configs.iter().find(|c| c.is_build_target) {
            return Some(cfg.clone());
        }
        self.all_run_configurations().into_iter().next()
    }

    /// Creates or updates a Run/Build configuration, persisting it to `.glcode/run/<id>.toml` when requested.
    pub fn save_run_configuration(&mut self, mut cfg: RunConfiguration) -> Result<(), String> {
        cfg.sync_command_from_options();
        if cfg.store_as_project_file {
            save_run_config(&self.workspace_root, &cfg).map_err(|e| e.to_string())?;
        }
        if let Some(existing) = self.run_configs.iter_mut().find(|c| c.id == cfg.id) {
            *existing = cfg.clone();
        } else {
            self.run_configs.push(cfg.clone());
            self.run_configs.sort_by(|a, b| a.name.cmp(&b.name));
        }
        self.active_run_config_id = Some(cfg.id);
        Ok(())
    }

    /// Deletes a saved Run/Build configuration from memory and `.glcode/run/`.
    pub fn delete_run_configuration(&mut self, id: &str) -> Result<bool, String> {
        let removed_disk =
            delete_run_config(&self.workspace_root, id).map_err(|e| e.to_string())?;
        let before = self.run_configs.len();
        self.run_configs.retain(|c| c.id != id);
        if self.active_run_config_id.as_deref() == Some(id) {
            self.active_run_config_id = self.all_run_configurations().first().map(|c| c.id.clone());
        }
        Ok(removed_disk || self.run_configs.len() != before)
    }

    /// Re-runs project auto-detection for build/run configurations.
    pub fn rediscover_run_configurations(&mut self) {
        let det = detect_project(&self.workspace_root);
        self.auto_run_configs = auto_discover_run_configs(&self.workspace_root, &det);
    }

    /// Imports JetBrains `.idea/runConfigurations/*.xml` into `.glcode/run/*.toml`.
    pub fn import_idea_run_configurations(&mut self) -> Result<usize, String> {
        let rep = import_from_idea_dir(&self.workspace_root);
        let mut imported = 0usize;
        for rc in rep.run_configs {
            self.save_run_configuration(rc)?;
            imported += 1;
        }
        self.status_message = self
            .l10n
            .t_args("rc-imported", &[("count", &imported.to_string())]);
        Ok(imported)
    }

    /// Executes any saved, auto-discovered, or gutter Run/Build configuration synchronously.
    pub fn run_configuration_by_id(&mut self, id: &str) -> Result<String, String> {
        if self.trust_state != ProjectTrustState::Trusted {
            return Err(self.l10n.t("trust-banner"));
        }
        let all = self.all_run_configurations();
        let cfg = all
            .iter()
            .find(|c| c.id == id)
            .cloned()
            .ok_or_else(|| format!("run configuration `{id}` not found"))?;
        self.active_run_config_id = Some(cfg.id.clone());

        if self.index.run_markers().iter().any(|m| m.id == id) && !self.is_saved_run_config(id) {
            return self.run_gutter_marker(id);
        }

        let outs =
            execute_run_config(&self.workspace_root, &cfg, &all).map_err(|e| e.to_string())?;
        let text = outs
            .iter()
            .map(|o| {
                format!(
                    "[exit {} in {}ms]\n{}{}",
                    o.exit_code, o.elapsed_ms, o.stdout, o.stderr
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.last_run_output = text.clone();
        self.layout.bottom_active = Some(ToolWindowId::RunTests);
        self.status_message = format!("Finished {}", cfg.name);
        Ok(text)
    }

    pub fn trust_current_project(&mut self) {
        let _ = self.state_db.set_trusted(&self.workspace_root, true);
        self.trust_state = ProjectTrustState::Trusted;
        // Apply what Restricted Mode held back.
        let user_settings = user_settings_path();
        self.settings =
            Settings::load_layered(user_settings.as_deref(), Some(&self.workspace_root));
        for ds in load_saved_datasources(&self.workspace_root) {
            if !self.db_datasources.iter().any(|d| d.id == ds.id) {
                self.db_manager.add_connection(ds.clone());
                self.db_datasources.push(ds);
            }
        }
        if !cfg!(test) {
            self.lsp.set_enabled(true);
        }
        self.status_message = self.l10n.t("trust-granted");
    }

    pub fn switch_theme(&mut self, theme_id: &str) {
        self.theme = find_theme(theme_id);
        self.settings.theme = self.theme.id.clone();
        self.save_user_settings();
        self.status_message = format!("Theme: {}", self.theme.name);
    }

    pub fn cycle_theme(&mut self) {
        let all = builtin_themes();
        let cur = all.iter().position(|t| t.id == self.theme.id).unwrap_or(0);
        let next = &all[(cur + 1) % all.len()];
        self.switch_theme(&next.id);
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.l10n.set_locale(locale);
        self.settings.locale = locale.code().to_string();
        self.save_user_settings();
        self.status_message = format!(
            "Locale: {} ({})",
            locale.native_name(),
            locale.code().to_uppercase()
        );
    }

    pub fn toggle_locale(&mut self) {
        let next = self.l10n.locale().next();
        self.set_locale(next);
    }

    pub fn switch_keymap_preset(&mut self, preset: KeymapPreset) {
        self.settings.keymap = preset.id().to_string();
        self.keymap = Keymap::with_overrides(preset, &self.settings.keymap_overrides);
        self.save_user_settings();
        self.status_message = format!("Keymap: {:?}", preset);
    }

    /// Sets or unbinds a custom keybinding override for `action_id` and persists it.
    pub fn set_keymap_override(&mut self, action_id: &str, shortcut: &str, clear_conflicts: bool) {
        let canon = glcode_core::keymaps::canonical_action_id(action_id).to_string();
        let sc = shortcut.trim().to_string();
        if clear_conflicts && !sc.is_empty() {
            let conflicting: Vec<String> = self
                .keymap
                .actions_for_shortcut(&sc)
                .into_iter()
                .filter(|b| b.action_id != canon)
                .map(|b| b.action_id.clone())
                .collect();
            for other in conflicting {
                self.keymap.set_override(&other, "");
                self.settings.keymap_overrides.insert(other, String::new());
            }
        }
        self.keymap.set_override(&canon, &sc);
        let def = self.keymap.default_shortcut_for(&canon).unwrap_or_default();
        if sc.eq_ignore_ascii_case(&def) {
            self.settings.keymap_overrides.remove(&canon);
        } else {
            self.settings.keymap_overrides.insert(canon, sc);
        }
        self.save_user_settings();
    }

    /// Resets a single action's shortcut back to the active preset's default.
    pub fn reset_keymap_override(&mut self, action_id: &str) {
        let canon = glcode_core::keymaps::canonical_action_id(action_id).to_string();
        self.keymap.reset_action(&canon);
        self.settings.keymap_overrides.remove(&canon);
        self.save_user_settings();
    }

    /// Resets all custom keymap overrides back to the active preset's defaults.
    pub fn reset_all_keymap_overrides(&mut self) {
        self.settings.keymap_overrides.clear();
        self.keymap = Keymap::for_preset(self.keymap.preset);
        self.save_user_settings();
    }

    /// Toggles automatic file saving on/off (0 = disabled, 1500 ms default) and persists it.
    pub fn set_auto_save_enabled(&mut self, enabled: bool) {
        // Re-enabling restores the user's configured delay instead of a hardcoded one.
        self.settings.editor.auto_save_ms = if !enabled {
            0
        } else if self.settings.editor.auto_save_ms > 0 {
            self.settings.editor.auto_save_ms
        } else {
            Settings::default().editor.auto_save_ms.max(1500)
        };
        self.save_user_settings();
    }

    /// Toggles the right-hand code minimap (scaled scrollbar) on all editor panes and persists it.
    pub fn set_minimap_enabled(&mut self, enabled: bool) {
        self.settings.editor.minimap = enabled;
        self.save_user_settings();
    }

    /// Flips `settings.editor.minimap` and returns the new state.
    pub fn toggle_minimap(&mut self) -> bool {
        let next = !self.settings.editor.minimap;
        self.set_minimap_enabled(next);
        next
    }

    /// Applies `edit` to the running settings and to the user's `settings.toml`; the project's
    /// `.glcode/settings.toml` is not written. Leave the options in
    /// [`Self::project_setting_keys`] alone: the project file sets their running values.
    pub fn edit_user_settings(&mut self, edit: impl Fn(&mut Settings)) -> std::io::Result<()> {
        edit(&mut self.settings);
        let Some(path) = user_settings_path() else {
            return Ok(());
        };
        let mut user = Settings::load_layered(Some(&path), None);
        edit(&mut user);
        user.save_to(&path)
    }

    /// Options that the project's `.glcode/settings.toml` sets, dotted like `editor.font_size`.
    /// Empty in Restricted Mode, which does not apply that file.
    pub fn project_setting_keys(&self) -> BTreeSet<String> {
        if self.trust_state == ProjectTrustState::Trusted {
            Settings::project_keys(&self.workspace_root)
        } else {
            BTreeSet::new()
        }
    }

    /// The editor font size with the zoom applied.
    pub fn editor_font_size(&self) -> f32 {
        let fallback = EditorSettings::default().font_size;
        zoomed_font_size(self.settings.editor.font_size, fallback, self.font_zoom)
    }

    /// The terminal font size with the zoom applied.
    pub fn terminal_font_size(&self) -> f32 {
        let fallback = TerminalSettings::default().font_size;
        zoomed_font_size(self.settings.terminal.font_size, fallback, self.font_zoom)
    }

    /// The terminal's font family and size with the zoom applied: the editor's with
    /// `terminal.use_editor_font`.
    pub fn terminal_font(&self) -> (&str, f32) {
        if self.settings.terminal.use_editor_font {
            (&self.settings.editor.font_family, self.editor_font_size())
        } else {
            (
                &self.settings.terminal.font_family,
                self.terminal_font_size(),
            )
        }
    }

    /// Makes the editor and terminal text `steps` pixels larger, or smaller when `steps` is
    /// negative, until [`Self::reset_font_zoom`] or a restart.
    pub fn zoom_font(&mut self, steps: i32) {
        let base = valid_font_size(
            self.settings.editor.font_size,
            EditorSettings::default().font_size,
        );
        // Clamp the old zoom too: the size in the settings may have changed since.
        let (lo, hi) = (FONT_SIZE_MIN - base, FONT_SIZE_MAX - base);
        self.font_zoom = (self.font_zoom.clamp(lo, hi) + steps as f32).clamp(lo, hi);
        self.report_font_size();
    }

    /// Returns the editor and terminal to the font sizes in the settings.
    pub fn reset_font_zoom(&mut self) {
        self.font_zoom = 0.0;
        self.report_font_size();
    }

    fn report_font_size(&mut self) {
        let size = self.editor_font_size().to_string();
        self.status_message = self.l10n.t_args("font-size-status", &[("size", &size)]);
    }

    /// Persists user-level settings (`theme`, `locale`, `keymap`, `keymap_overrides`, `auto_save_ms`, `disabled_plugins`)
    /// to `~/.config/glcode/settings.toml` (skipped during unit tests to avoid mutating user config).
    ///
    /// Only these user-level fields are copied into the file as it is on disk; values that
    /// came from the project's `.glcode/settings.toml` are never written into the user's global
    /// settings (they would otherwise leak into every other project).
    pub fn save_user_settings(&self) {
        let Some(path) = user_settings_path() else {
            return;
        };
        let mut user = Settings::load_layered(Some(&path), None);
        user.theme = self.settings.theme.clone();
        user.locale = self.settings.locale.clone();
        user.keymap = self.settings.keymap.clone();
        user.keymap_overrides = self.settings.keymap_overrides.clone();
        user.editor.auto_save_ms = self.settings.editor.auto_save_ms;
        user.editor.minimap = self.settings.editor.minimap;
        user.disabled_plugins = self.settings.disabled_plugins.clone();
        user.markdown_view_mode = self.settings.markdown_view_mode.clone();
        user.ai.offline_mode = self.settings.ai.offline_mode;
        let _ = user.save_to(&path);
    }

    /// Returns `(enabled_count, total_count)` across all built-in and user-installed plugins.
    pub fn plugin_counts(&self) -> (usize, usize) {
        let all = self.plugin_host.list_plugins();
        let total = all.len();
        let enabled = all
            .into_iter()
            .filter(|p| p.state == PluginState::Enabled)
            .count();
        (enabled, total)
    }

    /// Enables or disables a built-in or user-installed plugin and persists the choice in user settings.
    pub fn set_plugin_enabled(
        &mut self,
        plugin_id: &str,
        enabled: bool,
    ) -> Result<PluginState, HostError> {
        if enabled {
            self.plugin_host.enable(plugin_id)?;
        } else {
            self.plugin_host.disable(plugin_id)?;
        }
        self.settings.disabled_plugins = self.plugin_host.disabled_plugin_ids();
        self.save_user_settings();
        let name = self
            .plugin_host
            .get(plugin_id)
            .map(|p| p.manifest.name.clone())
            .unwrap_or_else(|| plugin_id.to_string());
        let key = if enabled {
            "plugins-toggled-enabled"
        } else {
            "plugins-toggled-disabled"
        };
        self.status_message = self.l10n.t_args(key, &[("name", &name)]);
        Ok(if enabled {
            PluginState::Enabled
        } else {
            PluginState::Disabled
        })
    }

    /// Toggles the enabled/disabled state of a plugin and persists the change.
    pub fn toggle_plugin(&mut self, plugin_id: &str) -> Result<PluginState, HostError> {
        let currently_enabled = self
            .plugin_host
            .get(plugin_id)
            .ok_or_else(|| HostError::NotFound(plugin_id.to_string()))?
            .state
            == PluginState::Enabled;
        self.set_plugin_enabled(plugin_id, !currently_enabled)
    }

    /// Installs a plugin from a local file (`.glcode-plugin`, `.zip`, `.tar.gz`, `.tgz`, `plugin.toml`, `.wasm`)
    /// into [`Self::plugins_dir`], validates and registers it, and syncs settings.
    pub fn install_plugin_from_file(
        &mut self,
        file_path: &Path,
        replace_existing: bool,
    ) -> Result<String, HostError> {
        let plugin_id =
            self.plugin_host
                .install_from_file(&self.plugins_dir, file_path, replace_existing)?;
        self.settings.disabled_plugins = self.plugin_host.disabled_plugin_ids();
        self.save_user_settings();
        let name = self
            .plugin_host
            .get(&plugin_id)
            .map(|p| p.manifest.name.clone())
            .unwrap_or_else(|| plugin_id.clone());
        self.status_message = self.l10n.t_args("plugins-installed-ok", &[("name", &name)]);
        Ok(plugin_id)
    }

    /// Uninstalls a user-installed plugin from [`Self::plugins_dir`] (refuses built-in plugins).
    pub fn uninstall_plugin(&mut self, plugin_id: &str) -> Result<(), HostError> {
        let name = self
            .plugin_host
            .get(plugin_id)
            .map(|p| p.manifest.name.clone())
            .unwrap_or_else(|| plugin_id.to_string());
        self.plugin_host
            .uninstall_from_dir(&self.plugins_dir, plugin_id)?;
        self.settings.disabled_plugins = self.plugin_host.disabled_plugin_ids();
        self.save_user_settings();
        self.status_message = self
            .l10n
            .t_args("plugins-uninstalled-ok", &[("name", &name)]);
        Ok(())
    }

    /// Returns `true` when the built-in Markdown WYSIWYG & Preview plugin is enabled.
    pub fn is_markdown_plugin_enabled(&self) -> bool {
        self.plugin_host
            .get(MARKDOWN_PLUGIN_ID)
            .is_some_and(|p| p.state == PluginState::Enabled)
    }

    /// Returns `true` when the active editor tab is a Markdown file (`.md`, `.markdown`, `.mdx`).
    pub fn is_active_tab_markdown(&self) -> bool {
        self.active_tab()
            .is_some_and(|t| t.doc.language == EditorLanguage::Markdown)
    }

    /// Returns `true` when Markdown Studio modes (WYSIWYG / Live / Preview / Source) should be shown.
    pub fn active_markdown_studio_enabled(&self) -> bool {
        self.is_markdown_plugin_enabled() && self.is_active_tab_markdown()
    }

    /// Switches and persists the active Markdown view mode (`Wysiwyg`, `LiveSplit`, `Preview`, `Source`).
    pub fn set_markdown_view_mode(&mut self, mode: MarkdownViewMode) {
        self.markdown_view_mode = mode;
        self.settings.markdown_view_mode = mode.as_str().to_string();
        self.save_user_settings();
    }

    /// Applies a minimal transactional diff to update the active Markdown buffer (used by WYSIWYG
    /// sync and interactive task toggles) while preserving undo/redo, dirty flag, and Git diff.
    pub fn replace_active_markdown_text(&mut self, label: &str, new_text: String) -> bool {
        let idx = self.active_tab;
        let Some(tab) = self.open_tabs.get_mut(idx) else {
            return false;
        };
        if tab.doc.is_large_file() {
            return false;
        }
        let old_text = tab.doc.buffer.to_string();
        if old_text == new_text {
            return false;
        }
        // Compute minimal UTF-8 char-boundary edit span so undo history and highlighting stay crisp.
        let mut prefix = 0usize;
        for (a, b) in old_text.chars().zip(new_text.chars()) {
            if a == b {
                prefix += a.len_utf8();
            } else {
                break;
            }
        }
        let old_rem = &old_text[prefix..];
        let new_rem = &new_text[prefix..];
        let mut suffix = 0usize;
        for (a, b) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
            if a == b {
                suffix += a.len_utf8();
            } else {
                break;
            }
        }
        let edit_start = prefix;
        let edit_end = old_text.len() - suffix;
        let insert_slice = new_text[prefix..new_text.len() - suffix].to_string();
        let edit = TextEdit::new(edit_start, edit_end, insert_slice);
        let ts = now_ms();
        if tab.doc.apply_edits(label, vec![edit], ts).is_err() {
            return false;
        }
        tab.doc.cursors.clamp_to_buffer(&tab.doc.buffer);
        self.recompute_tab_gutter_diff(idx);
        true
    }

    /// Toggles a GFM task checkbox (`- [ ]` <-> `- [x]`) on `line_0based` in the active Markdown file.
    pub fn toggle_active_markdown_task(&mut self, line_0based: usize) -> bool {
        let Some(src) = self.active_tab().map(|t| t.doc.buffer.to_string()) else {
            return false;
        };
        let Some(updated) = toggle_task_checkbox(&src, line_0based) else {
            return false;
        };
        self.replace_active_markdown_text("Toggle Markdown Task", updated)
    }

    /// Applies a Markdown formatting toolbar action to the active source editor selection.
    pub fn apply_active_markdown_format(&mut self, action: MdFormatAction) -> bool {
        let idx = self.active_tab;
        let (src, sel_start, sel_end) = match self.open_tabs.get(idx) {
            Some(tab) if !tab.doc.is_large_file() => {
                let p = tab.doc.cursors.primary();
                (tab.doc.buffer.to_string(), p.start(), p.end())
            }
            _ => return false,
        };
        let (updated, new_a, new_b) = apply_markdown_format(&src, sel_start, sel_end, action);
        if !self.replace_active_markdown_text("Markdown Format", updated) {
            return false;
        }
        if let Some(tab) = self.open_tabs.get_mut(idx) {
            tab.doc.cursors = CursorSet::from_selections(vec![Selection::new(new_a, new_b)]);
            tab.doc.cursors.clamp_to_buffer(&tab.doc.buffer);
        }
        true
    }

    pub fn execute_sql_scratch(&mut self, sql: &str) -> Result<QueryResult, String> {
        self.execute_sql_on("scratch-sqlite", sql)
    }

    pub fn execute_sql_on(
        &mut self,
        connection_id: &str,
        sql: &str,
    ) -> Result<QueryResult, String> {
        let res = self
            .db_manager
            .execute_query(connection_id, sql)
            .map_err(|e| e.to_string())?;
        self.active_db_id = connection_id.to_string();
        self.last_db_result = Some(res.clone());
        self.layout.bottom_active = Some(ToolWindowId::Database);
        self.status_message = format!("SQL OK ({} rows, {} ms)", res.rows.len(), res.elapsed_ms);
        Ok(res)
    }

    /// Records results of SQL that ran elsewhere (background network jobs) like
    /// [`Self::execute_sql_on`] does.
    pub fn record_sql_results(&mut self, connection_id: &str, results: &[QueryResult]) {
        self.active_db_id = connection_id.to_string();
        if let Some(last) = results.last() {
            self.last_db_result = Some(last.clone());
            self.status_message = format!(
                "SQL OK ({} stmt(s), {} rows, {} ms)",
                results.len(),
                last.rows.len(),
                last.elapsed_ms
            );
        }
        self.layout.bottom_active = Some(ToolWindowId::Database);
    }

    pub fn execute_sql_script_on(
        &mut self,
        connection_id: &str,
        script: &str,
    ) -> Result<Vec<QueryResult>, String> {
        let results = self
            .db_manager
            .execute_script(connection_id, script)
            .map_err(|e| e.to_string())?;
        self.active_db_id = connection_id.to_string();
        if let Some(last) = results.last() {
            self.last_db_result = Some(last.clone());
            self.status_message = format!(
                "SQL OK ({} stmt(s), {} rows, {} ms)",
                results.len(),
                last.rows.len(),
                last.elapsed_ms
            );
        }
        self.layout.bottom_active = Some(ToolWindowId::Database);
        Ok(results)
    }

    /// Saves (or updates) a database data source configuration and optional transient session password.
    pub fn save_db_datasource(
        &mut self,
        cfg: ConnectionConfig,
        session_password: Option<String>,
    ) -> Result<(), String> {
        self.save_db_datasource_with_remember(cfg, session_password, false)
    }

    /// Saves (or updates) a database data source configuration, optionally persisting its
    /// password in the user-private `0600` credential vault (`~/.config/glcode/db-secrets.json`)
    /// referenced strictly by a `keyring:` key so plaintext passwords never touch workspace files.
    pub fn save_db_datasource_with_remember(
        &mut self,
        mut cfg: ConnectionConfig,
        password: Option<String>,
        remember_password: bool,
    ) -> Result<(), String> {
        let id = cfg.id.clone();
        let prev_key = self
            .db_datasources
            .iter()
            .find(|d| d.id == id)
            .and_then(|d| d.password_secret_key.clone());

        if remember_password {
            let key = db_secret_key_for(&self.workspace_root, &id);
            match password {
                Some(ref pw) if !pw.is_empty() => {
                    persist_db_password_vault(&key, pw)?;
                    cfg.password_secret_key = Some(key);
                    self.db_manager.set_session_password(&id, Some(pw.clone()));
                }
                Some(_) => {
                    // Explicit empty password -> clear saved secret.
                    if let Some(old) = prev_key.as_deref().filter(|k| k.starts_with("keyring:")) {
                        delete_db_password_vault(old);
                    }
                    if cfg
                        .password_secret_key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("keyring:"))
                    {
                        cfg.password_secret_key = None;
                    }
                    self.db_manager.set_session_password(&id, None);
                }
                None => {
                    // Leave any existing keyring reference intact.
                }
            }
        } else {
            // Session-only mode: remove any previously saved keyring secret.
            if let Some(old) = prev_key
                .as_deref()
                .filter(|k| k.starts_with("keyring:"))
                .or_else(|| {
                    cfg.password_secret_key
                        .as_deref()
                        .filter(|k| k.starts_with("keyring:"))
                })
            {
                delete_db_password_vault(old);
            }
            if cfg
                .password_secret_key
                .as_deref()
                .is_some_and(|k| k.starts_with("keyring:"))
            {
                cfg.password_secret_key = None;
            }
            if let Some(pw) = password {
                self.db_manager
                    .set_session_password(&id, (!pw.is_empty()).then_some(pw));
            }
        }

        if let Some(slot) = self.db_datasources.iter_mut().find(|d| d.id == id) {
            *slot = cfg.clone();
        } else {
            self.db_datasources.push(cfg.clone());
        }
        self.db_manager.add_connection(cfg);
        self.active_db_id = id;
        self.persist_db_datasources()
    }

    /// Removes a database data source configuration by ID (and deletes any saved vault password).
    pub fn remove_db_datasource(&mut self, id: &str) -> Result<bool, String> {
        let before = self.db_datasources.len();
        if let Some(key) = self
            .db_datasources
            .iter()
            .find(|d| d.id == id)
            .and_then(|d| d.password_secret_key.as_deref())
            .filter(|k| k.starts_with("keyring:"))
        {
            delete_db_password_vault(key);
        }
        self.db_datasources.retain(|d| d.id != id);
        self.db_manager.remove_connection(id);
        if self.active_db_id == id {
            self.active_db_id = self
                .db_datasources
                .first()
                .map(|d| d.id.clone())
                .unwrap_or_default();
        }
        self.persist_db_datasources()?;
        Ok(self.db_datasources.len() != before)
    }

    /// Re-scans the workspace for database datasources from `.env`, `compose.yaml`, and SQLite files.
    pub fn rediscover_db_datasources(&mut self) -> Vec<ConnectionConfig> {
        let found = discover_datasources_from_workspace(&self.workspace_root);
        let mut added = Vec::new();
        for ds in found {
            if !self
                .db_datasources
                .iter()
                .any(|existing| existing.id == ds.id)
            {
                self.db_manager.add_connection(ds.clone());
                self.db_datasources.push(ds.clone());
                added.push(ds);
            }
        }
        if !added.is_empty() {
            let _ = self.persist_db_datasources();
        }
        added
    }

    /// Persists all non-scratch datasources to `<workspace_root>/.glcode/datasources.json`.
    pub fn persist_db_datasources(&self) -> Result<(), String> {
        let to_save: Vec<ConnectionConfig> = self
            .db_datasources
            .iter()
            .filter(|d| d.id != "scratch-sqlite")
            .cloned()
            .collect();
        save_datasources(&self.workspace_root, &to_save).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn execute_http_spec(&mut self, spec: &HttpRequestSpec) -> Result<HttpResponse, String> {
        let resp = execute_http_plain(spec, std::time::Duration::from_secs(5))?;
        self.last_http_response = Some(resp.clone());
        self.layout.bottom_active = Some(ToolWindowId::HttpClient);
        self.status_message = format!(
            "HTTP {} {} ({} ms)",
            resp.status_code, resp.status_text, resp.elapsed_ms
        );
        Ok(resp)
    }

    /// Re-detects `.git` presence if a repository was initialized or removed after opening the workspace.
    fn ensure_git_repo_fresh(&mut self) -> bool {
        if self.git_repo.is_none() {
            if self.workspace_root.join(".git").exists() {
                if let Ok(repo) = GitRepo::open(&self.workspace_root) {
                    self.git_repo = Some(repo);
                    return true;
                }
            }
            return false;
        }
        let still_exists = self
            .git_repo
            .as_ref()
            .is_some_and(|r| r.root().join(".git").exists());
        if !still_exists {
            self.git_repo = None;
            self.git_branch = None;
            self.git_status.clear();
            self.git_branches.clear();
            self.git_tags.clear();
            self.git_remotes.clear();
            self.git_stashes.clear();
            self.git_recent_branches.clear();
            self.git_graph = GraphLayout::default();
            self.git_log.clear();
            self.git_repo_state = RepoOpState::Clean;
            self.git_state_stamp.clear();
            for tab in &mut self.open_tabs {
                tab.vcs_base_text = None;
                tab.gutter_diff.clear();
                tab.blame.clear();
            }
            return true;
        }
        false
    }

    /// Lightweight working-tree Git refresh (`git status` + gutter diffs of affected open tabs).
    /// Returns `true` if `self.git_status` changed.
    fn refresh_git_working_tree(&mut self, changed_rel_paths: Option<&[String]>) -> bool {
        let Some(ref repo) = self.git_repo else {
            return false;
        };
        let new_status = repo.status().unwrap_or_default();
        let status_changed = new_status != self.git_status;
        self.git_status = new_status;
        let open_count = self.open_tabs.len();
        for idx in 0..open_count {
            let rel = self.open_tabs[idx].rel_path.clone();
            let should_refresh = match changed_rel_paths {
                Some(paths) => paths.iter().any(|p| p == &rel),
                None => status_changed,
            };
            if should_refresh {
                let (base, diff, blame) = self.vcs_annotations(&rel, &self.open_tabs[idx].doc);
                self.open_tabs[idx].vcs_base_text = base;
                self.open_tabs[idx].gutter_diff = diff;
                self.open_tabs[idx].blame = blame;
            }
        }
        status_changed
    }

    /// Whether the workspace still has to be verified after an instant open.
    pub fn verification_pending(&self) -> bool {
        self.verify_pending
    }

    /// Off-UI-thread work after [`Self::open_workspace_deferred_with_progress`]: walks the tree
    /// (re-indexing only what changed since the cache was written), scans TODOs, fetches the
    /// full Git snapshot and persists the refreshed cache. `None` when nothing is pending.
    pub fn deferred_verification_job(
        &self,
    ) -> Option<impl FnOnce() -> DeferredVerification + Send + 'static> {
        if !self.verify_pending {
            return None;
        }
        let root = self.workspace_root.clone();
        let cache_path = root.join(".glcode/index.bin");
        let cfg = self.scan_config();
        let repo = self.git_repo.clone();
        let filter = self.git_log_filter.clone();
        Some(move || {
            let (git, index) = std::thread::scope(|scope| {
                let git = scope.spawn(|| {
                    repo.as_ref()
                        .map(|r| fetch_git_snapshot_parallel(r, &filter))
                });
                let index = WorkspaceIndex::open_or_build_with_manifest(&root, &cache_path, &cfg)
                    .map_err(|e| e.to_string());
                (git.join().ok().flatten(), index)
            });
            let index = index.map(|(index, report, manifest)| {
                let todos = index.todos();
                let http = collect_http_requests(&index);
                #[cfg(not(test))]
                if report.indexed_files > 0 || report.removed_files > 0 || !cache_path.exists() {
                    let _ = write_cache_bytes_atomic(&serialize_index(&index), &cache_path);
                }
                VerifiedIndex {
                    index,
                    report,
                    manifest,
                    todos,
                    http,
                }
            });
            DeferredVerification { index, git }
        })
    }

    /// Swaps in the verified index and the full Git snapshot. Files saved while verification
    /// ran are caught by the watcher seeded here (its baseline is the verification's walk).
    pub fn apply_deferred_verification(&mut self, v: DeferredVerification) -> DiskSyncReport {
        self.verify_pending = false;
        let mut report = DiskSyncReport::default();
        if self.git_repo.is_some() {
            self.apply_git_snapshot(v.git);
            report.git_changed = true;
        }
        match v.index {
            Ok(verified) => {
                let changed =
                    verified.report.indexed_files > 0 || verified.report.removed_files > 0;
                self.fs_watcher = WorkspaceWatcher::from_manifest(
                    self.workspace_root.clone(),
                    Duration::ZERO,
                    &verified.manifest,
                );
                self.index = verified.index;
                self.todos = verified.todos;
                self.http_requests = verified.http;
                report.fs_changed = changed;
            }
            Err(e) => {
                self.status_message = format!("index verification failed: {e}");
            }
        }
        report
    }

    pub fn refresh_git(&mut self) {
        self.ensure_git_repo_fresh();
        let snap = self
            .git_repo
            .as_ref()
            .map(|repo| fetch_git_snapshot_parallel(repo, &self.git_log_filter));
        self.apply_git_snapshot(snap);
    }

    /// Stores a fetched snapshot (`None`: no repository) and refreshes per-tab VCS annotations.
    fn apply_git_snapshot(&mut self, snap: Option<GitSnapshot>) {
        if let Some(snap) = snap {
            self.git_branch = snap.branch;
            self.git_status = snap.status;
            self.git_branches = snap.branches;
            self.git_tags = snap.tags;
            self.git_remotes = snap.remotes;
            self.git_stashes = snap.stashes;
            self.git_recent_branches = snap.recent_branches;
            self.git_repo_state = snap.repo_state;
            self.git_graph = snap.graph;
            self.git_log = snap.log;
        }
        self.git_state_stamp = compute_git_state_stamp(self.git_repo.as_ref());
        // The cached HEAD text of a tab only changes when HEAD moves: one `rev-parse` instead
        // of `git show` (and `git blame`) for every open tab on every refresh.
        let head = self
            .git_repo
            .as_ref()
            .and_then(|r| r.run_git(&["rev-parse", "--verify", "-q", "HEAD"]).ok())
            .map(|h| h.trim().to_string());
        let head_moved = head != self.vcs_head_oid;
        self.vcs_head_oid = head;
        let open_count = self.open_tabs.len();
        for idx in 0..open_count {
            if !head_moved && self.open_tabs[idx].vcs_base_text.is_some() {
                self.recompute_tab_gutter_diff(idx);
                continue;
            }
            let rel = self.open_tabs[idx].rel_path.clone();
            let (base, diff, blame) = self.vcs_annotations(&rel, &self.open_tabs[idx].doc);
            self.open_tabs[idx].vcs_base_text = base;
            self.open_tabs[idx].gutter_diff = diff;
            self.open_tabs[idx].blame = blame;
        }
    }

    /// Recomputes only the commit graph layout using `self.git_log_filter` (fast filter updates).
    pub fn refresh_git_graph_only(&mut self) {
        if let Some(ref repo) = self.git_repo {
            self.git_graph = repo
                .commit_graph_layout(&self.git_log_filter)
                .unwrap_or_default();
        }
    }

    /// Returns detailed tracking info for the currently checked-out branch, if any.
    pub fn current_branch_detail(&self) -> Option<&BranchDetail> {
        self.git_branches
            .iter()
            .find(|b| b.is_current && !b.is_remote)
    }

    /// Toggles favorite status for a branch name (shown starred in the Branches popup).
    pub fn toggle_favorite_branch(&mut self, name: &str) -> bool {
        if self.git_favorite_branches.contains(name) {
            self.git_favorite_branches.remove(name);
            false
        } else {
            self.git_favorite_branches.insert(name.to_string());
            true
        }
    }

    /// Converts a workspace-relative path to a repository-relative path (supports nested repos).
    pub fn git_repo_rel_path(&self, workspace_rel: &str) -> String {
        let Some(ref repo) = self.git_repo else {
            return workspace_rel.to_string();
        };
        let abs = self.abs_path(workspace_rel);
        let repo_root = fs::canonicalize(repo.root()).unwrap_or_else(|_| repo.root().to_path_buf());
        abs.strip_prefix(&repo_root)
            .or_else(|_| abs.strip_prefix(repo.root()))
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| workspace_rel.to_string())
    }

    /// Converts a Git repository-relative path into a workspace-relative path if it lies inside
    /// `self.workspace_root` (supports workspaces opened on a subdirectory of a monorepo).
    pub fn workspace_rel_from_git_path(&self, repo_rel: &str) -> Option<String> {
        let Some(ref repo) = self.git_repo else {
            return Some(repo_rel.to_string());
        };
        let repo_root = fs::canonicalize(repo.root()).unwrap_or_else(|_| repo.root().to_path_buf());
        let abs = repo_root.join(repo_rel);
        abs.strip_prefix(&self.workspace_root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    }

    /// Unstages the given workspace-relative entries (`git reset HEAD -- ...`).
    pub fn git_unstage_entries(&mut self, rels: &[String]) -> Result<(), String> {
        let Some(repo) = self.git_repo.clone() else {
            return Err(self.l10n.t("ui-not-git"));
        };
        for rel in rels {
            let repo_rel = self.git_repo_rel_path(rel);
            repo.unstage_file(&repo_rel).map_err(|e| e.to_string())?;
        }
        self.refresh_git();
        Ok(())
    }

    /// Checks open editor tabs against on-disk stamps, reloading clean tabs, closing vanished clean
    /// tabs, and reporting dirty conflicts without losing unsaved edits.
    fn sync_open_tabs(&mut self, report: &mut DiskSyncReport) {
        let mut to_close: Vec<usize> = Vec::new();
        let mut lsp_updates: Vec<(PathBuf, &'static str, String)> = Vec::new();

        for (idx, tab) in self.open_tabs.iter_mut().enumerate() {
            let abs = tab
                .doc
                .path
                .clone()
                .unwrap_or_else(|| self.workspace_root.join(&tab.rel_path));
            let current_stamp = DiskStamp::of(&abs);

            if current_stamp.is_none() {
                if !tab.doc.dirty {
                    to_close.push(idx);
                    report.closed_tabs.push(tab.rel_path.clone());
                }
                continue;
            }
            if current_stamp == tab.doc.disk_stamp() {
                continue;
            }

            if !tab.doc.dirty {
                if tab.doc.is_large_file() {
                    if tab.doc.reload_from_disk().is_ok() {
                        tab.scroll_line = 0;
                        tab.noticed_external_stamp = None;
                        report.reloaded_tabs.push(tab.rel_path.clone());
                    }
                    continue;
                }
                let Ok(bytes) = fs::read(&abs) else {
                    continue;
                };
                let disk_text = String::from_utf8_lossy(&bytes);
                if disk_text.as_ref() == tab.doc.buffer.to_string() {
                    tab.doc.set_disk_stamp(current_stamp);
                    tab.noticed_external_stamp = None;
                    continue;
                }
                if tab.doc.reload_from_disk().is_ok() {
                    let max_line = tab.doc.buffer.line_count().saturating_sub(1);
                    tab.scroll_line = tab.scroll_line.min(max_line);
                    tab.noticed_external_stamp = None;
                    let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
                    if !lsp_lang.is_empty() && !tab.doc.is_large_file() {
                        lsp_updates.push((abs, lsp_lang, tab.doc.buffer.to_string()));
                    }
                    report.reloaded_tabs.push(tab.rel_path.clone());
                }
            } else {
                // Dirty tab: if disk now matches memory, clear dirty cleanly; otherwise keep
                // unsaved edits intact and report the conflict once per external disk stamp.
                if !tab.doc.is_large_file() {
                    if let Ok(bytes) = fs::read(&abs) {
                        let disk_text = String::from_utf8_lossy(&bytes);
                        if disk_text.as_ref() == tab.doc.buffer.to_string() {
                            tab.doc.dirty = false;
                            tab.doc.set_disk_stamp(current_stamp);
                            tab.noticed_external_stamp = None;
                            report.reloaded_tabs.push(tab.rel_path.clone());
                            continue;
                        }
                    }
                }
                if tab.noticed_external_stamp != current_stamp {
                    tab.noticed_external_stamp = current_stamp;
                    report.dirty_conflicts.push(tab.rel_path.clone());
                }
            }
        }

        for (abs, lsp_lang, text) in lsp_updates {
            self.lsp.notify_change(&abs, lsp_lang, &text);
        }

        // Remove unmodified tabs whose backing files vanished on disk (e.g. `git stash -u` / branch switch).
        let closed_any = !to_close.is_empty();
        for idx in to_close.into_iter().rev() {
            if idx < self.open_tabs.len() {
                let removed = self.open_tabs.remove(idx);
                self.notify_lsp_tab_closed(&removed);
                if self.open_tabs.is_empty() {
                    self.active_tab = 0;
                    self.secondary_tab = None;
                } else {
                    if self.active_tab > idx || self.active_tab >= self.open_tabs.len() {
                        self.active_tab = self.active_tab.saturating_sub(1);
                    }
                    if let Some(sec) = self.secondary_tab {
                        if sec == idx {
                            self.secondary_tab = Some(self.active_tab);
                        } else if sec > idx {
                            self.secondary_tab = Some(sec - 1);
                        }
                    }
                }
            }
        }
        if closed_any {
            self.normalize_editor_tabs();
        }
    }

    fn finalize_sync_report(&mut self, report: &DiskSyncReport) {
        if (report.git_changed
            || report.fs_changed
            || !report.reloaded_tabs.is_empty()
            || !report.closed_tabs.is_empty())
            && !self.in_file_find_query.is_empty()
        {
            // Search the searched tab again, also when it is the other pane's.
            self.find_in_tab(self.searched_tab().unwrap_or(self.active_tab));
        }

        if let Some(first) = report.reloaded_tabs.first() {
            if report.reloaded_tabs.len() == 1 {
                self.status_message = self.l10n.t_args("status-reloaded-file", &[("path", first)]);
            } else {
                self.status_message = self.l10n.t("status-reloaded");
            }
        } else if let Some(first) = report.dirty_conflicts.first() {
            self.status_message = self.l10n.t_args("status-disk-conflict", &[("path", first)]);
        }
    }

    /// Ultra-lightweight `stat()`-only check of open editor tabs and `.git/*` metadata (zero directory walks).
    /// Used on the UI thread when a dedicated background watcher thread handles workspace tree scanning.
    pub fn sync_open_tabs_and_git_meta(&mut self) -> DiskSyncReport {
        let mut report = DiskSyncReport::default();
        self.sync_open_tabs(&mut report);

        let git_toggled = self.ensure_git_repo_fresh();
        let new_git_stamp = compute_git_state_stamp(self.git_repo.as_ref());
        if git_toggled || new_git_stamp != self.git_state_stamp {
            report.git_changed = true;
        }

        if report.git_changed {
            let cfg = self.scan_config();
            let delta = self.fs_watcher.poll_now(&cfg);
            if !delta.is_empty() {
                self.notify_lsp_watched_files(&delta);
                if let Ok(rep) = self.index.apply_delta(&delta, &cfg) {
                    if rep.indexed_files > 0 || rep.removed_files > 0 || delta.dirs_changed() {
                        report.fs_changed = true;
                        self.todos = self.index.todos();
                        let root = self.workspace_root.clone();
                        self.extra_dirs.retain(|d| root.join(d).is_dir());
                    }
                }
            }
            self.refresh_git();
        } else if !report.reloaded_tabs.is_empty() || !report.closed_tabs.is_empty() {
            let cfg = self.scan_config();
            let delta = WatchDelta {
                modified: report.reloaded_tabs.clone(),
                deleted: report.closed_tabs.clone(),
                ..Default::default()
            };
            // The watcher is advanced past these files below, so it will not report them.
            self.notify_lsp_watched_files(&delta);
            if let Ok(rep) = self.index.apply_delta(&delta, &cfg) {
                if rep.indexed_files > 0 || rep.removed_files > 0 {
                    report.fs_changed = true;
                    self.todos = self.index.todos();
                }
            }
            for rel in report.reloaded_tabs.iter().chain(report.closed_tabs.iter()) {
                self.fs_watcher.record_file(rel);
            }
            let touched: Vec<String> = report
                .reloaded_tabs
                .iter()
                .chain(report.closed_tabs.iter())
                .cloned()
                .collect();
            if self.refresh_git_working_tree(Some(&touched)) {
                report.git_changed = true;
            }
        }

        self.finalize_sync_report(&report);
        report
    }

    /// Tells the language servers about files changed on disk without going through the editor.
    /// Servers see only open documents through the editor and keep stale contents of all other
    /// files otherwise (Problems kept errors an agent or `git pull` had fixed).
    fn notify_lsp_watched_files(&self, delta: &WatchDelta) {
        let changes = [
            (&delta.created, FileChangeKind::Created),
            (&delta.modified, FileChangeKind::Changed),
            (&delta.deleted, FileChangeKind::Deleted),
        ]
        .into_iter()
        .flat_map(|(rels, kind)| rels.iter().map(move |rel| (rel, kind)))
        .map(|(rel, kind)| {
            let path = self.workspace_root.join(rel);
            let language_id = editor_lang_to_lsp_id(EditorLanguage::from_path(&path)).to_string();
            WatchedFileChange {
                path,
                kind,
                language_id,
            }
        })
        .collect();
        self.lsp.notify_watched_files(changes);
    }

    /// Re-captures the watcher baseline after a full rescan. The changes the watcher has not
    /// reported yet still go to the language servers, which a rescan of the index does not inform.
    fn rebaseline_fs_watcher(&mut self, cfg: &ScanConfig) {
        if self.fs_watcher.is_seeded() {
            let delta = self.fs_watcher.poll_now(cfg);
            self.notify_lsp_watched_files(&delta);
        } else {
            self.fs_watcher.resync(cfg);
        }
    }

    /// Applies a `WatchDelta` produced by the workspace filesystem watcher, incrementally updating
    /// the index, open tabs, language servers, and Git status (including untracked/modified/deleted
    /// working-tree files).
    pub fn apply_external_fs_delta(&mut self, delta: WatchDelta) -> DiskSyncReport {
        let mut report = DiskSyncReport::default();
        self.sync_open_tabs(&mut report);

        let cfg = self.scan_config();
        let has_fs_events = !delta.is_empty();
        if has_fs_events {
            self.notify_lsp_watched_files(&delta);
            // The delta may come from the GUI's background watcher: advance this one too, or
            // its next poll (after a Git operation, a reload) reports these files again.
            for rel in delta
                .created
                .iter()
                .chain(&delta.modified)
                .chain(&delta.deleted)
            {
                self.fs_watcher.record_file(rel);
            }
            if let Ok(rep) = self.index.apply_delta(&delta, &cfg) {
                if rep.indexed_files > 0 || rep.removed_files > 0 || delta.dirs_changed() {
                    report.fs_changed = true;
                    self.todos = self.index.todos();
                    let root = self.workspace_root.clone();
                    self.extra_dirs.retain(|d| root.join(d).is_dir());
                }
            }
        }

        let git_toggled = self.ensure_git_repo_fresh();
        let new_git_stamp = compute_git_state_stamp(self.git_repo.as_ref());
        if git_toggled || new_git_stamp != self.git_state_stamp {
            report.git_changed = true;
            self.refresh_git();
        } else if has_fs_events
            || !report.reloaded_tabs.is_empty()
            || !report.closed_tabs.is_empty()
        {
            let mut touched: Vec<String> = Vec::new();
            touched.extend(delta.created.iter().cloned());
            touched.extend(delta.modified.iter().cloned());
            touched.extend(delta.deleted.iter().cloned());
            touched.extend(report.reloaded_tabs.iter().cloned());
            touched.extend(report.closed_tabs.iter().cloned());
            if self.refresh_git_working_tree(Some(&touched)) {
                report.git_changed = true;
            }
        }

        self.finalize_sync_report(&report);
        report
    }

    /// Synchronizes against external on-disk workspace, open-tab, and Git changes
    /// (catches new/deleted/modified files anywhere in the project, `git stash`, `git checkout`,
    /// `git pull`, external editors, AI CLI agents, and terminal commands).
    pub fn sync_external_changes(&mut self) -> DiskSyncReport {
        let cfg = self.scan_config();
        let delta = self.fs_watcher.poll_now(&cfg);
        if !delta.is_empty() {
            self.apply_external_fs_delta(delta)
        } else {
            self.sync_open_tabs_and_git_meta()
        }
    }

    /// Synchronizes against external on-disk workspace, open-tab, and Git changes, additionally
    /// verifying `git status` even if no tracked non-ignored FS delta was observed (catches
    /// force-tracked `.gitignore`d files or symlinks when opening Git / Changed Files views).
    pub fn sync_external_changes_and_git_status(&mut self) -> DiskSyncReport {
        let mut report = self.sync_external_changes();
        if !report.git_changed && self.refresh_git_working_tree(None) {
            report.git_changed = true;
        }
        report
    }

    /// Unconditional full synchronization from disk ("Reload All from Disk" / `Ctrl+Alt+Y`):
    /// reloads changed clean open tabs, closes vanished clean tabs, performs a full workspace index
    /// re-scan, refreshes Git repository/status/graph, run configs, Docker Compose, and K8s state.
    pub fn reload_from_disk(&mut self) -> DiskSyncReport {
        let mut report = DiskSyncReport::default();
        self.ensure_git_repo_fresh();
        self.sync_open_tabs(&mut report);

        let cfg = self.scan_config();
        let _ = self.index.refresh(&cfg);
        self.todos = self.index.todos();
        let root = self.workspace_root.clone();
        self.extra_dirs.retain(|d| root.join(d).is_dir());
        self.run_configs = load_run_configs(&root);
        self.auto_run_configs = auto_discover_run_configs(&root, &self.detection);
        self.docker_compose = discover_compose_files(&root)
            .into_iter()
            .next()
            .and_then(|p| parse_compose_file(&p).ok());
        self.k8s_config = KubeConfig::discover_default().ok();

        self.refresh_git();
        self.rebaseline_fs_watcher(&cfg);

        report.fs_changed = true;
        report.git_changed = true;
        self.finalize_sync_report(&report);
        if report.reloaded_tabs.is_empty() && report.dirty_conflicts.is_empty() {
            self.status_message = self.l10n.t("status-reloaded");
        }
        report
    }

    /// Dispatches a keyboard shortcut through the active `Keymap` preset.
    pub fn handle_shortcut(&mut self, shortcut: &str) -> Option<String> {
        let action = self.keymap.resolve(shortcut)?.to_string();
        self.dispatch_action(&action)
    }

    /// Executes an IDE action ID (used by Keymap, Action Palette, MCP, and headless tests).
    pub fn dispatch_action(&mut self, action_id: &str) -> Option<String> {
        match action_id {
            "glcode.searchEverywhere" => {
                self.query_search_everywhere("", SearchScope::All);
                Some("Opened Search Everywhere".into())
            }
            "glcode.actionPalette" => {
                self.query_search_everywhere("", SearchScope::Actions);
                Some("Opened Action Palette".into())
            }
            "glcode.gotoFile" => {
                self.query_search_everywhere("", SearchScope::Files);
                Some("Opened Go to File".into())
            }
            "glcode.gotoType" => {
                self.query_search_everywhere("", SearchScope::Types);
                Some("Opened Go to Type".into())
            }
            "glcode.gotoSymbol" => {
                self.query_search_everywhere("", SearchScope::Symbols);
                Some("Opened Go to Symbol".into())
            }
            "glcode.findInFiles" => {
                self.find_modal.open = true;
                Some("Opened Find in Files".into())
            }
            "glcode.toggleTerminal" => {
                self.layout.toggle_tool(ToolWindowId::Terminal);
                Some("Toggled Terminal".into())
            }
            "glcode.toggleProjectTree" => {
                self.layout.toggle_tool(ToolWindowId::Project);
                Some("Toggled Project Tree".into())
            }
            "glcode.toggleStructure" => {
                self.layout.toggle_tool(ToolWindowId::Structure);
                Some("Toggled Structure".into())
            }
            "glcode.toggleBookmarksWindow" => {
                self.layout.toggle_tool(ToolWindowId::Bookmarks);
                Some("Toggled Bookmarks".into())
            }
            "glcode.toggleEndpoints" => {
                self.layout.toggle_tool(ToolWindowId::Endpoints);
                Some("Toggled Endpoints".into())
            }
            "glcode.toggleProblems" => {
                self.layout.toggle_tool(ToolWindowId::Problems);
                Some("Toggled Problems".into())
            }
            "glcode.toggleRun" => {
                self.layout.toggle_tool(ToolWindowId::RunTests);
                Some("Toggled Run/Tests".into())
            }
            "glcode.toggleDebug" => {
                self.layout.toggle_tool(ToolWindowId::Debug);
                Some("Toggled Debug".into())
            }
            "glcode.toggleDatabase" => {
                self.layout.toggle_tool(ToolWindowId::Database);
                Some("Toggled Database".into())
            }
            "glcode.toggleServices" => {
                self.layout.toggle_tool(ToolWindowId::DockerK8s);
                Some("Toggled Services".into())
            }
            "glcode.toggleAi" => {
                self.layout.toggle_tool(ToolWindowId::AiAgents);
                Some("Toggled AI Agents".into())
            }
            "glcode.gitCommit" => {
                self.layout.bottom_active = Some(ToolWindowId::Git);
                Some("Opened Git Tool Window".into())
            }
            "glcode.saveFile" => {
                let _ = self.save_active_file();
                Some(self.status_message.clone())
            }
            "glcode.saveAll" => {
                let report = self.save_all_files();
                if let Some(msg) = report.not_reformatted {
                    Some(msg)
                } else if report.failed.is_empty() {
                    Some(format!("Saved {} file(s)", report.saved.len()))
                } else {
                    Some(self.status_message.clone())
                }
            }
            "glcode.reloadFromDisk" | "glcode.synchronize" => {
                self.reload_from_disk();
                Some(self.status_message.clone())
            }
            "glcode.closeTab" => {
                let idx = self.active_tab;
                self.close_tab(idx);
                Some("Closed tab".into())
            }
            "glcode.togglePinTab" => {
                let idx = self.active_tab;
                match self.toggle_pin_tab(idx) {
                    Some(true) => Some("Pinned tab".into()),
                    Some(false) => Some("Unpinned tab".into()),
                    None => None,
                }
            }
            "glcode.splitVertical" => {
                self.layout.editor_split = SplitOrientation::Vertical;
                if self.secondary_tab.is_none() && !self.open_tabs.is_empty() {
                    self.secondary_tab = Some(self.active_tab);
                }
                Some("Split editor vertically".into())
            }
            "glcode.splitHorizontal" => {
                self.layout.editor_split = SplitOrientation::Horizontal;
                if self.secondary_tab.is_none() && !self.open_tabs.is_empty() {
                    self.secondary_tab = Some(self.active_tab);
                }
                Some("Split editor horizontally".into())
            }
            "glcode.unsplit" => {
                self.layout.editor_split = SplitOrientation::Single;
                self.secondary_tab = None;
                Some("Unsplit editor".into())
            }
            "glcode.toggleMinimap" => {
                let on = self.toggle_minimap();
                Some(if on {
                    "Minimap shown".into()
                } else {
                    "Minimap hidden".into()
                })
            }
            "glcode.navigateBack" => {
                self.navigate_back();
                Some("Navigated back".into())
            }
            "glcode.navigateForward" => {
                self.navigate_forward();
                Some("Navigated forward".into())
            }
            "glcode.lastEditLocation" => {
                self.goto_last_edit_location();
                Some("Navigated to last edit location".into())
            }
            "glcode.toggleBookmark" => match self.toggle_bookmark_at_caret() {
                Ok(_) => Some(self.status_message.clone()),
                Err(e) => Some(e),
            },
            "glcode.reformatCode" | "glcode.formatDocument" => match self.format_active_file() {
                Ok(_) => Some(self.status_message.clone()),
                Err(e) => Some(e),
            },
            "glcode.optimizeImports" => match self.optimize_imports_active() {
                Ok(_) => Some(self.status_message.clone()),
                Err(e) => Some(e),
            },
            "glcode.duplicateLine" => {
                let _ = self.duplicate_line();
                Some("Duplicated line".into())
            }
            "glcode.deleteLine" => {
                let _ = self.delete_line();
                Some("Deleted line".into())
            }
            "glcode.commentLine" | "glcode.toggleLineComment" => {
                let _ = self.toggle_line_comment();
                Some("Toggled line comment".into())
            }
            "glcode.commentBlock" | "glcode.toggleBlockComment" => {
                let _ = self.toggle_block_comment();
                Some("Toggled block comment".into())
            }
            "glcode.extendSelection" => {
                self.extend_selection();
                Some("Extended selection".into())
            }
            "glcode.shrinkSelection" => {
                self.shrink_selection();
                Some("Shrunk selection".into())
            }
            "glcode.moveLineUp" => {
                let _ = self.move_lines(true);
                Some("Moved line up".into())
            }
            "glcode.moveLineDown" => {
                let _ = self.move_lines(false);
                Some("Moved line down".into())
            }
            "glcode.joinLines" => {
                let _ = self.join_lines();
                Some("Joined lines".into())
            }
            "glcode.toggleCase" => {
                let _ = self.toggle_case();
                Some("Toggled case".into())
            }
            "glcode.startNewLine" => {
                let _ = self.start_new_line(false);
                Some("Started new line".into())
            }
            "glcode.startNewLineBefore" => {
                let _ = self.start_new_line(true);
                Some("Started new line before".into())
            }
            "glcode.completeStatement" => {
                let _ = self.complete_statement();
                Some("Completed statement".into())
            }
            "glcode.nextError" => {
                self.goto_next_error();
                Some(self.status_message.clone())
            }
            "glcode.prevError" => {
                self.goto_prev_error();
                Some(self.status_message.clone())
            }
            "glcode.nextMethod" => {
                self.goto_adjacent_method(true);
                Some("Next method".into())
            }
            "glcode.prevMethod" => {
                self.goto_adjacent_method(false);
                Some("Previous method".into())
            }
            "glcode.foldCollapse" => {
                self.fold_at_caret();
                Some("Folded block".into())
            }
            "glcode.foldExpand" => {
                self.unfold_at_caret();
                Some("Unfolded block".into())
            }
            "glcode.foldCollapseAll" => {
                self.fold_all();
                Some("Folded all".into())
            }
            "glcode.foldExpandAll" => {
                self.unfold_all();
                Some("Expanded all".into())
            }
            "glcode.undo" => {
                let _ = self.undo();
                Some("Undo".into())
            }
            "glcode.redo" => {
                let _ = self.redo();
                Some("Redo".into())
            }
            "glcode.cycleTheme" => {
                self.cycle_theme();
                Some(self.status_message.clone())
            }
            "glcode.toggleLocale" => {
                self.toggle_locale();
                Some(self.status_message.clone())
            }
            _ => None,
        }
    }

    pub fn save_workspace_layout(&self) {
        let saved = SavedWorkspaceLayout {
            open_tabs: self.open_tabs.iter().map(|t| t.rel_path.clone()).collect(),
            active_tab: self.active_tab().map(|t| t.rel_path.clone()),
            left_panel: self.layout.left_active.map(|t| t.key().to_string()),
            bottom_panel: self.layout.bottom_active.map(|t| t.key().to_string()),
            right_panel: self.layout.right_active.map(|t| t.key().to_string()),
            pinned_tabs: self
                .open_tabs
                .iter()
                .filter(|t| t.pinned)
                .map(|t| t.rel_path.clone())
                .collect(),
            tab_groups: self
                .tab_groups
                .iter()
                .map(|g| SavedTabGroup {
                    id: g.id.clone(),
                    name: g.name.clone(),
                    color: g.color.clone(),
                    collapsed: g.collapsed,
                })
                .collect(),
            tab_group_assignments: self
                .open_tabs
                .iter()
                .filter_map(|t| {
                    t.group_id
                        .as_ref()
                        .map(|gid| (t.rel_path.clone(), gid.clone()))
                })
                .collect(),
        };
        let _ = self.state_db.save_layout(&self.workspace_root, &saved);
    }

    /// Lists project files filtered by the current `ProjectTreeMode`.
    pub fn visible_tree_files(&self) -> Vec<String> {
        match self.project_tree_mode {
            ProjectTreeMode::Files => self
                .index
                .files()
                .iter()
                .map(|f| f.rel_path.clone())
                .collect(),
            ProjectTreeMode::Changed => self
                .git_status
                .iter()
                .filter_map(|s| self.workspace_rel_from_git_path(&s.path))
                .collect(),
            ProjectTreeMode::OpenOnly => {
                self.open_tabs.iter().map(|t| t.rel_path.clone()).collect()
            }
        }
    }

    pub fn active_language_label(&self) -> &'static str {
        match self.active_tab().map(|t| t.doc.language) {
            Some(EditorLanguage::Go) => "Go",
            Some(EditorLanguage::Rust) => "Rust",
            Some(EditorLanguage::TypeScript) => "TypeScript",
            Some(EditorLanguage::JavaScript) => "JavaScript",
            Some(EditorLanguage::Python) => "Python",
            Some(EditorLanguage::Php) => "PHP",
            Some(EditorLanguage::Java) => "Java",
            Some(EditorLanguage::Html) => "HTML",
            Some(EditorLanguage::Css) => "CSS",
            Some(EditorLanguage::Json) => "JSON",
            Some(EditorLanguage::Yaml) => "YAML",
            Some(EditorLanguage::Toml) => "TOML",
            Some(EditorLanguage::Sql) => "SQL",
            Some(EditorLanguage::Markdown) => "Markdown",
            _ => "Plain Text",
        }
    }
}

/// Result of resolving the Git changes that "Rollback" would discard.
#[derive(Debug, Clone, Default)]
pub struct RollbackPlan {
    /// Repository-relative paths of tracked files with local modifications.
    pub repo_paths: Vec<String>,
}

// ----------------------------------------------------------------------------------------
// Project view file operations (context menu): create, rename, copy/move, delete, reload, Git.
// ----------------------------------------------------------------------------------------

impl WorkbenchState {
    /// A copy of the watcher seeded while the workspace loaded, so a background watcher can
    /// start without walking the whole tree a second time.
    pub fn seeded_watcher(&self) -> WorkspaceWatcher {
        self.fs_watcher.clone()
    }

    pub fn scan_config(&self) -> ScanConfig {
        ScanConfig {
            max_file_bytes: self.settings.indexer.max_file_size_mb * 1024 * 1024,
            excluded_dirs: self.settings.indexer.excluded_dirs.clone(),
            respect_gitignore: self.settings.indexer.respect_gitignore,
        }
    }

    /// Absolute path of a workspace-relative entry (`""` is the workspace root).
    pub fn abs_path(&self, rel: &str) -> PathBuf {
        fileops::join_rel(&self.workspace_root, rel)
    }

    /// Workspace-relative path of `abs`, if it lives inside the workspace.
    pub fn rel_path_of(&self, abs: &Path) -> Option<String> {
        // On Windows the canonical root is a verbatim path (`\\?\C:\...`), while language servers
        // and file managers give plain ones.
        let plain_root = self.workspace_root.to_str().and_then(verbatim_to_plain);
        let below_root = abs
            .strip_prefix(&self.workspace_root)
            .ok()
            .or_else(|| abs.strip_prefix(plain_root?).ok());
        let rel = match below_root {
            Some(rel) => rel.to_path_buf(),
            // The root is canonical; `abs` may be spelled through a symlink (macOS `/var` ->
            // `/private/var`, a symlinked home or project directory, paths pasted from a file
            // manager). Compare canonical forms; a path that no longer exists (the source of a
            // finished move) is resolved through its parent directory.
            None => {
                let canonical = fs::canonicalize(abs).ok().or_else(|| {
                    let name = abs.file_name()?;
                    Some(fs::canonicalize(abs.parent()?).ok()?.join(name))
                })?;
                canonical
                    .strip_prefix(&self.workspace_root)
                    .ok()?
                    .to_path_buf()
            }
        };
        Some(rel.to_string_lossy().replace('\\', "/"))
    }

    fn name_error_message(&self, err: NameError) -> String {
        match err {
            NameError::Empty => self.l10n.t("fs-err-empty"),
            NameError::Invalid => self.l10n.t("fs-err-invalid"),
            NameError::Slash => self.l10n.t("fs-err-slash"),
        }
    }

    fn exists_message(&self, name: &str) -> String {
        self.l10n.t_args("fs-err-exists", &[("name", name)])
    }

    /// Re-scans the index (incremental), TODOs and Git status after files changed on disk.
    pub fn refresh_after_fs_change(&mut self) {
        let cfg = self.scan_config();
        let _ = self.index.refresh(&cfg);
        self.todos = self.index.todos();
        let root = self.workspace_root.clone();
        self.extra_dirs.retain(|d| root.join(d).is_dir());
        self.refresh_git();
        self.rebaseline_fs_watcher(&cfg);
    }

    /// Creates a file (`is_dir == false`) or directory under `parent_rel`. `name` may contain
    /// `/` to create intermediate directories. Returns the new workspace-relative path.
    pub fn create_entry(
        &mut self,
        parent_rel: &str,
        name: &str,
        is_dir: bool,
    ) -> Result<String, String> {
        let name = validate_entry_name(name, true).map_err(|e| self.name_error_message(e))?;
        let parent = self.abs_path(parent_rel);
        if !parent.is_dir() {
            return Err(self.l10n.t("fs-err-invalid"));
        }
        let target = parent.join(&name);
        if target.exists() {
            return Err(self.exists_message(&name));
        }
        if is_dir {
            fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        } else {
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| e.to_string())?;
        }
        let rel = self.rel_path_of(&target).unwrap_or(name);
        if is_dir {
            self.extra_dirs.insert(rel.clone());
        }
        self.refresh_after_fs_change();
        self.status_message = self.l10n.t_args("status-created", &[("path", &rel)]);
        Ok(rel)
    }

    /// Points open tabs (and remembered empty dirs) at `new` after `old` was renamed/moved.
    fn remap_open_paths(&mut self, old: &str, new: &str) {
        let root = self.workspace_root.clone();
        for idx in 0..self.open_tabs.len() {
            let tab = &mut self.open_tabs[idx];
            let Some(mapped) = remap_rel_path(&tab.rel_path, old, new) else {
                continue;
            };
            let old_rel = std::mem::replace(&mut tab.rel_path, mapped);
            let old_lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
            let abs = root.join(&tab.rel_path);
            tab.doc.path = Some(abs.clone());
            let lang = EditorLanguage::from_path(&abs);
            if lang != tab.doc.language {
                if tab.doc.dirty {
                    tab.doc.language = lang;
                    tab.doc.highlighter.set_language(lang);
                } else {
                    let _ = tab.doc.reload_from_disk();
                }
            }
            // What the servers reported belongs to the old document; they report again for
            // the new one.
            tab.doc.diagnostics.clear();
            tab.doc.inlay_hints.clear();
            // The language servers have the document open under its old path: close it there
            // and open it under the new one (with its language, which may have changed), or
            // they keep compiling the old file and ignore edits made under the new path.
            if !old_lsp_lang.is_empty() {
                self.lsp.notify_close(&root.join(&old_rel), old_lsp_lang);
            }
            self.lsp_synced_versions.remove(&old_rel);
            let tab = &self.open_tabs[idx];
            let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
            if !lsp_lang.is_empty() && !tab.doc.is_large_file() {
                self.lsp
                    .notify_open(&abs, lsp_lang, &tab.doc.buffer.to_string());
                self.lsp_synced_versions
                    .insert(tab.rel_path.clone(), tab.doc.content_version());
                if self.settings.editor.inlay_hints {
                    let end_ln = tab.doc.buffer.line_count().min(400) as u32;
                    self.lsp.request_inlay_hints_async(
                        &tab.rel_path,
                        &abs,
                        lsp_lang,
                        1,
                        end_ln.max(1),
                    );
                }
            }
        }
        // Problems of files that no longer exist under these paths.
        self.diagnostics
            .retain(|d| !fileops::rel_is_same_or_inside(&d.rel_path, old));
        let dirs: Vec<String> = self.extra_dirs.iter().cloned().collect();
        self.extra_dirs = dirs
            .into_iter()
            .map(|d| remap_rel_path(&d, old, new).unwrap_or(d))
            .collect();
        let _ = self.state_db.remap_bookmarks_path(&root, old, new);
        self.refresh_bookmarks();
    }

    /// Renames the entry at `rel` (file or directory) to `new_name` inside the same parent.
    /// Validates renaming `rel` to `new_name` without touching the disk; returns the new
    /// workspace-relative path (equal to `rel` when nothing changes).
    pub fn check_rename(&self, rel: &str, new_name: &str) -> Result<String, String> {
        if rel.is_empty() {
            return Err(self.l10n.t("fs-err-invalid"));
        }
        let new_name =
            validate_entry_name(new_name, false).map_err(|e| self.name_error_message(e))?;
        let src = self.abs_path(rel);
        let Some(parent) = src.parent() else {
            return Err(self.l10n.t("fs-err-invalid"));
        };
        let dst = parent.join(&new_name);
        if dst == src {
            return Ok(rel.to_string());
        }
        // A case-only rename (`foo.rs` -> `Foo.rs`) is fine when `dst` resolves to the very same
        // file (case-insensitive filesystem). On a case-sensitive filesystem `Foo.rs` may be a
        // different file, and renaming over it would silently destroy it.
        let same_file = fileops::is_same_file(&src, &dst);
        if dst.exists() && !same_file {
            return Err(self.exists_message(&new_name));
        }
        Ok(self.rel_path_of(&dst).unwrap_or(new_name))
    }

    pub fn rename_entry(&mut self, rel: &str, new_name: &str) -> Result<String, String> {
        let new_rel = self.check_rename(rel, new_name)?;
        if new_rel == rel {
            return Ok(new_rel);
        }
        let src = self.abs_path(rel);
        let dst = self.abs_path(&new_rel);
        fs::rename(&src, &dst).map_err(|e| e.to_string())?;
        self.remap_open_paths(rel, &new_rel);
        self.refresh_after_fs_change();
        self.status_message = self.l10n.t_args("status-renamed", &[("path", &new_rel)]);
        Ok(new_rel)
    }

    /// Copies or moves absolute `sources` into the workspace directory `target_rel`.
    /// Copies into the same directory get a `_copy` suffix. Returns the new relative paths.
    /// The GUI runs [`TransferJob::run`] on a worker thread instead (see [`Self::plan_transfer`]).
    pub fn transfer_entries(
        &mut self,
        sources: &[PathBuf],
        target_rel: &str,
        mode: TransferMode,
    ) -> Result<Vec<String>, String> {
        let job = self.plan_transfer(sources, target_rel, mode)?;
        self.finish_transfer(job.run())
    }

    /// Validates a copy/move on the UI thread. The returned job touches only the disk, so it
    /// can run on any thread: pasting a large tree (or moving it across filesystems) used to
    /// freeze the IDE. Hand its outcome to [`Self::finish_transfer`].
    pub fn plan_transfer(
        &self,
        sources: &[PathBuf],
        target_rel: &str,
        mode: TransferMode,
    ) -> Result<TransferJob, String> {
        let target_dir = self.abs_path(target_rel);
        if !target_dir.is_dir() {
            return Err(self.l10n.t("fs-err-invalid"));
        }
        let mut job = TransferJob {
            mode,
            target_dir,
            items: Vec::new(),
            first_error: None,
        };
        for src in sources {
            let Some(name) = src.file_name().map(|n| n.to_string_lossy().to_string()) else {
                continue;
            };
            if !src.exists() && fs::symlink_metadata(src).is_err() {
                continue;
            }
            let dst = job.target_dir.join(&name);
            let problem = match mode {
                TransferMode::Copy if is_same_or_inside(&job.target_dir, src) && src.is_dir() => {
                    Some(self.l10n.t("fs-err-into-self"))
                }
                TransferMode::Move if dst == *src => None,
                TransferMode::Move if is_same_or_inside(&job.target_dir, src) => {
                    Some(self.l10n.t("fs-err-into-self"))
                }
                TransferMode::Move if dst.exists() => Some(self.exists_message(&name)),
                _ => None,
            };
            match problem {
                Some(err) => {
                    job.first_error.get_or_insert(err);
                }
                None => job.items.push((src.clone(), name)),
            }
        }
        Ok(job)
    }

    /// Applies a finished [`TransferJob`]: remaps open tabs of moved files, refreshes the tree
    /// and index, and sets the status line. Returns the new relative paths.
    pub fn finish_transfer(&mut self, outcome: TransferOutcome) -> Result<Vec<String>, String> {
        let mut created = Vec::new();
        for (src, dst) in &outcome.done {
            if outcome.mode == TransferMode::Move && src != dst {
                if let (Some(old), Some(new)) = (self.rel_path_of(src), self.rel_path_of(dst)) {
                    self.remap_open_paths(&old, &new);
                }
            }
            if let Some(rel) = self.rel_path_of(dst) {
                if dst.is_dir() {
                    self.extra_dirs.insert(rel.clone());
                }
                created.push(rel);
            }
        }
        self.refresh_after_fs_change();
        let first_error = outcome.first_error;
        if created.is_empty() {
            if let Some(err) = first_error {
                return Err(err);
            }
        }
        let count = created.len().to_string();
        self.status_message = match first_error {
            Some(err) => err,
            None => self.l10n.t_args("status-pasted", &[("count", &count)]),
        };
        Ok(created)
    }

    /// Closes tabs of entries that no longer exist (after a delete) and refreshes the index.
    pub fn forget_removed_entries(&mut self, rels: &[String]) {
        let mut idx = 0;
        while idx < self.open_tabs.len() {
            let gone = rels
                .iter()
                .any(|r| fileops::rel_is_same_or_inside(&self.open_tabs[idx].rel_path, r));
            if gone {
                let removed = self.open_tabs.remove(idx);
                self.notify_lsp_tab_closed(&removed);
                if self.active_tab > idx || self.active_tab >= self.open_tabs.len() {
                    self.active_tab = self.active_tab.saturating_sub(1);
                }
            } else {
                idx += 1;
            }
        }
        self.normalize_editor_tabs();
        self.extra_dirs
            .retain(|d| !rels.iter().any(|r| fileops::rel_is_same_or_inside(d, r)));
        self.refresh_after_fs_change();
        let count = rels.len().to_string();
        self.status_message = self.l10n.t_args("status-deleted", &[("count", &count)]);
    }

    /// Permanently deletes entries (fallback when the desktop Trash is unavailable).
    pub fn delete_entries_permanently(&mut self, rels: &[String]) -> Result<(), String> {
        for rel in rels {
            if rel.is_empty() {
                return Err(self.l10n.t("fs-err-invalid"));
            }
            remove_recursive(&self.abs_path(rel)).map_err(|e| format!("{rel}: {e}"))?;
        }
        self.forget_removed_entries(rels);
        Ok(())
    }

    /// Indices of open tabs whose files are `rels` or live under them.
    pub fn tabs_under(&self, rels: &[String]) -> Vec<usize> {
        self.open_tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                rels.iter()
                    .any(|r| fileops::rel_is_same_or_inside(&t.rel_path, r))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Replaces the whole text of tab `idx` as one undoable edit (used by Replace in Files for
    /// files that are open, so unsaved edits are kept and the change can be undone).
    /// Returns `false` for read-only tabs or when nothing changed.
    pub fn replace_tab_text(&mut self, idx: usize, label: &str, new_text: &str) -> bool {
        let Some(tab) = self.open_tabs.get_mut(idx) else {
            return false;
        };
        if tab.doc.read_only || tab.doc.is_large_file() {
            return false;
        }
        let len = tab.doc.buffer.len_bytes();
        if tab.doc.buffer.to_string() == new_text {
            return false;
        }
        let caret = tab.doc.cursors.primary().head.min(new_text.len());
        if tab
            .doc
            .apply_edits(label, vec![TextEdit::new(0, len, new_text)], now_ms())
            .is_err()
        {
            return false;
        }
        let mut caret = caret;
        while caret > 0 && !new_text.is_char_boundary(caret) {
            caret -= 1;
        }
        tab.doc.cursors = CursorSet::new(caret);
        let rel = tab.rel_path.clone();
        let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
        if !lsp_lang.is_empty() {
            let abs = self.workspace_root.join(&rel);
            self.lsp.notify_change(&abs, lsp_lang, new_text);
        }
        true
    }

    /// Reloads the given open tabs from disk (discarding unsaved edits) and refreshes gutters.
    pub fn reload_tabs(&mut self, indices: &[usize]) -> usize {
        let mut reloaded = 0;
        for &idx in indices {
            let Some(tab) = self.open_tabs.get_mut(idx) else {
                continue;
            };
            if tab.doc.reload_from_disk().is_ok() {
                reloaded += 1;
            }
            let rel = tab.rel_path.clone();
            let (base, diff, blame) = {
                let tab = &self.open_tabs[idx];
                self.vcs_annotations(&rel, &tab.doc)
            };
            let tab = &mut self.open_tabs[idx];
            tab.vcs_base_text = base;
            tab.gutter_diff = diff;
            tab.blame = blame;
        }
        if reloaded > 0 {
            self.status_message = self.l10n.t("status-reloaded");
        }
        reloaded
    }

    /// Stages the given entries (`git add`). Returns an error if the workspace has no repository.
    pub fn git_add_entries(&mut self, rels: &[String]) -> Result<(), String> {
        let Some(repo) = self.git_repo.as_ref() else {
            return Err(self.l10n.t("ui-not-git"));
        };
        let mut args: Vec<String> = vec!["add".into(), "--".into()];
        args.extend(
            rels.iter()
                .map(|r| self.abs_path(r).to_string_lossy().to_string()),
        );
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        repo.run_git(&refs).map_err(|e| e.to_string())?;
        self.refresh_git();
        let count = rels.len().to_string();
        self.status_message = self.l10n.t_args("status-git-added", &[("count", &count)]);
        Ok(())
    }

    /// Tracked files with local modifications (modified / deleted / type-changed) under `rels`.
    pub fn git_rollback_plan(&self, rels: &[String]) -> RollbackPlan {
        let Some(repo) = self.git_repo.as_ref() else {
            return RollbackPlan::default();
        };
        let roots: Vec<PathBuf> = rels.iter().map(|r| self.abs_path(r)).collect();
        let revertible = |k: Option<FileStatusKind>| {
            matches!(
                k,
                Some(
                    FileStatusKind::Modified
                        | FileStatusKind::Deleted
                        | FileStatusKind::TypeChanged
                )
            )
        };
        let repo_paths = self
            .git_status
            .iter()
            .filter(|st| !st.is_untracked && !st.is_conflicted && st.orig_path.is_none())
            .filter(|st| st.index_status != Some(FileStatusKind::Added))
            .filter(|st| revertible(st.worktree_status) || revertible(st.index_status))
            .filter(|st| {
                let abs = repo.root().join(&st.path);
                roots.iter().any(|r| is_same_or_inside(&abs, r))
            })
            .map(|st| st.path.clone())
            .collect();
        RollbackPlan { repo_paths }
    }

    /// Restores files from `HEAD` (index and working tree) and reloads affected tabs.
    pub fn git_rollback(&mut self, plan: &RollbackPlan) -> Result<usize, String> {
        if plan.repo_paths.is_empty() {
            return Ok(0);
        }
        let Some(repo) = self.git_repo.as_ref() else {
            return Err(self.l10n.t("ui-not-git"));
        };
        let mut args: Vec<&str> = vec!["restore", "--source=HEAD", "--staged", "--worktree", "--"];
        args.extend(plan.repo_paths.iter().map(String::as_str));
        if repo.run_git(&args).is_err() {
            // Git < 2.23 has no `restore`.
            let mut legacy: Vec<&str> = vec!["checkout", "HEAD", "--"];
            legacy.extend(plan.repo_paths.iter().map(String::as_str));
            repo.run_git(&legacy).map_err(|e| e.to_string())?;
        }
        let repo_root = repo.root().to_path_buf();
        let rels: Vec<String> = plan
            .repo_paths
            .iter()
            .filter_map(|p| self.rel_path_of(&repo_root.join(p)))
            .collect();
        let tabs = self.tabs_under(&rels);
        self.reload_tabs(&tabs);
        self.refresh_after_fs_change();
        let count = plan.repo_paths.len().to_string();
        self.status_message = self.l10n.t_args("status-rolled-back", &[("count", &count)]);
        Ok(plan.repo_paths.len())
    }

    /// Run gutter markers declared in `rel` (used by the Project view "Run" item).
    pub fn run_markers_for(&self, rel: &str) -> Vec<RunLineMarker> {
        self.index
            .run_markers()
            .iter()
            .filter(|m| m.rel_path == rel)
            .cloned()
            .collect()
    }
}

// ----------------------------------------------------------------------------------------
// Refactoring: keep imports / module paths valid when entries are renamed or moved.
// ----------------------------------------------------------------------------------------

impl WorkbenchState {
    /// Moves that `transfer_entries(sources, target_rel, Move)` would perform inside the
    /// workspace (used to plan reference updates before touching the disk).
    pub fn planned_moves(&self, sources: &[PathBuf], target_rel: &str) -> Vec<PathMove> {
        let target_dir = self.abs_path(target_rel);
        sources
            .iter()
            .filter_map(|src| {
                let old = self.rel_path_of(src).filter(|r| !r.is_empty())?;
                let dst = target_dir.join(src.file_name()?);
                if dst == *src || dst.exists() || is_same_or_inside(&target_dir, src) {
                    return None;
                }
                let new = self.rel_path_of(&dst)?;
                Some(PathMove {
                    old,
                    new,
                    is_dir: src.is_dir(),
                })
            })
            .collect()
    }

    /// Runs `f` with a consistent `ProjectSnapshot` combining open in-memory tabs and closed workspace files.
    pub fn with_project_snapshot<R>(&self, f: impl FnOnce(&ProjectSnapshot<'_>) -> R) -> R {
        let mut files: Vec<String> = self
            .index
            .files()
            .iter()
            .map(|f| f.rel_path.clone())
            .collect();
        for tab in &self.open_tabs {
            if !files.iter().any(|p| p == &tab.rel_path) {
                files.push(tab.rel_path.clone());
            }
        }
        let open: HashMap<&str, String> = self
            .open_tabs
            .iter()
            .filter(|t| !t.doc.is_large_file())
            .map(|t| (t.rel_path.as_str(), t.doc.buffer.to_string()))
            .collect();
        let root = self.workspace_root.clone();
        let limit = self.settings.indexer.max_file_size_mb * 1024 * 1024;
        let read = |rel: &str| -> Option<String> {
            if let Some(text) = open.get(rel) {
                return Some(text.clone());
            }
            let path = root.join(rel);
            let meta = fs::metadata(&path).ok()?;
            if !meta.is_file() || meta.len() > limit {
                return None;
            }
            fs::read_to_string(path).ok()
        };
        let snapshot = ProjectSnapshot {
            files: &files,
            read: &read,
            go_modules: &self.index.metadata().go_modules,
        };
        f(&snapshot)
    }

    /// Text edits that keep imports, module declarations and namespaces valid after `moves`.
    /// Open editor buffers are planned from their in-memory content.
    pub fn plan_entry_moves(&self, moves: &[PathMove]) -> MovePlan {
        self.with_project_snapshot(|snapshot| plan_reference_updates(snapshot, moves))
    }

    /// Applies a plan computed by [`plan_entry_moves`] **after** the entries were moved.
    /// Open tabs are edited through the undo tree (and saved if they had no unsaved changes);
    /// other files are rewritten on disk. Files whose content no longer matches are skipped.
    /// Returns (references updated, files changed).
    pub fn apply_reference_edits(&mut self, plan: &MovePlan) -> (usize, usize) {
        let mut by_file: BTreeMap<String, Vec<&glcode_index::refactor::ReferenceEdit>> =
            BTreeMap::new();
        for e in &plan.edits {
            by_file.entry(e.rel_path.clone()).or_default().push(e);
        }
        let (mut refs, mut files, mut skipped) = (0usize, 0usize, Vec::new());
        let ts = now_ms();
        for (rel, edits) in by_file {
            if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.rel_path == rel) {
                let matches = edits.iter().all(|e| {
                    e.end <= tab.doc.buffer.len_bytes()
                        && tab.doc.buffer.slice(e.start..e.end) == e.old_text
                });
                if !matches {
                    skipped.push(rel);
                    continue;
                }
                let was_dirty = tab.doc.dirty;
                let text_edits: Vec<TextEdit> = edits
                    .iter()
                    .map(|e| TextEdit::new(e.start, e.end, e.new_text.clone()))
                    .collect();
                if tab
                    .doc
                    .apply_edits("Update references", text_edits, ts)
                    .is_err()
                {
                    skipped.push(rel);
                    continue;
                }
                if !was_dirty {
                    let _ = tab.doc.save();
                }
            } else {
                let path = self.abs_path(&rel);
                let Ok(mut text) = fs::read_to_string(&path) else {
                    skipped.push(rel);
                    continue;
                };
                let mut sorted = edits.clone();
                sorted.sort_by_key(|e| std::cmp::Reverse(e.start));
                if !sorted
                    .iter()
                    .all(|e| text.get(e.start..e.end) == Some(e.old_text.as_str()))
                {
                    skipped.push(rel);
                    continue;
                }
                for e in &sorted {
                    text.replace_range(e.start..e.end, &e.new_text);
                }
                if fs::write(&path, text).is_err() {
                    skipped.push(rel);
                    continue;
                }
            }
            refs += edits.len();
            files += 1;
        }
        // Gutter diffs of open tabs changed along with their files.
        let open: Vec<usize> = (0..self.open_tabs.len()).collect();
        for idx in open {
            let rel = self.open_tabs[idx].rel_path.clone();
            let (base, diff, blame) = self.vcs_annotations(&rel, &self.open_tabs[idx].doc);
            self.open_tabs[idx].vcs_base_text = base;
            self.open_tabs[idx].gutter_diff = diff;
            self.open_tabs[idx].blame = blame;
        }
        self.refresh_after_fs_change();
        let mut msg = self.l10n.t_args(
            "ref-status",
            &[("refs", &refs.to_string()), ("files", &files.to_string())],
        );
        if let Some(first) = skipped.first() {
            msg.push_str(" · ");
            msg.push_str(&self.l10n.t_args("ref-stale", &[("file", first)]));
        }
        self.status_message = msg;
        (refs, files)
    }

    /// Plans a JetBrains Rename (`Shift+F6`) at the active caret: live LSP first, polyglot fallback.
    pub fn plan_rename_at_caret(&self, new_name: &str) -> Result<RefactorPlan, String> {
        let Some(tab) = self.active_tab() else {
            return Err("No active editor".into());
        };
        let head = tab.doc.cursors.primary().head;
        let (line0, col0) = tab.doc.buffer.byte_to_line_col(head);
        let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
        if !lsp_lang.is_empty() {
            let abs = self.workspace_root.join(&tab.rel_path);
            if let Some(ws_edit) = self.lsp.rename_sync(
                &abs,
                lsp_lang,
                line0 as u32 + 1,
                col0 as u32 + 1,
                new_name,
                std::time::Duration::from_millis(600),
            ) {
                let plan = lsp_workspace_edit_to_refactor_plan(
                    self,
                    &format!("Rename to `{new_name}`"),
                    &ws_edit,
                );
                if !plan.edits.is_empty() {
                    return Ok(plan);
                }
            }
        }
        self.with_project_snapshot(|snap| plan_rename_symbol(snap, &tab.rel_path, head, new_name))
    }

    /// Applies any `RefactorPlan` (edits across open & closed files, created files, deleted files)
    /// while preserving full `UndoTree` support on open tabs and syncing LSP + index + Git.
    pub fn apply_refactor_plan(&mut self, plan: &RefactorPlan) -> (usize, usize) {
        let mut by_file: BTreeMap<String, Vec<&glcode_index::refactor::ReferenceEdit>> =
            BTreeMap::new();
        for e in &plan.edits {
            by_file.entry(e.rel_path.clone()).or_default().push(e);
        }

        let multi_file = by_file.len() > 1;
        let (mut edit_count, mut file_count) = (0usize, 0usize);
        let ts = now_ms();

        for (rel, edits) in by_file {
            if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.rel_path == rel) {
                let valid = edits.iter().all(|e| {
                    e.start <= e.end
                        && e.end <= tab.doc.buffer.len_bytes()
                        && (e.old_text.is_empty()
                            || tab.doc.buffer.slice(e.start..e.end) == e.old_text)
                });
                if !valid {
                    continue;
                }
                let was_dirty = tab.doc.dirty;
                let text_edits: Vec<TextEdit> = edits
                    .iter()
                    .map(|e| TextEdit::new(e.start, e.end, e.new_text.clone()))
                    .collect();
                if tab.doc.apply_edits(&plan.title, text_edits, ts).is_err() {
                    continue;
                }
                if !was_dirty && multi_file {
                    let _ = tab.doc.save();
                }
                let lsp_lang = editor_lang_to_lsp_id(tab.doc.language);
                if !lsp_lang.is_empty() {
                    let abs = self.workspace_root.join(&rel);
                    let txt = tab.doc.buffer.to_string();
                    self.lsp.notify_change(&abs, lsp_lang, &txt);
                }
            } else {
                let path = self.abs_path(&rel);
                let Ok(mut text) = fs::read_to_string(&path) else {
                    continue;
                };
                let mut sorted = edits.clone();
                sorted.sort_by_key(|e| std::cmp::Reverse(e.start));
                let valid = sorted.iter().all(|e| {
                    e.start <= e.end
                        && e.end <= text.len()
                        && (e.old_text.is_empty()
                            || text.get(e.start..e.end) == Some(e.old_text.as_str()))
                });
                if !valid {
                    continue;
                }
                for e in &sorted {
                    text.replace_range(e.start..e.end, &e.new_text);
                }
                if fs::write(&path, text).is_err() {
                    continue;
                }
            }
            edit_count += edits.len();
            file_count += 1;
        }

        // Create any new files produced by Move/Copy/Extract Interface/Parameter Object.
        let mut created_open: Option<String> = None;
        for cf in &plan.created_files {
            let abs = self.abs_path(&cf.rel_path);
            if let Some(parent) = abs.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::write(&abs, &cf.content).is_ok() {
                file_count += 1;
                if created_open.is_none() {
                    created_open = Some(cf.rel_path.clone());
                }
            }
        }

        // Delete any files scheduled by Safe Delete.
        if !plan.deleted_files.is_empty() {
            let _ = self.delete_entries_permanently(&plan.deleted_files);
            file_count += plan.deleted_files.len();
        }

        // Refresh gutter diffs and index.
        let open_indices: Vec<usize> = (0..self.open_tabs.len()).collect();
        for idx in open_indices {
            let rel = self.open_tabs[idx].rel_path.clone();
            let (base, diff, blame) = self.vcs_annotations(&rel, &self.open_tabs[idx].doc);
            self.open_tabs[idx].vcs_base_text = base;
            self.open_tabs[idx].gutter_diff = diff;
            self.open_tabs[idx].blame = blame;
        }
        self.refresh_after_fs_change();
        if let Some(new_rel) = created_open {
            let _ = self.open_file(&new_rel, Some(1));
        }
        self.record_edit_location();
        self.status_message = format!(
            "{} ({edit_count} edits in {file_count} file(s))",
            plan.title
        );
        (edit_count, file_count)
    }

    /// JetBrains `Ctrl+Alt+L` — Reformat Code (LSP → external formatter → built-in polyglot formatter).
    pub fn format_active_file(&mut self) -> Result<bool, String> {
        let outcome = self.format_tab(self.active_tab, true)?;
        self.status_message = match &outcome {
            FormatOutcome::Skipped => return Ok(false),
            FormatOutcome::Changed => {
                self.record_edit_location();
                self.l10n.t("status-reformatted")
            }
            FormatOutcome::Unchanged => self.l10n.t("status-already-formatted"),
            FormatOutcome::Rejected(error) => self
                .l10n
                .t_args("status-format-rejected", &[("error", error)]),
        };
        Ok(outcome == FormatOutcome::Changed)
    }

    /// Formats the tab at `idx` with its language server, else with its external formatter
    /// (`gofmt`, `rustfmt`, `ruff format`), else, if `builtin`, with the built-in structural
    /// formatter. A file the external formatter rejects (a syntax error) stays as it is: the
    /// built-in one would indent everything after an unbalanced bracket one level deeper.
    fn format_tab(&mut self, idx: usize, builtin: bool) -> Result<FormatOutcome, String> {
        let Some(tab) = self.open_tabs.get(idx) else {
            return Ok(FormatOutcome::Skipped);
        };
        if tab.doc.is_large_file() || tab.doc.read_only {
            return Ok(FormatOutcome::Skipped);
        }
        let stale = self.lsp_synced_versions.get(&tab.rel_path) != Some(&tab.doc.content_version());
        let rel = tab.rel_path.clone();
        let lang = tab.doc.language;
        let content = tab.doc.buffer.to_string();
        let tab_size = self.settings.editor.tab_size;
        let insert_spaces = self.settings.editor.insert_spaces;
        if stale {
            self.sync_tab_to_lsp(idx);
        }

        // 1. Live LSP formatting
        let lsp_lang = editor_lang_to_lsp_id(lang);
        if !lsp_lang.is_empty() {
            let abs = self.workspace_root.join(&rel);
            if let Some(edits) = self.lsp.formatting_sync(
                &abs,
                lsp_lang,
                tab_size,
                insert_spaces,
                std::time::Duration::from_millis(450),
            ) {
                if edits.is_empty() {
                    return Ok(FormatOutcome::Unchanged);
                }
                let mut text_edits = Vec::new();
                for te in edits {
                    let s = line_col_1based_to_byte(&content, te.start_line, te.start_col);
                    let e = line_col_1based_to_byte(&content, te.end_line, te.end_col);
                    if s <= e && e <= content.len() {
                        text_edits.push(TextEdit::new(s, e, te.new_text));
                    }
                }
                if !text_edits.is_empty() {
                    self.apply_format_edits(idx, &rel, text_edits)?;
                    return Ok(FormatOutcome::Changed);
                }
            }
        }

        // 2. External system formatter, or the built-in structural formatter.
        let formatted =
            match try_external_formatter(&self.workspace_root.join(&rel), lang, &content) {
                Some(Ok(formatted)) => formatted,
                Some(Err(error)) => return Ok(FormatOutcome::Rejected(error)),
                None if builtin => format_code_builtin(&content, &rel, tab_size, insert_spaces)
                    .unwrap_or_else(|| content.clone()),
                None => return Ok(FormatOutcome::Unchanged),
            };
        if formatted == content {
            return Ok(FormatOutcome::Unchanged);
        }
        let edits = line_edits(&content, &formatted);
        if edits.is_empty() {
            // Only the line breaks differ (a CRLF file); the document keeps its own.
            return Ok(FormatOutcome::Unchanged);
        }
        let replaces_all =
            matches!(edits.as_slice(), [e] if e.start == 0 && e.end == content.len());
        let caret = self.open_tabs[idx].doc.cursors.primary().head;
        self.apply_format_edits(idx, &rel, edits)?;
        if replaces_all {
            // One edit for the whole text would put the caret at its end; keep its offset.
            if let Some(tab) = self.open_tabs.get_mut(idx) {
                tab.doc.cursors = CursorSet::new(caret.min(tab.doc.buffer.len_bytes()));
                tab.doc.cursors.clamp_to_buffer(&tab.doc.buffer);
            }
        }
        Ok(FormatOutcome::Changed)
    }

    /// Applies a formatter's edits to the tab at `idx` as one undo step, then refreshes its Git
    /// gutter and the language server's copy.
    fn apply_format_edits(
        &mut self,
        idx: usize,
        rel: &str,
        edits: Vec<TextEdit>,
    ) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(idx) {
            tab.doc
                .apply_edits("Reformat Code", edits, ts)
                .map_err(|e| e.to_string())?;
            tab.doc.cursors.clamp_to_buffer(&tab.doc.buffer);
        }
        if let Some(tab) = self.open_tabs.get(idx) {
            let (base, diff, blame) = self.vcs_annotations(rel, &tab.doc);
            if let Some(tab) = self.open_tabs.get_mut(idx) {
                tab.vcs_base_text = base;
                tab.gutter_diff = diff;
                tab.blame = blame;
            }
        }
        self.sync_tab_to_lsp(idx);
        Ok(())
    }

    /// Applies the On Save settings to the tab at `idx` before Save or Save All.
    ///
    /// `editor.reformat_on_save` reformats with the language server or external formatter only:
    /// the built-in formatter guesses, and saving must not change code it cannot parse.
    /// `editor.trim_trailing_whitespace` and `editor.insert_final_newline` then clean up line
    /// ends. Returns the reason when the file was not reformatted (the formatter rejected it);
    /// it is saved without that step.
    fn prepare_save(&mut self, idx: usize) -> Option<String> {
        let editor = &self.settings.editor;
        let (trim, final_newline) = (editor.trim_trailing_whitespace, editor.insert_final_newline);
        let not_reformatted = if editor.reformat_on_save {
            match self.format_tab(idx, false) {
                Ok(FormatOutcome::Rejected(error)) | Err(error) => Some(error),
                Ok(_) => None,
            }
        } else {
            None
        };
        if let Some(tab) = self.open_tabs.get_mut(idx) {
            if (trim || final_newline) && !tab.doc.is_large_file() && !tab.doc.read_only {
                // The save sends the new text to the language server.
                let _ = tab.doc.clean_up_whitespace(trim, final_newline, now_ms());
            }
        }
        not_reformatted
    }

    /// JetBrains `Ctrl+Alt+O` — Optimize Imports (remove unused, deduplicate, sort/group).
    pub fn optimize_imports_active(&mut self) -> Result<bool, String> {
        let Some(tab) = self.open_tabs.get(self.active_tab) else {
            return Ok(false);
        };
        if tab.doc.is_large_file() || tab.doc.read_only {
            return Ok(false);
        }
        let rel = tab.rel_path.clone();
        let content = tab.doc.buffer.to_string();
        let Some(optimized) = optimize_imports_text(&content, &rel) else {
            self.status_message = self.l10n.t("status-imports-already-optimal");
            return Ok(false);
        };
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            let old_len = tab.doc.buffer.len_bytes();
            let old_caret = tab.doc.cursors.primary().head;
            tab.doc
                .apply_edits(
                    "Optimize Imports",
                    vec![TextEdit::new(0, old_len, optimized)],
                    ts,
                )
                .map_err(|e| e.to_string())?;
            tab.doc.cursors = CursorSet::new(old_caret.min(tab.doc.buffer.len_bytes()));
            tab.doc.cursors.clamp_to_buffer(&tab.doc.buffer);
        }
        if let Some(tab) = self.open_tabs.get(self.active_tab) {
            let (base, diff, blame) = self.vcs_annotations(&rel, &tab.doc);
            if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
                tab.vcs_base_text = base;
                tab.gutter_diff = diff;
                tab.blame = blame;
            }
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        self.status_message = self.l10n.t("status-imports-optimized");
        Ok(true)
    }

    /// Accepts a Code Sense completion candidate (normal, LSP + auto-import, postfix, or live template).
    pub fn accept_completion(&mut self, cand: &CompletionCandidate) -> Result<bool, String> {
        let ts = now_ms();
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return Ok(false);
        };
        if tab.doc.read_only {
            return Ok(false);
        }
        let len = tab.doc.buffer.len_bytes();
        let start = cand.replace_start.min(len);
        let end = cand.replace_end.min(len).max(start);

        if cand.is_postfix {
            let new_caret = start + cand.insert_text.len();
            tab.doc
                .apply_edits(
                    "Complete postfix",
                    vec![TextEdit::new(start, end, cand.insert_text.clone())],
                    ts,
                )
                .map_err(|e| e.to_string())?;
            tab.doc.cursors = CursorSet::new(new_caret);
            let _ = tab.doc.expand_postfix_at_primary(ts);
            self.sync_active_to_lsp();
            self.record_edit_location();
            return Ok(true);
        }

        if cand.is_live_template {
            let new_caret = start + cand.insert_text.len();
            tab.doc
                .apply_edits(
                    "Complete template",
                    vec![TextEdit::new(start, end, cand.insert_text.clone())],
                    ts,
                )
                .map_err(|e| e.to_string())?;
            tab.doc.cursors = CursorSet::new(new_caret);
            let _ = tab.doc.expand_live_template_or_emmet(ts);
            self.sync_active_to_lsp();
            self.record_edit_location();
            return Ok(true);
        }

        let (clean_insert, caret_rel) = strip_lsp_snippet(&cand.insert_text);
        let content = tab.doc.buffer.to_string();
        let mut edits = vec![TextEdit::new(start, end, clean_insert)];
        let mut extra_shift: isize = 0;
        for add in &cand.additional_edits {
            let s = line_col_1based_to_byte(&content, add.start_line, add.start_col);
            let e = line_col_1based_to_byte(&content, add.end_line, add.end_col);
            if s <= e && e <= content.len() && (e <= start || s >= end) {
                if e <= start {
                    extra_shift += add.new_text.len() as isize - (e - s) as isize;
                }
                edits.push(TextEdit::new(s, e, add.new_text.clone()));
            }
        }
        tab.doc
            .apply_edits("Code completion", edits, ts)
            .map_err(|e| e.to_string())?;
        let final_pos = ((start as isize + extra_shift).max(0) as usize + caret_rel)
            .min(tab.doc.buffer.len_bytes());
        tab.doc.cursors = CursorSet::new(final_pos);
        tab.doc.reset_selection_history();
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(true)
    }

    /// Applies an `Alt+Enter` `ContextAction` that carries an immediate LSP edit or `RefactorPlan`.
    pub fn apply_context_action(&mut self, action: &ContextAction) -> Result<bool, String> {
        if let Some(ref ws_edit) = action.lsp_edit {
            let plan = lsp_workspace_edit_to_refactor_plan(self, &action.title, ws_edit);
            if !plan.is_empty() {
                self.apply_refactor_plan(&plan);
                return Ok(true);
            }
        }
        if let Some(ref plan) = action.refactor_plan {
            if !plan.is_empty() {
                self.apply_refactor_plan(plan);
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ------------------------------------------------------------------------------------
    // Bookmarks (F11, Ctrl+F11 mnemonics 0-9 / A-Z, Shift+F11, Ctrl+0..9)
    // ------------------------------------------------------------------------------------

    pub fn refresh_bookmarks(&mut self) {
        self.bookmarks = self
            .state_db
            .list_bookmarks(&self.workspace_root)
            .unwrap_or_default();
    }

    pub fn bookmark_at(&self, rel_path: &str, line_1based: u32) -> Option<&Bookmark> {
        self.bookmarks
            .iter()
            .find(|b| b.rel_path == rel_path && b.line == line_1based)
    }

    pub fn toggle_bookmark_at_caret(&mut self) -> Result<bool, String> {
        let Some(tab) = self.active_tab() else {
            return Ok(false);
        };
        let rel = tab.rel_path.clone();
        let line0 = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
        let line1 = line0 as u32 + 1;
        let snippet = tab
            .doc
            .buffer
            .line(line0)
            .trim()
            .chars()
            .take(60)
            .collect::<String>();
        let added = self
            .state_db
            .toggle_bookmark(&self.workspace_root, &rel, line1, &snippet)
            .map_err(|e| e.to_string())?;
        self.refresh_bookmarks();
        self.status_message = if added {
            format!("Bookmark added at {rel}:{line1}")
        } else {
            format!("Bookmark removed at {rel}:{line1}")
        };
        Ok(added)
    }

    pub fn toggle_mnemonic_bookmark_at_caret(
        &mut self,
        mnemonic: char,
        custom_label: Option<&str>,
    ) -> Result<bool, String> {
        let Some(tab) = self.active_tab() else {
            return Ok(false);
        };
        let rel = tab.rel_path.clone();
        let line0 = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
        let line1 = line0 as u32 + 1;
        let label = custom_label
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| tab.doc.buffer.line(line0).trim().chars().take(60).collect());
        let ch = mnemonic.to_ascii_uppercase();
        let added = self
            .state_db
            .toggle_mnemonic_bookmark(&self.workspace_root, &rel, line1, ch, &label)
            .map_err(|e| e.to_string())?;
        self.refresh_bookmarks();
        self.status_message = if added {
            format!("Bookmark [{ch}] set at {rel}:{line1}")
        } else {
            format!("Bookmark [{ch}] removed")
        };
        Ok(added)
    }

    pub fn jump_to_mnemonic_bookmark(&mut self, mnemonic: char) -> bool {
        let ch = mnemonic.to_ascii_uppercase();
        let Some(bm) = self
            .bookmarks
            .iter()
            .find(|b| b.mnemonic == Some(ch))
            .cloned()
        else {
            self.status_message = format!("No bookmark [{ch}]");
            return false;
        };
        self.jump_to_bookmark(&bm)
    }

    pub fn jump_to_bookmark(&mut self, bm: &Bookmark) -> bool {
        if self.open_file(&bm.rel_path, Some(bm.line)).is_ok() {
            self.status_message = format!("Jumped to bookmark {}:{}", bm.rel_path, bm.line);
            true
        } else {
            false
        }
    }

    pub fn remove_bookmark(&mut self, rel_path: &str, line1: u32) {
        let _ = self
            .state_db
            .remove_bookmark(&self.workspace_root, rel_path, line1);
        self.refresh_bookmarks();
    }

    pub fn update_bookmark_label(&mut self, rel_path: &str, line1: u32, label: &str) {
        let _ = self
            .state_db
            .update_bookmark_label(&self.workspace_root, rel_path, line1, label);
        self.refresh_bookmarks();
    }

    // ------------------------------------------------------------------------------------
    // In-File Find & Replace (`Ctrl+F` / `Ctrl+R`)
    // ------------------------------------------------------------------------------------

    pub fn update_in_file_find(&mut self, query: &str, opts: DocumentFindOptions) {
        self.in_file_find_query = query.to_string();
        self.in_file_find_opts = opts;
        self.find_in_tab(self.active_tab);
    }

    /// Computes the in-file matches of the current query in the tab at `idx`.
    fn find_in_tab(&mut self, idx: usize) {
        match self.open_tabs.get(idx) {
            Some(tab) => {
                self.in_file_matches = find_all_in_buffer(
                    &tab.doc.buffer,
                    &self.in_file_find_query,
                    &self.in_file_find_opts,
                )
                .unwrap_or_default();
                self.in_file_matches_key = Some((tab.rel_path.clone(), tab.doc.content_version()));
            }
            None => {
                self.in_file_matches.clear();
                self.in_file_matches_key = None;
            }
        }
    }

    pub fn clear_in_file_find(&mut self) {
        self.in_file_find_query.clear();
        self.in_file_matches.clear();
        self.in_file_matches_key = None;
    }

    fn active_find_key(&self) -> Option<(String, u64)> {
        self.active_tab()
            .map(|t| (t.rel_path.clone(), t.doc.content_version()))
    }

    /// In-file find matches of the active tab, or an empty slice when they were computed for
    /// another tab or an older revision of the buffer.
    pub fn current_in_file_matches(&self) -> &[DocumentMatch] {
        match self.active_tab() {
            Some(tab) => self.in_file_matches_for(tab),
            None => &[],
        }
    }

    /// In-file find matches if they were computed for this revision of `tab`.
    pub fn in_file_matches_for(&self, tab: &OpenTab) -> &[DocumentMatch] {
        match &self.in_file_matches_key {
            Some((path, version))
                if *path == tab.rel_path && *version == tab.doc.content_version() =>
            {
                &self.in_file_matches
            }
            _ => &[],
        }
    }

    /// Recomputes in-file matches after an edit or a tab switch. Returns `true` if it did.
    pub fn refresh_in_file_matches_if_stale(&mut self, shown: &[usize]) -> bool {
        if self.in_file_find_query.is_empty() {
            return false;
        }
        // The searched tab keeps the search while a pane still shows it (the other pane of a
        // split); otherwise the search follows the active tab.
        let idx = match self.searched_tab() {
            Some(i) if i == self.active_tab || shown.contains(&i) => i,
            _ => self.active_tab,
        };
        let key = self
            .open_tabs
            .get(idx)
            .map(|t| (t.rel_path.clone(), t.doc.content_version()));
        if key.is_some() && key == self.in_file_matches_key {
            return false;
        }
        self.find_in_tab(idx);
        true
    }

    /// The open tab that the in-file matches were computed for.
    fn searched_tab(&self) -> Option<usize> {
        let (path, _) = self.in_file_matches_key.as_ref()?;
        self.open_tabs.iter().position(|t| &t.rel_path == path)
    }

    /// Computes the matches for the active tab unless they are its current ones: jumping and
    /// replacing act on the active tab and must never use another tab's offsets.
    fn ensure_active_in_file_matches(&mut self) {
        if !self.in_file_find_query.is_empty() && self.in_file_matches_key != self.active_find_key()
        {
            self.find_in_tab(self.active_tab);
        }
    }

    /// Jumps to the next (`forward == true`) or previous in-file match and returns `(1-based idx, total)`.
    pub fn jump_in_file_match(&mut self, forward: bool) -> Option<(usize, usize)> {
        self.ensure_active_in_file_matches();
        if self.in_file_matches.is_empty() {
            return None;
        }
        let total = self.in_file_matches.len();
        let tab = self.open_tabs.get_mut(self.active_tab)?;
        let cur = tab.doc.cursors.primary();
        let idx = if forward {
            self.in_file_matches
                .iter()
                .position(|m| m.start > cur.start() || (m.start == cur.start() && cur.is_empty()))
                .unwrap_or(0)
        } else {
            self.in_file_matches
                .iter()
                .rposition(|m| m.start < cur.start())
                .unwrap_or(total - 1)
        };
        let m = self.in_file_matches[idx];
        tab.doc.cursors = CursorSet::from_selections(vec![Selection::new(m.start, m.end)]);
        let line0 = tab.doc.buffer.byte_to_line(m.start);
        tab.scroll_line = line0.saturating_sub(5);
        Some((idx + 1, total))
    }

    pub fn in_file_replace_current(&mut self, replacement: &str) -> bool {
        self.ensure_active_in_file_matches();
        if self.in_file_matches.is_empty() {
            return false;
        }
        let ts = now_ms();
        let primary = match self.active_tab() {
            Some(t) => t.doc.cursors.primary(),
            None => return false,
        };
        let target = self
            .in_file_matches
            .iter()
            .find(|m| m.start == primary.start() && m.end == primary.end())
            .copied()
            .or_else(|| {
                self.in_file_matches
                    .iter()
                    .find(|m| m.start >= primary.start())
                    .or_else(|| self.in_file_matches.first())
                    .copied()
            });
        let Some(m) = target else {
            return false;
        };
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            if tab
                .doc
                .apply_edits(
                    "Replace",
                    vec![TextEdit::new(m.start, m.end, replacement)],
                    ts,
                )
                .is_err()
            {
                return false;
            }
            tab.doc.cursors = CursorSet::new(m.start + replacement.len());
        }
        let q = self.in_file_find_query.clone();
        let opts = self.in_file_find_opts.clone();
        self.update_in_file_find(&q, opts);
        let _ = self.jump_in_file_match(true);
        self.sync_active_to_lsp();
        self.record_edit_location();
        true
    }

    pub fn in_file_replace_all(&mut self, replacement: &str) -> usize {
        self.ensure_active_in_file_matches();
        if self.in_file_matches.is_empty() {
            return 0;
        }
        let count = self.in_file_matches.len();
        let edits: Vec<TextEdit> = self
            .in_file_matches
            .iter()
            .map(|m| TextEdit::new(m.start, m.end, replacement))
            .collect();
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            if tab.doc.apply_edits("Replace All", edits, ts).is_err() {
                return 0;
            }
        }
        let q = self.in_file_find_query.clone();
        let opts = self.in_file_find_opts.clone();
        self.update_in_file_find(&q, opts);
        self.sync_active_to_lsp();
        self.record_edit_location();
        self.status_message = format!("Replaced {count} occurrences");
        count
    }

    // ------------------------------------------------------------------------------------
    // JetBrains Smart Editing, Folding, Error & Method Navigation
    // ------------------------------------------------------------------------------------

    pub fn duplicate_line(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .duplicate_line_or_selection(ts)
                .map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn delete_line(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.delete_line(ts).map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn move_lines(&mut self, up: bool) -> Result<bool, String> {
        let ts = now_ms();
        let moved = if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.move_lines(up, ts).map_err(|e| e.to_string())?
        } else {
            false
        };
        if moved {
            self.sync_active_to_lsp();
            self.record_edit_location();
        }
        Ok(moved)
    }

    pub fn toggle_line_comment(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.toggle_line_comment(ts).map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn toggle_block_comment(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .toggle_block_comment(ts)
                .map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn indent_lines(&mut self, unindent: bool) -> Result<(), String> {
        let ts = now_ms();
        let tab_size = self.settings.editor.tab_size;
        let insert_spaces = self.settings.editor.insert_spaces;
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .indent_lines(unindent, tab_size, insert_spaces, ts)
                .map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn start_new_line(&mut self, above: bool) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .start_new_line(above, ts)
                .map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn complete_statement(&mut self) -> Result<(), String> {
        let ts = now_ms();
        let tab_size = self.settings.editor.tab_size;
        let insert_spaces = self.settings.editor.insert_spaces;
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .complete_current_statement(tab_size, insert_spaces, ts)
                .map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn join_lines(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.join_lines(ts).map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn toggle_case(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.toggle_case(ts).map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn type_char_smart(&mut self, ch: char) -> Result<bool, String> {
        let ts = now_ms();
        let handled = if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.type_char_smart(ch, ts).map_err(|e| e.to_string())?
        } else {
            false
        };
        if handled {
            self.record_edit_location();
        }
        Ok(handled)
    }

    pub fn smart_backspace(&mut self) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.smart_backspace(ts).map_err(|e| e.to_string())?;
        }
        self.record_edit_location();
        Ok(())
    }

    pub fn smart_enter(&mut self) -> Result<(), String> {
        let ts = now_ms();
        let tab_size = self.settings.editor.tab_size;
        let insert_spaces = self.settings.editor.insert_spaces;
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc
                .smart_enter(tab_size, insert_spaces, ts)
                .map_err(|e| e.to_string())?;
        }
        self.record_edit_location();
        Ok(())
    }

    pub fn extend_selection(&mut self) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.extend_selection();
        }
    }

    pub fn shrink_selection(&mut self) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.shrink_selection();
        }
    }

    pub fn select_next_occurrence(&mut self) -> bool {
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return false;
        };
        let added = tab.doc.cursors.select_next_occurrence(&tab.doc.buffer);
        if added {
            self.status_message = format!("{} cursors", tab.doc.cursors.len());
        }
        added
    }

    pub fn select_all_occurrences(&mut self) -> usize {
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return 0;
        };
        let mut safety = 0usize;
        while safety < 512 && tab.doc.cursors.select_next_occurrence(&tab.doc.buffer) {
            safety += 1;
        }
        let count = tab.doc.cursors.len();
        if count > 1 {
            self.status_message = format!("{count} occurrences selected");
        }
        count
    }

    pub fn surround_active(&mut self, kind: SurroundKind) -> Result<(), String> {
        let ts = now_ms();
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return Ok(());
        };
        if tab.doc.read_only {
            return Ok(());
        }
        let primary = tab.doc.cursors.primary();
        let (s, e) = if primary.is_empty() {
            let ln = tab.doc.buffer.byte_to_line(primary.head);
            let r = tab.doc.buffer.line_byte_range(ln);
            let raw = tab.doc.buffer.slice(r.clone());
            let clean = raw.trim_end_matches(['\r', '\n']);
            // Measure leading whitespace on the line without its terminator: on a blank line
            // `trim_start` would also eat the `\n` and give `lead > clean_len` (start > end).
            let lead = clean.len() - clean.trim_start().len();
            (r.start + lead, r.start + clean.len())
        } else {
            (primary.start(), primary.end())
        };
        let line0 = tab.doc.buffer.byte_to_line(s);
        let raw_line = tab.doc.buffer.line(line0);
        let indent: String = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let sel_text = tab.doc.buffer.slice(s..e);
        let res = surround_with(&sel_text, kind, tab.doc.language, &indent);
        let caret = s + tab.doc.normalized_offset(&res.text, res.cursor_offset);
        tab.doc
            .apply_edits("Surround With", vec![TextEdit::new(s, e, res.text)], ts)
            .map_err(|e| e.to_string())?;
        tab.doc.cursors = CursorSet::new(caret.min(tab.doc.buffer.len_bytes()));
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn insert_live_template(&mut self, trigger: &str) -> Result<bool, String> {
        let ts = now_ms();
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return Ok(false);
        };
        if tab.doc.read_only {
            return Ok(false);
        }
        let head = tab.doc.cursors.primary().head;
        let line0 = tab.doc.buffer.byte_to_line(head);
        let raw_line = tab.doc.buffer.line(line0);
        let indent: String = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let indent = indent.as_str();
        let engine = LiveTemplateEngine::new();
        let Some(expanded) = engine.expand(tab.doc.language, trigger, indent, &HashMap::new())
        else {
            return Ok(false);
        };
        let caret = head
            + tab
                .doc
                .normalized_offset(&expanded.text, expanded.cursor_offset);
        tab.doc
            .apply_edits(
                format!("Live Template `{trigger}`"),
                vec![TextEdit::insert(head, expanded.text)],
                ts,
            )
            .map_err(|e| e.to_string())?;
        tab.doc.cursors = CursorSet::new(caret.min(tab.doc.buffer.len_bytes()));
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(true)
    }

    pub fn generate_in_active(&mut self, kind: GenerateKind) -> Result<(), String> {
        let ts = now_ms();
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.generate_code(kind, ts).map_err(|e| e.to_string())?;
        }
        self.sync_active_to_lsp();
        self.record_edit_location();
        Ok(())
    }

    pub fn toggle_fold_at_line(&mut self, line0: usize) -> bool {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.refresh_folds_if_stale();
            return tab.doc.folds.toggle(line0);
        }
        false
    }

    pub fn fold_at_caret(&mut self) -> bool {
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return false;
        };
        tab.doc.refresh_folds_if_stale();
        let line0 = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
        let target = tab
            .doc
            .folds
            .regions()
            .iter()
            .filter(|r| r.start_line <= line0 && line0 <= r.end_line)
            .min_by_key(|r| r.end_line - r.start_line)
            .map(|r| r.start_line);
        if let Some(start) = target {
            let ok = tab.doc.folds.fold(start);
            if ok {
                tab.doc.cursors = CursorSet::new(tab.doc.buffer.line_to_byte(start));
            }
            return ok;
        }
        false
    }

    pub fn unfold_at_caret(&mut self) -> bool {
        let Some(tab) = self.open_tabs.get_mut(self.active_tab) else {
            return false;
        };
        tab.doc.refresh_folds_if_stale();
        let line0 = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
        if tab.doc.folds.unfold(line0) {
            return true;
        }
        let target = tab
            .doc
            .folds
            .regions()
            .iter()
            .filter(|r| {
                r.start_line <= line0
                    && line0 <= r.end_line
                    && tab.doc.folds.is_folded(r.start_line)
            })
            .map(|r| r.start_line)
            .next();
        target.is_some_and(|s| tab.doc.folds.unfold(s))
    }

    pub fn fold_all(&mut self) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.refresh_folds_if_stale();
            tab.doc.folds.fold_all();
        }
    }

    pub fn unfold_all(&mut self) {
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab) {
            tab.doc.folds.unfold_all();
        }
    }

    /// JetBrains `F2` / `Shift+F2`: jumps to next or previous diagnostic in the active file (errors prioritized).
    pub fn goto_next_error(&mut self) -> bool {
        self.goto_error_dir(true)
    }

    pub fn goto_prev_error(&mut self) -> bool {
        self.goto_error_dir(false)
    }

    fn goto_error_dir(&mut self, forward: bool) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let rel = tab.rel_path.clone();
        let cur_line = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head) as u32 + 1;
        let mut items: Vec<(u32, u32, String)> = self
            .diagnostics
            .iter()
            .filter(|d| d.rel_path == rel)
            .map(|d| (d.line, d.column, d.message.clone()))
            .collect();
        for d in &tab.doc.diagnostics {
            let l = d.start_line as u32 + 1;
            let c = d.start_col as u32 + 1;
            if !items.iter().any(|(ll, _, m)| *ll == l && m == &d.message) {
                items.push((l, c, d.message.clone()));
            }
        }
        if items.is_empty() {
            self.status_message = self.l10n.t("status-no-problems-file");
            return false;
        }
        items.sort_by_key(|(l, c, _)| (*l, *c));
        let chosen = if forward {
            items
                .iter()
                .find(|(l, _, _)| *l > cur_line)
                .or_else(|| items.first())
                .cloned()
        } else {
            items
                .iter()
                .rev()
                .find(|(l, _, _)| *l < cur_line)
                .or_else(|| items.last())
                .cloned()
        };
        if let Some((l, c, msg)) = chosen {
            self.push_nav_location();
            self.jump_active_to_line_col(l, c);
            self.status_message = format!("Line {l}: {msg}");
            return true;
        }
        false
    }

    /// JetBrains `Alt+Down` / `Alt+Up`: jumps to next or previous outline item (method/function/type).
    pub fn goto_adjacent_method(&mut self, next: bool) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let cur_line = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
        let mut lines: Vec<usize> = tab
            .doc
            .outline()
            .into_iter()
            .map(|o| o.start_line)
            .collect();
        lines.sort_unstable();
        lines.dedup();
        let target = if next {
            lines.into_iter().find(|&l| l > cur_line)
        } else {
            lines.into_iter().rev().find(|&l| l < cur_line)
        };
        if let Some(l0) = target {
            self.push_nav_location();
            self.jump_active_to_line_col(l0 as u32 + 1, 1);
            return true;
        }
        false
    }

    /// Convenience helper exposing Code Sense completion directly on `WorkbenchState`.
    pub fn complete_at_caret(&self, allow_lsp_wait_ms: u64) -> Vec<CompletionCandidate> {
        code_sense::complete_at_caret(self, allow_lsp_wait_ms)
    }
}

/// Strips LSP snippet markers (`$0`, `$1`, `${1:placeholder}`) returning `(plain_text, caret_offset)`.
fn strip_lsp_snippet(raw: &str) -> (String, usize) {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut caret_pos: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(close) = raw[i + 2..].find('}') {
                    let inner = &raw[i + 2..i + 2 + close];
                    let placeholder = inner.split_once(':').map(|(_, v)| v).unwrap_or("");
                    if inner == "0" || inner.starts_with("0:") {
                        caret_pos = Some(out.len());
                    } else if caret_pos.is_none() {
                        caret_pos = Some(out.len() + placeholder.len());
                    }
                    out.push_str(placeholder);
                    i += 2 + close + 1;
                    continue;
                }
            } else if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                let start_digits = i + 1;
                let mut end_digits = start_digits;
                while end_digits < bytes.len() && bytes[end_digits].is_ascii_digit() {
                    end_digits += 1;
                }
                if &raw[start_digits..end_digits] == "0" || caret_pos.is_none() {
                    caret_pos = Some(out.len());
                }
                i = end_digits;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    let final_caret = caret_pos.unwrap_or(out.len());
    (out, final_caret)
}

fn resolve_git_dir(repo_root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let rel = content.lines().next()?.strip_prefix("gitdir:")?.trim();
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo_root.join(p)
        }
    } else {
        return None;
    };
    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|rel| {
            let p = Path::new(&rel);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                git_dir.join(p)
            }
        })
        .unwrap_or_else(|| git_dir.clone());
    Some((git_dir, common_dir))
}

fn compute_git_state_stamp(repo: Option<&GitRepo>) -> Vec<Option<DiskStamp>> {
    let Some(repo) = repo else {
        return Vec::new();
    };
    let Some((git_dir, common_dir)) = resolve_git_dir(repo.root()) else {
        return Vec::new();
    };
    let head_path = git_dir.join("HEAD");
    let active_ref_stamp = fs::read_to_string(&head_path)
        .ok()
        .and_then(|s| {
            s.lines()
                .next()
                .and_then(|l| l.strip_prefix("ref:"))
                .map(|r| r.trim().to_string())
        })
        .and_then(|ref_rel| DiskStamp::of(&common_dir.join(ref_rel)));
    vec![
        DiskStamp::of(&head_path),
        DiskStamp::of(&git_dir.join("index")),
        DiskStamp::of(&git_dir.join("FETCH_HEAD")),
        DiskStamp::of(&git_dir.join("ORIG_HEAD")),
        DiskStamp::of(&git_dir.join("MERGE_HEAD")),
        DiskStamp::of(&git_dir.join("REBASE_HEAD")),
        DiskStamp::of(&git_dir.join("rebase-merge")),
        DiskStamp::of(&git_dir.join("rebase-apply")),
        DiskStamp::of(&git_dir.join("CHERRY_PICK_HEAD")),
        DiskStamp::of(&git_dir.join("REVERT_HEAD")),
        DiskStamp::of(&git_dir.join("logs/HEAD")),
        DiskStamp::of(&common_dir.join("refs/stash")),
        DiskStamp::of(&common_dir.join("refs/heads")),
        DiskStamp::of(&common_dir.join("refs/tags")),
        DiskStamp::of(&common_dir.join("refs/remotes")),
        DiskStamp::of(&common_dir.join("packed-refs")),
        active_ref_stamp,
    ]
}

/// File copies/moves validated by [`WorkbenchState::plan_transfer`].
pub struct TransferJob {
    mode: TransferMode,
    target_dir: PathBuf,
    /// Source path and the entry name it keeps in `target_dir`.
    items: Vec<(PathBuf, String)>,
    first_error: Option<String>,
}

/// What a [`TransferJob`] did: `(source, destination)` per entry and the first failure.
pub struct TransferOutcome {
    mode: TransferMode,
    done: Vec<(PathBuf, PathBuf)>,
    first_error: Option<String>,
}

impl TransferJob {
    /// Does the disk work; touches no IDE state, so it may run on any thread.
    pub fn run(self) -> TransferOutcome {
        let mut done = Vec::with_capacity(self.items.len());
        let mut first_error = self.first_error;
        for (src, name) in self.items {
            let res = match self.mode {
                TransferMode::Copy => fileops::copy_to_unique(&src, &self.target_dir, &name),
                TransferMode::Move => {
                    let dst = self.target_dir.join(&name);
                    if dst == src {
                        Ok(dst)
                    } else {
                        move_path(&src, &dst).map(|()| dst)
                    }
                }
            };
            match res {
                Ok(dst) => done.push((src, dst)),
                Err(e) => {
                    first_error.get_or_insert_with(|| format!("{name}: {e}"));
                }
            }
        }
        TransferOutcome {
            mode: self.mode,
            done,
            first_error,
        }
    }
}

/// Result of [`WorkbenchState::deferred_verification_job`].
pub struct DeferredVerification {
    index: Result<VerifiedIndex, String>,
    git: Option<GitSnapshot>,
}

struct VerifiedIndex {
    index: WorkspaceIndex,
    report: IndexReport,
    manifest: ManifestResult,
    todos: Vec<TodoItem>,
    http: Vec<HttpRequestSpec>,
}

/// Requests from every `.http` file of the index.
fn collect_http_requests(index: &WorkspaceIndex) -> Vec<HttpRequestSpec> {
    let mut out = Vec::new();
    for f in index.files() {
        if f.rel_path.ends_with(".http") {
            if let Some(txt) = index.read_file_text(f.id) {
                out.extend(parse_http_file(&txt, &BTreeMap::new()));
            }
        }
    }
    out
}

struct GitSnapshot {
    branch: Option<String>,
    status: Vec<FileStatus>,
    graph: GraphLayout,
    log: Vec<CommitGraphNode>,
    branches: Vec<BranchDetail>,
    tags: Vec<TagInfo>,
    remotes: Vec<RemoteInfo>,
    stashes: Vec<StashEntry>,
    recent_branches: Vec<String>,
    repo_state: RepoOpState,
}

impl Default for GitSnapshot {
    fn default() -> Self {
        Self {
            branch: None,
            status: Vec::new(),
            graph: GraphLayout::default(),
            log: Vec::new(),
            branches: Vec::new(),
            tags: Vec::new(),
            remotes: Vec::new(),
            stashes: Vec::new(),
            recent_branches: Vec::new(),
            repo_state: RepoOpState::Clean,
        }
    }
}

/// Executes all read-only Git queries concurrently via `std::thread::scope`, turning
/// ~9 sequential subprocess waits into `max(single_query_time)`.
fn fetch_git_snapshot_parallel(repo: &GitRepo, filter: &LogFilter) -> GitSnapshot {
    let branch = repo.current_branch().ok();
    let repo_state = repo.repo_state();

    std::thread::scope(|s| {
        let h_status = s.spawn(|| repo.status().unwrap_or_default());
        let h_graph = s.spawn(|| repo.commit_graph_layout(filter).unwrap_or_default());
        let h_branches = s.spawn(|| repo.branches_detailed(true).unwrap_or_default());
        let h_tags = s.spawn(|| repo.tags().unwrap_or_default());
        let h_remotes = s.spawn(|| repo.remotes().unwrap_or_default());
        let h_stashes = s.spawn(|| repo.stash_list().unwrap_or_default());

        let branches = h_branches.join().unwrap_or_default();
        let local_names: std::collections::HashSet<String> = branches
            .iter()
            .filter(|b| !b.is_remote)
            .map(|b| b.name.clone())
            .collect();
        let h_recent = s.spawn(move || repo.recent_branches_with_locals(&local_names, 8));

        let status = h_status.join().unwrap_or_default();
        let graph = h_graph.join().unwrap_or_default();
        let log: Vec<CommitGraphNode> = graph
            .rows
            .iter()
            .take(50)
            .map(|r| CommitGraphNode {
                hash: r.hash.clone(),
                short_hash: r.short_hash.clone(),
                parents: r.parents.clone(),
                refs: r.raw_refs.clone(),
                author: r.author.clone(),
                date: r.date.clone(),
                subject: r.subject.clone(),
                lane: r.lane,
            })
            .collect();
        let tags = h_tags.join().unwrap_or_default();
        let remotes = h_remotes.join().unwrap_or_default();
        let stashes = h_stashes.join().unwrap_or_default();
        let recent_branches = h_recent.join().unwrap_or_default();

        GitSnapshot {
            branch,
            status,
            graph,
            log,
            branches,
            tags,
            remotes,
            stashes,
            recent_branches,
            repo_state,
        }
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Default local directory where user-installed plugins are persisted across sessions.
pub fn default_user_plugins_dir() -> PathBuf {
    glcode_common::paths::data_file("plugins").unwrap_or_else(|| PathBuf::from(".glcode/plugins"))
}

/// The smallest and largest font sizes, in pixels, that the editor and the terminal draw.
pub const FONT_SIZE_MIN: f32 = 6.0;
pub const FONT_SIZE_MAX: f32 = 72.0;

/// `size` within [`FONT_SIZE_MIN`, `FONT_SIZE_MAX`], or `fallback` when the settings file holds
/// an unusable size.
fn valid_font_size(size: f32, fallback: f32) -> f32 {
    if size.is_finite() && size > 4.0 {
        size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX)
    } else {
        fallback
    }
}

/// `size` (or `fallback`) plus `zoom`, within [`FONT_SIZE_MIN`, `FONT_SIZE_MAX`].
pub(crate) fn zoomed_font_size(size: f32, fallback: f32, zoom: f32) -> f32 {
    (valid_font_size(size, fallback) + zoom).clamp(FONT_SIZE_MIN, FONT_SIZE_MAX)
}

/// User-level `settings.toml`. `None` in unit tests, so tests never read or write the real
/// profile (set `GLCODE_CONFIG_DIR` to point the IDE at a throwaway profile).
pub fn user_settings_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    glcode_common::paths::config_file("settings.toml")
}

/// User-level workspace state SQLite (recent projects, trust, bookmarks). `None` in unit tests.
pub fn user_state_db_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    glcode_common::paths::data_file("state.sqlite")
}

/// Settings for what GLCode shows before the workspace has opened: the start-up stylesheet
/// and the loading window. Restricted Mode applies as in
/// [`WorkbenchState::open_workspace_deferred_with_progress`]: a project's
/// `.glcode/settings.toml` counts only once the user trusts the project. The state database
/// is opened only for a project that has that file, so a plain start pays one `stat`. It is
/// opened with [`WorkspaceStateDb::open_existing`]: the loader thread creates and migrates
/// the database at the same moment, and the GUI thread must not wait on it for long.
pub fn startup_settings(project_root: Option<&Path>) -> Settings {
    let project = project_root.and_then(|root| {
        trusted_settings_root(root, || {
            user_state_db_path().and_then(|p| WorkspaceStateDb::open_existing(&p).ok())
        })
    });
    Settings::load_layered(user_settings_path().as_deref(), project.as_deref())
}

/// `root`, canonicalized, when it has a `.glcode/settings.toml` and `state_db` says the user
/// trusts it.
pub(crate) fn trusted_settings_root(
    root: &Path,
    state_db: impl FnOnce() -> Option<WorkspaceStateDb>,
) -> Option<PathBuf> {
    let canonical = fs::canonicalize(root).ok()?;
    if !canonical.join(".glcode/settings.toml").is_file() {
        return None;
    }
    let trusted = state_db()?.trust_state(&canonical) == ProjectTrustState::Trusted;
    trusted.then_some(canonical)
}

#[cfg(not(test))]
fn persist_db_password_vault(key: &str, pw: &str) -> Result<(), String> {
    glcode_db::save_db_password(key, pw)
        .map_err(|e| format!("failed to save database password: {e}"))
}

#[cfg(test)]
fn persist_db_password_vault(_key: &str, _pw: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(not(test))]
fn delete_db_password_vault(key: &str) {
    let _ = glcode_db::delete_db_password(key);
}

#[cfg(test)]
fn delete_db_password_vault(_key: &str) {}

/// One stage of the workspace load on the process-wide startup timeline.
fn startup_trace(_t0: Instant, stage: &str) {
    glcode_common::startup::mark(stage);
}

#[cfg(test)]
mod deferred_open_tests {
    use super::*;

    /// Instant open from the cache must never hide changes made while the IDE was closed:
    /// after the deferred verification the index, TODOs and the watcher baseline match disk.
    #[test]
    fn instant_open_then_verification_matches_disk() {
        let dir = std::env::temp_dir().join(format!("glcode-deferred-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pkg")).unwrap();
        fs::write(dir.join("go.mod"), "module example.com/d\n\ngo 1.22\n").unwrap();
        fs::write(dir.join("main.go"), "package main\n\nfunc OldName() {}\n").unwrap();
        fs::write(dir.join("pkg/gone.go"), "package pkg\n\nfunc Gone() {}\n").unwrap();

        // Cache written by an earlier session.
        let cfg = ScanConfig::default();
        let (index, _) = WorkspaceIndex::build(&dir, &cfg).unwrap();
        fs::create_dir_all(dir.join(".glcode")).unwrap();
        index.save_cache(&dir.join(".glcode/index.bin")).unwrap();

        // Changes while the IDE was closed (mtime must move past the racy-clean window).
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(
            dir.join("main.go"),
            "package main\n\n// TODO: verify\nfunc NewName() {}\n",
        )
        .unwrap();
        fs::remove_file(dir.join("pkg/gone.go")).unwrap();
        fs::write(dir.join("pkg/added.go"), "package pkg\n\nfunc Added() {}\n").unwrap();

        let db = WorkspaceStateDb::open_in_memory().unwrap();
        let mut wb =
            WorkbenchState::open_workspace_with_state_db_progress(&dir, db, |_| {}, true).unwrap();
        assert!(wb.verification_pending(), "opened from the cache");
        assert!(wb.index.files().iter().any(|f| f.rel_path == "pkg/gone.go"));
        assert!(!wb.fs_watcher.is_seeded());
        // An unseeded watcher reports nothing instead of the whole tree as new.
        assert!(wb.fs_watcher.poll_now(&cfg).is_empty());

        let job = wb
            .deferred_verification_job()
            .expect("verification pending");
        let result = job();
        let report = wb.apply_deferred_verification(result);
        assert!(report.fs_changed);
        assert!(!wb.verification_pending());
        assert!(wb.deferred_verification_job().is_none());
        let paths: Vec<&str> = wb
            .index
            .files()
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect();
        assert!(paths.contains(&"pkg/added.go"), "{paths:?}");
        assert!(!paths.contains(&"pkg/gone.go"), "{paths:?}");
        assert!(wb
            .index
            .search_everywhere("NewName", SearchScope::All, IndexState::Smart, 5)
            .hits
            .iter()
            .any(|h| h.title.contains("NewName")));
        assert!(wb.todos.iter().any(|t| t.text.contains("verify")));
        assert!(wb.fs_watcher.is_seeded());
        assert!(
            wb.fs_watcher.poll_now(&cfg).is_empty(),
            "baseline equals disk"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Without a cache (first open) nothing is deferred for the index.
    #[test]
    fn first_open_without_cache_builds_synchronously() {
        let dir = std::env::temp_dir().join(format!("glcode-deferred-nc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("main.go"), "package main\n\nfunc Fresh() {}\n").unwrap();
        let db = WorkspaceStateDb::open_in_memory().unwrap();
        let wb =
            WorkbenchState::open_workspace_with_state_db_progress(&dir, db, |_| {}, true).unwrap();
        assert!(wb.index.files().iter().any(|f| f.rel_path == "main.go"));
        assert!(wb.fs_watcher.is_seeded());
        assert!(!wb.verification_pending(), "no git repository, index built");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod transfer_job_tests {
    use super::*;

    /// The GUI pastes through `plan_transfer` → `TransferJob::run` on a worker thread →
    /// `finish_transfer`: the result must match the synchronous `transfer_entries`, and moved
    /// open tabs must follow their files.
    #[test]
    fn background_paste_and_move_update_the_workspace() {
        let dir = std::env::temp_dir().join(format!("glcode-transfer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dst")).unwrap();
        fs::create_dir_all(dir.join("tree/sub")).unwrap();
        fs::write(dir.join("go.mod"), "module example.com/t\n\ngo 1.22\n").unwrap();
        fs::write(dir.join("a.go"), "package main\n").unwrap();
        fs::write(dir.join("tree/sub/x.go"), "package sub\n").unwrap();
        let db = WorkspaceStateDb::open_in_memory().unwrap();
        let mut wb =
            WorkbenchState::open_workspace_with_state_db_progress(&dir, db, |_| {}, false).unwrap();

        // Copy a file and a directory into `dst`, then the same file again (unique name).
        let sources = vec![dir.join("a.go"), dir.join("tree")];
        let job = wb
            .plan_transfer(&sources, "dst", TransferMode::Copy)
            .unwrap();
        let outcome = std::thread::spawn(move || job.run()).join().unwrap();
        let created = wb.finish_transfer(outcome).unwrap();
        assert_eq!(
            created,
            vec!["dst/a.go".to_string(), "dst/tree".to_string()]
        );
        assert!(dir.join("dst/tree/sub/x.go").is_file());
        let again = wb
            .transfer_entries(&[dir.join("a.go")], "dst", TransferMode::Copy)
            .unwrap();
        assert_eq!(again, vec!["dst/a_copy.go".to_string()]);

        // Copying a directory into itself is refused before any disk work.
        let err = wb
            .plan_transfer(&[dir.join("tree")], "tree/sub", TransferMode::Copy)
            .unwrap()
            .run();
        assert!(err.done.is_empty() && err.first_error.is_some());

        // Moving an open file remaps its tab.
        wb.open_file("a.go", None).unwrap();
        fs::create_dir_all(dir.join("moved")).unwrap();
        let job = wb
            .plan_transfer(&[dir.join("a.go")], "moved", TransferMode::Move)
            .unwrap();
        let outcome = std::thread::spawn(move || job.run()).join().unwrap();
        assert_eq!(
            wb.finish_transfer(outcome).unwrap(),
            vec!["moved/a.go".to_string()]
        );
        assert!(!dir.join("a.go").exists());
        assert!(wb.open_tabs.iter().any(|t| t.rel_path == "moved/a.go"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Paths spelled through a symlink (macOS `/var` -> `/private/var`, a symlinked home)
    /// still map to workspace-relative paths, including a path that no longer exists.
    #[cfg(unix)]
    #[test]
    fn rel_path_of_resolves_symlinked_spellings() {
        let base = std::env::temp_dir().join(format!("glcode-relpath-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("real/src")).unwrap();
        fs::write(base.join("real/src/a.go"), "package main\n").unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let db = WorkspaceStateDb::open_in_memory().unwrap();
        let wb = WorkbenchState::open_workspace_with_state_db_progress(
            &base.join("link"),
            db,
            |_| {},
            false,
        )
        .unwrap();
        let via_link = base.join("link/src/a.go");
        assert_eq!(wb.rel_path_of(&via_link).as_deref(), Some("src/a.go"));
        assert_eq!(
            wb.rel_path_of(&base.join("link/src/gone.go")).as_deref(),
            Some("src/gone.go")
        );
        assert_eq!(wb.rel_path_of(&base.join("elsewhere.go")), None);
        let _ = fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod line_edit_tests {
    use super::*;

    fn apply(old: &str, edits: &[TextEdit]) -> String {
        let mut text = old.to_string();
        for e in edits.iter().rev() {
            text.replace_range(e.start..e.end, &e.new_text);
        }
        text
    }

    #[test]
    fn formatter_output_becomes_edits_of_the_changed_lines() {
        let old = "fn  a() {}\nfn b() {\n    let y = 2;\n}\nfn  c() {}\n";
        let new = "fn a() {}\nfn b() {\n    let y = 2;\n}\nfn c() {}\n";
        let edits = line_edits(old, new);
        assert_eq!(
            edits,
            vec![
                TextEdit::new(0, 10, "fn a() {}"),
                TextEdit::new(37, 47, "fn c() {}"),
            ]
        );
        assert_eq!(apply(old, &edits), new);

        // Lines inserted and removed, and a file without a final line break.
        for (old, new) in [
            ("a\nb\n", "a\n\nb\n"),
            ("a\n\n\nb\n", "a\n\nb\n"),
            ("x\ny", "x\nz"),
            ("", "a\n"),
        ] {
            assert_eq!(apply(old, &line_edits(old, new)), new, "{old:?} -> {new:?}");
        }
        // CRLF lines that only differ in their line break are left alone; the editor writes
        // inserted lines with the file's line break.
        assert_eq!(
            line_edits("a\r\nb  \r\n", "a\nb\n"),
            vec![TextEdit::new(3, 6, "b")]
        );
        assert!(line_edits("a\r\nb\r\n", "a\nb\n").is_empty());
        // A formatter printing CRLF for an LF file does not bring CRLF into it.
        assert_eq!(
            line_edits("a  \nb\n", "a\r\nb\r\n"),
            vec![TextEdit::new(0, 3, "a")]
        );
        // A final line break added: one edit for the whole text.
        assert_eq!(
            line_edits("a\nb", "a\nb\n"),
            vec![TextEdit::new(0, 3, "a\nb\n")]
        );
    }
}
