//! Clean-room Git dialogs, interactive diff renderer, conflict resolver, and Git action helpers.
//!
//! Every dialog is backed by real `glcode_vcs::GitRepo` commands (respecting user hooks,
//! gitconfig, and GPG/SSH signing) and refreshes the workbench cleanly.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use glcode_vcs::{
    parse_conflict_markers, parse_unified_diff, CommitFileChange, DiffHunk, DiffLineKind,
    FileStatusKind, InteractiveRebasePlan, MergeOptions, PullOptions, PushOptions, RebaseAction,
    RebaseStep, ResetMode, ResolutionChoice,
};
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::add_class;
use super::{App, BottomTool};
use crate::icons::IconId;

/// Synchronizes disk/open-tab state, project index, and Git views after a mutating Git operation.
pub(crate) fn after_git_op(app: &Rc<App>, status_msg: String) {
    app.synchronize_from_disk();
    app.state.borrow_mut().status_message = status_msg;
    app.refresh_status();
}

/// Reports a Git command error in both the status bar and a clean modal dialog.
pub(crate) fn show_git_error(app: &Rc<App>, title: &str, err: &str) {
    app.synchronize_from_disk();
    app.state.borrow_mut().status_message =
        format!("{title}: {}", err.lines().next().unwrap_or(err));
    app.refresh_status();

    let dialog = gtk::MessageDialog::new(
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Error,
        gtk::ButtonsType::Ok,
        title,
    );
    dialog.set_secondary_text(Some(err));
    dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
}

/// Confirmation helper used by destructive Git operations (delete branch, hard reset, drop stash).
pub(crate) fn confirm_git(
    app: &App,
    title: &str,
    detail: &str,
    accept_label: &str,
    destructive: bool,
) -> bool {
    let dialog = gtk::MessageDialog::new(
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        title,
    );
    if !detail.is_empty() {
        dialog.set_secondary_text(Some(detail));
    }
    dialog.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dialog.add_button(accept_label, gtk::ResponseType::Accept);
    add_class(
        &ok,
        if destructive {
            "destructive-action"
        } else {
            "suggested-action"
        },
    );
    dialog.set_default_response(if destructive {
        gtk::ResponseType::Cancel
    } else {
        gtk::ResponseType::Accept
    });
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    resp == gtk::ResponseType::Accept
}

fn new_modal_dialog(app: &App, title: &str, width: i32, height: i32) -> gtk::Dialog {
    let dlg = gtk::Dialog::with_buttons(
        Some(title),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dlg.set_default_size(width, height);
    dlg
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

pub(crate) fn status_badge_markup(
    kind: FileStatusKind,
    theme: &glcode_core::themes::Theme,
) -> String {
    let (ch, col) = match kind {
        FileStatusKind::Modified
        | FileStatusKind::Renamed
        | FileStatusKind::Copied
        | FileStatusKind::TypeChanged => (
            match kind {
                FileStatusKind::Renamed => "R",
                FileStatusKind::Copied => "C",
                FileStatusKind::TypeChanged => "T",
                _ => "M",
            },
            theme.ui.git_modified.as_str(),
        ),
        FileStatusKind::Added => ("A", theme.ui.git_added.as_str()),
        FileStatusKind::Deleted => ("D", theme.ui.git_deleted.as_str()),
        FileStatusKind::Untracked => ("U", theme.ui.warning.as_str()),
        FileStatusKind::Conflicted => ("!", theme.ui.error.as_str()),
    };
    format!("<span foreground='{col}' weight='bold'>{ch}</span>")
}

// ----------------------------------------------------------------------------------------
// Reusable Folder-Grouped Branch Tree Builder (used by Branch Tree & Branch Popup)
// ----------------------------------------------------------------------------------------

/// Hierarchical folder tree grouping slash-delimited branch names (`feature/auth` -> `feature` / `auth`).
pub(crate) struct BranchFolder<T> {
    pub folders: BTreeMap<String, BranchFolder<T>>,
    pub leaves: Vec<(String, T)>,
}

impl<T> Default for BranchFolder<T> {
    fn default() -> Self {
        Self {
            folders: BTreeMap::new(),
            leaves: Vec::new(),
        }
    }
}

impl<T> BranchFolder<T> {
    pub fn insert(&mut self, full_name: &str, item: T) {
        let mut cur = self;
        let mut parts = full_name.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                cur.leaves.push((part.to_string(), item));
                return;
            }
            cur = cur.folders.entry(part.to_string()).or_default();
        }
    }
}

// ----------------------------------------------------------------------------------------
// Reusable Color-Coded Interactive Diff Renderer (with optional hunk actions!)
// ----------------------------------------------------------------------------------------

/// Mode for inline hunk action buttons in `populate_diff_box`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HunkActionMode {
    ReadOnly,
    Unstaged,
    Staged,
}

/// Renders unified diff `patch` into `container` with color-coded lines, line numbers,
/// and optional per-hunk Stage / Unstage / Revert buttons.
pub(crate) fn populate_diff_box(
    app: &Rc<App>,
    container: &gtk::Box,
    patch: &str,
    rel_path_override: Option<&str>,
    mode: HunkActionMode,
    on_hunk_changed: Option<Rc<dyn Fn()>>,
) {
    for child in container.children() {
        container.remove(&child);
    }
    let theme = app.state.borrow().theme.clone();
    let parsed = parse_unified_diff(patch);
    if parsed.is_empty() {
        let lbl = gtk::Label::new(Some(&if patch.trim().is_empty() {
            app.t("git-no-diff")
        } else {
            patch.trim().to_string()
        }));
        add_class(&lbl, "glc-muted");
        lbl.set_halign(gtk::Align::Start);
        lbl.set_margin_start(12);
        lbl.set_margin_top(12);
        lbl.set_selectable(true);
        container.pack_start(&lbl, false, false, 0);
        container.show_all();
        return;
    }

    let add_fg = theme.ui.git_added.clone();
    let del_fg = theme.ui.git_deleted.clone();
    let info_fg = theme.ui.info.clone();
    let muted_fg = theme.ui.text_muted.clone();
    let stage_lbl = app.t("git-stage-hunk");
    let unstage_lbl = app.t("git-unstage-hunk");
    let revert_lbl = app.t("git-revert-hunk");

    for file_diff in parsed {
        let file_path = rel_path_override
            .map(str::to_string)
            .unwrap_or_else(|| file_diff.new_path.clone());

        if rel_path_override.is_none() {
            let fhdr = gtk::Label::new(None);
            fhdr.set_markup(&format!("<b>{}</b>", esc(&file_path)));
            fhdr.set_halign(gtk::Align::Start);
            fhdr.set_margin_start(10);
            fhdr.set_margin_top(8);
            fhdr.set_margin_bottom(4);
            add_class(&fhdr, "glc-mono");
            container.pack_start(&fhdr, false, false, 0);
        }

        for hunk in file_diff.hunks {
            let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            add_class(&hbox, "glc-diff-hunk-hdr");
            let h_lbl = gtk::Label::new(None);
            h_lbl.set_markup(&format!(
                "<span foreground='{info_fg}'>{}</span>",
                esc(&hunk.header)
            ));
            add_class(&h_lbl, "glc-mono");
            h_lbl.set_halign(gtk::Align::Start);
            h_lbl.set_ellipsize(pango::EllipsizeMode::End);
            hbox.pack_start(&h_lbl, true, true, 0);

            match mode {
                HunkActionMode::Unstaged => {
                    let stage_btn = gtk::Button::with_label(&stage_lbl);
                    add_class(&stage_btn, "glc-outline");
                    add_class(&stage_btn, "glc-small");
                    {
                        let app = Rc::clone(app);
                        let fp = file_path.clone();
                        let h: DiffHunk = hunk.clone();
                        let cb = on_hunk_changed.clone();
                        stage_btn.connect_clicked(move |_| {
                            let res = app
                                .state
                                .borrow()
                                .git_repo
                                .as_ref()
                                .ok_or_else(|| app.t("ui-not-git"))
                                .and_then(|r| {
                                    r.stage_hunk(&fp, &h, None).map_err(|e| e.to_string())
                                });
                            match res {
                                Ok(()) => {
                                    after_git_op(&app, format!("Staged hunk in {fp}"));
                                    if let Some(ref f) = cb {
                                        f();
                                    }
                                }
                                Err(e) => show_git_error(&app, "Stage Hunk", &e),
                            }
                        });
                    }
                    let rev_btn = gtk::Button::with_label(&revert_lbl);
                    add_class(&rev_btn, "glc-outline");
                    add_class(&rev_btn, "glc-small");
                    {
                        let app = Rc::clone(app);
                        let fp = file_path.clone();
                        let h: DiffHunk = hunk.clone();
                        let cb = on_hunk_changed.clone();
                        rev_btn.connect_clicked(move |_| {
                            if !confirm_git(
                                &app,
                                &app.t("git-revert-hunk"),
                                &fp,
                                &app.t("fs-rollback"),
                                true,
                            ) {
                                return;
                            }
                            let res = app
                                .state
                                .borrow()
                                .git_repo
                                .as_ref()
                                .ok_or_else(|| app.t("ui-not-git"))
                                .and_then(|r| {
                                    r.revert_hunk(&fp, &h, None).map_err(|e| e.to_string())
                                });
                            match res {
                                Ok(()) => {
                                    after_git_op(&app, format!("Reverted hunk in {fp}"));
                                    if let Some(ref f) = cb {
                                        f();
                                    }
                                }
                                Err(e) => show_git_error(&app, "Revert Hunk", &e),
                            }
                        });
                    }
                    hbox.pack_end(&rev_btn, false, false, 0);
                    hbox.pack_end(&stage_btn, false, false, 0);
                }
                HunkActionMode::Staged => {
                    let unstage_btn = gtk::Button::with_label(&unstage_lbl);
                    add_class(&unstage_btn, "glc-outline");
                    add_class(&unstage_btn, "glc-small");
                    {
                        let app = Rc::clone(app);
                        let fp = file_path.clone();
                        let h: DiffHunk = hunk.clone();
                        let cb = on_hunk_changed.clone();
                        unstage_btn.connect_clicked(move |_| {
                            let res = app
                                .state
                                .borrow()
                                .git_repo
                                .as_ref()
                                .ok_or_else(|| app.t("ui-not-git"))
                                .and_then(|r| {
                                    r.unstage_hunk(&fp, &h, None).map_err(|e| e.to_string())
                                });
                            match res {
                                Ok(()) => {
                                    after_git_op(&app, format!("Unstaged hunk in {fp}"));
                                    if let Some(ref f) = cb {
                                        f();
                                    }
                                }
                                Err(e) => show_git_error(&app, "Unstage Hunk", &e),
                            }
                        });
                    }
                    hbox.pack_end(&unstage_btn, false, false, 0);
                }
                HunkActionMode::ReadOnly => {}
            }
            container.pack_start(&hbox, false, false, 0);

            // Render hunk lines in a crisp read-only TextView with colored background tags!
            let tv = gtk::TextView::new();
            tv.set_editable(false);
            tv.set_cursor_visible(false);
            tv.set_monospace(true);
            tv.set_left_margin(6);
            tv.set_right_margin(8);
            tv.set_top_margin(2);
            tv.set_bottom_margin(4);
            tv.set_wrap_mode(gtk::WrapMode::None);
            if let Some(buf) = tv.buffer() {
                if let Some(table) = buf.tag_table() {
                    let add_tag = gtk::TextTag::new(Some("add"));
                    add_tag.set_foreground(Some(&add_fg));
                    add_tag.set_paragraph_background(Some("rgba(56, 193, 114, 0.13)"));
                    table.add(&add_tag);

                    let del_tag = gtk::TextTag::new(Some("del"));
                    del_tag.set_foreground(Some(&del_fg));
                    del_tag.set_paragraph_background(Some("rgba(235, 87, 87, 0.14)"));
                    table.add(&del_tag);

                    let num_tag = gtk::TextTag::new(Some("num"));
                    num_tag.set_foreground(Some(&muted_fg));
                    table.add(&num_tag);
                }

                for (i, line) in hunk.lines.iter().enumerate() {
                    let old_s = line
                        .old_line
                        .map(|n| format!("{n:>4}"))
                        .unwrap_or_else(|| "    ".into());
                    let new_s = line
                        .new_line
                        .map(|n| format!("{n:>4}"))
                        .unwrap_or_else(|| "    ".into());
                    let sign = match line.kind {
                        DiffLineKind::Added => '+',
                        DiffLineKind::Removed => '-',
                        DiffLineKind::Context => ' ',
                    };
                    let nl = if i + 1 < hunk.lines.len() { "\n" } else { "" };
                    let num_part = format!("{old_s} {new_s} ");
                    let body_part = format!("{sign} {}{nl}", line.content);

                    let s0 = buf.end_iter().offset();
                    let mut end = buf.end_iter();
                    buf.insert(&mut end, &num_part);
                    let s1 = buf.end_iter().offset();
                    let mut end2 = buf.end_iter();
                    buf.insert(&mut end2, &body_part);
                    let s2 = buf.end_iter().offset();

                    let it0 = buf.iter_at_offset(s0);
                    let it1 = buf.iter_at_offset(s1);
                    let it2 = buf.iter_at_offset(s2);
                    buf.apply_tag_by_name("num", &it0, &it1);
                    match line.kind {
                        DiffLineKind::Added => buf.apply_tag_by_name("add", &it0, &it2),
                        DiffLineKind::Removed => buf.apply_tag_by_name("del", &it0, &it2),
                        DiffLineKind::Context => {}
                    }
                }
            }
            container.pack_start(&tv, false, false, 0);
        }
    }
    container.show_all();
}

// ----------------------------------------------------------------------------------------
// Direct Actions (Fetch, Checkout, Cherry-Pick, Revert, Delete Branch/Tag)
// ----------------------------------------------------------------------------------------

pub(crate) fn action_fetch(app: &Rc<App>) {
    let repo = {
        let wb = app.state.borrow();
        wb.git_repo.clone()
    };
    let Some(repo) = repo else { return };
    app.state.borrow_mut().status_message = app.t("git-fetching");
    app.refresh_status();
    super::bg::run(
        app,
        move || repo.fetch(None, true),
        |app, res| match res {
            Ok(_) => after_git_op(app, app.t("git-fetch-done")),
            Err(e) => show_git_error(app, &app.t("git-fetch"), &e.to_string()),
        },
    );
}

pub(crate) fn action_checkout(app: &Rc<App>, target: &str) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    match repo.checkout(target) {
        Ok(()) => after_git_op(app, format!("Checked out '{target}'")),
        Err(e) => show_git_error(app, &app.t("git-checkout"), &e.to_string()),
    }
}

pub(crate) fn action_checkout_remote(app: &Rc<App>, remote_branch: &str) {
    let default_local = remote_branch
        .split_once('/')
        .map(|(_, r)| r)
        .unwrap_or(remote_branch);
    let dlg = new_modal_dialog(app, &app.t("git-checkout-remote"), 420, 140);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    let lbl = gtk::Label::new(Some(&format!("Local branch tracking '{remote_branch}':")));
    lbl.set_halign(gtk::Align::Start);
    let entry = gtk::Entry::new();
    entry.set_text(default_local);
    entry.set_activates_default(true);
    area.pack_start(&lbl, false, false, 0);
    area.pack_start(&entry, false, false, 0);
    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(&app.t("git-checkout"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();
    let resp = dlg.run();
    let local = entry.text().trim().to_string();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    if resp != gtk::ResponseType::Accept || local.is_empty() {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    match repo.checkout_remote_branch(remote_branch, Some(&local)) {
        Ok(()) => after_git_op(
            app,
            format!("Checked out '{local}' tracking '{remote_branch}'"),
        ),
        Err(e) => show_git_error(app, &app.t("git-checkout-remote"), &e.to_string()),
    }
}

pub(crate) fn action_delete_branch(app: &Rc<App>, name: &str, is_remote: bool, force: bool) {
    let title = format!(
        "{} '{name}'?",
        app.t(if force {
            "git-delete-branch-force"
        } else {
            "git-delete-branch"
        })
    );
    let detail = if is_remote {
        "This deletes the branch from the remote server."
    } else if force {
        "Unmerged commits on this branch may become unreachable."
    } else {
        "Deletes the local branch ref."
    };
    if !confirm_git(app, &title, detail, &app.t("fs-delete"), true) {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    if is_remote {
        if let Some((remote, br)) = name.split_once('/') {
            match repo.delete_remote_branch(remote, br) {
                Ok(_) => after_git_op(app, format!("Deleted remote branch '{name}'")),
                Err(e) => show_git_error(app, &app.t("git-delete-branch"), &e.to_string()),
            }
        }
    } else {
        match repo.delete_branch(name, force) {
            Ok(_) => after_git_op(app, format!("Deleted branch '{name}'")),
            Err(e) => {
                let err_s = e.to_string();
                if !force && err_s.contains("not fully merged") {
                    if confirm_git(
                        app,
                        &format!("Branch '{name}' is not fully merged. Force delete (-D)?"),
                        &err_s,
                        &app.t("git-delete-branch-force"),
                        true,
                    ) {
                        match repo.delete_branch(name, true) {
                            Ok(_) => after_git_op(app, format!("Force-deleted branch '{name}'")),
                            Err(e2) => {
                                show_git_error(app, &app.t("git-delete-branch"), &e2.to_string())
                            }
                        }
                    }
                } else {
                    show_git_error(app, &app.t("git-delete-branch"), &err_s);
                }
            }
        }
    }
}

pub(crate) fn action_delete_tag(app: &Rc<App>, name: &str) {
    if !confirm_git(
        app,
        &format!("Delete tag '{name}'?"),
        "",
        &app.t("fs-delete"),
        true,
    ) {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    match repo.delete_tag(name) {
        Ok(()) => after_git_op(app, format!("Deleted tag '{name}'")),
        Err(e) => show_git_error(app, &app.t("git-delete-tag"), &e.to_string()),
    }
}

pub(crate) fn action_cherry_pick(app: &Rc<App>, commit: &str) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    let short: String = commit.chars().take(7).collect();
    match repo.cherry_pick(commit) {
        Ok(_) => after_git_op(app, format!("Cherry-picked {short}")),
        Err(e) => show_git_error(app, &app.t("git-cherry-pick"), &e.to_string()),
    }
}

pub(crate) fn action_revert_commit(app: &Rc<App>, commit: &str) {
    let short: String = commit.chars().take(7).collect();
    if !confirm_git(
        app,
        &format!("Revert commit {short}?"),
        "Creates a new commit reversing the changes introduced by this commit.",
        &app.t("git-revert"),
        false,
    ) {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    match repo.revert_commit(commit, false) {
        Ok(_) => after_git_op(app, format!("Reverted commit {short}")),
        Err(e) => show_git_error(app, &app.t("git-revert"), &e.to_string()),
    }
}

// ----------------------------------------------------------------------------------------
// Branch / Tag / Checkout Dialogs
// ----------------------------------------------------------------------------------------

pub(crate) fn show_new_branch_dialog(app: &Rc<App>, start_point: Option<&str>) {
    let title = match start_point {
        Some(sp) => app
            .state
            .borrow()
            .l10n
            .t_args("git-new-branch-from", &[("ref", sp)]),
        None => app.t("git-new-branch"),
    };
    let dlg = new_modal_dialog(app, &title, 440, 165);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("feature/my-branch"));
    entry.set_activates_default(true);
    let checkout_cb = gtk::CheckButton::with_label(&app.t("git-checkout"));
    checkout_cb.set_active(true);

    area.pack_start(&gtk::Label::new(Some("Branch name:")), false, false, 0);
    area.pack_start(&entry, false, false, 0);
    area.pack_start(&checkout_cb, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(
        &app.t("git-new-branch").replace('…', ""),
        gtk::ResponseType::Accept,
    );
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();

    let resp = dlg.run();
    let name = entry.text().trim().to_string();
    let do_checkout = checkout_cb.is_active();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept || name.is_empty() {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    let res = if do_checkout {
        repo.checkout_new_branch(&name, start_point)
    } else {
        repo.create_branch(&name, start_point)
    };
    match res {
        Ok(()) => after_git_op(app, format!("Created branch '{name}'")),
        Err(e) => show_git_error(app, &app.t("git-new-branch"), &e.to_string()),
    }
}

pub(crate) fn show_rename_branch_dialog(app: &Rc<App>, old_name: &str) {
    let dlg = new_modal_dialog(app, &app.t("git-rename-branch"), 420, 140);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    let entry = gtk::Entry::new();
    entry.set_text(old_name);
    entry.set_activates_default(true);
    area.pack_start(
        &gtk::Label::new(Some(&format!("Rename '{old_name}' to:"))),
        false,
        false,
        0,
    );
    area.pack_start(&entry, false, false, 0);
    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button("Rename", gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();
    let resp = dlg.run();
    let new_name = entry.text().trim().to_string();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    if resp != gtk::ResponseType::Accept || new_name.is_empty() || new_name == old_name {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    match repo.rename_branch(old_name, &new_name) {
        Ok(()) => after_git_op(app, format!("Renamed branch '{old_name}' → '{new_name}'")),
        Err(e) => show_git_error(app, &app.t("git-rename-branch"), &e.to_string()),
    }
}

pub(crate) fn show_checkout_rev_dialog(app: &Rc<App>) {
    let dlg = new_modal_dialog(app, &app.t("git-checkout-rev"), 440, 145);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Commit SHA, tag, or ref (e.g. v1.0.0, HEAD~2)…"));
    entry.set_activates_default(true);
    area.pack_start(&entry, false, false, 0);
    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(&app.t("git-checkout"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();
    let resp = dlg.run();
    let target = entry.text().trim().to_string();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    if resp == gtk::ResponseType::Accept && !target.is_empty() {
        action_checkout(app, &target);
    }
}

pub(crate) fn show_new_tag_dialog(app: &Rc<App>, target: Option<&str>) {
    let dlg = new_modal_dialog(app, &app.t("git-new-tag"), 440, 210);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    let name_entry = gtk::Entry::new();
    name_entry.set_placeholder_text(Some("v1.0.0"));
    name_entry.set_activates_default(true);
    let target_entry = gtk::Entry::new();
    target_entry.set_text(target.unwrap_or("HEAD"));
    let msg_entry = gtk::Entry::new();
    msg_entry.set_placeholder_text(Some(
        "Optional annotation message (leave empty for lightweight tag)",
    ));
    area.pack_start(&gtk::Label::new(Some("Tag name:")), false, false, 0);
    area.pack_start(&name_entry, false, false, 0);
    area.pack_start(&gtk::Label::new(Some("Commit / Target:")), false, false, 0);
    area.pack_start(&target_entry, false, false, 0);
    area.pack_start(&gtk::Label::new(Some("Message:")), false, false, 0);
    area.pack_start(&msg_entry, false, false, 0);
    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(
        &app.t("git-new-tag").replace('…', ""),
        gtk::ResponseType::Accept,
    );
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();
    let resp = dlg.run();
    let name = name_entry.text().trim().to_string();
    let tgt = target_entry.text().trim().to_string();
    let msg = msg_entry.text().trim().to_string();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    if resp != gtk::ResponseType::Accept || name.is_empty() {
        return;
    }
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    match repo.create_tag(
        &name,
        (!tgt.is_empty()).then_some(tgt.as_str()),
        (!msg.is_empty()).then_some(msg.as_str()),
    ) {
        Ok(()) => after_git_op(app, format!("Created tag '{name}'")),
        Err(e) => show_git_error(app, &app.t("git-new-tag"), &e.to_string()),
    }
}

// ----------------------------------------------------------------------------------------
// Push / Pull / Merge / Rebase / Interactive Rebase / Reset Dialogs
// ----------------------------------------------------------------------------------------

pub(crate) fn show_push_dialog(app: &Rc<App>) {
    let (repo, branch, remotes, upstream) = {
        let wb = app.state.borrow();
        let up = wb.current_branch_detail().and_then(|b| b.upstream.clone());
        (
            wb.git_repo.clone(),
            wb.git_branch.clone().unwrap_or_else(|| "HEAD".into()),
            wb.git_remotes.clone(),
            up,
        )
    };
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &app.t("git-push"), 560, 400);
    let area = dlg.content_area();
    area.set_spacing(10);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let remote_combo = gtk::ComboBoxText::new();
    for r in &remotes {
        remote_combo.append(Some(&r.name), &r.name);
    }
    if remotes.is_empty() {
        remote_combo.append(Some("origin"), "origin");
    }
    let default_remote = upstream
        .as_deref()
        .and_then(|u| u.split_once('/').map(|(r, _)| r))
        .unwrap_or_else(|| remotes.first().map(|r| r.name.as_str()).unwrap_or("origin"));
    if !remote_combo.set_active_id(Some(default_remote)) {
        remote_combo.set_active(Some(0));
    }
    let branch_entry = gtk::Entry::new();
    branch_entry.set_text(&branch);
    top.pack_start(
        &gtk::Label::new(Some(&format!("{branch}  →"))),
        false,
        false,
        0,
    );
    top.pack_start(&remote_combo, false, false, 0);
    top.pack_start(&branch_entry, true, true, 0);
    area.pack_start(&top, false, false, 0);

    // Outgoing commits preview
    let out_title = gtk::Label::new(Some(&app.t("git-outgoing-commits")));
    add_class(&out_title, "glc-section-title");
    out_title.set_halign(gtk::Align::Start);
    area.pack_start(&out_title, false, false, 0);

    let out_list = gtk::ListBox::new();
    out_list.set_selection_mode(gtk::SelectionMode::None);
    let outgoing = repo
        .outgoing_commits(Some(default_remote), Some(&branch))
        .unwrap_or_default();
    if outgoing.is_empty() {
        let lbl = gtk::Label::new(Some(
            "Branch is up to date with upstream (no outgoing commits)",
        ));
        add_class(&lbl, "glc-muted");
        lbl.set_margin_top(16);
        out_list.add(&lbl);
    } else {
        for c in outgoing.iter().take(40) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.set_margin_start(8);
            row.set_margin_end(8);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            let sha = gtk::Label::new(Some(&c.short_hash));
            add_class(&sha, "glc-mono");
            add_class(&sha, "glc-muted");
            let subj = gtk::Label::new(Some(&c.subject));
            subj.set_halign(gtk::Align::Start);
            subj.set_ellipsize(pango::EllipsizeMode::End);
            let auth = gtk::Label::new(Some(&c.author));
            add_class(&auth, "glc-muted");
            add_class(&auth, "glc-small");
            row.pack_start(&sha, false, false, 0);
            row.pack_start(&subj, true, true, 0);
            row.pack_end(&auth, false, false, 0);
            out_list.add(&row);
        }
    }
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_min_content_height(150);
    sw.add(&out_list);
    area.pack_start(&sw, true, true, 0);

    let upstream_cb = gtk::CheckButton::with_label(&app.t("git-push-options-upstream"));
    upstream_cb.set_active(upstream.is_none());
    let force_cb = gtk::CheckButton::with_label(&app.t("git-push-options-force"));
    let tags_cb = gtk::CheckButton::with_label(&app.t("git-push-options-tags"));
    area.pack_start(&upstream_cb, false, false, 0);
    area.pack_start(&force_cb, false, false, 0);
    area.pack_start(&tags_cb, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(
        &app.t("git-push").replace('…', ""),
        gtk::ResponseType::Accept,
    );
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();

    let resp = dlg.run();
    let opts = PushOptions {
        remote: remote_combo.active_text().map(|s| s.to_string()),
        branch: Some(branch_entry.text().trim().to_string()).filter(|s| !s.is_empty()),
        set_upstream: upstream_cb.is_active(),
        force_with_lease: force_cb.is_active(),
        tags: tags_cb.is_active(),
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept {
        return;
    }
    app.state.borrow_mut().status_message = app.t("git-pushing");
    app.refresh_status();
    let branch = opts.branch.clone().unwrap_or_else(|| "HEAD".into());
    let remote = opts.remote.clone().unwrap_or_else(|| "origin".into());
    super::bg::run(
        app,
        move || repo.push_with_options(&opts),
        move |app, res| match res {
            Ok(_) => after_git_op(
                app,
                app.t_args("git-push-done", &[("branch", &branch), ("remote", &remote)]),
            ),
            Err(e) => show_git_error(app, &app.t("git-push"), &e.to_string()),
        },
    );
}

pub(crate) fn show_pull_dialog(app: &Rc<App>) {
    let (repo, branch, remotes, upstream) = {
        let wb = app.state.borrow();
        let up = wb.current_branch_detail().and_then(|b| b.upstream.clone());
        (
            wb.git_repo.clone(),
            wb.git_branch.clone().unwrap_or_else(|| "HEAD".into()),
            wb.git_remotes.clone(),
            up,
        )
    };
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &app.t("git-update-project"), 460, 275);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let remote_combo = gtk::ComboBoxText::new();
    for r in &remotes {
        remote_combo.append(Some(&r.name), &r.name);
    }
    if remotes.is_empty() {
        remote_combo.append(Some("origin"), "origin");
    }
    let def_remote = upstream
        .as_deref()
        .and_then(|u| u.split_once('/').map(|(r, _)| r))
        .unwrap_or_else(|| remotes.first().map(|r| r.name.as_str()).unwrap_or("origin"));
    if !remote_combo.set_active_id(Some(def_remote)) {
        remote_combo.set_active(Some(0));
    }
    let br_entry = gtk::Entry::new();
    br_entry.set_text(
        upstream
            .as_deref()
            .and_then(|u| u.split_once('/').map(|(_, b)| b))
            .unwrap_or(&branch),
    );
    row.pack_start(&gtk::Label::new(Some("Remote:")), false, false, 0);
    row.pack_start(&remote_combo, false, false, 0);
    row.pack_start(&br_entry, true, true, 0);
    area.pack_start(&row, false, false, 0);

    let rb_merge = gtk::RadioButton::with_label(&app.t("git-pull-merge"));
    let rb_rebase = gtk::RadioButton::with_label_from_widget(&rb_merge, &app.t("git-pull-rebase"));
    let rb_ff = gtk::RadioButton::with_label_from_widget(&rb_merge, &app.t("git-pull-ff-only"));
    let autostash_cb = gtk::CheckButton::with_label(&app.t("git-pull-autostash"));
    autostash_cb.set_active(true);

    area.pack_start(&rb_merge, false, false, 0);
    area.pack_start(&rb_rebase, false, false, 0);
    area.pack_start(&rb_ff, false, false, 0);
    area.pack_start(&autostash_cb, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(
        &app.t("git-pull").replace('…', ""),
        gtk::ResponseType::Accept,
    );
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();

    let resp = dlg.run();
    let opts = PullOptions {
        remote: remote_combo.active_text().map(|s| s.to_string()),
        branch: Some(br_entry.text().trim().to_string()).filter(|s| !s.is_empty()),
        rebase: rb_rebase.is_active(),
        ff_only: rb_ff.is_active(),
        autostash: autostash_cb.is_active(),
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept {
        return;
    }
    app.state.borrow_mut().status_message = app.t("git-pulling");
    app.refresh_status();
    super::bg::run(
        app,
        move || repo.pull_with_options(&opts),
        |app, res| match res {
            Ok(res) => {
                let summary = res
                    .stdout
                    .lines()
                    .last()
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or("OK")
                    .to_string();
                after_git_op(app, app.t_args("git-pull-done", &[("summary", &summary)]));
            }
            Err(e) => show_git_error(app, &app.t("git-pull"), &e.to_string()),
        },
    );
}

pub(crate) fn show_merge_dialog(app: &Rc<App>, preselect: Option<&str>) {
    let (repo, cur_branch, branches) = {
        let wb = app.state.borrow();
        (
            wb.git_repo.clone(),
            wb.git_branch.clone().unwrap_or_else(|| "HEAD".into()),
            wb.git_branches.clone(),
        )
    };
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &format!("Merge into '{cur_branch}'"), 460, 260);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let combo = gtk::ComboBoxText::new();
    for b in &branches {
        if !b.is_current {
            combo.append(Some(&b.name), &b.name);
        }
    }
    if let Some(pre) = preselect {
        if !combo.set_active_id(Some(pre)) {
            combo.prepend(Some(pre), pre);
            combo.set_active(Some(0));
        }
    } else {
        combo.set_active(Some(0));
    }

    let no_ff_cb = gtk::CheckButton::with_label(&app.t("git-merge-no-ff"));
    let squash_cb = gtk::CheckButton::with_label(&app.t("git-merge-squash"));
    let no_commit_cb = gtk::CheckButton::with_label(&app.t("git-merge-no-commit"));
    let msg_entry = gtk::Entry::new();
    msg_entry.set_placeholder_text(Some("Optional custom merge commit message…"));

    area.pack_start(
        &gtk::Label::new(Some("Branch or ref to merge:")),
        false,
        false,
        0,
    );
    area.pack_start(&combo, false, false, 0);
    area.pack_start(&no_ff_cb, false, false, 0);
    area.pack_start(&squash_cb, false, false, 0);
    area.pack_start(&no_commit_cb, false, false, 0);
    area.pack_start(&msg_entry, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(
        &app.t("git-merge").replace('…', ""),
        gtk::ResponseType::Accept,
    );
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();

    let resp = dlg.run();
    let target = combo
        .active_text()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let opts = MergeOptions {
        no_ff: no_ff_cb.is_active(),
        squash: squash_cb.is_active(),
        no_commit: no_commit_cb.is_active(),
        message: Some(msg_entry.text().trim().to_string()).filter(|s| !s.is_empty()),
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept || target.is_empty() {
        return;
    }
    match repo.merge_with_options(&target, &opts) {
        Ok(_) => after_git_op(app, format!("Merged '{target}' into '{cur_branch}'")),
        Err(e) => show_git_error(app, &app.t("git-merge"), &e.to_string()),
    }
}

pub(crate) fn show_rebase_dialog(app: &Rc<App>, preselect: Option<&str>) {
    let (repo, cur_branch, branches) = {
        let wb = app.state.borrow();
        (
            wb.git_repo.clone(),
            wb.git_branch.clone().unwrap_or_else(|| "HEAD".into()),
            wb.git_branches.clone(),
        )
    };
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &format!("Rebase '{cur_branch}' onto…"), 440, 195);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let combo = gtk::ComboBoxText::new();
    for b in &branches {
        if !b.is_current {
            combo.append(Some(&b.name), &b.name);
        }
    }
    if let Some(pre) = preselect {
        if !combo.set_active_id(Some(pre)) {
            combo.prepend(Some(pre), pre);
            combo.set_active(Some(0));
        }
    } else {
        combo.set_active(Some(0));
    }
    let autostash_cb = gtk::CheckButton::with_label(&app.t("git-pull-autostash"));
    autostash_cb.set_active(true);

    area.pack_start(
        &gtk::Label::new(Some("Onto branch or commit:")),
        false,
        false,
        0,
    );
    area.pack_start(&combo, false, false, 0);
    area.pack_start(&autostash_cb, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(
        &app.t("git-rebase").replace('…', ""),
        gtk::ResponseType::Accept,
    );
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();

    let resp = dlg.run();
    let onto = combo
        .active_text()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let autostash = autostash_cb.is_active();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept || onto.is_empty() {
        return;
    }
    match repo.rebase_with_options(&onto, autostash) {
        Ok(_) => after_git_op(app, format!("Rebased '{cur_branch}' onto '{onto}'")),
        Err(e) => show_git_error(app, &app.t("git-rebase"), &e.to_string()),
    }
}

pub(crate) fn show_interactive_rebase_dialog(app: &Rc<App>, base_hash: &str) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };

    // Every commit in `base_hash..HEAD`, oldest first. No limit: commits missing from the
    // todo list would be dropped by git.
    let mut steps: Vec<RebaseStep> = match repo.interactive_rebase_steps(base_hash) {
        Ok(steps) => steps,
        Err(e) => {
            show_git_error(app, &app.t("git-interactive-rebase"), &e.to_string());
            return;
        }
    };
    if steps.is_empty() {
        show_git_error(
            app,
            &app.t("git-interactive-rebase"),
            &app.t("git-rebase-empty"),
        );
        return;
    }

    let dlg = new_modal_dialog(app, &app.t("git-interactive-rebase"), 660, 420);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let short_base: String = base_hash.chars().take(7).collect();
    let hint = gtk::Label::new(Some(&app.state.borrow().l10n.t_args(
        "git-rebase-hint",
        &[("count", &steps.len().to_string()), ("base", &short_base)],
    )));
    hint.set_halign(gtk::Align::Start);
    area.pack_start(&hint, false, false, 0);

    let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.add(&list);
    area.pack_start(&sw, true, true, 0);

    let plan_rc = Rc::new(std::cell::RefCell::new(InteractiveRebasePlan::new(
        base_hash,
        std::mem::take(&mut steps),
    )));

    fn rebuild_steps(
        list: &gtk::Box,
        plan_rc: &Rc<std::cell::RefCell<InteractiveRebasePlan>>,
        msg_placeholder: &str,
    ) {
        for c in list.children() {
            list.remove(&c);
        }
        let len = plan_rc.borrow().steps.len();
        for idx in 0..len {
            let step = plan_rc.borrow().steps[idx].clone();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let combo = gtk::ComboBoxText::new();
            for (id, name) in [
                ("pick", "pick"),
                ("reword", "reword"),
                ("squash", "squash"),
                ("fixup", "fixup"),
                ("drop", "drop"),
            ] {
                combo.append(Some(id), name);
            }
            combo.set_active_id(Some(step.action.keyword()));
            {
                let pr = Rc::clone(plan_rc);
                let l = list.clone();
                let ph = msg_placeholder.to_string();
                combo.connect_changed(move |c| {
                    let act = match c.active_id().as_deref() {
                        Some("reword") => RebaseAction::Reword,
                        Some("squash") => RebaseAction::Squash,
                        Some("fixup") => RebaseAction::Fixup,
                        Some("drop") => RebaseAction::Drop,
                        _ => RebaseAction::Pick,
                    };
                    let was_reword = pr.borrow().steps[idx].action == RebaseAction::Reword;
                    let _ = pr.borrow_mut().set_action(idx, act);
                    // Reword shows an editable message field: rebuild once the combo's signal
                    // handler has returned.
                    if was_reword != (act == RebaseAction::Reword) {
                        let pr = Rc::clone(&pr);
                        let l = l.clone();
                        let ph = ph.clone();
                        glib::idle_add_local_once(move || rebuild_steps(&l, &pr, &ph));
                    }
                });
            }
            let up = gtk::Button::with_label("↑");
            add_class(&up, "glc-tiny");
            up.set_sensitive(idx > 0);
            {
                let pr = Rc::clone(plan_rc);
                let l = list.clone();
                let ph = msg_placeholder.to_string();
                up.connect_clicked(move |_| {
                    if pr.borrow_mut().reorder(idx, idx - 1).is_ok() {
                        rebuild_steps(&l, &pr, &ph);
                    }
                });
            }
            let dn = gtk::Button::with_label("↓");
            add_class(&dn, "glc-tiny");
            dn.set_sensitive(idx + 1 < len);
            {
                let pr = Rc::clone(plan_rc);
                let l = list.clone();
                let ph = msg_placeholder.to_string();
                dn.connect_clicked(move |_| {
                    if pr.borrow_mut().reorder(idx, idx + 1).is_ok() {
                        rebuild_steps(&l, &pr, &ph);
                    }
                });
            }
            let sha = gtk::Label::new(Some(&step.commit_short));
            add_class(&sha, "glc-mono");
            add_class(&sha, "glc-muted");
            row.pack_start(&combo, false, false, 0);
            row.pack_start(&up, false, false, 0);
            row.pack_start(&dn, false, false, 0);
            row.pack_start(&sha, false, false, 0);
            if step.action == RebaseAction::Reword {
                let entry = gtk::Entry::new();
                entry.set_placeholder_text(Some(msg_placeholder));
                entry.set_text(step.new_message.as_deref().unwrap_or(&step.subject));
                let pr = Rc::clone(plan_rc);
                entry.connect_changed(move |e| {
                    if let Some(st) = pr.borrow_mut().steps.get_mut(idx) {
                        st.new_message = Some(e.text().to_string());
                    }
                });
                row.pack_start(&entry, true, true, 0);
            } else {
                let subj = gtk::Label::new(Some(&step.subject));
                subj.set_halign(gtk::Align::Start);
                subj.set_ellipsize(pango::EllipsizeMode::End);
                row.pack_start(&subj, true, true, 0);
            }
            list.pack_start(&row, false, false, 0);
        }
        list.show_all();
    }
    rebuild_steps(&list, &plan_rc, &app.t("git-rebase-new-message"));

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(&app.t("git-rebase-start"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.show_all();

    let resp = dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept {
        return;
    }
    let plan = plan_rc.borrow().clone();
    match repo.execute_interactive_rebase(&plan) {
        Ok(_) if repo.repo_state() == glcode_vcs::RepoOpState::Rebasing => {
            after_git_op(app, app.t("git-rebase-paused"))
        }
        Ok(_) => after_git_op(
            app,
            app.state
                .borrow()
                .l10n
                .t_args("git-rebase-done", &[("base", &short_base)]),
        ),
        Err(e) => show_git_error(app, &app.t("git-interactive-rebase"), &e.to_string()),
    }
}

pub(crate) fn show_reset_dialog(app: &Rc<App>, target: &str) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &app.t("git-reset-head"), 460, 260);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let entry = gtk::Entry::new();
    entry.set_text(target);
    area.pack_start(&gtk::Label::new(Some("To commit / ref:")), false, false, 0);
    area.pack_start(&entry, false, false, 0);

    let rb_soft = gtk::RadioButton::with_label(&app.t("git-reset-soft"));
    let rb_mixed = gtk::RadioButton::with_label_from_widget(&rb_soft, &app.t("git-reset-mixed"));
    let rb_hard = gtk::RadioButton::with_label_from_widget(&rb_soft, &app.t("git-reset-hard"));
    rb_mixed.set_active(true);

    area.pack_start(&rb_soft, false, false, 0);
    area.pack_start(&rb_mixed, false, false, 0);
    area.pack_start(&rb_hard, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button("Reset", gtk::ResponseType::Accept);
    add_class(&ok, "destructive-action");
    dlg.show_all();

    let resp = dlg.run();
    let tgt = entry.text().trim().to_string();
    let mode = if rb_soft.is_active() {
        ResetMode::Soft
    } else if rb_hard.is_active() {
        ResetMode::Hard
    } else {
        ResetMode::Mixed
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept || tgt.is_empty() {
        return;
    }
    if mode == ResetMode::Hard
        && !confirm_git(
            app,
            &format!("Hard reset HEAD to '{tgt}'?"),
            "All uncommitted changes in tracked files will be permanently lost.",
            "Reset --hard",
            true,
        )
    {
        return;
    }
    match repo.reset(&tgt, mode) {
        Ok(_) => after_git_op(app, format!("Reset ({}) to {tgt}", mode.flag())),
        Err(e) => show_git_error(app, &app.t("git-reset-head"), &e.to_string()),
    }
}

// ----------------------------------------------------------------------------------------
// Stash / Unstash Dialogs
// ----------------------------------------------------------------------------------------

pub(crate) fn show_stash_dialog(app: &Rc<App>) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &app.t("git-stash-changes"), 440, 195);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let msg_entry = gtk::Entry::new();
    msg_entry.set_placeholder_text(Some("Optional stash description…"));
    msg_entry.set_activates_default(true);
    let untracked_cb = gtk::CheckButton::with_label(&app.t("git-stash-untracked"));
    untracked_cb.set_active(true);
    let keep_cb = gtk::CheckButton::with_label(&app.t("git-stash-keep-index"));

    area.pack_start(&gtk::Label::new(Some("Message:")), false, false, 0);
    area.pack_start(&msg_entry, false, false, 0);
    area.pack_start(&untracked_cb, false, false, 0);
    area.pack_start(&keep_cb, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button("Stash", gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();

    let resp = dlg.run();
    let msg = msg_entry.text().trim().to_string();
    let inc_u = untracked_cb.is_active();
    let keep = keep_cb.is_active();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept {
        return;
    }
    match repo.stash_push_options((!msg.is_empty()).then_some(msg.as_str()), inc_u, keep) {
        Ok(out) => after_git_op(app, format!("Stash saved: {}", out.trim())),
        Err(e) => show_git_error(app, &app.t("git-stash-changes"), &e.to_string()),
    }
}

pub(crate) fn show_unstash_dialog(app: &Rc<App>) {
    // Jump directly to the full Stashes tab inside the Git tool window where preview & actions live!
    app.show_bottom(BottomTool::Git, false);
    app.panels.git_panel.show_stashes_tab(app);
}

// ----------------------------------------------------------------------------------------
// Diff, Compare & History Dialogs
// ----------------------------------------------------------------------------------------

/// Opens a rich Diff / Compare modal showing `files` on the left and color-coded unified diff on the right.
pub(crate) fn show_diff_dialog(
    app: &Rc<App>,
    title: &str,
    files: Vec<CommitFileChange>,
    load_patch: impl Fn(&str) -> String + 'static,
    restore_ref: Option<String>,
) {
    let dlg = new_modal_dialog(app, title, 980, 620);
    let area = dlg.content_area();
    area.set_spacing(6);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_position(280);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    let theme = app.state.borrow().theme.clone();
    for f in &files {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&f.path);
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        h.set_margin_start(8);
        h.set_margin_end(8);
        h.set_margin_top(4);
        h.set_margin_bottom(4);
        let badge = gtk::Label::new(None);
        badge.set_markup(&status_badge_markup(f.status, &theme));
        add_class(&badge, "glc-mono");
        let name = gtk::Label::new(Some(&f.path));
        name.set_halign(gtk::Align::Start);
        name.set_ellipsize(pango::EllipsizeMode::Middle);
        h.pack_start(&badge, false, false, 0);
        h.pack_start(&name, true, true, 0);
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
        list.add(&row);
    }
    let left_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    left_sw.add(&list);

    let right_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let diff_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    diff_hdr.set_margin_start(10);
    diff_hdr.set_margin_end(10);
    diff_hdr.set_margin_top(6);
    let diff_file_lbl = gtk::Label::new(None);
    add_class(&diff_file_lbl, "glc-bold");
    add_class(&diff_file_lbl, "glc-mono");
    diff_file_lbl.set_halign(gtk::Align::Start);
    diff_file_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
    let open_btn = gtk::Button::with_label(&app.t("quick-def-open"));
    add_class(&open_btn, "glc-outline");
    add_class(&open_btn, "glc-small");
    diff_hdr.pack_start(&diff_file_lbl, true, true, 0);
    diff_hdr.pack_end(&open_btn, false, false, 0);

    let restore_btn = restore_ref.as_ref().map(|_| {
        let b = gtk::Button::with_label(&app.t("git-restore-file"));
        add_class(&b, "glc-outline");
        add_class(&b, "glc-small");
        diff_hdr.pack_end(&b, false, false, 0);
        b
    });

    let diff_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let right_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    right_sw.add(&diff_content);
    right_box.pack_start(&diff_hdr, false, false, 0);
    right_box.pack_start(&right_sw, true, true, 0);

    paned.pack1(&left_sw, false, false);
    paned.pack2(&right_box, true, false);
    area.pack_start(&paned, true, true, 0);

    let active_path: Rc<std::cell::RefCell<String>> =
        Rc::new(std::cell::RefCell::new(String::new()));
    let loader = Rc::new(load_patch);
    {
        let app = Rc::clone(app);
        let dc = diff_content.clone();
        let lbl = diff_file_lbl.clone();
        let ap = Rc::clone(&active_path);
        let loader = Rc::clone(&loader);
        list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let path = row.widget_name().to_string();
            *ap.borrow_mut() = path.clone();
            lbl.set_text(&path);
            let patch = loader(&path);
            populate_diff_box(
                &app,
                &dc,
                &patch,
                Some(&path),
                HunkActionMode::ReadOnly,
                None,
            );
        });
    }
    {
        let app = Rc::clone(app);
        let ap = Rc::clone(&active_path);
        let dlg_ref = dlg.clone();
        open_btn.connect_clicked(move |_| {
            let path = ap.borrow().clone();
            if !path.is_empty() {
                dlg_ref.response(gtk::ResponseType::Close);
                app.open_file(&path, None);
            }
        });
    }
    if let (Some(btn), Some(rev)) = (restore_btn, restore_ref) {
        let app = Rc::clone(app);
        let ap = Rc::clone(&active_path);
        btn.connect_clicked(move |_| {
            let path = ap.borrow().clone();
            if path.is_empty() {
                return;
            }
            if !confirm_git(
                &app,
                &format!("Restore '{path}' from {rev}?"),
                "Overwrites the current file in your working tree.",
                "Restore",
                true,
            ) {
                return;
            }
            let repo = app.state.borrow().git_repo.clone();
            if let Some(repo) = repo {
                match repo.restore_file_from_ref(&rev, &path) {
                    Ok(()) => after_git_op(&app, format!("Restored '{path}' from {rev}")),
                    Err(e) => show_git_error(&app, "Restore File", &e.to_string()),
                }
            }
        });
    }

    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    dlg.add_button(&app.t("ui-close"), gtk::ResponseType::Close);
    dlg.show_all();
    dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
}

/// Shows working-tree / staged diff for a file (or all modified files when `None`).
pub(crate) fn show_working_diff_dialog(app: &Rc<App>, rel_path: Option<&str>) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    let target = rel_path.map(|r| app.state.borrow().git_repo_rel_path(r));
    let files = match repo.diff_refs("HEAD", None, target.as_deref()) {
        Ok(f) if !f.is_empty() => f,
        _ => {
            if let Some(ref p) = target {
                vec![CommitFileChange {
                    status: FileStatusKind::Modified,
                    path: p.clone(),
                    orig_path: None,
                    additions: None,
                    deletions: None,
                }]
            } else {
                app.state.borrow_mut().status_message = app.t("git-no-diff");
                app.refresh_status();
                return;
            }
        }
    };
    let title = match target.as_deref() {
        Some(p) if !p.is_empty() => format!("Diff: {p} (HEAD ↔ Working Tree)"),
        _ => "Diff: HEAD ↔ Working Tree".to_string(),
    };
    show_diff_dialog(
        app,
        &title,
        files,
        move |p| {
            let patch = repo
                .diff_refs_patch("HEAD", None, Some(p))
                .unwrap_or_default();
            if patch.trim().is_empty() {
                repo.diff_file(p, false)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| repo.diff_file(p, true).ok())
                    .unwrap_or_default()
            } else {
                patch
            }
        },
        None,
    );
}

/// Prompts for a branch or tag and shows the diff between it and the working tree (or `other_ref`).
pub(crate) fn show_compare_with_branch_dialog(app: &Rc<App>, rel_path: Option<&str>) {
    let (repo, branches, tags) = {
        let wb = app.state.borrow();
        (
            wb.git_repo.clone(),
            wb.git_branches.clone(),
            wb.git_tags.clone(),
        )
    };
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &app.t("git-compare-branch"), 440, 150);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    let combo = gtk::ComboBoxText::new();
    for b in &branches {
        combo.append(Some(&b.name), &b.name);
    }
    for t in &tags {
        combo.append(Some(&t.name), &format!("tag: {}", t.name));
    }
    combo.set_active(Some(0));
    area.pack_start(
        &gtk::Label::new(Some("Compare with branch or tag:")),
        false,
        false,
        0,
    );
    area.pack_start(&combo, false, false, 0);
    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button("Compare", gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    dlg.show_all();
    let resp = dlg.run();
    let chosen = combo.active_id().map(|s| s.to_string()).unwrap_or_default();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    if resp != gtk::ResponseType::Accept || chosen.is_empty() {
        return;
    }
    let repo_rel = rel_path.map(|r| app.state.borrow().git_repo_rel_path(r));
    compare_refs(app, &repo, &chosen, None, repo_rel.as_deref());
}

/// Compares `base_ref` against `target_ref` (`None` = Working Tree), optionally scoped to `repo_rel`.
pub(crate) fn compare_refs(
    app: &Rc<App>,
    repo: &glcode_vcs::GitRepo,
    base_ref: &str,
    target_ref: Option<&str>,
    repo_rel: Option<&str>,
) {
    let files = repo
        .diff_refs(base_ref, target_ref, repo_rel)
        .unwrap_or_default();
    if files.is_empty() {
        app.state.borrow_mut().status_message = app.t("git-no-diff");
        app.refresh_status();
        return;
    }
    let rhs = target_ref.unwrap_or("Working Tree");
    let title = format!("Compare: {base_ref} ↔ {rhs}");
    let repo_c = repo.clone();
    let base_s = base_ref.to_string();
    let tgt_s = target_ref.map(str::to_string);
    show_diff_dialog(
        app,
        &title,
        files,
        move |p| {
            repo_c
                .diff_refs_patch(&base_s, tgt_s.as_deref(), Some(p))
                .unwrap_or_default()
        },
        Some(base_ref.to_string()),
    );
}

/// Opens the File / Directory History dialog with per-commit diff preview and one-click restore!
pub(crate) fn show_history_dialog(app: &Rc<App>, workspace_rel: &str) {
    let (repo, repo_rel) = {
        let wb = app.state.borrow();
        (wb.git_repo.clone(), wb.git_repo_rel_path(workspace_rel))
    };
    let Some(repo) = repo else { return };
    let entries = repo.path_history(&repo_rel, 120).unwrap_or_default();
    let display = if repo_rel.is_empty() {
        "Repository"
    } else {
        &repo_rel
    };
    let dlg = new_modal_dialog(
        app,
        &format!("{} — {display}", app.t("git-show-history")),
        960,
        600,
    );
    let area = dlg.content_area();

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_position(390);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    for e in &entries {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&e.hash);
        let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
        v.set_margin_start(10);
        v.set_margin_end(10);
        v.set_margin_top(5);
        v.set_margin_bottom(5);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sha = gtk::Label::new(Some(&e.short_hash));
        add_class(&sha, "glc-mono");
        add_class(&sha, "glc-muted");
        let subj = gtk::Label::new(Some(&e.subject));
        subj.set_halign(gtk::Align::Start);
        subj.set_ellipsize(pango::EllipsizeMode::End);
        top.pack_start(&sha, false, false, 0);
        top.pack_start(&subj, true, true, 0);
        let meta = gtk::Label::new(Some(&format!(
            "{} · {}",
            e.author,
            super::git_graph::format_short_date(&e.date)
        )));
        add_class(&meta, "glc-muted");
        add_class(&meta, "glc-small");
        meta.set_halign(gtk::Align::Start);
        v.pack_start(&top, false, false, 0);
        v.pack_start(&meta, false, false, 0);
        row.add(&v);
        list.add(&row);
    }
    let left_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    left_sw.add(&list);

    let right_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.set_margin_start(10);
    bar.set_margin_end(10);
    bar.set_margin_top(6);
    let compare_local_btn = gtk::Button::with_label(&app.t("git-compare-working"));
    add_class(&compare_local_btn, "glc-outline");
    add_class(&compare_local_btn, "glc-small");
    let restore_btn = gtk::Button::with_label(&app.t("git-restore-file"));
    add_class(&restore_btn, "glc-outline");
    add_class(&restore_btn, "glc-small");
    restore_btn.set_sensitive(!repo_rel.is_empty() && !repo.root().join(&repo_rel).is_dir());
    let jump_btn = gtk::Button::with_label("Show in Graph");
    add_class(&jump_btn, "glc-outline");
    add_class(&jump_btn, "glc-small");
    bar.pack_start(&compare_local_btn, false, false, 0);
    bar.pack_start(&restore_btn, false, false, 0);
    bar.pack_end(&jump_btn, false, false, 0);

    let diff_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let right_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    right_sw.add(&diff_box);
    right_box.pack_start(&bar, false, false, 0);
    right_box.pack_start(&right_sw, true, true, 0);

    paned.pack1(&left_sw, false, false);
    paned.pack2(&right_box, true, false);
    area.pack_start(&paned, true, true, 0);

    let selected_hash: Rc<std::cell::RefCell<String>> =
        Rc::new(std::cell::RefCell::new(String::new()));
    {
        let app = Rc::clone(app);
        let repo = repo.clone();
        let rel = repo_rel.clone();
        let db = diff_box.clone();
        let sh = Rc::clone(&selected_hash);
        list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let hash = row.widget_name().to_string();
            *sh.borrow_mut() = hash.clone();
            let patch = if rel.is_empty() {
                repo.commit_full_diff(&hash).unwrap_or_default()
            } else {
                repo.commit_file_diff(&hash, &rel).unwrap_or_default()
            };
            populate_diff_box(
                &app,
                &db,
                &patch,
                (!rel.is_empty()).then_some(rel.as_str()),
                HunkActionMode::ReadOnly,
                None,
            );
        });
    }
    {
        let app = Rc::clone(app);
        let repo = repo.clone();
        let rel = repo_rel.clone();
        let sh = Rc::clone(&selected_hash);
        let db = diff_box.clone();
        compare_local_btn.connect_clicked(move |_| {
            let hash = sh.borrow().clone();
            if hash.is_empty() {
                return;
            }
            let patch = repo
                .diff_refs_patch(&hash, None, (!rel.is_empty()).then_some(rel.as_str()))
                .unwrap_or_default();
            populate_diff_box(
                &app,
                &db,
                &patch,
                (!rel.is_empty()).then_some(rel.as_str()),
                HunkActionMode::ReadOnly,
                None,
            );
        });
    }
    {
        let app = Rc::clone(app);
        let repo = repo.clone();
        let rel = repo_rel.clone();
        let sh = Rc::clone(&selected_hash);
        restore_btn.connect_clicked(move |_| {
            let hash = sh.borrow().clone();
            if hash.is_empty() || rel.is_empty() {
                return;
            }
            let short: String = hash.chars().take(7).collect();
            if !confirm_git(
                &app,
                &format!("Restore '{rel}' from commit {short}?"),
                "Overwrites the current file in your working tree.",
                "Restore",
                true,
            ) {
                return;
            }
            match repo.restore_file_from_ref(&hash, &rel) {
                Ok(()) => after_git_op(&app, format!("Restored '{rel}' from {short}")),
                Err(e) => show_git_error(&app, "Restore File", &e.to_string()),
            }
        });
    }
    {
        let app = Rc::clone(app);
        let sh = Rc::clone(&selected_hash);
        let dlg_ref = dlg.clone();
        jump_btn.connect_clicked(move |_| {
            let hash = sh.borrow().clone();
            if !hash.is_empty() {
                dlg_ref.response(gtk::ResponseType::Close);
                app.show_bottom(BottomTool::Git, false);
                app.panels.git_panel.show_log_tab(&app);
                app.panels.git_panel.graph.jump_to_hash(&app, &hash);
            }
        });
    }

    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    dlg.add_button(&app.t("ui-close"), gtk::ResponseType::Close);
    dlg.show_all();
    dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
}

// ----------------------------------------------------------------------------------------
// Remotes Management & Clone Dialogs
// ----------------------------------------------------------------------------------------

pub(crate) fn show_remotes_dialog(app: &Rc<App>) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };

    let dlg = new_modal_dialog(app, &app.t("git-manage-remotes"), 560, 320);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.add(&list);
    area.pack_start(&sw, true, true, 0);

    let add_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let name_e = gtk::Entry::new();
    name_e.set_placeholder_text(Some("origin"));
    name_e.set_width_chars(12);
    let url_e = gtk::Entry::new();
    url_e.set_placeholder_text(Some("git@github.com:org/repo.git or https://…"));
    let add_btn = gtk::Button::with_label("Add / Update");
    add_class(&add_btn, "suggested-action");
    add_bar.pack_start(&name_e, false, false, 0);
    add_bar.pack_start(&url_e, true, true, 0);
    add_bar.pack_start(&add_btn, false, false, 0);
    area.pack_start(&add_bar, false, false, 0);

    fn reload_remotes(app: &Rc<App>, repo: &glcode_vcs::GitRepo, list: &gtk::ListBox) {
        for c in list.children() {
            list.remove(&c);
        }
        let scale = list.scale_factor();
        let muted = app.state.borrow().theme.ui.text_muted.clone();
        for r in repo.remotes().unwrap_or_default() {
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            h.set_margin_start(8);
            h.set_margin_end(8);
            h.set_margin_top(5);
            h.set_margin_bottom(5);
            let name = gtk::Label::new(Some(&r.name));
            add_class(&name, "glc-bold");
            let url = gtk::Label::new(Some(&r.fetch_url));
            add_class(&url, "glc-mono");
            add_class(&url, "glc-muted");
            url.set_halign(gtk::Align::Start);
            url.set_ellipsize(pango::EllipsizeMode::Middle);
            let del = gtk::Button::new();
            add_class(&del, "glc-tiny");
            del.add(&icon_image(IconId::Trash, &muted, 13, scale));
            {
                let app = Rc::clone(app);
                let repo = repo.clone();
                let list = list.clone();
                let rname = r.name.clone();
                del.connect_clicked(move |_| {
                    if repo.remove_remote(&rname).is_ok() {
                        after_git_op(&app, format!("Removed remote '{rname}'"));
                        reload_remotes(&app, &repo, &list);
                    }
                });
            }
            h.pack_start(&name, false, false, 0);
            h.pack_start(&url, true, true, 0);
            h.pack_end(&del, false, false, 0);
            list.add(&h);
        }
        list.show_all();
    }
    reload_remotes(app, &repo, &list);

    {
        let app = Rc::clone(app);
        let repo = repo.clone();
        let list = list.clone();
        let ne = name_e.clone();
        let ue = url_e.clone();
        add_btn.connect_clicked(move |_| {
            let n = ne.text().trim().to_string();
            let u = ue.text().trim().to_string();
            if n.is_empty() || u.is_empty() {
                return;
            }
            let exists = repo
                .remotes()
                .unwrap_or_default()
                .iter()
                .any(|r| r.name == n);
            let res = if exists {
                repo.set_remote_url(&n, &u)
            } else {
                repo.add_remote(&n, &u)
            };
            match res {
                Ok(()) => {
                    ne.set_text("");
                    ue.set_text("");
                    after_git_op(&app, format!("Saved remote '{n}'"));
                    reload_remotes(&app, &repo, &list);
                }
                Err(e) => show_git_error(&app, "Remote", &e.to_string()),
            }
        });
    }

    dlg.add_button(&app.t("ui-close"), gtk::ResponseType::Close);
    dlg.show_all();
    dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
}

pub(crate) fn show_clone_dialog(app: &Rc<App>) {
    let dlg = new_modal_dialog(app, &app.t("git-clone"), 520, 210);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let url_e = gtk::Entry::new();
    url_e.set_placeholder_text(Some("https://github.com/org/repo.git or git@…"));
    let dir_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let default_dir = app
        .state
        .borrow()
        .workspace_root
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir_e = gtk::Entry::new();
    dir_e.set_text(&default_dir.to_string_lossy());
    let browse_btn = gtk::Button::with_label("…");
    add_class(&browse_btn, "glc-outline");
    {
        let de = dir_e.clone();
        let win = app.window.clone();
        browse_btn.connect_clicked(move |_| {
            if let Some(p) = super::pick_folder_dialog(&win) {
                de.set_text(&p.to_string_lossy());
            }
        });
    }
    dir_row.pack_start(&dir_e, true, true, 0);
    dir_row.pack_end(&browse_btn, false, false, 0);

    area.pack_start(&gtk::Label::new(Some("Repository URL:")), false, false, 0);
    area.pack_start(&url_e, false, false, 0);
    area.pack_start(&gtk::Label::new(Some("Directory:")), false, false, 0);
    area.pack_start(&dir_row, false, false, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button("Clone", gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.show_all();

    let resp = dlg.run();
    let url = url_e.text().trim().to_string();
    let base = PathBuf::from(dir_e.text().trim());
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept || url.is_empty() {
        return;
    }
    let repo_name = url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("repo")
        .trim_end_matches(".git");
    let dest = if base.exists()
        && base.is_dir()
        && base.read_dir().is_ok_and(|mut d| d.next().is_some())
    {
        base.join(repo_name)
    } else {
        base
    };
    app.state.borrow_mut().status_message = app.t_args("git-cloning", &[("url", &url)]);
    app.refresh_status();
    let dest_c = dest.clone();
    super::bg::run(
        app,
        move || glcode_vcs::GitRepo::clone_repo(&url, &dest_c),
        move |app, res| match res {
            Ok(_) => {
                let msg = app.t_args("git-cloned", &[("path", &dest.display().to_string())]);
                app.state.borrow_mut().status_message = msg;
                app.refresh_status();
                app.open_project_prompt(dest);
            }
            Err(e) => show_git_error(app, &app.t("git-clone"), &e.to_string()),
        },
    );
}

// ----------------------------------------------------------------------------------------
// Merge Conflict Resolver Dialog (backed by `glcode_vcs::parse_conflict_markers`)
// ----------------------------------------------------------------------------------------

pub(crate) fn show_conflict_resolver_dialog(app: &Rc<App>, repo_rel: &str) {
    let repo = app.state.borrow().git_repo.clone();
    let Some(repo) = repo else { return };
    let abs = repo.root().join(repo_rel);
    let Ok(content) = std::fs::read_to_string(&abs) else {
        return;
    };
    let parsed = parse_conflict_markers(&content);
    let conflicts = parsed.conflicts();
    if conflicts.is_empty() {
        app.open_file(repo_rel, None);
        return;
    }

    let dlg = new_modal_dialog(app, &format!("Resolve Conflicts — {repo_rel}"), 760, 520);
    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);

    let choices: Rc<std::cell::RefCell<BTreeMap<usize, ResolutionChoice>>> =
        Rc::new(std::cell::RefCell::new(BTreeMap::new()));
    for c in &conflicts {
        choices.borrow_mut().insert(c.id, ResolutionChoice::Ours);
    }

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    for c in &conflicts {
        let frame = gtk::Frame::new(Some(&format!(
            "Conflict #{} (lines {}–{})",
            c.id + 1,
            c.start_line,
            c.end_line
        )));
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
        inner.set_margin_start(8);
        inner.set_margin_end(8);
        inner.set_margin_top(6);
        inner.set_margin_bottom(6);

        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mk_box = |hdr: &str, txt: &str| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let l = gtk::Label::new(Some(hdr));
            add_class(&l, "glc-section-title");
            l.set_halign(gtk::Align::Start);
            let tv = gtk::TextView::new();
            tv.set_editable(false);
            tv.set_monospace(true);
            if let Some(buf) = tv.buffer() {
                buf.set_text(txt);
            }
            let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
            sw.set_min_content_height(70);
            sw.add(&tv);
            b.pack_start(&l, false, false, 0);
            b.pack_start(&sw, true, true, 0);
            b
        };
        cols.pack_start(
            &mk_box(&format!("Ours ({})", c.ours_label), &c.ours),
            true,
            true,
            0,
        );
        cols.pack_start(
            &mk_box(&format!("Theirs ({})", c.theirs_label), &c.theirs),
            true,
            true,
            0,
        );

        let radio_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let rb_ours = gtk::RadioButton::with_label(&app.t("git-accept-ours"));
        let rb_theirs =
            gtk::RadioButton::with_label_from_widget(&rb_ours, &app.t("git-accept-theirs"));
        let rb_both = gtk::RadioButton::with_label_from_widget(&rb_ours, &app.t("git-accept-both"));
        let cid = c.id;
        {
            let ch = Rc::clone(&choices);
            rb_ours.connect_toggled(move |b| {
                if b.is_active() {
                    ch.borrow_mut().insert(cid, ResolutionChoice::Ours);
                }
            });
        }
        {
            let ch = Rc::clone(&choices);
            rb_theirs.connect_toggled(move |b| {
                if b.is_active() {
                    ch.borrow_mut().insert(cid, ResolutionChoice::Theirs);
                }
            });
        }
        {
            let ch = Rc::clone(&choices);
            rb_both.connect_toggled(move |b| {
                if b.is_active() {
                    ch.borrow_mut().insert(cid, ResolutionChoice::Both);
                }
            });
        }
        radio_row.pack_start(&rb_ours, false, false, 0);
        radio_row.pack_start(&rb_theirs, false, false, 0);
        radio_row.pack_start(&rb_both, false, false, 0);

        inner.pack_start(&cols, true, true, 0);
        inner.pack_start(&radio_row, false, false, 0);
        frame.add(&inner);
        vbox.pack_start(&frame, false, false, 0);
    }

    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.add(&vbox);
    area.pack_start(&sw, true, true, 0);

    dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button("Apply & Stage Resolved File", gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dlg.show_all();

    let resp = dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    if resp != gtk::ResponseType::Accept {
        return;
    }
    let resolved_res = parsed.resolve(&choices.borrow());
    match resolved_res {
        Ok(resolved) => {
            if let Err(e) = std::fs::write(&abs, resolved) {
                show_git_error(app, "Resolve Conflicts", &e.to_string());
                return;
            }
            if let Err(e) = repo.stage_file(repo_rel) {
                show_git_error(app, "Stage Resolved File", &e.to_string());
                return;
            }
            after_git_op(app, format!("Resolved and staged '{repo_rel}'"));
        }
        Err(e) => show_git_error(app, "Resolve Conflicts", &e.to_string()),
    }
}
