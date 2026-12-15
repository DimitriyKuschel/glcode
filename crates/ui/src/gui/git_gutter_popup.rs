//! Interactive Left-Gutter VCS Diff Hunk Popover (clean-room Line Status Tracker).
//!
//! Clicking any green/blue/red change bar in the editor's left gutter opens this floating
//! popover anchored right at that hunk, highlighting the hunk lines in the editor and providing:
//! - Previous / Next Change navigation (`↑` / `↓`)
//! - Single-hunk Rollback Lines (`↺`, undoable via `Ctrl+Z`, works even before saving!)
//! - Full Show Diff dialog (`⇄`)
//! - Copy Old Text to clipboard (`⧉`)
//! - Stage Hunk (`+`)
//! - Inline Quick Commit (`Commit this change…` + Commit button)
//! - Monospace preview of original `HEAD` lines (for Modified/Deleted) or added lines.

use std::cell::RefCell;
use std::rc::Rc;

use glcode_vcs::{
    find_gutter_change, parse_unified_diff, CommitOptions, GutterChangeKind, GutterDiffHunk,
};
use gtk::prelude::*;

use super::assets::icon_image;
use super::git_dialogs::{after_git_op, show_git_error, show_working_diff_dialog};
use super::style::add_class;
use super::App;
use crate::icons::IconId;

thread_local! {
    static ACTIVE_GUTTER_POP: RefCell<Option<gtk::Popover>> = const { RefCell::new(None) };
}

/// Closes any currently visible gutter hunk popover.
pub(crate) fn hide() {
    ACTIVE_GUTTER_POP.with(|slot| {
        if let Some(pop) = slot.borrow_mut().take() {
            pop.popdown();
        }
    });
}

/// Opens the interactive VCS Hunk Tracker popover anchored at `anchor_rect` on `canvas`
/// for `hunk_idx` inside open tab `tab_idx`.
pub(crate) fn show_hunk_popover(
    app: &Rc<App>,
    canvas: &gtk::DrawingArea,
    is_primary: bool,
    tab_idx: usize,
    hunk_idx: usize,
    anchor_rect: gdk::Rectangle,
) {
    hide();

    let (hunk, total_hunks, rel_path, old_lines, new_lines, theme) = {
        let wb = app.state.borrow();
        let Some(tab) = wb.open_tabs.get(tab_idx) else {
            return;
        };
        let Some(hunk) = tab.gutter_diff.get(hunk_idx).cloned() else {
            return;
        };
        let total_hunks = tab.gutter_diff.len();
        let old_lines = wb.gutter_hunk_old_lines(tab_idx, &hunk);
        let new_lines: Vec<String> = if hunk.kind == GutterChangeKind::Deleted {
            Vec::new()
        } else {
            let s0 = hunk.start_line.saturating_sub(1) as usize;
            let e0 = (hunk.end_line.saturating_sub(1) as usize)
                .min(tab.doc.buffer.line_count().saturating_sub(1));
            (s0..=e0)
                .map(|l| {
                    tab.doc
                        .buffer
                        .line(l)
                        .trim_end_matches(['\r', '\n'])
                        .to_string()
                })
                .collect()
        };
        (
            hunk,
            total_hunks,
            tab.rel_path.clone(),
            old_lines,
            new_lines,
            wb.theme.clone(),
        )
    };

    // Highlight the hunk's lines inside the editor while the popover is open!
    app.editor.set_active_diff_hunk(Some((tab_idx, hunk_idx)));
    app.editor.canvas.queue_draw();
    if app.editor.split_box.is_visible() {
        app.editor.split_canvas.queue_draw();
    }

    let pop = super::one_shot_popover(canvas);
    pop.set_pointing_to(&anchor_rect);
    pop.set_position(gtk::PositionType::Bottom);
    add_class(&pop, "glc-gutter-diff-pop");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    root.set_margin_start(4);
    root.set_margin_end(4);
    root.set_margin_top(2);
    root.set_margin_bottom(2);

    // ---- Row 1: Action Toolbar + Inline Quick-Commit Input ----
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    let scale = canvas.scale_factor();
    let muted = theme.ui.text_muted.as_str();
    let accent = theme.ui.accent.as_str();

    let mk_icon_btn = |icon: IconId, color: &str, tip: &str| {
        let b = gtk::Button::new();
        add_class(&b, "glc-icon");
        b.set_relief(gtk::ReliefStyle::None);
        b.set_can_focus(false);
        b.set_tooltip_text(Some(tip));
        b.add(&icon_image(icon, color, 14, scale));
        b
    };

    // 1. Prev / Next Change
    let prev_btn = mk_icon_btn(IconId::ArrowUp, muted, &app.t("git-hunk-prev"));
    let next_btn = mk_icon_btn(IconId::ArrowDown, muted, &app.t("git-hunk-next"));
    prev_btn.set_sensitive(total_hunks > 1);
    next_btn.set_sensitive(total_hunks > 1);

    {
        let a = Rc::clone(app);
        let c = canvas.clone();
        prev_btn.connect_clicked(move |_| {
            let prev = if hunk_idx == 0 {
                total_hunks.saturating_sub(1)
            } else {
                hunk_idx - 1
            };
            jump_to_hunk_and_show(&a, &c, is_primary, tab_idx, prev);
        });
    }
    {
        let a = Rc::clone(app);
        let c = canvas.clone();
        next_btn.connect_clicked(move |_| {
            let next = (hunk_idx + 1) % total_hunks.max(1);
            jump_to_hunk_and_show(&a, &c, is_primary, tab_idx, next);
        });
    }

    // 2. Rollback Lines (single-hunk undoable revert!)
    let rollback_tip = format!(
        "{} ({})",
        app.t("git-hunk-rollback"),
        app.shortcut_for("glcode.gitRollback")
    );
    let rollback_btn = mk_icon_btn(IconId::Undo, muted, &rollback_tip);
    {
        let a = Rc::clone(app);
        let p = pop.clone();
        rollback_btn.connect_clicked(move |_| {
            p.popdown();
            let res = a.state.borrow_mut().rollback_gutter_hunk(tab_idx, hunk_idx);
            match res {
                Ok(true) => {
                    a.after_edit();
                    a.editor.canvas.queue_draw();
                    if a.editor.split_box.is_visible() {
                        a.editor.split_canvas.queue_draw();
                    }
                }
                Ok(false) => {}
                Err(e) => show_git_error(&a, &a.t("git-hunk-rollback"), &e),
            }
        });
    }

    // 3. Show Diff
    let diff_btn = mk_icon_btn(IconId::GitDiff, muted, &app.t("git-show-diff"));
    {
        let a = Rc::clone(app);
        let p = pop.clone();
        let rel = rel_path.clone();
        diff_btn.connect_clicked(move |_| {
            p.popdown();
            show_working_diff_dialog(&a, Some(&rel));
        });
    }

    // 4. Copy Old Text (or Added text for pure Added hunks)
    let copy_btn = mk_icon_btn(IconId::Copy, muted, &app.t("git-hunk-copy-old"));
    {
        let a = Rc::clone(app);
        let p = pop.clone();
        let txt = if !old_lines.is_empty() {
            old_lines.join("\n")
        } else {
            new_lines.join("\n")
        };
        copy_btn.set_sensitive(!txt.is_empty());
        copy_btn.connect_clicked(move |_| {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&txt);
            a.state.borrow_mut().status_message = a.t("git-hunk-copied");
            a.refresh_status();
            p.popdown();
        });
    }

    // 5. Stage Hunk
    let stage_btn = mk_icon_btn(IconId::Plus, muted, &app.t("git-stage-hunk"));
    {
        let a = Rc::clone(app);
        let p = pop.clone();
        let h = hunk.clone();
        let rel = rel_path.clone();
        stage_btn.connect_clicked(move |_| {
            p.popdown();
            match stage_editor_hunk(&a, tab_idx, &rel, &h) {
                Ok(()) => after_git_op(&a, format!("Staged hunk in {rel}")),
                Err(e) => show_git_error(&a, &a.t("git-stage-hunk"), &e),
            }
        });
    }

    // 6. Inline Quick Commit (`Commit this change…` + Send/Commit button)
    let commit_entry = gtk::Entry::new();
    commit_entry.set_placeholder_text(Some(&app.t("git-hunk-commit-placeholder")));
    commit_entry.set_width_chars(24);
    add_class(&commit_entry, "glc-git-filter");

    let commit_btn = mk_icon_btn(IconId::GitCommit, accent, &app.t("git-hunk-commit-btn"));
    {
        let run_quick_commit = {
            let a = Rc::clone(app);
            let p = pop.clone();
            let e = commit_entry.clone();
            let h = hunk.clone();
            let rel = rel_path.clone();
            Rc::new(move || {
                let msg = e.text().trim().to_string();
                if msg.is_empty() {
                    return;
                }
                p.popdown();
                match quick_commit_hunk(&a, tab_idx, &rel, &h, &msg) {
                    Ok(short) => after_git_op(&a, format!("Committed change ({short})")),
                    Err(err) => show_git_error(&a, &a.t("git-commit"), &err),
                }
            })
        };
        let r1 = Rc::clone(&run_quick_commit);
        commit_btn.connect_clicked(move |_| r1());
        let r2 = Rc::clone(&run_quick_commit);
        commit_entry.connect_activate(move |_| r2());
    }

    bar.pack_start(&prev_btn, false, false, 0);
    bar.pack_start(&next_btn, false, false, 0);
    bar.pack_start(
        &gtk::Separator::new(gtk::Orientation::Vertical),
        false,
        false,
        2,
    );
    bar.pack_start(&rollback_btn, false, false, 0);
    bar.pack_start(&diff_btn, false, false, 0);
    bar.pack_start(&copy_btn, false, false, 0);
    bar.pack_start(&stage_btn, false, false, 0);
    bar.pack_start(
        &gtk::Separator::new(gtk::Orientation::Vertical),
        false,
        false,
        2,
    );
    bar.pack_start(&commit_entry, true, true, 0);
    bar.pack_start(&commit_btn, false, false, 0);
    root.pack_start(&bar, false, false, 0);

    // ---- Row 2: Compact Hunk Status Meta Line ----
    let (kind_label, kind_col) = match hunk.kind {
        GutterChangeKind::Added => (app.t("git-hunk-added"), theme.ui.git_added.as_str()),
        GutterChangeKind::Modified => (app.t("git-hunk-modified"), theme.ui.git_modified.as_str()),
        GutterChangeKind::Deleted => (app.t("git-hunk-deleted"), theme.ui.git_deleted.as_str()),
    };
    let range_txt = if hunk.kind == GutterChangeKind::Deleted {
        format!("−{} lines", hunk.old_count)
    } else if hunk.start_line == hunk.end_line {
        format!("line {}", hunk.start_line)
    } else {
        format!("lines {}–{}", hunk.start_line, hunk.end_line)
    };
    let meta = gtk::Label::new(None);
    meta.set_markup(&format!(
        "<span foreground='{kind_col}' weight='bold'>{kind_label}</span>  <span foreground='{muted}' size='small'>{range_txt}  ·  {}/{total_hunks}</span>",
        hunk_idx + 1
    ));
    meta.set_halign(gtk::Align::Start);
    meta.set_margin_start(4);
    root.pack_start(&meta, false, false, 0);

    // ---- Row 3: Original HEAD Lines Preview (for Modified / Deleted) ----
    if !old_lines.is_empty() {
        let tv = gtk::TextView::new();
        tv.set_editable(false);
        tv.set_cursor_visible(false);
        tv.set_monospace(true);
        tv.set_left_margin(6);
        tv.set_right_margin(8);
        tv.set_top_margin(4);
        tv.set_bottom_margin(4);
        tv.set_wrap_mode(gtk::WrapMode::None);
        if let Some(buf) = tv.buffer() {
            if let Some(table) = buf.tag_table() {
                let del_tag = gtk::TextTag::new(Some("del"));
                del_tag.set_foreground(Some(&theme.ui.git_deleted));
                del_tag.set_paragraph_background(Some("rgba(235, 87, 87, 0.14)"));
                table.add(&del_tag);
                let num_tag = gtk::TextTag::new(Some("num"));
                num_tag.set_foreground(Some(muted));
                table.add(&num_tag);
            }
            for (i, line) in old_lines.iter().take(40).enumerate() {
                let ln = hunk.old_start_line as usize + i;
                let nl = if i + 1 < old_lines.len().min(40) {
                    "\n"
                } else {
                    ""
                };
                let s0 = buf.end_iter().offset();
                let mut e0 = buf.end_iter();
                buf.insert(&mut e0, &format!("{ln:>4} "));
                let s1 = buf.end_iter().offset();
                let mut e1 = buf.end_iter();
                buf.insert(&mut e1, &format!("- {line}{nl}"));
                let s2 = buf.end_iter().offset();
                buf.apply_tag_by_name("num", &buf.iter_at_offset(s0), &buf.iter_at_offset(s1));
                buf.apply_tag_by_name("del", &buf.iter_at_offset(s0), &buf.iter_at_offset(s2));
            }
            if old_lines.len() > 40 {
                let mut end = buf.end_iter();
                buf.insert(
                    &mut end,
                    &format!("\n… +{} more lines", old_lines.len() - 40),
                );
            }
        }
        let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        let desired_h = ((old_lines.len().min(12) as i32) * 19 + 14).clamp(32, 240);
        sw.set_min_content_height(desired_h);
        sw.set_max_content_height(240);
        sw.set_min_content_width(420);
        sw.add(&tv);
        let frame = gtk::Frame::new(None);
        add_class(&frame, "glc-sql-frame");
        frame.add(&sw);
        root.pack_start(&frame, true, true, 0);
    }

    // Clear editor active hunk highlight when popover dismisses!
    {
        let a = Rc::clone(app);
        pop.connect_closed(move |p| {
            // Forget the popover (it is destroyed after closing). `hide()` may be closing it
            // while it holds the slot, hence `try_borrow_mut`.
            ACTIVE_GUTTER_POP.with(|slot| {
                if let Ok(mut slot) = slot.try_borrow_mut() {
                    if slot.as_ref() == Some(p) {
                        slot.take();
                    }
                }
            });
            a.editor.set_active_diff_hunk(None);
            a.editor.canvas.queue_draw();
            if a.editor.split_box.is_visible() {
                a.editor.split_canvas.queue_draw();
            }
        });
    }

    pop.add(&root);
    pop.show_all();
    pop.popup();
    ACTIVE_GUTTER_POP.with(|slot| *slot.borrow_mut() = Some(pop));
}

fn jump_to_hunk_and_show(
    app: &Rc<App>,
    canvas: &gtk::DrawingArea,
    is_primary: bool,
    tab_idx: usize,
    next_hunk_idx: usize,
) {
    let target_line = {
        let mut wb = app.state.borrow_mut();
        let Some(tab) = wb.open_tabs.get_mut(tab_idx) else {
            return;
        };
        let Some(h) = tab.gutter_diff.get(next_hunk_idx) else {
            return;
        };
        let line0 = h.start_line.saturating_sub(1) as usize;
        let off = tab
            .doc
            .buffer
            .line_to_byte(line0.min(tab.doc.buffer.line_count().saturating_sub(1)));
        tab.doc.cursors = glcode_editor::CursorSet::new(off);
        if is_primary {
            tab.scroll_line = line0.saturating_sub(4);
        }
        line0
    };
    if !is_primary {
        app.editor
            .set_split_scroll_line(target_line.saturating_sub(4));
    }
    app.after_cursor_move(false);
    app.editor.canvas.queue_draw();
    if app.editor.split_box.is_visible() {
        app.editor.split_canvas.queue_draw();
    }
    if let Some(rect) =
        app.editor
            .hunk_anchor_rect(&app.state.borrow(), is_primary, tab_idx, next_hunk_idx)
    {
        show_hunk_popover(app, canvas, is_primary, tab_idx, next_hunk_idx, rect);
    }
}

/// Saves the tab if dirty and stages ONLY the change shown by `gutter_hunk` (or stages the
/// whole file if untracked).
fn stage_editor_hunk(
    app: &Rc<App>,
    tab_idx: usize,
    rel_path: &str,
    gutter_hunk: &GutterDiffHunk,
) -> Result<(), String> {
    let (repo, repo_rel, head) = {
        let mut wb = app.state.borrow_mut();
        let mut head = String::new();
        if let Some(tab) = wb.open_tabs.get_mut(tab_idx) {
            if tab.doc.dirty {
                tab.doc.save().map_err(|e| format!("save failed: {e}"))?;
            }
            // The text the gutter was computed against.
            head = tab.vcs_base_text.clone().unwrap_or_default();
        }
        let repo = wb.git_repo.clone().ok_or_else(|| wb.l10n.t("ui-not-git"))?;
        let repo_rel = wb.git_repo_rel_path(rel_path);
        (repo, repo_rel, head)
    };

    // Untracked file -> stage whole file
    let status = repo.status().unwrap_or_default();
    if status.iter().any(|s| s.path == repo_rel && s.is_untracked) {
        repo.stage_file(&repo_rel).map_err(|e| e.to_string())?;
        return Ok(());
    }

    let raw_diff = repo
        .diff_file(&repo_rel, false)
        .map_err(|e| e.to_string())?;
    let parsed = parse_unified_diff(&raw_diff);
    // Stage only the changes of the worktree-vs-index diff that make up the clicked gutter
    // change, not the whole git hunk: it can hold several nearby changes. Never fall back to
    // "the first hunk" or "the whole file": that would stage a different change than the one
    // the user is looking at.
    // Decoded like `git diff` output, so that non-UTF-8 files compare alike.
    let worktree = std::fs::read(repo.root().join(&repo_rel))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let matched = parsed
        .first()
        .and_then(|file_diff| find_gutter_change(&file_diff.hunks, gutter_hunk, &head, &worktree));
    match matched {
        Some((uh, lines)) => repo
            .stage_hunk(&repo_rel, uh, Some(&lines))
            .map_err(|e| e.to_string()),
        None => Err(app.t("git-hunk-not-found")),
    }
}

fn quick_commit_hunk(
    app: &Rc<App>,
    tab_idx: usize,
    rel_path: &str,
    gutter_hunk: &GutterDiffHunk,
    message: &str,
) -> Result<String, String> {
    let repo = app
        .state
        .borrow()
        .git_repo
        .clone()
        .ok_or_else(|| app.t("ui-not-git"))?;
    // `git commit` commits the whole index: refuse when something else is already staged,
    // otherwise "commit this change" would silently include unrelated work.
    let staged = repo
        .run_git(&["diff", "--cached", "--name-only"])
        .map_err(|e| e.to_string())?;
    if !staged.trim().is_empty() {
        return Err(app.t("git-quick-commit-staged"));
    }
    stage_editor_hunk(app, tab_idx, rel_path, gutter_hunk)?;
    let hash = repo
        .commit(&CommitOptions::new(message))
        .map_err(|e| e.to_string())?;
    Ok(hash.chars().take(7).collect())
}
