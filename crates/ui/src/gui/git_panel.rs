//! Full Git Tool Window (Bottom Dock):
//! - Sub-tab 1: **Log & Graph** (Folder-grouped Branches/Tags/Stashes tree | Filter bar + Cairo Commit Graph | Changed Files & Commit Details Inspector)
//! - Sub-tab 2: **Commit & Changes** (Staged / Unstaged / Untracked / Conflicts + interactive Hunk Diff + Commit / Amend / Commit & Push)
//! - Sub-tab 3: **Stashes** (Stash list + live diff preview + Apply / Pop / Branch / Drop)
//! - Top Quick Actions bar (Fetch, Pull, Push with ↑N badge, New Branch, Merge, Rebase, Stash, Remotes)
//! - Live Repo Operation Banner when Merging / Rebasing / Cherry-Picking / Reverting.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use glcode_vcs::{BranchDetail, CommitOptions, FileStatus, FileStatusKind, RepoOpState};
use gtk::prelude::*;

use super::assets::{icon_image, icon_surface};
use super::git_dialogs::{
    self, action_checkout, action_checkout_remote, action_cherry_pick, action_delete_branch,
    action_delete_tag, action_fetch, action_revert_commit, after_git_op, compare_refs, confirm_git,
    populate_diff_box, show_diff_dialog, show_git_error, show_history_dialog,
    show_interactive_rebase_dialog, show_merge_dialog, show_new_branch_dialog, show_new_tag_dialog,
    show_pull_dialog, show_push_dialog, show_rebase_dialog, show_remotes_dialog,
    show_rename_branch_dialog, show_reset_dialog, show_stash_dialog, status_badge_markup,
    BranchFolder, HunkActionMode,
};
use super::git_graph::{format_short_date, row_for_selection, GitGraphCanvas, GraphSelection};
use super::style::{add_class, set_class};
use super::App;
use crate::icons::IconId;

const BCOL_ICON: u32 = 0;
const BCOL_MARKUP: u32 = 1;
const BCOL_KIND: u32 = 2;
const BCOL_VALUE: u32 = 3;
const BCOL_SEARCH: u32 = 4;

thread_local! {
    static ACTIVE_GIT_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    sw.add(child);
    sw
}

fn clear_box(b: &gtk::Box) {
    for c in b.children() {
        b.remove(&c);
    }
}

fn clear_list(list: &gtk::ListBox) {
    for c in list.children() {
        list.remove(&c);
    }
}

fn make_ctx_menu() -> gtk::Menu {
    let m = gtk::Menu::new();
    add_class(&m, "glc-context-menu");
    m.set_reserve_toggle_size(false);
    m
}

fn ctx_item(label: &str, app: &Rc<App>, f: impl Fn(&Rc<App>) + 'static) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label(label);
    let app = Rc::clone(app);
    let f = Rc::new(f);
    item.connect_activate(move |_| {
        let app = Rc::clone(&app);
        let f = Rc::clone(&f);
        glib::idle_add_local_once(move || f(&app));
    });
    item
}

fn popup_menu(menu: gtk::Menu, ev: &gdk::EventButton) {
    menu.show_all();
    menu.popup_at_pointer(Some(ev));
    ACTIVE_GIT_MENU.with(|slot| *slot.borrow_mut() = Some(menu));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectedChange {
    repo_rel: String,
    staged: bool,
    is_untracked: bool,
    is_conflicted: bool,
}

pub(crate) struct GitPanel {
    pub root: gtk::Box,
    /// The Commit tool window's page: changes, the message and the diff of the selected file.
    pub commit_page: gtk::Paned,
    pub graph: Rc<GitGraphCanvas>,

    // Top sub-tabs & quick action bar
    tab_log_btn: gtk::Button,
    tab_commit_btn: gtk::Button,
    tab_commit_lbl: gtk::Label,
    tab_stash_btn: gtk::Button,
    tab_stash_lbl: gtk::Label,
    push_btn: gtk::Button,
    push_lbl: gtk::Label,
    pull_btn: gtk::Button,
    fetch_btn: gtk::Button,
    new_branch_btn: gtk::Button,
    merge_btn: gtk::Button,
    rebase_btn: gtk::Button,
    stash_btn: gtk::Button,
    remotes_btn: gtk::Button,
    stack: gtk::Stack,

    // Active multi-step operation banner (Merging / Rebasing / CherryPicking / Reverting)
    op_banner: gtk::Box,
    op_label: gtk::Label,
    op_continue_btn: gtk::Button,
    op_skip_btn: gtk::Button,
    op_abort_btn: gtk::Button,

    // Log tab: Left Branch Tree
    branch_search: gtk::Entry,
    branch_store: gtk::TreeStore,
    branch_tree: gtk::TreeView,
    branch_tree_built: Cell<bool>,
    dirty: Cell<bool>,

    // Log tab: Center Filter Bar
    filter_text: gtk::Entry,
    filter_author: gtk::ComboBoxText,
    filter_path: gtk::Entry,
    jump_head_btn: gtk::Button,
    first_parent_btn: gtk::ToggleButton,
    all_branches_btn: gtk::ToggleButton,
    filter_clear_btn: gtk::Button,
    filter_syncing: Cell<bool>,

    // Log tab: Right Inspector
    insp_files_title: gtk::Label,
    insp_files_list: gtk::ListBox,
    insp_details_box: gtk::Box,
    insp_active_hash: RefCell<Option<String>>,

    // Commit tab
    commit_stage_all_btn: gtk::Button,
    commit_unstage_all_btn: gtk::Button,
    commit_stash_btn: gtk::Button,
    commit_changes_box: gtk::Box,
    commit_amend_cb: gtk::CheckButton,
    commit_msg_view: gtk::TextView,
    commit_btn: gtk::Button,
    commit_push_btn: gtk::Button,
    commit_diff_title: gtk::Label,
    commit_diff_open_btn: gtk::Button,
    commit_diff_stage_btn: gtk::Button,
    commit_diff_rollback_btn: gtk::Button,
    commit_diff_box: gtk::Box,
    selected_change: RefCell<Option<SelectedChange>>,

    // Stashes tab
    stash_new_btn: gtk::Button,
    stash_list_box: gtk::ListBox,
    stash_preview_title: gtk::Label,
    stash_preview_box: gtk::Box,
    selected_stash: Cell<Option<usize>>,
}

impl GitPanel {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // ================================================================================
        // Top Sub-tab & Quick Action Toolbar
        // ================================================================================
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&bar, "glc-git-bar");
        bar.set_margin_start(8);
        bar.set_margin_end(8);
        bar.set_margin_top(4);
        bar.set_margin_bottom(4);

        let tab_log_btn = gtk::Button::with_label("Log & Graph");
        add_class(&tab_log_btn, "glc-scope");
        add_class(&tab_log_btn, "glc-active");

        let tab_commit_btn = gtk::Button::new();
        add_class(&tab_commit_btn, "glc-scope");
        let tab_commit_lbl = gtk::Label::new(Some("Commit"));
        tab_commit_btn.add(&tab_commit_lbl);

        let tab_stash_btn = gtk::Button::new();
        add_class(&tab_stash_btn, "glc-scope");
        let tab_stash_lbl = gtk::Label::new(Some("Stashes"));
        tab_stash_btn.add(&tab_stash_lbl);

        let mk_action_btn = |label: &str| {
            let b = gtk::Button::with_label(label);
            add_class(&b, "glc-outline");
            add_class(&b, "glc-small");
            b.set_can_focus(false);
            b
        };
        let fetch_btn = mk_action_btn("Fetch");
        let pull_btn = mk_action_btn("Pull");
        let push_btn = gtk::Button::new();
        add_class(&push_btn, "glc-outline");
        add_class(&push_btn, "glc-small");
        push_btn.set_can_focus(false);
        let push_lbl = gtk::Label::new(Some("Push"));
        push_btn.add(&push_lbl);
        let new_branch_btn = mk_action_btn("+ Branch");
        let merge_btn = mk_action_btn("Merge");
        let rebase_btn = mk_action_btn("Rebase");
        let stash_btn = mk_action_btn("Stash");
        let remotes_btn = mk_action_btn("Remotes");

        bar.pack_start(&tab_log_btn, false, false, 0);
        bar.pack_start(&tab_commit_btn, false, false, 0);
        bar.pack_start(&tab_stash_btn, false, false, 0);
        bar.pack_start(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            6,
        );
        bar.pack_start(&fetch_btn, false, false, 0);
        bar.pack_start(&pull_btn, false, false, 0);
        bar.pack_start(&push_btn, false, false, 0);
        bar.pack_start(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            4,
        );
        bar.pack_start(&new_branch_btn, false, false, 0);
        bar.pack_start(&merge_btn, false, false, 0);
        bar.pack_start(&rebase_btn, false, false, 0);
        bar.pack_start(&stash_btn, false, false, 0);
        bar.pack_end(&remotes_btn, false, false, 0);

        // Active multi-step operation banner (hidden when clean)
        let op_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        add_class(&op_banner, "glc-banner");
        op_banner.set_margin_start(8);
        op_banner.set_margin_end(8);
        op_banner.set_margin_bottom(4);
        op_banner.set_no_show_all(true);
        let op_label = gtk::Label::new(None);
        add_class(&op_label, "glc-bold");
        op_label.set_margin_start(8);
        op_label.set_margin_top(4);
        op_label.set_margin_bottom(4);
        let op_continue_btn = gtk::Button::with_label("Continue");
        add_class(&op_continue_btn, "suggested-action");
        add_class(&op_continue_btn, "glc-small");
        let op_skip_btn = gtk::Button::with_label("Skip");
        add_class(&op_skip_btn, "glc-outline");
        add_class(&op_skip_btn, "glc-small");
        let op_abort_btn = gtk::Button::with_label("Abort");
        add_class(&op_abort_btn, "destructive-action");
        add_class(&op_abort_btn, "glc-small");
        op_banner.pack_start(&op_label, true, true, 0);
        op_banner.pack_end(&op_abort_btn, false, false, 4);
        op_banner.pack_end(&op_skip_btn, false, false, 0);
        op_banner.pack_end(&op_continue_btn, false, false, 0);

        // ================================================================================
        // Tab 1: Log & Graph (3 panes: Branches Tree | Filter + Cairo Graph | Inspector)
        // ================================================================================
        let branch_search = gtk::Entry::new();
        branch_search.set_placeholder_text(Some("Filter branches…"));
        add_class(&branch_search, "glc-git-filter");
        branch_search.set_margin_start(6);
        branch_search.set_margin_end(6);
        branch_search.set_margin_top(4);
        branch_search.set_margin_bottom(4);

        let branch_store = gtk::TreeStore::new(&[
            cairo::Surface::static_type(),
            String::static_type(),
            String::static_type(),
            String::static_type(),
            String::static_type(),
        ]);
        let branch_tree = gtk::TreeView::with_model(&branch_store);
        branch_tree.set_headers_visible(false);
        branch_tree.set_enable_tree_lines(false);
        branch_tree.set_level_indentation(4);
        branch_tree.set_search_column(BCOL_SEARCH as i32);
        let bcol = gtk::TreeViewColumn::new();
        let bicon = gtk::CellRendererPixbuf::new();
        bicon.set_padding(2, 2);
        TreeViewColumnExt::pack_start(&bcol, &bicon, false);
        TreeViewColumnExt::add_attribute(&bcol, &bicon, "surface", BCOL_ICON as i32);
        let btext = gtk::CellRendererText::new();
        btext.set_padding(3, 2);
        btext.set_property("ellipsize", pango::EllipsizeMode::End);
        TreeViewColumnExt::pack_start(&bcol, &btext, true);
        TreeViewColumnExt::add_attribute(&bcol, &btext, "markup", BCOL_MARKUP as i32);
        branch_tree.append_column(&bcol);

        let branches_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        branches_box.pack_start(&branch_search, false, false, 0);
        branches_box.pack_start(&scrolled(&branch_tree), true, true, 0);

        // Center: filter bar + Cairo graph
        let filter_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        filter_bar.set_margin_start(6);
        filter_bar.set_margin_end(6);
        filter_bar.set_margin_top(4);
        filter_bar.set_margin_bottom(4);

        let filter_text = gtk::Entry::new();
        filter_text.set_placeholder_text(Some("Filter by message, hash…"));
        add_class(&filter_text, "glc-git-filter");
        filter_text.set_width_chars(22);

        let filter_author = gtk::ComboBoxText::new();
        filter_author.append(Some(""), "All authors");
        filter_author.set_active(Some(0));

        let filter_path = gtk::Entry::new();
        filter_path.set_placeholder_text(Some("Path…"));
        add_class(&filter_path, "glc-git-filter");
        filter_path.set_width_chars(14);

        let jump_head_btn = gtk::Button::with_label("◎ HEAD");
        add_class(&jump_head_btn, "glc-outline");
        add_class(&jump_head_btn, "glc-small");
        jump_head_btn.set_can_focus(false);

        let all_branches_btn = gtk::ToggleButton::with_label("All");
        add_class(&all_branches_btn, "glc-find-toggle");
        all_branches_btn.set_active(true);
        all_branches_btn.set_can_focus(false);

        let first_parent_btn = gtk::ToggleButton::with_label("1st");
        add_class(&first_parent_btn, "glc-find-toggle");
        first_parent_btn.set_can_focus(false);

        let filter_clear_btn = gtk::Button::with_label("✕");
        add_class(&filter_clear_btn, "glc-tiny");
        filter_clear_btn.set_can_focus(false);

        filter_bar.pack_start(&filter_text, true, true, 0);
        filter_bar.pack_start(&filter_author, false, false, 0);
        filter_bar.pack_start(&filter_path, false, false, 0);
        filter_bar.pack_start(&jump_head_btn, false, false, 0);
        filter_bar.pack_start(&all_branches_btn, false, false, 0);
        filter_bar.pack_start(&first_parent_btn, false, false, 0);
        filter_bar.pack_start(&filter_clear_btn, false, false, 0);

        let graph = GitGraphCanvas::new();
        let center_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        center_box.pack_start(&filter_bar, false, false, 0);
        center_box.pack_start(&graph.root, true, true, 0);

        // Right: Commit Inspector (Changed Files top + Commit Details bottom)
        let insp_files_title = gtk::Label::new(Some("CHANGED FILES"));
        add_class(&insp_files_title, "glc-section-title");
        insp_files_title.set_halign(gtk::Align::Start);
        insp_files_title.set_margin_start(10);
        insp_files_title.set_margin_top(6);
        insp_files_title.set_margin_bottom(4);
        let insp_files_list = gtk::ListBox::new();
        insp_files_list.set_selection_mode(gtk::SelectionMode::Single);
        let insp_top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        insp_top.pack_start(&insp_files_title, false, false, 0);
        insp_top.pack_start(&scrolled(&insp_files_list), true, true, 0);

        let insp_details_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        insp_details_box.set_margin_start(10);
        insp_details_box.set_margin_end(10);
        insp_details_box.set_margin_top(8);
        insp_details_box.set_margin_bottom(8);
        let insp_paned = gtk::Paned::new(gtk::Orientation::Vertical);
        insp_paned.pack1(&insp_top, true, false);
        insp_paned.pack2(&scrolled(&insp_details_box), true, false);
        insp_paned.set_position(155);

        let log_inner_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        log_inner_paned.pack1(&center_box, true, false);
        log_inner_paned.pack2(&insp_paned, false, false);
        log_inner_paned.set_position(680);

        let log_outer_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        log_outer_paned.pack1(&branches_box, false, false);
        log_outer_paned.pack2(&log_inner_paned, true, false);
        log_outer_paned.set_position(220);

        // ================================================================================
        // Tab 2: Commit & Changes (Left: Staged/Unstaged + Composer | Right: Live Hunk Diff)
        // ================================================================================
        let commit_left = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let commit_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        commit_bar.set_margin_start(8);
        commit_bar.set_margin_end(8);
        commit_bar.set_margin_top(4);
        let commit_stage_all_btn = mk_action_btn("Stage All");
        let commit_unstage_all_btn = mk_action_btn("Unstage All");
        let commit_stash_btn = mk_action_btn("Stash…");
        commit_bar.pack_start(&commit_stage_all_btn, false, false, 0);
        commit_bar.pack_start(&commit_unstage_all_btn, false, false, 0);
        commit_bar.pack_end(&commit_stash_btn, false, false, 0);

        let commit_changes_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let commit_composer = gtk::Box::new(gtk::Orientation::Vertical, 6);
        commit_composer.set_margin_start(8);
        commit_composer.set_margin_end(8);
        commit_composer.set_margin_bottom(8);
        let commit_amend_cb = gtk::CheckButton::with_label("Amend last commit");
        let commit_msg_view = gtk::TextView::new();
        commit_msg_view.set_wrap_mode(gtk::WrapMode::WordChar);
        commit_msg_view.set_left_margin(8);
        commit_msg_view.set_right_margin(8);
        commit_msg_view.set_top_margin(6);
        commit_msg_view.set_bottom_margin(6);
        let msg_frame = gtk::Frame::new(None);
        let msg_sw = scrolled(&commit_msg_view);
        msg_sw.set_min_content_height(72);
        msg_frame.add(&msg_sw);
        add_class(&msg_frame, "glc-sql-frame");

        let commit_btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let commit_btn = gtk::Button::with_label("Commit");
        add_class(&commit_btn, "glc-accent");
        let commit_push_btn = gtk::Button::with_label("Commit and Push…");
        add_class(&commit_push_btn, "glc-outline");
        commit_btn_row.pack_start(&commit_btn, true, true, 0);
        commit_btn_row.pack_start(&commit_push_btn, false, false, 0);

        commit_composer.pack_start(&commit_amend_cb, false, false, 0);
        commit_composer.pack_start(&msg_frame, false, false, 0);
        commit_composer.pack_start(&commit_btn_row, false, false, 0);

        commit_left.pack_start(&commit_bar, false, false, 0);
        commit_left.pack_start(&scrolled(&commit_changes_box), true, true, 0);
        commit_left.pack_start(&commit_composer, false, false, 0);

        let commit_right = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let diff_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        diff_hdr.set_margin_start(10);
        diff_hdr.set_margin_end(10);
        diff_hdr.set_margin_top(6);
        diff_hdr.set_margin_bottom(4);
        let commit_diff_title = gtk::Label::new(Some("Select a file to inspect diff"));
        add_class(&commit_diff_title, "glc-mono");
        add_class(&commit_diff_title, "glc-bold");
        commit_diff_title.set_halign(gtk::Align::Start);
        commit_diff_title.set_ellipsize(pango::EllipsizeMode::Middle);
        let commit_diff_open_btn = mk_action_btn("Open");
        let commit_diff_stage_btn = mk_action_btn("Stage");
        let commit_diff_rollback_btn = mk_action_btn("Rollback");
        diff_hdr.pack_start(&commit_diff_title, true, true, 0);
        diff_hdr.pack_end(&commit_diff_rollback_btn, false, false, 0);
        diff_hdr.pack_end(&commit_diff_stage_btn, false, false, 0);
        diff_hdr.pack_end(&commit_diff_open_btn, false, false, 0);

        let commit_diff_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        commit_right.pack_start(&diff_hdr, false, false, 0);
        commit_right.pack_start(&scrolled(&commit_diff_box), true, true, 0);

        let commit_page = gtk::Paned::new(gtk::Orientation::Horizontal);
        commit_page.pack1(&commit_left, false, false);
        commit_page.pack2(&commit_right, true, false);
        commit_page.set_position(370);

        // ================================================================================
        // Tab 3: Stashes
        // ================================================================================
        let stash_left = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let stash_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        stash_hdr.set_margin_start(8);
        stash_hdr.set_margin_end(8);
        stash_hdr.set_margin_top(4);
        let stash_new_btn = gtk::Button::with_label("+ Stash Changes…");
        add_class(&stash_new_btn, "glc-accent");
        add_class(&stash_new_btn, "glc-small");
        stash_hdr.pack_start(&stash_new_btn, false, false, 0);
        let stash_list_box = gtk::ListBox::new();
        stash_list_box.set_selection_mode(gtk::SelectionMode::Single);
        stash_left.pack_start(&stash_hdr, false, false, 0);
        stash_left.pack_start(&scrolled(&stash_list_box), true, true, 0);

        let stash_right = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let stash_preview_title = gtk::Label::new(None);
        add_class(&stash_preview_title, "glc-section-title");
        stash_preview_title.set_halign(gtk::Align::Start);
        stash_preview_title.set_margin_start(10);
        stash_preview_title.set_margin_top(6);
        let stash_preview_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        stash_right.pack_start(&stash_preview_title, false, false, 0);
        stash_right.pack_start(&scrolled(&stash_preview_box), true, true, 0);

        let stash_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        stash_paned.pack1(&stash_left, false, false);
        stash_paned.pack2(&stash_right, true, false);
        stash_paned.set_position(380);

        // ================================================================================
        // Assemble Stack
        // ================================================================================
        let stack = gtk::Stack::new();
        stack.add_named(&log_outer_paned, "log");
        stack.add_named(&stash_paned, "stash");
        stack.set_visible_child_name("log");

        root.pack_start(&bar, false, false, 0);
        root.pack_start(&op_banner, false, false, 0);
        root.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            0,
        );
        root.pack_start(&stack, true, true, 0);

        Self {
            root,
            commit_page,
            graph,
            tab_log_btn,
            tab_commit_btn,
            tab_commit_lbl,
            tab_stash_btn,
            tab_stash_lbl,
            push_btn,
            push_lbl,
            pull_btn,
            fetch_btn,
            new_branch_btn,
            merge_btn,
            rebase_btn,
            stash_btn,
            remotes_btn,
            stack,
            op_banner,
            op_label,
            op_continue_btn,
            op_skip_btn,
            op_abort_btn,
            branch_search,
            branch_store,
            branch_tree,
            branch_tree_built: Cell::new(false),
            dirty: Cell::new(true),
            filter_text,
            filter_author,
            filter_path,
            jump_head_btn,
            first_parent_btn,
            all_branches_btn,
            filter_clear_btn,
            filter_syncing: Cell::new(false),
            insp_files_title,
            insp_files_list,
            insp_details_box,
            insp_active_hash: RefCell::new(None),
            commit_stage_all_btn,
            commit_unstage_all_btn,
            commit_stash_btn,
            commit_changes_box,
            commit_amend_cb,
            commit_msg_view,
            commit_btn,
            commit_push_btn,
            commit_diff_title,
            commit_diff_open_btn,
            commit_diff_stage_btn,
            commit_diff_rollback_btn,
            commit_diff_box,
            selected_change: RefCell::new(None),
            stash_new_btn,
            stash_list_box,
            stash_preview_title,
            stash_preview_box,
            selected_stash: Cell::new(None),
        }
    }

    pub fn apply_labels(&self, app: &App) {
        let t = |k: &str| app.t(k);
        self.tab_log_btn.set_label(&t("git-tab-log"));
        self.fetch_btn.set_label(&t("git-fetch"));
        self.pull_btn.set_label(&t("git-pull").replace('…', ""));
        self.new_branch_btn
            .set_label(&format!("+ {}", t("git-branches")));
        self.merge_btn.set_label(&t("git-merge").replace('…', ""));
        self.rebase_btn.set_label(&t("git-rebase").replace('…', ""));
        self.stash_btn.set_label("Stash");
        self.remotes_btn
            .set_label(&t("git-manage-remotes").replace('…', ""));
        self.filter_text
            .set_placeholder_text(Some(&t("git-search-commits")));
        self.filter_path
            .set_placeholder_text(Some(&t("git-filter-path")));
        self.jump_head_btn
            .set_tooltip_text(Some(&t("git-jump-head")));
        self.all_branches_btn
            .set_tooltip_text(Some(&t("git-all-branches")));
        self.first_parent_btn
            .set_tooltip_text(Some(&t("git-first-parent")));
        self.filter_clear_btn
            .set_tooltip_text(Some(&t("git-filter-clear")));
        self.commit_stage_all_btn.set_label(&t("git-stage-all"));
        self.commit_unstage_all_btn.set_label(&t("git-unstage-all"));
        self.commit_amend_cb.set_label(&t("git-amend"));
        self.commit_btn.set_label(&t("git-commit"));
        self.commit_push_btn.set_label(&t("git-commit-and-push"));
        self.stash_new_btn
            .set_label(&format!("+ {}", t("git-stash-changes")));
        self.op_continue_btn.set_label(&t("git-continue"));
        self.op_skip_btn.set_label(&t("git-skip"));
        self.op_abort_btn.set_label(&t("git-abort"));
    }

    pub fn show_log_tab(&self, app: &Rc<App>) {
        self.switch_subtab("log");
        self.graph.refresh(app);
    }

    /// Opens the Commit tool window with the focus in the commit message.
    pub fn show_commit_tab(&self, app: &Rc<App>) {
        app.show_bottom(super::BottomTool::Commit, false);
        self.commit_msg_view.grab_focus();
    }

    pub fn show_stashes_tab(&self, app: &Rc<App>) {
        self.switch_subtab("stash");
        self.refresh_stashes_tab(app);
    }

    fn switch_subtab(&self, name: &str) {
        self.stack.set_visible_child_name(name);
        set_class(&self.tab_log_btn, "glc-active", name == "log");
        set_class(&self.tab_stash_btn, "glc-active", name == "stash");
    }

    pub fn reset_for_workspace(&self) {
        self.branch_tree_built.set(false);
        self.dirty.set(true);
        *self.insp_active_hash.borrow_mut() = None;
        *self.selected_change.borrow_mut() = None;
        self.selected_stash.set(None);
    }

    pub fn mark_dirty(&self) {
        self.dirty.set(true);
    }

    pub fn refresh_if_dirty(&self, app: &Rc<App>) {
        if self.dirty.get() {
            self.refresh(app);
        }
    }

    pub fn refresh(&self, app: &Rc<App>) {
        self.dirty.set(false);
        let (has_git, changes_n, stashes_n, ahead, behind, op_state, t_commit, t_stash, t_push) = {
            let wb = app.state.borrow();
            let (ah, bh) = wb
                .current_branch_detail()
                .map(|b| (b.ahead, b.behind))
                .unwrap_or((0, 0));
            (
                wb.git_repo.is_some(),
                wb.git_status.len(),
                wb.git_stashes.len(),
                ah,
                bh,
                wb.git_repo_state,
                wb.l10n.t("git-tab-commit"),
                wb.l10n.t("git-tab-stash"),
                wb.l10n.t("git-push").replace('…', ""),
            )
        };

        if changes_n > 0 {
            self.tab_commit_lbl
                .set_text(&format!("{t_commit} ({changes_n})"));
        } else {
            self.tab_commit_lbl.set_text(&t_commit);
        }
        if stashes_n > 0 {
            self.tab_stash_lbl
                .set_text(&format!("{t_stash} ({stashes_n})"));
        } else {
            self.tab_stash_lbl.set_text(&t_stash);
        }
        if ahead > 0 {
            self.push_lbl.set_text(&format!("{t_push} ↑{ahead}"));
        } else {
            self.push_lbl.set_text(&t_push);
        }
        let pull_base = app.t("git-pull").replace('…', "");
        if behind > 0 {
            self.pull_btn.set_label(&format!("{pull_base} ↓{behind}"));
        } else {
            self.pull_btn.set_label(&pull_base);
        }

        for btn in [
            &self.fetch_btn,
            &self.pull_btn,
            &self.push_btn,
            &self.new_branch_btn,
            &self.merge_btn,
            &self.rebase_btn,
            &self.stash_btn,
            &self.remotes_btn,
        ] {
            btn.set_sensitive(has_git);
        }

        // Operation state banner
        match op_state {
            RepoOpState::Clean => self.op_banner.hide(),
            state => {
                let key = match state {
                    RepoOpState::Merging => "git-state-merging",
                    RepoOpState::Rebasing => "git-state-rebasing",
                    RepoOpState::CherryPicking => "git-state-cherry-picking",
                    RepoOpState::Reverting => "git-state-reverting",
                    RepoOpState::Clean => "",
                };
                self.op_label.set_text(&format!("⚠  {}", app.t(key)));
                self.op_skip_btn.set_visible(state == RepoOpState::Rebasing);
                self.op_banner.show_all();
                self.op_skip_btn.set_visible(state == RepoOpState::Rebasing);
            }
        }

        self.refresh_author_combo(app);
        self.refresh_branch_tree(app);
        self.graph.refresh(app);
        self.refresh_inspector_for_selection(app, self.graph.selected());
        self.refresh_commit_tab(app);
        self.refresh_stashes_tab(app);
    }

    fn refresh_author_combo(&self, app: &App) {
        let (authors, cur_author) = {
            let wb = app.state.borrow();
            // Derive distinct authors directly from the already-loaded commit graph (0 subprocesses!).
            let mut set = std::collections::BTreeSet::new();
            for row in &wb.git_graph.rows {
                let a = row.author.trim();
                if !a.is_empty() {
                    set.insert(a.to_string());
                    if set.len() >= 40 {
                        break;
                    }
                }
            }
            (
                set.into_iter().collect::<Vec<_>>(),
                wb.git_log_filter.author.clone().unwrap_or_default(),
            )
        };
        self.filter_syncing.set(true);
        self.filter_author.remove_all();
        self.filter_author
            .append(Some(""), &format!("{}: All", app.t("git-filter-author")));
        for a in &authors {
            self.filter_author.append(Some(a), a);
        }
        if !cur_author.is_empty() && !self.filter_author.set_active_id(Some(&cur_author)) {
            self.filter_author.append(Some(&cur_author), &cur_author);
            self.filter_author.set_active_id(Some(&cur_author));
        } else if cur_author.is_empty() {
            self.filter_author.set_active(Some(0));
        }
        self.filter_syncing.set(false);
    }

    fn refresh_branch_tree(&self, app: &App) {
        let query = self.branch_search.text().trim().to_ascii_lowercase();
        let store = &self.branch_store;
        let tree = &self.branch_tree;
        let scale = tree.scale_factor();

        // Preserve expanded paths
        let mut expanded: HashSet<String> = HashSet::new();
        tree.map_expanded_rows(|_, path| {
            if let Some(it) = store.iter(path) {
                if let Ok(v) = store.value(&it, BCOL_VALUE as i32).get::<String>() {
                    expanded.insert(v);
                }
            }
        });
        let first_build = !self.branch_tree_built.replace(true);
        store.clear();

        let wb = app.state.borrow();
        let accent = wb.theme.ui.accent.clone();
        let muted = wb.theme.ui.text_muted.clone();
        let success = wb.theme.ui.success.clone();
        let warn = wb.theme.ui.warning.clone();

        let ico_branch = icon_surface(IconId::GitBranch, &accent, 14, scale);
        let ico_branch_muted = icon_surface(IconId::GitBranch, &muted, 14, scale);
        let ico_folder = icon_surface(IconId::Folder, &muted, 14, scale);
        let ico_cloud = icon_surface(IconId::Cloud, &muted, 14, scale);
        let ico_tag = icon_surface(IconId::GitTag, &warn, 14, scale);
        let ico_stash = icon_surface(IconId::GitStash, &muted, 14, scale);
        let ico_star = icon_surface(IconId::Star, &success, 14, scale);

        let cur_branch = wb.git_branch.clone().unwrap_or_else(|| "HEAD".into());
        let active_filter_branch = wb.git_log_filter.branch.clone();

        // Top shortcuts: All Branches + HEAD (Current Branch)
        let all_lbl = if active_filter_branch.is_none() && wb.git_log_filter.all_branches {
            format!("<b>{}</b>", esc(&wb.l10n.t("git-all-branches")))
        } else {
            esc(&wb.l10n.t("git-all-branches"))
        };
        store.insert_with_values(
            None,
            None,
            &[
                (BCOL_ICON, &ico_star),
                (BCOL_MARKUP, &all_lbl),
                (BCOL_KIND, &"all"),
                (BCOL_VALUE, &"__all__"),
                (BCOL_SEARCH, &"all branches"),
            ],
        );
        let head_lbl = format!(
            "<b>HEAD</b>  <span foreground='{accent}'>{}</span>",
            esc(&cur_branch)
        );
        store.insert_with_values(
            None,
            None,
            &[
                (BCOL_ICON, &ico_branch),
                (BCOL_MARKUP, &head_lbl),
                (BCOL_KIND, &"head"),
                (BCOL_VALUE, &cur_branch),
                (BCOL_SEARCH, &cur_branch),
            ],
        );

        let matches_q = |s: &str| query.is_empty() || s.to_ascii_lowercase().contains(&query);

        // Local branches (folder-grouped on `/`)
        let mut local_tree: BranchFolder<&BranchDetail> = BranchFolder::default();
        for b in wb
            .git_branches
            .iter()
            .filter(|b| !b.is_remote && matches_q(&b.name))
        {
            local_tree.insert(&b.name, b);
        }
        let local_root = store.insert_with_values(
            None,
            None,
            &[
                (BCOL_ICON, &ico_folder),
                (
                    BCOL_MARKUP,
                    &format!("<b>{}</b>", esc(&wb.l10n.t("git-local"))),
                ),
                (BCOL_KIND, &"group"),
                (BCOL_VALUE, &"__local__"),
                (BCOL_SEARCH, &"local"),
            ],
        );

        #[allow(clippy::too_many_arguments)]
        fn insert_branch_folder(
            store: &gtk::TreeStore,
            parent: &gtk::TreeIter,
            prefix: &str,
            folder: &BranchFolder<&BranchDetail>,
            kind: &str,
            ico_folder: &Option<cairo::Surface>,
            ico_branch: &Option<cairo::Surface>,
            ico_branch_muted: &Option<cairo::Surface>,
            accent: &str,
            muted: &str,
            success: &str,
            warn: &str,
            active_filter: Option<&str>,
        ) {
            for (fname, sub) in &folder.folders {
                let key = format!("{prefix}/{fname}");
                let iter = store.insert_with_values(
                    Some(parent),
                    None,
                    &[
                        (BCOL_ICON, ico_folder),
                        (BCOL_MARKUP, &esc(fname)),
                        (BCOL_KIND, &"folder"),
                        (BCOL_VALUE, &key),
                        (BCOL_SEARCH, fname),
                    ],
                );
                insert_branch_folder(
                    store,
                    &iter,
                    &key,
                    sub,
                    kind,
                    ico_folder,
                    ico_branch,
                    ico_branch_muted,
                    accent,
                    muted,
                    success,
                    warn,
                    active_filter,
                );
            }
            for (leaf_name, br) in &folder.leaves {
                let mut m = if br.is_current {
                    format!(
                        "<span foreground='{accent}' weight='bold'>● {}</span>",
                        esc(leaf_name)
                    )
                } else if active_filter == Some(br.name.as_str()) {
                    format!("<b>{}</b>", esc(leaf_name))
                } else {
                    esc(leaf_name)
                };
                if br.ahead > 0 {
                    m.push_str(&format!(
                        "  <span foreground='{success}' size='small'>↑{}</span>",
                        br.ahead
                    ));
                }
                if br.behind > 0 {
                    m.push_str(&format!(
                        "  <span foreground='{warn}' size='small'>↓{}</span>",
                        br.behind
                    ));
                }
                if active_filter == Some(br.name.as_str()) {
                    m.push_str(&format!(
                        "  <span foreground='{muted}' size='small'>[filtered]</span>"
                    ));
                }
                store.insert_with_values(
                    Some(parent),
                    None,
                    &[
                        (
                            BCOL_ICON,
                            if br.is_current {
                                ico_branch
                            } else {
                                ico_branch_muted
                            },
                        ),
                        (BCOL_MARKUP, &m),
                        (BCOL_KIND, &kind),
                        (BCOL_VALUE, &br.name),
                        (BCOL_SEARCH, &br.name),
                    ],
                );
            }
        }

        insert_branch_folder(
            store,
            &local_root,
            "local",
            &local_tree,
            "local_branch",
            &ico_folder,
            &ico_branch,
            &ico_branch_muted,
            &accent,
            &muted,
            &success,
            &warn,
            active_filter_branch.as_deref(),
        );

        // Remote branches (grouped by remote -> folder)
        let mut remote_tree: BranchFolder<&BranchDetail> = BranchFolder::default();
        for b in wb
            .git_branches
            .iter()
            .filter(|b| b.is_remote && matches_q(&b.name))
        {
            remote_tree.insert(&b.name, b);
        }
        if !remote_tree.folders.is_empty() || !remote_tree.leaves.is_empty() {
            let remote_root = store.insert_with_values(
                None,
                None,
                &[
                    (BCOL_ICON, &ico_cloud),
                    (
                        BCOL_MARKUP,
                        &format!("<b>{}</b>", esc(&wb.l10n.t("git-remote"))),
                    ),
                    (BCOL_KIND, &"group"),
                    (BCOL_VALUE, &"__remote__"),
                    (BCOL_SEARCH, &"remote"),
                ],
            );
            insert_branch_folder(
                store,
                &remote_root,
                "remote",
                &remote_tree,
                "remote_branch",
                &ico_folder,
                &ico_cloud,
                &ico_cloud,
                &accent,
                &muted,
                &success,
                &warn,
                active_filter_branch.as_deref(),
            );
        }

        // Tags
        let matching_tags: Vec<_> = wb.git_tags.iter().filter(|t| matches_q(&t.name)).collect();
        if !matching_tags.is_empty() {
            let tags_root = store.insert_with_values(
                None,
                None,
                &[
                    (BCOL_ICON, &ico_tag),
                    (
                        BCOL_MARKUP,
                        &format!(
                            "<b>{}</b>  <span foreground='{muted}' size='small'>{}</span>",
                            esc(&wb.l10n.t("git-tags")),
                            matching_tags.len()
                        ),
                    ),
                    (BCOL_KIND, &"group"),
                    (BCOL_VALUE, &"__tags__"),
                    (BCOL_SEARCH, &"tags"),
                ],
            );
            for t in matching_tags.iter().take(200) {
                store.insert_with_values(
                    Some(&tags_root),
                    None,
                    &[
                        (BCOL_ICON, &ico_tag),
                        (BCOL_MARKUP, &esc(&t.name)),
                        (BCOL_KIND, &"tag"),
                        (BCOL_VALUE, &t.name),
                        (BCOL_SEARCH, &t.name),
                    ],
                );
            }
        }

        // Stashes
        if !wb.git_stashes.is_empty() && query.is_empty() {
            let st_root = store.insert_with_values(
                None,
                None,
                &[
                    (BCOL_ICON, &ico_stash),
                    (
                        BCOL_MARKUP,
                        &format!(
                            "<b>{}</b>  <span foreground='{muted}' size='small'>{}</span>",
                            esc(&wb.l10n.t("git-tab-stash")),
                            wb.git_stashes.len()
                        ),
                    ),
                    (BCOL_KIND, &"group"),
                    (BCOL_VALUE, &"__stashes__"),
                    (BCOL_SEARCH, &"stashes"),
                ],
            );
            for s in &wb.git_stashes {
                store.insert_with_values(
                    Some(&st_root),
                    None,
                    &[
                        (BCOL_ICON, &ico_stash),
                        (
                            BCOL_MARKUP,
                            &esc(&format!("{}: {}", s.reference, s.message)),
                        ),
                        (BCOL_KIND, &"stash"),
                        (BCOL_VALUE, &s.index.to_string()),
                        (BCOL_SEARCH, &s.message),
                    ],
                );
            }
        }
        drop(wb);

        // Restore expansion state (first build: expand Local & first level)
        if !query.is_empty() {
            tree.expand_all();
        } else {
            store.foreach(|model, path, iter| {
                let key = model
                    .value(iter, BCOL_VALUE as i32)
                    .get::<String>()
                    .unwrap_or_default();
                if expanded.contains(&key) || (first_build && key == "__local__") {
                    tree.expand_row(path, false);
                }
                false
            });
        }
    }

    fn refresh_inspector_for_selection(&self, app: &Rc<App>, sel: Option<GraphSelection>) {
        clear_list(&self.insp_files_list);
        clear_box(&self.insp_details_box);

        let Some(sel) = sel else {
            *self.insp_active_hash.borrow_mut() = None;
            self.insp_files_title
                .set_text(&app.t("git-changed-files").to_uppercase());
            let empty = gtk::Label::new(Some(&app.t("git-select-commit")));
            add_class(&empty, "glc-muted");
            empty.set_line_wrap(true);
            empty.set_margin_top(16);
            self.insp_details_box.pack_start(&empty, false, false, 0);
            self.insp_details_box.show_all();
            return;
        };

        if sel == GraphSelection::WorkingTree {
            *self.insp_active_hash.borrow_mut() = None;
            let (status, theme) = {
                let wb = app.state.borrow();
                (wb.git_status.clone(), wb.theme.clone())
            };
            self.insp_files_title.set_text(&format!(
                "{} ({})",
                app.t("git-working-tree").to_uppercase(),
                status.len()
            ));
            for st in status.iter().take(300) {
                let kind = st
                    .worktree_status
                    .or(st.index_status)
                    .unwrap_or(FileStatusKind::Untracked);
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&format!("wt:{}", st.path));
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                h.set_margin_start(8);
                h.set_margin_end(8);
                h.set_margin_top(3);
                h.set_margin_bottom(3);
                let b = gtk::Label::new(None);
                b.set_markup(&status_badge_markup(kind, &theme));
                add_class(&b, "glc-mono");
                let p = gtk::Label::new(Some(&st.path));
                p.set_halign(gtk::Align::Start);
                p.set_ellipsize(pango::EllipsizeMode::Middle);
                h.pack_start(&b, false, false, 0);
                h.pack_start(&p, true, true, 0);
                row.add(&h);
                self.insp_files_list.add(&row);
            }
            self.insp_files_list.show_all();

            let open_commit = gtk::Button::with_label(&format!("{} →", app.t("git-tab-commit")));
            add_class(&open_commit, "glc-accent");
            {
                let app = Rc::clone(app);
                open_commit.connect_clicked(move |_| {
                    app.panels.git_panel.show_commit_tab(&app);
                });
            }
            self.insp_details_box
                .pack_start(&open_commit, false, false, 4);
            self.insp_details_box.show_all();
            return;
        }

        let (row_opt, repo, theme) = {
            let wb = app.state.borrow();
            (
                row_for_selection(&wb.git_graph, &sel).cloned(),
                wb.git_repo.clone(),
                wb.theme.clone(),
            )
        };
        let (Some(grow), Some(repo)) = (row_opt, repo) else {
            return;
        };
        *self.insp_active_hash.borrow_mut() = Some(grow.hash.clone());

        let detail = repo.commit_details(&grow.hash).ok();
        let files = detail.as_ref().map(|d| d.files.clone()).unwrap_or_default();

        self.insp_files_title.set_text(&format!(
            "{} ({})",
            app.t("git-changed-files").to_uppercase(),
            files.len()
        ));

        for f in files.iter().take(400) {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&format!("commit:{}:{}", grow.hash, f.path));
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            h.set_margin_start(8);
            h.set_margin_end(8);
            h.set_margin_top(3);
            h.set_margin_bottom(3);
            let badge = gtk::Label::new(None);
            badge.set_markup(&status_badge_markup(f.status, &theme));
            add_class(&badge, "glc-mono");
            let (dir, name) = match f.path.rsplit_once('/') {
                Some((d, n)) => (d, n),
                None => ("", f.path.as_str()),
            };
            let nlbl = gtk::Label::new(Some(name));
            nlbl.set_halign(gtk::Align::Start);
            let dlbl = gtk::Label::new(Some(dir));
            add_class(&dlbl, "glc-muted");
            add_class(&dlbl, "glc-small");
            dlbl.set_halign(gtk::Align::Start);
            dlbl.set_ellipsize(pango::EllipsizeMode::Middle);
            h.pack_start(&badge, false, false, 0);
            h.pack_start(&nlbl, false, false, 0);
            h.pack_start(&dlbl, true, true, 0);
            if let (Some(a), Some(d)) = (f.additions, f.deletions) {
                let stats = gtk::Label::new(None);
                stats.set_markup(&format!(
                    "<span foreground='{}'>+{a}</span> <span foreground='{}'>-{d}</span>",
                    theme.ui.git_added, theme.ui.git_deleted
                ));
                add_class(&stats, "glc-mono");
                add_class(&stats, "glc-small");
                h.pack_end(&stats, false, false, 0);
            }
            row.add(&h);
            self.insp_files_list.add(&row);
        }
        self.insp_files_list.show_all();

        // Quick action strip right inside Commit Details!
        let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let mk_qbtn = |lbl: &str| {
            let b = gtk::Button::with_label(lbl);
            add_class(&b, "glc-outline");
            add_class(&b, "glc-small");
            b.set_can_focus(false);
            b
        };
        let b_co = mk_qbtn("Checkout");
        let b_br = mk_qbtn("+ Branch");
        let b_cp = mk_qbtn("Cherry-Pick");
        let b_rv = mk_qbtn("Revert");
        let b_rs = mk_qbtn("Reset…");
        let b_df = mk_qbtn("Diff");
        let b_ai = mk_qbtn(&app.t("rev-btn"));
        add_class(&b_ai, "glc-primary");
        {
            let a = Rc::clone(app);
            let h = grow.hash.clone();
            let s = grow.short_hash.clone();
            let subj = grow.subject.clone();
            b_ai.connect_clicked(move |_| {
                super::ai_review_dialog::show_commit_review_dialog(
                    &a,
                    h.clone(),
                    s.clone(),
                    subj.clone(),
                );
            });
        }
        {
            let a = Rc::clone(app);
            let h = grow.hash.clone();
            b_co.connect_clicked(move |_| action_checkout(&a, &h));
        }
        {
            let a = Rc::clone(app);
            let h = grow.short_hash.clone();
            b_br.connect_clicked(move |_| show_new_branch_dialog(&a, Some(&h)));
        }
        {
            let a = Rc::clone(app);
            let h = grow.hash.clone();
            b_cp.connect_clicked(move |_| action_cherry_pick(&a, &h));
        }
        {
            let a = Rc::clone(app);
            let h = grow.hash.clone();
            b_rv.connect_clicked(move |_| action_revert_commit(&a, &h));
        }
        {
            let a = Rc::clone(app);
            let h = grow.short_hash.clone();
            b_rs.connect_clicked(move |_| show_reset_dialog(&a, &h));
        }
        {
            let a = Rc::clone(app);
            let h = grow.hash.clone();
            let s = grow.short_hash.clone();
            let fl = files.clone();
            let rp = repo.clone();
            b_df.connect_clicked(move |_| {
                let rp = rp.clone();
                let hc = h.clone();
                show_diff_dialog(
                    &a,
                    &format!("Commit {s}"),
                    fl.clone(),
                    move |p| rp.commit_file_diff(&hc, p).unwrap_or_default(),
                    Some(h.clone()),
                );
            });
        }
        for b in [&b_co, &b_br, &b_cp, &b_rv, &b_rs, &b_df, &b_ai] {
            act_row.pack_start(b, false, false, 0);
        }
        let act_sw = scrolled(&act_row);
        act_sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        self.insp_details_box.pack_start(&act_sw, false, false, 0);

        // Explicit Merge Flow summary card if this is a merge commit!
        if let Some(ref mi) = grow.merge_info {
            let mbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            add_class(&mbox, "glc-git-merge-card");
            let mlbl = gtk::Label::new(None);
            mlbl.set_markup(&format!(
                "<b>⑂ {} → {}</b>  <span foreground='{}'>({} commits)</span>",
                esc(&mi.source_label),
                esc(&mi.target_label),
                theme.ui.text_muted,
                mi.merged_commit_count
            ));
            mlbl.set_halign(gtk::Align::Start);
            mlbl.set_ellipsize(pango::EllipsizeMode::End);
            mbox.pack_start(&mlbl, true, true, 0);
            self.insp_details_box.pack_start(&mbox, false, false, 0);
        }

        // Subject & full body
        let subj = gtk::Label::new(Some(&grow.subject));
        add_class(&subj, "glc-bold");
        subj.set_halign(gtk::Align::Start);
        subj.set_line_wrap(true);
        subj.set_selectable(true);
        self.insp_details_box.pack_start(&subj, false, false, 0);

        if let Some(body) = detail
            .as_ref()
            .map(|d| d.body.as_str())
            .filter(|b| !b.is_empty())
        {
            let blbl = gtk::Label::new(Some(body));
            blbl.set_halign(gtk::Align::Start);
            blbl.set_line_wrap(true);
            blbl.set_selectable(true);
            add_class(&blbl, "glc-muted");
            self.insp_details_box.pack_start(&blbl, false, false, 0);
        }

        // Metadata: Hash + Copy, Author, Branch, Date
        let sha_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sha_lbl = gtk::Label::new(Some(&grow.hash));
        add_class(&sha_lbl, "glc-mono");
        add_class(&sha_lbl, "glc-small");
        add_class(&sha_lbl, "glc-muted");
        sha_lbl.set_ellipsize(pango::EllipsizeMode::End);
        sha_lbl.set_halign(gtk::Align::Start);
        sha_lbl.set_selectable(true);
        let copy_btn = gtk::Button::with_label("Copy");
        add_class(&copy_btn, "glc-tiny");
        {
            let h = grow.hash.clone();
            let a = Rc::clone(app);
            copy_btn.connect_clicked(move |_| {
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&h);
                a.state.borrow_mut().status_message = format!("Copied SHA: {h}");
                a.refresh_status();
            });
        }
        sha_row.pack_start(&sha_lbl, true, true, 0);
        sha_row.pack_end(&copy_btn, false, false, 0);
        self.insp_details_box.pack_start(&sha_row, false, false, 0);

        let meta_txt = format!(
            "{} <{}>  ·  {}",
            grow.author,
            grow.author_email,
            format_short_date(&grow.date)
        );
        let meta = gtk::Label::new(Some(&meta_txt));
        add_class(&meta, "glc-muted");
        add_class(&meta, "glc-small");
        meta.set_halign(gtk::Align::Start);
        meta.set_line_wrap(true);
        meta.set_selectable(true);
        self.insp_details_box.pack_start(&meta, false, false, 0);

        if let Some(ref br) = grow.branch_hint {
            let br_lbl = gtk::Label::new(None);
            br_lbl.set_markup(&format!(
                "<span foreground='{}'>Branch:</span>  <b>{}</b>",
                theme.ui.text_muted,
                esc(br)
            ));
            br_lbl.set_halign(gtk::Align::Start);
            add_class(&br_lbl, "glc-small");
            self.insp_details_box.pack_start(&br_lbl, false, false, 0);
        }

        // Clickable Parent Chips (1-click navigation along the DAG!)
        if !grow.parents.is_empty() {
            let prow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let plbl = gtk::Label::new(Some(&format!("{}:", app.t("git-parents"))));
            add_class(&plbl, "glc-muted");
            add_class(&plbl, "glc-small");
            prow.pack_start(&plbl, false, false, 0);
            for (idx, p) in grow.parents.iter().enumerate() {
                let short: String = p.chars().take(7).collect();
                let label = if grow.is_merge && idx == 0 {
                    format!("target {short}")
                } else if grow.is_merge && idx == 1 {
                    format!("merged {short}")
                } else {
                    short
                };
                let pbtn = gtk::Button::with_label(&label);
                add_class(&pbtn, "glc-outline");
                add_class(&pbtn, "glc-mono");
                add_class(&pbtn, "glc-small");
                let a = Rc::clone(app);
                let ph = p.clone();
                pbtn.connect_clicked(move |_| {
                    a.panels.git_panel.graph.jump_to_hash(&a, &ph);
                });
                prow.pack_start(&pbtn, false, false, 0);
            }
            self.insp_details_box.pack_start(&prow, false, false, 0);
        }

        self.insp_details_box.show_all();
    }

    // ------------------------------------------------------------------------------------
    // Tab 2: Commit & Changes
    // ------------------------------------------------------------------------------------

    pub(crate) fn refresh_commit_tab(&self, app: &Rc<App>) {
        clear_box(&self.commit_changes_box);
        let (status, theme, has_git) = {
            let wb = app.state.borrow();
            (
                wb.git_status.clone(),
                wb.theme.clone(),
                wb.git_repo.is_some(),
            )
        };
        if !has_git {
            let l = gtk::Label::new(Some(&app.t("ui-not-git")));
            add_class(&l, "glc-muted");
            l.set_margin_top(20);
            self.commit_changes_box.pack_start(&l, false, false, 0);
            self.commit_changes_box.show_all();
            return;
        }

        let conflicts: Vec<&FileStatus> = status.iter().filter(|s| s.is_conflicted).collect();
        let staged: Vec<&FileStatus> = status
            .iter()
            .filter(|s| s.is_staged && !s.is_conflicted)
            .collect();
        let unstaged: Vec<&FileStatus> = status
            .iter()
            .filter(|s| s.is_unstaged && !s.is_conflicted && !s.is_untracked)
            .collect();
        let untracked: Vec<&FileStatus> = status.iter().filter(|s| s.is_untracked).collect();

        if status.is_empty() {
            let l = gtk::Label::new(Some(&app.t("ui-no-changes")));
            add_class(&l, "glc-muted");
            l.set_margin_top(24);
            self.commit_changes_box.pack_start(&l, false, false, 0);
            self.commit_changes_box.show_all();
            self.refresh_commit_diff_pane(app);
            return;
        }

        let add_section = |title: &str,
                           items: &[&FileStatus],
                           is_staged: bool,
                           is_untracked: bool,
                           is_conflict: bool| {
            if items.is_empty() {
                return;
            }
            let sh = gtk::Label::new(Some(&format!("{} ({})", title.to_uppercase(), items.len())));
            add_class(&sh, "glc-section-title");
            sh.set_halign(gtk::Align::Start);
            sh.set_margin_start(10);
            sh.set_margin_top(8);
            sh.set_margin_bottom(2);
            self.commit_changes_box.pack_start(&sh, false, false, 0);

            for st in items.iter().take(400) {
                let kind = if is_conflict {
                    FileStatusKind::Conflicted
                } else if is_untracked {
                    FileStatusKind::Untracked
                } else if is_staged {
                    st.index_status.unwrap_or(FileStatusKind::Modified)
                } else {
                    st.worktree_status.unwrap_or(FileStatusKind::Modified)
                };

                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.set_margin_start(8);
                row.set_margin_end(8);
                row.set_margin_top(2);
                row.set_margin_bottom(2);

                let sel_btn = gtk::Button::new();
                sel_btn.set_relief(gtk::ReliefStyle::None);
                let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let badge = gtk::Label::new(None);
                badge.set_markup(&status_badge_markup(kind, &theme));
                add_class(&badge, "glc-mono");
                let (dir, name) = match st.path.rsplit_once('/') {
                    Some((d, n)) => (d, n),
                    None => ("", st.path.as_str()),
                };
                let nlbl = gtk::Label::new(Some(name));
                nlbl.set_halign(gtk::Align::Start);
                let dlbl = gtk::Label::new(Some(dir));
                add_class(&dlbl, "glc-muted");
                add_class(&dlbl, "glc-small");
                dlbl.set_halign(gtk::Align::Start);
                dlbl.set_ellipsize(pango::EllipsizeMode::Middle);
                inner.pack_start(&badge, false, false, 0);
                inner.pack_start(&nlbl, false, false, 0);
                inner.pack_start(&dlbl, true, true, 0);
                sel_btn.add(&inner);

                let active = self.selected_change.borrow().as_ref().is_some_and(|c| {
                    c.repo_rel == st.path && c.staged == is_staged && c.is_untracked == is_untracked
                });
                if active {
                    add_class(&sel_btn, "glc-active");
                }
                {
                    let app = Rc::clone(app);
                    let sc = SelectedChange {
                        repo_rel: st.path.clone(),
                        staged: is_staged,
                        is_untracked,
                        is_conflicted: is_conflict,
                    };
                    sel_btn.connect_clicked(move |_| {
                        *app.panels.git_panel.selected_change.borrow_mut() = Some(sc.clone());
                        app.panels.git_panel.refresh_commit_tab(&app);
                    });
                }

                row.pack_start(&sel_btn, true, true, 0);

                if is_conflict {
                    let res_btn = gtk::Button::with_label("Resolve…");
                    add_class(&res_btn, "destructive-action");
                    add_class(&res_btn, "glc-small");
                    let a = Rc::clone(app);
                    let p = st.path.clone();
                    res_btn.connect_clicked(move |_| {
                        git_dialogs::show_conflict_resolver_dialog(&a, &p)
                    });
                    row.pack_end(&res_btn, false, false, 0);
                } else if is_staged {
                    let un_btn = gtk::Button::with_label("−");
                    add_class(&un_btn, "glc-tiny");
                    un_btn.set_tooltip_text(Some(&app.t("git-unstage")));
                    let a = Rc::clone(app);
                    let p = st.path.clone();
                    un_btn.connect_clicked(move |_| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            match repo.unstage_file(&p) {
                                Ok(()) => after_git_op(&a, format!("Unstaged {p}")),
                                Err(e) => show_git_error(&a, "Unstage", &e.to_string()),
                            }
                        }
                    });
                    row.pack_end(&un_btn, false, false, 0);
                } else {
                    let rb_btn = gtk::Button::with_label("↺");
                    add_class(&rb_btn, "glc-tiny");
                    rb_btn.set_tooltip_text(Some(&app.t("fs-rollback")));
                    {
                        let a = Rc::clone(app);
                        let p = st.path.clone();
                        rb_btn.connect_clicked(move |_| {
                            let detail = if is_untracked {
                                "Deletes this untracked file from disk."
                            } else {
                                "Discards local uncommitted changes in this file."
                            };
                            if !confirm_git(
                                &a,
                                &format!("Discard changes in '{p}'?"),
                                detail,
                                &a.t("fs-rollback"),
                                true,
                            ) {
                                return;
                            }
                            let repo = a.state.borrow().git_repo.clone();
                            if let Some(repo) = repo {
                                match repo.discard_file(&p, is_untracked) {
                                    Ok(()) => after_git_op(&a, format!("Discarded changes in {p}")),
                                    Err(e) => show_git_error(&a, "Rollback", &e.to_string()),
                                }
                            }
                        });
                    }
                    let st_btn = gtk::Button::with_label("+");
                    add_class(&st_btn, "glc-tiny");
                    st_btn.set_tooltip_text(Some(&app.t("git-stage")));
                    {
                        let a = Rc::clone(app);
                        let p = st.path.clone();
                        st_btn.connect_clicked(move |_| {
                            let repo = a.state.borrow().git_repo.clone();
                            if let Some(repo) = repo {
                                match repo.stage_file(&p) {
                                    Ok(()) => after_git_op(&a, format!("Staged {p}")),
                                    Err(e) => show_git_error(&a, "Stage", &e.to_string()),
                                }
                            }
                        });
                    }
                    row.pack_end(&rb_btn, false, false, 0);
                    row.pack_end(&st_btn, false, false, 0);
                }

                self.commit_changes_box.pack_start(&row, false, false, 0);
            }
        };

        add_section(&app.t("git-conflicted"), &conflicts, false, false, true);
        add_section(&app.t("git-staged"), &staged, true, false, false);
        add_section(&app.t("git-unstaged"), &unstaged, false, false, false);
        add_section(&app.t("git-untracked"), &untracked, false, true, false);

        // Auto-select first available change if nothing selected or selected item disappeared / changed bucket
        let still_exists = self.selected_change.borrow().as_ref().is_some_and(|sc| {
            status.iter().any(|s| {
                s.path == sc.repo_rel
                    && s.is_conflicted == sc.is_conflicted
                    && if sc.is_conflicted {
                        true
                    } else if sc.is_untracked {
                        s.is_untracked
                    } else if sc.staged {
                        s.is_staged
                    } else {
                        s.is_unstaged && !s.is_untracked
                    }
            })
        });
        if !still_exists {
            let first = conflicts
                .first()
                .map(|s| SelectedChange {
                    repo_rel: s.path.clone(),
                    staged: false,
                    is_untracked: false,
                    is_conflicted: true,
                })
                .or_else(|| {
                    staged.first().map(|s| SelectedChange {
                        repo_rel: s.path.clone(),
                        staged: true,
                        is_untracked: false,
                        is_conflicted: false,
                    })
                })
                .or_else(|| {
                    unstaged.first().map(|s| SelectedChange {
                        repo_rel: s.path.clone(),
                        staged: false,
                        is_untracked: false,
                        is_conflicted: false,
                    })
                })
                .or_else(|| {
                    untracked.first().map(|s| SelectedChange {
                        repo_rel: s.path.clone(),
                        staged: false,
                        is_untracked: true,
                        is_conflicted: false,
                    })
                });
            *self.selected_change.borrow_mut() = first;
        }

        self.commit_changes_box.show_all();
        self.refresh_commit_diff_pane(app);
    }

    fn refresh_commit_diff_pane(&self, app: &Rc<App>) {
        let sel = self.selected_change.borrow().clone();
        let Some(sc) = sel else {
            self.commit_diff_title.set_text(&app.t("ui-no-changes"));
            self.commit_diff_open_btn.set_sensitive(false);
            self.commit_diff_stage_btn.set_sensitive(false);
            self.commit_diff_rollback_btn.set_sensitive(false);
            clear_box(&self.commit_diff_box);
            return;
        };

        let tag = if sc.is_conflicted {
            "[CONFLICT]"
        } else if sc.staged {
            "[STAGED]"
        } else if sc.is_untracked {
            "[UNTRACKED]"
        } else {
            "[UNSTAGED]"
        };
        self.commit_diff_title
            .set_text(&format!("{tag}  {}", sc.repo_rel));
        self.commit_diff_open_btn.set_sensitive(true);
        self.commit_diff_stage_btn.set_sensitive(true);
        self.commit_diff_stage_btn.set_label(&if sc.is_conflicted {
            "Resolve…".into()
        } else if sc.staged {
            app.t("git-unstage")
        } else {
            app.t("git-stage")
        });
        self.commit_diff_rollback_btn.set_sensitive(!sc.staged);

        let repo = app.state.borrow().git_repo.clone();
        let Some(repo) = repo else { return };

        if sc.is_untracked {
            let content = std::fs::read_to_string(repo.root().join(&sc.repo_rel))
                .unwrap_or_else(|_| "(binary or unreadable file)".into());
            let synthetic = format!(
                "diff --git a/{0} b/{0}\n--- /dev/null\n+++ b/{0}\n@@ -0,0 +1,{1} @@\n{2}\n",
                sc.repo_rel,
                content.lines().count().max(1),
                content
                    .lines()
                    .take(400)
                    .map(|l| format!("+{l}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            populate_diff_box(
                app,
                &self.commit_diff_box,
                &synthetic,
                Some(&sc.repo_rel),
                HunkActionMode::ReadOnly,
                None,
            );
            return;
        }

        let patch = repo.diff_file(&sc.repo_rel, sc.staged).unwrap_or_default();
        let mode = if sc.is_conflicted {
            HunkActionMode::ReadOnly
        } else if sc.staged {
            HunkActionMode::Staged
        } else {
            HunkActionMode::Unstaged
        };
        let app_cb = Rc::clone(app);
        populate_diff_box(
            app,
            &self.commit_diff_box,
            &patch,
            Some(&sc.repo_rel),
            mode,
            Some(Rc::new(move || {
                app_cb.panels.git_panel.refresh_commit_tab(&app_cb);
            })),
        );
    }

    fn execute_commit(&self, app: &Rc<App>, and_push: bool) {
        let Some(buf) = self.commit_msg_view.buffer() else {
            return;
        };
        let msg = buf
            .text(&buf.start_iter(), &buf.end_iter(), false)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if msg.is_empty() {
            show_git_error(app, &app.t("git-commit"), "Commit message cannot be empty.");
            return;
        }
        let amend = self.commit_amend_cb.is_active();
        let (repo, has_staged, has_any) = {
            let wb = app.state.borrow();
            (
                wb.git_repo.clone(),
                wb.git_status.iter().any(|s| s.is_staged),
                !wb.git_status.is_empty(),
            )
        };
        let Some(repo) = repo else { return };

        // Convenience: if nothing is staged yet (and not amending) but there are unstaged files, offer to stage all!
        if !has_staged && !amend && has_any {
            if confirm_git(
                app,
                "No staged changes. Stage all modified & untracked files and commit?",
                "",
                "Stage All & Commit",
                false,
            ) {
                if let Err(e) = repo.stage_all() {
                    show_git_error(app, "Stage All", &e.to_string());
                    return;
                }
            } else {
                return;
            }
        }

        let mut opts = CommitOptions::new(msg);
        opts.amend = amend;
        match repo.commit(&opts) {
            Ok(hash) => {
                buf.set_text("");
                self.commit_amend_cb.set_active(false);
                let short: String = hash.chars().take(7).collect();
                after_git_op(app, format!("Committed {short}"));
                if and_push {
                    show_push_dialog(app);
                }
            }
            Err(e) => show_git_error(app, &app.t("git-commit"), &e.to_string()),
        }
    }

    // ------------------------------------------------------------------------------------
    // Tab 3: Stashes
    // ------------------------------------------------------------------------------------

    fn refresh_stashes_tab(&self, app: &Rc<App>) {
        clear_list(&self.stash_list_box);
        clear_box(&self.stash_preview_box);
        let stashes = app.state.borrow().git_stashes.clone();
        if stashes.is_empty() {
            self.stash_preview_title.set_text("");
            let l = gtk::Label::new(Some(&app.t("git-no-stashes")));
            add_class(&l, "glc-muted");
            l.set_margin_top(24);
            self.stash_list_box.add(&l);
            self.stash_list_box.show_all();
            return;
        }
        let scale = self.stash_list_box.scale_factor();
        let muted = app.state.borrow().theme.ui.text_muted.clone();
        for s in &stashes {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&s.index.to_string());
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            h.set_margin_start(8);
            h.set_margin_end(8);
            h.set_margin_top(5);
            h.set_margin_bottom(5);
            h.pack_start(
                &icon_image(IconId::GitStash, &muted, 14, scale),
                false,
                false,
                0,
            );
            let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let title = gtk::Label::new(Some(&s.message));
            title.set_halign(gtk::Align::Start);
            title.set_ellipsize(pango::EllipsizeMode::End);
            let sub = gtk::Label::new(Some(&s.reference));
            add_class(&sub, "glc-mono");
            add_class(&sub, "glc-muted");
            add_class(&sub, "glc-small");
            sub.set_halign(gtk::Align::Start);
            v.pack_start(&title, false, false, 0);
            v.pack_start(&sub, false, false, 0);
            h.pack_start(&v, true, true, 0);

            let idx = s.index;
            let pop_btn = gtk::Button::with_label(&app.t("git-stash-pop"));
            add_class(&pop_btn, "glc-outline");
            add_class(&pop_btn, "glc-small");
            {
                let a = Rc::clone(app);
                pop_btn.connect_clicked(move |_| {
                    let repo = a.state.borrow().git_repo.clone();
                    if let Some(repo) = repo {
                        match repo.stash_pop(Some(idx)) {
                            Ok(_) => after_git_op(&a, format!("Popped stash@{{{idx}}}")),
                            Err(e) => show_git_error(&a, "Stash Pop", &e.to_string()),
                        }
                    }
                });
            }
            let app_btn = gtk::Button::with_label(&app.t("git-stash-apply"));
            add_class(&app_btn, "glc-outline");
            add_class(&app_btn, "glc-small");
            {
                let a = Rc::clone(app);
                app_btn.connect_clicked(move |_| {
                    let repo = a.state.borrow().git_repo.clone();
                    if let Some(repo) = repo {
                        match repo.stash_apply(Some(idx)) {
                            Ok(_) => after_git_op(&a, format!("Applied stash@{{{idx}}}")),
                            Err(e) => show_git_error(&a, "Stash Apply", &e.to_string()),
                        }
                    }
                });
            }
            let drop_btn = gtk::Button::with_label("✕");
            add_class(&drop_btn, "glc-tiny");
            drop_btn.set_tooltip_text(Some(&app.t("git-stash-drop")));
            {
                let a = Rc::clone(app);
                drop_btn.connect_clicked(move |_| {
                    if !confirm_git(
                        &a,
                        &format!("Drop stash@{{{idx}}}?"),
                        "This permanently removes the stash.",
                        &a.t("git-stash-drop"),
                        true,
                    ) {
                        return;
                    }
                    let repo = a.state.borrow().git_repo.clone();
                    if let Some(repo) = repo {
                        match repo.stash_drop(idx) {
                            Ok(_) => after_git_op(&a, format!("Dropped stash@{{{idx}}}")),
                            Err(e) => show_git_error(&a, "Stash Drop", &e.to_string()),
                        }
                    }
                });
            }
            h.pack_end(&drop_btn, false, false, 0);
            h.pack_end(&app_btn, false, false, 0);
            h.pack_end(&pop_btn, false, false, 0);
            row.add(&h);
            self.stash_list_box.add(&row);
        }
        self.stash_list_box.show_all();
        if let Some(first) = self.stash_list_box.row_at_index(0) {
            self.stash_list_box.select_row(Some(&first));
        }
    }

    fn show_stash_preview(&self, app: &Rc<App>, idx: usize) {
        self.selected_stash.set(Some(idx));
        self.stash_preview_title
            .set_text(&format!("STASH@{{{idx}}}"));
        let repo = app.state.borrow().git_repo.clone();
        let Some(repo) = repo else { return };
        let patch = repo.stash_show_patch(idx, None).unwrap_or_default();
        populate_diff_box(
            app,
            &self.stash_preview_box,
            &patch,
            None,
            HunkActionMode::ReadOnly,
            None,
        );
    }

    // ------------------------------------------------------------------------------------
    // Context Menus (Commit Graph & Branch Tree)
    // ------------------------------------------------------------------------------------

    fn show_commit_context_menu(&self, app: &Rc<App>, sel: GraphSelection, ev: &gdk::EventButton) {
        let menu = make_ctx_menu();
        match sel {
            GraphSelection::WorkingTree => {
                menu.append(&ctx_item(&app.t("git-tab-commit"), app, |a| {
                    a.panels.git_panel.show_commit_tab(a);
                }));
                menu.append(&ctx_item(&app.t("git-show-diff"), app, |a| {
                    git_dialogs::show_working_diff_dialog(a, None);
                }));
                menu.append(&ctx_item(&app.t("git-stash-changes"), app, |a| {
                    show_stash_dialog(a);
                }));
                popup_menu(menu, ev);
            }
            GraphSelection::Commit(idx) => {
                let (row_opt, cur_branch) = {
                    let wb = app.state.borrow();
                    (
                        wb.git_graph.rows.get(idx).cloned(),
                        wb.git_branch.clone().unwrap_or_else(|| "HEAD".into()),
                    )
                };
                let Some(row) = row_opt else { return };
                let hash = row.hash.clone();
                let short = row.short_hash.clone();
                let subject = row.subject.clone();

                // Checkout local branch if pointing here, plus detached commit checkout
                for rf in &row.refs {
                    if !rf.is_head
                        && matches!(
                            rf.kind,
                            glcode_vcs::RefKind::LocalBranch
                                | glcode_vcs::RefKind::SyncedBranch { .. }
                        )
                    {
                        let bname = rf.full_name.clone();
                        menu.append(&ctx_item(
                            &format!("{} '{bname}'", app.t("git-checkout")),
                            app,
                            move |a| action_checkout(a, &bname),
                        ));
                    }
                }
                {
                    let h = hash.clone();
                    menu.append(&ctx_item(
                        &format!("{} {short}", app.t("git-checkout")),
                        app,
                        move |a| action_checkout(a, &h),
                    ));
                }
                {
                    let s = short.clone();
                    menu.append(&ctx_item(
                        &app.state
                            .borrow()
                            .l10n
                            .t_args("git-new-branch-from", &[("ref", &s)]),
                        app,
                        move |a| show_new_branch_dialog(a, Some(&s)),
                    ));
                }
                {
                    let s = short.clone();
                    menu.append(&ctx_item(&app.t("git-new-tag"), app, move |a| {
                        show_new_tag_dialog(a, Some(&s));
                    }));
                }

                menu.append(&gtk::SeparatorMenuItem::new());

                {
                    let s = short.clone();
                    menu.append(&ctx_item(
                        &format!("Merge {s} into '{cur_branch}'…"),
                        app,
                        move |a| show_merge_dialog(a, Some(&s)),
                    ));
                }
                {
                    let s = short.clone();
                    menu.append(&ctx_item(
                        &format!("Rebase '{cur_branch}' onto {s}…"),
                        app,
                        move |a| show_rebase_dialog(a, Some(&s)),
                    ));
                }
                {
                    let h = hash.clone();
                    menu.append(&ctx_item(&app.t("git-interactive-rebase"), app, move |a| {
                        show_interactive_rebase_dialog(a, &h);
                    }));
                }

                menu.append(&gtk::SeparatorMenuItem::new());

                {
                    let h = hash.clone();
                    menu.append(&ctx_item(&app.t("git-cherry-pick"), app, move |a| {
                        action_cherry_pick(a, &h);
                    }));
                }
                {
                    let h = hash.clone();
                    menu.append(&ctx_item(&app.t("git-revert"), app, move |a| {
                        action_revert_commit(a, &h);
                    }));
                }
                {
                    let s = short.clone();
                    menu.append(&ctx_item(&app.t("git-reset-head"), app, move |a| {
                        show_reset_dialog(a, &s);
                    }));
                }

                menu.append(&gtk::SeparatorMenuItem::new());

                {
                    let h = hash.clone();
                    menu.append(&ctx_item(&app.t("git-compare-working"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &h, None, None);
                        }
                    }));
                }
                {
                    let h = hash.clone();
                    menu.append(&ctx_item(&app.t("git-compare-head"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &h, Some("HEAD"), None);
                        }
                    }));
                }

                menu.append(&gtk::SeparatorMenuItem::new());

                {
                    let h = hash.clone();
                    let s = short.clone();
                    let subj = row.subject.clone();
                    menu.append(&ctx_item(&app.t("rev-menu-commit"), app, move |a| {
                        super::ai_review_dialog::show_commit_review_dialog(
                            a,
                            h.clone(),
                            s.clone(),
                            subj.clone(),
                        );
                    }));
                }

                menu.append(&gtk::SeparatorMenuItem::new());

                {
                    let h = hash.clone();
                    menu.append(&ctx_item(&app.t("git-copy-hash"), app, move |a| {
                        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&h);
                        a.state.borrow_mut().status_message = format!("Copied SHA: {h}");
                        a.refresh_status();
                    }));
                }
                {
                    let msg = subject;
                    menu.append(&ctx_item(&app.t("git-copy-message"), app, move |a| {
                        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&msg);
                        a.state.borrow_mut().status_message = "Copied commit message".into();
                        a.refresh_status();
                    }));
                }

                popup_menu(menu, ev);
            }
        }
    }

    fn show_branch_context_menu(
        &self,
        app: &Rc<App>,
        kind: &str,
        value: &str,
        ev: &gdk::EventButton,
    ) {
        let menu = make_ctx_menu();
        let cur_branch = app
            .state
            .borrow()
            .git_branch
            .clone()
            .unwrap_or_else(|| "HEAD".into());

        match kind {
            "local_branch" | "head" => {
                let b = value.to_string();
                let is_cur = b == cur_branch;
                if !is_cur {
                    let b2 = b.clone();
                    menu.append(&ctx_item(
                        &format!("{} '{b}'", app.t("git-checkout")),
                        app,
                        move |a| {
                            action_checkout(a, &b2);
                        },
                    ));
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(
                        &app.state
                            .borrow()
                            .l10n
                            .t_args("git-new-branch-from", &[("ref", &b)]),
                        app,
                        move |a| show_new_branch_dialog(a, Some(&b2)),
                    ));
                }
                menu.append(&gtk::SeparatorMenuItem::new());
                if !is_cur {
                    let b2 = b.clone();
                    menu.append(&ctx_item(
                        &format!("Merge '{b}' into '{cur_branch}'…"),
                        app,
                        move |a| show_merge_dialog(a, Some(&b2)),
                    ));
                    let b3 = b.clone();
                    menu.append(&ctx_item(
                        &format!("Rebase '{cur_branch}' onto '{b}'…"),
                        app,
                        move |a| show_rebase_dialog(a, Some(&b3)),
                    ));
                    let b4 = b.clone();
                    menu.append(&ctx_item(&app.t("git-compare-current"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &b4, Some("HEAD"), None);
                        }
                    }));
                    menu.append(&gtk::SeparatorMenuItem::new());
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-highlight-branch"), app, move |a| {
                        a.panels
                            .git_panel
                            .graph
                            .highlight_branch(a, Some(b2.clone()));
                    }));
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-filter-by-branch"), app, move |a| {
                        a.panels.git_panel.filter_by_branch(a, Some(b2.clone()));
                    }));
                }
                menu.append(&gtk::SeparatorMenuItem::new());
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-rename-branch"), app, move |a| {
                        show_rename_branch_dialog(a, &b2);
                    }));
                }
                if !is_cur {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-delete-branch"), app, move |a| {
                        action_delete_branch(a, &b2, false, false);
                    }));
                }
            }
            "remote_branch" => {
                let b = value.to_string();
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-checkout-remote"), app, move |a| {
                        action_checkout_remote(a, &b2);
                    }));
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(
                        &format!("Merge '{b}' into '{cur_branch}'…"),
                        app,
                        move |a| show_merge_dialog(a, Some(&b2)),
                    ));
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(
                        &format!("Rebase '{cur_branch}' onto '{b}'…"),
                        app,
                        move |a| show_rebase_dialog(a, Some(&b2)),
                    ));
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-compare-current"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &b2, Some("HEAD"), None);
                        }
                    }));
                }
                menu.append(&gtk::SeparatorMenuItem::new());
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-filter-by-branch"), app, move |a| {
                        a.panels.git_panel.filter_by_branch(a, Some(b2.clone()));
                    }));
                }
                {
                    let b2 = b.clone();
                    menu.append(&ctx_item(&app.t("git-delete-branch"), app, move |a| {
                        action_delete_branch(a, &b2, true, false);
                    }));
                }
            }
            "tag" => {
                let t = value.to_string();
                {
                    let t2 = t.clone();
                    menu.append(&ctx_item(
                        &format!("{} '{t}'", app.t("git-checkout")),
                        app,
                        move |a| {
                            action_checkout(a, &t2);
                        },
                    ));
                }
                {
                    let t2 = t.clone();
                    menu.append(&ctx_item(
                        &app.state
                            .borrow()
                            .l10n
                            .t_args("git-new-branch-from", &[("ref", &t)]),
                        app,
                        move |a| show_new_branch_dialog(a, Some(&t2)),
                    ));
                }
                {
                    let t2 = t.clone();
                    menu.append(&ctx_item(&app.t("git-compare-current"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &t2, Some("HEAD"), None);
                        }
                    }));
                }
                menu.append(&gtk::SeparatorMenuItem::new());
                {
                    let t2 = t.clone();
                    menu.append(&ctx_item(&app.t("git-delete-tag"), app, move |a| {
                        action_delete_tag(a, &t2);
                    }));
                }
            }
            "stash" => {
                if let Ok(idx) = value.parse::<usize>() {
                    menu.append(&ctx_item(&app.t("git-stash-pop"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            match repo.stash_pop(Some(idx)) {
                                Ok(_) => after_git_op(a, format!("Popped stash@{{{idx}}}")),
                                Err(e) => show_git_error(a, "Stash Pop", &e.to_string()),
                            }
                        }
                    }));
                    menu.append(&ctx_item(&app.t("git-stash-apply"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            match repo.stash_apply(Some(idx)) {
                                Ok(_) => after_git_op(a, format!("Applied stash@{{{idx}}}")),
                                Err(e) => show_git_error(a, "Stash Apply", &e.to_string()),
                            }
                        }
                    }));
                    menu.append(&ctx_item(&app.t("git-stash-drop"), app, move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            match repo.stash_drop(idx) {
                                Ok(_) => after_git_op(a, format!("Dropped stash@{{{idx}}}")),
                                Err(e) => show_git_error(a, "Stash Drop", &e.to_string()),
                            }
                        }
                    }));
                }
            }
            _ => return,
        }
        popup_menu(menu, ev);
    }

    pub fn filter_by_branch(&self, app: &Rc<App>, branch: Option<String>) {
        {
            let mut wb = app.state.borrow_mut();
            wb.git_log_filter.branch = branch.clone();
            if branch.is_none() {
                wb.git_log_filter.all_branches = true;
            }
            wb.refresh_git_graph_only();
        }
        self.filter_syncing.set(true);
        self.all_branches_btn.set_active(branch.is_none());
        self.filter_syncing.set(false);
        self.refresh_branch_tree(app);
        self.graph.refresh(app);
        self.refresh_inspector_for_selection(app, self.graph.selected());
    }

    fn apply_filters(&self, app: &Rc<App>) {
        if self.filter_syncing.get() {
            return;
        }
        let text = self.filter_text.text().trim().to_string();
        let author = self
            .filter_author
            .active_id()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let path = self.filter_path.text().trim().to_string();
        let all_br = self.all_branches_btn.is_active();
        let first_p = self.first_parent_btn.is_active();
        {
            let mut wb = app.state.borrow_mut();
            wb.git_log_filter.text = (!text.is_empty()).then_some(text);
            wb.git_log_filter.author = (!author.is_empty()).then_some(author);
            wb.git_log_filter.path = (!path.is_empty()).then_some(path);
            wb.git_log_filter.all_branches = all_br;
            if all_br {
                wb.git_log_filter.branch = None;
            }
            wb.git_log_filter.first_parent = first_p;
            wb.refresh_git_graph_only();
        }
        self.graph.refresh(app);
        self.refresh_inspector_for_selection(app, self.graph.selected());
    }

    // ------------------------------------------------------------------------------------
    // Signal Wiring
    // ------------------------------------------------------------------------------------

    pub fn connect(&self, app: &Rc<App>) {
        // Graph canvas events
        self.graph.connect(app);
        self.graph.set_callbacks(
            |app, sel| {
                app.panels
                    .git_panel
                    .refresh_inspector_for_selection(app, sel);
            },
            |app, sel, ev| {
                app.panels.git_panel.show_commit_context_menu(app, sel, ev);
            },
            |app, sel| match sel {
                GraphSelection::WorkingTree => app.panels.git_panel.show_commit_tab(app),
                GraphSelection::Commit(idx) => {
                    let (hash, short, repo) = {
                        let wb = app.state.borrow();
                        let r = wb.git_graph.rows.get(idx);
                        (
                            r.map(|x| x.hash.clone()),
                            r.map(|x| x.short_hash.clone()),
                            wb.git_repo.clone(),
                        )
                    };
                    if let (Some(h), Some(s), Some(repo)) = (hash, short, repo) {
                        let files = repo.commit_details(&h).map(|d| d.files).unwrap_or_default();
                        let hc = h.clone();
                        let rc = repo.clone();
                        show_diff_dialog(
                            app,
                            &format!("Commit {s}"),
                            files,
                            move |p| rc.commit_file_diff(&hc, p).unwrap_or_default(),
                            Some(h),
                        );
                    }
                }
            },
        );

        // Sub-tabs
        {
            let a = Rc::clone(app);
            self.tab_log_btn
                .connect_clicked(move |_| a.panels.git_panel.show_log_tab(&a));
        }
        {
            let a = Rc::clone(app);
            self.tab_commit_btn
                .connect_clicked(move |_| a.panels.git_panel.show_commit_tab(&a));
        }
        {
            let a = Rc::clone(app);
            self.tab_stash_btn
                .connect_clicked(move |_| a.panels.git_panel.show_stashes_tab(&a));
        }

        // Top quick actions
        {
            let a = Rc::clone(app);
            self.fetch_btn.connect_clicked(move |_| action_fetch(&a));
        }
        {
            let a = Rc::clone(app);
            self.pull_btn.connect_clicked(move |_| show_pull_dialog(&a));
        }
        {
            let a = Rc::clone(app);
            self.push_btn.connect_clicked(move |_| show_push_dialog(&a));
        }
        {
            let a = Rc::clone(app);
            self.new_branch_btn
                .connect_clicked(move |_| show_new_branch_dialog(&a, None));
        }
        {
            let a = Rc::clone(app);
            self.merge_btn
                .connect_clicked(move |_| show_merge_dialog(&a, None));
        }
        {
            let a = Rc::clone(app);
            self.rebase_btn
                .connect_clicked(move |_| show_rebase_dialog(&a, None));
        }
        {
            let a = Rc::clone(app);
            self.stash_btn
                .connect_clicked(move |_| show_stash_dialog(&a));
        }
        {
            let a = Rc::clone(app);
            self.remotes_btn
                .connect_clicked(move |_| show_remotes_dialog(&a));
        }

        // Operation state banner (Continue / Skip / Abort)
        {
            let a = Rc::clone(app);
            self.op_continue_btn.connect_clicked(move |_| {
                let (repo, state) = {
                    let wb = a.state.borrow();
                    (wb.git_repo.clone(), wb.git_repo_state)
                };
                let Some(repo) = repo else { return };
                let res = match state {
                    RepoOpState::Merging => repo.merge_continue(),
                    RepoOpState::Rebasing => repo.rebase_continue(),
                    RepoOpState::CherryPicking => repo.cherry_pick_continue(),
                    _ => Ok(String::new()),
                };
                match res {
                    Ok(_) => after_git_op(&a, "Continued Git operation".into()),
                    Err(e) => show_git_error(&a, "Continue", &e.to_string()),
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.op_skip_btn.connect_clicked(move |_| {
                let repo = a.state.borrow().git_repo.clone();
                if let Some(repo) = repo {
                    match repo.rebase_skip() {
                        Ok(_) => after_git_op(&a, "Skipped rebase commit".into()),
                        Err(e) => show_git_error(&a, "Rebase Skip", &e.to_string()),
                    }
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.op_abort_btn.connect_clicked(move |_| {
                let (repo, state) = {
                    let wb = a.state.borrow();
                    (wb.git_repo.clone(), wb.git_repo_state)
                };
                let Some(repo) = repo else { return };
                let res = match state {
                    RepoOpState::Merging => repo.merge_abort(),
                    RepoOpState::Rebasing => repo.rebase_abort(),
                    RepoOpState::CherryPicking => repo.cherry_pick_abort(),
                    RepoOpState::Reverting => repo.run_git(&["revert", "--abort"]),
                    RepoOpState::Clean => Ok(String::new()),
                };
                match res {
                    Ok(_) => after_git_op(&a, "Aborted Git operation".into()),
                    Err(e) => show_git_error(&a, "Abort", &e.to_string()),
                }
            });
        }

        // Left branch tree signals
        {
            let a = Rc::clone(app);
            self.branch_search.connect_changed(move |_| {
                a.panels.git_panel.refresh_branch_tree(&a);
            });
        }
        {
            let a = Rc::clone(app);
            self.branch_tree.selection().connect_changed(move |sel| {
                let Some((model, iter)) = sel.selected() else {
                    return;
                };
                let kind = model
                    .value(&iter, BCOL_KIND as i32)
                    .get::<String>()
                    .unwrap_or_default();
                let val = model
                    .value(&iter, BCOL_VALUE as i32)
                    .get::<String>()
                    .unwrap_or_default();
                match kind.as_str() {
                    "all" => {
                        a.panels.git_panel.graph.highlight_branch(&a, None);
                        a.panels.git_panel.filter_by_branch(&a, None);
                    }
                    "head" => {
                        a.panels.git_panel.graph.jump_to_head(&a);
                    }
                    "local_branch" | "remote_branch" | "tag" => {
                        a.panels.git_panel.graph.highlight_branch(&a, Some(val));
                    }
                    "stash" => {
                        if let Ok(idx) = val.parse::<usize>() {
                            a.panels.git_panel.show_stashes_tab(&a);
                            a.panels.git_panel.show_stash_preview(&a, idx);
                        }
                    }
                    _ => {}
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.branch_tree
                .connect_row_activated(move |tree, path, _| {
                    let store = &a.panels.git_panel.branch_store;
                    let Some(iter) = store.iter(path) else { return };
                    let kind = store
                        .value(&iter, BCOL_KIND as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let val = store
                        .value(&iter, BCOL_VALUE as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    match kind.as_str() {
                        "group" | "folder" => {
                            if tree.row_expanded(path) {
                                tree.collapse_row(path);
                            } else {
                                tree.expand_row(path, false);
                            }
                        }
                        "local_branch" | "tag" => action_checkout(&a, &val),
                        "remote_branch" => action_checkout_remote(&a, &val),
                        _ => {}
                    }
                });
        }
        {
            let a = Rc::clone(app);
            self.branch_tree
                .connect_button_press_event(move |tree, ev| {
                    if ev.event_type() != gdk::EventType::ButtonPress || ev.button() != 3 {
                        return glib::Propagation::Proceed;
                    }
                    let (x, y) = ev.position();
                    if let Some((Some(path), _, _, _)) = tree.path_at_pos(x as i32, y as i32) {
                        tree.selection().select_path(&path);
                        let store = &a.panels.git_panel.branch_store;
                        if let Some(iter) = store.iter(&path) {
                            let kind = store
                                .value(&iter, BCOL_KIND as i32)
                                .get::<String>()
                                .unwrap_or_default();
                            let val = store
                                .value(&iter, BCOL_VALUE as i32)
                                .get::<String>()
                                .unwrap_or_default();
                            a.panels
                                .git_panel
                                .show_branch_context_menu(&a, &kind, &val, ev);
                            return glib::Propagation::Stop;
                        }
                    }
                    glib::Propagation::Proceed
                });
        }

        // Filter bar signals
        {
            let a = Rc::clone(app);
            self.filter_text
                .connect_activate(move |_| a.panels.git_panel.apply_filters(&a));
        }
        {
            let a = Rc::clone(app);
            self.filter_text.connect_changed(move |e| {
                if e.text().trim().is_empty() {
                    a.panels.git_panel.apply_filters(&a);
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.filter_path
                .connect_activate(move |_| a.panels.git_panel.apply_filters(&a));
        }
        {
            let a = Rc::clone(app);
            self.filter_author
                .connect_changed(move |_| a.panels.git_panel.apply_filters(&a));
        }
        {
            let a = Rc::clone(app);
            self.all_branches_btn
                .connect_toggled(move |_| a.panels.git_panel.apply_filters(&a));
        }
        {
            let a = Rc::clone(app);
            self.first_parent_btn
                .connect_toggled(move |_| a.panels.git_panel.apply_filters(&a));
        }
        {
            let a = Rc::clone(app);
            self.jump_head_btn
                .connect_clicked(move |_| a.panels.git_panel.graph.jump_to_head(&a));
        }
        {
            let a = Rc::clone(app);
            self.filter_clear_btn.connect_clicked(move |_| {
                let gp = &a.panels.git_panel;
                gp.filter_syncing.set(true);
                gp.filter_text.set_text("");
                gp.filter_path.set_text("");
                gp.filter_author.set_active(Some(0));
                gp.all_branches_btn.set_active(true);
                gp.first_parent_btn.set_active(false);
                gp.filter_syncing.set(false);
                gp.graph.highlight_branch(&a, None);
                gp.apply_filters(&a);
            });
        }

        // Inspector changed files list click -> Diff dialog!
        {
            let a = Rc::clone(app);
            self.insp_files_list.connect_row_activated(move |_, row| {
                let key = row.widget_name().to_string();
                if let Some(rel) = key.strip_prefix("wt:") {
                    git_dialogs::show_working_diff_dialog(&a, Some(rel));
                } else if let Some(rest) = key.strip_prefix("commit:") {
                    if let Some((hash, path)) = rest.split_once(':') {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            let h = hash.to_string();
                            let short: String = hash.chars().take(7).collect();
                            let files = vec![glcode_vcs::CommitFileChange {
                                status: FileStatusKind::Modified,
                                path: path.to_string(),
                                orig_path: None,
                                additions: None,
                                deletions: None,
                            }];
                            let rc = repo.clone();
                            let hc = h.clone();
                            show_diff_dialog(
                                &a,
                                &format!("{path} @ {short}"),
                                files,
                                move |p| rc.commit_file_diff(&hc, p).unwrap_or_default(),
                                Some(h),
                            );
                        }
                    }
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.insp_files_list
                .connect_button_press_event(move |list, ev| {
                    if ev.event_type() != gdk::EventType::ButtonPress || ev.button() != 3 {
                        return glib::Propagation::Proceed;
                    }
                    let (_, y) = ev.position();
                    let Some(row) = list.row_at_y(y as i32) else {
                        return glib::Propagation::Proceed;
                    };
                    list.select_row(Some(&row));
                    let key = row.widget_name().to_string();
                    let menu = make_ctx_menu();
                    if let Some(rest) = key.strip_prefix("commit:") {
                        if let Some((hash, path)) = rest.split_once(':') {
                            let p1 = path.to_string();
                            menu.append(&ctx_item(&a.t("quick-def-open"), &a, move |app| {
                                let rel = app
                                    .state
                                    .borrow()
                                    .workspace_rel_from_git_path(&p1)
                                    .unwrap_or_else(|| p1.clone());
                                app.open_file(&rel, None);
                            }));
                            let p2 = path.to_string();
                            let h2 = hash.to_string();
                            menu.append(&ctx_item(&a.t("git-restore-file"), &a, move |app| {
                                let short: String = h2.chars().take(7).collect();
                                if !confirm_git(
                                    app,
                                    &format!("Restore '{p2}' from {short}?"),
                                    "Overwrites local file.",
                                    "Restore",
                                    true,
                                ) {
                                    return;
                                }
                                let repo = app.state.borrow().git_repo.clone();
                                if let Some(repo) = repo {
                                    match repo.restore_file_from_ref(&h2, &p2) {
                                        Ok(()) => after_git_op(
                                            app,
                                            format!("Restored '{p2}' from {short}"),
                                        ),
                                        Err(e) => show_git_error(app, "Restore", &e.to_string()),
                                    }
                                }
                            }));
                            let p3 = path.to_string();
                            menu.append(&ctx_item(&a.t("git-show-history"), &a, move |app| {
                                show_history_dialog(app, &p3);
                            }));
                            popup_menu(menu, ev);
                            return glib::Propagation::Stop;
                        }
                    }
                    glib::Propagation::Proceed
                });
        }

        // Commit tab signals
        {
            let a = Rc::clone(app);
            self.commit_stage_all_btn.connect_clicked(move |_| {
                let repo = a.state.borrow().git_repo.clone();
                if let Some(repo) = repo {
                    match repo.stage_all() {
                        Ok(()) => after_git_op(&a, "Staged all changes".into()),
                        Err(e) => show_git_error(&a, "Stage All", &e.to_string()),
                    }
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.commit_unstage_all_btn.connect_clicked(move |_| {
                let repo = a.state.borrow().git_repo.clone();
                if let Some(repo) = repo {
                    match repo.unstage_all() {
                        Ok(()) => after_git_op(&a, "Unstaged all changes".into()),
                        Err(e) => show_git_error(&a, "Unstage All", &e.to_string()),
                    }
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.commit_stash_btn
                .connect_clicked(move |_| show_stash_dialog(&a));
        }
        {
            let a = Rc::clone(app);
            self.commit_amend_cb.connect_toggled(move |cb| {
                if cb.is_active() {
                    if let Some(buf) = a.panels.git_panel.commit_msg_view.buffer() {
                        let cur = buf
                            .text(&buf.start_iter(), &buf.end_iter(), false)
                            .map(|s| s.trim().to_string())
                            .unwrap_or_default();
                        if cur.is_empty() {
                            let last = a
                                .state
                                .borrow()
                                .git_repo
                                .as_ref()
                                .and_then(|r| r.run_git(&["log", "-1", "--pretty=%B"]).ok())
                                .unwrap_or_default();
                            buf.set_text(last.trim());
                        }
                    }
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.commit_btn
                .connect_clicked(move |_| a.panels.git_panel.execute_commit(&a, false));
        }
        {
            let a = Rc::clone(app);
            self.commit_push_btn
                .connect_clicked(move |_| a.panels.git_panel.execute_commit(&a, true));
        }
        {
            let a = Rc::clone(app);
            self.commit_msg_view.connect_key_press_event(move |_, ev| {
                use gdk::keys::constants as key;
                let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
                if ctrl && (ev.keyval() == key::Return || ev.keyval() == key::KP_Enter) {
                    a.panels.git_panel.execute_commit(&a, false);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        {
            let a = Rc::clone(app);
            self.commit_diff_open_btn.connect_clicked(move |_| {
                if let Some(sc) = a.panels.git_panel.selected_change.borrow().clone() {
                    let rel = a
                        .state
                        .borrow()
                        .workspace_rel_from_git_path(&sc.repo_rel)
                        .unwrap_or(sc.repo_rel);
                    a.open_file(&rel, None);
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.commit_diff_stage_btn.connect_clicked(move |_| {
                let Some(sc) = a.panels.git_panel.selected_change.borrow().clone() else {
                    return;
                };
                if sc.is_conflicted {
                    git_dialogs::show_conflict_resolver_dialog(&a, &sc.repo_rel);
                    return;
                }
                let repo = a.state.borrow().git_repo.clone();
                if let Some(repo) = repo {
                    let res = if sc.staged {
                        repo.unstage_file(&sc.repo_rel)
                    } else {
                        repo.stage_file(&sc.repo_rel)
                    };
                    match res {
                        Ok(()) => after_git_op(
                            &a,
                            format!(
                                "{} {}",
                                if sc.staged { "Unstaged" } else { "Staged" },
                                sc.repo_rel
                            ),
                        ),
                        Err(e) => show_git_error(&a, "Git", &e.to_string()),
                    }
                }
            });
        }
        {
            let a = Rc::clone(app);
            self.commit_diff_rollback_btn.connect_clicked(move |_| {
                let Some(sc) = a.panels.git_panel.selected_change.borrow().clone() else {
                    return;
                };
                if !confirm_git(
                    &a,
                    &format!("Discard changes in '{}'?", sc.repo_rel),
                    "Replaces working tree changes with HEAD.",
                    &a.t("fs-rollback"),
                    true,
                ) {
                    return;
                }
                let repo = a.state.borrow().git_repo.clone();
                if let Some(repo) = repo {
                    match repo.discard_file(&sc.repo_rel, sc.is_untracked) {
                        Ok(()) => after_git_op(&a, format!("Rolled back {}", sc.repo_rel)),
                        Err(e) => show_git_error(&a, "Rollback", &e.to_string()),
                    }
                }
            });
        }

        // Stashes tab signals
        {
            let a = Rc::clone(app);
            self.stash_new_btn
                .connect_clicked(move |_| show_stash_dialog(&a));
        }
        {
            let a = Rc::clone(app);
            self.stash_list_box.connect_row_selected(move |_, row| {
                let Some(row) = row else { return };
                if let Ok(idx) = row.widget_name().parse::<usize>() {
                    a.panels.git_panel.show_stash_preview(&a, idx);
                }
            });
        }
    }
}
