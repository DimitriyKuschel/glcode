//! Unified GitLab & Asana GUI tool window:
//!
//! - **GitLab**:
//!   - Auto-detects host URL & project path from `git remote get-url origin`.
//!   - Merge Requests (filters, discussions, 1-click Apply Suggestion to workspace files,
//!     Checkout MR branch, Add Comment, Open in Browser, Send to AI Agent).
//!   - Pipelines & CI/CD (recent pipelines, jobs by stage, live job log viewer with ANSI strip,
//!     Retry / Cancel / Play manual job).
//!   - Issues (list, details, Create Git Branch from Issue, Send to AI Agent).
//!   - `.gitlab-ci.yml` structure & live linter with jump-to-line.
//! - **Asana**:
//!   - Live REST API v1 client (Workspaces, Projects, My Tasks / Project Tasks, Completed toggle).
//!   - Interactive completion toggle, task details, subtasks, comments & activity, Add Comment,
//!     Create New Task dialog, Create Git Branch, Open in Browser, Send to AI Agent.

use std::cell::{Cell, RefCell};
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use glcode_core::gitlab::{
    apply_suggestion_to_source, lint_gitlab_ci, parse_gitlab_ci_yml, parse_gitlab_suggestions,
    MrDiscussion,
};
use glcode_core::integrations::{
    branch_name_from_task, detect_gitlab_from_workspace, AsanaBoardData, AsanaClient, AsanaProject,
    AsanaSection, AsanaStory, AsanaTask, AsanaWorkspace, GitLabClient, GitLabIssue, GitLabJob,
    GitLabMrRecord, GitLabPipeline, IntegrationsConfig,
};
use gtk::prelude::*;

use super::style::{add_class, set_class};
use super::App;

const ASANA_TASK_DND: &str = "application/x-glcode-asana-task";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AsanaViewMode {
    List,
    Board,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderTab {
    GitLab,
    Asana,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitLabSubTab {
    Mrs,
    Pipelines,
    Issues,
    CiLint,
}

impl GitLabSubTab {
    fn id(self) -> &'static str {
        match self {
            Self::Mrs => "mrs",
            Self::Pipelines => "pipelines",
            Self::Issues => "issues",
            Self::CiLint => "ci-lint",
        }
    }
}

pub(crate) struct IntegrationsPanel {
    pub root: gtk::Box,

    // Top provider bar
    tab_gitlab_btn: gtk::Button,
    tab_asana_btn: gtk::Button,
    status_pill: gtk::Label,
    settings_btn: gtk::Button,
    refresh_btn: gtk::Button,
    provider_stack: gtk::Stack,
    active_provider: Cell<ProviderTab>,

    // ---- GitLab widgets ----
    gl_mrs_btn: gtk::Button,
    gl_pipes_btn: gtk::Button,
    gl_issues_btn: gtk::Button,
    gl_ci_btn: gtk::Button,
    gl_state_combo: gtk::ComboBoxText,
    gl_scope_combo: gtk::ComboBoxText,
    gl_stack: gtk::Stack,
    active_gl_tab: Cell<GitLabSubTab>,

    // GitLab MRs
    gl_mrs_list: gtk::ListBox,
    gl_mrs_empty: gtk::Label,
    gl_mr_title: gtk::Label,
    gl_mr_meta: gtk::Label,
    gl_mr_checkout_btn: gtk::Button,
    gl_mr_browser_btn: gtk::Button,
    gl_mr_review_btn: gtk::Button,
    gl_mr_agent_btn: gtk::Button,
    gl_mr_detail_box: gtk::Box,
    gl_mr_comment_entry: gtk::Entry,
    gl_mr_comment_btn: gtk::Button,

    // GitLab Pipelines
    gl_pipes_list: gtk::ListBox,
    gl_pipes_empty: gtk::Label,
    gl_jobs_list: gtk::ListBox,
    gl_jobs_empty: gtk::Label,
    gl_job_log_hdr: gtk::Label,
    gl_job_log_view: gtk::TextView,

    // GitLab Issues
    gl_issues_list: gtk::ListBox,
    gl_issues_empty: gtk::Label,
    gl_issue_title: gtk::Label,
    gl_issue_meta: gtk::Label,
    gl_issue_branch_btn: gtk::Button,
    gl_issue_browser_btn: gtk::Button,
    gl_issue_agent_btn: gtk::Button,
    gl_issue_body_view: gtk::TextView,

    // GitLab CI lint
    gl_ci_list: gtk::ListBox,
    gl_ci_empty: gtk::Label,

    // ---- Asana widgets ----
    as_scope_my_btn: gtk::Button,
    as_scope_proj_btn: gtk::Button,
    as_view_list_btn: gtk::Button,
    as_view_board_btn: gtk::Button,
    as_completed_check: gtk::CheckButton,
    as_search_entry: gtk::SearchEntry,
    as_new_task_btn: gtk::Button,
    as_paned: gtk::Paned,
    as_view_stack: gtk::Stack,
    as_tasks_list: gtk::ListBox,
    as_tasks_empty: gtk::Label,
    as_board_hint_lbl: gtk::Label,
    as_board_columns_box: gtk::Box,
    as_task_title: gtk::Label,
    as_task_meta: gtk::Label,
    as_task_toggle_btn: gtk::Button,
    as_task_branch_btn: gtk::Button,
    as_task_browser_btn: gtk::Button,
    as_task_agent_btn: gtk::Button,
    as_task_detail_box: gtk::Box,
    as_comment_entry: gtk::Entry,
    as_comment_btn: gtk::Button,
    as_my_tasks_only: Cell<bool>,
    as_view_mode: Cell<AsanaViewMode>,

    // ---- State ----
    config: RefCell<IntegrationsConfig>,
    mrs: RefCell<Vec<GitLabMrRecord>>,
    selected_mr_iid: Cell<Option<u64>>,
    pipelines: RefCell<Vec<GitLabPipeline>>,
    selected_pipeline_id: Cell<Option<u64>>,
    jobs: RefCell<Vec<GitLabJob>>,
    issues: RefCell<Vec<GitLabIssue>>,
    selected_issue_iid: Cell<Option<u64>>,
    asana_sections: RefCell<Vec<AsanaSection>>,
    asana_tasks: RefCell<Vec<AsanaTask>>,
    selected_asana_gid: RefCell<Option<String>>,
    initialized: Cell<bool>,
}

fn disable_combo_scroll(combo: &gtk::ComboBoxText) {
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

fn mono_view() -> gtk::TextView {
    let tv = gtk::TextView::new();
    tv.set_editable(false);
    tv.set_cursor_visible(false);
    tv.set_monospace(true);
    tv.set_wrap_mode(gtk::WrapMode::WordChar);
    tv.set_left_margin(8);
    tv.set_right_margin(8);
    tv.set_top_margin(6);
    tv.set_bottom_margin(6);
    add_class(&tv, "glc-log");
    tv
}

fn empty_lbl(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_line_wrap(true);
    l.set_justify(gtk::Justification::Center);
    l.set_margin_top(24);
    l.set_margin_start(16);
    l.set_margin_end(16);
    add_class(&l, "glc-empty");
    l.show();
    l
}

fn clear_list(list: &gtk::ListBox) {
    for child in list.children() {
        list.remove(&child);
    }
}

fn clear_box(b: &gtk::Box) {
    for child in b.children() {
        b.remove(&child);
    }
}

fn open_url_in_browser(url: &str) {
    if url.trim().is_empty() {
        return;
    }
    let _ = Command::new("xdg-open").arg(url).spawn();
}

/// Strips ANSI escape codes from GitLab CI job logs for clean monospace display.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn status_pill_class(status: &str) -> &'static str {
    match status.to_ascii_lowercase().as_str() {
        "success" | "passed" | "opened" | "completed" => "glc-pill-ok",
        "failed" | "canceled" | "cancelled" | "closed" => "glc-pill-err",
        "running" | "pending" | "created" | "manual" => "glc-pill-warn",
        _ => "glc-pill-muted",
    }
}

impl IntegrationsPanel {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&root, "glc-integrations-panel");

        let make_seg = |txt: &str, active: bool| -> gtk::Button {
            let b = gtk::Button::with_label(txt);
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            add_class(&b, "glc-tab-seg");
            if active {
                add_class(&b, "glc-active");
            }
            b
        };

        // ---- Top provider bar ----
        let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&top_bar, "glc-subbar");

        let tab_gitlab_btn = make_seg("GitLab", true);
        let tab_asana_btn = make_seg("Asana", false);

        let status_pill = gtk::Label::new(Some("Not configured"));
        add_class(&status_pill, "glc-pill");

        let settings_btn = gtk::Button::with_label("Settings / Connect…");
        add_class(&settings_btn, "glc-primary");
        settings_btn.set_can_focus(false);

        let refresh_btn = gtk::Button::with_label("Refresh");
        add_class(&refresh_btn, "glc-btn-sm");
        refresh_btn.set_can_focus(false);

        top_bar.pack_start(&tab_gitlab_btn, false, false, 0);
        top_bar.pack_start(&tab_asana_btn, false, false, 0);
        top_bar.pack_start(&status_pill, false, false, 6);
        top_bar.pack_end(&refresh_btn, false, false, 0);
        top_bar.pack_end(&settings_btn, false, false, 2);

        let provider_stack = gtk::Stack::new();
        provider_stack.set_transition_type(gtk::StackTransitionType::None);

        // ================================================================
        // Provider 1: GitLab
        // ================================================================
        let gl_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let gl_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&gl_bar, "glc-subbar");

        let gl_mrs_btn = make_seg("Merge Requests", true);
        let gl_pipes_btn = make_seg("Pipelines & CI", false);
        let gl_issues_btn = make_seg("Issues", false);
        let gl_ci_btn = make_seg(".gitlab-ci.yml", false);

        let gl_state_combo = gtk::ComboBoxText::new();
        gl_state_combo.append(Some("opened"), "Opened");
        gl_state_combo.append(Some("merged"), "Merged");
        gl_state_combo.append(Some("closed"), "Closed");
        gl_state_combo.append(Some("all"), "All");
        gl_state_combo.set_active_id(Some("opened"));
        disable_combo_scroll(&gl_state_combo);

        let gl_scope_combo = gtk::ComboBoxText::new();
        gl_scope_combo.append(Some("all"), "All Project MRs");
        gl_scope_combo.append(Some("assigned_to_me"), "Assigned to Me");
        gl_scope_combo.set_active_id(Some("all"));
        disable_combo_scroll(&gl_scope_combo);

        gl_bar.pack_start(&gl_mrs_btn, false, false, 0);
        gl_bar.pack_start(&gl_pipes_btn, false, false, 0);
        gl_bar.pack_start(&gl_issues_btn, false, false, 0);
        gl_bar.pack_start(&gl_ci_btn, false, false, 0);
        gl_bar.pack_end(&gl_scope_combo, false, false, 2);
        gl_bar.pack_end(&gl_state_combo, false, false, 2);

        let gl_stack = gtk::Stack::new();
        gl_stack.set_transition_type(gtk::StackTransitionType::None);

        // GitLab Sub 1: Merge Requests
        let gl_mrs_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        gl_mrs_paned.set_position(360);
        let gl_mrs_list = gtk::ListBox::new();
        gl_mrs_list.set_selection_mode(gtk::SelectionMode::Single);
        let gl_mrs_empty = empty_lbl(
            "Configure GitLab URL, project path, and token via Settings / Connect… to load Merge Requests.",
        );
        gl_mrs_list.set_placeholder(Some(&gl_mrs_empty));

        let gl_mr_right = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let gl_mr_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&gl_mr_hdr, "glc-subbar");
        let gl_mr_title = gtk::Label::new(Some("Select a Merge Request"));
        gl_mr_title.set_halign(gtk::Align::Start);
        gl_mr_title.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&gl_mr_title, "glc-bold");
        let gl_mr_meta = gtk::Label::new(None);
        gl_mr_meta.set_halign(gtk::Align::Start);
        gl_mr_meta.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&gl_mr_meta, "glc-dim");

        let gl_mr_checkout_btn = gtk::Button::with_label("Checkout Branch");
        let gl_mr_browser_btn = gtk::Button::with_label("Open in Browser");
        let gl_mr_review_btn = gtk::Button::with_label("AI Review");
        let gl_mr_agent_btn = gtk::Button::with_label("Send to AI Agent");
        for b in [
            &gl_mr_checkout_btn,
            &gl_mr_browser_btn,
            &gl_mr_review_btn,
            &gl_mr_agent_btn,
        ] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
            b.set_sensitive(false);
        }
        add_class(&gl_mr_review_btn, "glc-primary");

        gl_mr_hdr.pack_start(&gl_mr_title, false, false, 2);
        gl_mr_hdr.pack_start(&gl_mr_meta, true, true, 4);
        gl_mr_hdr.pack_end(&gl_mr_review_btn, false, false, 0);
        gl_mr_hdr.pack_end(&gl_mr_agent_btn, false, false, 0);
        gl_mr_hdr.pack_end(&gl_mr_browser_btn, false, false, 0);
        gl_mr_hdr.pack_end(&gl_mr_checkout_btn, false, false, 0);

        let gl_mr_detail_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        gl_mr_detail_box.set_margin_top(8);
        gl_mr_detail_box.set_margin_bottom(8);
        gl_mr_detail_box.set_margin_start(10);
        gl_mr_detail_box.set_margin_end(10);

        let gl_mr_comment_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&gl_mr_comment_row, "glc-subbar");
        let gl_mr_comment_entry = gtk::Entry::new();
        gl_mr_comment_entry.set_placeholder_text(Some("Write a review comment…"));
        let gl_mr_comment_btn = gtk::Button::with_label("Post");
        add_class(&gl_mr_comment_btn, "glc-primary");
        gl_mr_comment_btn.set_can_focus(false);
        gl_mr_comment_row.pack_start(&gl_mr_comment_entry, true, true, 0);
        gl_mr_comment_row.pack_end(&gl_mr_comment_btn, false, false, 0);

        gl_mr_right.pack_start(&gl_mr_hdr, false, false, 0);
        gl_mr_right.pack_start(&scrolled(&gl_mr_detail_box), true, true, 0);
        gl_mr_right.pack_start(&gl_mr_comment_row, false, false, 0);

        gl_mrs_paned.pack1(&scrolled(&gl_mrs_list), false, false);
        gl_mrs_paned.pack2(&gl_mr_right, true, false);
        gl_stack.add_named(&gl_mrs_paned, GitLabSubTab::Mrs.id());

        // GitLab Sub 2: Pipelines & Jobs & Log
        let gl_pipes_outer = gtk::Paned::new(gtk::Orientation::Horizontal);
        gl_pipes_outer.set_position(280);
        let gl_pipes_list = gtk::ListBox::new();
        gl_pipes_list.set_selection_mode(gtk::SelectionMode::Single);
        let gl_pipes_empty = empty_lbl("No pipelines loaded yet.");
        gl_pipes_list.set_placeholder(Some(&gl_pipes_empty));

        let gl_jobs_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        gl_jobs_paned.set_position(320);
        let gl_jobs_list = gtk::ListBox::new();
        gl_jobs_list.set_selection_mode(gtk::SelectionMode::Single);
        let gl_jobs_empty = empty_lbl("Select a pipeline to view its jobs.");
        gl_jobs_list.set_placeholder(Some(&gl_jobs_empty));

        let gl_log_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let gl_job_log_hdr = gtk::Label::new(Some("Job Log"));
        gl_job_log_hdr.set_halign(gtk::Align::Start);
        gl_job_log_hdr.set_margin_start(8);
        gl_job_log_hdr.set_margin_top(4);
        gl_job_log_hdr.set_margin_bottom(4);
        add_class(&gl_job_log_hdr, "glc-dim");
        let gl_job_log_view = mono_view();
        gl_log_box.pack_start(&gl_job_log_hdr, false, false, 0);
        gl_log_box.pack_start(&scrolled(&gl_job_log_view), true, true, 0);

        gl_jobs_paned.pack1(&scrolled(&gl_jobs_list), false, false);
        gl_jobs_paned.pack2(&gl_log_box, true, false);
        gl_pipes_outer.pack1(&scrolled(&gl_pipes_list), false, false);
        gl_pipes_outer.pack2(&gl_jobs_paned, true, false);
        gl_stack.add_named(&gl_pipes_outer, GitLabSubTab::Pipelines.id());

        // GitLab Sub 3: Issues
        let gl_issues_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        gl_issues_paned.set_position(360);
        let gl_issues_list = gtk::ListBox::new();
        gl_issues_list.set_selection_mode(gtk::SelectionMode::Single);
        let gl_issues_empty = empty_lbl("No GitLab issues loaded.");
        gl_issues_list.set_placeholder(Some(&gl_issues_empty));

        let gl_issue_right = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let gl_issue_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&gl_issue_hdr, "glc-subbar");
        let gl_issue_title = gtk::Label::new(Some("Select an Issue"));
        gl_issue_title.set_halign(gtk::Align::Start);
        gl_issue_title.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&gl_issue_title, "glc-bold");
        let gl_issue_meta = gtk::Label::new(None);
        gl_issue_meta.set_halign(gtk::Align::Start);
        gl_issue_meta.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&gl_issue_meta, "glc-dim");

        let gl_issue_branch_btn = gtk::Button::with_label("Create Git Branch");
        let gl_issue_browser_btn = gtk::Button::with_label("Open in Browser");
        let gl_issue_agent_btn = gtk::Button::with_label("Send to AI Agent");
        for b in [
            &gl_issue_branch_btn,
            &gl_issue_browser_btn,
            &gl_issue_agent_btn,
        ] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
            b.set_sensitive(false);
        }
        add_class(&gl_issue_agent_btn, "glc-primary");

        gl_issue_hdr.pack_start(&gl_issue_title, false, false, 2);
        gl_issue_hdr.pack_start(&gl_issue_meta, true, true, 4);
        gl_issue_hdr.pack_end(&gl_issue_agent_btn, false, false, 0);
        gl_issue_hdr.pack_end(&gl_issue_browser_btn, false, false, 0);
        gl_issue_hdr.pack_end(&gl_issue_branch_btn, false, false, 0);

        let gl_issue_body_view = mono_view();
        gl_issue_right.pack_start(&gl_issue_hdr, false, false, 0);
        gl_issue_right.pack_start(&scrolled(&gl_issue_body_view), true, true, 0);

        gl_issues_paned.pack1(&scrolled(&gl_issues_list), false, false);
        gl_issues_paned.pack2(&gl_issue_right, true, false);
        gl_stack.add_named(&gl_issues_paned, GitLabSubTab::Issues.id());

        // GitLab Sub 4: .gitlab-ci.yml
        let gl_ci_list = gtk::ListBox::new();
        gl_ci_list.set_selection_mode(gtk::SelectionMode::Single);
        let gl_ci_empty = empty_lbl("No .gitlab-ci.yml found in workspace root.");
        gl_ci_list.set_placeholder(Some(&gl_ci_empty));
        gl_stack.add_named(&scrolled(&gl_ci_list), GitLabSubTab::CiLint.id());

        gl_page.pack_start(&gl_bar, false, false, 0);
        gl_page.pack_start(&gl_stack, true, true, 0);
        provider_stack.add_named(&gl_page, "gitlab");

        // ================================================================
        // Provider 2: Asana
        // ================================================================
        let as_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let as_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&as_bar, "glc-subbar");

        let as_scope_my_btn = make_seg("My Tasks", true);
        let as_scope_proj_btn = make_seg("Project Tasks", false);
        let sep_as = gtk::Separator::new(gtk::Orientation::Vertical);
        let as_view_list_btn = make_seg("List", true);
        let as_view_board_btn = make_seg("Board", false);
        let as_completed_check = gtk::CheckButton::with_label("Show Completed");
        as_completed_check.set_can_focus(false);
        let as_search_entry = gtk::SearchEntry::new();
        as_search_entry.set_width_chars(20);
        as_search_entry.set_placeholder_text(Some("Filter tasks…"));
        let as_new_task_btn = gtk::Button::with_label("New Task…");
        add_class(&as_new_task_btn, "glc-primary");
        as_new_task_btn.set_can_focus(false);

        as_bar.pack_start(&as_scope_my_btn, false, false, 0);
        as_bar.pack_start(&as_scope_proj_btn, false, false, 0);
        as_bar.pack_start(&sep_as, false, false, 4);
        as_bar.pack_start(&as_view_list_btn, false, false, 0);
        as_bar.pack_start(&as_view_board_btn, false, false, 0);
        as_bar.pack_start(&as_completed_check, false, false, 4);
        as_bar.pack_start(&as_search_entry, true, true, 4);
        as_bar.pack_end(&as_new_task_btn, false, false, 0);

        let as_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        as_paned.set_position(390);
        let as_view_stack = gtk::Stack::new();
        as_view_stack.set_transition_type(gtk::StackTransitionType::None);

        let as_tasks_list = gtk::ListBox::new();
        as_tasks_list.set_selection_mode(gtk::SelectionMode::Single);
        let as_tasks_empty = empty_lbl(
            "Connect your Asana Personal Access Token via Settings / Connect… to load tasks.",
        );
        as_tasks_list.set_placeholder(Some(&as_tasks_empty));
        as_view_stack.add_named(&scrolled(&as_tasks_list), "list");

        // Kanban board page (horizontal scrollable columns with drag-and-drop)
        let as_board_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let as_board_hint_lbl = gtk::Label::new(Some(
            "Drag cards between columns or use ← / → buttons to move tasks",
        ));
        as_board_hint_lbl.set_halign(gtk::Align::Start);
        as_board_hint_lbl.set_margin_start(10);
        as_board_hint_lbl.set_margin_top(4);
        as_board_hint_lbl.set_margin_bottom(2);
        add_class(&as_board_hint_lbl, "glc-dim");

        let as_board_columns_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        as_board_columns_box.set_margin_top(6);
        as_board_columns_box.set_margin_bottom(8);
        as_board_columns_box.set_margin_start(8);
        as_board_columns_box.set_margin_end(8);
        let as_board_scroll =
            gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        as_board_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        as_board_scroll.add(&as_board_columns_box);

        as_board_wrap.pack_start(&as_board_hint_lbl, false, false, 0);
        as_board_wrap.pack_start(&as_board_scroll, true, true, 0);
        as_view_stack.add_named(&as_board_wrap, "board");
        as_view_stack.set_visible_child_name("list");

        let as_right = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let as_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&as_hdr, "glc-subbar");
        let as_task_title = gtk::Label::new(Some("Select an Asana task"));
        as_task_title.set_halign(gtk::Align::Start);
        as_task_title.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&as_task_title, "glc-bold");
        let as_task_meta = gtk::Label::new(None);
        as_task_meta.set_halign(gtk::Align::Start);
        as_task_meta.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&as_task_meta, "glc-dim");

        let as_task_toggle_btn = gtk::Button::with_label("Mark Completed");
        let as_task_branch_btn = gtk::Button::with_label("Create Git Branch");
        let as_task_browser_btn = gtk::Button::with_label("Open in Browser");
        let as_task_agent_btn = gtk::Button::with_label("Send to AI Agent");
        for b in [
            &as_task_toggle_btn,
            &as_task_branch_btn,
            &as_task_browser_btn,
            &as_task_agent_btn,
        ] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
            b.set_sensitive(false);
        }
        add_class(&as_task_agent_btn, "glc-primary");

        as_hdr.pack_start(&as_task_title, false, false, 2);
        as_hdr.pack_start(&as_task_meta, true, true, 4);
        as_hdr.pack_end(&as_task_agent_btn, false, false, 0);
        as_hdr.pack_end(&as_task_browser_btn, false, false, 0);
        as_hdr.pack_end(&as_task_branch_btn, false, false, 0);
        as_hdr.pack_end(&as_task_toggle_btn, false, false, 0);

        let as_task_detail_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        as_task_detail_box.set_margin_top(8);
        as_task_detail_box.set_margin_bottom(8);
        as_task_detail_box.set_margin_start(10);
        as_task_detail_box.set_margin_end(10);

        let as_comment_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&as_comment_row, "glc-subbar");
        let as_comment_entry = gtk::Entry::new();
        as_comment_entry.set_placeholder_text(Some("Add comment to Asana task…"));
        let as_comment_btn = gtk::Button::with_label("Add Comment");
        add_class(&as_comment_btn, "glc-primary");
        as_comment_btn.set_can_focus(false);
        as_comment_row.pack_start(&as_comment_entry, true, true, 0);
        as_comment_row.pack_end(&as_comment_btn, false, false, 0);

        as_right.pack_start(&as_hdr, false, false, 0);
        as_right.pack_start(&scrolled(&as_task_detail_box), true, true, 0);
        as_right.pack_start(&as_comment_row, false, false, 0);

        as_paned.pack1(&as_view_stack, true, false);
        as_paned.pack2(&as_right, false, false);

        as_page.pack_start(&as_bar, false, false, 0);
        as_page.pack_start(&as_paned, true, true, 0);
        provider_stack.add_named(&as_page, "asana");

        root.pack_start(&top_bar, false, false, 0);
        root.pack_start(&provider_stack, true, true, 0);

        Self {
            root,
            tab_gitlab_btn,
            tab_asana_btn,
            status_pill,
            settings_btn,
            refresh_btn,
            provider_stack,
            active_provider: Cell::new(ProviderTab::GitLab),
            gl_mrs_btn,
            gl_pipes_btn,
            gl_issues_btn,
            gl_ci_btn,
            gl_state_combo,
            gl_scope_combo,
            gl_stack,
            active_gl_tab: Cell::new(GitLabSubTab::Mrs),
            gl_mrs_list,
            gl_mrs_empty,
            gl_mr_title,
            gl_mr_meta,
            gl_mr_checkout_btn,
            gl_mr_browser_btn,
            gl_mr_review_btn,
            gl_mr_agent_btn,
            gl_mr_detail_box,
            gl_mr_comment_entry,
            gl_mr_comment_btn,
            gl_pipes_list,
            gl_pipes_empty,
            gl_jobs_list,
            gl_jobs_empty,
            gl_job_log_hdr,
            gl_job_log_view,
            gl_issues_list,
            gl_issues_empty,
            gl_issue_title,
            gl_issue_meta,
            gl_issue_branch_btn,
            gl_issue_browser_btn,
            gl_issue_agent_btn,
            gl_issue_body_view,
            gl_ci_list,
            gl_ci_empty,
            as_scope_my_btn,
            as_scope_proj_btn,
            as_view_list_btn,
            as_view_board_btn,
            as_completed_check,
            as_search_entry,
            as_new_task_btn,
            as_paned,
            as_view_stack,
            as_tasks_list,
            as_tasks_empty,
            as_board_hint_lbl,
            as_board_columns_box,
            as_task_title,
            as_task_meta,
            as_task_toggle_btn,
            as_task_branch_btn,
            as_task_browser_btn,
            as_task_agent_btn,
            as_task_detail_box,
            as_comment_entry,
            as_comment_btn,
            as_my_tasks_only: Cell::new(true),
            as_view_mode: Cell::new(AsanaViewMode::List),
            config: RefCell::new(IntegrationsConfig::default()),
            mrs: RefCell::new(Vec::new()),
            selected_mr_iid: Cell::new(None),
            pipelines: RefCell::new(Vec::new()),
            selected_pipeline_id: Cell::new(None),
            jobs: RefCell::new(Vec::new()),
            issues: RefCell::new(Vec::new()),
            selected_issue_iid: Cell::new(None),
            asana_sections: RefCell::new(Vec::new()),
            asana_tasks: RefCell::new(Vec::new()),
            selected_asana_gid: RefCell::new(None),
            initialized: Cell::new(false),
        }
    }

    pub fn apply_labels(&self, app: &App) {
        self.tab_gitlab_btn.set_label(&app.t("int-tab-gitlab"));
        self.tab_asana_btn.set_label(&app.t("int-tab-asana"));
        self.settings_btn.set_label(&app.t("int-settings"));
        self.refresh_btn.set_label(&app.t("int-refresh"));

        self.gl_mrs_btn.set_label(&app.t("gl-tab-mrs"));
        self.gl_pipes_btn.set_label(&app.t("gl-tab-pipelines"));
        self.gl_issues_btn.set_label(&app.t("gl-tab-issues"));
        self.gl_ci_btn.set_label(&app.t("gl-tab-ci-lint"));
        self.gl_mr_checkout_btn
            .set_label(&app.t("gl-checkout-branch"));
        self.gl_mr_browser_btn.set_label(&app.t("int-open-browser"));
        self.gl_mr_review_btn.set_label(&app.t("rev-btn"));
        self.gl_mr_agent_btn.set_label(&app.t("int-send-agent"));
        self.gl_mr_comment_entry
            .set_placeholder_text(Some(&app.t("gl-comment-placeholder")));
        self.gl_mr_comment_btn.set_label(&app.t("gl-post-comment"));
        self.gl_issue_branch_btn
            .set_label(&app.t("int-create-branch"));
        self.gl_issue_browser_btn
            .set_label(&app.t("int-open-browser"));
        self.gl_issue_agent_btn.set_label(&app.t("int-send-agent"));

        self.as_scope_my_btn.set_label(&app.t("as-my-tasks"));
        self.as_scope_proj_btn.set_label(&app.t("as-project-tasks"));
        self.as_view_list_btn.set_label(&app.t("as-view-list"));
        self.as_view_board_btn.set_label(&app.t("as-view-board"));
        self.as_board_hint_lbl
            .set_text(&app.t("as-board-drag-hint"));
        self.as_completed_check
            .set_label(&app.t("as-show-completed"));
        self.as_new_task_btn.set_label(&app.t("as-new-task"));
        self.as_task_branch_btn
            .set_label(&app.t("int-create-branch"));
        self.as_task_browser_btn
            .set_label(&app.t("int-open-browser"));
        self.as_task_agent_btn.set_label(&app.t("int-send-agent"));
        self.as_comment_btn.set_label(&app.t("as-add-comment"));
        self.update_status_pill(app);
    }

    pub fn ensure_loaded(&self, app: &Rc<App>) {
        if !self.initialized.replace(true) {
            let root = app.state.borrow().workspace_root.clone();
            let cfg = IntegrationsConfig::load(&root);
            let has_proj = !cfg.asana.project_gid.is_empty();
            *self.config.borrow_mut() = cfg;
            if has_proj {
                self.as_my_tasks_only.set(false);
                self.sync_asana_scope_buttons();
            }
            self.update_status_pill(app);
            self.refresh_gitlab_ci_lint(app);
            // A cloned repository decides `base_url`; contacting it (even without a token)
            // happens only after the user trusts the project.
            let trusted =
                app.state.borrow().trust_state == glcode_core::state::ProjectTrustState::Trusted;
            if !trusted {
                app.set_status_notice(&app.t("int-untrusted"));
                return;
            }
            let withheld = {
                let cfg = self.config.borrow();
                cfg.gitlab
                    .token_withheld()
                    .then(|| glcode_core::integrations::url_origin(&cfg.gitlab.base_url))
                    .flatten()
            };
            if let Some(origin) = withheld {
                let msg = app
                    .state
                    .borrow()
                    .l10n
                    .t_args("int-token-withheld", &[("origin", &origin)]);
                app.set_status_notice(&msg);
            }
            self.refresh_active(app);
        }
    }

    pub fn reload_for_workspace(&self, app: &Rc<App>) {
        self.initialized.set(false);
        self.ensure_loaded(app);
    }

    fn update_status_pill(&self, app: &App) {
        let cfg = self.config.borrow();
        match self.active_provider.get() {
            ProviderTab::GitLab => {
                if cfg.gitlab.project_path.is_empty() {
                    self.status_pill.set_text(&app.t("int-settings"));
                    set_class(&self.status_pill, "glc-pill-ok", false);
                    set_class(&self.status_pill, "glc-pill-muted", true);
                } else {
                    let auth = if cfg.gitlab.resolved_token().is_some() {
                        "●"
                    } else {
                        "○"
                    };
                    self.status_pill
                        .set_text(&format!("{auth} {}", cfg.gitlab.project_path));
                    set_class(
                        &self.status_pill,
                        "glc-pill-ok",
                        cfg.gitlab.resolved_token().is_some(),
                    );
                    set_class(
                        &self.status_pill,
                        "glc-pill-muted",
                        cfg.gitlab.resolved_token().is_none(),
                    );
                }
            }
            ProviderTab::Asana => {
                if cfg.asana.resolved_token().is_none() {
                    self.status_pill.set_text("Asana: not connected");
                    set_class(&self.status_pill, "glc-pill-ok", false);
                    set_class(&self.status_pill, "glc-pill-muted", true);
                } else {
                    let label = if !cfg.asana.project_name.is_empty() {
                        format!(
                            "● {} / {}",
                            cfg.asana.workspace_name, cfg.asana.project_name
                        )
                    } else if !cfg.asana.workspace_name.is_empty() {
                        format!("● {}", cfg.asana.workspace_name)
                    } else {
                        "● Asana connected".into()
                    };
                    self.status_pill.set_text(&label);
                    set_class(&self.status_pill, "glc-pill-ok", true);
                    set_class(&self.status_pill, "glc-pill-muted", false);
                }
            }
        }
    }

    fn switch_provider(&self, app: &Rc<App>, tab: ProviderTab) {
        self.active_provider.set(tab);
        self.provider_stack.set_visible_child_name(match tab {
            ProviderTab::GitLab => "gitlab",
            ProviderTab::Asana => "asana",
        });
        set_class(
            &self.tab_gitlab_btn,
            "glc-active",
            tab == ProviderTab::GitLab,
        );
        set_class(&self.tab_asana_btn, "glc-active", tab == ProviderTab::Asana);
        self.update_status_pill(app);
        self.refresh_active(app);
    }

    fn switch_gl_tab(&self, app: &Rc<App>, tab: GitLabSubTab) {
        self.active_gl_tab.set(tab);
        self.gl_stack.set_visible_child_name(tab.id());
        set_class(&self.gl_mrs_btn, "glc-active", tab == GitLabSubTab::Mrs);
        set_class(
            &self.gl_pipes_btn,
            "glc-active",
            tab == GitLabSubTab::Pipelines,
        );
        set_class(
            &self.gl_issues_btn,
            "glc-active",
            tab == GitLabSubTab::Issues,
        );
        set_class(&self.gl_ci_btn, "glc-active", tab == GitLabSubTab::CiLint);
        self.gl_state_combo
            .set_visible(matches!(tab, GitLabSubTab::Mrs | GitLabSubTab::Issues));
        self.gl_scope_combo.set_visible(tab == GitLabSubTab::Mrs);
        self.refresh_active(app);
    }

    fn sync_asana_scope_buttons(&self) {
        let mine = self.as_my_tasks_only.get();
        set_class(&self.as_scope_my_btn, "glc-active", mine);
        set_class(&self.as_scope_proj_btn, "glc-active", !mine);
    }

    fn switch_asana_view(&self, app: &Rc<App>, mode: AsanaViewMode) {
        self.as_view_mode.set(mode);
        self.as_view_stack.set_visible_child_name(match mode {
            AsanaViewMode::List => "list",
            AsanaViewMode::Board => "board",
        });
        set_class(
            &self.as_view_list_btn,
            "glc-active",
            mode == AsanaViewMode::List,
        );
        set_class(
            &self.as_view_board_btn,
            "glc-active",
            mode == AsanaViewMode::Board,
        );
        // Give the Kanban board generous room while keeping the Task Inspector accessible on the right.
        let total_w = self.as_paned.allocated_width();
        if mode == AsanaViewMode::Board {
            let desired = if total_w > 500 {
                (total_w as f64 * 0.68) as i32
            } else {
                680
            };
            self.as_paned.set_position(desired);
            self.rebuild_asana_board(app);
        } else {
            self.as_paned.set_position(390);
            self.rebuild_asana_tasks(app);
        }
    }

    pub fn refresh_active(&self, app: &Rc<App>) {
        match self.active_provider.get() {
            ProviderTab::GitLab => match self.active_gl_tab.get() {
                GitLabSubTab::Mrs => self.load_gitlab_mrs_async(app),
                GitLabSubTab::Pipelines => self.load_gitlab_pipelines_async(app),
                GitLabSubTab::Issues => self.load_gitlab_issues_async(app),
                GitLabSubTab::CiLint => self.refresh_gitlab_ci_lint(app),
            },
            ProviderTab::Asana => self.load_asana_tasks_async(app),
        }
    }

    // ========================================================================
    // GitLab async loaders & actions
    // ========================================================================

    fn load_gitlab_mrs_async(&self, app: &Rc<App>) {
        let cfg = self.config.borrow().gitlab.clone();
        if cfg.project_path.trim().is_empty() {
            self.gl_mrs_empty.set_text(&app.t("gl-not-configured"));
            clear_list(&self.gl_mrs_list);
            return;
        }
        let state = self
            .gl_state_combo
            .active_id()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "opened".into());
        let scope = self
            .gl_scope_combo
            .active_id()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "all".into());
        self.gl_mrs_empty.set_text("Loading Merge Requests…");
        let client = GitLabClient::from_settings(&cfg);
        let (tx, rx) = mpsc::channel::<Result<Vec<GitLabMrRecord>, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.list_merge_requests(&state, &scope));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.integrations_panel;
                clear_list(&p.gl_mrs_list);
                match res {
                    Ok(list) => {
                        if list.is_empty() {
                            p.gl_mrs_empty
                                .set_text("No Merge Requests match this filter.");
                        }
                        for rec in &list {
                            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                            h.set_margin_top(5);
                            h.set_margin_bottom(5);
                            h.set_margin_start(8);
                            h.set_margin_end(8);
                            let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
                            let draft = if rec.mr.draft { "Draft: " } else { "" };
                            let title = gtk::Label::new(Some(&format!(
                                "!{}  {draft}{}",
                                rec.mr.iid, rec.mr.title
                            )));
                            title.set_halign(gtk::Align::Start);
                            title.set_ellipsize(pango::EllipsizeMode::End);
                            add_class(&title, "glc-bold");
                            let sub = gtk::Label::new(Some(&format!(
                                "{} → {}  ·  @{}",
                                rec.mr.source_branch, rec.mr.target_branch, rec.mr.author
                            )));
                            sub.set_halign(gtk::Align::Start);
                            sub.set_ellipsize(pango::EllipsizeMode::End);
                            add_class(&sub, "glc-dim");
                            v.pack_start(&title, false, false, 0);
                            v.pack_start(&sub, false, false, 0);
                            h.pack_start(&v, true, true, 0);
                            if let Some(ref ps) = rec.mr.pipeline_status {
                                let pill = gtk::Label::new(Some(ps));
                                add_class(&pill, "glc-pill");
                                add_class(&pill, status_pill_class(ps));
                                pill.set_valign(gtk::Align::Center);
                                h.pack_end(&pill, false, false, 0);
                            }
                            let row = gtk::ListBoxRow::new();
                            row.set_widget_name(&rec.mr.iid.to_string());
                            row.add(&h);
                            p.gl_mrs_list.add(&row);
                        }
                        *p.mrs.borrow_mut() = list;
                        p.gl_mrs_list.show_all();
                    }
                    Err(e) => {
                        p.gl_mrs_empty.set_text(&e);
                        p.mrs.borrow_mut().clear();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    pub fn refresh_mr_if_selected(&self, app: &Rc<App>, iid: u64) {
        if self.selected_mr_iid.get() == Some(iid) {
            self.select_gitlab_mr(app, iid);
        }
    }

    fn select_gitlab_mr(&self, app: &Rc<App>, iid: u64) {
        self.selected_mr_iid.set(Some(iid));
        let Some(rec) = self.mrs.borrow().iter().find(|r| r.mr.iid == iid).cloned() else {
            return;
        };
        self.gl_mr_title
            .set_text(&format!("!{}  {}", rec.mr.iid, rec.mr.title));
        self.gl_mr_meta.set_text(&format!(
            "{} → {}  ·  @{}  ·  {}",
            rec.mr.source_branch, rec.mr.target_branch, rec.mr.author, rec.mr.state
        ));
        self.gl_mr_checkout_btn.set_sensitive(true);
        self.gl_mr_browser_btn
            .set_sensitive(!rec.web_url.is_empty());
        self.gl_mr_review_btn.set_sensitive(true);
        self.gl_mr_agent_btn.set_sensitive(true);

        clear_box(&self.gl_mr_detail_box);
        if !rec.mr.description.trim().is_empty() {
            let desc = gtk::Label::new(Some(&rec.mr.description));
            desc.set_halign(gtk::Align::Start);
            desc.set_xalign(0.0);
            desc.set_line_wrap(true);
            desc.set_selectable(true);
            add_class(&desc, "glc-card");
            self.gl_mr_detail_box.pack_start(&desc, false, false, 0);
        }
        let loading = gtk::Label::new(Some("Loading review discussions & suggestions…"));
        loading.set_halign(gtk::Align::Start);
        add_class(&loading, "glc-dim");
        self.gl_mr_detail_box.pack_start(&loading, false, false, 0);
        self.gl_mr_detail_box.show_all();

        let client = GitLabClient::from_settings(&self.config.borrow().gitlab);
        let (tx, rx) = mpsc::channel::<Result<Vec<MrDiscussion>, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.get_mr_discussions(iid));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.integrations_panel;
                if p.selected_mr_iid.get() != Some(iid) {
                    return glib::ControlFlow::Break;
                }
                p.render_mr_discussions(&app_rc, &rec, res);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn render_mr_discussions(
        &self,
        app: &Rc<App>,
        rec: &GitLabMrRecord,
        discussions: Result<Vec<MrDiscussion>, String>,
    ) {
        clear_box(&self.gl_mr_detail_box);
        if !rec.mr.description.trim().is_empty() {
            let desc = gtk::Label::new(Some(&rec.mr.description));
            desc.set_halign(gtk::Align::Start);
            desc.set_xalign(0.0);
            desc.set_line_wrap(true);
            desc.set_selectable(true);
            add_class(&desc, "glc-card");
            self.gl_mr_detail_box.pack_start(&desc, false, false, 0);
        }

        match discussions {
            Ok(list) if list.is_empty() => {
                let l = gtk::Label::new(Some("No discussions on this Merge Request yet."));
                l.set_halign(gtk::Align::Start);
                add_class(&l, "glc-dim");
                self.gl_mr_detail_box.pack_start(&l, false, false, 4);
            }
            Ok(list) => {
                for disc in list {
                    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    add_class(&card, "glc-card");
                    if let Some(ref rel) = disc.rel_path {
                        let loc_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                        let loc_txt = match disc.line {
                            Some(ln) => format!("{rel}:{ln}"),
                            None => rel.clone(),
                        };
                        let jump_btn = gtk::Button::with_label(&loc_txt);
                        jump_btn.set_relief(gtk::ReliefStyle::None);
                        add_class(&jump_btn, "glc-btn-sm");
                        let app_rc = Rc::clone(app);
                        let rel_c = rel.clone();
                        let ln_c = disc.line;
                        jump_btn.connect_clicked(move |_| {
                            app_rc.open_file(&rel_c, ln_c);
                        });
                        loc_row.pack_start(&jump_btn, false, false, 0);
                        if disc.resolved {
                            let res_pill = gtk::Label::new(Some("Resolved"));
                            add_class(&res_pill, "glc-pill");
                            add_class(&res_pill, "glc-pill-ok");
                            loc_row.pack_end(&res_pill, false, false, 0);
                        }
                        card.pack_start(&loc_row, false, false, 0);
                    }

                    for note in &disc.notes {
                        let author = gtk::Label::new(Some(&format!(
                            "@{}  ·  {}",
                            note.author, note.created_at
                        )));
                        author.set_halign(gtk::Align::Start);
                        add_class(&author, "glc-dim");
                        let body = gtk::Label::new(Some(&note.body));
                        body.set_halign(gtk::Align::Start);
                        body.set_xalign(0.0);
                        body.set_line_wrap(true);
                        body.set_selectable(true);
                        card.pack_start(&author, false, false, 0);
                        card.pack_start(&body, false, false, 0);

                        // 1-click GitLab suggestion apply!
                        let suggestions = parse_gitlab_suggestions(&note.body);
                        if let (Some(rel), Some(line)) = (&disc.rel_path, disc.line) {
                            for sug in suggestions {
                                let apply_btn =
                                    gtk::Button::with_label(&app.t("gl-apply-suggestion"));
                                add_class(&apply_btn, "glc-primary");
                                apply_btn.set_halign(gtk::Align::Start);
                                apply_btn.set_can_focus(false);
                                let app_rc = Rc::clone(app);
                                let rel_c = rel.clone();
                                apply_btn.connect_clicked(move |_| {
                                    let root = app_rc.state.borrow().workspace_root.clone();
                                    let abs = root.join(&rel_c);
                                    match std::fs::read_to_string(&abs)
                                        .map_err(|e| e.to_string())
                                        .and_then(|src| {
                                            apply_suggestion_to_source(&src, line, &sug)
                                        })
                                        .and_then(|patched| {
                                            std::fs::write(&abs, patched).map_err(|e| e.to_string())
                                        }) {
                                        Ok(()) => {
                                            app_rc.open_file(&rel_c, Some(line));
                                            let msg = app_rc.t_args(
                                                "gl-suggestion-applied",
                                                &[("path", &rel_c)],
                                            );
                                            app_rc.set_status_notice(&msg);
                                        }
                                        Err(e) => {
                                            app_rc.set_status_notice(&format!(
                                                "Apply suggestion failed: {e}"
                                            ));
                                        }
                                    }
                                });
                                card.pack_start(&apply_btn, false, false, 2);
                            }
                        }
                    }
                    self.gl_mr_detail_box.pack_start(&card, false, false, 0);
                }
            }
            Err(e) => {
                let err = gtk::Label::new(Some(&format!("Failed to load discussions: {e}")));
                err.set_halign(gtk::Align::Start);
                add_class(&err, "glc-dim");
                self.gl_mr_detail_box.pack_start(&err, false, false, 0);
            }
        }
        self.gl_mr_detail_box.show_all();
    }

    fn load_gitlab_pipelines_async(&self, app: &Rc<App>) {
        let cfg = self.config.borrow().gitlab.clone();
        if cfg.project_path.trim().is_empty() {
            self.gl_pipes_empty.set_text(&app.t("gl-not-configured"));
            clear_list(&self.gl_pipes_list);
            return;
        }
        self.gl_pipes_empty.set_text("Loading Pipelines…");
        let client = GitLabClient::from_settings(&cfg);
        let (tx, rx) = mpsc::channel::<Result<Vec<GitLabPipeline>, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.list_pipelines());
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.integrations_panel;
                clear_list(&p.gl_pipes_list);
                match res {
                    Ok(list) => {
                        for pipe in &list {
                            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                            h.set_margin_top(4);
                            h.set_margin_bottom(4);
                            h.set_margin_start(8);
                            h.set_margin_end(8);
                            let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
                            let top =
                                gtk::Label::new(Some(&format!("#{}  {}", pipe.id, pipe.ref_name)));
                            top.set_halign(gtk::Align::Start);
                            top.set_ellipsize(pango::EllipsizeMode::End);
                            add_class(&top, "glc-bold");
                            let sub =
                                gtk::Label::new(Some(&format!("{}  ·  {}", pipe.sha, pipe.source)));
                            sub.set_halign(gtk::Align::Start);
                            add_class(&sub, "glc-dim");
                            v.pack_start(&top, false, false, 0);
                            v.pack_start(&sub, false, false, 0);
                            let pill = gtk::Label::new(Some(&pipe.status));
                            add_class(&pill, "glc-pill");
                            add_class(&pill, status_pill_class(&pipe.status));
                            pill.set_valign(gtk::Align::Center);
                            h.pack_start(&v, true, true, 0);
                            h.pack_end(&pill, false, false, 0);
                            let row = gtk::ListBoxRow::new();
                            row.set_widget_name(&pipe.id.to_string());
                            row.add(&h);
                            p.gl_pipes_list.add(&row);
                        }
                        *p.pipelines.borrow_mut() = list;
                        p.gl_pipes_list.show_all();
                    }
                    Err(e) => {
                        p.gl_pipes_empty.set_text(&e);
                        p.pipelines.borrow_mut().clear();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn load_pipeline_jobs_async(&self, app: &Rc<App>, pipeline_id: u64) {
        self.selected_pipeline_id.set(Some(pipeline_id));
        self.gl_jobs_empty.set_text("Loading jobs…");
        clear_list(&self.gl_jobs_list);
        let client = GitLabClient::from_settings(&self.config.borrow().gitlab);
        let (tx, rx) = mpsc::channel::<Result<Vec<GitLabJob>, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.list_pipeline_jobs(pipeline_id));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.integrations_panel;
                clear_list(&p.gl_jobs_list);
                match res {
                    Ok(list) => {
                        for job in &list {
                            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                            h.set_margin_top(4);
                            h.set_margin_bottom(4);
                            h.set_margin_start(8);
                            h.set_margin_end(8);
                            let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
                            let title = gtk::Label::new(Some(&job.name));
                            title.set_halign(gtk::Align::Start);
                            add_class(&title, "glc-bold");
                            let dur = job
                                .duration_secs
                                .map(|d| format!("{d:.1}s"))
                                .unwrap_or_else(|| "—".into());
                            let sub =
                                gtk::Label::new(Some(&format!("stage: {}  ·  {dur}", job.stage)));
                            sub.set_halign(gtk::Align::Start);
                            add_class(&sub, "glc-dim");
                            v.pack_start(&title, false, false, 0);
                            v.pack_start(&sub, false, false, 0);

                            let pill = gtk::Label::new(Some(&job.status));
                            add_class(&pill, "glc-pill");
                            add_class(&pill, status_pill_class(&job.status));
                            pill.set_valign(gtk::Align::Center);

                            let action_btn = if job.status == "manual" {
                                let b = gtk::Button::with_label(&app_rc.t("gl-job-play"));
                                add_class(&b, "glc-btn-sm");
                                b.set_can_focus(false);
                                let app_c = Rc::clone(&app_rc);
                                let jid = job.id;
                                b.connect_clicked(move |_| {
                                    app_c
                                        .panels
                                        .integrations_panel
                                        .run_job_action(&app_c, jid, "play");
                                });
                                Some(b)
                            } else if matches!(job.status.as_str(), "running" | "pending") {
                                let b = gtk::Button::with_label(&app_rc.t("gl-job-cancel"));
                                add_class(&b, "glc-btn-sm");
                                b.set_can_focus(false);
                                let app_c = Rc::clone(&app_rc);
                                let jid = job.id;
                                b.connect_clicked(move |_| {
                                    app_c
                                        .panels
                                        .integrations_panel
                                        .run_job_action(&app_c, jid, "cancel");
                                });
                                Some(b)
                            } else {
                                let b = gtk::Button::with_label(&app_rc.t("gl-job-retry"));
                                add_class(&b, "glc-btn-sm");
                                b.set_can_focus(false);
                                let app_c = Rc::clone(&app_rc);
                                let jid = job.id;
                                b.connect_clicked(move |_| {
                                    app_c
                                        .panels
                                        .integrations_panel
                                        .run_job_action(&app_c, jid, "retry");
                                });
                                Some(b)
                            };

                            h.pack_start(&v, true, true, 0);
                            if let Some(btn) = action_btn {
                                h.pack_end(&btn, false, false, 0);
                            }
                            h.pack_end(&pill, false, false, 2);

                            let row = gtk::ListBoxRow::new();
                            row.set_widget_name(&job.id.to_string());
                            row.add(&h);
                            p.gl_jobs_list.add(&row);
                        }
                        *p.jobs.borrow_mut() = list;
                        p.gl_jobs_list.show_all();
                    }
                    Err(e) => {
                        p.gl_jobs_empty.set_text(&e);
                        p.jobs.borrow_mut().clear();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn load_job_trace_async(&self, app: &Rc<App>, job_id: u64) {
        let name = self
            .jobs
            .borrow()
            .iter()
            .find(|j| j.id == job_id)
            .map(|j| format!("{} (#{})", j.name, j.id))
            .unwrap_or_else(|| format!("Job #{job_id}"));
        self.gl_job_log_hdr.set_text(&format!("Log: {name}"));
        if let Some(buf) = self.gl_job_log_view.buffer() {
            buf.set_text("Loading job log…");
        }
        let client = GitLabClient::from_settings(&self.config.borrow().gitlab);
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.get_job_trace(job_id));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                if let Some(buf) = app_rc.panels.integrations_panel.gl_job_log_view.buffer() {
                    match res {
                        Ok(raw) => {
                            // CI traces can be many MB and contain secrets printed by jobs:
                            // show the tail, masked.
                            const MAX_TRACE: usize = 2 * 1024 * 1024;
                            let mut text = strip_ansi(&raw);
                            if text.len() > MAX_TRACE {
                                let mut cut = text.len() - MAX_TRACE;
                                while !text.is_char_boundary(cut) {
                                    cut += 1;
                                }
                                text.replace_range(..cut, "[… earlier log truncated …]\n");
                            }
                            buf.set_text(&glcode_core::security::mask_secrets(&text));
                        }
                        Err(e) => buf.set_text(&format!("Failed to fetch job trace: {e}")),
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn run_job_action(&self, app: &Rc<App>, job_id: u64, action: &'static str) {
        let client = GitLabClient::from_settings(&self.config.borrow().gitlab);
        let (tx, rx) = mpsc::channel::<Result<GitLabJob, String>>();
        thread::spawn(move || {
            let res = match action {
                "retry" => client.retry_job(job_id),
                "cancel" => client.cancel_job(job_id),
                "play" => client.play_job(job_id),
                _ => Err("unknown job action".into()),
            };
            let _ = tx.send(res);
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                match res {
                    Ok(j) => app_rc
                        .set_status_notice(&format!("GitLab job `{}` -> {}", j.name, j.status)),
                    Err(e) => app_rc.set_status_notice(&format!("GitLab job {action} failed: {e}")),
                }
                if let Some(pid) = app_rc.panels.integrations_panel.selected_pipeline_id.get() {
                    app_rc
                        .panels
                        .integrations_panel
                        .load_pipeline_jobs_async(&app_rc, pid);
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn load_gitlab_issues_async(&self, app: &Rc<App>) {
        let cfg = self.config.borrow().gitlab.clone();
        if cfg.project_path.trim().is_empty() {
            self.gl_issues_empty.set_text(&app.t("gl-not-configured"));
            clear_list(&self.gl_issues_list);
            return;
        }
        let state = match self.gl_state_combo.active_id().as_deref() {
            Some("closed") => "closed",
            Some("all") => "all",
            _ => "opened",
        }
        .to_string();
        self.gl_issues_empty.set_text("Loading Issues…");
        let client = GitLabClient::from_settings(&cfg);
        let (tx, rx) = mpsc::channel::<Result<Vec<GitLabIssue>, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.list_issues(&state));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.integrations_panel;
                clear_list(&p.gl_issues_list);
                match res {
                    Ok(list) => {
                        for iss in &list {
                            let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
                            v.set_margin_top(5);
                            v.set_margin_bottom(5);
                            v.set_margin_start(8);
                            v.set_margin_end(8);
                            let top =
                                gtk::Label::new(Some(&format!("#{}  {}", iss.iid, iss.title)));
                            top.set_halign(gtk::Align::Start);
                            top.set_ellipsize(pango::EllipsizeMode::End);
                            add_class(&top, "glc-bold");
                            let labels = if iss.labels.is_empty() {
                                String::new()
                            } else {
                                format!("  ·  [{}]", iss.labels.join(", "))
                            };
                            let sub = gtk::Label::new(Some(&format!(
                                "@{}  ·  {}{labels}",
                                iss.author, iss.state
                            )));
                            sub.set_halign(gtk::Align::Start);
                            sub.set_ellipsize(pango::EllipsizeMode::End);
                            add_class(&sub, "glc-dim");
                            v.pack_start(&top, false, false, 0);
                            v.pack_start(&sub, false, false, 0);
                            let row = gtk::ListBoxRow::new();
                            row.set_widget_name(&iss.iid.to_string());
                            row.add(&v);
                            p.gl_issues_list.add(&row);
                        }
                        *p.issues.borrow_mut() = list;
                        p.gl_issues_list.show_all();
                    }
                    Err(e) => {
                        p.gl_issues_empty.set_text(&e);
                        p.issues.borrow_mut().clear();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn select_gitlab_issue(&self, iid: u64) {
        self.selected_issue_iid.set(Some(iid));
        let Some(iss) = self.issues.borrow().iter().find(|i| i.iid == iid).cloned() else {
            return;
        };
        self.gl_issue_title
            .set_text(&format!("#{}  {}", iss.iid, iss.title));
        self.gl_issue_meta.set_text(&format!(
            "@{}  ·  {}  ·  {}",
            iss.author,
            iss.state,
            if iss.assignees.is_empty() {
                "unassigned".to_string()
            } else {
                iss.assignees.join(", ")
            }
        ));
        self.gl_issue_branch_btn.set_sensitive(true);
        self.gl_issue_browser_btn
            .set_sensitive(!iss.web_url.is_empty());
        self.gl_issue_agent_btn.set_sensitive(true);
        if let Some(buf) = self.gl_issue_body_view.buffer() {
            buf.set_text(if iss.description.trim().is_empty() {
                "(no description)"
            } else {
                &iss.description
            });
        }
    }

    fn refresh_gitlab_ci_lint(&self, app: &Rc<App>) {
        clear_list(&self.gl_ci_list);
        let ci_path = app.state.borrow().workspace_root.join(".gitlab-ci.yml");
        let Ok(content) = std::fs::read_to_string(&ci_path) else {
            self.gl_ci_empty.set_text(&app.t("gl-ci-no-file"));
            return;
        };
        let cfg = parse_gitlab_ci_yml(&content);
        let issues = lint_gitlab_ci(&cfg);

        // Summary row
        let summary_row = gtk::ListBoxRow::new();
        let sum_lbl = gtk::Label::new(Some(&format!(
            "Stages: {}  ·  Jobs: {}  ·  Includes: {}  ·  Lint issues: {}",
            if cfg.stages.is_empty() {
                "default (build, test, deploy)".to_string()
            } else {
                cfg.stages.join(" → ")
            },
            cfg.jobs.len(),
            cfg.includes.len(),
            issues.len()
        )));
        sum_lbl.set_halign(gtk::Align::Start);
        sum_lbl.set_margin_top(6);
        sum_lbl.set_margin_bottom(6);
        sum_lbl.set_margin_start(10);
        add_class(&sum_lbl, "glc-bold");
        summary_row.set_widget_name("1");
        summary_row.add(&sum_lbl);
        self.gl_ci_list.add(&summary_row);

        if issues.is_empty() {
            let ok_row = gtk::ListBoxRow::new();
            let ok_l = gtk::Label::new(Some(&format!("✓ {}", app.t("gl-ci-ok"))));
            ok_l.set_halign(gtk::Align::Start);
            ok_l.set_margin_top(4);
            ok_l.set_margin_bottom(4);
            ok_l.set_margin_start(10);
            add_class(&ok_l, "glc-pill-ok");
            ok_row.add(&ok_l);
            self.gl_ci_list.add(&ok_row);
        } else {
            for iss in issues {
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&iss.line.to_string());
                let l = gtk::Label::new(Some(&format!("⚠ Line {}: {}", iss.line, iss.message)));
                l.set_halign(gtk::Align::Start);
                l.set_margin_top(4);
                l.set_margin_bottom(4);
                l.set_margin_start(10);
                add_class(&l, "glc-pill-err");
                row.add(&l);
                self.gl_ci_list.add(&row);
            }
        }

        for job in cfg.jobs.values() {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&job.line.to_string());
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            h.set_margin_top(3);
            h.set_margin_bottom(3);
            h.set_margin_start(10);
            h.set_margin_end(10);
            let name = gtk::Label::new(Some(&job.name));
            name.set_halign(gtk::Align::Start);
            add_class(&name, "glc-bold");
            let meta = gtk::Label::new(Some(&format!(
                "stage: {}  ·  {} cmd(s)  ·  line {}",
                job.stage.as_deref().unwrap_or("test"),
                job.script.len(),
                job.line
            )));
            add_class(&meta, "glc-dim");
            h.pack_start(&name, false, false, 0);
            h.pack_end(&meta, false, false, 0);
            row.add(&h);
            self.gl_ci_list.add(&row);
        }
        self.gl_ci_list.show_all();
    }

    // ========================================================================
    // Asana async loaders & actions
    // ========================================================================

    fn load_asana_tasks_async(&self, app: &Rc<App>) {
        let cfg = self.config.borrow().asana.clone();
        if cfg.resolved_token().is_none() {
            self.as_tasks_empty.set_text(&app.t("as-not-configured"));
            clear_list(&self.as_tasks_list);
            clear_box(&self.as_board_columns_box);
            let empty = empty_lbl(&app.t("as-not-configured"));
            self.as_board_columns_box.pack_start(&empty, true, true, 0);
            self.as_board_columns_box.show_all();
            return;
        }
        let my_only = self.as_my_tasks_only.get();
        let include_completed = self.as_completed_check.is_active();
        let client = AsanaClient::from_settings(&cfg);
        self.as_tasks_empty.set_text("Loading Asana tasks…");

        let (tx, rx) = mpsc::channel::<Result<AsanaBoardData, String>>();
        thread::spawn(move || {
            let pg = if cfg.project_gid.is_empty() {
                None
            } else {
                Some(cfg.project_gid.as_str())
            };
            let _ = tx.send(client.list_board(&cfg.workspace_gid, pg, my_only, include_completed));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.integrations_panel;
                match res {
                    Ok(board) => {
                        *p.asana_sections.borrow_mut() = board.sections;
                        *p.asana_tasks.borrow_mut() = board.tasks;
                        p.rebuild_asana_tasks(&app_rc);
                        p.rebuild_asana_board(&app_rc);
                    }
                    Err(e) => {
                        p.as_tasks_empty.set_text(&e);
                        p.asana_sections.borrow_mut().clear();
                        p.asana_tasks.borrow_mut().clear();
                        clear_list(&p.as_tasks_list);
                        clear_box(&p.as_board_columns_box);
                        let err_l = empty_lbl(&e);
                        p.as_board_columns_box.pack_start(&err_l, true, true, 0);
                        p.as_board_columns_box.show_all();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn rebuild_asana_board(&self, app: &Rc<App>) {
        clear_box(&self.as_board_columns_box);
        let q = self.as_search_entry.text().trim().to_ascii_lowercase();
        let sections = self.asana_sections.borrow().clone();
        let tasks = self.asana_tasks.borrow().clone();
        let selected_gid = self.selected_asana_gid.borrow().clone();

        if sections.is_empty() && tasks.is_empty() {
            let empty = empty_lbl(&app.t("as-board-empty"));
            self.as_board_columns_box.pack_start(&empty, true, true, 0);
            self.as_board_columns_box.show_all();
            return;
        }

        // Build ordered columns from sections, plus an "Unsorted" column if any task has no matching section.
        let mut columns: Vec<(Option<String>, String)> = sections
            .iter()
            .map(|s| (Some(s.gid.clone()), s.name.clone()))
            .collect();

        let has_unassigned = tasks.iter().any(|t| {
            t.section_gid
                .as_deref()
                .is_none_or(|sg| !sections.iter().any(|s| s.gid == sg))
        });
        if has_unassigned {
            columns.push((None, app.t("as-board-unsorted")));
        }

        let target = [gtk::TargetEntry::new(
            ASANA_TASK_DND,
            gtk::TargetFlags::SAME_APP,
            0,
        )];
        let col_count = columns.len();

        for (col_idx, (sec_gid_opt, sec_name)) in columns.iter().enumerate() {
            let col_tasks: Vec<AsanaTask> = tasks
                .iter()
                .filter(|t| {
                    if !q.is_empty()
                        && !t.name.to_ascii_lowercase().contains(&q)
                        && !t.notes.to_ascii_lowercase().contains(&q)
                    {
                        return false;
                    }
                    match sec_gid_opt {
                        Some(sg) => t.section_gid.as_deref() == Some(sg.as_str()),
                        None => t
                            .section_gid
                            .as_deref()
                            .is_none_or(|sg| !sections.iter().any(|s| s.gid == sg)),
                    }
                })
                .cloned()
                .collect();

            let col_frame = gtk::Box::new(gtk::Orientation::Vertical, 6);
            col_frame.set_size_request(255, -1);
            add_class(&col_frame, "glc-board-col");

            // Column header: Section name + task count + quick `+` add button
            let col_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            add_class(&col_hdr, "glc-board-col-hdr");
            let title_lbl = gtk::Label::new(Some(sec_name));
            title_lbl.set_halign(gtk::Align::Start);
            title_lbl.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&title_lbl, "glc-bold");
            let count_pill = gtk::Label::new(Some(&col_tasks.len().to_string()));
            add_class(&count_pill, "glc-pill");
            add_class(&count_pill, "glc-pill-muted");
            col_hdr.pack_start(&title_lbl, true, true, 0);
            col_hdr.pack_start(&count_pill, false, false, 0);

            if let Some(sg) = sec_gid_opt {
                let add_btn = gtk::Button::with_label("+");
                add_class(&add_btn, "glc-btn-sm");
                add_btn.set_can_focus(false);
                add_btn.set_tooltip_text(Some(&app.t("as-board-add-here")));
                let app_rc = Rc::clone(app);
                let sg_c = sg.clone();
                add_btn.connect_clicked(move |_| {
                    app_rc
                        .panels
                        .integrations_panel
                        .show_new_asana_task_dialog(&app_rc, Some(sg_c.clone()));
                });
                col_hdr.pack_end(&add_btn, false, false, 0);
            }

            let cards_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
            cards_box.set_margin_top(4);
            cards_box.set_margin_bottom(8);
            cards_box.set_margin_start(6);
            cards_box.set_margin_end(6);

            let prev_sec = col_idx
                .checked_sub(1)
                .and_then(|i| columns.get(i))
                .and_then(|(g, n)| g.as_ref().map(|gid| (gid.clone(), n.clone())));
            let next_sec = columns
                .get(col_idx + 1)
                .and_then(|(g, n)| g.as_ref().map(|gid| (gid.clone(), n.clone())));

            for t in &col_tasks {
                let card_ev = gtk::EventBox::new();
                card_ev.set_above_child(false);
                let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
                add_class(&card, "glc-board-card");
                if selected_gid.as_deref() == Some(t.gid.as_str()) {
                    add_class(&card, "glc-board-card-selected");
                }

                // Top row: completion checkbox + task title
                let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let chk = gtk::CheckButton::new();
                chk.set_active(t.completed);
                chk.set_can_focus(false);
                chk.set_valign(gtk::Align::Start);
                {
                    let app_rc = Rc::clone(app);
                    let gid = t.gid.clone();
                    chk.connect_toggled(move |c| {
                        let done = c.is_active();
                        app_rc
                            .panels
                            .integrations_panel
                            .toggle_asana_task_completed(&app_rc, gid.clone(), done);
                    });
                }

                let t_lbl = gtk::Label::new(Some(&t.name));
                t_lbl.set_halign(gtk::Align::Start);
                t_lbl.set_xalign(0.0);
                t_lbl.set_line_wrap(true);
                t_lbl.set_max_width_chars(28);
                add_class(&t_lbl, if t.completed { "glc-dim" } else { "glc-bold" });
                top_row.pack_start(&chk, false, false, 0);
                top_row.pack_start(&t_lbl, true, true, 0);
                card.pack_start(&top_row, false, false, 0);

                // Metadata badges (due date, assignee)
                let mut meta_parts = Vec::new();
                if let Some(ref due) = t.due_on {
                    meta_parts.push(format!("📅 {due}"));
                }
                if let Some(ref who) = t.assignee_name {
                    meta_parts.push(who.clone());
                }
                if !meta_parts.is_empty() {
                    let meta_lbl = gtk::Label::new(Some(&meta_parts.join("  ·  ")));
                    meta_lbl.set_halign(gtk::Align::Start);
                    meta_lbl.set_ellipsize(pango::EllipsizeMode::End);
                    add_class(&meta_lbl, "glc-dim");
                    card.pack_start(&meta_lbl, false, false, 0);
                }

                // Bottom action strip: ← / → move buttons + AI quick button
                let foot = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                if col_count > 1 {
                    let left_b = gtk::Button::with_label("←");
                    add_class(&left_b, "glc-btn-sm");
                    left_b.set_can_focus(false);
                    left_b.set_tooltip_text(Some(&app.t("as-board-move-left")));
                    if let Some((ref target_gid, ref target_name)) = prev_sec {
                        let app_rc = Rc::clone(app);
                        let tgid = t.gid.clone();
                        let sg = target_gid.clone();
                        let sn = target_name.clone();
                        left_b.connect_clicked(move |_| {
                            let app_c = Rc::clone(&app_rc);
                            let tgid_c = tgid.clone();
                            let sg_c = sg.clone();
                            let sn_c = sn.clone();
                            glib::idle_add_local_once(move || {
                                app_c
                                    .panels
                                    .integrations_panel
                                    .move_asana_task_to_section(&app_c, tgid_c, sg_c, sn_c, None);
                            });
                        });
                    } else {
                        left_b.set_sensitive(false);
                    }

                    let right_b = gtk::Button::with_label("→");
                    add_class(&right_b, "glc-btn-sm");
                    right_b.set_can_focus(false);
                    right_b.set_tooltip_text(Some(&app.t("as-board-move-right")));
                    if let Some((ref target_gid, ref target_name)) = next_sec {
                        let app_rc = Rc::clone(app);
                        let tgid = t.gid.clone();
                        let sg = target_gid.clone();
                        let sn = target_name.clone();
                        right_b.connect_clicked(move |_| {
                            let app_c = Rc::clone(&app_rc);
                            let tgid_c = tgid.clone();
                            let sg_c = sg.clone();
                            let sn_c = sn.clone();
                            glib::idle_add_local_once(move || {
                                app_c
                                    .panels
                                    .integrations_panel
                                    .move_asana_task_to_section(&app_c, tgid_c, sg_c, sn_c, None);
                            });
                        });
                    } else {
                        right_b.set_sensitive(false);
                    }

                    foot.pack_start(&left_b, false, false, 0);
                    foot.pack_start(&right_b, false, false, 0);
                }

                let ai_b = gtk::Button::with_label("AI ▶");
                add_class(&ai_b, "glc-btn-sm");
                ai_b.set_can_focus(false);
                ai_b.set_tooltip_text(Some(&app.t("int-send-agent")));
                {
                    let app_rc = Rc::clone(app);
                    let tgid = t.gid.clone();
                    ai_b.connect_clicked(move |_| {
                        app_rc
                            .panels
                            .integrations_panel
                            .send_asana_task_to_agent(&app_rc, tgid.clone());
                    });
                }
                foot.pack_end(&ai_b, false, false, 0);
                card.pack_start(&foot, false, false, 2);

                card_ev.add(&card);

                // Click card to inspect details on the right
                {
                    let app_rc = Rc::clone(app);
                    let tgid = t.gid.clone();
                    card_ev.connect_button_press_event(move |_, ev| {
                        if ev.button() == 1 {
                            app_rc
                                .panels
                                .integrations_panel
                                .select_asana_task(&app_rc, tgid.clone());
                        }
                        glib::Propagation::Proceed
                    });
                }

                // Drag source: grab any card to drag into another column or before another card
                card_ev.drag_source_set(
                    gdk::ModifierType::BUTTON1_MASK,
                    &target,
                    gdk::DragAction::MOVE,
                );
                {
                    let gid_drag = t.gid.clone();
                    card_ev.connect_drag_data_get(move |_, _, data, _, _| {
                        data.set(&gdk::Atom::intern(ASANA_TASK_DND), 8, gid_drag.as_bytes());
                    });
                }

                // Card is also a drop target (inserts dragged card right before this card in this column!)
                if let Some(ref sg) = sec_gid_opt {
                    card_ev.drag_dest_set(gtk::DestDefaults::ALL, &target, gdk::DragAction::MOVE);
                    let card_style = card.clone();
                    card_ev.connect_drag_motion(move |_, ctx, _, _, time| {
                        set_class(&card_style, "glc-board-card-drop", true);
                        ctx.drag_status(gdk::DragAction::MOVE, time);
                        true
                    });
                    let card_style2 = card.clone();
                    card_ev.connect_drag_leave(move |_, _, _| {
                        set_class(&card_style2, "glc-board-card-drop", false);
                    });
                    let card_style3 = card.clone();
                    let app_rc = Rc::clone(app);
                    let sg_c = sg.clone();
                    let sn_c = sec_name.clone();
                    let before_gid = t.gid.clone();
                    card_ev.connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                        w.stop_signal_emission_by_name("drag-data-received");
                        set_class(&card_style3, "glc-board-card-drop", false);
                        let dragged_gid = std::str::from_utf8(&data.data())
                            .ok()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from);
                        ctx.drag_finish(dragged_gid.is_some(), false, time);
                        if let Some(dg) = dragged_gid {
                            if dg != before_gid {
                                let app_c = Rc::clone(&app_rc);
                                let sg2 = sg_c.clone();
                                let sn2 = sn_c.clone();
                                let before2 = before_gid.clone();
                                glib::idle_add_local_once(move || {
                                    app_c.panels.integrations_panel.move_asana_task_to_section(
                                        &app_c,
                                        dg,
                                        sg2,
                                        sn2,
                                        Some(before2),
                                    );
                                });
                            }
                        }
                    });
                }

                cards_box.pack_start(&card_ev, false, false, 0);
            }

            let col_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
            col_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            col_scroll.add(&cards_box);

            // Column drop target: drop anywhere in the column to move task into that section
            if let Some(ref sg) = sec_gid_opt {
                col_frame.drag_dest_set(gtk::DestDefaults::ALL, &target, gdk::DragAction::MOVE);
                col_frame.connect_drag_motion(move |w, ctx, _, _, time| {
                    set_class(w, "glc-board-col-drop", true);
                    ctx.drag_status(gdk::DragAction::MOVE, time);
                    true
                });
                col_frame.connect_drag_leave(move |w, _, _| {
                    set_class(w, "glc-board-col-drop", false);
                });
                let app_rc = Rc::clone(app);
                let sg_c = sg.clone();
                let sn_c = sec_name.clone();
                col_frame.connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                    w.stop_signal_emission_by_name("drag-data-received");
                    set_class(w, "glc-board-col-drop", false);
                    let dragged_gid = std::str::from_utf8(&data.data())
                        .ok()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    ctx.drag_finish(dragged_gid.is_some(), false, time);
                    if let Some(dg) = dragged_gid {
                        let app_c = Rc::clone(&app_rc);
                        let sg2 = sg_c.clone();
                        let sn2 = sn_c.clone();
                        glib::idle_add_local_once(move || {
                            app_c
                                .panels
                                .integrations_panel
                                .move_asana_task_to_section(&app_c, dg, sg2, sn2, None);
                        });
                    }
                });
            }

            col_frame.pack_start(&col_hdr, false, false, 0);
            col_frame.pack_start(&col_scroll, true, true, 0);
            self.as_board_columns_box
                .pack_start(&col_frame, false, false, 0);
        }

        self.as_board_columns_box.show_all();
    }

    fn move_asana_task_to_section(
        &self,
        app: &Rc<App>,
        task_gid: String,
        target_section_gid: String,
        target_section_name: String,
        insert_before: Option<String>,
    ) {
        // Optimistically update local section & order immediately so the board feels snappy.
        {
            let mut tasks = self.asana_tasks.borrow_mut();
            if let Some(pos) = tasks.iter().position(|t| t.gid == task_gid) {
                let mut item = tasks.remove(pos);
                item.section_gid = Some(target_section_gid.clone());
                item.section_name = Some(target_section_name.clone());
                if let Some(ref before_gid) = insert_before {
                    if let Some(bpos) = tasks.iter().position(|t| t.gid == *before_gid) {
                        tasks.insert(bpos, item);
                    } else {
                        tasks.push(item);
                    }
                } else {
                    tasks.push(item);
                }
            }
        }
        self.rebuild_asana_board(app);
        self.rebuild_asana_tasks(app);

        let client = AsanaClient::from_settings(&self.config.borrow().asana);
        let tg_bg = task_gid.clone();
        let sg_bg = target_section_gid.clone();
        let ib_bg = insert_before.clone();
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        thread::spawn(move || {
            let _ = tx.send(client.move_task_to_section(&tg_bg, &sg_bg, ib_bg.as_deref()));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(Ok(())) => {
                let msg = app_rc.t_args("as-board-moved", &[("section", &target_section_name)]);
                app_rc.set_status_notice(&msg);
                glib::ControlFlow::Break
            }
            Ok(Err(e)) => {
                app_rc.set_status_notice(&format!("Failed to move Asana task: {e}"));
                app_rc
                    .panels
                    .integrations_panel
                    .load_asana_tasks_async(&app_rc);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    /// Formats a rich, complete prompt from an Asana task (fetching subtasks/full details first
    /// if not already loaded) and hands it over to the AI Agents tool window.
    fn send_asana_task_to_agent(&self, app: &Rc<App>, gid: String) {
        let cached = self
            .asana_tasks
            .borrow()
            .iter()
            .find(|x| x.gid == gid)
            .cloned();
        let Some(task) = cached else {
            return;
        };

        // Always fetch fresh full details + subtasks quickly so the agent receives complete context.
        let client = AsanaClient::from_settings(&self.config.borrow().asana);
        let gid_bg = gid.clone();
        app.set_status_notice("Loading full Asana task details for AI Agent…");
        let (tx, rx) = mpsc::channel::<Result<AsanaTask, String>>();
        thread::spawn(move || {
            let _ = tx.send(client.get_task_details(&gid_bg));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(res) => {
                let full = match res {
                    Ok(mut det) => {
                        if det.section_name.is_none() {
                            det.section_name = task.section_name.clone();
                        }
                        if det.section_gid.is_none() {
                            det.section_gid = task.section_gid.clone();
                        }
                        det
                    }
                    Err(_) => task.clone(),
                };
                let prompt = format_asana_task_prompt(&full);
                app_rc
                    .panels
                    .agents_panel
                    .prefill_task(&app_rc, &full.name, &prompt);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                let prompt = format_asana_task_prompt(&task);
                app_rc
                    .panels
                    .agents_panel
                    .prefill_task(&app_rc, &task.name, &prompt);
                glib::ControlFlow::Break
            }
        });
    }

    fn rebuild_asana_tasks(&self, app: &Rc<App>) {
        clear_list(&self.as_tasks_list);
        let q = self.as_search_entry.text().trim().to_ascii_lowercase();
        let tasks = self.asana_tasks.borrow().clone();
        if tasks.is_empty() {
            self.as_tasks_empty
                .set_text("No Asana tasks found for this view.");
        }
        for t in tasks {
            if !q.is_empty()
                && !t.name.to_ascii_lowercase().contains(&q)
                && !t.notes.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            h.set_margin_top(4);
            h.set_margin_bottom(4);
            h.set_margin_start(6);
            h.set_margin_end(8);

            let chk = gtk::CheckButton::new();
            chk.set_active(t.completed);
            chk.set_can_focus(false);
            {
                let app_rc = Rc::clone(app);
                let gid = t.gid.clone();
                chk.connect_toggled(move |c| {
                    let done = c.is_active();
                    app_rc
                        .panels
                        .integrations_panel
                        .toggle_asana_task_completed(&app_rc, gid.clone(), done);
                });
            }

            let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let title = gtk::Label::new(Some(&t.name));
            title.set_halign(gtk::Align::Start);
            title.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&title, if t.completed { "glc-dim" } else { "glc-bold" });
            let mut meta_parts = Vec::new();
            if let Some(ref due) = t.due_on {
                meta_parts.push(format!("due {due}"));
            }
            if let Some(ref who) = t.assignee_name {
                meta_parts.push(who.clone());
            }
            if !t.projects.is_empty() {
                meta_parts.push(t.projects.join(", "));
            }
            let sub = gtk::Label::new(Some(&meta_parts.join("  ·  ")));
            sub.set_halign(gtk::Align::Start);
            sub.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&sub, "glc-dim");
            v.pack_start(&title, false, false, 0);
            v.pack_start(&sub, false, false, 0);

            h.pack_start(&chk, false, false, 0);
            h.pack_start(&v, true, true, 0);

            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&t.gid);
            row.add(&h);
            self.as_tasks_list.add(&row);
        }
        self.as_tasks_list.show_all();
    }

    fn select_asana_task(&self, app: &Rc<App>, gid: String) {
        *self.selected_asana_gid.borrow_mut() = Some(gid.clone());
        let Some(t) = self
            .asana_tasks
            .borrow()
            .iter()
            .find(|x| x.gid == gid)
            .cloned()
        else {
            return;
        };
        self.as_task_title.set_text(&t.name);
        self.as_task_meta.set_text(&format!(
            "{}{}",
            t.assignee_name.as_deref().unwrap_or("Unassigned"),
            t.due_on
                .as_deref()
                .map(|d| format!("  ·  due {d}"))
                .unwrap_or_default()
        ));
        self.as_task_toggle_btn.set_label(&if t.completed {
            app.t("as-completed")
        } else {
            app.t("as-mark-complete")
        });
        self.as_task_toggle_btn.set_sensitive(true);
        self.as_task_branch_btn.set_sensitive(true);
        self.as_task_browser_btn
            .set_sensitive(!t.permalink_url.is_empty());
        self.as_task_agent_btn.set_sensitive(true);

        clear_box(&self.as_task_detail_box);
        let loading = gtk::Label::new(Some("Loading task details, subtasks, and comments…"));
        loading.set_halign(gtk::Align::Start);
        add_class(&loading, "glc-dim");
        self.as_task_detail_box
            .pack_start(&loading, false, false, 0);
        self.as_task_detail_box.show_all();

        let client = AsanaClient::from_settings(&self.config.borrow().asana);
        let gid_bg = gid.clone();
        let (tx, rx) =
            mpsc::channel::<(Result<AsanaTask, String>, Result<Vec<AsanaStory>, String>)>();
        thread::spawn(move || {
            let det = client.get_task_details(&gid_bg);
            let stories = client.list_task_stories(&gid_bg);
            let _ = tx.send((det, stories));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok((det, stories)) => {
                let p = &app_rc.panels.integrations_panel;
                if p.selected_asana_gid.borrow().as_deref() != Some(gid.as_str()) {
                    return glib::ControlFlow::Break;
                }
                let mut full_task = det.unwrap_or(t.clone());
                if full_task.section_gid.is_none() {
                    full_task.section_gid = t.section_gid.clone();
                    full_task.section_name = t.section_name.clone();
                }
                for item in p.asana_tasks.borrow_mut().iter_mut() {
                    if item.gid == full_task.gid {
                        *item = full_task.clone();
                    }
                }
                p.render_asana_task_details(&app_rc, &full_task, stories.unwrap_or_default());
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn render_asana_task_details(&self, app: &App, task: &AsanaTask, stories: Vec<AsanaStory>) {
        clear_box(&self.as_task_detail_box);

        let notes = gtk::Label::new(Some(if task.notes.trim().is_empty() {
            "(no task description)"
        } else {
            &task.notes
        }));
        notes.set_halign(gtk::Align::Start);
        notes.set_xalign(0.0);
        notes.set_line_wrap(true);
        notes.set_selectable(true);
        add_class(&notes, "glc-card");
        self.as_task_detail_box.pack_start(&notes, false, false, 0);

        if !task.subtasks.is_empty() {
            let sub_hdr = gtk::Label::new(Some(&app.t("as-subtasks").to_uppercase()));
            sub_hdr.set_halign(gtk::Align::Start);
            add_class(&sub_hdr, "glc-section-title");
            self.as_task_detail_box
                .pack_start(&sub_hdr, false, false, 2);
            for st in &task.subtasks {
                let mark = if st.completed { "☑" } else { "☐" };
                let l = gtk::Label::new(Some(&format!("{mark}  {}", st.name)));
                l.set_halign(gtk::Align::Start);
                l.set_xalign(0.0);
                l.set_line_wrap(true);
                self.as_task_detail_box.pack_start(&l, false, false, 0);
            }
        }

        let com_hdr = gtk::Label::new(Some(&app.t("as-comments").to_uppercase()));
        com_hdr.set_halign(gtk::Align::Start);
        add_class(&com_hdr, "glc-section-title");
        self.as_task_detail_box
            .pack_start(&com_hdr, false, false, 2);

        if stories.is_empty() {
            let l = gtk::Label::new(Some("No comments yet."));
            l.set_halign(gtk::Align::Start);
            add_class(&l, "glc-dim");
            self.as_task_detail_box.pack_start(&l, false, false, 0);
        } else {
            for st in stories.iter().rev().take(25).rev() {
                let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
                add_class(&card, "glc-card");
                let who = gtk::Label::new(Some(&format!("{}  ·  {}", st.author, st.created_at)));
                who.set_halign(gtk::Align::Start);
                add_class(&who, "glc-dim");
                let body = gtk::Label::new(Some(&st.text));
                body.set_halign(gtk::Align::Start);
                body.set_xalign(0.0);
                body.set_line_wrap(true);
                body.set_selectable(true);
                card.pack_start(&who, false, false, 0);
                card.pack_start(&body, false, false, 0);
                self.as_task_detail_box.pack_start(&card, false, false, 0);
            }
        }
        self.as_task_detail_box.show_all();
    }

    fn toggle_asana_task_completed(&self, app: &Rc<App>, gid: String, completed: bool) {
        let client = AsanaClient::from_settings(&self.config.borrow().asana);
        let gid_bg = gid.clone();
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        thread::spawn(move || {
            let _ = tx.send(client.set_task_completed(&gid_bg, completed));
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                match res {
                    Ok(()) => {
                        for t in app_rc
                            .panels
                            .integrations_panel
                            .asana_tasks
                            .borrow_mut()
                            .iter_mut()
                        {
                            if t.gid == gid {
                                t.completed = completed;
                            }
                        }
                        app_rc.set_status_notice(if completed {
                            "Asana task marked completed"
                        } else {
                            "Asana task reopened"
                        });
                    }
                    Err(e) => app_rc.set_status_notice(&format!("Asana update failed: {e}")),
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    // ========================================================================
    // Settings & New Task dialogs (GTK3 hide() + destroy() safe)
    // ========================================================================

    fn show_settings_dialog(&self, app: &Rc<App>) {
        match self.active_provider.get() {
            ProviderTab::GitLab => self.show_gitlab_settings_dialog(app),
            ProviderTab::Asana => self.show_asana_settings_dialog(app),
        }
    }

    fn show_gitlab_settings_dialog(&self, app: &Rc<App>) {
        let cur = self.config.borrow().gitlab.clone();
        let dlg = gtk::Dialog::with_buttons(
            Some(&app.t("gl-settings-title")),
            Some(&app.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                (&app.t("int-save"), gtk::ResponseType::Accept),
            ],
        );
        dlg.set_default_size(520, 320);
        let content = dlg.content_area();
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.set_margin_start(14);
        content.set_margin_end(14);
        content.set_spacing(8);

        let url_lbl = gtk::Label::new(Some(&app.t("gl-base-url")));
        url_lbl.set_halign(gtk::Align::Start);
        let url_e = gtk::Entry::new();
        url_e.set_text(&cur.base_url);

        let proj_lbl = gtk::Label::new(Some(&app.t("gl-project-path")));
        proj_lbl.set_halign(gtk::Align::Start);
        let proj_e = gtk::Entry::new();
        proj_e.set_text(&cur.project_path);
        proj_e.set_placeholder_text(Some("group/sub/project"));

        let detect_btn = gtk::Button::with_label(&app.t("gl-auto-detect"));
        add_class(&detect_btn, "glc-btn-sm");
        detect_btn.set_halign(gtk::Align::Start);
        {
            let root = app.state.borrow().workspace_root.clone();
            let u = url_e.clone();
            let p = proj_e.clone();
            detect_btn.connect_clicked(move |_| {
                if let Some((base, path)) = detect_gitlab_from_workspace(&root) {
                    u.set_text(&base);
                    p.set_text(&path);
                }
            });
        }

        let tref_lbl = gtk::Label::new(Some(&app.t("gl-token-ref")));
        tref_lbl.set_halign(gtk::Align::Start);
        let tref_e = gtk::Entry::new();
        tref_e.set_text(&cur.token_ref);

        let tok_lbl = gtk::Label::new(Some(&app.t("gl-token-direct")));
        tok_lbl.set_halign(gtk::Align::Start);
        let tok_e = gtk::Entry::new();
        tok_e.set_visibility(false);
        tok_e.set_text(&cur.token);
        tok_e.set_placeholder_text(Some("glpat-…"));

        let hint = gtk::Label::new(Some(&app.t("gl-token-hint")));
        hint.set_halign(gtk::Align::Start);
        hint.set_line_wrap(true);
        add_class(&hint, "glc-dim");

        let test_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let test_btn = gtk::Button::with_label(&app.t("int-test-connection"));
        add_class(&test_btn, "glc-btn-sm");
        let test_lbl = gtk::Label::new(None);
        test_lbl.set_halign(gtk::Align::Start);
        test_lbl.set_line_wrap(true);
        test_row.pack_start(&test_btn, false, false, 0);
        test_row.pack_start(&test_lbl, true, true, 0);

        {
            let u = url_e.clone();
            let p = proj_e.clone();
            let tr = tref_e.clone();
            let tk = tok_e.clone();
            let out_l = test_lbl.clone();
            test_btn.connect_clicked(move |_| {
                out_l.set_text("Testing…");
                let base_url = u.text().trim().to_string();
                let tmp = glcode_core::integrations::GitLabSettings {
                    // The user typed this URL next to the token: that is the token's origin.
                    token_origin: glcode_core::integrations::url_origin(&base_url)
                        .unwrap_or_default(),
                    base_url,
                    project_path: p.text().trim().to_string(),
                    token_ref: tr.text().trim().to_string(),
                    token: tk.text().trim().to_string(),
                };
                let client = GitLabClient::from_settings(&tmp);
                let (tx, rx) = mpsc::channel::<Result<String, String>>();
                thread::spawn(move || {
                    let _ = tx.send(client.test_connection());
                });
                let out_c = out_l.clone();
                glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
                    Ok(Ok(who)) => {
                        out_c.set_text(&format!("✓ Connected: {who}"));
                        glib::ControlFlow::Break
                    }
                    Ok(Err(e)) => {
                        out_c.set_text(&format!("✗ {e}"));
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                });
            });
        }

        content.pack_start(&url_lbl, false, false, 0);
        content.pack_start(&url_e, false, false, 0);
        content.pack_start(&proj_lbl, false, false, 0);
        content.pack_start(&proj_e, false, false, 0);
        content.pack_start(&detect_btn, false, false, 0);
        content.pack_start(&tref_lbl, false, false, 0);
        content.pack_start(&tref_e, false, false, 0);
        content.pack_start(&tok_lbl, false, false, 0);
        content.pack_start(&tok_e, false, false, 0);
        content.pack_start(&hint, false, false, 0);
        content.pack_start(&test_row, false, false, 4);
        dlg.show_all();

        let resp = dlg.run();
        let base_url = url_e.text().trim().to_string();
        let updated = glcode_core::integrations::GitLabSettings {
            token_origin: glcode_core::integrations::url_origin(&base_url).unwrap_or_default(),
            base_url,
            project_path: proj_e.text().trim().to_string(),
            token_ref: tref_e.text().trim().to_string(),
            token: tok_e.text().trim().to_string(),
        };
        dlg.hide();
        unsafe {
            dlg.destroy();
        }
        app.window.present();

        if resp == gtk::ResponseType::Accept {
            let root = app.state.borrow().workspace_root.clone();
            {
                let mut cfg = self.config.borrow_mut();
                cfg.gitlab = updated;
                if let Err(e) = cfg.save(&root) {
                    app.set_status_notice(&format!("Save GitLab config failed: {e}"));
                }
            }
            self.update_status_pill(app);
            self.refresh_active(app);
        }
    }

    fn show_asana_settings_dialog(&self, app: &Rc<App>) {
        let cur = self.config.borrow().asana.clone();
        let dlg = gtk::Dialog::with_buttons(
            Some(&app.t("as-settings-title")),
            Some(&app.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                (&app.t("int-save"), gtk::ResponseType::Accept),
            ],
        );
        dlg.set_default_size(520, 340);
        let content = dlg.content_area();
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.set_margin_start(14);
        content.set_margin_end(14);
        content.set_spacing(8);

        let tref_lbl = gtk::Label::new(Some(&app.t("as-token-ref")));
        tref_lbl.set_halign(gtk::Align::Start);
        let tref_e = gtk::Entry::new();
        tref_e.set_text(&cur.token_ref);

        let tok_lbl = gtk::Label::new(Some(&app.t("as-token-direct")));
        tok_lbl.set_halign(gtk::Align::Start);
        let tok_e = gtk::Entry::new();
        tok_e.set_visibility(false);
        tok_e.set_text(&cur.token);
        tok_e.set_placeholder_text(Some("2/120… Personal Access Token"));

        let load_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let load_btn = gtk::Button::with_label(&app.t("as-load-workspaces"));
        add_class(&load_btn, "glc-btn-sm");
        let status_lbl = gtk::Label::new(None);
        status_lbl.set_halign(gtk::Align::Start);
        status_lbl.set_line_wrap(true);
        load_row.pack_start(&load_btn, false, false, 0);
        load_row.pack_start(&status_lbl, true, true, 0);

        let ws_lbl = gtk::Label::new(Some(&app.t("as-workspace")));
        ws_lbl.set_halign(gtk::Align::Start);
        let ws_combo = gtk::ComboBoxText::new();
        disable_combo_scroll(&ws_combo);
        if !cur.workspace_gid.is_empty() {
            ws_combo.append(
                Some(&cur.workspace_gid),
                if cur.workspace_name.is_empty() {
                    &cur.workspace_gid
                } else {
                    &cur.workspace_name
                },
            );
            ws_combo.set_active_id(Some(&cur.workspace_gid));
        }

        let proj_lbl = gtk::Label::new(Some(&app.t("as-project")));
        proj_lbl.set_halign(gtk::Align::Start);
        let proj_combo = gtk::ComboBoxText::new();
        disable_combo_scroll(&proj_combo);
        proj_combo.append(Some(""), "(All / My Tasks)");
        if !cur.project_gid.is_empty() {
            proj_combo.append(
                Some(&cur.project_gid),
                if cur.project_name.is_empty() {
                    &cur.project_gid
                } else {
                    &cur.project_name
                },
            );
            proj_combo.set_active_id(Some(&cur.project_gid));
        } else {
            proj_combo.set_active_id(Some(""));
        }

        let ws_names: Rc<RefCell<Vec<AsanaWorkspace>>> = Rc::new(RefCell::new(Vec::new()));
        let proj_names: Rc<RefCell<Vec<AsanaProject>>> = Rc::new(RefCell::new(Vec::new()));

        {
            let tr = tref_e.clone();
            let tk = tok_e.clone();
            let st = status_lbl.clone();
            let wsc = ws_combo.clone();
            let prc = proj_combo.clone();
            let ws_store = Rc::clone(&ws_names);
            let pr_store = Rc::clone(&proj_names);
            load_btn.connect_clicked(move |_| {
                st.set_text("Connecting to Asana…");
                let tmp = glcode_core::integrations::AsanaSettings {
                    token_ref: tr.text().trim().to_string(),
                    token: tk.text().trim().to_string(),
                    ..Default::default()
                };
                let client = AsanaClient::from_settings(&tmp);
                let (tx, rx) = mpsc::channel::<
                    Result<(String, Vec<AsanaWorkspace>, Vec<AsanaProject>), String>,
                >();
                thread::spawn(move || {
                    let res = client.test_connection().and_then(|(_, user)| {
                        let wss = client.list_workspaces()?;
                        let projs = wss
                            .first()
                            .and_then(|w| client.list_projects(&w.gid).ok())
                            .unwrap_or_default();
                        Ok((user, wss, projs))
                    });
                    let _ = tx.send(res);
                });
                let st_c = st.clone();
                let wsc_c = wsc.clone();
                let prc_c = prc.clone();
                let ws_s = Rc::clone(&ws_store);
                let pr_s = Rc::clone(&pr_store);
                glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                    Ok(Ok((user, wss, projs))) => {
                        st_c.set_text(&format!("✓ Connected: {user}"));
                        wsc_c.remove_all();
                        for w in &wss {
                            wsc_c.append(Some(&w.gid), &w.name);
                        }
                        if let Some(first) = wss.first() {
                            wsc_c.set_active_id(Some(&first.gid));
                        }
                        prc_c.remove_all();
                        prc_c.append(Some(""), "(All / My Tasks)");
                        for p in &projs {
                            prc_c.append(Some(&p.gid), &p.name);
                        }
                        prc_c.set_active_id(Some(""));
                        *ws_s.borrow_mut() = wss;
                        *pr_s.borrow_mut() = projs;
                        glib::ControlFlow::Break
                    }
                    Ok(Err(e)) => {
                        st_c.set_text(&format!("✗ {e}"));
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                });
            });
        }

        // Reload projects when switching workspace in dialog
        {
            let tr = tref_e.clone();
            let tk = tok_e.clone();
            let prc = proj_combo.clone();
            let pr_store = Rc::clone(&proj_names);
            ws_combo.connect_changed(move |c| {
                let Some(ws_gid) = c.active_id().map(|s| s.to_string()) else {
                    return;
                };
                if ws_gid.is_empty() {
                    return;
                }
                let tmp = glcode_core::integrations::AsanaSettings {
                    token_ref: tr.text().trim().to_string(),
                    token: tk.text().trim().to_string(),
                    ..Default::default()
                };
                let client = AsanaClient::from_settings(&tmp);
                if !client.has_token() {
                    return;
                }
                let (tx, rx) = mpsc::channel::<Result<Vec<AsanaProject>, String>>();
                thread::spawn(move || {
                    let _ = tx.send(client.list_projects(&ws_gid));
                });
                let prc_c = prc.clone();
                let pr_s = Rc::clone(&pr_store);
                glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                    Ok(Ok(projs)) => {
                        prc_c.remove_all();
                        prc_c.append(Some(""), "(All / My Tasks)");
                        for p in &projs {
                            prc_c.append(Some(&p.gid), &p.name);
                        }
                        prc_c.set_active_id(Some(""));
                        *pr_s.borrow_mut() = projs;
                        glib::ControlFlow::Break
                    }
                    Ok(Err(_)) => glib::ControlFlow::Break,
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                });
            });
        }

        content.pack_start(&tref_lbl, false, false, 0);
        content.pack_start(&tref_e, false, false, 0);
        content.pack_start(&tok_lbl, false, false, 0);
        content.pack_start(&tok_e, false, false, 0);
        content.pack_start(&load_row, false, false, 4);
        content.pack_start(&ws_lbl, false, false, 0);
        content.pack_start(&ws_combo, false, false, 0);
        content.pack_start(&proj_lbl, false, false, 0);
        content.pack_start(&proj_combo, false, false, 0);
        dlg.show_all();

        let resp = dlg.run();
        let ws_gid = ws_combo
            .active_id()
            .map(|s| s.to_string())
            .unwrap_or_else(|| cur.workspace_gid.clone());
        let ws_name = ws_combo
            .active_text()
            .map(|s| s.to_string())
            .unwrap_or_else(|| cur.workspace_name.clone());
        let proj_gid = proj_combo
            .active_id()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let proj_name = if proj_gid.is_empty() {
            String::new()
        } else {
            proj_combo
                .active_text()
                .map(|s| s.to_string())
                .unwrap_or_default()
        };
        let updated = glcode_core::integrations::AsanaSettings {
            token_ref: tref_e.text().trim().to_string(),
            token: tok_e.text().trim().to_string(),
            workspace_gid: ws_gid,
            workspace_name: ws_name,
            project_gid: proj_gid,
            project_name: proj_name,
        };
        dlg.hide();
        unsafe {
            dlg.destroy();
        }
        app.window.present();

        if resp == gtk::ResponseType::Accept {
            let root = app.state.borrow().workspace_root.clone();
            {
                let mut cfg = self.config.borrow_mut();
                cfg.asana = updated;
                if let Err(e) = cfg.save(&root) {
                    app.set_status_notice(&format!("Save Asana config failed: {e}"));
                }
            }
            self.update_status_pill(app);
            self.load_asana_tasks_async(app);
        }
    }

    fn show_new_asana_task_dialog(&self, app: &Rc<App>, target_section_gid: Option<String>) {
        let cfg = self.config.borrow().asana.clone();
        if cfg.resolved_token().is_none() || cfg.workspace_gid.is_empty() {
            app.set_status_notice(&app.t("as-not-configured"));
            return;
        }
        let dlg = gtk::Dialog::with_buttons(
            Some(&app.t("as-new-task-title")),
            Some(&app.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Create", gtk::ResponseType::Accept),
            ],
        );
        dlg.set_default_size(460, 260);
        let content = dlg.content_area();
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.set_margin_start(14);
        content.set_margin_end(14);
        content.set_spacing(8);

        let name_lbl = gtk::Label::new(Some(&app.t("as-task-name")));
        name_lbl.set_halign(gtk::Align::Start);
        let name_e = gtk::Entry::new();
        name_e.set_activates_default(true);

        let notes_lbl = gtk::Label::new(Some(&app.t("as-task-notes")));
        notes_lbl.set_halign(gtk::Align::Start);
        let notes_tv = gtk::TextView::new();
        notes_tv.set_wrap_mode(gtk::WrapMode::WordChar);
        notes_tv.set_size_request(-1, 100);

        dlg.set_default_response(gtk::ResponseType::Accept);
        content.pack_start(&name_lbl, false, false, 0);
        content.pack_start(&name_e, false, false, 0);
        content.pack_start(&notes_lbl, false, false, 0);
        content.pack_start(&scrolled(&notes_tv), true, true, 0);
        dlg.show_all();

        let resp = dlg.run();
        let title = name_e.text().trim().to_string();
        let notes = notes_tv
            .buffer()
            .and_then(|b| b.text(&b.start_iter(), &b.end_iter(), false))
            .map(|s| s.to_string())
            .unwrap_or_default();
        dlg.hide();
        unsafe {
            dlg.destroy();
        }
        app.window.present();

        if resp == gtk::ResponseType::Accept && !title.is_empty() {
            let client = AsanaClient::from_settings(&cfg);
            let (tx, rx) = mpsc::channel::<Result<AsanaTask, String>>();
            thread::spawn(move || {
                let pg = if cfg.project_gid.is_empty() {
                    None
                } else {
                    Some(cfg.project_gid.as_str())
                };
                let _ = tx.send(client.create_task_in_section(
                    &cfg.workspace_gid,
                    pg,
                    target_section_gid.as_deref(),
                    &title,
                    &notes,
                ));
            });
            let app_rc = Rc::clone(app);
            glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                Ok(Ok(t)) => {
                    app_rc.set_status_notice(&format!("Created Asana task: {}", t.name));
                    app_rc
                        .panels
                        .integrations_panel
                        .load_asana_tasks_async(&app_rc);
                    glib::ControlFlow::Break
                }
                Ok(Err(e)) => {
                    app_rc.set_status_notice(&format!("Create Asana task failed: {e}"));
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            });
        }
    }

    fn create_git_branch(&self, app: &Rc<App>, branch: String) {
        let root = app.state.borrow().workspace_root.clone();
        let branch_bg = branch.clone();
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        thread::spawn(move || {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["checkout", "-b", &branch_bg])
                .output();
            let res = match out {
                Ok(o) if o.status.success() => Ok(()),
                Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(res);
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(Ok(())) => {
                app_rc.set_status_notice(&format!("Checked out new branch `{branch}`"));
                app_rc.refresh_tools();
                glib::ControlFlow::Break
            }
            Ok(Err(e)) => {
                app_rc.set_status_notice(&format!("git checkout -b failed: {e}"));
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    pub fn connect(&self, app: &Rc<App>) {
        // Provider switch
        {
            let app_rc = Rc::clone(app);
            self.tab_gitlab_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .switch_provider(&app_rc, ProviderTab::GitLab);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.tab_asana_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .switch_provider(&app_rc, ProviderTab::Asana);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.settings_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .show_settings_dialog(&app_rc);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.refresh_btn.connect_clicked(move |_| {
                app_rc.panels.integrations_panel.refresh_active(&app_rc);
            });
        }

        // GitLab sub-tabs
        for (btn, tab) in [
            (&self.gl_mrs_btn, GitLabSubTab::Mrs),
            (&self.gl_pipes_btn, GitLabSubTab::Pipelines),
            (&self.gl_issues_btn, GitLabSubTab::Issues),
            (&self.gl_ci_btn, GitLabSubTab::CiLint),
        ] {
            let app_rc = Rc::clone(app);
            btn.connect_clicked(move |_| {
                app_rc.panels.integrations_panel.switch_gl_tab(&app_rc, tab);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_state_combo
                .connect_changed(move |_| app_rc.panels.integrations_panel.refresh_active(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_scope_combo
                .connect_changed(move |_| app_rc.panels.integrations_panel.refresh_active(&app_rc));
        }

        // GitLab MR list + buttons + comment
        {
            let app_rc = Rc::clone(app);
            self.gl_mrs_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    if let Ok(iid) = r.widget_name().parse::<u64>() {
                        app_rc
                            .panels
                            .integrations_panel
                            .select_gitlab_mr(&app_rc, iid);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_mr_checkout_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                let Some(iid) = p.selected_mr_iid.get() else {
                    return;
                };
                let Some(branch) = p
                    .mrs
                    .borrow()
                    .iter()
                    .find(|r| r.mr.iid == iid)
                    .map(|r| r.mr.source_branch.clone())
                else {
                    return;
                };
                let root = app_rc.state.borrow().workspace_root.clone();
                let b_bg = branch.clone();
                let (tx, rx) = mpsc::channel::<Result<(), String>>();
                thread::spawn(move || {
                    let _ = Command::new("git")
                        .arg("-C")
                        .arg(&root)
                        .args(["fetch", "origin", &b_bg])
                        .output();
                    let out = Command::new("git")
                        .arg("-C")
                        .arg(&root)
                        .args(["checkout", &b_bg])
                        .output();
                    let res = match out {
                        Ok(o) if o.status.success() => Ok(()),
                        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx.send(res);
                });
                let app_c = Rc::clone(&app_rc);
                glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                    Ok(Ok(())) => {
                        app_c.set_status_notice(&format!("Checked out MR branch `{branch}`"));
                        app_c.refresh_tools();
                        glib::ControlFlow::Break
                    }
                    Ok(Err(e)) => {
                        app_c.set_status_notice(&format!("Checkout failed: {e}"));
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                });
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_mr_browser_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                if let Some(iid) = p.selected_mr_iid.get() {
                    if let Some(rec) = p.mrs.borrow().iter().find(|r| r.mr.iid == iid) {
                        open_url_in_browser(&rec.web_url);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_mr_review_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                let Some(iid) = p.selected_mr_iid.get() else {
                    return;
                };
                if let Some(rec) = p.mrs.borrow().iter().find(|r| r.mr.iid == iid).cloned() {
                    super::ai_review_dialog::show_mr_review_dialog(&app_rc, rec);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_mr_agent_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                let Some(iid) = p.selected_mr_iid.get() else {
                    return;
                };
                if let Some(rec) = p.mrs.borrow().iter().find(|r| r.mr.iid == iid).cloned() {
                    let title = format!("MR !{}: {}", rec.mr.iid, rec.mr.title);
                    let prompt = format!(
                        "Review/work on GitLab MR !{} (`{}` -> `{}`): {}. {}",
                        rec.mr.iid,
                        rec.mr.source_branch,
                        rec.mr.target_branch,
                        rec.mr.title,
                        rec.mr
                            .description
                            .lines()
                            .take(6)
                            .collect::<Vec<_>>()
                            .join(" ")
                    );
                    app_rc
                        .panels
                        .agents_panel
                        .prefill_task(&app_rc, &title, &prompt);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            let post_note = Rc::new(move || {
                let p = &app_rc.panels.integrations_panel;
                let Some(iid) = p.selected_mr_iid.get() else {
                    return;
                };
                let body = p.gl_mr_comment_entry.text().trim().to_string();
                if body.is_empty() {
                    return;
                }
                let client = GitLabClient::from_settings(&p.config.borrow().gitlab);
                let (tx, rx) = mpsc::channel::<Result<(), String>>();
                thread::spawn(move || {
                    let _ = tx.send(client.post_mr_note(iid, &body));
                });
                let app_c = Rc::clone(&app_rc);
                glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                    Ok(Ok(())) => {
                        app_c
                            .panels
                            .integrations_panel
                            .gl_mr_comment_entry
                            .set_text("");
                        app_c
                            .panels
                            .integrations_panel
                            .select_gitlab_mr(&app_c, iid);
                        glib::ControlFlow::Break
                    }
                    Ok(Err(e)) => {
                        app_c.set_status_notice(&format!("Post MR comment failed: {e}"));
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                });
            });
            {
                let f = Rc::clone(&post_note);
                self.gl_mr_comment_btn.connect_clicked(move |_| f());
            }
            {
                let f = Rc::clone(&post_note);
                self.gl_mr_comment_entry.connect_activate(move |_| f());
            }
        }

        // GitLab Pipelines & Jobs
        {
            let app_rc = Rc::clone(app);
            self.gl_pipes_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    if let Ok(pid) = r.widget_name().parse::<u64>() {
                        app_rc
                            .panels
                            .integrations_panel
                            .load_pipeline_jobs_async(&app_rc, pid);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_jobs_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    if let Ok(jid) = r.widget_name().parse::<u64>() {
                        app_rc
                            .panels
                            .integrations_panel
                            .load_job_trace_async(&app_rc, jid);
                    }
                }
            });
        }

        // GitLab Issues
        {
            let app_rc = Rc::clone(app);
            self.gl_issues_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    if let Ok(iid) = r.widget_name().parse::<u64>() {
                        app_rc.panels.integrations_panel.select_gitlab_issue(iid);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_issue_branch_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                if let Some(iid) = p.selected_issue_iid.get() {
                    if let Some(iss) = p.issues.borrow().iter().find(|i| i.iid == iid).cloned() {
                        let branch =
                            branch_name_from_task("issue", Some(&iid.to_string()), &iss.title);
                        p.create_git_branch(&app_rc, branch);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_issue_browser_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                if let Some(iid) = p.selected_issue_iid.get() {
                    if let Some(iss) = p.issues.borrow().iter().find(|i| i.iid == iid) {
                        open_url_in_browser(&iss.web_url);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.gl_issue_agent_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                if let Some(iid) = p.selected_issue_iid.get() {
                    if let Some(iss) = p.issues.borrow().iter().find(|i| i.iid == iid).cloned() {
                        let title = format!("Issue #{}: {}", iss.iid, iss.title);
                        let prompt = format!(
                            "Implement GitLab Issue #{}: {}. {}",
                            iss.iid,
                            iss.title,
                            iss.description
                                .lines()
                                .take(6)
                                .collect::<Vec<_>>()
                                .join(" ")
                        );
                        app_rc
                            .panels
                            .agents_panel
                            .prefill_task(&app_rc, &title, &prompt);
                    }
                }
            });
        }

        // GitLab CI lint jump-to-line
        {
            let app_rc = Rc::clone(app);
            self.gl_ci_list.connect_row_activated(move |_, row| {
                if let Ok(line) = row.widget_name().parse::<u32>() {
                    app_rc.open_file(".gitlab-ci.yml", Some(line));
                }
            });
        }

        // Asana toolbar & task actions
        {
            let app_rc = Rc::clone(app);
            self.as_scope_my_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                p.as_my_tasks_only.set(true);
                p.sync_asana_scope_buttons();
                p.load_asana_tasks_async(&app_rc);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_scope_proj_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                p.as_my_tasks_only.set(false);
                p.sync_asana_scope_buttons();
                p.load_asana_tasks_async(&app_rc);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_view_list_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .switch_asana_view(&app_rc, AsanaViewMode::List);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_view_board_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .switch_asana_view(&app_rc, AsanaViewMode::Board);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_completed_check.connect_toggled(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .load_asana_tasks_async(&app_rc);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_search_entry.connect_search_changed(move |_| {
                let p = &app_rc.panels.integrations_panel;
                p.rebuild_asana_tasks(&app_rc);
                p.rebuild_asana_board(&app_rc);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_new_task_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .integrations_panel
                    .show_new_asana_task_dialog(&app_rc, None);
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_tasks_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    let gid = r.widget_name().to_string();
                    if !gid.is_empty() {
                        app_rc
                            .panels
                            .integrations_panel
                            .select_asana_task(&app_rc, gid);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_task_toggle_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                let Some(gid) = p.selected_asana_gid.borrow().clone() else {
                    return;
                };
                let cur = p
                    .asana_tasks
                    .borrow()
                    .iter()
                    .find(|t| t.gid == gid)
                    .map(|t| t.completed)
                    .unwrap_or(false);
                p.toggle_asana_task_completed(&app_rc, gid.clone(), !cur);
                p.as_task_toggle_btn.set_label(&if !cur {
                    app_rc.t("as-completed")
                } else {
                    app_rc.t("as-mark-complete")
                });
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_task_branch_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                let Some(gid) = p.selected_asana_gid.borrow().clone() else {
                    return;
                };
                if let Some(t) = p
                    .asana_tasks
                    .borrow()
                    .iter()
                    .find(|x| x.gid == gid)
                    .cloned()
                {
                    let short_gid: String = t
                        .gid
                        .chars()
                        .rev()
                        .take(6)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    let branch = branch_name_from_task("feat", Some(&short_gid), &t.name);
                    p.create_git_branch(&app_rc, branch);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_task_browser_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                if let Some(gid) = p.selected_asana_gid.borrow().clone() {
                    if let Some(t) = p.asana_tasks.borrow().iter().find(|x| x.gid == gid) {
                        open_url_in_browser(&t.permalink_url);
                    }
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.as_task_agent_btn.connect_clicked(move |_| {
                let p = &app_rc.panels.integrations_panel;
                let Some(gid) = p.selected_asana_gid.borrow().clone() else {
                    return;
                };
                p.send_asana_task_to_agent(&app_rc, gid);
            });
        }
        {
            let app_rc = Rc::clone(app);
            let post_asana = Rc::new(move || {
                let p = &app_rc.panels.integrations_panel;
                let Some(gid) = p.selected_asana_gid.borrow().clone() else {
                    return;
                };
                let text = p.as_comment_entry.text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                let client = AsanaClient::from_settings(&p.config.borrow().asana);
                let gid_bg = gid.clone();
                let (tx, rx) = mpsc::channel::<Result<(), String>>();
                thread::spawn(move || {
                    let _ = tx.send(client.add_task_comment(&gid_bg, &text));
                });
                let app_c = Rc::clone(&app_rc);
                glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                    Ok(Ok(())) => {
                        app_c
                            .panels
                            .integrations_panel
                            .as_comment_entry
                            .set_text("");
                        app_c
                            .panels
                            .integrations_panel
                            .select_asana_task(&app_c, gid.clone());
                        glib::ControlFlow::Break
                    }
                    Ok(Err(e)) => {
                        app_c.set_status_notice(&format!("Asana comment failed: {e}"));
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                });
            });
            {
                let f = Rc::clone(&post_asana);
                self.as_comment_btn.connect_clicked(move |_| f());
            }
            {
                let f = Rc::clone(&post_asana);
                self.as_comment_entry.connect_activate(move |_| f());
            }
        }
    }
}

/// Formats a full, structured Markdown prompt for an AI agent from an Asana task.
fn format_asana_task_prompt(task: &AsanaTask) -> String {
    let mut out = String::new();
    out.push_str(&format!("Asana task: {}\n", task.name));
    if let Some(ref sec) = task.section_name {
        out.push_str(&format!("Column / Section: {sec}\n"));
    }
    if let Some(ref who) = task.assignee_name {
        out.push_str(&format!("Assignee: {who}\n"));
    }
    if let Some(ref due) = task.due_on {
        out.push_str(&format!("Due date: {due}\n"));
    }
    if !task.permalink_url.trim().is_empty() {
        out.push_str(&format!("Link: {}\n", task.permalink_url));
    }
    if !task.notes.trim().is_empty() {
        out.push_str("\nDescription:\n");
        out.push_str(task.notes.trim());
        out.push('\n');
    }
    if !task.subtasks.is_empty() {
        out.push_str("\nSubtasks:\n");
        for st in &task.subtasks {
            let mark = if st.completed { "x" } else { " " };
            out.push_str(&format!("- [{mark}] {}\n", st.name));
        }
    }
    out.push_str("\nPlease analyze the workspace and help implement/resolve this task.");
    out
}
