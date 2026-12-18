//! Preview of reference updates for rename / move refactorings: edits grouped by file with the
//! old text struck through and the new text highlighted, notes that need manual review, and
//! the choice between updating references, changing only the entry, or cancelling.

use std::collections::{BTreeMap, HashSet};

use glcode_index::refactor::{MovePlan, PlanNote, RefactorPlan, ReferenceEdit};
use gtk::prelude::*;

use super::assets::{icon_image, icon_surface};
use super::style::{add_class, file_type_color};
use super::App;
use crate::icons::IconId;

/// Columns of the plan preview after the icon and the text: the check box of an optional edit,
/// whether the row has one, and the index of the edit in `RefactorPlan::optional_edits`.
const CHECKED: u32 = 2;
const HAS_CHECK: u32 = 3;
const INDEX: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Cancel,
    EntryOnly,
    WithReferences,
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

/// Keeps at most `n` chars from the end (`tail`) or the start of `s`.
fn clip(s: &str, n: usize, tail: bool) -> String {
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    if tail {
        format!("…{}", s.chars().skip(count - n).collect::<String>())
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn edit_markup(e: &ReferenceEdit, muted: &str, removed: &str, added: &str) -> String {
    let line = e.line_text.as_str();
    let col = e.column.min(line.len());
    let (before, after) = if line.is_char_boundary(col) {
        let old_end = (col + e.old_text.len()).min(line.len());
        let after = if line.is_char_boundary(old_end) {
            &line[old_end..]
        } else {
            ""
        };
        (line[..col].trim_start(), after)
    } else {
        ("", "")
    };
    let new_text = e.new_text.trim_start_matches('\n');
    let inserted = e.old_text.is_empty();
    format!(
        "<span foreground='{muted}'>{:>5}</span>  {}<span foreground='{removed}' strikethrough='true'>{}</span><span foreground='{added}' weight='bold'>{}{}</span>{}",
        e.line,
        if inserted { String::new() } else { esc(&clip(before, 70, true)) },
        esc(&e.old_text),
        if inserted { "+ " } else { "" },
        esc(new_text),
        if inserted { String::new() } else { esc(&clip(after, 90, false)) },
    )
}

fn note_text(app: &App, note: &PlanNote) -> String {
    let wb = app.state.borrow();
    let (key, path) = match note {
        PlanNote::RustModuleMoved(p) => ("ref-note-rust-move", p),
        PlanNote::RustCompanion(p) => ("ref-note-rust-companion", p),
        PlanNote::GoFileMovedBetweenPackages(p) => ("ref-note-go-file", p),
        PlanNote::PythonMultiNameImport(p) => ("ref-note-py-multi", p),
        PlanNote::PhpNamespaceChanged(p) => ("ref-note-php-ns", p),
        PlanNote::JvmPackageNotUpdated(p) => ("ref-note-jvm", p),
    };
    wb.l10n.t_args(key, &[("path", path)])
}

/// Shows the preview modally. With no edits (notes only) the choice is "do it" or cancel.
pub(crate) fn show(app: &App, title: &str, plan: &MovePlan, is_move: bool) -> Choice {
    let (muted, removed, added, warn, labels) = {
        let wb = app.state.borrow();
        let t = |k: &str| wb.l10n.t(k);
        let labels = (
            wb.l10n.t_args(
                "ref-summary",
                &[
                    ("refs", &plan.edits.len().to_string()),
                    ("files", &plan.files_affected().to_string()),
                ],
            ),
            t("ui-cancel"),
            t(if is_move {
                "ref-only-move"
            } else {
                "ref-only-rename"
            }),
            t(if is_move {
                "ref-move-update"
            } else {
                "ref-rename-update"
            }),
            t(if is_move {
                "dnd-move"
            } else {
                "fs-rename-title"
            }),
            t("ref-notes"),
        );
        (
            wb.theme.ui.text_muted.clone(),
            wb.theme.ui.error.clone(),
            wb.theme.ui.success.clone(),
            wb.theme.ui.warning.clone(),
            labels,
        )
    };
    let (summary, cancel, only, update, plain, notes_title) = labels;
    let scale = app.window.scale_factor();

    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(title);
    dialog.set_default_size(860, if plan.edits.is_empty() { 260 } else { 540 });
    add_class(&dialog, "glc-refactor-dialog");

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(14);
    body.set_margin_bottom(6);

    let heading = gtk::Label::new(Some(title));
    add_class(&heading, "glc-refactor-title");
    heading.set_halign(gtk::Align::Start);
    heading.set_ellipsize(pango::EllipsizeMode::Middle);
    body.pack_start(&heading, false, false, 0);

    if !plan.edits.is_empty() {
        let sub = gtk::Label::new(Some(&summary));
        add_class(&sub, "glc-muted");
        sub.set_halign(gtk::Align::Start);
        body.pack_start(&sub, false, false, 0);

        let store = gtk::TreeStore::new(&[cairo::Surface::static_type(), String::static_type()]);
        let mut by_file: BTreeMap<&str, Vec<&ReferenceEdit>> = BTreeMap::new();
        for e in &plan.edits {
            by_file.entry(e.rel_path.as_str()).or_default().push(e);
        }
        for (path, edits) in by_file {
            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
            let icon = icon_surface(IconId::FileCode, file_type_color(name), 16, scale);
            let header = format!(
                "<b>{}</b>  <span foreground='{muted}'>{}</span>  <span foreground='{muted}' size='small'>({})</span>",
                esc(name),
                esc(dir),
                edits.len()
            );
            let parent = store.insert_with_values(None, None, &[(0, &icon), (1, &header)]);
            for e in edits {
                let markup = edit_markup(e, &muted, &removed, &added);
                store.insert_with_values(Some(&parent), None, &[(1, &markup)]);
            }
        }
        let tree = gtk::TreeView::with_model(&store);
        add_class(&tree, "glc-refactor-tree");
        tree.set_headers_visible(false);
        tree.set_enable_search(false);
        let col = gtk::TreeViewColumn::new();
        let pix = gtk::CellRendererPixbuf::new();
        pix.set_padding(2, 2);
        TreeViewColumnExt::pack_start(&col, &pix, false);
        TreeViewColumnExt::add_attribute(&col, &pix, "surface", 0);
        let text = gtk::CellRendererText::new();
        text.set_padding(4, 2);
        TreeViewColumnExt::pack_start(&col, &text, true);
        TreeViewColumnExt::add_attribute(&col, &text, "markup", 1);
        tree.append_column(&col);
        tree.expand_all();
        tree.selection().set_mode(gtk::SelectionMode::None);
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        add_class(&scroll, "glc-refactor-scroll");
        scroll.add(&tree);
        scroll.set_vexpand(true);
        body.pack_start(&scroll, true, true, 0);
    }

    if !plan.notes.is_empty() {
        let notes_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        add_class(&notes_box, "glc-refactor-notes");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.pack_start(
            &icon_image(IconId::AlertTriangle, &warn, 16, scale),
            false,
            false,
            0,
        );
        let head_label = gtk::Label::new(Some(&notes_title));
        add_class(&head_label, "glc-bold");
        head.pack_start(&head_label, false, false, 0);
        notes_box.pack_start(&head, false, false, 0);
        for note in &plan.notes {
            let l = gtk::Label::new(Some(&format!("• {}", note_text(app, note))));
            l.set_halign(gtk::Align::Start);
            l.set_xalign(0.0);
            l.set_line_wrap(true);
            l.set_selectable(true);
            notes_box.pack_start(&l, false, false, 0);
        }
        body.pack_start(&notes_box, false, false, 0);
    }

    dialog.add_button(&cancel, gtk::ResponseType::Cancel);
    let ok = if plan.edits.is_empty() {
        dialog.add_button(&plain, gtk::ResponseType::Reject)
    } else {
        dialog.add_button(&only, gtk::ResponseType::Reject);
        dialog.add_button(&update, gtk::ResponseType::Accept)
    };
    add_class(&ok, "suggested-action");
    ok.set_can_default(true);
    ok.grab_default();
    dialog.show_all();
    ok.grab_focus();
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    match resp {
        gtk::ResponseType::Accept => Choice::WithReferences,
        gtk::ResponseType::Reject => Choice::EntryOnly,
        _ => Choice::Cancel,
    }
}

/// Shows a JetBrains-style modal refactoring preview for any `RefactorPlan` (edits across files,
/// created/deleted files, conflicts/unsafe usages, notes). Returns `true` if the user confirms;
/// the optional edits they checked are then part of `plan.edits`.
pub(crate) fn show_refactor_plan(app: &App, plan: &mut RefactorPlan) -> bool {
    let (muted, removed, added, warn, err_color, cancel_lbl, do_lbl, conflicts_hdr, by_name) = {
        let wb = app.state.borrow();
        let t = |k: &str| wb.l10n.t(k);
        (
            wb.theme.ui.text_muted.clone(),
            wb.theme.ui.error.clone(),
            wb.theme.ui.success.clone(),
            wb.theme.ui.warning.clone(),
            wb.theme.ui.error.clone(),
            t("ui-cancel"),
            if plan.conflicts.is_empty() {
                t("refactor-do")
            } else {
                t("refactor-continue-anyway")
            },
            t("refactor-conflicts-title"),
            t("refactor-by-name-only"),
        )
    };
    let scale = app.window.scale_factor();

    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(&plan.title);
    dialog.set_default_size(860, 560);
    add_class(&dialog, "glc-refactor-dialog");

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(14);
    body.set_margin_bottom(6);

    let heading = gtk::Label::new(Some(&plan.title));
    add_class(&heading, "glc-refactor-title");
    heading.set_halign(gtk::Align::Start);
    heading.set_ellipsize(pango::EllipsizeMode::Middle);
    body.pack_start(&heading, false, false, 0);

    let mut summary_parts = Vec::new();
    if !plan.edits.is_empty() {
        summary_parts.push(format!(
            "{} edit(s) in {} file(s)",
            plan.edits.len(),
            plan.files_affected()
        ));
    }
    if !plan.created_files.is_empty() {
        summary_parts.push(format!("+{} new file(s)", plan.created_files.len()));
    }
    if !plan.deleted_files.is_empty() {
        summary_parts.push(format!("-{} deleted file(s)", plan.deleted_files.len()));
    }
    let sub = gtk::Label::new(Some(&summary_parts.join("  ·  ")));
    add_class(&sub, "glc-muted");
    sub.set_halign(gtk::Align::Start);
    body.pack_start(&sub, false, false, 0);

    // Conflicts / Unsafe Usages warning box
    if !plan.conflicts.is_empty() {
        let cbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
        add_class(&cbox, "glc-refactor-conflicts");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.pack_start(
            &icon_image(IconId::AlertTriangle, &err_color, 16, scale),
            false,
            false,
            0,
        );
        let h_lbl = gtk::Label::new(Some(&format!("{conflicts_hdr} ({})", plan.conflicts.len())));
        add_class(&h_lbl, "glc-bold");
        head.pack_start(&h_lbl, false, false, 0);
        cbox.pack_start(&head, false, false, 0);
        for c in plan.conflicts.iter().take(12) {
            let loc = if c.line > 0 {
                format!("{}:{}", c.rel_path, c.line)
            } else {
                c.rel_path.clone()
            };
            let l = gtk::Label::new(Some(&format!("• {loc} — {}", c.message)));
            l.set_halign(gtk::Align::Start);
            l.set_xalign(0.0);
            l.set_line_wrap(true);
            cbox.pack_start(&l, false, false, 0);
        }
        if plan.conflicts.len() > 12 {
            let more = gtk::Label::new(Some(&format!("… and {} more", plan.conflicts.len() - 12)));
            add_class(&more, "glc-muted");
            more.set_halign(gtk::Align::Start);
            cbox.pack_start(&more, false, false, 0);
        }
        body.pack_start(&cbox, false, false, 0);
    }

    // Edits & Created/Deleted files tree
    let store = gtk::TreeStore::new(&[
        cairo::Surface::static_type(),
        String::static_type(),
        bool::static_type(),
        bool::static_type(),
        u32::static_type(),
    ]);
    for (edits, optional) in [(&plan.edits, false), (&plan.optional_edits, true)] {
        let mut by_file: BTreeMap<&str, Vec<(u32, &ReferenceEdit)>> = BTreeMap::new();
        for (i, e) in (0u32..).zip(edits) {
            by_file.entry(e.rel_path.as_str()).or_default().push((i, e));
        }
        for (path, edits) in by_file {
            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
            let icon = icon_surface(IconId::FileCode, file_type_color(name), 16, scale);
            let mut header = format!(
                "<b>{}</b>  <span foreground='{muted}'>{}</span>  <span foreground='{muted}' size='small'>({})</span>",
                esc(name),
                esc(dir),
                edits.len()
            );
            if optional {
                header.push_str(&format!(
                    "  <span foreground='{warn}'>{}</span>",
                    esc(&by_name)
                ));
            }
            let parent = store.insert_with_values(
                None,
                None,
                &[(0, &icon), (1, &header), (HAS_CHECK, &optional)],
            );
            for (i, e) in edits {
                let markup = edit_markup(e, &muted, &removed, &added);
                store.insert_with_values(
                    Some(&parent),
                    None,
                    &[(1, &markup), (HAS_CHECK, &optional), (INDEX, &i)],
                );
            }
        }
    }
    for cf in &plan.created_files {
        let icon = icon_surface(IconId::FileCode, &added, 16, scale);
        let header = format!(
            "<span foreground='{added}' weight='bold'>+ {}</span>",
            esc(&cf.rel_path)
        );
        let parent = store.insert_with_values(None, None, &[(0, &icon), (1, &header)]);
        for (i, line) in cf.content.lines().take(12).enumerate() {
            let markup = format!(
                "<span foreground='{muted}'>{:>5}</span>  <span foreground='{added}'>{}</span>",
                i + 1,
                esc(&clip(line, 110, false))
            );
            store.insert_with_values(Some(&parent), None, &[(1, &markup)]);
        }
    }
    for df in &plan.deleted_files {
        let icon = icon_surface(IconId::Trash, &removed, 16, scale);
        let header = format!(
            "<span foreground='{removed}' strikethrough='true'>{}</span>",
            esc(df)
        );
        store.insert_with_values(None, None, &[(0, &icon), (1, &header)]);
    }

    let tree = gtk::TreeView::with_model(&store);
    add_class(&tree, "glc-refactor-tree");
    tree.set_headers_visible(false);
    tree.set_enable_search(false);
    let col = gtk::TreeViewColumn::new();
    let check = gtk::CellRendererToggle::new();
    TreeViewColumnExt::pack_start(&col, &check, false);
    TreeViewColumnExt::add_attribute(&col, &check, "active", CHECKED as i32);
    TreeViewColumnExt::add_attribute(&col, &check, "visible", HAS_CHECK as i32);
    {
        let store = store.clone();
        check.connect_toggled(move |_, path| toggle_optional(&store, &path));
    }
    let pix = gtk::CellRendererPixbuf::new();
    pix.set_padding(2, 2);
    TreeViewColumnExt::pack_start(&col, &pix, false);
    TreeViewColumnExt::add_attribute(&col, &pix, "surface", 0);
    let text = gtk::CellRendererText::new();
    text.set_padding(4, 2);
    TreeViewColumnExt::pack_start(&col, &text, true);
    TreeViewColumnExt::add_attribute(&col, &text, "markup", 1);
    tree.append_column(&col);
    tree.expand_all();
    tree.selection().set_mode(gtk::SelectionMode::None);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    add_class(&scroll, "glc-refactor-scroll");
    scroll.add(&tree);
    scroll.set_vexpand(true);
    body.pack_start(&scroll, true, true, 0);

    if !plan.notes.is_empty() {
        let notes_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
        add_class(&notes_box, "glc-refactor-notes");
        for note in &plan.notes {
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            h.pack_start(
                &icon_image(IconId::AlertTriangle, &warn, 14, scale),
                false,
                false,
                0,
            );
            let l = gtk::Label::new(Some(note));
            l.set_halign(gtk::Align::Start);
            l.set_xalign(0.0);
            l.set_line_wrap(true);
            h.pack_start(&l, true, true, 0);
            notes_box.pack_start(&h, false, false, 0);
        }
        body.pack_start(&notes_box, false, false, 0);
    }

    dialog.add_button(&cancel_lbl, gtk::ResponseType::Cancel);
    let ok = dialog.add_button(&do_lbl, gtk::ResponseType::Accept);
    add_class(
        &ok,
        if plan.conflicts.is_empty() {
            "suggested-action"
        } else {
            "destructive-action"
        },
    );
    ok.set_can_default(true);
    ok.grab_default();
    dialog.show_all();
    ok.grab_focus();
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    if resp != gtk::ResponseType::Accept {
        return false;
    }
    let mut picked = HashSet::new();
    store.foreach(|_, path, row| {
        if path.depth() == 2 && is_set(&store, row, CHECKED) {
            picked.insert(
                store
                    .value(row, INDEX as i32)
                    .get::<u32>()
                    .unwrap_or(u32::MAX),
            );
        }
        false
    });
    let optional = (0u32..).zip(std::mem::take(&mut plan.optional_edits));
    plan.edits
        .extend(optional.filter_map(|(i, e)| picked.contains(&i).then_some(e)));
    true
}

fn is_set(store: &gtk::TreeStore, row: &gtk::TreeIter, column: u32) -> bool {
    store.value(row, column as i32).get().unwrap_or(false)
}

/// Flips the check box of an optional edit, or of all optional edits of a file.
fn toggle_optional(store: &gtk::TreeStore, path: &gtk::TreePath) {
    let row = store.iter(path);
    let Some(row) = row.filter(|row| is_set(store, row, HAS_CHECK)) else {
        return;
    };
    let checked = !is_set(store, &row, CHECKED);
    store.set_value(&row, CHECKED, &checked.to_value());
    let edits = |file: gtk::TreeIter| {
        let count = store.iter_n_children(Some(&file));
        (0..count).filter_map(move |i| store.iter_nth_child(Some(&file), i))
    };
    match store.iter_parent(&row) {
        // The box of the file is checked when all its edits are.
        Some(file) => {
            let all = edits(file).all(|edit| is_set(store, &edit, CHECKED));
            store.set_value(&file, CHECKED, &all.to_value());
        }
        None => edits(row).for_each(|edit| store.set_value(&edit, CHECKED, &checked.to_value())),
    }
}
