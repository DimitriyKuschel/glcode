//! Native Linux/Wayland/X11 desktop GUI for GLCode (GTK3 + Cairo + Pango, `gui` feature).
//!
//! Built strictly on top of the backend-agnostic [`WorkbenchState`] (see ADR-0001 for the
//! GPUI renderer seam). Layout (clean-room, keyboard-first):
//! - Title bar toolbar: project switcher, VCS branch, Search Everywhere field, run
//!   configuration selector with Run, settings popover (theme, language, trust).
//! - Restricted-mode banner with a one-click "Trust Project" action.
//! - Left tool stripe: Project / Structure / Endpoints / TODO (top) and Terminal / Run /
//!   Problems / Git / Database / Services (bottom); click toggles the tool window.
//! - Center: closable editor tabs, breadcrumbs and the Pango-rendered code editor.
//! - Bottom dock with live PTY terminal, run output, problems, Git, SQL console, services.
//! - Status bar: branch, messages, caret position (click → Go to Line), language, indent, perf.
//! - Search Everywhere overlay (Double Shift, Ctrl+Shift+N/A, Ctrl+N) and Find in Files
//!   (Ctrl+Shift+F).
//! - Project view context menu with file operations (see `project_menu`) and drag and drop
//!   (see `project_dnd`).

mod agent_chat;
mod agents_panel;
mod ai_review_dialog;
mod assets;
mod bg;
mod completion;
mod db_dialogs;
mod db_panel;
mod docker_panel;
mod editor;
mod editor_find;
mod editor_menu;
mod er_diagram;
mod find;
mod git_branch_popup;
mod git_dialogs;
mod git_graph;
mod git_gutter_popup;
mod git_panel;
mod icon_cache;
mod integrations_panel;
mod keymap_dialog;
mod loading;
mod markdown_view;
mod panels;
mod plugins_dialog;
mod popups;
mod project_dnd;
mod project_menu;
mod prompt;
mod refactor_preview;
mod refactor_ui;
mod run_config_dialog;
mod scroll;
mod search;
mod settings_dialog;
mod style;
mod tab_groups;
mod team_window;
mod terminal;
mod welcome;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gtk::prelude::*;

use glcode_common::startup;
use glcode_core::keymaps::KeymapPreset;
use glcode_core::l10n::{Locale, Localizer};
use glcode_core::security::{current_process_memory, format_duration_ms, format_memory_kb};
use glcode_core::settings::ToolWindowSettings;
use glcode_core::state::ProjectTrustState;
use glcode_core::themes::{builtin_themes, find_theme};
use glcode_core::web_server::{self, StaticServer};
use glcode_editor::MarkdownViewMode;
use glcode_index::refactor::RefactorActionId;
use glcode_index::scanner::ScanConfig;
use glcode_index::search::SearchScope;
use glcode_index::watcher::{WatchDelta, WorkspaceWatcher};

use crate::code_sense::{self, GotoResult};
use crate::icons::IconId;
use crate::layout::SplitOrientation;
use crate::workbench::WorkbenchState;

pub use assets::svg_icons_supported;
use assets::{icon_image, set_icon};
use style::{add_class, file_type_color, load_theme_css, set_class, theme_css, Rgb};

// ----------------------------------------------------------------------------------------
// Public entry points
// ----------------------------------------------------------------------------------------

/// Launches either the GLCode Welcome Screen (when `initial_dir` is `None`) to choose
/// a recent project or browse a folder via native file picker, or opens the IDE directly.
pub fn launch_welcome_or_ide(initial_dir: Option<&Path>) -> Result<(), String> {
    // Open the project on a worker thread first: loading overlaps GTK start-up, the theme and
    // window construction instead of waiting for them.
    let early_load = initial_dir.map(loading::start_loading);
    icon_cache::prefetch();
    glib::set_prgname(Some("glcode"));
    glib::set_application_name("GLCode");
    gtk::init().map_err(|e| format!("failed to initialize GTK3 desktop GUI: {e}"))?;
    startup::mark("gtk init");
    if early_load.is_none() {
        // The welcome screen is the first window: it needs the icon now. When a project is
        // opened directly, the icon is installed after the IDE's first frame instead.
        assets::install_app_icon();
    }

    let css_provider = gtk::CssProvider::new();
    css_provider.connect_parsing_error(|_, section, err| {
        if std::env::var_os("GLCODE_CSS_DEBUG").is_some() {
            eprintln!("glcode css: line {}: {err}", section.start_line() + 1);
        }
    });
    let base_settings = crate::workbench::startup_settings(initial_dir);
    let theme = find_theme(&base_settings.theme);
    startup::mark("settings + theme lookup");
    let applied_css = theme_css(&theme, &base_settings);
    load_theme_css(&css_provider, theme.appearance, &applied_css);
    assets::set_ui_scale(style::ui_scale(&base_settings));
    if let Some(screen) = gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &css_provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    startup::mark("theme css");
    let mut l10n = Localizer::new(Locale::parse(&base_settings.locale));
    let pending = match early_load {
        Some(p) => p,
        None => match welcome::run_welcome_screen(&mut l10n, &theme) {
            Some(dir) => loading::start_loading(&dir),
            None => return Ok(()),
        },
    };

    run_ide_window(pending, css_provider, applied_css, &l10n)
}

/// Builds and measures an unshown window with a header bar and window buttons, so the icon
/// theme, fonts and CSS cascade are loaded before the real window is built (~40 ms that would
/// otherwise sit on the critical path after the workspace has loaded).
fn warm_up_gtk() {
    let win = gtk::Window::new(gtk::WindowType::Toplevel);
    let header = gtk::HeaderBar::new();
    header.set_show_close_button(true);
    header.pack_start(&gtk::Button::with_label("Ag"));
    header.pack_end(&gtk::MenuButton::new());
    win.set_titlebar(Some(&header));
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.pack_start(&gtk::Label::new(Some("Ag")), false, false, 0);
    body.pack_start(&gtk::Entry::new(), false, false, 0);
    let tree = gtk::TreeView::new();
    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.add(&tree);
    body.pack_start(&scroll, true, true, 0);
    win.add(&body);
    header.show_all();
    body.show_all();
    let _ = header.preferred_size();
    let _ = body.preferred_size();
    unsafe {
        win.destroy();
    }
}

/// A popover shown once and destroyed when it closes.
///
/// GTK keeps a closed popover (its widgets and every closure connected to them, each holding
/// an `Rc<App>`) alive for as long as the widget it points at. Context actions, Refactor
/// This, the branch popup, gutter diffs and the SQL popups created a fresh popover on every
/// use and never destroyed it, so they piled up for the whole session. Destruction waits for
/// an idle moment so the handler that closed the popover can finish with its widgets.
pub(crate) fn one_shot_popover(relative_to: &impl IsA<gtk::Widget>) -> gtk::Popover {
    let pop = gtk::Popover::new(Some(relative_to));
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || unsafe { p.destroy() });
    });
    pop
}

/// `GLCODE_STARTUP_PROBE=1` (set by `glcode gui --startup-probe <dir>`): quit right after the
/// first frame and print the time since process start. Used by `glcode bench --check-budgets`.
pub(crate) fn startup_probe_requested() -> bool {
    std::env::var_os("GLCODE_STARTUP_PROBE").is_some()
}

/// Resolves the path to the GLCode executable even if the binary was replaced on disk while
/// the current process was running (on Linux `/proc/self/exe` gains a `" (deleted)"` suffix
/// after `cargo build` or a package update, which would otherwise fail with `ENOENT`).
pub(crate) fn current_executable_path() -> Result<PathBuf, std::io::Error> {
    let raw = std::env::current_exe()?;
    Ok(resolve_live_executable(raw))
}

fn resolve_live_executable(raw: PathBuf) -> PathBuf {
    if raw.is_file() {
        return raw;
    }
    if let Some(stripped) = raw.to_string_lossy().strip_suffix(" (deleted)") {
        let candidate = PathBuf::from(stripped);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(arg0) = std::env::args_os().next() {
        let candidate = PathBuf::from(arg0);
        if candidate.is_file() {
            return std::fs::canonicalize(&candidate).unwrap_or(candidate);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let proc_exe = PathBuf::from("/proc/self/exe");
        if proc_exe.exists() {
            return proc_exe;
        }
    }
    raw
}

/// Launches the native GLCode desktop IDE window directly for `workspace_root`.
pub fn launch_desktop_ide(workspace_root: &Path) -> Result<(), String> {
    launch_welcome_or_ide(Some(workspace_root))
}

pub(crate) fn pick_folder_dialog(parent: &gtk::Window) -> Option<PathBuf> {
    let dialog = gtk::FileChooserDialog::with_buttons(
        Some("Open Project Folder — GLCode"),
        Some(parent),
        gtk::FileChooserAction::SelectFolder,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Open", gtk::ResponseType::Accept),
        ],
    );
    if let Ok(cwd) = std::env::current_dir() {
        let _ = dialog.set_current_folder(cwd);
    }
    let resp = dialog.run();
    let chosen = if resp == gtk::ResponseType::Accept {
        dialog.filename()
    } else {
        None
    };
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    chosen
}

// ----------------------------------------------------------------------------------------
// Tool windows
// ----------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeftTool {
    Project,
    Bookmarks,
    Structure,
    Endpoints,
    Todo,
}

impl LeftTool {
    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.id() == id)
    }

    const ALL: [LeftTool; 5] = [
        Self::Project,
        Self::Bookmarks,
        Self::Structure,
        Self::Endpoints,
        Self::Todo,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Bookmarks => "bookmarks",
            Self::Structure => "structure",
            Self::Endpoints => "endpoints",
            Self::Todo => "todo",
        }
    }
    fn icon(self) -> IconId {
        match self {
            Self::Project => IconId::Folder,
            Self::Bookmarks => IconId::Bookmark,
            Self::Structure => IconId::Layers,
            Self::Endpoints => IconId::Globe,
            Self::Todo => IconId::CheckCircle,
        }
    }
    fn label_key(self) -> &'static str {
        match self {
            Self::Project => "panel-project",
            Self::Bookmarks => "panel-bookmarks",
            Self::Structure => "panel-structure",
            Self::Endpoints => "panel-endpoints",
            Self::Todo => "panel-todo",
        }
    }
    fn action_id(self) -> &'static str {
        match self {
            Self::Project => "glcode.toggleProjectTree",
            Self::Bookmarks => "glcode.toggleBookmarks",
            Self::Structure => "glcode.toggleStructure",
            Self::Endpoints => "glcode.toggleEndpoints",
            Self::Todo => "glcode.toggleTodo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BottomTool {
    Terminal,
    Run,
    Problems,
    Usages,
    Git,
    Commit,
    Database,
    Docker,
    Agents,
    Integrations,
    Services,
}

/// Width the right panel opens with, in px; the user can drag its edge.
const RIGHT_PANEL_WIDTH: i32 = 400;
/// Drag-and-drop target of a tool window's stripe button; private, so no text widget takes it.
const TOOL_WINDOW_DND: &str = "application/x-glcode-tool-window";
/// The same for the left group's buttons, which only change their order.
const LEFT_TOOL_WINDOW_DND: &str = "application/x-glcode-left-tool-window";

thread_local! {
    static ACTIVE_TOOL_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

/// The left group's tools in stripe order: those `ids` names first, then the rest in their
/// default order; unknown and repeated ids are dropped.
fn left_tool_order(ids: &[String]) -> Vec<LeftTool> {
    let mut order = Vec::new();
    for tool in ids.iter().filter_map(|id| LeftTool::from_id(id)) {
        if !order.contains(&tool) {
            order.push(tool);
        }
    }
    let rest: Vec<LeftTool> = LeftTool::ALL
        .into_iter()
        .filter(|tool| !order.contains(tool))
        .collect();
    order.extend(rest);
    order
}

/// Where a drop at `y` (in `stripe`'s coordinates) goes among the stripe's buttons: before the
/// first one whose middle is below it.
fn stripe_drop_index(stripe: &gtk::Box, y: i32) -> usize {
    let top = stripe.allocation().y();
    stripe
        .children()
        .iter()
        .filter(|child| child.is_visible())
        .take_while(|child| {
            let a = child.allocation();
            a.y() - top + a.height() / 2 < y
        })
        .count()
}

/// The bottom group's tools in stripe order, split into the bottom and the right panel by
/// `tool_windows`: unknown and repeated ids are dropped, and tools it names nowhere follow in
/// the bottom panel in their default order.
fn tool_window_layout(tool_windows: &ToolWindowSettings) -> (Vec<BottomTool>, Vec<BottomTool>) {
    let mut seen = std::collections::HashSet::new();
    let mut take = |ids: &[String]| -> Vec<BottomTool> {
        ids.iter()
            .filter_map(|id| BottomTool::from_id(id))
            .filter(|tool| seen.insert(*tool))
            .collect()
    };
    let right = take(&tool_windows.right);
    let mut bottom = take(&tool_windows.bottom);
    let rest: Vec<BottomTool> = BottomTool::ALL
        .into_iter()
        .filter(|tool| !right.contains(tool) && !bottom.contains(tool))
        .collect();
    bottom.extend(rest);
    (bottom, right)
}

impl BottomTool {
    /// Whether its panel's header has a refresh button ([`App::refresh_tool`]).
    fn refreshable(self) -> bool {
        matches!(
            self,
            Self::Git
                | Self::Commit
                | Self::Docker
                | Self::Agents
                | Self::Integrations
                | Self::Services
        )
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.id() == id)
    }

    const ALL: [BottomTool; 11] = [
        Self::Terminal,
        Self::Run,
        Self::Problems,
        Self::Usages,
        Self::Git,
        Self::Commit,
        Self::Database,
        Self::Docker,
        Self::Agents,
        Self::Integrations,
        Self::Services,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Run => "run",
            Self::Problems => "problems",
            Self::Usages => "usages",
            Self::Git => "git",
            Self::Commit => "commit",
            Self::Database => "database",
            Self::Docker => "docker",
            Self::Agents => "agents",
            Self::Integrations => "integrations",
            Self::Services => "services",
        }
    }
    fn icon(self) -> IconId {
        match self {
            Self::Terminal => IconId::Terminal,
            Self::Run => IconId::Play,
            Self::Problems => IconId::AlertTriangle,
            Self::Usages => IconId::ListTree,
            Self::Git => IconId::GitBranch,
            Self::Commit => IconId::GitCommit,
            Self::Database => IconId::Database,
            Self::Docker => IconId::Container,
            Self::Agents => IconId::Sparkles,
            Self::Integrations => IconId::Cloud,
            Self::Services => IconId::Cluster,
        }
    }
    fn label_key(self) -> &'static str {
        match self {
            Self::Terminal => "panel-terminal",
            Self::Run => "panel-run",
            Self::Problems => "panel-problems",
            Self::Usages => "panel-usages",
            Self::Git => "panel-git",
            Self::Commit => "panel-commit",
            Self::Database => "panel-database",
            Self::Docker => "panel-docker",
            Self::Agents => "panel-agents",
            Self::Integrations => "panel-integrations",
            Self::Services => "panel-services",
        }
    }
    fn action_id(self) -> &'static str {
        match self {
            Self::Terminal => "glcode.toggleTerminal",
            Self::Run => "glcode.toggleRun",
            Self::Problems => "glcode.toggleProblems",
            Self::Usages => "glcode.findUsages",
            Self::Git => "glcode.toggleGit",
            Self::Commit => "glcode.gitCommit",
            Self::Database => "glcode.toggleDatabase",
            Self::Docker => "glcode.toggleDocker",
            Self::Agents => "glcode.toggleAgents",
            Self::Integrations => "glcode.toggleGitLab",
            Self::Services => "glcode.toggleServices",
        }
    }
}

/// Color role used to re-tint icons when the theme changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tint {
    Muted,
    Accent,
    Success,
    Warning,
    Error,
}

// ----------------------------------------------------------------------------------------
// Application state + widget handles
// ----------------------------------------------------------------------------------------

pub(crate) struct Chrome {
    project_label: gtk::Label,
    project_btn: gtk::MenuButton,
    project_list: gtk::ListBox,
    project_recent_title: gtk::Label,
    project_rename_btn: gtk::Button,
    project_rename_label: gtk::Label,
    project_open_btn: gtk::Button,
    project_open_label: gtk::Label,
    project_open_new_btn: gtk::Button,
    project_open_new_label: gtk::Label,
    project_open_new_kbd: gtk::Label,
    branch_btn: gtk::Button,
    branch_label: gtk::Label,
    nav_back_btn: gtk::Button,
    nav_fwd_btn: gtk::Button,
    search_btn: gtk::Button,
    search_label: gtk::Label,
    search_kbd: gtk::Label,
    build_btn: gtk::Button,
    run_cfg_btn: gtk::MenuButton,
    run_cfg_label: gtk::Label,
    run_cfg_pop_box: gtk::Box,
    run_btn: gtk::Button,
    stop_btn: gtk::Button,
    run_edit_btn: gtk::Button,
    minimap_btn: gtk::Button,
    split_btn: gtk::MenuButton,
    split_v_btn: gtk::Button,
    split_v_label: gtk::Label,
    split_v_kbd: gtk::Label,
    split_h_btn: gtk::Button,
    split_h_label: gtk::Label,
    split_h_kbd: gtk::Label,
    split_swap_btn: gtk::Button,
    split_swap_label: gtk::Label,
    split_unsplit_btn: gtk::Button,
    split_unsplit_label: gtk::Label,
    split_unsplit_kbd: gtk::Label,
    settings_btn: gtk::MenuButton,
    plugins_header_btn: gtk::Button,
    theme_title: gtk::Label,
    theme_list: gtk::ListBox,
    theme_checks: Vec<(String, gtk::Image)>,
    lang_title: gtk::Label,
    lang_buttons: Vec<(Locale, gtk::Button)>,
    keymap_title: gtk::Label,
    keymap_jb: gtk::Button,
    keymap_vsc: gtk::Button,
    keymap_configure_btn: gtk::Button,
    keymap_configure_label: gtk::Label,
    keymap_configure_kbd: gtk::Label,
    plugins_btn: gtk::Button,
    text_settings_btn: gtk::Button,
    text_settings_label: gtk::Label,
    text_settings_kbd: gtk::Label,
    plugins_label: gtk::Label,
    plugins_count_lbl: gtk::Label,
    auto_save_check: gtk::CheckButton,
    minimap_check: gtk::CheckButton,
    settings_trust: gtk::Button,

    banner: gtk::Revealer,
    banner_label: gtk::Label,
    banner_trust: gtk::Button,
    banner_close: gtk::Button,

    stripe_left: Vec<(LeftTool, gtk::Button)>,
    stripe_top_box: gtk::Box,
    stripe_bottom: Vec<(BottomTool, gtk::Button)>,
    stripe_bottom_box: gtk::Box,
    right_stripe: gtk::Box,
    right_stripe_box: gtk::Box,
    right_panel: gtk::Box,
    right_stack: gtk::Stack,
    right_title: gtk::Label,
    right_hide: gtk::Button,
    right_refresh: gtk::Button,
    right_paned: gtk::Paned,

    center_paned: gtk::Paned,
    editor_split_paned: gtk::Paned,
    left_panel: gtk::Box,
    left_title: gtk::Label,
    left_actions: gtk::Box,
    left_new: gtk::Button,
    left_refresh: gtk::Button,
    left_locate: gtk::Button,
    left_collapse: gtk::Button,
    left_stack: gtk::Stack,
    left_hide: gtk::Button,

    tab_scroll: gtk::ScrolledWindow,
    tab_strip: gtk::Box,
    breadcrumbs_wrap: gtk::Box,
    breadcrumbs: gtk::Box,

    bottom_panel: gtk::Box,
    bottom_tabs: Vec<(BottomTool, gtk::Button, gtk::Label, gtk::Label)>,
    bottom_tabs_box: gtk::Box,
    bottom_stack: gtk::Stack,
    bottom_refresh: gtk::Button,
    bottom_hide: gtk::Button,

    status_branch_btn: gtk::Button,
    status_branch_label: gtk::Label,
    status_msg: gtk::Label,
    status_lsp_btn: gtk::Button,
    status_lsp_label: gtk::Label,
    status_trust: gtk::Button,
    status_trust_label: gtk::Label,
    status_pos_btn: gtk::MenuButton,
    status_pos_label: gtk::Label,
    goto_entry: gtk::Entry,
    status_lang: gtk::Label,
    status_indent: gtk::Label,
    status_load_revealer: gtk::Revealer,
    status_load_btn: gtk::Button,
    status_load_label: gtk::Label,
    status_mem_btn: gtk::MenuButton,
    status_mem_label: gtk::Label,
    mem_pop_title: gtk::Label,
    mem_lbl_rss: gtk::Label,
    mem_pop_rss: gtk::Label,
    mem_lbl_peak: gtk::Label,
    mem_pop_peak: gtk::Label,
    mem_lbl_virt: gtk::Label,
    mem_pop_virt: gtk::Label,
    mem_lbl_tabs: gtk::Label,
    mem_pop_tabs: gtk::Label,
    mem_lbl_index: gtk::Label,
    mem_pop_index: gtk::Label,
    mem_lbl_load: gtk::Label,
    mem_pop_load: gtk::Label,
    status_perf: gtk::Label,
}

enum WatchCmd {
    PollNow,
    /// A native file-system notification arrived (polled after a short debounce).
    FsEvent,
    /// The IDE saved these files (workspace-relative): take their new stamps, so the save is
    /// not reported as an external change. Unlike a resync this leaves changes others made
    /// meanwhile to be reported, and costs a `stat` per file instead of another tree walk.
    Saved(Vec<String>),
    Resync(ScanConfig),
    SwitchRoot(Box<WorkspaceWatcher>, ScanConfig),
    Stop,
}

/// Dedicated background thread running stat-only `WorkspaceWatcher` scans off the GTK main loop.
///
/// The scan runs when the OS reports a change (inotify / FSEvents via `notify`, debounced) —
/// not every 750 ms over the whole tree. Only tracked, non-ignored directories are watched,
/// non-recursively, so `target/` or `node_modules/` cost no watches. A slow safety poll covers
/// missed events (e.g. when the system's watch limit is reached).
struct FsWatchWorker {
    cmd_tx: mpsc::Sender<WatchCmd>,
    delta_rx: mpsc::Receiver<WatchDelta>,
    /// Number of tree scans run so far (regression guard against rescan loops).
    #[cfg_attr(not(test), allow(dead_code))]
    scans: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Whether the worker got native notifications; without them (no inotify instance left) it
    /// scans every 750 ms.
    #[cfg_attr(not(test), allow(dead_code))]
    native: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

const FS_EVENT_DEBOUNCE: Duration = Duration::from_millis(150);

/// Whether a native notification can change what the stat scan sees. Reads are not changes:
/// inotify reports `IN_OPEN` for every file *and every watched directory* that is opened, so
/// counting them made each scan (which opens all watched directories) schedule the next one —
/// an endless rescan loop — and any reader (language servers, git, the indexer, an agent in
/// the terminal) kept the tree being re-walked.
fn fs_event_changes_tree(kind: &notify::EventKind) -> bool {
    use notify::event::{EventKind, MetadataKind, ModifyKind};
    match kind {
        EventKind::Access(_) | EventKind::Other => false,
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => false,
        EventKind::Any | EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) => true,
    }
}
const FS_SAFETY_POLL: Duration = Duration::from_secs(30);

impl FsWatchWorker {
    fn spawn(seed: WorkspaceWatcher, cfg: ScanConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WatchCmd>();
        let (delta_tx, delta_rx) = mpsc::channel::<WatchDelta>();
        let event_tx = cmd_tx.clone();
        let scans = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let scans_worker = std::sync::Arc::clone(&scans);
        let native = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let native_worker = std::sync::Arc::clone(&native);
        let _ = thread::Builder::new()
            .name("glcode-fs-watcher".into())
            .spawn(move || {
                use notify::Watcher;
                let mut notifier =
                    notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                        if res.is_ok_and(|ev| fs_event_changes_tree(&ev.kind)) {
                            let _ = event_tx.send(WatchCmd::FsEvent);
                        }
                    })
                    .ok();
                native_worker.store(notifier.is_some(), std::sync::atomic::Ordering::Relaxed);
                let mut watched: std::collections::HashSet<PathBuf> = Default::default();
                let mut sync_watches =
                    |notifier: &mut Option<notify::RecommendedWatcher>, w: &WorkspaceWatcher| {
                        let Some(n) = notifier.as_mut() else { return };
                        let wanted: std::collections::HashSet<PathBuf> =
                            w.watch_dirs().into_iter().collect();
                        for gone in watched.difference(&wanted) {
                            let _ = n.unwatch(gone);
                        }
                        for dir in wanted.difference(&watched) {
                            let _ = n.watch(dir, notify::RecursiveMode::NonRecursive);
                        }
                        watched = wanted;
                    };

                let mut active_cfg = cfg;
                let mut watcher = seed;
                sync_watches(&mut notifier, &watcher);
                let mut pending_since: Option<Instant> = None;
                loop {
                    let timeout = match pending_since {
                        Some(t) => FS_EVENT_DEBOUNCE.saturating_sub(t.elapsed()),
                        None if notifier.is_some() => FS_SAFETY_POLL,
                        None => Duration::from_millis(750),
                    };
                    let mut resync = None;
                    let poll = match cmd_rx.recv_timeout(timeout) {
                        Ok(WatchCmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Ok(WatchCmd::SwitchRoot(seed, new_cfg)) => {
                            active_cfg = new_cfg;
                            watcher = *seed;
                            sync_watches(&mut notifier, &watcher);
                            // Catch changes made between the baseline walk and now (native
                            // watches only exist from this point on).
                            pending_since = Some(Instant::now());
                            false
                        }
                        Ok(WatchCmd::Saved(paths)) => {
                            // Only files the scan tracks: an ignored or excluded file added
                            // here would be reported deleted by the next scan. A new file is
                            // left to that scan as well.
                            for rel in &paths {
                                if watcher.tracks_file(rel) {
                                    watcher.record_file(rel);
                                }
                            }
                            false
                        }
                        Ok(WatchCmd::Resync(new_cfg)) => {
                            resync = Some(new_cfg);
                            // A change seen but not scanned yet is reported first: the new
                            // baseline would contain it, and it would never be reported.
                            pending_since.is_some()
                        }
                        Ok(WatchCmd::FsEvent) => {
                            pending_since.get_or_insert_with(Instant::now);
                            false
                        }
                        Ok(WatchCmd::PollNow) => true,
                        Err(mpsc::RecvTimeoutError::Timeout) => true,
                    };
                    if poll {
                        pending_since = None;
                        scans_worker.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let delta = watcher.poll_now(&active_cfg);
                        if !delta.is_empty() {
                            // New or removed directories change what has to be watched.
                            sync_watches(&mut notifier, &watcher);
                            if delta_tx.send(delta).is_err() {
                                break;
                            }
                        }
                    }
                    // The scan above already took a new baseline with the same rules (an
                    // unseeded watcher does not scan: it still needs the resync).
                    if let Some(new_cfg) =
                        resync.filter(|cfg| !(poll && watcher.is_seeded() && *cfg == active_cfg))
                    {
                        active_cfg = new_cfg;
                        watcher.resync(&active_cfg);
                        sync_watches(&mut notifier, &watcher);
                    }
                }
            });
        Self {
            cmd_tx,
            delta_rx,
            scans,
            native,
        }
    }

    #[cfg(test)]
    fn scan_count(&self) -> u64 {
        self.scans.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    fn has_native_notifications(&self) -> bool {
        self.native.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn poll_now(&self) {
        let _ = self.cmd_tx.send(WatchCmd::PollNow);
    }

    fn resync(&self, cfg: ScanConfig) {
        let _ = self.cmd_tx.send(WatchCmd::Resync(cfg));
    }

    fn saved(&self, paths: Vec<String>) {
        if !paths.is_empty() {
            let _ = self.cmd_tx.send(WatchCmd::Saved(paths));
        }
    }

    fn switch_root(&self, seed: WorkspaceWatcher, cfg: ScanConfig) {
        let _ = self.cmd_tx.send(WatchCmd::SwitchRoot(Box::new(seed), cfg));
    }

    fn stop(&self) {
        let _ = self.cmd_tx.send(WatchCmd::Stop);
    }

    /// Drains and coalesces all pending deltas produced by the background watcher thread.
    fn drain_merged(&self) -> Option<WatchDelta> {
        let mut merged: Option<WatchDelta> = None;
        while let Ok(delta) = self.delta_rx.try_recv() {
            match merged.as_mut() {
                Some(acc) => acc.merge(delta),
                None => merged = Some(delta),
            }
        }
        merged.filter(|d| !d.is_empty())
    }
}

impl Drop for FsWatchWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) struct App {
    pub state: RefCell<WorkbenchState>,
    css: gtk::CssProvider,
    /// The stylesheet `css` holds, from [`theme_css`].
    css_text: RefCell<String>,
    window: gtk::Window,
    chrome: Chrome,
    pub panels: panels::Panels,
    pub editor: editor::EditorView,
    pub markdown: markdown_view::MarkdownView,
    pub code_sense: completion::CodeSensePopups,
    pub editor_find: editor_find::EditorFindBar,
    pub terminal: terminal::TerminalView,
    pub search: search::SearchPopup,
    pub find: find::FindPopup,
    pub prompt: prompt::PromptPopup,
    pub dnd: project_dnd::DndState,
    pub run_proc: run_config_dialog::RunProcessState,
    fs_watch: FsWatchWorker,
    icons: RefCell<Vec<(gtk::Image, IconId, Tint, i32)>>,
    left_tool: Cell<LeftTool>,
    bottom_tool: Cell<BottomTool>,
    /// The tool the right panel shows.
    right_tool: Cell<Option<BottomTool>>,
    /// The bottom group's tools in stripe order: in the bottom panel, and in the right panel.
    tool_layout: RefCell<(Vec<BottomTool>, Vec<BottomTool>)>,
    tabs_signature: RefCell<String>,
    structure_pending: Cell<bool>,
    banner_dismissed: Cell<bool>,
    auto_save_gen: Cell<u64>,
    auto_save_syncing: Cell<bool>,
    minimap_syncing: Cell<bool>,
    load_badge_gen: Cell<u64>,
    /// Part of a Ctrl+wheel notch not yet turned into a font size step (touchpads send fractions).
    font_zoom_wheel: Cell<f64>,
    /// The built-in web server for Open In → Browser, with the port setting it started with.
    /// It starts on first use ([`App::preview_url`]).
    web_server: RefCell<Option<(u16, StaticServer)>>,
}

fn icon_button(
    icon: IconId,
    size: i32,
    tint: Tint,
    reg: &mut Vec<(gtk::Image, IconId, Tint, i32)>,
) -> gtk::Button {
    let btn = gtk::Button::new();
    let img = gtk::Image::new();
    btn.add(&img);
    add_class(&btn, "glc-icon");
    btn.set_relief(gtk::ReliefStyle::None);
    btn.set_valign(gtk::Align::Center);
    reg.push((img, icon, tint, size));
    btn
}

fn icon_label_box(
    icon: IconId,
    size: i32,
    tint: Tint,
    reg: &mut Vec<(gtk::Image, IconId, Tint, i32)>,
) -> (gtk::Box, gtk::Label) {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let img = gtk::Image::new();
    let lbl = gtk::Label::new(None);
    b.pack_start(&img, false, false, 0);
    b.pack_start(&lbl, false, false, 0);
    reg.push((img, icon, tint, size));
    (b, lbl)
}

fn run_ide_window(
    pending: loading::PendingLoad,
    css: gtk::CssProvider,
    applied_css: String,
    initial_l10n: &Localizer,
) -> Result<(), String> {
    // While the loader thread works, pay GTK's one-time costs (icon theme for the window
    // buttons, header-bar styling) on the otherwise idle main thread.
    warm_up_gtk();
    startup::mark("gtk warm-up");
    let wb = loading::finish_loading(pending, initial_l10n, None)?;
    startup::mark("workspace loaded (main thread)");
    // The project may override the theme or the interface font; re-parsing an identical
    // stylesheet costs ~40 ms.
    let css_text = theme_css(&wb.theme, &wb.settings);
    if css_text != applied_css {
        load_theme_css(&css, wb.theme.appearance, &css_text);
        startup::mark("theme css (workspace)");
    }
    assets::set_ui_scale(style::ui_scale(&wb.settings));

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("{} — GLCode", wb.detection.name));
    window.set_default_size(1440, 900);

    let mut reg: Vec<(gtk::Image, IconId, Tint, i32)> = Vec::new();

    // ==================================================================================
    // Title bar toolbar
    // ==================================================================================
    let header = gtk::HeaderBar::new();
    header.set_show_close_button(true);
    header.set_has_subtitle(false);
    window.set_titlebar(Some(&header));

    let logo = assets::app_logo_image(26, window.scale_factor());
    logo.set_valign(gtk::Align::Center);
    logo.set_margin_start(4);
    logo.set_tooltip_text(Some("GLCode"));
    header.pack_start(&logo);

    // Project switcher (popover with recent projects + Open Folder…)
    let project_btn = gtk::MenuButton::new();
    add_class(&project_btn, "glc-header-widget");
    project_btn.set_relief(gtk::ReliefStyle::None);
    let project_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let project_label = gtk::Label::new(None);
    project_box.pack_start(&project_label, false, false, 0);
    let chevron = gtk::Image::new();
    reg.push((chevron.clone(), IconId::ChevronDown, Tint::Muted, 14));
    project_box.pack_start(&chevron, false, false, 0);
    project_btn.add(&project_box);
    let project_pop = gtk::Popover::new(Some(&project_btn));
    let project_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    project_pop_box.set_size_request(340, -1);
    let project_recent_title = gtk::Label::new(None);
    add_class(&project_recent_title, "glc-section-title");
    project_recent_title.set_halign(gtk::Align::Start);
    project_recent_title.set_margin_start(8);
    project_recent_title.set_margin_top(4);
    let project_list = gtk::ListBox::new();
    project_list.set_activate_on_single_click(true);
    let project_rename_btn = gtk::Button::new();
    let (rename_box, project_rename_label) =
        icon_label_box(IconId::Pencil, 15, Tint::Muted, &mut reg);
    project_rename_btn.add(&rename_box);
    let project_open_btn = gtk::Button::new();
    let (open_box, project_open_label) = icon_label_box(IconId::Folder, 16, Tint::Accent, &mut reg);
    project_open_btn.add(&open_box);
    let project_open_new_btn = gtk::Button::new();
    let (open_new_box, project_open_new_label) =
        icon_label_box(IconId::ExternalLink, 15, Tint::Muted, &mut reg);
    let project_open_new_kbd = gtk::Label::new(None);
    add_class(&project_open_new_kbd, "glc-kbd");
    open_new_box.pack_end(&project_open_new_kbd, false, false, 0);
    project_open_new_btn.add(&open_new_box);
    project_pop_box.pack_start(&project_recent_title, false, false, 0);
    project_pop_box.pack_start(&project_list, false, false, 0);
    project_pop_box.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        2,
    );
    project_pop_box.pack_start(&project_rename_btn, false, false, 0);
    project_pop_box.pack_start(&project_open_btn, false, false, 0);
    project_pop_box.pack_start(&project_open_new_btn, false, false, 0);
    project_pop_box.show_all();
    project_pop.add(&project_pop_box);
    project_btn.set_popover(Some(&project_pop));
    header.pack_start(&project_btn);

    // VCS branch widget (header toolbar button with chevron → opens Branch Switcher popover)
    let branch_btn = gtk::Button::new();
    add_class(&branch_btn, "glc-header-widget");
    let (branch_box, branch_label) = icon_label_box(IconId::GitBranch, 16, Tint::Muted, &mut reg);
    let branch_chev = gtk::Image::new();
    reg.push((branch_chev.clone(), IconId::ChevronDown, Tint::Muted, 13));
    branch_box.pack_start(&branch_chev, false, false, 0);
    branch_btn.add(&branch_box);
    header.pack_start(&branch_btn);

    // Back / Forward navigation buttons (Ctrl+Alt+Left / Ctrl+Alt+Right)
    let nav_back_btn = icon_button(IconId::ArrowLeft, 15, Tint::Muted, &mut reg);
    let nav_fwd_btn = icon_button(IconId::ArrowRight, 15, Tint::Muted, &mut reg);
    header.pack_start(&nav_back_btn);
    header.pack_start(&nav_fwd_btn);

    // Search Everywhere pseudo-field in the center
    let search_btn = gtk::Button::new();
    add_class(&search_btn, "glc-search-field");
    let search_inner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search_img = gtk::Image::new();
    reg.push((search_img.clone(), IconId::Search, Tint::Muted, 15));
    let search_label = gtk::Label::new(None);
    search_label.set_halign(gtk::Align::Start);
    let search_kbd = gtk::Label::new(Some("⇧⇧"));
    add_class(&search_kbd, "glc-kbd");
    search_inner.pack_start(&search_img, false, false, 0);
    search_inner.pack_start(&search_label, true, true, 0);
    search_inner.pack_end(&search_kbd, false, false, 0);
    search_btn.add(&search_inner);
    header.set_custom_title(Some(&search_btn));

    // Right side: settings, run, run configuration selector (pack_end = right to left)
    let settings_btn = gtk::MenuButton::new();
    add_class(&settings_btn, "glc-icon");
    settings_btn.set_relief(gtk::ReliefStyle::None);
    let settings_img = gtk::Image::new();
    reg.push((settings_img.clone(), IconId::Settings, Tint::Muted, 16));
    settings_btn.add(&settings_img);
    header.pack_end(&settings_btn);

    let plugins_header_btn = icon_button(IconId::Puzzle, 16, Tint::Muted, &mut reg);
    plugins_header_btn.set_can_focus(false);
    header.pack_end(&plugins_header_btn);

    let split_btn = gtk::MenuButton::new();
    add_class(&split_btn, "glc-icon");
    split_btn.set_relief(gtk::ReliefStyle::None);
    split_btn.set_valign(gtk::Align::Center);
    let split_img = gtk::Image::new();
    reg.push((split_img.clone(), IconId::SplitVertical, Tint::Muted, 16));
    split_btn.add(&split_img);
    let split_pop = gtk::Popover::new(Some(&split_btn));
    let split_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    split_pop_box.set_size_request(255, -1);
    let mk_split_item = |icon: IconId, reg: &mut Vec<(gtk::Image, IconId, Tint, i32)>| {
        let btn = gtk::Button::new();
        btn.set_relief(gtk::ReliefStyle::None);
        let (h, lbl) = icon_label_box(icon, 15, Tint::Muted, reg);
        lbl.set_halign(gtk::Align::Start);
        let kbd = gtk::Label::new(None);
        add_class(&kbd, "glc-kbd");
        h.pack_end(&kbd, false, false, 0);
        btn.add(&h);
        (btn, lbl, kbd)
    };
    let (split_v_btn, split_v_label, split_v_kbd) = mk_split_item(IconId::SplitVertical, &mut reg);
    let (split_h_btn, split_h_label, split_h_kbd) =
        mk_split_item(IconId::SplitHorizontal, &mut reg);
    let split_swap_btn = gtk::Button::new();
    split_swap_btn.set_relief(gtk::ReliefStyle::None);
    let (swap_h, split_swap_label) = icon_label_box(IconId::Refresh, 15, Tint::Muted, &mut reg);
    split_swap_label.set_halign(gtk::Align::Start);
    split_swap_btn.add(&swap_h);
    let (split_unsplit_btn, split_unsplit_label, split_unsplit_kbd) =
        mk_split_item(IconId::Close, &mut reg);
    split_pop_box.pack_start(&split_v_btn, false, false, 0);
    split_pop_box.pack_start(&split_h_btn, false, false, 0);
    split_pop_box.pack_start(&split_swap_btn, false, false, 0);
    split_pop_box.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        2,
    );
    split_pop_box.pack_start(&split_unsplit_btn, false, false, 0);
    split_pop_box.show_all();
    split_pop.add(&split_pop_box);
    split_btn.set_popover(Some(&split_pop));
    header.pack_end(&split_btn);

    let minimap_btn = icon_button(IconId::Minimap, 16, Tint::Muted, &mut reg);
    minimap_btn.set_can_focus(false);
    header.pack_end(&minimap_btn);

    let run_edit_btn = icon_button(IconId::Sliders, 15, Tint::Muted, &mut reg);
    header.pack_end(&run_edit_btn);

    let stop_btn = icon_button(IconId::Stop, 15, Tint::Error, &mut reg);
    add_class(&stop_btn, "glc-stop");
    stop_btn.set_sensitive(false);
    header.pack_end(&stop_btn);

    let run_btn = icon_button(IconId::Play, 16, Tint::Success, &mut reg);
    add_class(&run_btn, "glc-run");
    header.pack_end(&run_btn);

    let run_cfg_btn = gtk::MenuButton::new();
    add_class(&run_cfg_btn, "glc-header-widget");
    add_class(&run_cfg_btn, "glc-run-combo");
    run_cfg_btn.set_relief(gtk::ReliefStyle::None);
    run_cfg_btn.set_valign(gtk::Align::Center);
    let run_cfg_inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let run_cfg_label = gtk::Label::new(None);
    run_cfg_label.set_ellipsize(pango::EllipsizeMode::End);
    run_cfg_label.set_max_width_chars(24);
    run_cfg_label.set_halign(gtk::Align::Start);
    let run_cfg_chev = gtk::Image::new();
    reg.push((run_cfg_chev.clone(), IconId::ChevronDown, Tint::Muted, 13));
    run_cfg_inner.pack_start(&run_cfg_label, true, true, 0);
    run_cfg_inner.pack_end(&run_cfg_chev, false, false, 0);
    run_cfg_btn.add(&run_cfg_inner);
    let run_cfg_pop = gtk::Popover::new(Some(&run_cfg_btn));
    let run_cfg_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    run_cfg_pop_box.set_size_request(300, -1);
    run_cfg_pop_box.set_margin_top(4);
    run_cfg_pop_box.set_margin_bottom(4);
    run_cfg_pop_box.set_margin_start(4);
    run_cfg_pop_box.set_margin_end(4);
    run_cfg_pop.add(&run_cfg_pop_box);
    run_cfg_btn.set_popover(Some(&run_cfg_pop));
    header.pack_end(&run_cfg_btn);

    let build_btn = icon_button(IconId::Hammer, 15, Tint::Accent, &mut reg);
    header.pack_end(&build_btn);

    // Settings popover: theme list, language, trust
    let settings_pop = gtk::Popover::new(Some(&settings_btn));
    let sp_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    sp_box.set_size_request(260, -1);
    let theme_title = gtk::Label::new(None);
    add_class(&theme_title, "glc-section-title");
    theme_title.set_halign(gtk::Align::Start);
    theme_title.set_margin_start(6);
    theme_title.set_margin_top(4);
    let theme_list = gtk::ListBox::new();
    theme_list.set_activate_on_single_click(true);
    let mut theme_checks = Vec::new();
    for t in builtin_themes() {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        h.set_margin_start(6);
        h.set_margin_end(6);
        h.set_margin_top(4);
        h.set_margin_bottom(4);
        let swatch = gtk::DrawingArea::new();
        swatch.set_size_request(30, 18);
        swatch.set_valign(gtk::Align::Center);
        let (bg, panel, accent, border) = (
            Rgb::hex(&t.ui.editor_bg),
            Rgb::hex(&t.ui.panel_bg),
            Rgb::hex(&t.ui.accent),
            Rgb::hex(&t.ui.border),
        );
        swatch.connect_draw(move |w, cr| {
            let (wd, ht) = (w.allocated_width() as f64, w.allocated_height() as f64);
            panel.set(cr);
            cr.rectangle(0.0, 0.0, wd, ht);
            let _ = cr.fill();
            bg.set(cr);
            cr.rectangle(wd * 0.35, 0.0, wd * 0.65, ht);
            let _ = cr.fill();
            accent.set(cr);
            cr.rectangle(wd * 0.45, ht * 0.35, wd * 0.4, ht * 0.18);
            let _ = cr.fill();
            border.set(cr);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, wd - 1.0, ht - 1.0);
            let _ = cr.stroke();
            glib::Propagation::Stop
        });
        h.pack_start(&swatch, false, false, 0);
        let name = gtk::Label::new(Some(&t.name));
        name.set_halign(gtk::Align::Start);
        h.pack_start(&name, true, true, 0);
        let check = gtk::Image::new();
        reg.push((check.clone(), IconId::Check, Tint::Accent, 14));
        h.pack_end(&check, false, false, 0);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&t.id);
        row.add(&h);
        theme_list.add(&row);
        theme_checks.push((t.id.clone(), check));
    }
    let lang_title = gtk::Label::new(None);
    add_class(&lang_title, "glc-section-title");
    lang_title.set_halign(gtk::Align::Start);
    lang_title.set_margin_start(6);
    lang_title.set_margin_top(6);
    let lang_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    lang_box.set_margin_start(4);
    let lang_row1 = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let lang_row2 = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let mut lang_buttons: Vec<(Locale, gtk::Button)> = Vec::new();
    for (idx, loc) in Locale::ALL.iter().enumerate() {
        let btn = gtk::Button::with_label(loc.native_name());
        add_class(&btn, "glc-outline");
        add_class(&btn, "glc-small");
        if idx < 3 {
            lang_row1.pack_start(&btn, true, true, 0);
        } else {
            lang_row2.pack_start(&btn, true, true, 0);
        }
        lang_buttons.push((*loc, btn));
    }
    lang_box.pack_start(&lang_row1, false, false, 0);
    lang_box.pack_start(&lang_row2, false, false, 0);

    let keymap_title = gtk::Label::new(None);
    add_class(&keymap_title, "glc-section-title");
    keymap_title.set_halign(gtk::Align::Start);
    keymap_title.set_margin_start(6);
    keymap_title.set_margin_top(6);
    let km_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    km_row.set_margin_start(4);
    let keymap_jb = gtk::Button::with_label("JetBrains");
    let keymap_vsc = gtk::Button::with_label("VS Code");
    add_class(&keymap_jb, "glc-outline");
    add_class(&keymap_vsc, "glc-outline");
    km_row.pack_start(&keymap_jb, true, true, 0);
    km_row.pack_start(&keymap_vsc, true, true, 0);

    let keymap_configure_btn = gtk::Button::new();
    add_class(&keymap_configure_btn, "glc-outline");
    keymap_configure_btn.set_margin_start(4);
    let km_cfg_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let keymap_configure_label = gtk::Label::new(None);
    keymap_configure_label.set_halign(gtk::Align::Start);
    let keymap_configure_kbd = gtk::Label::new(None);
    add_class(&keymap_configure_kbd, "glc-kbd");
    km_cfg_box.pack_start(&keymap_configure_label, true, true, 0);
    km_cfg_box.pack_end(&keymap_configure_kbd, false, false, 0);
    keymap_configure_btn.add(&km_cfg_box);

    let plugins_btn = gtk::Button::new();
    add_class(&plugins_btn, "glc-outline");
    plugins_btn.set_margin_start(4);
    let plugins_btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let plugins_btn_ico = gtk::Image::new();
    reg.push((plugins_btn_ico.clone(), IconId::Puzzle, Tint::Accent, 14));
    let plugins_label = gtk::Label::new(None);
    plugins_label.set_halign(gtk::Align::Start);
    let plugins_count_lbl = gtk::Label::new(None);
    add_class(&plugins_count_lbl, "glc-pill");
    plugins_btn_box.pack_start(&plugins_btn_ico, false, false, 0);
    plugins_btn_box.pack_start(&plugins_label, true, true, 0);
    plugins_btn_box.pack_end(&plugins_count_lbl, false, false, 0);
    plugins_btn.add(&plugins_btn_box);

    let text_settings_btn = gtk::Button::new();
    add_class(&text_settings_btn, "glc-outline");
    text_settings_btn.set_margin_start(4);
    let text_settings_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let text_settings_label = gtk::Label::new(None);
    text_settings_label.set_halign(gtk::Align::Start);
    let text_settings_kbd = gtk::Label::new(None);
    add_class(&text_settings_kbd, "glc-kbd");
    text_settings_box.pack_start(&text_settings_label, true, true, 0);
    text_settings_box.pack_end(&text_settings_kbd, false, false, 0);
    text_settings_btn.add(&text_settings_box);

    let auto_save_check = gtk::CheckButton::new();
    auto_save_check.set_margin_start(6);
    auto_save_check.set_margin_top(4);

    let minimap_check = gtk::CheckButton::new();
    minimap_check.set_margin_start(6);

    let settings_trust = gtk::Button::new();
    add_class(&settings_trust, "glc-accent");
    settings_trust.set_margin_top(8);
    settings_trust.set_no_show_all(true);
    sp_box.pack_start(&theme_title, false, false, 0);
    sp_box.pack_start(&theme_list, false, false, 0);
    sp_box.pack_start(&lang_title, false, false, 0);
    sp_box.pack_start(&lang_box, false, false, 0);
    sp_box.pack_start(&keymap_title, false, false, 0);
    sp_box.pack_start(&km_row, false, false, 0);
    sp_box.pack_start(&keymap_configure_btn, false, false, 0);
    sp_box.pack_start(&plugins_btn, false, false, 0);
    sp_box.pack_start(&text_settings_btn, false, false, 0);
    sp_box.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        2,
    );
    sp_box.pack_start(&auto_save_check, false, false, 0);
    sp_box.pack_start(&minimap_check, false, false, 0);
    sp_box.pack_start(&settings_trust, false, false, 0);
    sp_box.show_all();
    settings_pop.add(&sp_box);
    settings_btn.set_popover(Some(&settings_pop));

    // ==================================================================================
    // Restricted-mode banner
    // ==================================================================================
    let banner = gtk::Revealer::new();
    banner.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    let banner_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    add_class(&banner_box, "glc-banner");
    let banner_inner = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    banner_inner.set_margin_start(14);
    banner_inner.set_margin_end(8);
    banner_inner.set_margin_top(6);
    banner_inner.set_margin_bottom(6);
    let banner_icon = gtk::Image::new();
    reg.push((banner_icon.clone(), IconId::Shield, Tint::Warning, 16));
    let banner_label = gtk::Label::new(None);
    banner_label.set_ellipsize(pango::EllipsizeMode::End);
    banner_label.set_halign(gtk::Align::Start);
    let banner_trust = gtk::Button::new();
    add_class(&banner_trust, "glc-accent");
    let banner_close = icon_button(IconId::Close, 14, Tint::Muted, &mut reg);
    banner_inner.pack_start(&banner_icon, false, false, 0);
    banner_inner.pack_start(&banner_label, true, true, 0);
    banner_inner.pack_start(&banner_trust, false, false, 0);
    banner_inner.pack_start(&banner_close, false, false, 0);
    banner_box.pack_start(&banner_inner, true, true, 0);
    banner.add(&banner_box);

    // ==================================================================================
    // Tool stripe
    // ==================================================================================
    let stripe = gtk::Box::new(gtk::Orientation::Vertical, 4);
    add_class(&stripe, "glc-stripe");
    let stripe_inner = gtk::Box::new(gtk::Orientation::Vertical, 4);
    stripe_inner.set_margin_start(5);
    stripe_inner.set_margin_end(5);
    stripe_inner.set_margin_top(6);
    stripe_inner.set_margin_bottom(6);
    stripe.pack_start(&stripe_inner, true, true, 0);
    // The left group's buttons, in the order the user gives them (`App::apply_left_order`).
    let stripe_top_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let mut stripe_left = Vec::new();
    for tool in LeftTool::ALL {
        let btn = icon_button(tool.icon(), 18, Tint::Muted, &mut reg);
        stripe_top_box.pack_start(&btn, false, false, 0);
        stripe_left.push((tool, btn));
    }
    stripe_inner.pack_start(&stripe_top_box, false, false, 0);
    // The bottom group's buttons; a tool docked in the right panel has its button in the right
    // stripe instead (`App::apply_tool_layout`).
    let stripe_bottom_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let mut stripe_bottom = Vec::new();
    for tool in BottomTool::ALL {
        let btn = icon_button(tool.icon(), 18, Tint::Muted, &mut reg);
        stripe_bottom_box.pack_start(&btn, false, false, 0);
        stripe_bottom.push((tool, btn));
    }
    // Room to drop a button back while every tool of the group is in the right panel.
    stripe_bottom_box.set_size_request(24, 24);
    stripe_inner.pack_end(&stripe_bottom_box, false, false, 0);
    let stripe_sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    stripe_inner.pack_end(&stripe_sep, false, false, 4);
    // The right stripe: shown while the right panel has tools, and during a drag as a place to
    // drop a button on.
    let right_stripe = gtk::Box::new(gtk::Orientation::Vertical, 4);
    add_class(&right_stripe, "glc-stripe");
    add_class(&right_stripe, "glc-stripe-right");
    let right_stripe_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    right_stripe_box.set_margin_start(5);
    right_stripe_box.set_margin_end(5);
    right_stripe_box.set_margin_top(6);
    right_stripe_box.set_margin_bottom(6);
    right_stripe_box.set_size_request(24, -1);
    right_stripe.pack_start(&right_stripe_box, true, true, 0);
    right_stripe.set_no_show_all(true);
    right_stripe_box.show();

    // ==================================================================================
    // Panels, editor, terminal, search
    // ==================================================================================
    let panels = panels::Panels::new();
    let editor_view = editor::EditorView::new(&wb);
    let markdown_view = markdown_view::MarkdownView::new(&editor_view.root, &wb.theme, &wb.l10n);
    let code_sense_popups = completion::CodeSensePopups::new(&editor_view.canvas);
    let editor_find_bar = editor_find::EditorFindBar::new();
    let (terminal_family, terminal_size) = wb.terminal_font();
    let terminal_view = terminal::TerminalView::new(
        &wb.workspace_root,
        terminal_family,
        terminal_size,
        wb.settings.terminal.scrollback_lines,
        &wb.l10n.t("ui-terminal-local"),
    );
    let search_popup = search::SearchPopup::new();
    let find_popup = find::FindPopup::new();
    let prompt_popup = prompt::PromptPopup::new();

    // Left dock
    let left_panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    add_class(&left_panel, "glc-panel");
    left_panel.set_size_request(200, -1);
    let left_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    add_class(&left_header, "glc-panel-header");
    left_header.set_size_request(-1, 36);
    let left_title = gtk::Label::new(None);
    add_class(&left_title, "glc-panel-title");
    left_title.set_margin_start(12);
    let left_hide = icon_button(IconId::Minus, 14, Tint::Muted, &mut reg);
    left_hide.set_margin_end(6);
    // Project view toolbar: New ▸, Reload from Disk (Synchronize), Select Opened File, Collapse All.
    let left_actions = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let left_new = icon_button(IconId::Plus, 14, Tint::Muted, &mut reg);
    let left_refresh = icon_button(IconId::Refresh, 14, Tint::Muted, &mut reg);
    let left_locate = icon_button(IconId::Crosshair, 14, Tint::Muted, &mut reg);
    let left_collapse = icon_button(IconId::CollapseAll, 14, Tint::Muted, &mut reg);
    left_actions.pack_start(&left_new, false, false, 0);
    left_actions.pack_start(&left_refresh, false, false, 0);
    left_actions.pack_start(&left_locate, false, false, 0);
    left_actions.pack_start(&left_collapse, false, false, 0);
    left_header.pack_start(&left_title, false, false, 0);
    left_header.pack_start(&panels.project_mode, false, false, 0);
    left_header.pack_end(&left_hide, false, false, 0);
    left_header.pack_end(&left_actions, false, false, 0);
    let left_stack = gtk::Stack::new();
    // Size to the visible page only: a homogeneous stack measures every hidden panel
    // (database, Docker, agents, …) on each layout, which dominated the first frame.
    left_stack.set_hhomogeneous(false);
    left_stack.set_vhomogeneous(false);
    left_stack.set_transition_type(gtk::StackTransitionType::None);
    left_stack.add_named(&panels.project_page, LeftTool::Project.id());
    left_stack.add_named(&panels.bookmarks_page, LeftTool::Bookmarks.id());
    left_stack.add_named(&panels.structure_page, LeftTool::Structure.id());
    left_stack.add_named(&panels.endpoints_page, LeftTool::Endpoints.id());
    left_stack.add_named(&panels.todo_page, LeftTool::Todo.id());
    left_panel.pack_start(&left_header, false, false, 0);
    left_panel.pack_start(&left_stack, true, true, 0);

    // Editor area
    let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let tab_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    tab_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
    tab_scroll.add(&tab_strip);
    let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    add_class(&tab_bar, "glc-tabstrip");
    tab_bar.pack_start(&tab_scroll, true, true, 0);
    tab_scroll.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
    {
        // Vertical wheel scrolls the tab strip horizontally.
        let sw = tab_scroll.clone();
        tab_scroll.connect_scroll_event(move |_, ev| {
            let (dx, dy) = scroll::notches(ev, (60.0, 60.0));
            let dy = if dx.abs() > dy.abs() { dx } else { dy };
            let adj = sw.hadjustment();
            adj.set_value(
                (adj.value() + dy * 60.0).clamp(adj.lower(), adj.upper() - adj.page_size()),
            );
            glib::Propagation::Stop
        });
    }
    let breadcrumbs = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    breadcrumbs.set_valign(gtk::Align::Center);
    breadcrumbs.set_margin_start(14);
    let breadcrumbs_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    add_class(&breadcrumbs_wrap, "glc-breadcrumbs");
    breadcrumbs_wrap.set_size_request(-1, 30);
    breadcrumbs_wrap.pack_start(&breadcrumbs, true, true, 0);
    let primary_pane_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    primary_pane_box.pack_start(&breadcrumbs_wrap, false, false, 0);
    primary_pane_box.pack_start(&markdown_view.root, true, true, 0);
    let editor_split_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    editor_split_paned.pack1(&primary_pane_box, true, false);
    editor_split_paned.pack2(&editor_view.split_box, true, false);
    let editor_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    editor_box.pack_start(&tab_bar, false, false, 0);
    editor_box.pack_start(&editor_find_bar.revealer, false, false, 0);
    editor_box.pack_start(&editor_split_paned, true, true, 0);

    // Bottom dock
    let bottom_panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    add_class(&bottom_panel, "glc-panel");
    let bottom_header = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    add_class(&bottom_header, "glc-bottom-header");
    let bottom_tabs_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    bottom_tabs_box.set_margin_start(8);
    bottom_tabs_box.set_margin_top(4);
    bottom_tabs_box.set_margin_bottom(4);
    let mut bottom_tabs = Vec::new();
    for tool in BottomTool::ALL {
        let btn = gtk::Button::new();
        add_class(&btn, "glc-bottom-tab");
        btn.set_can_focus(false);
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let lbl = gtk::Label::new(None);
        let count = gtk::Label::new(None);
        add_class(&count, "glc-count");
        count.set_no_show_all(true);
        h.pack_start(&lbl, false, false, 0);
        h.pack_start(&count, false, false, 0);
        btn.add(&h);
        bottom_tabs_box.pack_start(&btn, false, false, 0);
        bottom_tabs.push((tool, btn, lbl, count));
    }
    let bottom_tabs_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    bottom_tabs_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
    bottom_tabs_scroll.add(&bottom_tabs_box);
    bottom_tabs_scroll.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
    {
        let sw = bottom_tabs_scroll.clone();
        bottom_tabs_scroll.connect_scroll_event(move |_, ev| {
            let (dx, dy) = scroll::notches(ev, (60.0, 60.0));
            let dy = if dx.abs() > dy.abs() { dx } else { dy };
            let adj = sw.hadjustment();
            adj.set_value(
                (adj.value() + dy * 60.0)
                    .clamp(adj.lower(), (adj.upper() - adj.page_size()).max(0.0)),
            );
            glib::Propagation::Stop
        });
    }
    let bottom_refresh = icon_button(IconId::Refresh, 14, Tint::Muted, &mut reg);
    let bottom_hide = icon_button(IconId::Minus, 14, Tint::Muted, &mut reg);
    bottom_hide.set_margin_end(6);
    bottom_header.pack_start(&bottom_tabs_scroll, true, true, 0);
    bottom_header.pack_end(&bottom_hide, false, false, 0);
    bottom_header.pack_end(&bottom_refresh, false, false, 0);
    let bottom_stack = gtk::Stack::new();
    // Size to the visible page only: a homogeneous stack measures every hidden panel
    // (database, Docker, agents, …) on each layout, which dominated the first frame.
    bottom_stack.set_hhomogeneous(false);
    bottom_stack.set_vhomogeneous(false);
    bottom_stack.add_named(&terminal_view.root, BottomTool::Terminal.id());
    bottom_stack.add_named(&panels.run_container, BottomTool::Run.id());
    bottom_stack.add_named(&panels.problems_page, BottomTool::Problems.id());
    bottom_stack.add_named(&panels.usages_page, BottomTool::Usages.id());
    bottom_stack.add_named(&panels.git_panel.root, BottomTool::Git.id());
    bottom_stack.add_named(&panels.git_panel.commit_page, BottomTool::Commit.id());
    bottom_stack.add_named(&panels.db_panel.root, BottomTool::Database.id());
    bottom_stack.add_named(&panels.docker_panel.root, BottomTool::Docker.id());
    bottom_stack.add_named(&panels.agents_panel.root, BottomTool::Agents.id());
    bottom_stack.add_named(
        &panels.integrations_panel.root,
        BottomTool::Integrations.id(),
    );
    bottom_stack.add_named(&panels.services_page, BottomTool::Services.id());
    // A tool wider than the editor column (the Git window's toolbars) scrolls sideways:
    // otherwise its minimum width is taken from the right panel.
    let bottom_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    bottom_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    bottom_scroll.add(&bottom_stack);
    bottom_panel.pack_start(&bottom_header, false, false, 0);
    bottom_panel.pack_start(&bottom_scroll, true, true, 0);

    let center_paned = gtk::Paned::new(gtk::Orientation::Vertical);
    center_paned.pack1(&editor_box, true, false);
    center_paned.pack2(&bottom_panel, false, false);
    center_paned.set_position(560);

    // Right dock: tools of the bottom group moved there; hidden while it has none on show.
    let right_panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    add_class(&right_panel, "glc-panel");
    let right_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    add_class(&right_header, "glc-panel-header");
    right_header.set_size_request(-1, 36);
    let right_title = gtk::Label::new(None);
    add_class(&right_title, "glc-panel-title");
    right_title.set_margin_start(12);
    let right_hide = icon_button(IconId::Minus, 14, Tint::Muted, &mut reg);
    right_hide.set_margin_end(6);
    let right_refresh = icon_button(IconId::Refresh, 14, Tint::Muted, &mut reg);
    right_header.pack_start(&right_title, false, false, 0);
    right_header.pack_end(&right_hide, false, false, 0);
    right_header.pack_end(&right_refresh, false, false, 0);
    let right_stack = gtk::Stack::new();
    right_stack.set_hhomogeneous(false);
    right_stack.set_vhomogeneous(false);
    right_stack.set_transition_type(gtk::StackTransitionType::None);
    // A tool laid out for the bottom panel can be wider than a side panel: it scrolls
    // sideways instead of widening the window.
    let right_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    right_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    right_scroll.add(&right_stack);
    right_panel.pack_start(&right_header, false, false, 0);
    right_panel.pack_start(&right_scroll, true, true, 0);
    right_panel.set_no_show_all(true);
    right_header.show_all();
    right_scroll.show_all();
    let right_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    right_paned.pack1(&center_paned, true, false);
    right_paned.pack2(&right_panel, false, false);

    let main_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    main_paned.pack1(&left_panel, false, false);
    main_paned.pack2(&right_paned, true, false);
    main_paned.set_position(290);

    // ==================================================================================
    // Status bar
    // ==================================================================================
    let status = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    add_class(&status, "glc-status");
    status.set_size_request(-1, 26);
    let status_branch_btn = gtk::Button::new();
    let (sb_box, status_branch_label) =
        icon_label_box(IconId::GitBranch, 14, Tint::Muted, &mut reg);
    status_branch_btn.add(&sb_box);
    status_branch_btn.set_margin_start(4);
    let status_msg = gtk::Label::new(None);
    status_msg.set_ellipsize(pango::EllipsizeMode::End);
    status_msg.set_halign(gtk::Align::Start);
    status_msg.set_margin_start(6);
    let status_trust = gtk::Button::new();
    add_class(&status_trust, "glc-pill-btn");
    let (st_box, status_trust_label) = icon_label_box(IconId::Shield, 13, Tint::Warning, &mut reg);
    status_trust.add(&st_box);
    status_trust.set_no_show_all(true);
    let status_pos_btn = gtk::MenuButton::new();
    status_pos_btn.set_relief(gtk::ReliefStyle::None);
    let status_pos_label = gtk::Label::new(None);
    status_pos_btn.add(&status_pos_label);
    let goto_pop = gtk::Popover::new(Some(&status_pos_btn));
    let goto_entry = gtk::Entry::new();
    goto_entry.set_width_chars(22);
    goto_entry.show();
    goto_pop.add(&goto_entry);
    status_pos_btn.set_popover(Some(&goto_pop));
    let status_lsp_btn = gtk::Button::new();
    status_lsp_btn.set_relief(gtk::ReliefStyle::None);
    let status_lsp_label = gtk::Label::new(Some("Code Sense"));
    status_lsp_btn.add(&status_lsp_label);

    let status_lang = gtk::Label::new(None);
    let status_indent = gtk::Label::new(None);

    // Temporary project load time + memory badge (auto-hides & collapses width to 0 after 12s)
    let status_load_revealer = gtk::Revealer::new();
    status_load_revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
    status_load_revealer.set_transition_duration(220);
    status_load_revealer.set_no_show_all(true);
    status_load_revealer.connect_child_revealed_notify(|r| {
        if !r.reveals_child() && !r.is_child_revealed() {
            r.hide();
        }
    });
    let status_load_btn = gtk::Button::new();
    add_class(&status_load_btn, "glc-load-badge");
    status_load_btn.set_relief(gtk::ReliefStyle::None);
    status_load_btn.set_margin_start(4);
    status_load_btn.set_margin_end(4);
    let (sl_box, status_load_label) = icon_label_box(IconId::Sparkles, 12, Tint::Accent, &mut reg);
    status_load_btn.add(&sl_box);
    status_load_revealer.add(&status_load_btn);

    // Persistent compact live memory indicator with detailed popover
    let status_mem_btn = gtk::MenuButton::new();
    add_class(&status_mem_btn, "glc-mem-btn");
    status_mem_btn.set_relief(gtk::ReliefStyle::None);
    let (sm_box, status_mem_label) = icon_label_box(IconId::Memory, 12, Tint::Muted, &mut reg);
    status_mem_btn.add(&sm_box);

    let mem_pop = gtk::Popover::new(Some(&status_mem_btn));
    let mem_pop_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    mem_pop_box.set_margin_top(10);
    mem_pop_box.set_margin_bottom(10);
    mem_pop_box.set_margin_start(12);
    mem_pop_box.set_margin_end(12);
    mem_pop_box.set_size_request(280, -1);
    let mem_pop_title = gtk::Label::new(None);
    add_class(&mem_pop_title, "glc-section-title");
    mem_pop_title.set_halign(gtk::Align::Start);
    mem_pop_box.pack_start(&mem_pop_title, false, false, 0);
    let mem_grid = gtk::Grid::new();
    mem_grid.set_row_spacing(5);
    mem_grid.set_column_spacing(14);
    let mk_mem_row = |row: i32| -> (gtk::Label, gtk::Label) {
        let k = gtk::Label::new(None);
        k.set_halign(gtk::Align::Start);
        k.set_hexpand(true);
        add_class(&k, "glc-muted");
        add_class(&k, "glc-small");
        let v = gtk::Label::new(None);
        v.set_halign(gtk::Align::End);
        add_class(&v, "glc-mono");
        add_class(&v, "glc-small");
        mem_grid.attach(&k, 0, row, 1, 1);
        mem_grid.attach(&v, 1, row, 1, 1);
        (k, v)
    };
    let (mem_lbl_rss, mem_pop_rss) = mk_mem_row(0);
    let (mem_lbl_peak, mem_pop_peak) = mk_mem_row(1);
    let (mem_lbl_virt, mem_pop_virt) = mk_mem_row(2);
    let (mem_lbl_tabs, mem_pop_tabs) = mk_mem_row(3);
    let (mem_lbl_index, mem_pop_index) = mk_mem_row(4);
    let (mem_lbl_load, mem_pop_load) = mk_mem_row(5);
    mem_pop_box.pack_start(&mem_grid, false, false, 0);
    mem_pop_box.show_all();
    mem_pop.add(&mem_pop_box);
    status_mem_btn.set_popover(Some(&mem_pop));

    let status_perf = gtk::Label::new(None);
    status_perf.set_margin_end(10);
    status.pack_start(&status_branch_btn, false, false, 0);
    status.pack_start(&status_msg, true, true, 0);
    status.pack_end(&status_perf, false, false, 6);
    status.pack_end(&status_mem_btn, false, false, 2);
    status.pack_end(&status_load_revealer, false, false, 0);
    status.pack_end(&status_lsp_btn, false, false, 2);
    status.pack_end(&status_indent, false, false, 6);
    status.pack_end(&status_lang, false, false, 6);
    status.pack_end(&status_pos_btn, false, false, 0);
    status.pack_end(&status_trust, false, false, 6);

    // ==================================================================================
    // Root assembly
    // ==================================================================================
    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.pack_start(&stripe, false, false, 0);
    body.pack_start(&main_paned, true, true, 0);
    body.pack_start(&right_stripe, false, false, 0);
    let root_vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root_vbox.pack_start(&banner, false, false, 0);
    root_vbox.pack_start(&body, true, true, 0);
    root_vbox.pack_start(&status, false, false, 0);
    let overlay = gtk::Overlay::new();
    overlay.add(&root_vbox);
    overlay.add_overlay(&search_popup.scrim);
    overlay.add_overlay(&search_popup.popup);
    overlay.add_overlay(&find_popup.scrim);
    overlay.add_overlay(&find_popup.popup);
    overlay.add_overlay(&prompt_popup.scrim);
    overlay.add_overlay(&prompt_popup.popup);
    window.add(&overlay);

    let chrome = Chrome {
        project_label,
        project_btn,
        project_list,
        project_recent_title,
        project_rename_btn,
        project_rename_label,
        project_open_btn,
        project_open_label,
        project_open_new_btn,
        project_open_new_label,
        project_open_new_kbd,
        branch_btn,
        branch_label,
        nav_back_btn,
        nav_fwd_btn,
        search_btn,
        search_label,
        search_kbd,
        build_btn,
        run_cfg_btn,
        run_cfg_label,
        run_cfg_pop_box,
        run_btn,
        stop_btn,
        run_edit_btn,
        minimap_btn,
        split_btn,
        split_v_btn,
        split_v_label,
        split_v_kbd,
        split_h_btn,
        split_h_label,
        split_h_kbd,
        split_swap_btn,
        split_swap_label,
        split_unsplit_btn,
        split_unsplit_label,
        split_unsplit_kbd,
        settings_btn,
        plugins_header_btn,
        theme_title,
        theme_list,
        theme_checks,
        lang_title,
        lang_buttons,
        keymap_title,
        keymap_jb,
        keymap_vsc,
        keymap_configure_btn,
        keymap_configure_label,
        keymap_configure_kbd,
        plugins_btn,
        text_settings_btn,
        text_settings_label,
        text_settings_kbd,
        plugins_label,
        plugins_count_lbl,
        auto_save_check,
        minimap_check,
        settings_trust,
        banner,
        banner_label,
        banner_trust,
        banner_close,
        stripe_left,
        stripe_top_box,
        stripe_bottom,
        stripe_bottom_box,
        right_stripe,
        right_stripe_box,
        right_panel,
        right_stack,
        right_title,
        right_hide,
        right_refresh,
        right_paned,
        center_paned,
        editor_split_paned,
        left_panel,
        left_title,
        left_actions,
        left_new,
        left_refresh,
        left_locate,
        left_collapse,
        left_stack,
        left_hide,
        tab_scroll,
        tab_strip,
        breadcrumbs_wrap,
        breadcrumbs,
        bottom_panel,
        bottom_tabs,
        bottom_tabs_box,
        bottom_stack,
        bottom_refresh,
        bottom_hide,
        status_branch_btn,
        status_branch_label,
        status_msg,
        status_lsp_btn,
        status_lsp_label,
        status_trust,
        status_trust_label,
        status_pos_btn,
        status_pos_label,
        goto_entry,
        status_lang,
        status_indent,
        status_load_revealer,
        status_load_btn,
        status_load_label,
        status_mem_btn,
        status_mem_label,
        mem_pop_title,
        mem_lbl_rss,
        mem_pop_rss,
        mem_lbl_peak,
        mem_pop_peak,
        mem_lbl_virt,
        mem_pop_virt,
        mem_lbl_tabs,
        mem_pop_tabs,
        mem_lbl_index,
        mem_pop_index,
        mem_lbl_load,
        mem_pop_load,
        status_perf,
    };

    startup::mark("widgets built");
    let fs_watch = FsWatchWorker::spawn(wb.seeded_watcher(), wb.scan_config());

    let app = Rc::new(App {
        state: RefCell::new(wb),
        css,
        css_text: RefCell::new(css_text),
        window: window.clone(),
        chrome,
        panels,
        editor: editor_view,
        markdown: markdown_view,
        code_sense: code_sense_popups,
        editor_find: editor_find_bar,
        terminal: terminal_view,
        search: search_popup,
        find: find_popup,
        prompt: prompt_popup,
        dnd: project_dnd::DndState::default(),
        run_proc: run_config_dialog::RunProcessState::default(),
        fs_watch,
        icons: RefCell::new(reg),
        left_tool: Cell::new(LeftTool::Project),
        bottom_tool: Cell::new(BottomTool::Terminal),
        right_tool: Cell::new(None),
        tool_layout: RefCell::new((BottomTool::ALL.to_vec(), Vec::new())),
        tabs_signature: RefCell::new(String::new()),
        structure_pending: Cell::new(false),
        banner_dismissed: Cell::new(false),
        auto_save_gen: Cell::new(0),
        auto_save_syncing: Cell::new(false),
        minimap_syncing: Cell::new(false),
        font_zoom_wheel: Cell::new(0.0),
        load_badge_gen: Cell::new(0),
        web_server: RefCell::new(None),
    });

    editor::connect(&app);
    markdown_view::MarkdownView::wire(&app);
    completion::connect(&app);
    editor_find::connect(&app);
    terminal::connect(&app);
    panels::connect(&app);
    search::connect(&app);
    find::connect(&app);
    prompt::connect(&app);
    project_menu::connect(&app);
    project_dnd::connect(&app);
    connect_chrome(&app);
    connect_tool_window_moves(&app);

    startup::mark("panels wired");
    app.apply_icons();
    app.apply_labels();
    startup::mark("icons + labels");

    window.show_all();
    // After `show_all`, so that a panel left empty stays hidden.
    app.reload_tool_layout();
    startup::mark("window shown");
    // Secondary split pane starts hidden without `no_show_all` so `split_box.show_all()` works on split!
    app.editor.split_box.hide();
    app.refresh_all();
    app.show_startup_load_summary();
    app.refresh_memory_indicator();
    app.show_left(LeftTool::Project);
    // Panels start closed when the terminal is docked on the right.
    if !app.on_right(BottomTool::Terminal) {
        app.show_bottom(BottomTool::Terminal, false);
    }
    app.chrome
        .center_paned
        .set_position(((window.allocated_height() as f64) * 0.64) as i32);
    app.editor.canvas.grab_focus();
    startup::mark("initial refresh");
    {
        // First painted frame: the end of the startup path (and of `--startup-probe`).
        let fired = Rc::new(Cell::new(false));
        let app_ff = Rc::clone(&app);
        window.connect_draw(move |win, _| {
            if !fired.replace(true) {
                let win = win.clone();
                let app = Rc::clone(&app_ff);
                glib::idle_add_local_once(move || {
                    startup::mark("first frame");
                    app.start_deferred_verification();
                    // Decoding the 512 px PNG icon set costs ~25 ms: do it once the window is up.
                    assets::install_app_icon();
                    win.set_icon_list(&assets::app_icon_list());
                    if startup_probe_requested() {
                        println!(
                            "glcode-startup-probe first_frame_ms={:.1}",
                            startup::elapsed_ms()
                        );
                        icon_cache::persist_now();
                        gtk::main_quit();
                    }
                });
            }
            glib::Propagation::Proceed
        });
    }

    {
        let app = Rc::clone(&app);
        window.connect_delete_event(move |_, _| {
            if !app.confirm_discard_unsaved() {
                return glib::Propagation::Stop;
            }
            let _ = app.run_proc.stop();
            app.panels.agents_panel.chat.stop_all_now();
            team_window::shutdown();
            editor_menu::cleanup_menus();
            terminal::cleanup_menus();
            tab_groups::clear_active_menu(&ACTIVE_TOOL_MENU);
            app.fs_watch.stop();
            app.state.borrow().save_workspace_layout();
            icon_cache::persist_now();
            gtk::main_quit();
            glib::Propagation::Proceed
        });
    }
    {
        // Perf HUD & live memory usage refresh (once per second).
        let app = Rc::clone(&app);
        glib::timeout_add_local(Duration::from_millis(1000), move || {
            let p95 = app.state.borrow().perf.frame_stats().p95_ms;
            app.chrome.status_perf.set_text(&format!("p95 {p95:.1} ms"));
            app.refresh_memory_indicator();
            icon_cache::persist_if_dirty();
            glib::ControlFlow::Continue
        });
    }
    {
        // Live LSP background event polling (diagnostics, inlay hints, server status).
        let app = Rc::clone(&app);
        glib::timeout_add_local(Duration::from_millis(150), move || {
            let changed = app.state.borrow_mut().poll_lsp_events();
            if changed {
                let problems = panels::refresh_problems(&app);
                let has_errors = app
                    .state
                    .borrow()
                    .diagnostics
                    .iter()
                    .any(|d| d.severity == glcode_core::linters::DiagnosticSeverity::Error);
                for (tool, _, _, count) in &app.chrome.bottom_tabs {
                    if *tool == BottomTool::Problems {
                        count.set_text(&problems.to_string());
                        count.set_visible(problems > 0);
                        set_class(count, "glc-error", has_errors);
                    }
                }
                app.refresh_lsp_status();
                app.editor.canvas.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    }
    {
        // External filesystem & Git sync (drains background workspace watcher deltas and runs
        // stat()-only open-tab / `.git/*` checks; catches terminal edits, AI agents, `git stash`, etc.).
        let app = Rc::clone(&app);
        glib::timeout_add_local(Duration::from_millis(350), move || {
            app.sync_external_changes();
            glib::ControlFlow::Continue
        });
    }
    {
        // Immediate external sync when returning focus to the IDE window.
        let app = Rc::clone(&app);
        window.connect_focus_in_event(move |_, _| {
            app.fs_watch.poll_now();
            let app = Rc::clone(&app);
            glib::idle_add_local_once(move || app.sync_external_changes());
            glib::Propagation::Proceed
        });
    }
    {
        // Auto-save dirty files when leaving the IDE window (JetBrains-style focus-out save).
        let app = Rc::clone(&app);
        window.connect_focus_out_event(move |_, _| {
            if app.state.borrow().settings.editor.auto_save_ms > 0 {
                let app = Rc::clone(&app);
                glib::idle_add_local_once(move || app.auto_save_dirty_tabs());
            }
            glib::Propagation::Proceed
        });
    }

    gtk::main();
    Ok(())
}

// ----------------------------------------------------------------------------------------
// App behavior
// ----------------------------------------------------------------------------------------

impl App {
    fn t(&self, key: &str) -> String {
        self.state.borrow().l10n.t(key)
    }

    pub(crate) fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.state.borrow().l10n.t_args(key, args)
    }

    /// Returns the currently active shortcut for `action_id` (empty string if unbound).
    pub(crate) fn shortcut_for(&self, action_id: &str) -> String {
        self.state
            .borrow()
            .keymap
            .shortcut_for(action_id)
            .unwrap_or("")
            .to_string()
    }

    /// Formats a localized tooltip label with its live shortcut (if bound), e.g. `"Run  (Shift+F10)"`.
    pub(crate) fn tip_with_shortcut(&self, label_key: &str, action_id: &str) -> String {
        let wb = self.state.borrow();
        let label = wb.l10n.t(label_key);
        match wb.keymap.shortcut_for(action_id) {
            Some(sc) if !sc.is_empty() => format!("{label}  ({sc})"),
            _ => label,
        }
    }

    fn tint_hex(&self, tint: Tint) -> String {
        let wb = self.state.borrow();
        let ui = &wb.theme.ui;
        match tint {
            Tint::Muted => ui.text_muted.clone(),
            Tint::Accent => ui.accent.clone(),
            Tint::Success => ui.success.clone(),
            Tint::Warning => ui.warning.clone(),
            Tint::Error => ui.error.clone(),
        }
    }

    fn apply_icons(self: &Rc<Self>) {
        let scale = self.window.scale_factor();
        for (img, icon, tint, size) in self.icons.borrow().iter() {
            set_icon(img, *icon, &self.tint_hex(*tint), *size, scale);
        }
        startup::mark(&format!("icons applied ({})", self.icons.borrow().len()));
        self.terminal.apply_icons(self);
    }

    /// Applies all localized static labels, live shortcut badges, and tooltips
    /// (called on startup, RU/EN switch, and whenever keybindings change).
    fn apply_labels(self: &Rc<Self>) {
        let c = &self.chrome;
        let (auto_save_on, minimap_on) = {
            let wb = self.state.borrow();
            let t = |k: &str| wb.l10n.t(k);
            let sc = |aid: &str| wb.keymap.shortcut_for(aid).unwrap_or("");
            let with_sc = |label: String, s: &str| {
                if s.is_empty() {
                    label
                } else {
                    format!("{label}  ({s})")
                }
            };
            let set_kbd = |lbl: &gtk::Label, aid: &str| {
                let s = sc(aid);
                lbl.set_text(s);
                lbl.set_visible(!s.is_empty());
            };

            for (tool, btn) in &c.stripe_left {
                btn.set_tooltip_text(Some(&with_sc(t(tool.label_key()), sc(tool.action_id()))));
            }
            for (tool, btn) in &c.stripe_bottom {
                btn.set_tooltip_text(Some(&with_sc(t(tool.label_key()), sc(tool.action_id()))));
            }
            for (tool, btn, lbl, _) in &c.bottom_tabs {
                lbl.set_text(&t(tool.label_key()));
                let tip = with_sc(t(tool.label_key()), sc(tool.action_id()));
                btn.set_tooltip_text(Some(&tip));
            }
            c.left_title.set_text(&t(self.left_tool.get().label_key()));
            let search_raw = t("search-everywhere");
            let search_title = search_raw
                .split(" (")
                .next()
                .unwrap_or(&search_raw)
                .to_string();
            let search_sc = sc("glcode.searchEverywhere");
            c.search_label.set_text(&search_title);
            c.search_kbd
                .set_text(if search_sc.eq_ignore_ascii_case("Double Shift") {
                    "⇧⇧"
                } else {
                    search_sc
                });
            c.search_kbd.set_visible(!search_sc.is_empty());
            c.search_btn
                .set_tooltip_text(Some(&with_sc(search_title, search_sc)));

            c.build_btn.set_tooltip_text(Some(&with_sc(
                t("rc-build-project"),
                sc("glcode.buildProject"),
            )));
            c.run_btn
                .set_tooltip_text(Some(&with_sc(t("action-run"), sc("glcode.run"))));
            c.stop_btn
                .set_tooltip_text(Some(&with_sc(t("rc-stop"), sc("glcode.stopRun"))));
            c.run_edit_btn.set_tooltip_text(Some(&with_sc(
                t("rc-edit-configs"),
                sc("glcode.editRunConfigurations"),
            )));
            c.run_cfg_btn.set_tooltip_text(Some(&with_sc(
                t("rc-title"),
                sc("glcode.editRunConfigurations"),
            )));
            let minimap_tip = format!(
                "{}\n{}",
                with_sc(t("ui-minimap"), sc("glcode.toggleMinimap")),
                t("ui-minimap-hint"),
            );
            c.minimap_btn.set_tooltip_text(Some(&minimap_tip));
            c.settings_btn.set_tooltip_text(Some(&format!(
                "{} · {} · {} · {}",
                t("ui-theme"),
                t("ui-language"),
                with_sc(t("ui-keymap"), sc("glcode.openKeymap")),
                with_sc(t("settings-title"), sc("glcode.openSettings"))
            )));
            c.theme_title.set_text(&t("ui-theme").to_uppercase());
            c.lang_title.set_text(&t("ui-language").to_uppercase());
            c.keymap_title.set_text(&t("ui-keymap").to_uppercase());
            c.text_settings_label.set_text(&t("settings-open"));
            set_kbd(&c.text_settings_kbd, "glcode.openSettings");
            c.text_settings_btn
                .set_tooltip_text(Some(&t("settings-open-hint")));
            c.keymap_configure_label.set_text(&t("ui-keymap-configure"));
            set_kbd(&c.keymap_configure_kbd, "glcode.openKeymap");
            c.keymap_configure_btn.set_tooltip_text(Some(&with_sc(
                t("ui-keymap-title"),
                sc("glcode.openKeymap"),
            )));
            let (pl_en, pl_tot) = wb.plugin_counts();
            c.plugins_header_btn
                .set_tooltip_text(Some(&with_sc(t("plugins-title"), sc("glcode.openPlugins"))));
            c.plugins_label.set_text(&t("plugins-manage"));
            c.plugins_count_lbl.set_text(&format!("{pl_en}/{pl_tot}"));
            c.plugins_btn
                .set_tooltip_text(Some(&t("plugins-install-hint")));
            c.auto_save_check.set_label(&t("ui-auto-save"));
            c.auto_save_check
                .set_tooltip_text(Some(&t("ui-auto-save-hint")));
            c.minimap_check
                .set_label(&with_sc(t("ui-minimap"), sc("glcode.toggleMinimap")));
            c.minimap_check
                .set_tooltip_text(Some(&t("ui-minimap-hint")));

            c.nav_back_btn.set_tooltip_text(Some(&with_sc(
                t("action-nav-back"),
                sc("glcode.navigateBack"),
            )));
            c.nav_fwd_btn.set_tooltip_text(Some(&with_sc(
                t("action-nav-forward"),
                sc("glcode.navigateForward"),
            )));

            let split_tip = format!(
                "{}\n{}  ·  {}",
                t("ui-split-menu"),
                with_sc(t("action-split-right"), sc("glcode.splitVertical")),
                with_sc(t("action-split-down"), sc("glcode.splitHorizontal")),
            );
            c.split_btn.set_tooltip_text(Some(&split_tip));
            c.split_v_label.set_text(&t("action-split-right"));
            set_kbd(&c.split_v_kbd, "glcode.splitVertical");
            c.split_h_label.set_text(&t("action-split-down"));
            set_kbd(&c.split_h_kbd, "glcode.splitHorizontal");
            c.split_swap_label.set_text(&t("ui-split-swap"));
            c.split_unsplit_label.set_text(&t("action-unsplit"));
            set_kbd(&c.split_unsplit_kbd, "glcode.unsplit");

            c.settings_trust.set_label(&t("action-trust-project"));
            c.banner_label.set_text(&t("trust-banner"));
            c.banner_label.set_tooltip_text(Some(&t("trust-banner")));
            c.banner_trust.set_label(&t("action-trust-project"));
            c.banner_close.set_tooltip_text(Some(&t("ui-close")));
            c.status_trust_label.set_text(&t("ui-restricted"));
            c.status_trust.set_tooltip_text(Some(&t("trust-banner")));
            c.status_pos_btn
                .set_tooltip_text(Some(&with_sc(t("ui-goto-line"), sc("glcode.gotoLine"))));
            c.goto_entry
                .set_placeholder_text(Some(&format!("{} [:column]", t("ui-goto-line"))));
            c.left_hide.set_tooltip_text(Some(&t("ui-hide")));
            c.left_new
                .set_tooltip_text(Some(&with_sc(t("ui-tree-new"), sc("glcode.generate"))));
            c.left_refresh.set_tooltip_text(Some(&with_sc(
                t("ui-tree-reload"),
                sc("glcode.reloadFromDisk"),
            )));
            c.left_locate.set_tooltip_text(Some(&t("ui-tree-locate")));
            c.left_collapse.set_tooltip_text(Some(&with_sc(
                t("ui-tree-collapse"),
                sc("glcode.foldCollapse"),
            )));
            c.bottom_hide.set_tooltip_text(Some(&t("ui-hide")));
            c.right_hide.set_tooltip_text(Some(&t("ui-hide")));
            c.right_refresh
                .set_tooltip_text(Some(&with_sc(t("ui-refresh"), sc("glcode.reloadFromDisk"))));
            if let Some(tool) = self.right_tool.get() {
                c.right_title.set_text(&t(tool.label_key()));
            }
            c.bottom_refresh
                .set_tooltip_text(Some(&with_sc(t("ui-refresh"), sc("glcode.reloadFromDisk"))));
            c.project_recent_title
                .set_text(&t("ui-recent-projects").to_uppercase());
            c.project_rename_label.set_text(&t("project-rename"));
            c.project_open_label.set_text(&t("ui-open-folder"));
            c.project_open_new_label
                .set_text(&t("ui-open-folder-new-window"));
            set_kbd(&c.project_open_new_kbd, "glcode.openProjectNewWindow");
            c.project_open_new_btn.set_tooltip_text(Some(&with_sc(
                t("ui-open-folder-new-window"),
                sc("glcode.openProjectNewWindow"),
            )));
            c.mem_pop_title
                .set_text(&t("status-memory-title").to_uppercase());
            c.mem_lbl_rss.set_text(&t("status-memory-rss"));
            c.mem_lbl_peak.set_text(&t("status-memory-peak"));
            c.mem_lbl_virt.set_text(&t("status-memory-virtual"));
            c.mem_lbl_tabs.set_text(&t("status-memory-tabs"));
            c.mem_lbl_index.set_text(&t("status-memory-index"));
            c.mem_lbl_load.set_text(&t("status-memory-load-time"));
            let cur_loc = wb.l10n.locale();
            for (loc, btn) in &c.lang_buttons {
                set_class(btn, "glc-accent", *loc == cur_loc);
            }
            set_class(
                &c.keymap_jb,
                "glc-accent",
                wb.keymap.preset != KeymapPreset::VsCode,
            );
            set_class(
                &c.keymap_vsc,
                "glc-accent",
                wb.keymap.preset == KeymapPreset::VsCode,
            );
            (
                wb.settings.editor.auto_save_ms > 0,
                wb.settings.editor.minimap,
            )
        };
        self.auto_save_syncing.set(true);
        c.auto_save_check.set_active(auto_save_on);
        self.auto_save_syncing.set(false);
        self.sync_minimap_ui(minimap_on);
        self.tabs_signature.borrow_mut().clear();
        self.panels.apply_labels(self);
        self.search.apply_labels(self);
        self.find.apply_labels(self);
        self.editor_find.apply_labels(self);
        self.terminal.apply_labels(self);
        self.markdown.apply_labels(self);
        self.refresh_memory_indicator();
    }

    fn refresh_all(self: &Rc<Self>) {
        self.refresh_header();
        panels::refresh_project_tree(self);
        panels::refresh_bookmarks(self);
        panels::refresh_structure(self);
        self.refresh_tools();
        self.tabs_signature.borrow_mut().clear();
        self.refresh_editor_chrome();
    }

    fn refresh_tools(self: &Rc<Self>) {
        panels::refresh_endpoints(self);
        panels::refresh_todos(self);
        panels::refresh_usages(self);
        let problems = panels::refresh_problems(self);
        panels::refresh_git(self);
        panels::refresh_db(self);
        panels::refresh_services(self);
        panels::refresh_run(self);
        let has_errors = self
            .state
            .borrow()
            .diagnostics
            .iter()
            .any(|d| d.severity == glcode_core::linters::DiagnosticSeverity::Error);
        for (tool, _, _, count) in &self.chrome.bottom_tabs {
            if *tool == BottomTool::Problems {
                count.set_text(&problems.to_string());
                count.set_visible(problems > 0);
                set_class(count, "glc-error", has_errors);
            }
        }
        self.refresh_git_badge();
    }

    fn refresh_git_badge(&self) {
        let n = self.state.borrow().git_status.len();
        for (tool, _, _, count) in &self.chrome.bottom_tabs {
            if matches!(tool, BottomTool::Git | BottomTool::Commit) {
                count.set_text(&n.to_string());
                count.set_visible(n > 0);
            }
        }
    }

    fn refresh_header(self: &Rc<Self>) {
        let c = &self.chrome;
        let wb = self.state.borrow();
        self.window
            .set_title(&format!("{} — GLCode", wb.detection.name));
        c.project_label.set_text(&wb.detection.name);
        let kinds: Vec<&str> = wb.detection.kinds.iter().map(|k| k.label()).collect();
        let mut tip = String::new();
        if wb.custom_project_title.is_some() && wb.detection.name != wb.default_project_name {
            tip.push_str(&format!(
                "{} ({})\n",
                wb.detection.name, wb.default_project_name
            ));
        }
        tip.push_str(&format!(
            "{}\n{}",
            wb.workspace_root.display(),
            if kinds.is_empty() {
                "Workspace".to_string()
            } else {
                kinds.join(" · ")
            }
        ));
        c.project_btn.set_tooltip_text(Some(&tip));

        match wb.git_branch.as_deref().filter(|b| !b.trim().is_empty()) {
            Some(branch) => {
                let (ah, bh) = wb
                    .current_branch_detail()
                    .map(|b| (b.ahead, b.behind))
                    .unwrap_or((0, 0));
                let mut display = branch.to_string();
                if ah > 0 {
                    display.push_str(&format!(" ↑{ah}"));
                }
                if bh > 0 {
                    display.push_str(&format!(" ↓{bh}"));
                }
                c.branch_label.set_text(&display);
                c.status_branch_label.set_text(&display);
                c.branch_btn.set_tooltip_text(Some(&format!(
                    "{} ({})",
                    wb.l10n.t("git-branches"),
                    wb.keymap
                        .shortcut_for("glcode.gitBranches")
                        .unwrap_or("Ctrl+Shift+`")
                )));
                c.branch_btn.show();
                c.status_branch_btn.show();
            }
            None => {
                c.branch_btn.hide();
                c.status_branch_btn.hide();
            }
        }

        // Run & Build configurations toolbar
        let all_cfgs = wb.all_run_configurations();
        let active_cfg = wb
            .active_run_config_id
            .as_deref()
            .and_then(|id| all_cfgs.iter().find(|cfg| cfg.id == id))
            .or_else(|| all_cfgs.first());
        if let Some(cfg) = active_cfg {
            c.run_cfg_label.set_text(&cfg.name);
            let cfg_tip = format!("{}\n$ {}", cfg.name, cfg.command_preview());
            c.run_cfg_btn.set_tooltip_text(Some(&cfg_tip));
            let run_tip = match wb.keymap.shortcut_for("glcode.run") {
                Some(sc) => format!("{} '{}'  ({sc})", wb.l10n.t("action-run"), cfg.name),
                None => format!("{} '{}'", wb.l10n.t("action-run"), cfg.name),
            };
            c.run_btn.set_tooltip_text(Some(&run_tip));
        } else {
            c.run_cfg_label.set_text(&wb.l10n.t("rc-edit-configs"));
            c.run_cfg_btn
                .set_tooltip_text(Some(&wb.l10n.t("ui-no-run-configs")));
            c.run_btn
                .set_tooltip_text(Some(&wb.l10n.t("rc-edit-configs")));
        }
        let build_cfg = wb.default_build_configuration();
        let build_tip = match (build_cfg, wb.keymap.shortcut_for("glcode.buildProject")) {
            (Some(b), Some(sc)) => format!(
                "{} '{}'  ({sc})\n$ {}",
                wb.l10n.t("rc-build-project"),
                b.name,
                b.command_preview()
            ),
            (Some(b), None) => format!(
                "{} '{}'\n$ {}",
                wb.l10n.t("rc-build-project"),
                b.name,
                b.command_preview()
            ),
            (None, Some(sc)) => format!("{}  ({sc})", wb.l10n.t("rc-build-project")),
            (None, None) => wb.l10n.t("rc-build-project"),
        };
        c.build_btn.set_tooltip_text(Some(&build_tip));
        c.run_btn.set_sensitive(true);
        c.build_btn.set_sensitive(true);
        let is_running = self.run_proc.is_running();
        c.stop_btn.set_sensitive(is_running);
        self.panels.run_stop_btn.set_sensitive(is_running);

        // Theme checks
        for (id, img) in &c.theme_checks {
            img.set_opacity(if *id == wb.theme.id { 1.0 } else { 0.0 });
        }

        // Trust
        let restricted = wb.trust_state != ProjectTrustState::Trusted;
        c.banner
            .set_reveal_child(restricted && !self.banner_dismissed.get());
        c.status_trust.set_visible(restricted);
        c.settings_trust.set_visible(restricted);

        // Recent projects popover (custom titles + Open in New Window / Rename / Remove buttons)
        for child in c.project_list.children() {
            c.project_list.remove(&child);
        }
        let current = wb.workspace_root.to_string_lossy().to_string();
        let recent = wb.state_db.list_recent_projects(16).unwrap_or_default();
        let muted = wb.theme.ui.text_muted.clone();
        let warn_hex = wb.theme.ui.warning.clone();
        let new_win_tip = wb.l10n.t("ui-open-new-window");
        let rename_tip = wb.l10n.t("project-rename");
        let remove_tip = wb.l10n.t("project-remove-recent");
        let missing_lbl = wb.l10n.t("project-missing");
        let scale = self.window.scale_factor();
        drop(wb);

        for p in recent.iter().filter(|p| p.path != current).take(10) {
            let exists = Path::new(&p.path).is_dir();
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            h.set_margin_start(8);
            h.set_margin_end(4);
            h.set_margin_top(4);
            h.set_margin_bottom(4);
            let v = gtk::Box::new(gtk::Orientation::Vertical, 1);

            let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let display = p.display_name();
            let n = gtk::Label::new(Some(display));
            n.set_halign(gtk::Align::Start);
            n.set_ellipsize(pango::EllipsizeMode::End);
            n.set_max_width_chars(24);
            add_class(&n, "glc-bold");
            if !exists {
                add_class(&n, "glc-muted");
            }
            title_row.pack_start(&n, false, false, 0);
            if p.custom_title.is_some() && display != p.name {
                let orig = gtk::Label::new(None);
                orig.set_markup(&format!(
                    "<span foreground='{muted}' size='small'>({})</span>",
                    glib::markup_escape_text(&p.name)
                ));
                orig.set_ellipsize(pango::EllipsizeMode::End);
                orig.set_max_width_chars(14);
                title_row.pack_start(&orig, false, false, 0);
            }
            if !exists {
                let badge = gtk::Label::new(None);
                badge.set_markup(&format!(
                    "<span foreground='{warn_hex}' size='small'>{}</span>",
                    glib::markup_escape_text(&missing_lbl)
                ));
                title_row.pack_start(&badge, false, false, 0);
            }

            let path = gtk::Label::new(None);
            path.set_markup(&format!(
                "<span foreground='{muted}' size='small'>{}</span>",
                glib::markup_escape_text(&p.path)
            ));
            path.set_halign(gtk::Align::Start);
            path.set_ellipsize(pango::EllipsizeMode::Middle);
            path.set_max_width_chars(34);
            v.pack_start(&title_row, false, false, 0);
            v.pack_start(&path, false, false, 0);
            h.pack_start(&v, true, true, 0);

            let rm_btn = gtk::Button::new();
            add_class(&rm_btn, "glc-icon");
            rm_btn.set_relief(gtk::ReliefStyle::None);
            rm_btn.set_valign(gtk::Align::Center);
            rm_btn.set_can_focus(false);
            rm_btn.add(&icon_image(IconId::Close, &muted, 12, scale));
            rm_btn.set_tooltip_text(Some(&remove_tip));
            {
                let app = Rc::clone(self);
                let dir = PathBuf::from(&p.path);
                rm_btn.connect_clicked(move |_| {
                    let _ = app.state.borrow().state_db.remove_recent_project(&dir);
                    let app = Rc::clone(&app);
                    glib::idle_add_local_once(move || app.refresh_header());
                });
            }
            h.pack_end(&rm_btn, false, false, 0);

            let ren_btn = gtk::Button::new();
            add_class(&ren_btn, "glc-icon");
            ren_btn.set_relief(gtk::ReliefStyle::None);
            ren_btn.set_valign(gtk::Align::Center);
            ren_btn.set_can_focus(false);
            ren_btn.add(&icon_image(IconId::Pencil, &muted, 13, scale));
            ren_btn.set_tooltip_text(Some(&rename_tip));
            {
                let app = Rc::clone(self);
                let dir = PathBuf::from(&p.path);
                let initial = p.display_name().to_string();
                ren_btn.connect_clicked(move |_| {
                    if let Some(pop) = app.chrome.project_btn.popover() {
                        pop.popdown();
                    }
                    let app = Rc::clone(&app);
                    let dir = dir.clone();
                    let initial = initial.clone();
                    glib::idle_add_local_once(move || {
                        let (l10n, title_str, hint_str) = {
                            let wb = app.state.borrow();
                            (
                                wb.l10n.clone(),
                                wb.l10n.t("project-rename-title"),
                                wb.l10n.t("project-rename-hint"),
                            )
                        };
                        if let Some(raw) = tab_groups::prompt_text_dialog(
                            &app.window,
                            &l10n,
                            &title_str,
                            &hint_str,
                            &initial,
                            true,
                        ) {
                            let opt = (!raw.trim().is_empty()).then_some(raw.as_str());
                            let _ = app.state.borrow().state_db.set_project_title(&dir, opt);
                            app.refresh_header();
                        }
                    });
                });
            }
            h.pack_end(&ren_btn, false, false, 0);

            if exists {
                let nw_btn = gtk::Button::new();
                add_class(&nw_btn, "glc-icon");
                nw_btn.set_relief(gtk::ReliefStyle::None);
                nw_btn.set_valign(gtk::Align::Center);
                nw_btn.set_can_focus(false);
                nw_btn.add(&icon_image(IconId::ExternalLink, &muted, 14, scale));
                nw_btn.set_tooltip_text(Some(&new_win_tip));
                {
                    let app = Rc::clone(self);
                    let dir = PathBuf::from(&p.path);
                    nw_btn.connect_clicked(move |_| {
                        if let Some(pop) = app.chrome.project_btn.popover() {
                            pop.popdown();
                        }
                        app.open_project_in_new_window(&dir);
                    });
                }
                h.pack_end(&nw_btn, false, false, 0);
            }

            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&p.path);
            row.add(&h);
            c.project_list.add(&row);
        }
        c.project_list.show_all();
        c.project_recent_title
            .set_visible(!c.project_list.children().is_empty());
    }

    pub fn refresh_editor_chrome(self: &Rc<Self>) {
        self.refresh_tabs();
        self.refresh_breadcrumbs();
        self.refresh_status();
        self.refresh_lsp_status();
        self.editor.canvas.queue_draw();
        self.markdown.sync_view(self);
        let is_split = self.state.borrow().layout.editor_split != SplitOrientation::Single;
        self.chrome.split_swap_btn.set_sensitive(is_split);
        self.chrome.split_unsplit_btn.set_sensitive(is_split);
        if self.editor.split_box.is_visible() {
            self.editor.sync_split_chrome(self);
            self.editor.split_canvas.queue_draw();
        }
    }

    fn refresh_lsp_status(&self) {
        let wb = self.state.borrow();
        let label = match wb.active_tab() {
            Some(t) => {
                let lang = code_sense::editor_lang_to_lsp_id(t.doc.language);
                if let Some(st) = wb.lsp.active_status_for(lang) {
                    let dot = match st.state {
                        glcode_lsp::ServerState::Ready => "✓",
                        glcode_lsp::ServerState::Starting => "…",
                        glcode_lsp::ServerState::Unavailable => "·",
                        glcode_lsp::ServerState::Failed => "!",
                    };
                    format!("LSP: {} {dot}", st.display_name)
                } else {
                    "Code Sense".to_string()
                }
            }
            None => "Code Sense".to_string(),
        };
        self.chrome.status_lsp_label.set_text(&label);
    }

    fn refresh_tabs(self: &Rc<Self>) {
        const EDITOR_TAB_DND: &str = "application/x-glcode-editor-tab";
        struct TabSnap {
            rel: String,
            dirty: bool,
            pinned: bool,
            group_id: Option<String>,
        }
        let (sig, tabs, groups, active, close_tip, unpin_tip) = {
            let wb = self.state.borrow();
            // The primary pane's tab, also while the split pane lends the active one.
            let active = self.editor.primary_tab_index(&wb);
            let tabs: Vec<TabSnap> = wb
                .open_tabs
                .iter()
                .map(|t| TabSnap {
                    rel: t.rel_path.clone(),
                    dirty: t.doc.dirty,
                    pinned: t.pinned,
                    group_id: t.group_id.clone(),
                })
                .collect();
            let groups = wb.tab_groups.clone();
            let close_sc = wb.keymap.shortcut_for("glcode.closeTab").unwrap_or("");
            let close_tip = if close_sc.is_empty() {
                wb.l10n.t("ui-close")
            } else {
                format!("{}  ({close_sc})", wb.l10n.t("ui-close"))
            };
            let unpin_tip = wb.l10n.t("tab-unpin");
            let groups_sig = groups
                .iter()
                .map(|g| format!("{}:{}:{}:{}", g.id, g.name, g.color, g.collapsed))
                .collect::<Vec<_>>()
                .join(",");
            let tabs_sig = tabs
                .iter()
                .map(|t| {
                    format!(
                        "{}:{}:{}:{}",
                        t.rel,
                        t.dirty,
                        t.pinned,
                        t.group_id.as_deref().unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join(";");
            let sig = format!(
                "{}|{}|{}|{}|{}|{}",
                active, wb.theme.id, close_tip, unpin_tip, groups_sig, tabs_sig
            );
            (sig, tabs, groups, active, close_tip, unpin_tip)
        };
        if *self.tabs_signature.borrow() == sig {
            return;
        }
        *self.tabs_signature.borrow_mut() = sig;

        let strip = &self.chrome.tab_strip;
        for child in strip.children() {
            strip.remove(&child);
        }
        let tab_targets = [gtk::TargetEntry::new(
            EDITOR_TAB_DND,
            gtk::TargetFlags::SAME_APP,
            0,
        )];
        let tab_count = tabs.len();
        let scale = self.window.scale_factor();
        let muted = self.tint_hex(Tint::Muted);
        let accent = self.tint_hex(Tint::Accent);
        let mut active_widget: Option<gtk::EventBox> = None;
        let mut prev_group_id: Option<&str> = None;

        for (idx, tab) in tabs.iter().enumerate() {
            let cur_gid = tab.group_id.as_deref();
            if cur_gid != prev_group_id {
                if let Some(gid) = cur_gid {
                    if let Some(group) = groups.iter().find(|g| g.id == gid) {
                        let member_count = tabs
                            .iter()
                            .filter(|t| t.group_id.as_deref() == Some(gid))
                            .count();
                        let app_toggle = Rc::clone(self);
                        let gid_toggle = gid.to_string();
                        let app_ctx = Rc::clone(self);
                        let gid_ctx = gid.to_string();
                        let chip = tab_groups::build_group_chip(
                            group,
                            member_count,
                            false,
                            scale,
                            move || app_toggle.toggle_editor_tab_group_collapsed(&gid_toggle),
                            move |ev| {
                                editor_menu::show_tab_group_context_menu(&app_ctx, &gid_ctx, ev)
                            },
                        );
                        // Allow dropping an editor tab directly onto a group chip to add it to that group.
                        chip.drag_dest_set(
                            gtk::DestDefaults::empty(),
                            &tab_targets,
                            gdk::DragAction::MOVE,
                        );
                        chip.connect_drag_motion(move |w, ctx, _, _, time| {
                            add_class(w, "glc-tab-drop-after");
                            ctx.drag_status(gdk::DragAction::MOVE, time);
                            true
                        });
                        chip.connect_drag_leave(move |w, _, _| {
                            w.style_context().remove_class("glc-tab-drop-after");
                        });
                        chip.connect_drag_drop(move |w, ctx, _, _, time| {
                            w.style_context().remove_class("glc-tab-drop-after");
                            w.drag_get_data(ctx, &gdk::Atom::intern(EDITOR_TAB_DND), time);
                            true
                        });
                        {
                            let app = Rc::clone(self);
                            let gid_drop = gid.to_string();
                            chip.connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                                w.stop_signal_emission_by_name("drag-data-received");
                                w.style_context().remove_class("glc-tab-drop-after");
                                let from = std::str::from_utf8(&data.data())
                                    .ok()
                                    .and_then(|s| s.parse::<usize>().ok());
                                ctx.drag_finish(from.is_some(), false, time);
                                if let Some(from) = from {
                                    let app = Rc::clone(&app);
                                    let gid_drop = gid_drop.clone();
                                    glib::idle_add_local_once(move || {
                                        app.assign_editor_tab_to_group(from, &gid_drop);
                                    });
                                }
                            });
                        }
                        strip.pack_start(&chip, false, false, 0);
                    }
                }
                prev_group_id = cur_gid;
            }

            let group_opt = cur_gid.and_then(|gid| groups.iter().find(|g| g.id == gid));
            if group_opt.is_some_and(|g| g.collapsed) {
                continue;
            }

            let rel = &tab.rel;
            let name = rel.rsplit('/').next().unwrap_or(rel);
            let duplicate = tabs
                .iter()
                .filter(|t| t.rel.rsplit('/').next() == Some(name))
                .count()
                > 1;
            let color = file_type_color(name);
            let ev = gtk::EventBox::new();
            ev.add_events(gdk::EventMask::BUTTON_PRESS_MASK | gdk::EventMask::BUTTON_RELEASE_MASK);
            add_class(&ev, "glc-tab");
            if idx == active {
                add_class(&ev, "glc-active");
            }
            if tab.pinned {
                add_class(&ev, "glc-tab-pinned");
            }
            if let Some(group) = group_opt {
                add_class(&ev, "glc-tab-grouped");
                tab_groups::style_grouped_tab(&ev, &group.color);
            }
            ev.set_tooltip_text(Some(rel));
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            h.set_margin_start(12);
            h.set_margin_end(6);
            h.set_size_request(-1, 36);
            h.pack_start(
                &icon_image(IconId::FileCode, color, 14, scale),
                false,
                false,
                0,
            );
            let lbl = gtk::Label::new(None);
            let mut markup = glib::markup_escape_text(name).to_string();
            if duplicate {
                let dir = rel.rsplit('/').nth(1).unwrap_or("");
                markup.push_str(&format!(
                    " <span foreground='{muted}' size='small'>{}</span>",
                    glib::markup_escape_text(dir)
                ));
            }
            lbl.set_markup(&markup);
            h.pack_start(&lbl, false, false, 0);
            if tab.dirty {
                let dot = gtk::Label::new(Some("●"));
                add_class(&dot, "glc-dirty");
                h.pack_start(&dot, false, false, 0);
            }

            let action_btn = gtk::Button::new();
            add_class(&action_btn, "glc-tiny");
            action_btn.set_relief(gtk::ReliefStyle::None);
            action_btn.set_can_focus(false);
            action_btn.set_valign(gtk::Align::Center);
            if tab.pinned {
                action_btn.add(&icon_image(IconId::Pin, &accent, 12, scale));
                action_btn.set_tooltip_text(Some(&unpin_tip));
                let app = Rc::clone(self);
                action_btn.connect_clicked(move |_| {
                    let app = Rc::clone(&app);
                    glib::idle_add_local_once(move || app.toggle_pin_editor_tab(idx));
                });
            } else {
                action_btn.add(&icon_image(IconId::Close, &muted, 12, scale));
                action_btn.set_tooltip_text(Some(&close_tip));
                let app = Rc::clone(self);
                action_btn.connect_clicked(move |_| {
                    let app = Rc::clone(&app);
                    glib::idle_add_local_once(move || app.close_tab(idx));
                });
            }
            h.pack_start(&action_btn, false, false, 0);
            ev.add(&h);

            // Drag-and-drop reordering for editor tabs (activate on button release when not dragged).
            let is_pinned = tab.pinned;
            let target_group = tab.group_id.clone();
            let was_dragged = Rc::new(Cell::new(false));
            let drop_after = Rc::new(Cell::new(false));
            ev.drag_source_set(
                gdk::ModifierType::BUTTON1_MASK,
                &tab_targets,
                gdk::DragAction::MOVE,
            );
            ev.drag_dest_set(
                gtk::DestDefaults::empty(),
                &tab_targets,
                gdk::DragAction::MOVE,
            );
            {
                let app = Rc::clone(self);
                let was_dragged = Rc::clone(&was_dragged);
                ev.connect_button_press_event(move |_, e| match e.button() {
                    1 => {
                        was_dragged.set(false);
                        glib::Propagation::Proceed
                    }
                    2 => {
                        if e.event_type() == gdk::EventType::ButtonPress && !is_pinned {
                            let app = Rc::clone(&app);
                            glib::idle_add_local_once(move || app.close_tab(idx));
                        }
                        glib::Propagation::Stop
                    }
                    3 => {
                        if e.event_type() == gdk::EventType::ButtonPress {
                            editor_menu::show_tab_context_menu(&app, idx, e);
                        }
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                });
            }
            {
                let app = Rc::clone(self);
                let was_dragged = Rc::clone(&was_dragged);
                ev.connect_button_release_event(move |w, e| {
                    if e.button() == 1 && !was_dragged.get() {
                        let (x, y) = e.position();
                        let a = w.allocation();
                        if x >= 0.0 && y >= 0.0 && x <= a.width() as f64 && y <= a.height() as f64 {
                            app.activate_tab(idx);
                            return glib::Propagation::Stop;
                        }
                    }
                    glib::Propagation::Proceed
                });
            }
            {
                let app = Rc::clone(self);
                let was_dragged = Rc::clone(&was_dragged);
                let drag_label = name.to_string();
                let drag_tint = color.to_string();
                ev.connect_drag_begin(move |w, ctx| {
                    was_dragged.set(true);
                    add_class(w, "glc-tab-dragging");
                    if let Some(icon) =
                        project_dnd::tab_drag_icon(&app, IconId::FileCode, &drag_tint, &drag_label)
                    {
                        ctx.drag_set_icon_surface(&icon);
                    }
                });
            }
            ev.connect_drag_end(move |w, _| {
                w.style_context().remove_class("glc-tab-dragging");
            });
            ev.connect_drag_data_get(move |_, _, data, _, _| {
                let payload = idx.to_string();
                data.set(&gdk::Atom::intern(EDITOR_TAB_DND), 8, payload.as_bytes());
            });
            {
                let drop_after = Rc::clone(&drop_after);
                ev.connect_drag_motion(move |w, ctx, x, _, time| {
                    let after = x >= w.allocated_width() / 2;
                    drop_after.set(after);
                    set_class(w, "glc-tab-drop-before", !after);
                    set_class(w, "glc-tab-drop-after", after);
                    ctx.drag_status(gdk::DragAction::MOVE, time);
                    true
                });
            }
            ev.connect_drag_leave(move |w, _, _| {
                w.style_context().remove_class("glc-tab-drop-before");
                w.style_context().remove_class("glc-tab-drop-after");
            });
            ev.connect_drag_drop(move |w, ctx, _, _, time| {
                w.style_context().remove_class("glc-tab-drop-before");
                w.style_context().remove_class("glc-tab-drop-after");
                w.drag_get_data(ctx, &gdk::Atom::intern(EDITOR_TAB_DND), time);
                true
            });
            {
                let app = Rc::clone(self);
                let drop_after = Rc::clone(&drop_after);
                ev.connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                    w.stop_signal_emission_by_name("drag-data-received");
                    w.style_context().remove_class("glc-tab-drop-before");
                    w.style_context().remove_class("glc-tab-drop-after");
                    let from = std::str::from_utf8(&data.data())
                        .ok()
                        .and_then(|s| s.parse::<usize>().ok());
                    let ok = from.is_some();
                    ctx.drag_finish(ok, false, time);
                    if let Some(from) = from {
                        if from != idx {
                            let to = crate::workbench::compute_tab_drop_index(
                                from,
                                idx,
                                drop_after.get(),
                                tab_count,
                            );
                            let app = Rc::clone(&app);
                            let adopt = target_group.clone();
                            glib::idle_add_local_once(move || {
                                app.move_editor_tab_with_group(from, to, Some(adopt));
                            });
                        }
                    }
                });
            }
            strip.pack_start(&ev, false, false, 0);
            if idx == active {
                active_widget = Some(ev);
            }
        }
        strip.show_all();
        if let Some(w) = active_widget {
            let sw = self.chrome.tab_scroll.clone();
            glib::idle_add_local_once(move || {
                let a = w.allocation();
                sw.hadjustment()
                    .clamp_page(a.x() as f64, (a.x() + a.width()) as f64);
            });
        }
    }

    fn refresh_breadcrumbs(&self) {
        let bc = &self.chrome.breadcrumbs;
        for child in bc.children() {
            bc.remove(&child);
        }
        let wb = self.state.borrow();
        let Some(tab) = wb.open_tabs.get(self.editor.primary_tab_index(&wb)) else {
            self.chrome.breadcrumbs_wrap.hide();
            return;
        };
        self.chrome.breadcrumbs_wrap.show();
        bc.show();
        let mut parts: Vec<String> = tab.rel_path.split('/').map(str::to_string).collect();
        let symbols: Vec<String> = tab.doc.breadcrumbs().into_iter().map(|b| b.name).collect();
        let path_len = parts.len();
        parts.extend(symbols);
        let n = parts.len();
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                let sep = gtk::Label::new(Some("›"));
                bc.pack_start(&sep, false, false, 0);
            }
            let lbl = gtk::Label::new(Some(part));
            if i == n - 1 {
                add_class(&lbl, "glc-crumb-last");
            }
            if i == path_len - 1 && i != n - 1 {
                add_class(&lbl, "glc-crumb-last");
            }
            bc.pack_start(&lbl, false, false, 0);
        }
        if tab.doc.is_large_file() || tab.doc.read_only {
            let pill = gtk::Label::new(Some(&wb.l10n.t("ui-read-only")));
            add_class(&pill, "glc-pill");
            add_class(&pill, "glc-warning");
            pill.set_margin_start(10);
            bc.pack_start(&pill, false, false, 0);
        }
        bc.show_all();
    }

    fn refresh_status(&self) {
        let c = &self.chrome;
        let wb = self.state.borrow();
        c.status_msg.set_text(&wb.status_message);
        c.status_msg.set_tooltip_text(Some(&wb.status_message));
        match wb.active_tab() {
            Some(t) => {
                let primary = t.doc.cursors.primary();
                let (ln, col) = t.doc.buffer.byte_to_line_col(primary.head);
                let mut pos = format!("{}:{}", ln + 1, col + 1);
                if !primary.is_empty() {
                    let chars = t.doc.buffer.byte_to_char(primary.end())
                        - t.doc.buffer.byte_to_char(primary.start());
                    pos.push_str(&format!(" ({chars})"));
                }
                if t.doc.cursors.len() > 1 {
                    pos.push_str(&format!(" · {} carets", t.doc.cursors.len()));
                }
                c.status_pos_label.set_text(&pos);
                c.status_pos_btn.show();
                c.status_lang.set_text(wb.active_language_label());
                c.status_lang.show();
                let indent = match wb.indent_of(wb.active_tab) {
                    (tab_size, true) => format!("{tab_size} spaces"),
                    (_, false) => "Tab".to_string(),
                };
                c.status_indent.set_text(&indent);
                c.status_indent.show();
            }
            None => {
                c.status_pos_btn.hide();
                c.status_lang.hide();
                c.status_indent.hide();
            }
        }
    }

    // ---- Navigation / editing hooks used by sub-views ----

    pub fn open_file(self: &Rc<Self>, rel: &str, line: Option<u32>) {
        self.markdown.flush_wysiwyg_to_doc(self);
        let res = self.state.borrow_mut().open_file(rel, line);
        if let Err(err) = res {
            self.state.borrow_mut().status_message = err;
        }
        self.after_navigation();
    }

    pub fn set_markdown_mode(self: &Rc<Self>, mode: MarkdownViewMode) {
        self.markdown.flush_wysiwyg_to_doc(self);
        self.state.borrow_mut().set_markdown_view_mode(mode);
        self.refresh_editor_chrome();
        match mode {
            MarkdownViewMode::Wysiwyg => self.markdown.focus_active_editor(mode),
            MarkdownViewMode::Source | MarkdownViewMode::LiveSplit => {
                self.editor.canvas.grab_focus();
            }
            MarkdownViewMode::Preview => {}
        }
    }

    pub fn after_navigation(self: &Rc<Self>) {
        // A jump within the split pane's file stays in that pane.
        let in_split_file = {
            let mut wb = self.state.borrow_mut();
            let shown = self.editor.shown_tabs(&wb);
            wb.refresh_in_file_matches_if_stale(&shown);
            wb.ensure_active_blame();
            let in_split_file =
                self.editor.editing_split.get() && wb.secondary_tab == Some(wb.active_tab);
            if in_split_file {
                self.editor.reveal_split_caret(&wb);
            }
            in_split_file
        };
        if !in_split_file {
            self.editor.reset_horizontal_scroll();
        }
        self.refresh_editor_chrome();
        panels::refresh_structure(self);
        if self.state.borrow().project_tree_mode == crate::workbench::ProjectTreeMode::OpenOnly {
            panels::refresh_project_tree(self);
        } else {
            panels::reveal_active_in_tree(self);
        }
        let focus_wysiwyg = {
            let wb = self.state.borrow();
            wb.active_markdown_studio_enabled()
                && wb.markdown_view_mode == MarkdownViewMode::Wysiwyg
        };
        if in_split_file {
            self.editor.split_canvas.grab_focus();
        } else if focus_wysiwyg {
            self.markdown.focus_active_editor(MarkdownViewMode::Wysiwyg);
        } else {
            self.editor.canvas.grab_focus();
        }
    }

    pub fn after_edit(self: &Rc<Self>) {
        {
            let mut wb = self.state.borrow_mut();
            wb.recompute_active_gutter_diff();
            let shown = self.editor.shown_tabs(&wb);
            wb.refresh_in_file_matches_if_stale(&shown);
            if self.editor.editing_split.get() {
                self.editor.reveal_split_caret(&wb);
            } else {
                self.editor.reveal_caret(&mut wb);
            }
        }
        self.refresh_editor_chrome();
        self.schedule_structure_refresh();
        self.schedule_auto_save();
    }

    pub fn after_cursor_move(self: &Rc<Self>, reveal: bool) {
        if reveal {
            if self.editor.editing_split.get() {
                let wb = self.state.borrow();
                self.editor.reveal_split_caret(&wb);
            } else {
                let mut wb = self.state.borrow_mut();
                self.editor.reveal_caret(&mut wb);
            }
        }
        self.refresh_breadcrumbs();
        self.refresh_status();
        self.editor.canvas.queue_draw();
        if self.editor.split_box.is_visible() {
            self.editor.split_canvas.queue_draw();
        }
    }

    fn schedule_auto_save(self: &Rc<Self>) {
        let delay_ms = self.state.borrow().settings.editor.auto_save_ms;
        if delay_ms == 0 {
            return;
        }
        let gen = self.auto_save_gen.get().wrapping_add(1);
        self.auto_save_gen.set(gen);
        let app = Rc::clone(self);
        glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
            if app.auto_save_gen.get() == gen {
                app.auto_save_dirty_tabs();
            }
        });
    }

    fn auto_save_dirty_tabs(self: &Rc<Self>) {
        self.markdown.flush_wysiwyg_to_doc(self);
        if self.state.borrow().settings.editor.auto_save_ms == 0 {
            return;
        }
        let report = self.state.borrow_mut().save_all_dirty_files();
        if !report.failed.is_empty() {
            self.refresh_status();
        }
        if report.saved.is_empty() {
            return;
        }
        self.after_batch_save(&report.saved, true);
    }

    fn save_all(self: &Rc<Self>) {
        self.markdown.flush_wysiwyg_to_doc(self);
        let report = self.state.borrow_mut().save_all_files();
        if !report.failed.is_empty() {
            self.refresh_status();
            let msg = report
                .failed
                .iter()
                .map(|(f, e)| format!("{f}: {e}"))
                .collect::<Vec<_>>()
                .join("\n");
            self.show_error_dialog(&self.t("ui-save-all"), &msg);
        }
        if report.saved.is_empty() {
            if report.failed.is_empty() {
                self.state.borrow_mut().status_message = self.t("ui-save-all");
                self.refresh_status();
            }
            return;
        }
        self.after_batch_save(&report.saved, false);
        if let Some(msg) = report.not_reformatted {
            self.state.borrow_mut().status_message = msg;
            self.refresh_status();
        }
    }

    fn after_batch_save(self: &Rc<Self>, saved: &[String], auto: bool) {
        self.fs_watch.saved(saved.to_vec());
        {
            let mut wb = self.state.borrow_mut();
            let prefix = if auto { "Auto-saved" } else { "Saved" };
            wb.status_message = if saved.len() == 1 {
                format!("{prefix} {}", saved[0])
            } else {
                format!("{prefix} {} files", saved.len())
            };
        }
        panels::refresh_todos(self);
        panels::refresh_endpoints(self);
        panels::refresh_git(self);
        self.refresh_git_badge();
        panels::refresh_project_tree(self);
        self.refresh_header();
        self.refresh_editor_chrome();
    }

    fn schedule_structure_refresh(self: &Rc<Self>) {
        if self.structure_pending.replace(true) {
            return;
        }
        let app = Rc::clone(self);
        glib::timeout_add_local_once(Duration::from_millis(700), move || {
            app.structure_pending.set(false);
            panels::refresh_structure(&app);
        });
    }

    fn activate_tab(self: &Rc<Self>, idx: usize) {
        self.markdown.flush_wysiwyg_to_doc(self);
        {
            let mut wb = self.state.borrow_mut();
            if idx >= wb.open_tabs.len() {
                return;
            }
            wb.active_tab = idx;
            wb.ensure_active_tab_group_expanded();
        }
        self.sync_external_changes();
        self.after_navigation();
    }

    fn sync_external_changes(self: &Rc<Self>) {
        let report = if let Some(delta) = self.fs_watch.drain_merged() {
            self.state.borrow_mut().apply_external_fs_delta(delta)
        } else {
            self.state.borrow_mut().sync_open_tabs_and_git_meta()
        };
        self.apply_disk_sync_report(&report);
    }

    /// Runs an immediate synchronous workspace + Git check (used when switching to Changed mode
    /// or opening the Git panel so the list is guaranteed fresh on that exact frame).
    /// Returns `true` if changes were applied and the project tree was refreshed.
    pub(crate) fn sync_external_changes_now(self: &Rc<Self>) -> bool {
        let _ = self.fs_watch.drain_merged();
        let report = self
            .state
            .borrow_mut()
            .sync_external_changes_and_git_status();
        self.adopt_workbench_fs_baseline();
        let refreshed_tree = report.fs_changed
            || report.git_changed
            || !report.reloaded_tabs.is_empty()
            || !report.closed_tabs.is_empty();
        self.apply_disk_sync_report(&report);
        refreshed_tree
    }

    pub(crate) fn resync_fs_watcher(&self) {
        let cfg = self.state.borrow().scan_config();
        self.fs_watch.resync(cfg);
    }

    /// Hands the workbench's baseline to the background watcher after the workbench has just
    /// scanned the tree itself. A resync would walk the tree again and report what the
    /// workbench has already applied (after a Git checkout: every file it changed); changes
    /// made since the workbench's scan are still reported.
    fn adopt_workbench_fs_baseline(&self) {
        let (seed, cfg) = {
            let wb = self.state.borrow();
            (wb.seeded_watcher(), wb.scan_config())
        };
        if seed.is_seeded() {
            self.fs_watch.switch_root(seed, cfg);
        } else {
            self.fs_watch.resync(cfg);
        }
    }

    /// Full unconditional synchronization from disk ("Reload All from Disk" / `Ctrl+Alt+Y`):
    /// refreshes file tree, index, open clean tabs, Git status/graph/branches, and Services.
    pub(crate) fn synchronize_from_disk(self: &Rc<Self>) {
        let _ = self.fs_watch.drain_merged();
        self.state.borrow_mut().reload_from_disk();
        self.adopt_workbench_fs_baseline();
        self.refresh_all();
        self.editor.canvas.queue_draw();
        if self.editor.split_box.is_visible() {
            self.editor.split_canvas.queue_draw();
        }
    }

    /// After an instant open from the index cache: verifies the tree, TODOs and Git off the UI
    /// thread, then swaps the results in and seeds the file watcher with the verified baseline.
    pub(crate) fn start_deferred_verification(self: &Rc<Self>) {
        let Some(job) = self.state.borrow().deferred_verification_job() else {
            return;
        };
        let root = self.state.borrow().workspace_root.clone();
        startup::mark("verification started");
        bg::run(self, job, move |app, result| {
            // The project was switched while verifying: the result belongs to the old one.
            if app.state.borrow().workspace_root != root {
                return;
            }
            let report = app.state.borrow_mut().apply_deferred_verification(result);
            let (seed, cfg) = {
                let wb = app.state.borrow();
                (wb.seeded_watcher(), wb.scan_config())
            };
            app.fs_watch.switch_root(seed, cfg);
            app.apply_disk_sync_report(&report);
            panels::refresh_todos(app);
            app.refresh_status();
            startup::mark("verification applied");
        });
    }

    fn apply_disk_sync_report(self: &Rc<Self>, report: &crate::workbench::DiskSyncReport) {
        if !report.any_change() {
            return;
        }
        if !report.reloaded_tabs.is_empty() || !report.closed_tabs.is_empty() {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
            panels::refresh_structure(self);
        } else if !report.dirty_conflicts.is_empty() {
            self.refresh_status();
        }
        if report.fs_changed
            || report.git_changed
            || !report.reloaded_tabs.is_empty()
            || !report.closed_tabs.is_empty()
        {
            self.refresh_header();
            self.refresh_tools();
            panels::refresh_project_tree(self);
            self.editor.canvas.queue_draw();
            if self.editor.split_box.is_visible() {
                self.editor.split_canvas.queue_draw();
            }
        }
    }

    fn cycle_tab(self: &Rc<Self>, delta: i32) {
        let (len, active) = {
            let wb = self.state.borrow();
            (wb.open_tabs.len() as i32, wb.active_tab as i32)
        };
        if len > 1 {
            self.activate_tab((active + delta).rem_euclid(len) as usize);
        }
    }

    fn close_tab(self: &Rc<Self>, idx: usize) {
        self.markdown.flush_wysiwyg_to_doc(self);
        let (dirty, name) = {
            let wb = self.state.borrow();
            match wb.open_tabs.get(idx) {
                Some(t) => (t.doc.dirty, t.rel_path.clone()),
                None => return,
            }
        };
        if dirty {
            let dialog = gtk::MessageDialog::new(
                Some(&self.window),
                gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
                gtk::MessageType::Question,
                gtk::ButtonsType::None,
                &name,
            );
            dialog.set_secondary_text(Some(&self.t("ui-save-changes")));
            dialog.add_button(&self.t("ui-cancel"), gtk::ResponseType::Cancel);
            dialog.add_button(&self.t("ui-dont-save"), gtk::ResponseType::No);
            dialog.add_button(&self.t("ui-save"), gtk::ResponseType::Yes);
            dialog.set_default_response(gtk::ResponseType::Yes);
            let resp = dialog.run();
            dialog.hide();
            unsafe {
                dialog.destroy();
            }
            // The dialog ran a nested main loop: timers may have closed or reordered tabs, so
            // find the tab again by path instead of trusting `idx`.
            let Some(cur_idx) = self
                .state
                .borrow()
                .open_tabs
                .iter()
                .position(|t| t.rel_path == name)
            else {
                return;
            };
            match resp {
                gtk::ResponseType::Yes => {
                    let res = self.state.borrow_mut().save_tab(cur_idx);
                    if res.is_ok() {
                        self.fs_watch.saved(vec![name.clone()]);
                    }
                    if let Err(err) = res {
                        self.refresh_status();
                        self.show_error_dialog(&self.t("ui-unsaved-title"), &err);
                        return;
                    }
                }
                gtk::ResponseType::No => {}
                _ => return,
            }
            {
                let mut wb = self.state.borrow_mut();
                wb.close_tab(cur_idx);
                wb.save_workspace_layout();
            }
            self.after_navigation();
            return;
        }
        {
            let mut wb = self.state.borrow_mut();
            wb.close_tab(idx);
            wb.save_workspace_layout();
        }
        self.after_navigation();
    }

    /// Makes sure no unsaved edits are lost before the window closes or the project changes.
    ///
    /// With auto-save on, dirty tabs are saved first. Anything still dirty (auto-save off, or
    /// a save failed) is listed in a Save All / Don't Save / Cancel dialog. Returns `false` when
    /// the caller must abort (Cancel, or Save All failed for some file).
    fn confirm_discard_unsaved(self: &Rc<Self>) -> bool {
        self.markdown.flush_wysiwyg_to_doc(self);
        if self.state.borrow().settings.editor.auto_save_ms > 0 {
            let _ = self.state.borrow_mut().save_all_dirty_files();
        }
        let dirty = self.state.borrow().dirty_tab_paths();
        if dirty.is_empty() {
            return true;
        }
        let mut listed: Vec<String> = dirty.iter().take(8).cloned().collect();
        if dirty.len() > listed.len() {
            listed.push(format!("… (+{})", dirty.len() - listed.len()));
        }
        let detail = self
            .state
            .borrow()
            .l10n
            .t_args("ui-unsaved-detail", &[("files", &listed.join(", "))]);
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Warning,
            gtk::ButtonsType::None,
            &self.t("ui-unsaved-title"),
        );
        dialog.set_secondary_text(Some(&detail));
        dialog.add_button(&self.t("ui-cancel"), gtk::ResponseType::Cancel);
        dialog.add_button(&self.t("ui-dont-save"), gtk::ResponseType::No);
        dialog.add_button(&self.t("ui-save-all-btn"), gtk::ResponseType::Yes);
        dialog.set_default_response(gtk::ResponseType::Yes);
        let resp = dialog.run();
        dialog.hide();
        unsafe {
            dialog.destroy();
        }
        match resp {
            gtk::ResponseType::Yes => {
                let report = self.state.borrow_mut().save_all_dirty_files();
                self.refresh_status();
                if report.failed.is_empty() {
                    true
                } else {
                    let msg = report
                        .failed
                        .iter()
                        .map(|(f, e)| format!("{f}: {e}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.show_error_dialog(&self.t("ui-unsaved-title"), &msg);
                    false
                }
            }
            gtk::ResponseType::No => true,
            _ => false,
        }
    }

    fn show_error_dialog(&self, title: &str, detail: &str) {
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Error,
            gtk::ButtonsType::Ok,
            title,
        );
        dialog.set_secondary_text(Some(detail));
        dialog.run();
        dialog.hide();
        unsafe {
            dialog.destroy();
        }
    }

    fn close_tabs_by_rel_paths(self: &Rc<Self>, targets: Vec<String>) {
        for rel in targets {
            let pos = self
                .state
                .borrow()
                .open_tabs
                .iter()
                .position(|t| t.rel_path == rel);
            if let Some(idx) = pos {
                self.close_tab(idx);
            }
        }
    }

    pub fn close_other_tabs(self: &Rc<Self>, keep_idx: usize) {
        let targets: Vec<String> = self
            .state
            .borrow()
            .open_tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i != keep_idx && !t.pinned)
            .map(|(_, t)| t.rel_path.clone())
            .collect();
        self.close_tabs_by_rel_paths(targets);
    }

    pub fn close_unpinned_tabs(self: &Rc<Self>) {
        let targets: Vec<String> = self
            .state
            .borrow()
            .open_tabs
            .iter()
            .filter(|t| !t.pinned)
            .map(|t| t.rel_path.clone())
            .collect();
        self.close_tabs_by_rel_paths(targets);
    }

    pub fn close_all_tabs(self: &Rc<Self>) {
        let targets: Vec<String> = self
            .state
            .borrow()
            .open_tabs
            .iter()
            .map(|t| t.rel_path.clone())
            .collect();
        self.close_tabs_by_rel_paths(targets);
    }

    pub fn close_editor_tab_group(self: &Rc<Self>, gid: &str) {
        let targets: Vec<String> = self
            .state
            .borrow()
            .open_tabs
            .iter()
            .filter(|t| t.group_id.as_deref() == Some(gid))
            .map(|t| t.rel_path.clone())
            .collect();
        self.close_tabs_by_rel_paths(targets);
    }

    pub fn move_editor_tab_with_group(
        self: &Rc<Self>,
        from: usize,
        to: usize,
        adopt_group: Option<Option<String>>,
    ) {
        let moved = {
            let mut wb = self.state.borrow_mut();
            let moved = wb.move_tab_with_group(from, to, adopt_group);
            if moved {
                wb.save_workspace_layout();
            }
            moved
        };
        if moved {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub fn toggle_pin_editor_tab(self: &Rc<Self>, idx: usize) {
        let changed = {
            let mut wb = self.state.borrow_mut();
            let res = wb.toggle_pin_tab(idx).is_some();
            if res {
                wb.save_workspace_layout();
            }
            res
        };
        if changed {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub fn prompt_new_editor_tab_group(self: &Rc<Self>, tab_idx: usize) {
        let (l10n, title, default_color) = {
            let wb = self.state.borrow();
            (
                wb.l10n.clone(),
                wb.l10n.t("tab-group-title"),
                crate::tabs::default_group_color(wb.tab_groups.len()).to_string(),
            )
        };
        if let Some((name, color)) =
            tab_groups::prompt_group_dialog(&self.window, &l10n, &title, "", &default_color)
        {
            let ok = {
                let mut wb = self.state.borrow_mut();
                let res = wb.create_tab_group(tab_idx, &name, Some(&color)).is_some();
                if res {
                    wb.save_workspace_layout();
                }
                res
            };
            if ok {
                self.tabs_signature.borrow_mut().clear();
                self.refresh_editor_chrome();
            }
        }
    }

    pub fn assign_editor_tab_to_group(self: &Rc<Self>, tab_idx: usize, gid: &str) {
        let ok = {
            let mut wb = self.state.borrow_mut();
            let res = wb.assign_tab_to_group(tab_idx, gid);
            if res {
                wb.save_workspace_layout();
            }
            res
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub fn remove_editor_tab_from_group(self: &Rc<Self>, tab_idx: usize) {
        let ok = {
            let mut wb = self.state.borrow_mut();
            let res = wb.remove_tab_from_group(tab_idx);
            if res {
                wb.save_workspace_layout();
            }
            res
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub fn prompt_rename_editor_tab_group(self: &Rc<Self>, gid: &str) {
        let Some((l10n, title, hint, current)) = ({
            let wb = self.state.borrow();
            wb.tab_groups.iter().find(|g| g.id == gid).map(|g| {
                (
                    wb.l10n.clone(),
                    wb.l10n.t("tab-group-rename"),
                    wb.l10n.t("tab-group-name-hint"),
                    g.name.clone(),
                )
            })
        }) else {
            return;
        };
        if let Some(new_name) =
            tab_groups::prompt_text_dialog(&self.window, &l10n, &title, &hint, &current, false)
        {
            let ok = {
                let mut wb = self.state.borrow_mut();
                let res = wb.rename_tab_group(gid, &new_name);
                if res {
                    wb.save_workspace_layout();
                }
                res
            };
            if ok {
                self.tabs_signature.borrow_mut().clear();
                self.refresh_editor_chrome();
            }
        }
    }

    pub fn recolor_editor_tab_group(self: &Rc<Self>, gid: &str, color: &str) {
        let ok = {
            let mut wb = self.state.borrow_mut();
            let res = wb.recolor_tab_group(gid, color);
            if res {
                wb.save_workspace_layout();
            }
            res
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub fn toggle_editor_tab_group_collapsed(self: &Rc<Self>, gid: &str) {
        let ok = {
            let mut wb = self.state.borrow_mut();
            let res = wb.toggle_tab_group_collapsed(gid).is_some();
            if res {
                wb.save_workspace_layout();
            }
            res
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub fn ungroup_editor_tab_group(self: &Rc<Self>, gid: &str) {
        let ok = {
            let mut wb = self.state.borrow_mut();
            let res = wb.ungroup_tab_group(gid);
            if res {
                wb.save_workspace_layout();
            }
            res
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            self.refresh_editor_chrome();
        }
    }

    pub(crate) fn rename_current_project(self: &Rc<Self>) {
        let (l10n, title, hint, current) = {
            let wb = self.state.borrow();
            (
                wb.l10n.clone(),
                wb.l10n.t("project-rename-title"),
                wb.l10n.t("project-rename-hint"),
                wb.detection.name.clone(),
            )
        };
        if let Some(raw) =
            tab_groups::prompt_text_dialog(&self.window, &l10n, &title, &hint, &current, true)
        {
            let opt = (!raw.trim().is_empty()).then_some(raw.as_str());
            let res = self.state.borrow_mut().set_project_title(opt);
            if let Err(err) = res {
                self.state.borrow_mut().status_message = err;
            }
            self.refresh_header();
            panels::refresh_project_tree(self);
            self.refresh_status();
        }
    }

    fn sync_minimap_ui(&self, enabled: bool) {
        set_class(&self.chrome.minimap_btn, "glc-active", enabled);
        self.minimap_syncing.set(true);
        self.chrome.minimap_check.set_active(enabled);
        self.minimap_syncing.set(false);
    }

    pub fn set_minimap_enabled(self: &Rc<Self>, enabled: bool) {
        self.state.borrow_mut().set_minimap_enabled(enabled);
        self.sync_minimap_ui(enabled);
        self.editor.canvas.queue_draw();
        if self.editor.split_box.is_visible() {
            self.editor.split_canvas.queue_draw();
        }
        self.refresh_status();
    }

    pub fn toggle_minimap(self: &Rc<Self>) {
        let enabled = self.state.borrow_mut().toggle_minimap();
        self.sync_minimap_ui(enabled);
        self.editor.canvas.queue_draw();
        if self.editor.split_box.is_visible() {
            self.editor.split_canvas.queue_draw();
        }
        self.refresh_status();
    }

    /// Reloads the stylesheet when the theme or the interface font changed.
    pub fn apply_css(&self) {
        // GTK restyles the widgets while it loads, so the state stays unborrowed meanwhile.
        let (css, appearance) = {
            let wb = self.state.borrow();
            (theme_css(&wb.theme, &wb.settings), wb.theme.appearance)
        };
        if *self.css_text.borrow() != css {
            load_theme_css(&self.css, appearance, &css);
            *self.css_text.borrow_mut() = css;
        }
    }

    /// Redraws the editors and terminals with the font, line height and tab size from the
    /// settings and the font zoom, and gives the terminals the scrollback size.
    pub fn apply_text_settings(self: &Rc<Self>) {
        let (family, size, scrollback) = {
            let wb = self.state.borrow();
            self.editor.update_font(&wb);
            let (family, size) = wb.terminal_font();
            (
                family.to_string(),
                size,
                wb.settings.terminal.scrollback_lines,
            )
        };
        self.terminal.set_font(&family, size);
        self.terminal.set_scrollback(scrollback);
        self.editor.canvas.queue_draw();
        if self.editor.split_box.is_visible() {
            self.editor.split_canvas.queue_draw();
        }
    }

    /// Increase / Decrease Font Size: `steps` pixels larger, or smaller when negative.
    pub fn zoom_font(self: &Rc<Self>, steps: i32) {
        self.state.borrow_mut().zoom_font(steps);
        self.apply_text_settings();
        self.refresh_status();
    }

    /// Ctrl+mouse wheel over the editor or the terminal: wheel up makes the text larger.
    pub fn zoom_font_by_wheel(self: &Rc<Self>, notches: f64) {
        let acc = self.font_zoom_wheel.get() - notches;
        let steps = acc.trunc();
        self.font_zoom_wheel.set(acc - steps);
        if steps != 0.0 {
            self.zoom_font(steps as i32);
        }
    }

    pub fn set_editor_split(self: &Rc<Self>, orient: SplitOrientation) {
        let initial_scroll = {
            let mut wb = self.state.borrow_mut();
            let was_single = wb.layout.editor_split == SplitOrientation::Single;
            wb.layout.editor_split = orient;
            if orient == SplitOrientation::Single {
                wb.secondary_tab = None;
                None
            } else {
                let valid = wb.secondary_tab.is_some_and(|i| i < wb.open_tabs.len());
                if !valid && !wb.open_tabs.is_empty() {
                    let default_sec = if wb.open_tabs.len() > 1 {
                        (wb.active_tab + 1) % wb.open_tabs.len()
                    } else {
                        wb.active_tab
                    };
                    wb.secondary_tab = Some(default_sec);
                }
                if was_single {
                    wb.secondary_tab
                        .and_then(|i| wb.open_tabs.get(i))
                        .map(|t| t.scroll_line)
                } else {
                    None
                }
            }
        };
        if let Some(scroll) = initial_scroll {
            self.editor.set_split_scroll_line(scroll);
            self.editor.reset_split_horizontal_scroll();
        }
        match orient {
            SplitOrientation::Single => {
                self.editor.split_box.hide();
                set_class(&self.chrome.breadcrumbs_wrap, "glc-split-focused", false);
                self.editor.canvas.grab_focus();
            }
            SplitOrientation::Vertical => {
                self.chrome
                    .editor_split_paned
                    .set_orientation(gtk::Orientation::Horizontal);
                self.editor.split_box.show_all();
                let paned = self.chrome.editor_split_paned.clone();
                let w = paned.allocated_width();
                if w > 120 {
                    paned.set_position(w / 2);
                }
                glib::idle_add_local_once(move || {
                    let w = paned.allocated_width();
                    if w > 120 {
                        paned.set_position(w / 2);
                    }
                });
            }
            SplitOrientation::Horizontal => {
                self.chrome
                    .editor_split_paned
                    .set_orientation(gtk::Orientation::Vertical);
                self.editor.split_box.show_all();
                let paned = self.chrome.editor_split_paned.clone();
                let h = paned.allocated_height();
                if h > 120 {
                    paned.set_position(h / 2);
                }
                glib::idle_add_local_once(move || {
                    let h = paned.allocated_height();
                    if h > 120 {
                        paned.set_position(h / 2);
                    }
                });
            }
        }
        self.refresh_editor_chrome();
    }

    pub fn swap_split_panes(self: &Rc<Self>) {
        let swapped_scroll = {
            let mut wb = self.state.borrow_mut();
            if wb.layout.editor_split == SplitOrientation::Single || wb.open_tabs.is_empty() {
                return;
            }
            let act = wb.active_tab;
            let sec = wb
                .secondary_tab
                .filter(|&i| i < wb.open_tabs.len())
                .unwrap_or(act);
            if act == sec {
                let old_primary = wb.open_tabs[act].scroll_line;
                wb.open_tabs[act].scroll_line = self.editor.split_scroll_line();
                Some(old_primary)
            } else {
                let new_split_scroll = wb.open_tabs[act].scroll_line;
                wb.active_tab = sec;
                wb.secondary_tab = Some(act);
                Some(new_split_scroll)
            }
        };
        if let Some(s) = swapped_scroll {
            self.editor.set_split_scroll_line(s);
        }
        self.tabs_signature.borrow_mut().clear();
        self.refresh_editor_chrome();
        panels::refresh_structure(self);
    }

    pub fn goto_definition_at(self: &Rc<Self>, offset: usize) {
        let res = {
            self.state.borrow_mut().ensure_lsp_synced();
            let wb = self.state.borrow();
            code_sense::goto_definition(&wb, offset)
        };
        self.handle_goto_result(res);
    }

    pub fn handle_goto_result(self: &Rc<Self>, res: GotoResult) {
        match res {
            GotoResult::Location {
                rel_path,
                line,
                column,
            } => {
                let _ = self
                    .state
                    .borrow_mut()
                    .open_file_at(&rel_path, line, column);
                self.after_navigation();
            }
            GotoResult::Multiple(hits) => {
                popups::show_usages_popup(self, "Declarations", hits);
            }
            GotoResult::ShowUsages { symbol, usages } => {
                popups::show_usages_popup(self, &symbol, usages);
            }
            GotoResult::NotFound => {
                self.state.borrow_mut().status_message = self.t("status-def-not-found");
                self.refresh_status();
            }
        }
    }

    /// Central GUI action dispatcher used by Action Palette (`Ctrl+Shift+A`), context menus,
    /// toolbars, and shortcuts so every JetBrains action executes reliably!
    pub fn dispatch_gui_action(self: &Rc<Self>, action_id: &str) {
        let canon = glcode_core::keymaps::canonical_action_id(action_id);
        match canon {
            // Code Sense
            "glcode.codeCompletion" => completion::show_completion(self, 260, true),
            "glcode.quickDoc" => completion::show_quick_doc_at_caret(self),
            "glcode.parameterInfo" => completion::show_parameter_info(self, true),
            "glcode.quickDefinition" => popups::show_quick_definition(self),
            "glcode.showContextActions" => popups::show_context_actions(self),

            // Navigation
            "glcode.gotoDeclaration" => {
                let off = self
                    .state
                    .borrow()
                    .active_tab()
                    .map(|t| t.doc.cursors.primary().head);
                if let Some(o) = off {
                    self.goto_definition_at(o);
                }
            }
            "glcode.gotoTypeDefinition" => {
                let res = {
                    self.state.borrow_mut().ensure_lsp_synced();
                    let wb = self.state.borrow();
                    wb.active_tab()
                        .map(|t| {
                            code_sense::goto_type_definition(&wb, t.doc.cursors.primary().head)
                        })
                        .unwrap_or(GotoResult::NotFound)
                };
                self.handle_goto_result(res);
            }
            "glcode.gotoImplementation" => {
                let res = {
                    self.state.borrow_mut().ensure_lsp_synced();
                    let wb = self.state.borrow();
                    wb.active_tab()
                        .map(|t| code_sense::goto_implementation(&wb, t.doc.cursors.primary().head))
                        .unwrap_or(GotoResult::NotFound)
                };
                self.handle_goto_result(res);
            }
            "glcode.findUsages" => {
                let (sym, usages) = {
                    self.state.borrow_mut().ensure_lsp_synced();
                    let wb = self.state.borrow();
                    let Some(tab) = wb.active_tab() else { return };
                    let head = tab.doc.cursors.primary().head;
                    let content = tab.doc.buffer.to_string();
                    let lang = glcode_index::symbols::Language::from_path(&tab.rel_path);
                    let sym = glcode_index::refactor::identifier_at(&content, head, lang)
                        .map(|(n, _, _)| n)
                        .unwrap_or_else(|| "symbol".into());
                    let u = code_sense::find_usages(&wb, head);
                    (sym, u)
                };
                {
                    let mut wb = self.state.borrow_mut();
                    wb.status_message = format!("Found {} usage(s) of `{sym}`", usages.len());
                    wb.last_usages_symbol = sym;
                    wb.last_usages = usages;
                }
                panels::refresh_usages(self);
                self.show_bottom(BottomTool::Usages, false);
                self.refresh_status();
            }
            "glcode.showUsages" => {
                let (sym, usages) = {
                    self.state.borrow_mut().ensure_lsp_synced();
                    let wb = self.state.borrow();
                    let Some(tab) = wb.active_tab() else { return };
                    let head = tab.doc.cursors.primary().head;
                    let content = tab.doc.buffer.to_string();
                    let lang = glcode_index::symbols::Language::from_path(&tab.rel_path);
                    let sym = glcode_index::refactor::identifier_at(&content, head, lang)
                        .map(|(n, _, _)| n)
                        .unwrap_or_else(|| "symbol".into());
                    let u = code_sense::find_usages(&wb, head);
                    (sym, u)
                };
                popups::show_usages_popup(self, &sym, usages);
            }
            "glcode.fileStructure" => popups::show_file_structure(self),
            "glcode.recentFiles" | "glcode.recentLocations" => popups::show_recent_files(self),
            "glcode.gotoLine" => {
                if self.state.borrow().active_tab().is_some() {
                    self.chrome.status_pos_btn.set_active(true);
                }
            }
            "glcode.navigateBack" => {
                if self.state.borrow_mut().navigate_back() {
                    self.after_navigation();
                }
            }
            "glcode.navigateForward" => {
                if self.state.borrow_mut().navigate_forward() {
                    self.after_navigation();
                }
            }
            "glcode.lastEditLocation" => {
                if self.state.borrow_mut().goto_last_edit_location() {
                    self.after_navigation();
                }
            }

            // Search & Replace
            "glcode.searchEverywhere" => search::open(self, SearchScope::All),
            "glcode.actionPalette" => search::open(self, SearchScope::Actions),
            "glcode.gotoFile" => search::open(self, SearchScope::Files),
            "glcode.gotoType" => search::open(self, SearchScope::Types),
            "glcode.gotoSymbol" => search::open(self, SearchScope::Symbols),
            "glcode.findInFile" => {
                let pre = editor::primary_selection_text(&self.state.borrow());
                editor_find::open(self, false, pre.as_deref());
            }
            "glcode.replaceInFile" => {
                let pre = editor::primary_selection_text(&self.state.borrow());
                editor_find::open(self, true, pre.as_deref());
            }
            "glcode.findNext" => editor_find::jump_match(self, true),
            "glcode.findPrev" => editor_find::jump_match(self, false),
            "glcode.findInFiles" => {
                let scope = if self.panels.project_tree.has_focus() {
                    project_menu::find_scope_from_selection(self)
                } else {
                    String::new()
                };
                let pre = if self.editor.canvas.has_focus() {
                    editor::primary_selection_text(&self.state.borrow())
                } else {
                    None
                };
                find::open(self, &scope, pre.as_deref());
            }
            "glcode.replaceInFiles" => {
                let scope = if self.panels.project_tree.has_focus() {
                    project_menu::find_scope_from_selection(self)
                } else {
                    String::new()
                };
                let pre = if self.editor.canvas.has_focus() {
                    editor::primary_selection_text(&self.state.borrow())
                } else {
                    None
                };
                find::open_replace(self, &scope, pre.as_deref());
            }

            // Full JetBrains Refactoring Suite
            "glcode.refactorThis" => refactor_ui::show_refactor_this(self),
            "glcode.rename" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::RenameSymbol)
            }
            "glcode.changeSignature" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ChangeSignature)
            }
            "glcode.extractVariable" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ExtractVariable)
            }
            "glcode.extractConstant" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ExtractConstant)
            }
            "glcode.extractMethod" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ExtractMethod)
            }
            "glcode.extractParameter" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ExtractParameter)
            }
            "glcode.extractField" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ExtractField)
            }
            "glcode.refactorExtractInterface" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ExtractInterface)
            }
            "glcode.refactorIntroduceParameterObject" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::IntroduceParameterObject)
            }
            "glcode.inlineSymbol" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::InlineSymbol)
            }
            "glcode.safeDelete" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::SafeDelete)
            }
            "glcode.moveSymbol" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::MoveSymbol)
            }
            "glcode.copyClassOrFile" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::CopyFileOrClass)
            }
            "glcode.refactorEncapsulateFields" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::EncapsulateFields)
            }
            "glcode.refactorPullMembersUp" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::PullMembersUp)
            }
            "glcode.refactorPushMembersDown" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::PushMembersDown)
            }
            "glcode.refactorInvertBoolean" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::InvertBoolean)
            }
            "glcode.unwrapStatement" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::UnwrapStatement)
            }
            "glcode.optimizeImports" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::OptimizeImports)
            }
            "glcode.formatDocument" => {
                refactor_ui::run_refactor_action(self, RefactorActionId::ReformatCode)
            }

            // Generate, Surround, Live Templates
            "glcode.generate" => popups::show_generate_menu(self),
            "glcode.surroundWith" => popups::show_surround_with(self),
            "glcode.liveTemplate" => popups::show_live_templates(self),

            // Bookmarks
            "glcode.toggleBookmark" => {
                let _ = self.state.borrow_mut().toggle_bookmark_at_caret();
                panels::refresh_bookmarks(self);
                self.refresh_editor_chrome();
            }
            "glcode.toggleBookmarkMnemonic" => popups::show_mnemonic_chooser(self),
            "glcode.showBookmarks" => popups::show_bookmarks_popup(self),

            // Split, Tabs, Save, Settings & Multi-Window
            "glcode.splitVertical" => self.set_editor_split(SplitOrientation::Vertical),
            "glcode.splitHorizontal" => self.set_editor_split(SplitOrientation::Horizontal),
            "glcode.unsplit" => self.set_editor_split(SplitOrientation::Single),
            "glcode.toggleMinimap" => self.toggle_minimap(),
            "glcode.increaseFontSize" => self.zoom_font(1),
            "glcode.decreaseFontSize" => self.zoom_font(-1),
            "glcode.resetFontSize" => {
                self.state.borrow_mut().reset_font_zoom();
                self.apply_text_settings();
                self.refresh_status();
            }
            "glcode.closeTab" => {
                let idx = self.state.borrow().active_tab;
                self.close_tab(idx);
            }
            "glcode.togglePinTab" => {
                let idx = self.state.borrow().active_tab;
                self.toggle_pin_editor_tab(idx);
            }
            "glcode.renameProject" => self.rename_current_project(),
            "glcode.nextTab" => self.cycle_tab(1),
            "glcode.prevTab" => self.cycle_tab(-1),
            "glcode.saveFile" => self.save_active(),
            "glcode.saveAll" => self.save_all(),
            "glcode.reloadFromDisk" | "glcode.synchronize" => self.synchronize_from_disk(),
            "glcode.openInBrowser" => {
                let abs = {
                    let wb = self.state.borrow();
                    wb.active_tab().map(|t| wb.abs_path(&t.rel_path))
                };
                if let Some(abs) = abs {
                    project_menu::open_in_browser(self, &abs);
                }
            }
            "glcode.openKeymap" => keymap_dialog::show_keymap_dialog(self),
            "glcode.openSettings" => settings_dialog::show_settings_dialog(self),
            "glcode.openPlugins" => plugins_dialog::show_plugins_dialog(self, None),
            "glcode.markdown.modeWysiwyg" => self.set_markdown_mode(MarkdownViewMode::Wysiwyg),
            "glcode.markdown.modeLive" => self.set_markdown_mode(MarkdownViewMode::LiveSplit),
            "glcode.markdown.modePreview" => self.set_markdown_mode(MarkdownViewMode::Preview),
            "glcode.markdown.modeSource" => self.set_markdown_mode(MarkdownViewMode::Source),
            "glcode.openProjectNewWindow" => {
                if let Some(dir) = pick_folder_dialog(&self.window) {
                    self.open_project_in_new_window(&dir);
                }
            }

            // Editing & Clipboard
            "glcode.selectAll" => {
                if let Some(tab) = self.state.borrow_mut().active_tab_mut() {
                    tab.doc.cursors.select_all(&tab.doc.buffer);
                }
                self.after_cursor_move(false);
            }
            "glcode.selectNextOccurrence" => {
                self.state.borrow_mut().select_next_occurrence();
                self.after_cursor_move(true);
            }
            "glcode.selectAllOccurrences" => {
                self.state.borrow_mut().select_all_occurrences();
                self.after_cursor_move(true);
            }
            "glcode.copy" => {
                let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                let mut wb = self.state.borrow_mut();
                let text = match editor::selected_text(&wb) {
                    Some(t) => t,
                    None => {
                        let saved = wb.active_tab().map(|t| t.doc.cursors.clone());
                        editor::select_current_line(&mut wb);
                        let t = editor::selected_text(&wb).unwrap_or_default();
                        if let (Some(saved), Some(tab)) = (saved, wb.active_tab_mut()) {
                            tab.doc.cursors = saved;
                        }
                        t
                    }
                };
                cb.set_text(&text);
            }
            "glcode.cut" => {
                let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                {
                    let mut wb = self.state.borrow_mut();
                    if editor::selected_text(&wb).is_none() {
                        editor::select_current_line(&mut wb);
                    }
                    if let Some(t) = editor::selected_text(&wb) {
                        cb.set_text(&t);
                        let _ = wb.backspace();
                    }
                }
                self.after_edit();
            }
            "glcode.paste" => {
                let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                if let Some(t) = cb.wait_for_text() {
                    let _ = self.state.borrow_mut().type_text(&t.replace("\r\n", "\n"));
                    self.after_edit();
                }
            }

            // Tool Windows
            "glcode.toggleProjectTree" => self.toggle_left(LeftTool::Project),
            "glcode.toggleBookmarks" => self.toggle_left(LeftTool::Bookmarks),
            "glcode.toggleTodo" => self.toggle_left(LeftTool::Todo),
            "glcode.toggleStructure" => self.toggle_left(LeftTool::Structure),
            "glcode.toggleEndpoints" => self.toggle_left(LeftTool::Endpoints),
            "glcode.toggleTerminal" => self.toggle_bottom(BottomTool::Terminal),
            "glcode.newTerminalTab" => {
                self.show_bottom(BottomTool::Terminal, true);
                let root = self.state.borrow().workspace_root.clone();
                terminal::TerminalView::open_tab(self, &root, None, None);
            }
            "glcode.toggleProblems" => self.toggle_bottom(BottomTool::Problems),
            "glcode.toggleRun" => self.toggle_bottom(BottomTool::Run),
            "glcode.toggleGit" => self.toggle_bottom(BottomTool::Git),
            "glcode.gitCommit" => self.panels.git_panel.show_commit_tab(self),
            "glcode.gitPush" => git_dialogs::show_push_dialog(self),
            "glcode.gitPull" => git_dialogs::show_pull_dialog(self),
            "glcode.gitFetch" => git_dialogs::action_fetch(self),
            "glcode.gitBranches" => {
                git_branch_popup::show_branches_popover(self, &self.chrome.branch_btn);
            }
            "glcode.gitNewBranch" => git_dialogs::show_new_branch_dialog(self, None),
            "glcode.gitStash" => git_dialogs::show_stash_dialog(self),
            "glcode.gitDiff" => {
                let rel = self.state.borrow().active_tab().map(|t| t.rel_path.clone());
                git_dialogs::show_working_diff_dialog(self, rel.as_deref());
            }
            "glcode.gitAdd" => {
                let rel = self.state.borrow().active_tab().map(|t| t.rel_path.clone());
                if let Some(rel) = rel {
                    let res = self.state.borrow_mut().git_add_entries(&[rel]);
                    if let Err(e) = res {
                        self.state.borrow_mut().status_message = e;
                    }
                    self.refresh_all();
                }
            }
            "glcode.gitRollback" => {
                let rel = self.state.borrow().active_tab().map(|t| t.rel_path.clone());
                if let Some(rel) = rel {
                    let plan = self
                        .state
                        .borrow()
                        .git_rollback_plan(std::slice::from_ref(&rel));
                    if !plan.repo_paths.is_empty()
                        && git_dialogs::confirm_git(
                            self,
                            &format!("Rollback changes in '{rel}'?"),
                            "Replaces file with HEAD version.",
                            &self.t("fs-rollback"),
                            true,
                        )
                    {
                        let res = self.state.borrow_mut().git_rollback(&plan);
                        if let Err(e) = res {
                            self.state.borrow_mut().status_message = e;
                        }
                        self.refresh_all();
                        self.editor.canvas.queue_draw();
                    }
                }
            }
            "glcode.toggleDatabase" => self.toggle_bottom(BottomTool::Database),
            "glcode.toggleDocker" => self.toggle_bottom(BottomTool::Docker),
            "glcode.toggleAgents" => self.toggle_bottom(BottomTool::Agents),
            "glcode.agentTeam" => team_window::open(self),
            "glcode.toggleGitLab" => self.toggle_bottom(BottomTool::Integrations),
            "glcode.toggleServices" => self.toggle_bottom(BottomTool::Services),
            "glcode.buildProject" => self.build_project(),
            "glcode.stopRun" => self.stop_running(),
            "glcode.editRunConfigurations" => run_config_dialog::show_run_config_dialog(self, None),
            "glcode.run" | "glcode.runContext" | "glcode.debugContext" => self.run_selected(),

            // Theme / Locale / LSP
            "glcode.cycleTheme" => {
                let id = {
                    let mut wb = self.state.borrow_mut();
                    wb.cycle_theme();
                    wb.theme.id.clone()
                };
                self.switch_theme(&id);
            }
            "glcode.toggleLocale" => {
                let next = self.state.borrow().l10n.locale().next();
                self.set_locale(next);
            }
            "glcode.restartLsp" => {
                self.state.borrow_mut().lsp.restart_all();
                self.state.borrow_mut().sync_active_to_lsp();
                self.refresh_lsp_status();
            }

            // Fallback to backend `WorkbenchState::dispatch_action` (editing, folding, next/prev error/method)
            other => {
                let msg = self.state.borrow_mut().dispatch_action(other);
                if let Some(m) = msg {
                    self.state.borrow_mut().status_message = m;
                }
                self.after_edit();
            }
        }
    }

    fn save_active(self: &Rc<Self>) {
        self.markdown.flush_wysiwyg_to_doc(self);
        // If the secondary split pane has focus, save its file directly.
        let save_split_idx = if self.editor.split_canvas.has_focus() {
            let wb = self.state.borrow();
            wb.secondary_tab
                .filter(|&i| i < wb.open_tabs.len() && i != wb.active_tab)
        } else {
            None
        };
        let (res, rel) = {
            let mut wb = self.state.borrow_mut();
            let idx = save_split_idx.unwrap_or(wb.active_tab);
            let rel = wb.open_tabs.get(idx).map(|t| t.rel_path.clone());
            if let Some(sec) = save_split_idx {
                let orig = wb.active_tab;
                wb.active_tab = sec;
                let r = wb.save_active_file();
                wb.active_tab = orig;
                (r, rel)
            } else {
                (wb.save_active_file(), rel)
            }
        };
        match res {
            Ok(()) => self.fs_watch.saved(rel.into_iter().collect()),
            Err(err) => self.state.borrow_mut().status_message = err,
        }
        self.state.borrow_mut().refresh_git();
        panels::refresh_todos(self);
        panels::refresh_endpoints(self);
        panels::refresh_git(self);
        self.refresh_git_badge();
        panels::refresh_project_tree(self);
        panels::refresh_structure(self);
        self.refresh_header();
        self.refresh_editor_chrome();
    }

    pub(crate) fn sync_run_controls(&self) {
        let running = self.run_proc.is_running();
        self.chrome.stop_btn.set_sensitive(running);
        self.panels.run_stop_btn.set_sensitive(running);
    }

    pub(crate) fn build_project(self: &Rc<Self>) {
        let cfg = self.state.borrow().default_build_configuration();
        match cfg {
            Some(c) => run_config_dialog::launch_configuration(self, c),
            None => run_config_dialog::show_run_config_dialog(self, None),
        }
    }

    pub(crate) fn stop_running(self: &Rc<Self>) {
        if let Some(name) = self.run_proc.stop() {
            let msg = self
                .state
                .borrow()
                .l10n
                .t_args("rc-stopped", &[("name", &name)]);
            self.state.borrow_mut().status_message = msg;
            self.sync_run_controls();
            self.refresh_status();
        }
    }

    fn show_startup_load_summary(self: &Rc<Self>) {
        let mem = current_process_memory();
        let mem_str = fmt_mem(mem.map(|m| m.rss_kb));
        let (summary, tooltip) = {
            let wb = self.state.borrow();
            let time_str = format_duration_ms(wb.startup_load_ms);
            let index_ms = format!("{:.0}", wb.last_index_ms);
            let files = wb.index.files().len().to_string();
            let symbols = wb.index.symbols().len().to_string();
            let summary = wb.l10n.t_args(
                "load-status-summary",
                &[("time", &time_str), ("mem", &mem_str)],
            );
            let tooltip = wb.l10n.t_args(
                "load-status-tooltip",
                &[
                    ("time", &time_str),
                    ("index_ms", &index_ms),
                    ("files", &files),
                    ("symbols", &symbols),
                    ("mem", &mem_str),
                ],
            );
            (summary, tooltip)
        };
        self.chrome.status_load_label.set_text(&summary);
        self.chrome.status_load_btn.set_tooltip_text(Some(&tooltip));
        self.chrome.status_load_revealer.show_all();
        self.chrome.status_load_revealer.set_reveal_child(true);

        let gen = self.load_badge_gen.get().wrapping_add(1);
        self.load_badge_gen.set(gen);
        let app = Rc::clone(self);
        glib::timeout_add_local_once(Duration::from_secs(12), move || {
            if app.load_badge_gen.get() == gen {
                app.chrome.status_load_revealer.set_reveal_child(false);
            }
        });
    }

    fn refresh_memory_indicator(&self) {
        let mem = current_process_memory();
        let rss = fmt_mem(mem.map(|m| m.rss_kb));
        let peak = fmt_mem(mem.map(|m| m.peak_rss_kb));
        let virt = fmt_mem(mem.map(|m| m.virtual_kb));
        let (mem_badge, tabs_str, index_str, load_str) = {
            let wb = self.state.borrow();
            let badge = wb.l10n.t_args("status-memory", &[("mem", &rss)]);
            let tabs = wb.open_tabs.len().to_string();
            let index = format!("{} / {}", wb.index.files().len(), wb.index.symbols().len());
            let load = format_duration_ms(wb.startup_load_ms);
            (badge, tabs, index, load)
        };
        self.chrome.status_mem_label.set_text(&mem_badge);
        self.chrome.mem_pop_rss.set_text(&rss);
        self.chrome.mem_pop_peak.set_text(&peak);
        self.chrome.mem_pop_virt.set_text(&virt);
        self.chrome.mem_pop_tabs.set_text(&tabs_str);
        self.chrome.mem_pop_index.set_text(&index_str);
        self.chrome.mem_pop_load.set_text(&load_str);
    }

    pub fn run_marker(self: &Rc<Self>, id: &str) {
        let is_go_test = self
            .state
            .borrow()
            .index
            .run_markers()
            .iter()
            .find(|m| m.id == id)
            .is_some_and(|m| m.kind.label().starts_with("go-") && m.kind.label() != "go-main");

        if !is_go_test {
            if let Some(cfg) = self.state.borrow().find_run_configuration(id) {
                run_config_dialog::launch_configuration(self, cfg);
                return;
            }
        }

        if self.state.borrow().settings.editor.auto_save_ms > 0 {
            self.auto_save_dirty_tabs();
        }
        let name = self
            .state
            .borrow()
            .index
            .run_markers()
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|| id.to_string());
        self.state.borrow_mut().status_message = format!("{} {name}…", self.t("action-run"));
        self.refresh_status();
        let prepared = self.state.borrow().prepare_gutter_run(id);
        match prepared {
            Ok(crate::workbench::GutterRun::Config(cfg)) => {
                run_config_dialog::launch_configuration(self, cfg);
            }
            Ok(crate::workbench::GutterRun::GoTest {
                runner,
                workspace_root,
                marker,
            }) => {
                // `go test` compiles and runs for seconds to minutes: never on the UI thread.
                let marker_c = marker.clone();
                bg::run(
                    self,
                    move || {
                        runner
                            .run_marker(&workspace_root, &marker_c)
                            .map_err(|e| e.to_string())
                    },
                    move |app, res| {
                        let res = app.state.borrow_mut().finish_go_test_run(&marker, res);
                        app.finish_gutter_run(res);
                    },
                );
            }
            Err(err) => self.finish_gutter_run(Err(err)),
        }
    }

    fn finish_gutter_run(self: &Rc<Self>, res: Result<String, String>) {
        if let Err(err) = res {
            let mut wb = self.state.borrow_mut();
            wb.last_run_output = format!("Blocked / Error: {err}");
            wb.status_message = err;
            if wb.trust_state != ProjectTrustState::Trusted {
                self.banner_dismissed.set(false);
                self.chrome.banner.set_reveal_child(true);
            }
        }
        panels::refresh_run(self);
        self.show_bottom(BottomTool::Run, false);
        self.refresh_status();
        self.editor.canvas.queue_draw();
    }

    fn run_selected(self: &Rc<Self>) {
        let chosen = {
            let wb = self.state.borrow();
            let all = wb.all_run_configurations();
            wb.active_run_config_id
                .as_deref()
                .and_then(|id| all.iter().find(|c| c.id == id).cloned())
                .or_else(|| all.into_iter().next())
        };
        let Some(cfg) = chosen else {
            run_config_dialog::show_run_config_dialog(self, None);
            return;
        };
        let is_unsaved_go_test = {
            let wb = self.state.borrow();
            !wb.is_saved_run_config(&cfg.id)
                && wb
                    .index
                    .run_markers()
                    .iter()
                    .find(|m| m.id == cfg.id)
                    .is_some_and(|m| {
                        m.kind.label().starts_with("go-") && m.kind.label() != "go-main"
                    })
        };
        if is_unsaved_go_test {
            self.run_marker(&cfg.id);
        } else {
            run_config_dialog::launch_configuration(self, cfg);
        }
    }

    fn trust_project(self: &Rc<Self>) {
        let scale = style::ui_scale(&self.state.borrow().settings);
        self.state.borrow_mut().trust_current_project();
        self.reload_tool_layout();
        // The project's settings may set the interface scale.
        if style::ui_scale(&self.state.borrow().settings) == scale {
            self.apply_css();
        } else {
            self.apply_ui_scale();
        }
        self.apply_text_settings();
        self.refresh_header();
        self.refresh_status();
    }

    /// The URL that shows `abs` in a browser, and a status line saying how it opens. The
    /// built-in web server starts on first use and serves trusted projects only; otherwise the
    /// file opens as a `file://` URL.
    fn preview_url(&self, abs: &Path) -> (String, String) {
        let file_url = gio::File::for_path(abs).uri().to_string();
        let (settings, trusted, project) = {
            let wb = self.state.borrow();
            (
                wb.settings.web_server.clone(),
                wb.trust_state == ProjectTrustState::Trusted,
                wb.workspace_root.clone(),
            )
        };
        let opened = |url: &str| self.t_args("web-server-opened", &[("url", url)]);
        let failed = |err: std::io::Error| {
            let status = self.t_args("web-server-failed", &[("error", &err.to_string())]);
            (file_url.clone(), status)
        };
        if !settings.enabled {
            return (file_url.clone(), opened(&file_url));
        }
        if !trusted {
            return (file_url.clone(), self.t("web-server-restricted"));
        }
        let root = match web_server::document_root(&project, &settings.root) {
            Ok(root) => root,
            Err(err) => return failed(err),
        };
        let mut slot = self.web_server.borrow_mut();
        let current = slot
            .as_ref()
            .is_some_and(|(port, server)| *port == settings.port && server.root() == root);
        if !current {
            // Stop the old server first: it may hold the configured port.
            *slot = None;
            match StaticServer::start(&root, settings.port) {
                Ok(server) => *slot = Some((settings.port, server)),
                Err(err) => return failed(err),
            }
        }
        let url = slot.as_ref().and_then(|(_, server)| server.url_for(abs));
        drop(slot);
        match url {
            Some(url) => {
                let status = opened(&url);
                (url, status)
            }
            None => {
                let file = abs
                    .strip_prefix(&project)
                    .unwrap_or(abs)
                    .display()
                    .to_string();
                let status = self.t_args("web-server-not-served", &[("file", &file)]);
                (file_url, status)
            }
        }
    }

    /// Applies `ui_scale` from the settings to the stylesheet, the icons and the panels.
    pub fn apply_ui_scale(self: &Rc<Self>) {
        assets::set_ui_scale(style::ui_scale(&self.state.borrow().settings));
        self.apply_css();
        self.apply_icons();
        self.refresh_all();
    }

    fn switch_theme(self: &Rc<Self>, id: &str) {
        self.state.borrow_mut().switch_theme(id);
        self.apply_css();
        self.apply_icons();
        self.refresh_all();
        self.terminal.canvas.queue_draw();
    }

    fn set_locale(self: &Rc<Self>, locale: Locale) {
        self.state.borrow_mut().set_locale(locale);
        self.apply_labels();
        self.refresh_all();
    }

    fn open_project_in_new_window(&self, dir: &Path) {
        let exe = match current_executable_path() {
            Ok(p) => p,
            Err(err) => {
                self.state.borrow_mut().status_message =
                    format!("Failed to locate glcode binary: {err}");
                self.refresh_status();
                return;
            }
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("gui").arg(dir).stdin(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(_) => {
                let name = dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("project");
                self.state.borrow_mut().status_message = format!("Opened {name} in a new window");
            }
            Err(err) => {
                self.state.borrow_mut().status_message =
                    format!("Failed to launch new window ({}): {err}", exe.display());
            }
        }
        self.refresh_status();
    }

    /// Prompts whether to open `dir` in a new IDE window (`Some(true)`), replace the current
    /// window (`Some(false)`), or cancel (`None`).
    fn ask_open_project_target(&self, dir: &Path) -> Option<bool> {
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| dir.display().to_string());
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::None,
            &self.t("ui-open-project-title"),
        );
        let secondary = self
            .state
            .borrow()
            .l10n
            .t_args("ui-open-project-prompt", &[("name", &name)]);
        dialog.set_secondary_text(Some(&secondary));
        dialog.add_button(&self.t("ui-cancel"), gtk::ResponseType::Cancel);
        dialog.add_button(&self.t("ui-open-this-window"), gtk::ResponseType::No);
        let new_btn = dialog.add_button(&self.t("ui-new-window"), gtk::ResponseType::Yes);
        add_class(&new_btn, "suggested-action");
        dialog.set_default_response(gtk::ResponseType::Yes);
        let resp = dialog.run();
        dialog.hide();
        unsafe {
            dialog.destroy();
        }
        match resp {
            gtk::ResponseType::Yes => Some(true),
            gtk::ResponseType::No => Some(false),
            _ => None,
        }
    }

    fn open_project_prompt(self: &Rc<Self>, dir: PathBuf) {
        match self.ask_open_project_target(&dir) {
            Some(true) => self.open_project_in_new_window(&dir),
            Some(false) => self.open_project(dir),
            None => {}
        }
    }

    fn open_project(self: &Rc<Self>, dir: PathBuf) {
        if !self.confirm_discard_unsaved() {
            return;
        }
        let _ = self.run_proc.stop();
        let cur_l10n = self.state.borrow().l10n.clone();
        match loading::load_workspace_with_splash(&dir, &cur_l10n, Some(&self.window)) {
            Ok(mut new_wb) => {
                self.state.borrow().save_workspace_layout();
                new_wb.font_zoom = self.state.borrow().font_zoom;
                let root = new_wb.workspace_root.clone();
                let scan_cfg = new_wb.scan_config();
                let seed = new_wb.seeded_watcher();
                *self.state.borrow_mut() = new_wb;
                // Stop serving the previous project.
                self.web_server.replace(None);
                self.fs_watch.switch_root(seed, scan_cfg);
                self.start_deferred_verification();
                self.editor.split_box.hide();
                self.panels.reset_tree_state();
                assets::set_ui_scale(style::ui_scale(&self.state.borrow().settings));
                self.apply_css();
                self.apply_text_settings();
                self.reload_tool_layout();
                self.terminal.reset_for_workspace(self, &root);
                self.panels.agents_panel.refresh_harnesses_strip(self);
                self.panels.agents_panel.chat.project_changed(self);
                // The team works on the project the window was opened for.
                team_window::shutdown();
                self.panels.integrations_panel.reload_for_workspace(self);
                self.banner_dismissed.set(false);
                self.apply_icons();
                self.apply_labels();
                self.refresh_all();
                self.show_startup_load_summary();
                self.refresh_memory_indicator();
                self.editor.canvas.grab_focus();
            }
            Err(err) => {
                self.state.borrow_mut().status_message = format!("Failed to open project: {err}");
                self.refresh_status();
            }
        }
    }

    // ---- Tool window visibility ----

    fn update_stripe(&self) {
        let left_visible = self.chrome.left_panel.is_visible();
        let bottom_visible = self.chrome.bottom_panel.is_visible();
        for (tool, btn) in &self.chrome.stripe_left {
            set_class(
                btn,
                "glc-active",
                left_visible && *tool == self.left_tool.get(),
            );
        }
        let right_visible = self.chrome.right_panel.is_visible();
        for (tool, btn) in &self.chrome.stripe_bottom {
            let shown = if self.on_right(*tool) {
                right_visible && self.right_tool.get() == Some(*tool)
            } else {
                bottom_visible && *tool == self.bottom_tool.get()
            };
            set_class(btn, "glc-active", shown);
        }
        for (tool, btn, _, _) in &self.chrome.bottom_tabs {
            set_class(btn, "glc-active", *tool == self.bottom_tool.get());
        }
        let bottom_tool = self.bottom_tool.get();
        self.chrome
            .bottom_refresh
            .set_visible(bottom_tool.refreshable() && !self.on_right(bottom_tool));
        let right_refreshable = self.right_tool.get().is_some_and(BottomTool::refreshable);
        self.chrome.right_refresh.set_visible(right_refreshable);
    }

    /// Restricted Mode gate for actions that run code from the repository (Compose up/build,
    /// AI agents in the workspace, ...). Returns `true` when the project is trusted; otherwise
    /// shows why the action is blocked.
    pub(crate) fn require_trust(&self, what: &str) -> bool {
        if self.state.borrow().trust_state == glcode_core::state::ProjectTrustState::Trusted {
            return true;
        }
        let msg = self.t_args("trust-required", &[("what", what)]);
        self.set_status_notice(&msg);
        false
    }

    pub(crate) fn set_status_notice(&self, msg: &str) {
        self.state.borrow_mut().status_message = msg.to_string();
        self.refresh_status();
    }

    fn show_left(&self, tool: LeftTool) {
        self.left_tool.set(tool);
        self.chrome.left_stack.set_visible_child_name(tool.id());
        self.chrome.left_title.set_text(&self.t(tool.label_key()));
        self.panels
            .project_mode
            .set_visible(tool == LeftTool::Project);
        self.chrome
            .left_actions
            .set_visible(tool == LeftTool::Project);
        self.chrome.left_panel.show();
        self.update_stripe();
    }

    fn on_right(&self, tool: BottomTool) -> bool {
        self.tool_layout.borrow().1.contains(&tool)
    }

    /// Whether `tool` is the one its panel shows, and the panel is open.
    pub(crate) fn is_tool_visible(&self, tool: BottomTool) -> bool {
        if self.on_right(tool) {
            self.right_tool.get() == Some(tool) && self.chrome.right_panel.is_visible()
        } else {
            self.bottom_tool.get() == tool && self.chrome.bottom_panel.is_visible()
        }
    }

    /// The refresh button of the panel that shows `tool`.
    fn refresh_tool(self: &Rc<Self>, tool: BottomTool) {
        match tool {
            BottomTool::Docker => self.panels.docker_panel.refresh_async(self),
            BottomTool::Agents => {
                self.panels.agents_panel.refresh_harnesses_strip(self);
                self.panels.agents_panel.refresh_diff_async(self);
                self.panels.agents_panel.chat.refresh_models(self);
            }
            BottomTool::Integrations => self.panels.integrations_panel.refresh_active(self),
            _ => self.synchronize_from_disk(),
        }
    }

    /// Takes the tool windows' placement from the settings (after they are loaded again).
    fn reload_tool_layout(&self) {
        self.apply_left_order();
        let layout = tool_window_layout(&self.state.borrow().settings.tool_windows);
        if *self.tool_layout.borrow() != layout {
            self.tool_layout.replace(layout);
            self.apply_tool_layout();
        }
    }

    /// Orders the left group's stripe buttons as the settings say.
    fn apply_left_order(&self) {
        let order = left_tool_order(&self.state.borrow().settings.tool_windows.left);
        for (index, tool) in order.into_iter().enumerate() {
            if let Some((_, btn)) = self.chrome.stripe_left.iter().find(|(t, _)| *t == tool) {
                self.chrome.stripe_top_box.reorder_child(btn, index as i32);
            }
        }
    }

    /// Moves the left group's `tool` to `index` among its stripe buttons and saves the order to
    /// the user's settings.
    fn move_left_tool(&self, tool: LeftTool, index: usize) {
        let mut order = left_tool_order(&self.state.borrow().settings.tool_windows.left);
        let Some(old) = order.iter().position(|t| *t == tool) else {
            return;
        };
        order.remove(old);
        // Moving down: the tool's old place is gone from the list.
        let index = if old < index { index - 1 } else { index }.min(order.len());
        if index == old {
            return;
        }
        order.insert(index, tool);
        let ids: Vec<String> = order.iter().map(|t| t.id().to_string()).collect();
        let saved = self
            .state
            .borrow_mut()
            .edit_user_settings(|s| s.tool_windows.left = ids.clone());
        if let Err(err) = saved {
            let msg = self
                .state
                .borrow()
                .l10n
                .t_args("settings-save-failed", &[("error", &err.to_string())]);
            self.set_status_notice(&msg);
        }
        self.apply_left_order();
    }

    /// Puts each tool of the bottom group where `tool_layout` says: its page in the bottom or
    /// the right panel's stack, its stripe button in the left or the right stripe and its tab
    /// in the bottom panel's tab bar only while it is there, in stripe order.
    fn apply_tool_layout(&self) {
        let c = &self.chrome;
        let (bottom, right) = self.tool_layout.borrow().clone();
        let page = |tool: BottomTool| {
            c.bottom_stack
                .child_by_name(tool.id())
                .or_else(|| c.right_stack.child_by_name(tool.id()))
        };
        let reparent = |widget: &gtk::Widget, to: &gtk::Box, index: usize| {
            if widget.parent().as_ref() != Some(to.upcast_ref()) {
                if let Some(from) = widget
                    .parent()
                    .and_then(|p| p.downcast::<gtk::Container>().ok())
                {
                    from.remove(widget);
                }
                to.pack_start(widget, false, false, 0);
            }
            to.reorder_child(widget, index as i32);
            // A stripe hidden at startup never had its buttons' icons shown.
            widget.show_all();
        };
        for (side, tools) in [(false, &bottom), (true, &right)] {
            let (stack, stripe) = if side {
                (&c.right_stack, &c.right_stripe_box)
            } else {
                (&c.bottom_stack, &c.stripe_bottom_box)
            };
            for (index, &tool) in tools.iter().enumerate() {
                if let Some(page) =
                    page(tool).filter(|p| p.parent().as_ref() != Some(stack.upcast_ref()))
                {
                    if let Some(from) = page.parent().and_then(|p| p.downcast::<gtk::Stack>().ok())
                    {
                        from.remove(&page);
                    }
                    stack.add_named(&page, tool.id());
                    if !page.is_visible() {
                        page.show_all();
                    }
                }
                if let Some((_, btn)) = c.stripe_bottom.iter().find(|(t, _)| *t == tool) {
                    reparent(btn.upcast_ref(), stripe, index);
                }
            }
        }
        for (tool, tab, _, _) in &c.bottom_tabs {
            match bottom.iter().position(|t| t == tool) {
                Some(index) => reparent(tab.upcast_ref(), &c.bottom_tabs_box, index),
                None => {
                    if let Some(from) = tab
                        .parent()
                        .and_then(|p| p.downcast::<gtk::Container>().ok())
                    {
                        from.remove(tab);
                    }
                }
            }
        }
        c.right_stripe.set_visible(!right.is_empty());
        // In the narrow right panel the Commit window puts its diff under the changes.
        self.panels
            .git_panel
            .commit_page
            .set_orientation(if right.contains(&BottomTool::Commit) {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            });
        if self.right_tool.get().is_some_and(|t| !right.contains(&t)) {
            self.right_tool.set(None);
            c.right_panel.hide();
        }
        if right.contains(&self.bottom_tool.get()) {
            c.bottom_panel.hide();
            if let Some(&first) = bottom.first() {
                self.bottom_tool.set(first);
                c.bottom_stack.set_visible_child_name(first.id());
            }
        }
        self.update_stripe();
    }

    /// Docks `tool` in the right panel or the bottom one, at `index` among the tools there
    /// (at the end without one), shows it there and saves the layout to the user's settings.
    fn place_tool(self: &Rc<Self>, tool: BottomTool, right: bool, index: Option<usize>) {
        {
            let mut layout = self.tool_layout.borrow_mut();
            let (bottom, right_tools) = &mut *layout;
            let old = bottom
                .iter()
                .position(|t| *t == tool)
                .map(|i| (false, i))
                .or_else(|| {
                    right_tools
                        .iter()
                        .position(|t| *t == tool)
                        .map(|i| (true, i))
                });
            bottom.retain(|t| *t != tool);
            right_tools.retain(|t| *t != tool);
            let list = if right { right_tools } else { bottom };
            // Moving down within the same panel: the tool's old place is gone from the list.
            let index = match (old, index) {
                (Some((side, i)), Some(index)) if side == right && i < index => index - 1,
                (_, Some(index)) => index,
                (_, None) => list.len(),
            }
            .min(list.len());
            list.insert(index, tool);
            if old == Some((right, index)) {
                // Dropped where it was.
                return;
            }
        }
        self.apply_tool_layout();
        let (bottom, right) = {
            let layout = self.tool_layout.borrow();
            let ids = |tools: &[BottomTool]| -> Vec<String> {
                tools.iter().map(|t| t.id().to_string()).collect()
            };
            (ids(&layout.0), ids(&layout.1))
        };
        let saved = self.state.borrow_mut().edit_user_settings(|s| {
            s.tool_windows.bottom = bottom.clone();
            s.tool_windows.right = right.clone();
        });
        if let Err(err) = saved {
            let msg = self
                .state
                .borrow()
                .l10n
                .t_args("settings-save-failed", &[("error", &err.to_string())]);
            self.set_status_notice(&msg);
        }
        self.show_bottom(tool, false);
    }

    /// The context menu of a bottom group tool's stripe button or tab: move it to the other
    /// panel.
    fn show_tool_menu(self: &Rc<Self>, tool: BottomTool, ev: &gdk::EventButton) {
        let right = self.on_right(tool);
        let menu = tab_groups::new_context_menu();
        let label = if right {
            "ui-move-to-bottom-panel"
        } else {
            "ui-move-to-right-panel"
        };
        let item = gtk::MenuItem::with_label(&self.t(label));
        let app = Rc::clone(self);
        tab_groups::on_menu_activate(&item, move || app.place_tool(tool, !right, None));
        menu.append(&item);
        tab_groups::popup_menu_at_pointer(menu, &self.window, ev, &ACTIVE_TOOL_MENU);
    }

    fn toggle_left(&self, tool: LeftTool) {
        if self.chrome.left_panel.is_visible() && self.left_tool.get() == tool {
            self.chrome.left_panel.hide();
            self.update_stripe();
            self.editor.canvas.grab_focus();
        } else {
            self.show_left(tool);
        }
    }

    /// Shows `tool` in its panel: the bottom one, or the right one when it is docked there.
    pub(crate) fn show_bottom(self: &Rc<Self>, tool: BottomTool, focus: bool) {
        if self.on_right(tool) {
            self.right_tool.set(Some(tool));
            self.chrome.right_stack.set_visible_child_name(tool.id());
            self.chrome.right_title.set_text(&self.t(tool.label_key()));
            let width = self.chrome.right_paned.allocated_width();
            // Not before the window has a size: the position would stick at 0.
            if !self.chrome.right_paned.is_position_set() && width > 1 {
                self.chrome
                    .right_paned
                    .set_position((width - RIGHT_PANEL_WIDTH).max(width / 2));
            }
            self.chrome.right_panel.show();
        } else {
            self.bottom_tool.set(tool);
            self.chrome.bottom_stack.set_visible_child_name(tool.id());
            self.chrome.bottom_panel.show();
        }
        self.update_stripe();
        match tool {
            BottomTool::Git => {
                self.sync_external_changes_now();
                self.panels.git_panel.refresh_if_dirty(self);
            }
            BottomTool::Commit => {
                // A sync that found changes has refreshed the visible page already.
                let refreshed = self.sync_external_changes_now();
                if !refreshed {
                    self.panels.git_panel.refresh_commit_tab(self);
                }
            }
            BottomTool::Docker => {
                self.panels.docker_panel.ensure_loaded(self);
            }
            BottomTool::Agents => self.panels.agents_panel.shown(self),
            BottomTool::Integrations => {
                self.panels.integrations_panel.ensure_loaded(self);
            }
            _ => {}
        }
        if focus && tool == BottomTool::Terminal {
            self.terminal.focus();
        }
    }

    fn toggle_bottom(self: &Rc<Self>, tool: BottomTool) {
        let (panel, shown) = if self.on_right(tool) {
            (
                &self.chrome.right_panel,
                self.right_tool.get() == Some(tool),
            )
        } else {
            (&self.chrome.bottom_panel, self.bottom_tool.get() == tool)
        };
        if panel.is_visible() && shown {
            panel.hide();
            self.update_stripe();
            self.editor.canvas.grab_focus();
        } else {
            self.show_bottom(tool, true);
        }
    }
}

// ----------------------------------------------------------------------------------------
// Chrome signal wiring & global shortcuts
// ----------------------------------------------------------------------------------------

/// Moving the bottom group's tools between the bottom and the right panel: a context menu on
/// their stripe buttons and tabs, and dragging a stripe button within a stripe or to the other.
/// The left group's buttons are dragged within their group to change the order.
fn connect_tool_window_moves(app: &Rc<App>) {
    let c = &app.chrome;
    let menu_on = |widget: &gtk::Button, tool: BottomTool| {
        let app = Rc::clone(app);
        widget.connect_button_press_event(move |_, ev| {
            if ev.button() == 3 && ev.event_type() == gdk::EventType::ButtonPress {
                app.show_tool_menu(tool, ev);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    };
    let target = gtk::TargetEntry::new(TOOL_WINDOW_DND, gtk::TargetFlags::SAME_APP, 0);
    for (tool, btn) in &c.stripe_bottom {
        let tool = *tool;
        menu_on(btn, tool);
        btn.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            std::slice::from_ref(&target),
            gdk::DragAction::MOVE,
        );
        btn.connect_drag_data_get(move |_, _, data, _, _| {
            data.set(&gdk::Atom::intern(TOOL_WINDOW_DND), 8, tool.id().as_bytes());
        });
        // The right stripe takes drops even while it is empty.
        let app_begin = Rc::clone(app);
        btn.connect_drag_begin(move |_, _| app_begin.chrome.right_stripe.show());
        let app_end = Rc::clone(app);
        btn.connect_drag_end(move |_, _| {
            let empty = app_end.tool_layout.borrow().1.is_empty();
            app_end.chrome.right_stripe.set_visible(!empty);
        });
    }
    for (tool, tab, _, _) in &c.bottom_tabs {
        menu_on(tab, *tool);
    }
    for (stripe, right) in [(&c.stripe_bottom_box, false), (&c.right_stripe_box, true)] {
        stripe.drag_dest_set(
            gtk::DestDefaults::ALL,
            std::slice::from_ref(&target),
            gdk::DragAction::MOVE,
        );
        let app = Rc::clone(app);
        stripe.connect_drag_data_received(move |stripe, _, _, y, data, _, _| {
            let id = String::from_utf8(data.data()).unwrap_or_default();
            let Some(tool) = BottomTool::from_id(&id) else {
                return;
            };
            let index = stripe_drop_index(stripe, y);
            // The dragged button moves once the drag has finished with it.
            let app = Rc::clone(&app);
            glib::idle_add_local_once(move || app.place_tool(tool, right, Some(index)));
        });
    }
    // The left group's buttons change their order within the group.
    let left_target = gtk::TargetEntry::new(LEFT_TOOL_WINDOW_DND, gtk::TargetFlags::SAME_APP, 0);
    for (tool, btn) in &c.stripe_left {
        let tool = *tool;
        btn.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            std::slice::from_ref(&left_target),
            gdk::DragAction::MOVE,
        );
        btn.connect_drag_data_get(move |_, _, data, _, _| {
            data.set(
                &gdk::Atom::intern(LEFT_TOOL_WINDOW_DND),
                8,
                tool.id().as_bytes(),
            );
        });
    }
    c.stripe_top_box.drag_dest_set(
        gtk::DestDefaults::ALL,
        std::slice::from_ref(&left_target),
        gdk::DragAction::MOVE,
    );
    {
        let app = Rc::clone(app);
        c.stripe_top_box
            .connect_drag_data_received(move |stripe, _, _, y, data, _, _| {
                let id = String::from_utf8(data.data()).unwrap_or_default();
                let Some(tool) = LeftTool::from_id(&id) else {
                    return;
                };
                let index = stripe_drop_index(stripe, y);
                let app = Rc::clone(&app);
                glib::idle_add_local_once(move || app.move_left_tool(tool, index));
            });
    }
    {
        let app = Rc::clone(app);
        c.right_hide.connect_clicked(move |_| {
            app.chrome.right_panel.hide();
            app.update_stripe();
            app.editor.canvas.grab_focus();
        });
    }
}

fn connect_chrome(app: &Rc<App>) {
    let c = &app.chrome;

    {
        let app = Rc::clone(app);
        c.search_btn
            .connect_clicked(move |_| search::open(&app, SearchScope::All));
    }
    {
        let app = Rc::clone(app);
        c.branch_btn.connect_clicked(move |btn| {
            git_branch_popup::show_branches_popover(&app, btn);
        });
    }
    {
        let app = Rc::clone(app);
        c.status_branch_btn.connect_clicked(move |btn| {
            git_branch_popup::show_branches_popover(&app, btn);
        });
    }
    {
        let app = Rc::clone(app);
        c.build_btn.connect_clicked(move |_| app.build_project());
    }
    if let Some(pop) = c.run_cfg_btn.popover() {
        let app = Rc::clone(app);
        let pop_box = c.run_cfg_pop_box.clone();
        pop.connect_show(move |p| {
            run_config_dialog::populate_run_menu_popover(&app, &pop_box, p);
        });
    }
    {
        let app = Rc::clone(app);
        c.run_btn.connect_clicked(move |_| app.run_selected());
    }
    {
        let app = Rc::clone(app);
        c.stop_btn.connect_clicked(move |_| app.stop_running());
    }
    {
        let app = Rc::clone(app);
        c.run_edit_btn
            .connect_clicked(move |_| run_config_dialog::show_run_config_dialog(&app, None));
    }
    {
        let app = Rc::clone(app);
        c.status_load_btn.connect_clicked(move |_| {
            app.refresh_memory_indicator();
            app.chrome.status_load_revealer.set_reveal_child(false);
            if let Some(pop) = app.chrome.status_mem_btn.popover() {
                pop.popup();
            }
        });
    }
    if let Some(pop) = c.status_mem_btn.popover() {
        let app = Rc::clone(app);
        pop.connect_show(move |_| app.refresh_memory_indicator());
    }
    {
        let app = Rc::clone(app);
        c.project_rename_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.project_btn.popover() {
                pop.popdown();
            }
            let app = Rc::clone(&app);
            glib::idle_add_local_once(move || app.rename_current_project());
        });
    }
    {
        let app = Rc::clone(app);
        c.project_open_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.project_btn.popover() {
                pop.popdown();
            }
            if let Some(dir) = pick_folder_dialog(&app.window) {
                app.open_project_prompt(dir);
            }
        });
    }
    {
        let app = Rc::clone(app);
        c.project_open_new_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.project_btn.popover() {
                pop.popdown();
            }
            if let Some(dir) = pick_folder_dialog(&app.window) {
                app.open_project_in_new_window(&dir);
            }
        });
    }
    {
        let app = Rc::clone(app);
        c.project_list.connect_row_activated(move |_, row| {
            let path = PathBuf::from(row.widget_name().as_str());
            if !path.is_dir() {
                return;
            }
            if let Some(pop) = app.chrome.project_btn.popover() {
                pop.popdown();
            }
            app.open_project_prompt(path);
        });
    }
    {
        let app = Rc::clone(app);
        c.theme_list.connect_row_activated(move |_, row| {
            let id = row.widget_name().to_string();
            app.switch_theme(&id);
        });
    }
    for (loc, btn) in &c.lang_buttons {
        let app = Rc::clone(app);
        let loc = *loc;
        btn.connect_clicked(move |_| app.set_locale(loc));
    }
    {
        let app = Rc::clone(app);
        c.keymap_jb.connect_clicked(move |_| {
            app.state
                .borrow_mut()
                .switch_keymap_preset(KeymapPreset::JetBrains);
            app.apply_labels();
            app.refresh_editor_chrome();
            app.refresh_status();
        });
    }
    {
        let app = Rc::clone(app);
        c.keymap_vsc.connect_clicked(move |_| {
            app.state
                .borrow_mut()
                .switch_keymap_preset(KeymapPreset::VsCode);
            app.apply_labels();
            app.refresh_editor_chrome();
            app.refresh_status();
        });
    }
    {
        let app = Rc::clone(app);
        c.keymap_configure_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.settings_btn.popover() {
                pop.popdown();
            }
            keymap_dialog::show_keymap_dialog(&app);
        });
    }
    {
        let app = Rc::clone(app);
        c.text_settings_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.settings_btn.popover() {
                pop.popdown();
            }
            settings_dialog::show_settings_dialog(&app);
        });
    }
    {
        let app = Rc::clone(app);
        c.plugins_header_btn.connect_clicked(move |_| {
            plugins_dialog::show_plugins_dialog(&app, None);
        });
    }
    {
        let app = Rc::clone(app);
        c.plugins_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.settings_btn.popover() {
                pop.popdown();
            }
            plugins_dialog::show_plugins_dialog(&app, None);
        });
    }
    {
        let app = Rc::clone(app);
        c.auto_save_check.connect_toggled(move |chk| {
            if app.auto_save_syncing.get() {
                return;
            }
            let enabled = chk.is_active();
            app.state.borrow_mut().set_auto_save_enabled(enabled);
            if enabled {
                app.auto_save_dirty_tabs();
            }
            app.refresh_status();
        });
    }
    {
        let app = Rc::clone(app);
        c.minimap_btn.connect_clicked(move |_| app.toggle_minimap());
    }
    {
        let app = Rc::clone(app);
        c.minimap_check.connect_toggled(move |chk| {
            if app.minimap_syncing.get() {
                return;
            }
            app.set_minimap_enabled(chk.is_active());
        });
    }
    // Dropping a dragged editor tab onto empty space in the tab strip appends it to the end.
    {
        const EDITOR_TAB_DND: &str = "application/x-glcode-editor-tab";
        let targets = [gtk::TargetEntry::new(
            EDITOR_TAB_DND,
            gtk::TargetFlags::SAME_APP,
            0,
        )];
        c.tab_scroll
            .drag_dest_set(gtk::DestDefaults::empty(), &targets, gdk::DragAction::MOVE);
        c.tab_scroll.connect_drag_motion(move |_, ctx, _, _, time| {
            ctx.drag_status(gdk::DragAction::MOVE, time);
            true
        });
        c.tab_scroll.connect_drag_drop(move |w, ctx, _, _, time| {
            w.drag_get_data(ctx, &gdk::Atom::intern(EDITOR_TAB_DND), time);
            true
        });
        let app = Rc::clone(app);
        c.tab_scroll
            .connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                w.stop_signal_emission_by_name("drag-data-received");
                let from = std::str::from_utf8(&data.data())
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok());
                ctx.drag_finish(from.is_some(), false, time);
                if let Some(from) = from {
                    let len = app.state.borrow().open_tabs.len();
                    if len > 0 {
                        let to = len - 1;
                        let app = Rc::clone(&app);
                        glib::idle_add_local_once(move || {
                            app.move_editor_tab_with_group(from, to, Some(None));
                        });
                    }
                }
            });
    }
    {
        let app = Rc::clone(app);
        c.nav_back_btn
            .connect_clicked(move |_| app.dispatch_gui_action("glcode.navigateBack"));
    }
    {
        let app = Rc::clone(app);
        c.nav_fwd_btn
            .connect_clicked(move |_| app.dispatch_gui_action("glcode.navigateForward"));
    }
    {
        let app = Rc::clone(app);
        c.split_v_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.split_btn.popover() {
                pop.popdown();
            }
            app.set_editor_split(SplitOrientation::Vertical);
        });
    }
    {
        let app = Rc::clone(app);
        c.split_h_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.split_btn.popover() {
                pop.popdown();
            }
            app.set_editor_split(SplitOrientation::Horizontal);
        });
    }
    {
        let app = Rc::clone(app);
        c.split_swap_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.split_btn.popover() {
                pop.popdown();
            }
            app.swap_split_panes();
        });
    }
    {
        let app = Rc::clone(app);
        c.split_unsplit_btn.connect_clicked(move |_| {
            if let Some(pop) = app.chrome.split_btn.popover() {
                pop.popdown();
            }
            app.set_editor_split(SplitOrientation::Single);
        });
    }
    {
        let app = Rc::clone(app);
        c.status_lsp_btn.connect_clicked(move |btn| {
            popups::show_lsp_status_popover(&app, btn);
        });
    }
    for btn in [&c.banner_trust, &c.settings_trust, &c.status_trust] {
        let app = Rc::clone(app);
        btn.connect_clicked(move |_| app.trust_project());
    }
    {
        let app = Rc::clone(app);
        c.banner_close.connect_clicked(move |_| {
            app.banner_dismissed.set(true);
            app.chrome.banner.set_reveal_child(false);
        });
    }
    for (tool, btn) in &c.stripe_left {
        let app = Rc::clone(app);
        let tool = *tool;
        btn.connect_clicked(move |_| app.toggle_left(tool));
    }
    for (tool, btn) in &c.stripe_bottom {
        let app = Rc::clone(app);
        let tool = *tool;
        btn.connect_clicked(move |_| app.toggle_bottom(tool));
    }
    for (tool, btn, _, _) in &c.bottom_tabs {
        let app = Rc::clone(app);
        let tool = *tool;
        btn.connect_clicked(move |_| app.show_bottom(tool, true));
    }
    {
        let app = Rc::clone(app);
        c.left_new
            .connect_clicked(move |btn| project_menu::show_new_menu_at(&app, btn));
    }
    {
        let app = Rc::clone(app);
        c.left_refresh
            .connect_clicked(move |_| app.synchronize_from_disk());
    }
    {
        let app = Rc::clone(app);
        c.left_locate.connect_clicked(move |_| {
            panels::reveal_active_in_tree(&app);
            app.panels.project_tree.grab_focus();
        });
    }
    {
        let app = Rc::clone(app);
        c.left_collapse
            .connect_clicked(move |_| panels::collapse_all(&app));
    }
    {
        let app = Rc::clone(app);
        c.left_hide.connect_clicked(move |_| {
            app.chrome.left_panel.hide();
            app.update_stripe();
        });
    }
    {
        let app = Rc::clone(app);
        c.bottom_hide.connect_clicked(move |_| {
            app.chrome.bottom_panel.hide();
            app.update_stripe();
            app.editor.canvas.grab_focus();
        });
    }
    {
        let app = Rc::clone(app);
        c.bottom_refresh
            .connect_clicked(move |_| app.refresh_tool(app.bottom_tool.get()));
    }
    {
        let app = Rc::clone(app);
        c.right_refresh.connect_clicked(move |_| {
            if let Some(tool) = app.right_tool.get() {
                app.refresh_tool(tool);
            }
        });
    }

    // Go to line popover
    if let Some(pop) = c.status_pos_btn.popover() {
        let app2 = Rc::clone(app);
        pop.connect_show(move |_| {
            let e = &app2.chrome.goto_entry;
            e.set_text("");
            e.grab_focus();
        });
    }
    {
        let app = Rc::clone(app);
        c.goto_entry.connect_activate(move |e| {
            let text = e.text().to_string();
            let mut parts = text.split([':', ',']);
            let line = parts.next().and_then(|s| s.trim().parse::<u32>().ok());
            let col = parts.next().and_then(|s| s.trim().parse::<usize>().ok());
            if let Some(line) = line {
                let mut wb = app.state.borrow_mut();
                wb.jump_active_to_line(line.max(1));
                if let (Some(col), Some(tab)) = (col, wb.active_tab_mut()) {
                    let ln = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
                    let off = tab.doc.buffer.line_col_to_byte(ln, col.saturating_sub(1));
                    tab.doc.cursors = glcode_editor::CursorSet::new(off);
                }
            }
            if let Some(pop) = app.chrome.status_pos_btn.popover() {
                pop.popdown();
            }
            app.after_cursor_move(true);
            app.editor.canvas.grab_focus();
        });
    }

    // Window-level shortcuts + Double Shift detection.
    {
        let app = Rc::clone(app);
        app.window
            .clone()
            .connect_key_press_event(move |_, ev| handle_global_key(&app, ev));
    }
    {
        let app = Rc::clone(app);
        app.window.clone().connect_key_release_event(move |_, ev| {
            use gdk::keys::constants as key;
            let kv = ev.keyval();
            let double_enabled = app
                .state
                .borrow()
                .keymap
                .shortcut_for("glcode.searchEverywhere")
                .is_some_and(|s| s.eq_ignore_ascii_case("Double Shift"));
            let double = double_enabled
                && (kv == key::Shift_L || kv == key::Shift_R)
                && app.state.borrow_mut().double_shift.on_shift_release();
            if double {
                // Double Shift opens Search Everywhere (or resets the popup to "All").
                search::open(&app, SearchScope::All);
            }
            glib::Propagation::Proceed
        });
    }
}

fn handle_global_key(app: &Rc<App>, ev: &gdk::EventKey) -> glib::Propagation {
    use gdk::keys::constants as key;
    let kv = ev.keyval();
    let mods = ev.state();
    let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
    let alt = mods.contains(gdk::ModifierType::MOD1_MASK);

    if kv == key::Shift_L || kv == key::Shift_R {
        app.state.borrow_mut().double_shift.on_shift_press();
        return glib::Propagation::Proceed;
    }
    app.state.borrow_mut().double_shift.on_other_key();

    if app.search.is_open() {
        if kv == key::Escape {
            search::close(app);
            return glib::Propagation::Stop;
        }
        return glib::Propagation::Proceed;
    }
    // Find in Files and name prompts handle their own keys (Esc, ↑/↓, Enter).
    if app.find.is_open() || app.prompt.is_open() {
        return glib::Propagation::Proceed;
    }

    // Resolve shortcut against the live user-customizable keymap (layout-independent on RU/EN!).
    let shortcut = keymap_dialog::event_to_shortcut_string(ev);
    let resolved = shortcut
        .as_deref()
        .and_then(|sc| app.state.borrow().keymap.resolve(sc).map(str::to_string));

    // Tool window toggles work everywhere (including while the embedded terminal has focus).
    if let Some(action) = resolved.as_deref() {
        match action {
            "glcode.toggleProjectTree" => {
                app.toggle_left(LeftTool::Project);
                return glib::Propagation::Stop;
            }
            "glcode.toggleBookmarks" => {
                app.toggle_left(LeftTool::Bookmarks);
                return glib::Propagation::Stop;
            }
            "glcode.toggleTodo" => {
                app.toggle_left(LeftTool::Todo);
                return glib::Propagation::Stop;
            }
            "glcode.toggleStructure" => {
                app.toggle_left(LeftTool::Structure);
                return glib::Propagation::Stop;
            }
            "glcode.toggleEndpoints" => {
                app.toggle_left(LeftTool::Endpoints);
                return glib::Propagation::Stop;
            }
            "glcode.toggleRun" => {
                app.toggle_bottom(BottomTool::Run);
                return glib::Propagation::Stop;
            }
            "glcode.toggleProblems" => {
                app.toggle_bottom(BottomTool::Problems);
                return glib::Propagation::Stop;
            }
            "glcode.toggleServices" => {
                app.toggle_bottom(BottomTool::Services);
                return glib::Propagation::Stop;
            }
            "glcode.toggleGit" => {
                app.toggle_bottom(BottomTool::Git);
                return glib::Propagation::Stop;
            }
            "glcode.toggleDatabase" => {
                app.toggle_bottom(BottomTool::Database);
                return glib::Propagation::Stop;
            }
            "glcode.toggleTerminal" => {
                app.toggle_bottom(BottomTool::Terminal);
                return glib::Propagation::Stop;
            }
            _ => {}
        }
    }

    // Keep shell-friendly keys for the terminal (Ctrl+N, Ctrl+W, Ctrl+S, Ctrl+C, etc.).
    if app.terminal.has_focus() {
        return glib::Propagation::Proceed;
    }

    // Route rich-text shortcuts and native editing keys to the Markdown WYSIWYG editor when focused.
    if app.markdown.wysiwyg_has_focus() {
        if app.markdown.handle_wysiwyg_key(app, ev) == glib::Propagation::Stop {
            return glib::Propagation::Stop;
        }
        if !matches!(
            resolved.as_deref(),
            Some(
                "glcode.saveFile"
                    | "glcode.saveAll"
                    | "glcode.closeTab"
                    | "glcode.nextTab"
                    | "glcode.prevTab"
                    | "glcode.searchEverywhere"
                    | "glcode.actionPalette"
                    | "glcode.findInFiles"
                    | "glcode.openKeymap"
                    | "glcode.openSettings"
                    | "glcode.openPlugins"
                    | "glcode.markdown.modeWysiwyg"
                    | "glcode.markdown.modeLive"
                    | "glcode.markdown.modePreview"
                    | "glcode.markdown.modeSource"
            )
        ) {
            return glib::Propagation::Proceed;
        }
    }

    // Mnemonic bookmarks jump: Ctrl+0..9 (only if not rebound to another action)
    if resolved.is_none() && ctrl && !alt && !shift {
        if let Some(ch) = kv.to_unicode().filter(|c| c.is_ascii_digit()) {
            if app.state.borrow_mut().jump_to_mnemonic_bookmark(ch) {
                app.after_navigation();
            } else {
                app.refresh_status();
            }
            return glib::Propagation::Stop;
        }
    }

    // Global IDE actions dispatched from live `wb.keymap`.
    if let Some(action) = resolved.as_deref() {
        let is_global = matches!(
            action,
            "glcode.searchEverywhere"
                | "glcode.actionPalette"
                | "glcode.gotoFile"
                | "glcode.gotoType"
                | "glcode.gotoSymbol"
                | "glcode.findInFiles"
                | "glcode.replaceInFiles"
                | "glcode.navigateBack"
                | "glcode.navigateForward"
                | "glcode.lastEditLocation"
                | "glcode.fileStructure"
                | "glcode.recentFiles"
                | "glcode.recentLocations"
                | "glcode.gotoLine"
                | "glcode.saveFile"
                | "glcode.saveAll"
                | "glcode.reloadFromDisk"
                | "glcode.openInBrowser"
                | "glcode.closeTab"
                | "glcode.nextTab"
                | "glcode.prevTab"
                | "glcode.splitVertical"
                | "glcode.splitHorizontal"
                | "glcode.unsplit"
                | "glcode.toggleMinimap"
                | "glcode.increaseFontSize"
                | "glcode.decreaseFontSize"
                | "glcode.resetFontSize"
                | "glcode.buildProject"
                | "glcode.stopRun"
                | "glcode.editRunConfigurations"
                | "glcode.run"
                | "glcode.runContext"
                | "glcode.debugContext"
                | "glcode.gitCommit"
                | "glcode.gitPush"
                | "glcode.gitPull"
                | "glcode.gitFetch"
                | "glcode.gitBranches"
                | "glcode.gitNewBranch"
                | "glcode.gitAdd"
                | "glcode.gitRollback"
                | "glcode.gitDiff"
                | "glcode.gitStash"
                | "glcode.toggleBookmark"
                | "glcode.toggleBookmarkMnemonic"
                | "glcode.showBookmarks"
                | "glcode.openKeymap"
                | "glcode.openSettings"
                | "glcode.openPlugins"
                | "glcode.markdown.modeWysiwyg"
                | "glcode.markdown.modeLive"
                | "glcode.markdown.modePreview"
                | "glcode.markdown.modeSource"
                | "glcode.openProjectNewWindow"
                | "glcode.newTerminalTab"
        );
        if is_global {
            // Actions on the file at the caret act on the split pane's file when it has the focus.
            let per_file = matches!(
                action,
                "glcode.toggleBookmark"
                    | "glcode.toggleBookmarkMnemonic"
                    | "glcode.fileStructure"
                    | "glcode.actionPalette"
            );
            if per_file && app.editor.split_canvas.has_focus() {
                editor::run_in_split(app, || app.dispatch_gui_action(action));
            } else {
                app.dispatch_gui_action(action);
            }
            return glib::Propagation::Stop;
        }
    }

    // Fallback Ctrl+PageUp / Ctrl+PageDown tab switching when not bound elsewhere.
    if resolved.is_none() && ctrl && !alt && (kv == key::Page_Down || kv == key::Page_Up) {
        app.cycle_tab(if kv == key::Page_Up { -1 } else { 1 });
        return glib::Propagation::Stop;
    }

    // Escape returns focus from tool windows back to the primary editor canvas.
    if kv == key::Escape && !app.editor.canvas.has_focus() && !app.editor.split_canvas.has_focus() {
        let focus_in_entry = app
            .window
            .focused_widget()
            .is_some_and(|w| w.is::<gtk::Entry>() || w.is::<gtk::TextView>());
        if focus_in_entry {
            return glib::Propagation::Proceed;
        }
        app.editor.canvas.grab_focus();
        return glib::Propagation::Stop;
    }

    glib::Propagation::Proceed
}

/// Formats a memory reading, or an em dash when the platform reports none (rather than a
/// misleading "0.0 MB").
fn fmt_mem(kb: Option<u64>) -> String {
    kb.map_or_else(|| "\u{2014}".to_string(), format_memory_kb)
}

#[cfg(test)]
mod tool_window_layout_tests {
    use super::*;

    #[test]
    fn saved_layout_splits_the_bottom_group_and_keeps_every_tool() {
        let ids = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (bottom, right) = tool_window_layout(&ToolWindowSettings::default());
        assert_eq!(bottom, BottomTool::ALL.to_vec());
        assert!(right.is_empty());
        let saved = ToolWindowSettings {
            bottom: ids(&["git", "terminal", "nonsense", "git"]),
            right: ids(&["agents", "git"]),
            ..ToolWindowSettings::default()
        };
        let (bottom, right) = tool_window_layout(&saved);
        assert_eq!(right, [BottomTool::Agents, BottomTool::Git]);
        // `git` is already on the right; the tools it leaves out follow in their default order.
        assert_eq!(bottom[0], BottomTool::Terminal);
        assert_eq!(bottom.len() + right.len(), BottomTool::ALL.len());
        assert!(!bottom.contains(&BottomTool::Agents));
    }

    #[test]
    fn saved_left_order_keeps_every_tool_once() {
        assert_eq!(left_tool_order(&[]), LeftTool::ALL.to_vec());
        let ids: Vec<String> = ["todo", "nonsense", "project", "todo"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            left_tool_order(&ids),
            [
                LeftTool::Todo,
                LeftTool::Project,
                LeftTool::Bookmarks,
                LeftTool::Structure,
                LeftTool::Endpoints,
            ]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_live_executable_recovers_replaced_linux_binary() {
        let dir = std::env::temp_dir().join(format!("glcode-exe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real_bin = dir.join("glcode");
        std::fs::write(&real_bin, b"#!/bin/sh\n").unwrap();

        let deleted_view = PathBuf::from(format!("{} (deleted)", real_bin.display()));
        assert_eq!(resolve_live_executable(deleted_view), real_bin);
        assert_eq!(resolve_live_executable(real_bin.clone()), real_bin);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod fs_event_filter_tests {
    use super::fs_event_changes_tree;
    use notify::event::{
        AccessKind, AccessMode, CreateKind, EventKind, MetadataKind, ModifyKind, RemoveKind,
    };

    #[test]
    fn reads_do_not_trigger_rescans_but_changes_do() {
        assert!(!fs_event_changes_tree(&EventKind::Access(
            AccessKind::Open(AccessMode::Any)
        )));
        assert!(!fs_event_changes_tree(&EventKind::Access(
            AccessKind::Close(AccessMode::Read)
        )));
        assert!(!fs_event_changes_tree(&EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::AccessTime)
        )));
        assert!(fs_event_changes_tree(&EventKind::Create(CreateKind::File)));
        assert!(fs_event_changes_tree(&EventKind::Remove(
            RemoveKind::Folder
        )));
        assert!(fs_event_changes_tree(&EventKind::Modify(ModifyKind::Any)));
    }
}

#[cfg(test)]
mod fs_watch_worker_tests {
    use super::FsWatchWorker;
    use glcode_index::scanner::ScanConfig;
    use glcode_index::watcher::WorkspaceWatcher;
    use std::time::{Duration, Instant};

    /// Startup regression guard: reading the tree (as language servers, git, the indexer and
    /// the watcher itself do) must not trigger scans, while a real change still does.
    #[test]
    fn reads_never_rescan_but_changes_are_detected() {
        let dir = std::env::temp_dir().join(format!("glcode-watch-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["a", "a/b", "c"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["a/one.go", "a/b/two.go", "c/three.go", "main.go"] {
            std::fs::write(dir.join(f), "package main\n").unwrap();
        }
        let cfg = ScanConfig::default();
        let seed = WorkspaceWatcher::with_config(dir.clone(), Duration::ZERO, &cfg);
        let worker = FsWatchWorker::spawn(seed, cfg);
        std::thread::sleep(Duration::from_millis(300));
        let before = worker.scan_count();

        let until = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < until {
            for f in ["a/one.go", "a/b/two.go", "c/three.go", "main.go"] {
                let _ = std::fs::read(dir.join(f));
            }
            for d in ["", "a", "a/b", "c"] {
                let _ = std::fs::read_dir(dir.join(d)).map(|rd| rd.count());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Without native notifications (no inotify instance left) the worker polls every
        // 750 ms, and the polls scan whatever happens; a change is still detected.
        let native = worker.has_native_notifications();
        if native {
            assert_eq!(
                worker.scan_count(),
                before,
                "reading files and listing directories must not schedule scans"
            );
        }

        std::fs::write(dir.join("a/b/new.go"), "package main\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = None;
        while Instant::now() < deadline && seen.is_none() {
            std::thread::sleep(Duration::from_millis(50));
            seen = worker.drain_merged();
        }
        let delta = seen.expect("a created file is detected");
        assert!(format!("{delta:?}").contains("new.go"));
        // Settles: the scan that found the change does not start a loop.
        if native {
            let settled = worker.scan_count();
            std::thread::sleep(Duration::from_millis(800));
            assert!(worker.scan_count() <= settled + 1);
        }
        worker.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A workspace with `a.go`, `b.go` and an ignored `debug.log`, and a worker watching it,
    /// ready for events.
    fn watched_workspace(tag: &str) -> (std::path::PathBuf, FsWatchWorker) {
        let dir = std::env::temp_dir().join(format!("glcode-watch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.go", "b.go", "debug.log"] {
            std::fs::write(dir.join(f), "package main\n").unwrap();
        }
        std::fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        let cfg = ScanConfig::default();
        let seed = WorkspaceWatcher::with_config(dir.clone(), Duration::ZERO, &cfg);
        let worker = FsWatchWorker::spawn(seed, cfg);
        std::thread::sleep(Duration::from_millis(300));
        (dir, worker)
    }

    /// Everything the worker reports within `wait`, as one debug string.
    fn reported(worker: &FsWatchWorker, wait: Duration) -> String {
        let deadline = Instant::now() + wait;
        let mut all = String::new();
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            if let Some(delta) = worker.drain_merged() {
                all.push_str(&format!("{delta:?}"));
            }
        }
        all
    }

    /// An agent writes `b.go` while the IDE saves `a.go` (#25): the save must not hide the
    /// agent's change, and must not be reported as an external change itself. Saving an
    /// ignored file must not make the next scan report it deleted.
    #[test]
    fn a_save_does_not_hide_an_external_change_made_meanwhile() {
        let (dir, worker) = watched_workspace("save");
        std::fs::write(dir.join("b.go"), "package main\n\n// TODO: check\n").unwrap();
        std::fs::write(dir.join("a.go"), "package main\n\nfunc main() {}\n").unwrap();
        std::fs::write(dir.join("debug.log"), "saved from a tab\n").unwrap();
        worker.saved(vec!["a.go".into(), "debug.log".into()]);

        let seen = reported(&worker, Duration::from_secs(2));
        assert!(
            seen.contains("b.go"),
            "the external change is reported: {seen}"
        );
        assert!(!seen.contains("a.go"), "the IDE's own save is not: {seen}");
        assert!(!seen.contains("debug.log"), "nor the ignored file: {seen}");
        worker.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A resync (after a Project view file operation) takes a new baseline of the tree. A change
    /// seen just before it, still waiting for its scan, is reported instead of becoming part of
    /// that baseline.
    #[test]
    fn a_resync_reports_a_change_that_is_waiting_for_its_scan() {
        let (dir, worker) = watched_workspace("resync");
        std::fs::write(dir.join("b.go"), "package main\n\n// TODO: check\n").unwrap();
        // The native event, queued ahead of the resync (as when it arrives within the
        // debounce), without depending on how fast inotify delivers it.
        worker.cmd_tx.send(super::WatchCmd::FsEvent).unwrap();
        worker.resync(ScanConfig::default());

        let seen = reported(&worker, Duration::from_secs(1));
        assert!(seen.contains("b.go"), "the change is reported: {seen}");
        worker.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
