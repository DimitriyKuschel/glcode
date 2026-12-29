//! JetBrains Quick Popups & Switchers:
//! - Context Actions / Intentions (`Alt+Enter` & gutter lightbulb)
//! - File Structure Popup (`Ctrl+F12`) with CamelHump filter
//! - Recent Files & Tool Windows Switcher (`Ctrl+E`)
//! - Show Usages Popup (`Ctrl+Alt+F7` & `Ctrl+B` on declaration)
//! - Quick Definition Preview (`Ctrl+Shift+I`)
//! - Mnemonic Bookmark Chooser (`Ctrl+F11`, `0-9` & `A-Z` grid with instant keypress)
//! - Show Bookmarks Popup (`Shift+F11`)
//! - Surround With (`Ctrl+Alt+T`), Insert Live Template (`Ctrl+J`), Generate (`Alt+Insert`)
//! - LSP Server Status Popover (status bar widget)

use std::rc::Rc;

use glcode_editor::{GenerateKind, LiveTemplateEngine, OutlineKind, SurroundKind};
use glcode_index::search::camel_hump_match;
use gtk::prelude::*;

use super::assets::icon_image;
use super::editor;
use super::panels;
use super::refactor_ui;
use super::style::{add_class, file_type_color};
use super::{App, BottomTool, LeftTool};
use crate::code_sense::{self, ContextActionKind, GotoResult, UsageHit, UsageKind};
use crate::icons::IconId;

fn make_caret_popover(app: &App) -> gtk::Popover {
    let pop = super::one_shot_popover(app.editor.pane_canvas());
    pop.set_modal(true);
    pop.set_position(gtk::PositionType::Bottom);
    pop.set_constrain_to(gtk::PopoverConstraint::Window);
    add_class(&pop, "glc-cs-pop");
    if let Some(rect) = app.editor.caret_rect(&app.state.borrow()) {
        pop.set_pointing_to(&rect);
    }
    pop
}

/// JetBrains `Alt+Enter` — Show Context Actions (Quick Fixes, Intentions, Refactorings).
pub(crate) fn show_context_actions(app: &Rc<App>) {
    let actions = {
        app.state.borrow_mut().ensure_lsp_synced();
        let wb = app.state.borrow();
        code_sense::context_actions_at_caret(&wb)
    };
    if actions.is_empty() {
        app.state.borrow_mut().status_message = app.t("status-no-context-actions");
        app.refresh_status();
        return;
    }

    let in_split = app.editor.editing_split.get();
    let pop = make_caret_popover(app);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_size_request(360, -1);

    let hdr = gtk::Label::new(Some(&app.t("context-actions-title")));
    add_class(&hdr, "glc-section-title");
    hdr.set_halign(gtk::Align::Start);
    hdr.set_margin_start(12);
    hdr.set_margin_top(8);
    hdr.set_margin_bottom(4);
    vbox.pack_start(&hdr, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");

    let theme = app.state.borrow().theme.clone();
    let scale = app.window.scale_factor();
    for (idx, act) in actions.iter().enumerate() {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.set_margin_top(2);
        h.set_margin_bottom(2);
        let (icon, color) = match act.kind {
            ContextActionKind::QuickFix => (IconId::Lightbulb, theme.ui.error.as_str()),
            ContextActionKind::Intention => (IconId::Lightbulb, theme.ui.warning.as_str()),
            ContextActionKind::Refactor => (IconId::Wrench, theme.ui.accent.as_str()),
        };
        h.pack_start(&icon_image(icon, color, 14, scale), false, false, 0);
        let title = gtk::Label::new(Some(&act.title));
        title.set_halign(gtk::Align::Start);
        title.set_ellipsize(pango::EllipsizeMode::End);
        h.pack_start(&title, true, true, 0);
        if !act.detail.is_empty() {
            let det = gtk::Label::new(None);
            det.set_markup(&format!(
                "<span foreground='{}' size='small'>{}</span>",
                theme.ui.text_muted,
                glib::markup_escape_text(&act.detail)
            ));
            h.pack_end(&det, false, false, 0);
        }
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&h);
        list.add(&row);
    }

    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_max_content_height(320);
    scroll.set_propagate_natural_height(true);
    scroll.add(&list);
    vbox.pack_start(&scroll, true, true, 4);
    vbox.show_all();
    pop.add(&vbox);

    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    let acts_rc = Rc::new(actions);
    let execute = {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let acts = Rc::clone(&acts_rc);
        Rc::new(move |idx: usize| {
            pop_c.popdown();
            let Some(act) = acts.get(idx) else { return };
            editor::run_in_pane(&app, in_split, || {
                let applied = app
                    .state
                    .borrow_mut()
                    .apply_context_action(act)
                    .unwrap_or(false);
                if applied {
                    app.refresh_all();
                    app.editor.pane_canvas().grab_focus();
                } else if let Some(ref_id) = act.refactor_action {
                    refactor_ui::run_refactor_action(&app, ref_id);
                }
            });
        })
    };

    {
        let exec = Rc::clone(&execute);
        list.connect_row_activated(move |_, row| {
            if let Ok(idx) = row.widget_name().parse::<usize>() {
                exec(idx);
            }
        });
    }
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let list_c = list.clone();
        let exec = Rc::clone(&execute);
        pop.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            match ev.keyval() {
                key::Escape => {
                    pop_c.popdown();
                    editor::run_in_pane(&app, in_split, || app.editor.pane_canvas().grab_focus());
                    glib::Propagation::Stop
                }
                key::Return | key::KP_Enter => {
                    let idx = list_c
                        .selected_row()
                        .and_then(|r| r.widget_name().parse::<usize>().ok())
                        .unwrap_or(0);
                    exec(idx);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }

    pop.popup();
    list.grab_focus();
}

/// JetBrains `Ctrl+F12` — File Structure Popup with live CamelHump filter.
pub(crate) fn show_file_structure(app: &Rc<App>) {
    let (file_name, items) = {
        let wb = app.state.borrow();
        let Some(tab) = wb.active_tab() else { return };
        (tab.rel_path.clone(), tab.doc.outline())
    };
    if items.is_empty() {
        app.state.borrow_mut().status_message = app.t("ui-empty-structure");
        app.refresh_status();
        return;
    }

    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(&format!("{} — {}", app.t("panel-structure"), file_name));
    dialog.set_default_size(480, 440);

    let body = dialog.content_area();
    body.set_spacing(6);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_top(10);
    body.set_margin_bottom(10);

    let filter = gtk::Entry::new();
    filter.set_placeholder_text(Some(&app.t("ui-search-placeholder")));
    body.pack_start(&filter, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    add_class(&scroll, "glc-refactor-scroll");
    scroll.add(&list);
    body.pack_start(&scroll, true, true, 0);

    let theme = app.state.borrow().theme.clone();
    let items_rc = Rc::new(items);
    let populate = {
        let list_c = list.clone();
        let items_c = Rc::clone(&items_rc);
        let theme_c = theme.clone();
        Rc::new(move |q: &str| {
            for c in list_c.children() {
                list_c.remove(&c);
            }
            for item in items_c.iter() {
                if !q.is_empty() && camel_hump_match(q, &item.name).is_none() {
                    continue;
                }
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                h.set_margin_start(6);
                h.set_margin_end(6);
                h.set_margin_top(3);
                h.set_margin_bottom(3);
                let (badge, color) = match item.kind {
                    OutlineKind::Function => ("ƒ", theme_c.syntax.function.as_str()),
                    OutlineKind::Method => ("m", theme_c.syntax.function.as_str()),
                    OutlineKind::Struct | OutlineKind::Class => {
                        ("S", theme_c.syntax.type_name.as_str())
                    }
                    OutlineKind::Interface | OutlineKind::Trait => ("I", theme_c.ui.info.as_str()),
                    OutlineKind::Enum => ("E", theme_c.syntax.type_name.as_str()),
                    OutlineKind::Const => ("c", theme_c.syntax.constant.as_str()),
                    _ => ("•", theme_c.ui.text_muted.as_str()),
                };
                let b = gtk::Label::new(None);
                add_class(&b, "glc-cs-badge");
                b.set_markup(&format!(
                    "<span foreground='{color}' weight='bold'>{badge}</span>"
                ));
                h.pack_start(&b, false, false, 0);

                let name = gtk::Label::new(Some(&item.name));
                add_class(&name, "glc-mono");
                name.set_halign(gtk::Align::Start);
                h.pack_start(&name, true, true, 0);

                let ln = gtk::Label::new(None);
                ln.set_markup(&format!(
                    "<span foreground='{}' size='small'>:{}</span>",
                    theme_c.ui.text_muted,
                    item.start_line + 1
                ));
                h.pack_end(&ln, false, false, 0);

                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&(item.start_line + 1).to_string());
                row.add(&h);
                list_c.add(&row);
            }
            list_c.show_all();
            if let Some(first) = list_c.row_at_index(0) {
                list_c.select_row(Some(&first));
            }
        })
    };

    populate("");
    {
        let pop_fn = Rc::clone(&populate);
        filter.connect_changed(move |e| pop_fn(&e.text()));
    }
    let chosen_line: Rc<std::cell::Cell<Option<u32>>> = Rc::new(std::cell::Cell::new(None));
    {
        let dlg = dialog.clone();
        let ch = Rc::clone(&chosen_line);
        list.connect_row_activated(move |_, row| {
            if let Ok(l) = row.widget_name().parse::<u32>() {
                ch.set(Some(l));
                dlg.response(gtk::ResponseType::Accept);
            }
        });
    }
    {
        let dlg = dialog.clone();
        let list_c = list.clone();
        let ch = Rc::clone(&chosen_line);
        filter.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            match ev.keyval() {
                key::Escape => {
                    dlg.response(gtk::ResponseType::Cancel);
                    glib::Propagation::Stop
                }
                key::Down | key::Up => {
                    let count = list_c.children().len() as i32;
                    if count > 0 {
                        let cur = list_c.selected_row().map(|r| r.index()).unwrap_or(0);
                        let delta = if ev.keyval() == key::Down { 1 } else { -1 };
                        let next = (cur + delta).rem_euclid(count);
                        if let Some(row) = list_c.row_at_index(next) {
                            list_c.select_row(Some(&row));
                        }
                    }
                    glib::Propagation::Stop
                }
                key::Return | key::KP_Enter => {
                    if let Some(l) = list_c
                        .selected_row()
                        .and_then(|r| r.widget_name().parse::<u32>().ok())
                    {
                        ch.set(Some(l));
                        dlg.response(gtk::ResponseType::Accept);
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }

    dialog.show_all();
    filter.grab_focus();
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    if resp == gtk::ResponseType::Accept {
        if let Some(line1) = chosen_line.get() {
            {
                let mut wb = app.state.borrow_mut();
                wb.push_nav_location();
                wb.jump_active_to_line_col(line1, 1);
            }
            app.after_cursor_move(true);
        }
    }
    app.editor.pane_canvas().grab_focus();
}

/// JetBrains `Ctrl+E` — Recent Files & Tool Windows 2-column Switcher.
pub(crate) fn show_recent_files(app: &Rc<App>) {
    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(&app.t("recent-files-title"));
    dialog.set_default_size(640, 420);

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_top(10);
    body.set_margin_bottom(10);

    let filter = gtk::Entry::new();
    filter.set_placeholder_text(Some(&app.t("ui-search-placeholder")));
    body.pack_start(&filter, false, false, 0);

    let cols = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    cols.set_vexpand(true);

    // Left: Tool Windows
    let left_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    left_box.set_size_request(190, -1);
    let tw_hdr = gtk::Label::new(Some(&app.t("tool-windows-title").to_uppercase()));
    add_class(&tw_hdr, "glc-section-title");
    tw_hdr.set_halign(gtk::Align::Start);
    left_box.pack_start(&tw_hdr, false, false, 0);
    let tw_list = gtk::ListBox::new();
    tw_list.set_selection_mode(gtk::SelectionMode::Single);
    tw_list.set_activate_on_single_click(true);
    let tools: &[(&str, &str)] = &[
        ("left:project", "Project (Alt+1)"),
        ("left:bookmarks", "Bookmarks (Alt+2)"),
        ("left:todo", "TODO (Alt+3)"),
        ("left:endpoints", "Endpoints (Alt+5)"),
        ("left:structure", "Structure (Alt+7)"),
        ("bottom:terminal", "Terminal (Alt+F12)"),
        ("bottom:run", "Run / Tests (Alt+4)"),
        ("bottom:problems", "Problems (Alt+6)"),
        ("bottom:services", "Services (Alt+8)"),
        ("bottom:git", "Git (Alt+9)"),
        ("bottom:commit", "Commit (Ctrl+K)"),
        ("bottom:usages", "Find Usages"),
        ("bottom:database", "Database"),
    ];
    for &(id, label) in tools {
        let l = gtk::Label::new(Some(label));
        l.set_halign(gtk::Align::Start);
        l.set_margin_start(6);
        l.set_margin_top(3);
        l.set_margin_bottom(3);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(id);
        row.add(&l);
        tw_list.add(&row);
    }
    let tw_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    tw_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    add_class(&tw_scroll, "glc-refactor-scroll");
    tw_scroll.add(&tw_list);
    left_box.pack_start(&tw_scroll, true, true, 0);

    // Right: Recent Files
    let right_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let rf_hdr = gtk::Label::new(Some(&app.t("recent-files-title").to_uppercase()));
    add_class(&rf_hdr, "glc-section-title");
    rf_hdr.set_halign(gtk::Align::Start);
    right_box.pack_start(&rf_hdr, false, false, 0);
    let rf_list = gtk::ListBox::new();
    rf_list.set_selection_mode(gtk::SelectionMode::Browse);
    rf_list.set_activate_on_single_click(true);
    let rf_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    rf_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    add_class(&rf_scroll, "glc-refactor-scroll");
    rf_scroll.add(&rf_list);
    right_box.pack_start(&rf_scroll, true, true, 0);

    cols.pack_start(&left_box, false, false, 0);
    cols.pack_start(&right_box, true, true, 0);
    body.pack_start(&cols, true, true, 0);

    let recent_files: Rc<Vec<String>> = Rc::new({
        let wb = app.state.borrow();
        let mut all = wb.recent_files.clone();
        for t in &wb.open_tabs {
            if !all.contains(&t.rel_path) {
                all.push(t.rel_path.clone());
            }
        }
        all
    });
    let muted = app.state.borrow().theme.ui.text_muted.clone();
    let scale = app.window.scale_factor();

    let populate_files = {
        let list_c = rf_list.clone();
        let files_c = Rc::clone(&recent_files);
        let muted_c = muted.clone();
        Rc::new(move |q: &str| {
            for c in list_c.children() {
                list_c.remove(&c);
            }
            for rel in files_c.iter() {
                if !q.is_empty() && camel_hump_match(q, rel).is_none() {
                    continue;
                }
                let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                h.set_margin_start(6);
                h.set_margin_end(6);
                h.set_margin_top(3);
                h.set_margin_bottom(3);
                h.pack_start(
                    &icon_image(IconId::FileCode, file_type_color(name), 15, scale),
                    false,
                    false,
                    0,
                );
                let nl = gtk::Label::new(Some(name));
                nl.set_halign(gtk::Align::Start);
                h.pack_start(&nl, false, false, 0);
                let dl = gtk::Label::new(None);
                dl.set_markup(&format!(
                    "<span foreground='{muted_c}' size='small'>{}</span>",
                    glib::markup_escape_text(dir)
                ));
                dl.set_ellipsize(pango::EllipsizeMode::Middle);
                dl.set_halign(gtk::Align::End);
                h.pack_end(&dl, true, true, 0);
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(rel);
                row.add(&h);
                list_c.add(&row);
            }
            list_c.show_all();
            // Select the second file (previous file) by default when switching with Ctrl+E!
            let idx = if q.is_empty() && list_c.children().len() > 1 {
                1
            } else {
                0
            };
            if let Some(row) = list_c.row_at_index(idx) {
                list_c.select_row(Some(&row));
            }
        })
    };
    populate_files("");

    let selected_action: Rc<std::cell::RefCell<Option<String>>> =
        Rc::new(std::cell::RefCell::new(None));
    {
        let pop_f = Rc::clone(&populate_files);
        filter.connect_changed(move |e| pop_f(&e.text()));
    }
    {
        let dlg = dialog.clone();
        let out = Rc::clone(&selected_action);
        rf_list.connect_row_activated(move |_, row| {
            *out.borrow_mut() = Some(format!("file:{}", row.widget_name()));
            dlg.response(gtk::ResponseType::Accept);
        });
    }
    {
        let dlg = dialog.clone();
        let out = Rc::clone(&selected_action);
        tw_list.connect_row_activated(move |_, row| {
            *out.borrow_mut() = Some(row.widget_name().to_string());
            dlg.response(gtk::ResponseType::Accept);
        });
    }
    {
        let dlg = dialog.clone();
        let list_c = rf_list.clone();
        let out = Rc::clone(&selected_action);
        filter.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            match ev.keyval() {
                key::Escape => {
                    dlg.response(gtk::ResponseType::Cancel);
                    glib::Propagation::Stop
                }
                key::Down | key::Up => {
                    let count = list_c.children().len() as i32;
                    if count > 0 {
                        let cur = list_c.selected_row().map(|r| r.index()).unwrap_or(0);
                        let next =
                            (cur + if ev.keyval() == key::Down { 1 } else { -1 }).rem_euclid(count);
                        if let Some(row) = list_c.row_at_index(next) {
                            list_c.select_row(Some(&row));
                        }
                    }
                    glib::Propagation::Stop
                }
                key::Return | key::KP_Enter => {
                    if let Some(r) = list_c.selected_row() {
                        *out.borrow_mut() = Some(format!("file:{}", r.widget_name()));
                        dlg.response(gtk::ResponseType::Accept);
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }

    dialog.show_all();
    filter.grab_focus();
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }

    if resp == gtk::ResponseType::Accept {
        if let Some(act) = selected_action.borrow().as_deref() {
            if let Some(rel) = act.strip_prefix("file:") {
                app.open_file(rel, None);
            } else {
                match act {
                    "left:project" => app.show_left(LeftTool::Project),
                    "left:bookmarks" => app.show_left(LeftTool::Bookmarks),
                    "left:todo" => app.show_left(LeftTool::Todo),
                    "left:endpoints" => app.show_left(LeftTool::Endpoints),
                    "left:structure" => app.show_left(LeftTool::Structure),
                    "bottom:terminal" => app.show_bottom(BottomTool::Terminal, true),
                    "bottom:run" => app.show_bottom(BottomTool::Run, false),
                    "bottom:problems" => app.show_bottom(BottomTool::Problems, false),
                    "bottom:services" => app.show_bottom(BottomTool::Services, false),
                    "bottom:git" => app.show_bottom(BottomTool::Git, false),
                    "bottom:commit" => app.panels.git_panel.show_commit_tab(app),
                    "bottom:usages" => app.show_bottom(BottomTool::Usages, false),
                    "bottom:database" => app.show_bottom(BottomTool::Database, false),
                    _ => {}
                }
            }
        }
    }
}

/// JetBrains `Ctrl+Alt+F7` & `Ctrl+B` on declaration — Show Usages Popup.
pub(crate) fn show_usages_popup(app: &Rc<App>, symbol: &str, usages: Vec<UsageHit>) {
    if usages.is_empty() {
        app.state.borrow_mut().status_message = format!("No usages found for `{symbol}`");
        app.refresh_status();
        return;
    }

    let in_split = app.editor.editing_split.get();
    let pop = make_caret_popover(app);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_size_request(580, -1);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header.set_margin_start(10);
    header.set_margin_end(8);
    header.set_margin_top(6);
    header.set_margin_bottom(4);
    let title = gtk::Label::new(Some(&format!("Usages of `{symbol}` ({})", usages.len())));
    add_class(&title, "glc-bold");
    title.set_halign(gtk::Align::Start);
    let open_tw = gtk::Button::with_label(&app.t("usages-open-in-tool"));
    add_class(&open_tw, "glc-outline");
    header.pack_start(&title, true, true, 0);
    header.pack_end(&open_tw, false, false, 0);
    vbox.pack_start(&header, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");

    let theme = app.state.borrow().theme.clone();
    let usages_rc = Rc::new(usages);
    for (idx, u) in usages_rc.iter().take(120).enumerate() {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.set_margin_top(2);
        h.set_margin_bottom(2);
        let pill_lbl = gtk::Label::new(Some(u.kind.label()));
        add_class(&pill_lbl, "glc-pill");
        let variant = match u.kind {
            UsageKind::Declaration => "glc-accent",
            UsageKind::Write => "glc-warning",
            UsageKind::Call => "glc-success",
            _ => "glc-info",
        };
        add_class(&pill_lbl, variant);
        h.pack_start(&pill_lbl, false, false, 0);

        let code = gtk::Label::new(Some(u.line_text.trim()));
        add_class(&code, "glc-mono");
        code.set_ellipsize(pango::EllipsizeMode::End);
        code.set_max_width_chars(48);
        code.set_halign(gtk::Align::Start);
        h.pack_start(&code, true, true, 0);

        let file_name = u.rel_path.rsplit('/').next().unwrap_or(&u.rel_path);
        let loc = gtk::Label::new(None);
        loc.set_markup(&format!(
            "<span foreground='{}' size='small'>{}:{}</span>",
            theme.ui.text_muted,
            glib::markup_escape_text(file_name),
            u.line
        ));
        h.pack_end(&loc, false, false, 0);

        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&h);
        list.add(&row);
    }

    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_max_content_height(320);
    scroll.set_propagate_natural_height(true);
    scroll.add(&list);
    vbox.pack_start(&scroll, true, true, 4);
    vbox.show_all();
    pop.add(&vbox);

    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let sym = symbol.to_string();
        let us = Rc::clone(&usages_rc);
        open_tw.connect_clicked(move |_| {
            pop_c.popdown();
            {
                let mut wb = app.state.borrow_mut();
                wb.last_usages_symbol = sym.clone();
                wb.last_usages = (*us).clone();
            }
            panels::refresh_usages(&app);
            app.show_bottom(BottomTool::Usages, false);
        });
    }
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let us = Rc::clone(&usages_rc);
        list.connect_row_activated(move |_, row| {
            let idx = row.widget_name().parse::<usize>().ok();
            pop_c.popdown();
            if let Some(u) = idx.and_then(|i| us.get(i)) {
                let _ = app
                    .state
                    .borrow_mut()
                    .open_file_at(&u.rel_path, u.line, u.column);
                app.after_navigation();
            }
        });
    }
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let list_c = list.clone();
        let us = Rc::clone(&usages_rc);
        pop.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            match ev.keyval() {
                key::Escape => {
                    pop_c.popdown();
                    editor::run_in_pane(&app, in_split, || app.editor.pane_canvas().grab_focus());
                    glib::Propagation::Stop
                }
                key::Return | key::KP_Enter => {
                    let idx = list_c
                        .selected_row()
                        .and_then(|r| r.widget_name().parse::<usize>().ok())
                        .unwrap_or(0);
                    pop_c.popdown();
                    if let Some(u) = us.get(idx) {
                        let _ = app
                            .state
                            .borrow_mut()
                            .open_file_at(&u.rel_path, u.line, u.column);
                        app.after_navigation();
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }

    pop.popup();
    list.grab_focus();
}

/// JetBrains `Ctrl+Shift+I` — Quick Definition code snippet popup.
pub(crate) fn show_quick_definition(app: &Rc<App>) {
    let target = {
        app.state.borrow_mut().ensure_lsp_synced();
        let wb = app.state.borrow();
        let Some(tab) = wb.active_tab() else { return };
        let head = tab.doc.cursors.primary().head;
        match code_sense::goto_definition(&wb, head) {
            GotoResult::Location {
                rel_path,
                line,
                column,
            } => Some((rel_path, line, column)),
            GotoResult::Multiple(v) => v.first().map(|u| (u.rel_path.clone(), u.line, u.column)),
            _ => None,
        }
    };
    let Some((rel, line, col)) = target else {
        app.state.borrow_mut().status_message = app.t("status-def-not-found");
        app.refresh_status();
        return;
    };

    let snippet = {
        let wb = app.state.borrow();
        let text = wb
            .open_tabs
            .iter()
            .find(|t| t.rel_path == rel)
            .map(|t| t.doc.buffer.to_string())
            .or_else(|| std::fs::read_to_string(wb.workspace_root.join(&rel)).ok())
            .unwrap_or_default();
        let start_l = line.saturating_sub(2) as usize;
        text.lines()
            .enumerate()
            .skip(start_l)
            .take(18)
            .map(|(i, l)| format!("{:>4}  {l}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let pop = make_caret_popover(app);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    vbox.set_margin_start(10);
    vbox.set_margin_end(10);
    vbox.set_margin_top(8);
    vbox.set_margin_bottom(8);
    vbox.set_size_request(540, -1);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let loc = gtk::Label::new(Some(&format!("{rel}:{line}")));
    add_class(&loc, "glc-bold");
    loc.set_halign(gtk::Align::Start);
    let open_btn = gtk::Button::with_label(&app.t("quick-def-open"));
    add_class(&open_btn, "glc-outline");
    top.pack_start(&loc, true, true, 0);
    top.pack_end(&open_btn, false, false, 0);

    let code = gtk::Label::new(Some(&snippet));
    add_class(&code, "glc-hover-sig");
    code.set_halign(gtk::Align::Start);
    code.set_xalign(0.0);
    code.set_selectable(true);

    vbox.pack_start(&top, false, false, 0);
    vbox.pack_start(&code, false, false, 0);
    vbox.show_all();
    pop.add(&vbox);

    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let rel_c = rel.clone();
        open_btn.connect_clicked(move |_| {
            pop_c.popdown();
            let _ = app.state.borrow_mut().open_file_at(&rel_c, line, col);
            app.after_navigation();
        });
    }
    pop.popup();
}

/// JetBrains `Ctrl+F11` — Mnemonic Bookmark Chooser (`0-9` & `A-Z` grid, instant single keypress!).
pub(crate) fn show_mnemonic_chooser(app: &Rc<App>) {
    if app.state.borrow().active_tab().is_none() {
        return;
    }
    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(&app.t("bookmark-mnemonic-title"));
    dialog.set_default_size(430, -1);

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(14);
    body.set_margin_end(14);
    body.set_margin_top(12);
    body.set_margin_bottom(12);

    let hint = gtk::Label::new(Some(&app.t("bookmark-mnemonic-hint")));
    add_class(&hint, "glc-muted");
    hint.set_halign(gtk::Align::Start);
    body.pack_start(&hint, false, false, 0);

    let used: Vec<(char, String)> = app
        .state
        .borrow()
        .bookmarks
        .iter()
        .filter_map(|b| {
            b.mnemonic
                .map(|m| (m, format!("{}:{}", b.rel_path, b.line)))
        })
        .collect();

    let chosen: Rc<std::cell::Cell<Option<char>>> = Rc::new(std::cell::Cell::new(None));

    // Digits 0-9
    let grid_nums = gtk::Grid::new();
    grid_nums.set_column_spacing(4);
    grid_nums.set_row_spacing(4);
    for (i, ch) in ('0'..='9').enumerate() {
        let btn = gtk::Button::with_label(&ch.to_string());
        add_class(&btn, "glc-mnemonic-btn");
        if let Some((_, loc)) = used.iter().find(|(m, _)| *m == ch) {
            add_class(&btn, "glc-mnemonic-used");
            btn.set_tooltip_text(Some(loc));
        }
        let dlg = dialog.clone();
        let out = Rc::clone(&chosen);
        btn.connect_clicked(move |_| {
            out.set(Some(ch));
            dlg.response(gtk::ResponseType::Accept);
        });
        grid_nums.attach(&btn, i as i32, 0, 1, 1);
    }
    body.pack_start(&grid_nums, false, false, 0);

    // Letters A-Z (3 rows)
    let grid_letters = gtk::Grid::new();
    grid_letters.set_column_spacing(4);
    grid_letters.set_row_spacing(4);
    for (i, ch) in ('A'..='Z').enumerate() {
        let btn = gtk::Button::with_label(&ch.to_string());
        add_class(&btn, "glc-mnemonic-btn");
        if let Some((_, loc)) = used.iter().find(|(m, _)| *m == ch) {
            add_class(&btn, "glc-mnemonic-used");
            btn.set_tooltip_text(Some(loc));
        }
        let dlg = dialog.clone();
        let out = Rc::clone(&chosen);
        btn.connect_clicked(move |_| {
            out.set(Some(ch));
            dlg.response(gtk::ResponseType::Accept);
        });
        grid_letters.attach(&btn, (i % 10) as i32, (i / 10) as i32, 1, 1);
    }
    body.pack_start(&grid_letters, false, false, 0);

    {
        let dlg = dialog.clone();
        let out = Rc::clone(&chosen);
        dialog.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                dlg.response(gtk::ResponseType::Cancel);
                return glib::Propagation::Stop;
            }
            if let Some(ch) = ev.keyval().to_unicode() {
                if ch.is_ascii_alphanumeric() {
                    out.set(Some(ch.to_ascii_uppercase()));
                    dlg.response(gtk::ResponseType::Accept);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }

    dialog.show_all();
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    if resp == gtk::ResponseType::Accept {
        if let Some(ch) = chosen.get() {
            let _ = app
                .state
                .borrow_mut()
                .toggle_mnemonic_bookmark_at_caret(ch, None);
            panels::refresh_bookmarks(app);
            app.refresh_editor_chrome();
        }
    }
    app.editor.pane_canvas().grab_focus();
}

/// JetBrains `Shift+F11` — Show Bookmarks quick popup (jump on Enter, remove on Delete).
pub(crate) fn show_bookmarks_popup(app: &Rc<App>) {
    let bookmarks = app.state.borrow().bookmarks.clone();
    if bookmarks.is_empty() {
        app.state.borrow_mut().status_message = app.t("ui-empty-bookmarks");
        app.refresh_status();
        return;
    }

    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(&app.t("panel-bookmarks"));
    dialog.set_default_size(520, 380);

    let body = dialog.content_area();
    body.set_spacing(6);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_top(10);
    body.set_margin_bottom(10);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");

    let theme = app.state.borrow().theme.clone();
    for (idx, bm) in bookmarks.iter().enumerate() {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.set_margin_start(6);
        h.set_margin_end(6);
        h.set_margin_top(4);
        h.set_margin_bottom(4);
        let badge_txt = bm
            .mnemonic
            .map(|c| format!("[{c}]"))
            .unwrap_or_else(|| "★".into());
        let badge = gtk::Label::new(Some(&badge_txt));
        add_class(&badge, "glc-pill");
        add_class(&badge, "glc-warning");
        h.pack_start(&badge, false, false, 0);

        let lbl = gtk::Label::new(Some(if bm.label.is_empty() {
            &bm.rel_path
        } else {
            &bm.label
        }));
        lbl.set_ellipsize(pango::EllipsizeMode::End);
        lbl.set_halign(gtk::Align::Start);
        h.pack_start(&lbl, true, true, 0);

        let loc = gtk::Label::new(None);
        loc.set_markup(&format!(
            "<span foreground='{}' size='small'>{}:{}</span>",
            theme.ui.text_muted,
            glib::markup_escape_text(&bm.rel_path),
            bm.line
        ));
        h.pack_end(&loc, false, false, 0);

        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&h);
        list.add(&row);
    }

    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    add_class(&scroll, "glc-refactor-scroll");
    scroll.add(&list);
    body.pack_start(&scroll, true, true, 0);

    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    let chosen: Rc<std::cell::Cell<Option<usize>>> = Rc::new(std::cell::Cell::new(None));
    let deleted: Rc<std::cell::Cell<Option<usize>>> = Rc::new(std::cell::Cell::new(None));
    {
        let dlg = dialog.clone();
        let ch = Rc::clone(&chosen);
        list.connect_row_activated(move |_, row| {
            if let Ok(idx) = row.widget_name().parse::<usize>() {
                ch.set(Some(idx));
                dlg.response(gtk::ResponseType::Accept);
            }
        });
    }
    {
        let dlg = dialog.clone();
        let list_c = list.clone();
        let ch = Rc::clone(&chosen);
        let del = Rc::clone(&deleted);
        dialog.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            match ev.keyval() {
                key::Escape => {
                    dlg.response(gtk::ResponseType::Cancel);
                    glib::Propagation::Stop
                }
                key::Delete | key::BackSpace => {
                    if let Some(idx) = list_c
                        .selected_row()
                        .and_then(|r| r.widget_name().parse::<usize>().ok())
                    {
                        del.set(Some(idx));
                        dlg.response(gtk::ResponseType::Reject);
                    }
                    glib::Propagation::Stop
                }
                key::Return | key::KP_Enter => {
                    if let Some(idx) = list_c
                        .selected_row()
                        .and_then(|r| r.widget_name().parse::<usize>().ok())
                    {
                        ch.set(Some(idx));
                        dlg.response(gtk::ResponseType::Accept);
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }

    dialog.show_all();
    list.grab_focus();
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    if resp == gtk::ResponseType::Accept {
        if let Some(bm) = chosen.get().and_then(|i| bookmarks.get(i)) {
            app.state.borrow_mut().jump_to_bookmark(bm);
            app.after_navigation();
        }
        return;
    }
    if resp == gtk::ResponseType::Reject {
        if let Some(bm) = deleted.get().and_then(|i| bookmarks.get(i)) {
            app.state
                .borrow_mut()
                .remove_bookmark(&bm.rel_path, bm.line);
            panels::refresh_bookmarks(app);
            app.refresh_editor_chrome();
        }
    }
    app.editor.pane_canvas().grab_focus();
}

/// JetBrains `Ctrl+Alt+T` — Surround With quick-list popup.
pub(crate) fn show_surround_with(app: &Rc<App>) {
    if app.state.borrow().active_tab().is_none() {
        return;
    }
    let options: Vec<(&str, SurroundKind)> = vec![
        ("1. if (...) { ... }", SurroundKind::If),
        ("2. try { ... } catch", SurroundKind::Try),
        ("3. for (...) { ... }", SurroundKind::For),
        ("4. ( ... )", SurroundKind::Parens),
        ("5. { ... }", SurroundKind::Braces),
        ("6. \" ... \"", SurroundKind::Quotes),
        ("7. <div> ... </div>", SurroundKind::HtmlTag("div".into())),
    ];
    let in_split = app.editor.editing_split.get();
    let pop = make_caret_popover(app);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_size_request(260, -1);
    let hdr = gtk::Label::new(Some(&app.t("action-surround-with")));
    add_class(&hdr, "glc-section-title");
    hdr.set_halign(gtk::Align::Start);
    hdr.set_margin_start(10);
    hdr.set_margin_top(6);
    vbox.pack_start(&hdr, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");
    for (idx, (label, _)) in options.iter().enumerate() {
        let l = gtk::Label::new(Some(label));
        l.set_halign(gtk::Align::Start);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&l);
        list.add(&row);
    }
    vbox.pack_start(&list, true, true, 4);
    vbox.show_all();
    pop.add(&vbox);
    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    let opts_rc = Rc::new(options);
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let opts = Rc::clone(&opts_rc);
        list.connect_row_activated(move |_, row| {
            let idx = row.widget_name().parse::<usize>().ok();
            pop_c.popdown();
            if let Some((_, kind)) = idx.and_then(|i| opts.get(i)) {
                editor::run_in_pane(&app, in_split, || {
                    let _ = app.state.borrow_mut().surround_active(kind.clone());
                    app.after_edit();
                    app.editor.pane_canvas().grab_focus();
                });
            }
        });
    }
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let opts = Rc::clone(&opts_rc);
        pop.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                pop_c.popdown();
                editor::run_in_pane(&app, in_split, || app.editor.pane_canvas().grab_focus());
                return glib::Propagation::Stop;
            }
            if let Some(d) = ev.keyval().to_unicode().and_then(|c| c.to_digit(10)) {
                if d >= 1 && (d as usize) <= opts.len() {
                    let kind = opts[d as usize - 1].1.clone();
                    pop_c.popdown();
                    editor::run_in_pane(&app, in_split, || {
                        let _ = app.state.borrow_mut().surround_active(kind);
                        app.after_edit();
                        app.editor.pane_canvas().grab_focus();
                    });
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }
    pop.popup();
    list.grab_focus();
}

/// JetBrains `Ctrl+J` — Insert Live Template quick-list popup.
pub(crate) fn show_live_templates(app: &Rc<App>) {
    let templates: Vec<(String, String)> = {
        let wb = app.state.borrow();
        let Some(tab) = wb.active_tab() else { return };
        let engine = LiveTemplateEngine::new();
        engine
            .suggest(tab.doc.language, "")
            .into_iter()
            .map(|t| (t.trigger.clone(), t.description.clone()))
            .collect()
    };
    if templates.is_empty() {
        app.state.borrow_mut().status_message = "No live templates for this language".into();
        app.refresh_status();
        return;
    }

    let in_split = app.editor.editing_split.get();
    let pop = make_caret_popover(app);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_size_request(340, -1);
    let hdr = gtk::Label::new(Some(&app.t("action-live-template")));
    add_class(&hdr, "glc-section-title");
    hdr.set_halign(gtk::Align::Start);
    hdr.set_margin_start(10);
    hdr.set_margin_top(6);
    vbox.pack_start(&hdr, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");
    let muted = app.state.borrow().theme.ui.text_muted.clone();
    for (trig, desc) in &templates {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let t = gtk::Label::new(Some(trig));
        add_class(&t, "glc-mono");
        add_class(&t, "glc-bold");
        let d = gtk::Label::new(None);
        d.set_markup(&format!(
            "<span foreground='{muted}' size='small'>{}</span>",
            glib::markup_escape_text(desc)
        ));
        d.set_ellipsize(pango::EllipsizeMode::End);
        h.pack_start(&t, false, false, 0);
        h.pack_end(&d, true, true, 0);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(trig);
        row.add(&h);
        list.add(&row);
    }
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_max_content_height(280);
    scroll.set_propagate_natural_height(true);
    scroll.add(&list);
    vbox.pack_start(&scroll, true, true, 4);
    vbox.show_all();
    pop.add(&vbox);
    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        list.connect_row_activated(move |_, row| {
            let trig = row.widget_name().to_string();
            pop_c.popdown();
            editor::run_in_pane(&app, in_split, || {
                let _ = app.state.borrow_mut().insert_live_template(&trig);
                app.after_edit();
                app.editor.pane_canvas().grab_focus();
            });
        });
    }
    pop.popup();
    list.grab_focus();
}

/// JetBrains `Alt+Insert` in editor — Generate boilerplate (Constructor, Getters/Setters, String, Test).
pub(crate) fn show_generate_menu(app: &Rc<App>) {
    if app.state.borrow().active_tab().is_none() {
        return;
    }
    let options: &[(&str, GenerateKind)] = &[
        ("1. Constructor / New…", GenerateKind::Constructor),
        ("2. Getters & Setters", GenerateKind::GettersAndSetters),
        ("3. String / Display / toString()", GenerateKind::StringRepr),
        ("4. Unit Test", GenerateKind::UnitTest),
    ];

    let in_split = app.editor.editing_split.get();
    let pop = make_caret_popover(app);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_size_request(280, -1);
    let hdr = gtk::Label::new(Some(&app.t("action-generate")));
    add_class(&hdr, "glc-section-title");
    hdr.set_halign(gtk::Align::Start);
    hdr.set_margin_start(10);
    hdr.set_margin_top(6);
    vbox.pack_start(&hdr, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.set_activate_on_single_click(true);
    add_class(&list, "glc-cs-list");
    for (idx, (label, _)) in options.iter().enumerate() {
        let l = gtk::Label::new(Some(label));
        l.set_halign(gtk::Align::Start);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&l);
        list.add(&row);
    }
    vbox.pack_start(&list, true, true, 4);
    vbox.show_all();
    pop.add(&vbox);
    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
    }

    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        list.connect_row_activated(move |_, row| {
            let idx = row.widget_name().parse::<usize>().ok();
            pop_c.popdown();
            if let Some(&(_, kind)) = idx.and_then(|i| options.get(i)) {
                editor::run_in_pane(&app, in_split, || {
                    let _ = app.state.borrow_mut().generate_in_active(kind);
                    app.after_edit();
                    app.editor.pane_canvas().grab_focus();
                });
            }
        });
    }
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        pop.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                pop_c.popdown();
                editor::run_in_pane(&app, in_split, || app.editor.pane_canvas().grab_focus());
                return glib::Propagation::Stop;
            }
            if let Some(d) = ev.keyval().to_unicode().and_then(|c| c.to_digit(10)) {
                if d >= 1 && (d as usize) <= options.len() {
                    let kind = options[d as usize - 1].1;
                    pop_c.popdown();
                    editor::run_in_pane(&app, in_split, || {
                        let _ = app.state.borrow_mut().generate_in_active(kind);
                        app.after_edit();
                        app.editor.pane_canvas().grab_focus();
                    });
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }
    pop.popup();
    list.grab_focus();
}

/// Status bar LSP Server inspection & restart popover.
pub(crate) fn show_lsp_status_popover(app: &Rc<App>, anchor: &gtk::Button) {
    let pop = super::one_shot_popover(anchor);
    pop.set_modal(true);
    pop.set_position(gtk::PositionType::Top);
    add_class(&pop, "glc-cs-pop");

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);
    vbox.set_margin_top(10);
    vbox.set_margin_bottom(10);
    vbox.set_size_request(320, -1);

    let title = gtk::Label::new(Some(&app.t("lsp-servers-title")));
    add_class(&title, "glc-section-title");
    title.set_halign(gtk::Align::Start);
    vbox.pack_start(&title, false, false, 0);

    let statuses = app.state.borrow().lsp.statuses();
    if statuses.is_empty() {
        let lbl = gtk::Label::new(Some(&app.t("lsp-builtin-active")));
        add_class(&lbl, "glc-muted");
        lbl.set_halign(gtk::Align::Start);
        lbl.set_line_wrap(true);
        vbox.pack_start(&lbl, false, false, 2);
    } else {
        for st in statuses {
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let name = gtk::Label::new(Some(&st.display_name));
            add_class(&name, "glc-bold");
            name.set_halign(gtk::Align::Start);
            let detail_txt = if !st.detail.is_empty() {
                st.detail.as_str()
            } else {
                match st.state {
                    glcode_lsp::ServerState::Ready => "Ready",
                    glcode_lsp::ServerState::Starting => "Starting…",
                    glcode_lsp::ServerState::Unavailable => {
                        "Not installed (built-in Code Sense active)"
                    }
                    glcode_lsp::ServerState::Failed => "Failed",
                }
            };
            let detail = gtk::Label::new(Some(detail_txt));
            add_class(&detail, "glc-muted");
            add_class(&detail, "glc-small");
            detail.set_ellipsize(pango::EllipsizeMode::End);
            h.pack_start(&name, false, false, 0);
            h.pack_end(&detail, true, true, 0);
            vbox.pack_start(&h, false, false, 0);
        }
    }

    let restart = gtk::Button::with_label(&app.t("lsp-restart-all"));
    add_class(&restart, "glc-outline");
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        restart.connect_clicked(move |_| {
            pop_c.popdown();
            app.state.borrow_mut().lsp.restart_all();
            app.state.borrow_mut().sync_active_to_lsp();
            app.state.borrow_mut().status_message = app.t("lsp-restarted");
            app.refresh_status();
        });
    }
    vbox.pack_start(&restart, false, false, 4);

    vbox.show_all();
    pop.add(&vbox);
    pop.popup();
}
