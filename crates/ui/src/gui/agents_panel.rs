//! Dedicated AI Agents tool window:
//!
//! - **Chat** page (`agent_chat`): conversations with the agent CLIs run headless, shown as
//!   messages and tool calls.
//! - **Terminal** page:
//! - Auto-detects installed CLI agent harnesses (`Claude Code`, `Codex CLI`, `Antigravity CLI`,
//!   `OpenCode`) with on-demand parallel `--version` probe.
//! - Multi-session launcher supporting optional Git Worktree isolation (`.glcode/worktrees/<slug>`
//!   on branch `agent/<slug>`), spawning each agent inside a dedicated live PTY tab in Terminal.
//! - 1-click IDE Context Push (`Send Active File`, `Send Selection`, `Send Problems`) enforcing
//!   secret file exclusion globs (`.env`, `*.pem`, `*.key`, `*secret*`).
//! - Live Git Diff reviewer for inspecting edits made in the agent's worktree or workspace.
//! - Built-in `MCP Server Config…` dialog showing copy-ready `glcode mcp <workspace>` setup.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use glcode_core::agents::{detect_ai_harnesses, AgentSessionStatus, DetectedHarness, HarnessKind};
use glcode_core::integrations::branch_name_from_task;
use glcode_vcs::GitRepo;
use gtk::prelude::*;

use super::agent_chat::AgentChat;
use super::style::{add_class, set_class};
use super::terminal::TerminalView;
use super::App;

/// What an agent launch needs once its optional worktree is ready.
struct PendingLaunch {
    harness: HarnessKind,
    program: String,
    workspace_root: PathBuf,
    task_title: String,
    initial_prompt: String,
}

pub(super) enum WorktreeSetupError {
    NotARepo,
    Git(String),
}

/// Creates `.glcode/worktrees/<slug>` on a new `agent/<slug>` branch for an agent task.
/// Returns `(directory, branch)`. Runs on a worker thread.
pub(super) fn create_agent_worktree(
    root: &std::path::Path,
    task_title: &str,
) -> Result<(PathBuf, String), WorktreeSetupError> {
    let repo = GitRepo::open(root).map_err(|_| WorktreeSetupError::NotARepo)?;
    let slug = branch_name_from_task("agent", None, task_title);
    let wt_dir = root
        .join(".glcode")
        .join("worktrees")
        .join(slug.replace('/', "-"));
    if let Some(parent) = wt_dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    repo.add_worktree(&wt_dir, &slug, true)
        .map_err(|e| WorktreeSetupError::Git(e.to_string()))?;
    Ok((wt_dir, slug))
}

#[derive(Debug, Clone)]
struct GuiAgentSession {
    id: String,
    harness: HarnessKind,
    task_title: String,
    initial_prompt: String,
    status: AgentSessionStatus,
    cwd: PathBuf,
    worktree_path: Option<PathBuf>,
    branch_name: Option<String>,
    terminal_tab_id: Option<u64>,
}

pub(crate) struct AgentsPanel {
    pub root: gtk::Box,
    pub chat: AgentChat,
    pages: gtk::Stack,
    chat_page_btn: gtk::Button,
    terminal_page_btn: gtk::Button,
    team_btn: gtk::Button,

    // Top bar
    harnesses_box: gtk::Box,
    detect_btn: gtk::Button,
    mcp_btn: gtk::Button,
    offline_check: gtk::CheckButton,

    // Left: launcher + sessions
    launcher_title_lbl: gtk::Label,
    harness_combo: gtk::ComboBoxText,
    task_entry: gtk::Entry,
    prompt_lbl: gtk::Label,
    prompt_view: gtk::TextView,
    worktree_check: gtk::CheckButton,
    launch_btn: gtk::Button,
    send_to_active_btn: gtk::Button,
    sessions_hdr_lbl: gtk::Label,
    sessions_list: gtk::ListBox,
    sessions_empty: gtk::Label,

    // Right: active session controls + context push + git diff
    session_title_lbl: gtk::Label,
    session_meta_lbl: gtk::Label,
    focus_term_btn: gtk::Button,
    send_prompt_btn: gtk::Button,
    refresh_diff_btn: gtk::Button,
    remove_wt_btn: gtk::Button,
    mark_done_btn: gtk::Button,

    ctx_lbl: gtk::Label,
    send_file_btn: gtk::Button,
    send_sel_btn: gtk::Button,
    send_probs_btn: gtk::Button,

    diff_hdr_lbl: gtk::Label,
    diff_view: gtk::TextView,

    // State
    sessions: RefCell<Vec<GuiAgentSession>>,
    selected_session_id: RefCell<Option<String>>,
    probing_versions: Cell<bool>,
}

pub(super) fn disable_combo_scroll(combo: &gtk::ComboBoxText) {
    combo.connect_scroll_event(|c, _| {
        c.stop_signal_emission_by_name("scroll-event");
        glib::Propagation::Proceed
    });
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    sw.add(child);
    sw
}

fn clear_box(b: &gtk::Box) {
    for child in b.children() {
        b.remove(&child);
    }
}

fn clear_list(list: &gtk::ListBox) {
    for child in list.children() {
        list.remove(&child);
    }
}

impl AgentsPanel {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&root, "glc-agents-panel");

        // ---- Top harness strip ----
        let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        add_class(&top_bar, "glc-subbar");

        // Chat | Terminal
        let page_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        add_class(&page_group, "glc-md-mode-group");
        let chat_page_btn = gtk::Button::with_label("Chat");
        let terminal_page_btn = gtk::Button::with_label("Terminal");
        for b in [&chat_page_btn, &terminal_page_btn] {
            add_class(b, "glc-md-mode-btn");
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            page_group.pack_start(b, false, false, 0);
        }
        add_class(&chat_page_btn, "glc-active");
        top_bar.pack_start(&page_group, false, false, 2);
        let team_btn = gtk::Button::with_label("Team Board");
        add_class(&team_btn, "glc-btn-sm");
        team_btn.set_can_focus(false);
        top_bar.pack_start(&team_btn, false, false, 2);

        let harnesses_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let detect_btn = gtk::Button::with_label("Detect Versions");
        add_class(&detect_btn, "glc-btn-sm");
        detect_btn.set_can_focus(false);

        let mcp_btn = gtk::Button::with_label("MCP Server Config…");
        add_class(&mcp_btn, "glc-btn-sm");
        mcp_btn.set_can_focus(false);

        let offline_check = gtk::CheckButton::with_label("AI Offline Mode");
        offline_check.set_can_focus(false);

        top_bar.pack_end(&offline_check, false, false, 2);

        // The installed CLIs, their versions and the MCP setup belong to the Terminal page;
        // the chat picks its CLI itself.
        let strip_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        add_class(&strip_bar, "glc-subbar");
        let harnesses_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        harnesses_sw.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        harnesses_sw.add(&harnesses_box);
        strip_bar.pack_start(&harnesses_sw, true, true, 0);
        strip_bar.pack_end(&mcp_btn, false, false, 2);
        strip_bar.pack_end(&detect_btn, false, false, 2);

        // ---- Master-detail paned ----
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_position(390);

        // Left side: New Agent Session form + Sessions list
        let left_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        left_box.set_size_request(290, -1);

        let form = gtk::Box::new(gtk::Orientation::Vertical, 5);
        add_class(&form, "glc-card");
        form.set_margin_top(6);
        form.set_margin_start(8);
        form.set_margin_end(8);
        form.set_margin_bottom(2);

        let launcher_title_lbl = gtk::Label::new(Some("New Agent Session"));
        launcher_title_lbl.set_halign(gtk::Align::Start);
        add_class(&launcher_title_lbl, "glc-bold");

        let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let harness_combo = gtk::ComboBoxText::new();
        harness_combo.append(Some("claude"), "Claude Code (claude)");
        harness_combo.append(Some("codex"), "Codex CLI (codex)");
        harness_combo.append(Some("agy"), "Antigravity CLI (agy)");
        harness_combo.append(Some("opencode"), "OpenCode (opencode)");
        harness_combo.set_active_id(Some("claude"));
        disable_combo_scroll(&harness_combo);

        let launch_btn = gtk::Button::with_label("Launch Agent");
        add_class(&launch_btn, "glc-primary");
        launch_btn.set_can_focus(false);
        top_row.pack_start(&harness_combo, true, true, 0);
        top_row.pack_end(&launch_btn, false, false, 0);

        let task_entry = gtk::Entry::new();
        task_entry.set_placeholder_text(Some("Task title (e.g. Fix Redis timeout)"));

        let prompt_lbl = gtk::Label::new(Some("Task Prompt (sent directly to agent)"));
        prompt_lbl.set_halign(gtk::Align::Start);
        add_class(&prompt_lbl, "glc-dim");

        let prompt_view = gtk::TextView::new();
        prompt_view.set_wrap_mode(gtk::WrapMode::WordChar);
        prompt_view.set_left_margin(6);
        prompt_view.set_right_margin(6);
        prompt_view.set_top_margin(4);
        prompt_view.set_bottom_margin(4);
        let prompt_sw = scrolled(&prompt_view);
        prompt_sw.set_size_request(-1, 78);
        add_class(&prompt_sw, "glc-db-sql-frame");

        let bottom_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let worktree_check = gtk::CheckButton::with_label("Isolate in Git Worktree");
        worktree_check.set_can_focus(false);
        let send_to_active_btn = gtk::Button::with_label("Send to Active Session");
        add_class(&send_to_active_btn, "glc-btn-sm");
        send_to_active_btn.set_can_focus(false);
        send_to_active_btn.set_sensitive(false);
        bottom_row.pack_start(&worktree_check, true, true, 0);
        bottom_row.pack_end(&send_to_active_btn, false, false, 0);

        form.pack_start(&launcher_title_lbl, false, false, 0);
        form.pack_start(&top_row, false, false, 0);
        form.pack_start(&task_entry, false, false, 0);
        form.pack_start(&prompt_lbl, false, false, 0);
        form.pack_start(&prompt_sw, false, false, 0);
        form.pack_start(&bottom_row, false, false, 0);

        let sessions_hdr_lbl = gtk::Label::new(Some("SESSIONS"));
        sessions_hdr_lbl.set_halign(gtk::Align::Start);
        sessions_hdr_lbl.set_margin_start(10);
        sessions_hdr_lbl.set_margin_top(4);
        add_class(&sessions_hdr_lbl, "glc-section-title");

        let sessions_list = gtk::ListBox::new();
        sessions_list.set_selection_mode(gtk::SelectionMode::Single);
        let sessions_empty = gtk::Label::new(Some(
            "No AI agent sessions yet. Choose a CLI harness and click Launch Agent.",
        ));
        sessions_empty.set_line_wrap(true);
        sessions_empty.set_justify(gtk::Justification::Center);
        sessions_empty.set_margin_top(20);
        sessions_empty.set_margin_start(14);
        sessions_empty.set_margin_end(14);
        add_class(&sessions_empty, "glc-empty");
        sessions_empty.show();
        sessions_list.set_placeholder(Some(&sessions_empty));

        left_box.pack_start(&form, false, false, 0);
        left_box.pack_start(&sessions_hdr_lbl, false, false, 0);
        left_box.pack_start(&scrolled(&sessions_list), true, true, 0);

        // Right side: Session controls + Context push + Git Diff reviewer
        let right_box = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let sess_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&sess_bar, "glc-subbar");
        let session_title_lbl = gtk::Label::new(Some("Workspace"));
        session_title_lbl.set_halign(gtk::Align::Start);
        session_title_lbl.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&session_title_lbl, "glc-bold");
        let session_meta_lbl = gtk::Label::new(None);
        session_meta_lbl.set_halign(gtk::Align::Start);
        session_meta_lbl.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&session_meta_lbl, "glc-dim");

        let focus_term_btn = gtk::Button::with_label("Focus Terminal");
        add_class(&focus_term_btn, "glc-primary");
        focus_term_btn.set_can_focus(false);
        focus_term_btn.set_sensitive(false);

        let send_prompt_btn = gtk::Button::with_label("Send Prompt");
        add_class(&send_prompt_btn, "glc-btn-sm");
        send_prompt_btn.set_can_focus(false);
        send_prompt_btn.set_sensitive(false);

        let refresh_diff_btn = gtk::Button::with_label("Refresh Diff");
        add_class(&refresh_diff_btn, "glc-btn-sm");
        refresh_diff_btn.set_can_focus(false);

        let remove_wt_btn = gtk::Button::with_label("Remove Worktree");
        add_class(&remove_wt_btn, "glc-btn-sm");
        remove_wt_btn.set_can_focus(false);
        remove_wt_btn.set_sensitive(false);

        let mark_done_btn = gtk::Button::with_label("Mark Done");
        add_class(&mark_done_btn, "glc-btn-sm");
        mark_done_btn.set_can_focus(false);
        mark_done_btn.set_sensitive(false);

        sess_bar.pack_start(&session_title_lbl, false, false, 2);
        sess_bar.pack_start(&session_meta_lbl, true, true, 4);
        sess_bar.pack_end(&mark_done_btn, false, false, 0);
        sess_bar.pack_end(&remove_wt_btn, false, false, 0);
        sess_bar.pack_end(&refresh_diff_btn, false, false, 0);
        sess_bar.pack_end(&send_prompt_btn, false, false, 0);
        sess_bar.pack_end(&focus_term_btn, false, false, 0);

        let ctx_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&ctx_bar, "glc-subbar");
        let ctx_lbl = gtk::Label::new(Some("Send IDE Context:"));
        add_class(&ctx_lbl, "glc-dim");
        let send_file_btn = gtk::Button::with_label("Send Active File");
        let send_sel_btn = gtk::Button::with_label("Send Selection");
        let send_probs_btn = gtk::Button::with_label("Send Problems");
        for b in [&send_file_btn, &send_sel_btn, &send_probs_btn] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
        }
        ctx_bar.pack_start(&ctx_lbl, false, false, 2);
        ctx_bar.pack_start(&send_file_btn, false, false, 0);
        ctx_bar.pack_start(&send_sel_btn, false, false, 0);
        ctx_bar.pack_start(&send_probs_btn, false, false, 0);

        let diff_hdr_lbl = gtk::Label::new(Some("Workspace / Worktree Changes (Git Diff)"));
        diff_hdr_lbl.set_halign(gtk::Align::Start);
        diff_hdr_lbl.set_margin_start(10);
        diff_hdr_lbl.set_margin_top(4);
        diff_hdr_lbl.set_margin_bottom(2);
        add_class(&diff_hdr_lbl, "glc-section-title");

        let diff_view = gtk::TextView::new();
        diff_view.set_editable(false);
        diff_view.set_cursor_visible(false);
        diff_view.set_monospace(true);
        diff_view.set_wrap_mode(gtk::WrapMode::None);
        diff_view.set_left_margin(8);
        diff_view.set_right_margin(8);
        diff_view.set_top_margin(6);
        diff_view.set_bottom_margin(6);
        add_class(&diff_view, "glc-log");

        if let Some(buf) = diff_view.buffer() {
            let tag_add = gtk::TextTag::new(Some("diff-add"));
            tag_add.set_foreground(Some("#50c878"));
            let tag_del = gtk::TextTag::new(Some("diff-del"));
            tag_del.set_foreground(Some("#f06c75"));
            let tag_hunk = gtk::TextTag::new(Some("diff-hunk"));
            tag_hunk.set_foreground(Some("#61afef"));
            let table = buf.tag_table();
            if let Some(tbl) = table {
                tbl.add(&tag_add);
                tbl.add(&tag_del);
                tbl.add(&tag_hunk);
            }
        }

        right_box.pack_start(&sess_bar, false, false, 0);
        right_box.pack_start(&ctx_bar, false, false, 0);
        right_box.pack_start(&diff_hdr_lbl, false, false, 0);
        right_box.pack_start(&scrolled(&diff_view), true, true, 0);

        paned.pack1(&left_box, false, false);
        paned.pack2(&right_box, true, false);

        let terminal_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        terminal_page.pack_start(&strip_bar, false, false, 0);
        terminal_page.pack_start(&paned, true, true, 0);
        let chat = AgentChat::new();
        let pages = gtk::Stack::new();
        // As wide as the shown page: the chat fits a narrow right panel, the terminal page
        // (launcher next to the session) does not.
        pages.set_hhomogeneous(false);
        pages.add_named(&chat.root, "chat");
        pages.add_named(&terminal_page, "terminal");
        pages.set_visible_child_name("chat");

        root.pack_start(&top_bar, false, false, 0);
        root.pack_start(&pages, true, true, 0);

        Self {
            root,
            chat,
            pages,
            chat_page_btn,
            terminal_page_btn,
            team_btn,
            harnesses_box,
            detect_btn,
            mcp_btn,
            offline_check,
            launcher_title_lbl,
            harness_combo,
            task_entry,
            prompt_lbl,
            prompt_view,
            worktree_check,
            launch_btn,
            send_to_active_btn,
            sessions_hdr_lbl,
            sessions_list,
            sessions_empty,
            session_title_lbl,
            session_meta_lbl,
            focus_term_btn,
            send_prompt_btn,
            refresh_diff_btn,
            remove_wt_btn,
            mark_done_btn,
            ctx_lbl,
            send_file_btn,
            send_sel_btn,
            send_probs_btn,
            diff_hdr_lbl,
            diff_view,
            sessions: RefCell::new(Vec::new()),
            selected_session_id: RefCell::new(None),
            probing_versions: Cell::new(false),
        }
    }

    pub fn apply_labels(&self, app: &App) {
        self.chat_page_btn.set_label(&app.t("ai-page-chat"));
        self.terminal_page_btn.set_label(&app.t("ai-page-terminal"));
        self.team_btn.set_label(&app.t("team-open"));
        self.team_btn
            .set_tooltip_text(Some(&app.t("team-open-tip")));
        self.chat.apply_labels(app);
        self.detect_btn.set_label(&app.t("ai-detect-versions"));
        self.mcp_btn.set_label(&app.t("ai-mcp-config"));
        self.offline_check.set_label(&app.t("ai-offline-mode"));
        self.launcher_title_lbl.set_text(&app.t("ai-new-session"));
        self.task_entry
            .set_placeholder_text(Some(&app.t("ai-task-placeholder")));
        self.prompt_lbl.set_text(&app.t("ai-prompt-label"));
        self.worktree_check.set_label(&app.t("ai-isolate-worktree"));
        self.launch_btn.set_label(&app.t("ai-launch"));
        self.send_to_active_btn
            .set_label(&app.t("ai-send-to-running"));
        self.sessions_hdr_lbl
            .set_text(&app.t("ai-sessions").to_uppercase());
        self.sessions_empty.set_text(&app.t("ai-no-sessions"));
        self.focus_term_btn.set_label(&app.t("ai-focus-terminal"));
        self.refresh_diff_btn.set_label(&app.t("ai-refresh-diff"));
        self.remove_wt_btn.set_label(&app.t("ai-remove-worktree"));
        self.mark_done_btn.set_label(&app.t("ai-mark-done"));
        self.ctx_lbl.set_text(&app.t("ai-context-actions"));
        self.send_file_btn.set_label(&app.t("ai-send-file"));
        self.send_sel_btn.set_label(&app.t("ai-send-selection"));
        self.send_probs_btn.set_label(&app.t("ai-send-problems"));
        self.diff_hdr_lbl.set_text(&app.t("ai-diff-title"));
        self.refresh_harnesses_strip(app);
    }

    pub fn refresh_harnesses_strip(&self, app: &App) {
        clear_box(&self.harnesses_box);
        let (harnesses, offline) = {
            let wb = app.state.borrow();
            (wb.ai_harnesses.clone(), wb.ai_sessions.offline_mode)
        };
        self.offline_check.set_active(offline);

        let mut first_installed: Option<&'static str> = None;
        for h in &harnesses {
            let installed = h.installed_path.is_some();
            if installed && first_installed.is_none() {
                first_installed = Some(h.kind.binary_name());
            }
            let pill = gtk::Label::new(Some(&match (&h.installed_path, &h.version) {
                (Some(_), Some(ver)) => format!("● {} ({ver})", h.kind.display_name()),
                (Some(_), None) => {
                    format!("● {} · {}", h.kind.display_name(), app.t("ai-installed"))
                }
                (None, _) => format!("○ {} · {}", h.kind.display_name(), app.t("ai-not-found")),
            }));
            add_class(&pill, "glc-pill");
            set_class(&pill, "glc-pill-ok", installed);
            set_class(&pill, "glc-pill-muted", !installed);
            if let Some(ref p) = h.installed_path {
                pill.set_tooltip_text(Some(p));
            }
            self.harnesses_box.pack_start(&pill, false, false, 0);
        }
        self.harnesses_box.show_all();

        if let Some(id) = first_installed {
            if self.sessions.borrow().is_empty() {
                self.harness_combo.set_active_id(Some(id));
            }
        }
    }

    fn prompt_text(&self) -> String {
        self.prompt_view
            .buffer()
            .and_then(|b| b.text(&b.start_iter(), &b.end_iter(), false))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    fn set_prompt_text(&self, text: &str) {
        if let Some(buf) = self.prompt_view.buffer() {
            buf.set_text(text);
        }
    }

    /// Pre-fills the New Agent Session launcher from GitLab MR/Issue or Asana Task
    /// and switches to the AI Agents tool window.
    pub fn prefill_task(&self, app: &Rc<App>, title: &str, prompt: &str) {
        self.task_entry.set_text(title);
        self.set_prompt_text(prompt);
        // The Terminal page first, so showing the tool window does not load the chats.
        self.show_page(app, false);
        app.show_bottom(super::BottomTool::Agents, false);
        app.set_status_notice(&format!(
            "Task «{title}» loaded into AI Agents — click Launch Agent or Send to Active Session"
        ));
        self.prompt_view.grab_focus();
    }

    fn selected_harness(&self) -> HarnessKind {
        self.harness_combo
            .active_id()
            .and_then(|id| HarnessKind::from_binary_name(&id))
            .unwrap_or(HarnessKind::ClaudeCode)
    }

    fn selected_session(&self) -> Option<GuiAgentSession> {
        let id = self.selected_session_id.borrow().clone()?;
        self.sessions.borrow().iter().find(|s| s.id == id).cloned()
    }

    fn probe_versions_async(&self, app: &Rc<App>) {
        if self.probing_versions.replace(true) {
            return;
        }
        self.detect_btn.set_sensitive(false);
        let (tx, rx) = mpsc::channel::<Vec<DetectedHarness>>();
        thread::spawn(move || {
            let _ = tx.send(detect_ai_harnesses());
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(list) => {
                app_rc.state.borrow_mut().ai_harnesses = list;
                let p = &app_rc.panels.agents_panel;
                p.probing_versions.set(false);
                p.detect_btn.set_sensitive(true);
                p.refresh_harnesses_strip(&app_rc);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                let p = &app_rc.panels.agents_panel;
                p.probing_versions.set(false);
                p.detect_btn.set_sensitive(true);
                glib::ControlFlow::Break
            }
        });
    }

    fn launch_session(&self, app: &Rc<App>) {
        // Agent CLIs read repository-defined hooks/config and run tools in the workspace.
        if !app.require_trust("AI agent") {
            return;
        }
        let harness = self.selected_harness();
        let (offline, bin_path, workspace_root) = {
            let wb = app.state.borrow();
            let path = wb
                .ai_harnesses
                .iter()
                .find(|h| h.kind == harness)
                .and_then(|h| h.installed_path.clone());
            (wb.ai_sessions.offline_mode, path, wb.workspace_root.clone())
        };

        if offline {
            app.set_status_notice(&app.t("ai-offline-blocked"));
            return;
        }
        let Some(program) = bin_path else {
            let msg = app.t_args("ai-not-installed-warn", &[("bin", harness.binary_name())]);
            app.set_status_notice(&msg);
            return;
        };

        let raw_title = self.task_entry.text().trim().to_string();
        let task_title = if raw_title.is_empty() {
            format!("{} session", harness.display_name())
        } else {
            raw_title
        };
        let initial_prompt = self.prompt_text();
        let launch = PendingLaunch {
            harness,
            program,
            workspace_root,
            task_title,
            initial_prompt,
        };
        if !self.worktree_check.is_active() {
            self.start_session(app, launch, None);
            return;
        }

        // Optional Git Worktree isolation. `git worktree add` checks out the
        // whole tree, which takes seconds on a large repository: run it off the UI thread.
        self.launch_btn.set_sensitive(false);
        let root = launch.workspace_root.clone();
        let title = launch.task_title.clone();
        super::bg::run(
            app,
            move || create_agent_worktree(&root, &title),
            move |app, res| {
                let p = &app.panels.agents_panel;
                p.launch_btn.set_sensitive(true);
                let worktree = match res {
                    Ok(wt) => Some(wt),
                    Err(WorktreeSetupError::NotARepo) => {
                        app.set_status_notice(&app.t("ai-worktree-not-git"));
                        None
                    }
                    Err(WorktreeSetupError::Git(e)) => {
                        app.set_status_notice(
                            &app.t_args("ai-worktree-fallback", &[("error", &e)]),
                        );
                        None
                    }
                };
                p.start_session(app, launch, worktree);
            },
        );
    }

    /// Registers and opens the agent session in a terminal tab, inside `worktree`
    /// (`(directory, branch)`) when one was created, else in the project root.
    fn start_session(
        &self,
        app: &Rc<App>,
        launch: PendingLaunch,
        worktree: Option<(PathBuf, String)>,
    ) {
        let PendingLaunch {
            harness,
            program,
            workspace_root,
            task_title,
            initial_prompt,
        } = launch;
        let (session_cwd, worktree_path, branch_name) = match worktree {
            Some((dir, branch)) => (dir.clone(), Some(dir), Some(branch)),
            None => (workspace_root.clone(), None, None),
        };

        let session_id = {
            let mut wb = app.state.borrow_mut();
            match wb.ai_sessions.start_session(
                harness,
                task_title.clone(),
                worktree_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
            ) {
                Ok(s) => s.id.clone(),
                Err(e) => {
                    app.set_status_notice(&e);
                    return;
                }
            }
        };

        // Pass the task prompt natively to every supported CLI harness:
        // - Antigravity CLI (`agy`): `--prompt-interactive <prompt>`
        // - Claude Code (`claude`) / Codex CLI (`codex`): `<prompt>`
        let args = harness.interactive_launch_args(&initial_prompt);

        let mut env = BTreeMap::new();
        env.insert(
            "GLCODE_WORKSPACE".to_string(),
            workspace_root.to_string_lossy().into_owned(),
        );
        env.insert("GLCODE_AGENT_SESSION".to_string(), session_id.clone());

        let tab_title = format!("AI:{}:{task_title}", harness.binary_name());
        let short_tab: String = tab_title.chars().take(28).collect();
        let tab_id =
            TerminalView::open_command_tab(app, &session_cwd, &program, args, env, &short_tab);

        if !initial_prompt.is_empty() {
            app.set_status_notice(&format!(
                "Launched {} with task prompt «{task_title}»",
                harness.display_name()
            ));
        }

        self.sessions.borrow_mut().insert(
            0,
            GuiAgentSession {
                id: session_id.clone(),
                harness,
                task_title,
                initial_prompt,
                status: AgentSessionStatus::Running,
                cwd: session_cwd,
                worktree_path,
                branch_name,
                terminal_tab_id: Some(tab_id),
            },
        );
        *self.selected_session_id.borrow_mut() = Some(session_id);
        self.task_entry.set_text("");
        self.set_prompt_text("");
        self.rebuild_sessions_list(app);
        self.sync_selected_session(app);
    }

    fn rebuild_sessions_list(&self, app: &Rc<App>) {
        clear_list(&self.sessions_list);
        let sel_id = self.selected_session_id.borrow().clone();
        let sessions = self.sessions.borrow().clone();
        let mut to_select: Option<gtk::ListBoxRow> = None;

        for s in sessions {
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            outer.set_margin_top(5);
            outer.set_margin_bottom(5);
            outer.set_margin_start(8);
            outer.set_margin_end(8);

            let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let title = gtk::Label::new(Some(&s.task_title));
            title.set_halign(gtk::Align::Start);
            title.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&title, "glc-bold");

            let sub_txt = match &s.branch_name {
                Some(b) => format!("{}  ·  worktree:{b}", s.harness.display_name()),
                None => format!("{}  ·  {}", s.harness.display_name(), s.id),
            };
            let sub = gtk::Label::new(Some(&sub_txt));
            sub.set_halign(gtk::Align::Start);
            sub.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&sub, "glc-dim");

            info.pack_start(&title, false, false, 0);
            info.pack_start(&sub, false, false, 0);

            let pill_txt = match s.status {
                AgentSessionStatus::Running => "Running",
                AgentSessionStatus::WaitingApproval => "Waiting",
                AgentSessionStatus::Completed => "Done",
                AgentSessionStatus::Failed => "Failed",
            };
            let pill = gtk::Label::new(Some(pill_txt));
            add_class(&pill, "glc-pill");
            set_class(
                &pill,
                "glc-pill-ok",
                s.status == AgentSessionStatus::Running,
            );
            set_class(
                &pill,
                "glc-pill-muted",
                s.status == AgentSessionStatus::Completed,
            );
            pill.set_valign(gtk::Align::Center);

            let open_btn = gtk::Button::with_label("▶");
            add_class(&open_btn, "glc-btn-sm");
            open_btn.set_can_focus(false);
            open_btn.set_tooltip_text(Some(&app.t("ai-focus-terminal")));
            if let Some(tid) = s.terminal_tab_id {
                let app_rc = Rc::clone(app);
                open_btn.connect_clicked(move |_| {
                    app_rc.terminal.focus_tab_by_id(&app_rc, tid);
                });
            } else {
                open_btn.set_sensitive(false);
            }

            outer.pack_start(&info, true, true, 0);
            outer.pack_end(&open_btn, false, false, 0);
            outer.pack_end(&pill, false, false, 2);

            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&s.id);
            row.add(&outer);
            if sel_id.as_deref() == Some(s.id.as_str()) {
                to_select = Some(row.clone());
            }
            self.sessions_list.add(&row);
        }
        self.sessions_list.show_all();
        if let Some(row) = to_select {
            self.sessions_list.select_row(Some(&row));
        }
    }

    fn sync_selected_session(&self, app: &Rc<App>) {
        if let Some(s) = self.selected_session() {
            self.session_title_lbl.set_text(&s.task_title);
            let meta = match (&s.branch_name, &s.worktree_path) {
                (Some(b), Some(p)) => format!(
                    "{} · branch `{b}` · {}",
                    s.harness.display_name(),
                    p.display()
                ),
                _ => format!("{} · {}", s.harness.display_name(), s.cwd.display()),
            };
            self.session_meta_lbl.set_text(&meta);
            self.focus_term_btn
                .set_sensitive(s.terminal_tab_id.is_some());
            self.send_to_active_btn
                .set_sensitive(s.terminal_tab_id.is_some());
            self.send_prompt_btn
                .set_sensitive(s.terminal_tab_id.is_some() && !s.initial_prompt.is_empty());
            self.remove_wt_btn.set_sensitive(s.worktree_path.is_some());
            self.mark_done_btn
                .set_sensitive(s.status != AgentSessionStatus::Completed);
        } else {
            let root = app.state.borrow().workspace_root.clone();
            self.session_title_lbl.set_text("Workspace");
            self.session_meta_lbl.set_text(&root.to_string_lossy());
            self.focus_term_btn.set_sensitive(false);
            self.send_to_active_btn.set_sensitive(false);
            self.send_prompt_btn.set_sensitive(false);
            self.remove_wt_btn.set_sensitive(false);
            self.mark_done_btn.set_sensitive(false);
        }
        self.refresh_diff_async(app);
    }

    pub fn refresh_diff_async(&self, app: &Rc<App>) {
        let dir = self
            .selected_session()
            .map(|s| s.cwd)
            .unwrap_or_else(|| app.state.borrow().workspace_root.clone());
        let (tx, rx) = mpsc::channel::<String>();
        thread::spawn(move || {
            let status_out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["status", "--short"])
                .output();
            let diff_out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["diff", "--no-color"])
                .output();
            let mut combined = String::new();
            if let Ok(st) = status_out {
                let s = String::from_utf8_lossy(&st.stdout);
                if !s.trim().is_empty() {
                    combined.push_str("# Changed files (git status --short)\n");
                    combined.push_str(&s);
                    combined.push('\n');
                }
            }
            if let Ok(df) = diff_out {
                let d = String::from_utf8_lossy(&df.stdout);
                if !d.trim().is_empty() {
                    combined.push_str(&d);
                }
            }
            let _ = tx.send(combined);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(diff) => {
                let p = &app_rc.panels.agents_panel;
                if let Some(buf) = p.diff_view.buffer() {
                    buf.set_text("");
                    if diff.trim().is_empty() {
                        buf.set_text(&app_rc.t("ai-diff-empty"));
                    } else {
                        let mut iter = buf.end_iter();
                        for line in diff.lines().take(3000) {
                            let tag = if line.starts_with('+') && !line.starts_with("+++") {
                                Some("diff-add")
                            } else if line.starts_with('-') && !line.starts_with("---") {
                                Some("diff-del")
                            } else if line.starts_with("@@") || line.starts_with("diff --git") {
                                Some("diff-hunk")
                            } else {
                                None
                            };
                            let start_off = iter.offset();
                            buf.insert(&mut iter, line);
                            buf.insert(&mut iter, "\n");
                            if let Some(tname) = tag {
                                let start = buf.iter_at_offset(start_off);
                                buf.apply_tag_by_name(tname, &start, &iter);
                            }
                        }
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn send_text_to_agent(&self, app: &Rc<App>, text: &str, description: &str) {
        if let Some(s) = self.selected_session() {
            if let Some(tid) = s.terminal_tab_id {
                // Use bracketed paste so multi-line task prompts arrive intact as one input,
                // then send Enter after the TUI processes the paste.
                // The text may come from MR descriptions or Asana tasks written by others: drop
                // control characters, otherwise an embedded `ESC[201~` would end the paste
                // early and the rest would be typed into the agent as keystrokes.
                let clean: String = text
                    .replace("\r\n", "\n")
                    .chars()
                    .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                    .collect();
                let bracketed = format!("\x1b[200~{clean}\x1b[201~");
                if app.terminal.write_to_tab(tid, bracketed.as_bytes()) {
                    let app_rc = Rc::clone(app);
                    glib::timeout_add_local_once(Duration::from_millis(80), move || {
                        app_rc.terminal.write_to_tab(tid, b"\r");
                    });
                    app.terminal.focus_tab_by_id(app, tid);
                    app.set_status_notice(&format!("Sent {description} to {}", s.task_title));
                    return;
                }
            }
        }
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(text);
        app.set_status_notice(&format!(
            "Copied {description} to clipboard (launch an agent session to send directly)"
        ));
    }

    fn send_active_file_context(&self, app: &Rc<App>) {
        let (rel, line_count, excluded) = {
            let wb = app.state.borrow();
            let Some(tab) = wb.active_tab() else {
                app.set_status_notice("No active editor file to send");
                return;
            };
            let rel = tab.rel_path.clone();
            let lines = tab.doc.buffer.line_count();
            let excl = wb.ai_sessions.is_file_excluded(&rel);
            (rel, lines, excl)
        };
        if excluded {
            app.set_status_notice(&format!(
                "Blocked sending `{rel}` — matches AI secret exclusion rule"
            ));
            return;
        }
        let msg = format!("Please inspect file `{rel}` ({line_count} lines) in this workspace.");
        self.send_text_to_agent(app, &msg, &rel);
    }

    fn send_selection_context(&self, app: &Rc<App>) {
        let data = {
            let wb = app.state.borrow();
            let Some(tab) = wb.active_tab() else {
                app.set_status_notice("No active editor file");
                return;
            };
            if wb.ai_sessions.is_file_excluded(&tab.rel_path) {
                app.set_status_notice(&format!(
                    "Blocked sending selection from `{}` — matches secret exclusion rule",
                    tab.rel_path
                ));
                return;
            }
            let primary = tab.doc.cursors.primary();
            if primary.is_empty() {
                let (ln, _) = tab.doc.buffer.byte_to_line_col(primary.head);
                let line_txt = tab.doc.buffer.line(ln);
                let msg = format!(
                    "Context `{}` line {}:\n```\n{}\n```",
                    tab.rel_path,
                    ln + 1,
                    line_txt.trim_end()
                );
                drop(wb);
                self.send_text_to_agent(app, &msg, "current line");
                return;
            }
            let start_b = primary.start();
            let end_b = primary.end().min(tab.doc.buffer.len_bytes());
            let start_line = tab.doc.buffer.byte_to_line(start_b) + 1;
            let end_line = tab.doc.buffer.byte_to_line(end_b) + 1;
            let snippet = tab.doc.buffer.slice(start_b..end_b);
            (tab.rel_path.clone(), start_line, end_line, snippet)
        };
        let msg = format!(
            "Context `{}` lines {}-{}:\n```\n{}\n```",
            data.0, data.1, data.2, data.3
        );
        self.send_text_to_agent(app, &msg, "editor selection");
    }

    fn send_problems_context(&self, app: &Rc<App>) {
        let lines: Vec<String> = {
            let wb = app.state.borrow();
            wb.diagnostics
                .iter()
                .take(25)
                .map(|d| {
                    format!(
                        "- [{:?}] {}:{}: {}",
                        d.severity, d.rel_path, d.line, d.message
                    )
                })
                .collect()
        };
        if lines.is_empty() {
            app.set_status_notice("No problems in Problems panel");
            return;
        }
        let msg = format!(
            "Please help resolve these workspace diagnostics:\n{}",
            lines.join("\n")
        );
        self.send_text_to_agent(app, &msg, "Problems list");
    }

    fn show_mcp_config_dialog(&self, app: &Rc<App>) {
        let exe = super::current_executable_path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "glcode".into());
        let root = app
            .state
            .borrow()
            .workspace_root
            .to_string_lossy()
            .into_owned();
        let excluded = app.state.borrow().ai_sessions.excluded_patterns.join(", ");

        let claude_cmd = format!("claude mcp add glcode -- \"{exe}\" mcp \"{root}\"");
        let json_snippet = serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                "glcode": {
                    "command": exe,
                    "args": ["mcp", root]
                }
            }
        }))
        .unwrap_or_default();

        let dlg = gtk::Dialog::with_buttons(
            Some(&app.t("ai-mcp-title")),
            Some(&app.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            &[("Close", gtk::ResponseType::Close)],
        );
        dlg.set_default_size(620, 420);
        let content = dlg.content_area();
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.set_margin_start(14);
        content.set_margin_end(14);
        content.set_spacing(8);

        let hint = gtk::Label::new(Some(&app.t("ai-mcp-hint")));
        hint.set_halign(gtk::Align::Start);
        hint.set_line_wrap(true);
        content.pack_start(&hint, false, false, 0);

        let add_copy_block = |heading: &str, code: &str| {
            let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let lbl = gtk::Label::new(Some(heading));
            lbl.set_halign(gtk::Align::Start);
            add_class(&lbl, "glc-bold");
            let copy_btn = gtk::Button::with_label(&app.t("ai-mcp-copy"));
            add_class(&copy_btn, "glc-btn-sm");
            let text_c = code.to_string();
            let copied_lbl = app.t("ai-mcp-copied");
            copy_btn.connect_clicked(move |b| {
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text_c);
                b.set_label(&copied_lbl);
            });
            hdr.pack_start(&lbl, true, true, 0);
            hdr.pack_end(&copy_btn, false, false, 0);

            let tv = gtk::TextView::new();
            tv.set_editable(false);
            tv.set_monospace(true);
            tv.set_wrap_mode(gtk::WrapMode::WordChar);
            tv.set_left_margin(8);
            tv.set_right_margin(8);
            tv.set_top_margin(6);
            tv.set_bottom_margin(6);
            add_class(&tv, "glc-log");
            if let Some(buf) = tv.buffer() {
                buf.set_text(code);
            }
            content.pack_start(&hdr, false, false, 0);
            content.pack_start(&tv, false, false, 0);
        };

        add_copy_block("Claude Code CLI", &claude_cmd);
        add_copy_block(
            "Codex CLI / Antigravity CLI / Generic MCP JSON",
            &json_snippet,
        );

        let tools_lbl = gtk::Label::new(Some(
            "Exposed MCP tools: search_everywhere · find_in_files · list_endpoints · list_run_markers · read_file · project_summary",
        ));
        tools_lbl.set_halign(gtk::Align::Start);
        tools_lbl.set_line_wrap(true);
        add_class(&tools_lbl, "glc-dim");

        let globs_lbl = gtk::Label::new(Some(&format!("{}: {excluded}", app.t("ai-secret-globs"))));
        globs_lbl.set_halign(gtk::Align::Start);
        globs_lbl.set_line_wrap(true);
        add_class(&globs_lbl, "glc-dim");

        content.pack_start(&tools_lbl, false, false, 2);
        content.pack_start(&globs_lbl, false, false, 2);
        dlg.show_all();

        let _ = dlg.run();
        dlg.hide();
        unsafe {
            dlg.destroy();
        }
        app.window.present();
    }

    /// Shows the Chat or the Terminal page.
    fn show_page(&self, app: &Rc<App>, chat: bool) {
        self.pages
            .set_visible_child_name(if chat { "chat" } else { "terminal" });
        set_class(&self.chat_page_btn, "glc-active", chat);
        set_class(&self.terminal_page_btn, "glc-active", !chat);
        if chat {
            self.chat.ensure_loaded(app);
        }
    }

    /// Shows the Chat page and sends `prompt` to `target` there.
    pub fn send_to_chat(&self, app: &Rc<App>, target: super::agent_chat::ChatTarget, prompt: &str) {
        app.show_bottom(super::BottomTool::Agents, false);
        self.show_page(app, true);
        self.chat.send_prompt(app, target, prompt);
    }

    /// Called when the tool window is shown.
    pub fn shown(&self, app: &Rc<App>) {
        self.refresh_harnesses_strip(app);
        self.refresh_diff_async(app);
        if self.pages.visible_child_name().as_deref() == Some("chat") {
            self.chat.ensure_loaded(app);
        }
    }

    pub fn connect(&self, app: &Rc<App>) {
        self.chat.connect(app);
        {
            let app_rc = Rc::clone(app);
            self.team_btn
                .connect_clicked(move |_| super::team_window::open(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.chat_page_btn
                .connect_clicked(move |_| app_rc.panels.agents_panel.show_page(&app_rc, true));
        }
        {
            let app_rc = Rc::clone(app);
            self.terminal_page_btn
                .connect_clicked(move |_| app_rc.panels.agents_panel.show_page(&app_rc, false));
        }
        {
            let app_rc = Rc::clone(app);
            self.detect_btn
                .connect_clicked(move |_| app_rc.panels.agents_panel.probe_versions_async(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.mcp_btn.connect_clicked(move |_| {
                app_rc.panels.agents_panel.show_mcp_config_dialog(&app_rc)
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.offline_check.connect_toggled(move |c| {
                let on = c.is_active();
                {
                    let mut wb = app_rc.state.borrow_mut();
                    wb.ai_sessions.offline_mode = on;
                    wb.settings.ai.offline_mode = on;
                    wb.save_user_settings();
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.launch_btn
                .connect_clicked(move |_| app_rc.panels.agents_panel.launch_session(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.task_entry
                .connect_activate(move |_| app_rc.panels.agents_panel.launch_session(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.send_to_active_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.agents_panel;
                let prompt = p.prompt_text();
                let title = p.task_entry.text().trim().to_string();
                let body = if !prompt.is_empty() {
                    prompt
                } else if !title.is_empty() {
                    title.clone()
                } else {
                    return;
                };
                p.send_text_to_agent(
                    &app_rc,
                    &body,
                    if title.is_empty() {
                        "task prompt"
                    } else {
                        &title
                    },
                );
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.sessions_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    let id = r.widget_name().to_string();
                    if !id.is_empty() {
                        *app_rc.panels.agents_panel.selected_session_id.borrow_mut() = Some(id);
                        app_rc.panels.agents_panel.sync_selected_session(&app_rc);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.focus_term_btn.connect_clicked(move |_| {
                if let Some(s) = app_rc.panels.agents_panel.selected_session() {
                    if let Some(tid) = s.terminal_tab_id {
                        app_rc.terminal.focus_tab_by_id(&app_rc, tid);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.send_prompt_btn.connect_clicked(move |_| {
                if let Some(s) = app_rc.panels.agents_panel.selected_session() {
                    if !s.initial_prompt.is_empty() {
                        app_rc.panels.agents_panel.send_text_to_agent(
                            &app_rc,
                            &s.initial_prompt,
                            "initial prompt",
                        );
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.refresh_diff_btn
                .connect_clicked(move |_| app_rc.panels.agents_panel.refresh_diff_async(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.remove_wt_btn.connect_clicked(move |_| {
                let Some(s) = app_rc.panels.agents_panel.selected_session() else {
                    return;
                };
                let Some(wt) = s.worktree_path else { return };
                let root = app_rc.state.borrow().workspace_root.clone();
                let session_id = s.id;
                remove_worktree_after_confirm(&app_rc, root.clone(), wt, move |app, removed| {
                    if !removed {
                        return;
                    }
                    let panel = &app.panels.agents_panel;
                    for item in panel.sessions.borrow_mut().iter_mut() {
                        if item.id == session_id {
                            item.worktree_path = None;
                            item.branch_name = None;
                            item.cwd = root.clone();
                        }
                    }
                    for item in app.state.borrow_mut().ai_sessions.sessions.iter_mut() {
                        if item.id == session_id {
                            item.worktree_path = None;
                        }
                    }
                    panel.rebuild_sessions_list(app);
                    panel.sync_selected_session(app);
                });
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.mark_done_btn.connect_clicked(move |_| {
                let Some(sel) = app_rc
                    .panels
                    .agents_panel
                    .selected_session_id
                    .borrow()
                    .clone()
                else {
                    return;
                };
                for item in app_rc.panels.agents_panel.sessions.borrow_mut().iter_mut() {
                    if item.id == sel {
                        item.status = AgentSessionStatus::Completed;
                    }
                }
                for item in app_rc.state.borrow_mut().ai_sessions.sessions.iter_mut() {
                    if item.id == sel {
                        item.status = AgentSessionStatus::Completed;
                    }
                }
                app_rc.panels.agents_panel.rebuild_sessions_list(&app_rc);
                app_rc.panels.agents_panel.sync_selected_session(&app_rc);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.send_file_btn.connect_clicked(move |_| {
                app_rc.panels.agents_panel.send_active_file_context(&app_rc)
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.send_sel_btn.connect_clicked(move |_| {
                app_rc.panels.agents_panel.send_selection_context(&app_rc)
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.send_probs_btn.connect_clicked(move |_| {
                app_rc.panels.agents_panel.send_problems_context(&app_rc)
            });
        }
    }
}

/// Removes the agent worktree `wt` of the project at `root` after asking, then calls
/// `on_done` with whether it was removed (not when cancelled or failed). Never silently:
/// uncommitted agent work in the worktree would be destroyed, so the question counts local
/// changes (off the UI thread: `git status` walks the whole checkout).
pub(super) fn remove_worktree_after_confirm(
    app: &Rc<App>,
    root: PathBuf,
    wt: PathBuf,
    on_done: impl FnOnce(&Rc<App>, bool) + 'static,
) {
    let wt_status = wt.clone();
    super::bg::run(
        app,
        move || {
            GitRepo::open(&wt_status)
                .and_then(|r| r.run_git(&["status", "--porcelain"]))
                .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
                .unwrap_or(0)
        },
        move |app, dirty| confirm_and_remove_worktree(app, root, wt, dirty, on_done),
    );
}

/// Asks before removing an agent's worktree (`dirty` uncommitted changes are destroyed), then
/// runs `git worktree remove` off the UI thread.
fn confirm_and_remove_worktree(
    app: &Rc<App>,
    root: PathBuf,
    wt: PathBuf,
    dirty: usize,
    on_done: impl FnOnce(&Rc<App>, bool) + 'static,
) {
    let detail = if dirty > 0 {
        app.state.borrow().l10n.t_args(
            "agent-wt-remove-dirty",
            &[
                ("path", &wt.display().to_string()),
                ("count", &dirty.to_string()),
            ],
        )
    } else {
        wt.display().to_string()
    };
    if !crate::gui::git_dialogs::confirm_git(
        app,
        &app.t("agent-wt-remove-title"),
        &detail,
        &app.t("agent-wt-remove-btn"),
        true,
    ) {
        on_done(app, false);
        return;
    }
    super::bg::run(
        app,
        move || GitRepo::open(&root).and_then(|r| r.remove_worktree(&wt, dirty > 0)),
        move |app, res| match res {
            Ok(()) => {
                app.set_status_notice(&app.t("agent-wt-removed"));
                on_done(app, true);
            }
            Err(e) => {
                let msg = app
                    .state
                    .borrow()
                    .l10n
                    .t_args("agent-wt-remove-failed", &[("error", &e.to_string())]);
                app.set_status_notice(&msg);
                on_done(app, false);
            }
        },
    );
}
