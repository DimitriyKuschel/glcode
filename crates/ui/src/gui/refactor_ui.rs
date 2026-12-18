//! Full JetBrains Refactoring UI for all supported languages (Go, Rust, TS, JS, PHP, Python, Java):
//! - `Refactor This…` (`Ctrl+Alt+Shift+T`) numbered quick-list popup
//! - Interactive dialogs for Rename (`Shift+F6`), Change Signature (`Ctrl+F6`),
//!   Extract Variable/Constant/Method/Parameter/Field/Interface, Introduce Parameter Object,
//!   Move Symbol (`F6`), Copy File/Class (`F5`)
//! - Conflict-checked Safe Delete (`Alt+Delete`), Inline (`Ctrl+Alt+N`), Pull Up, Push Down,
//!   Encapsulate Fields, Invert Boolean, Unwrap/Remove, Optimize Imports, Reformat Code,
//!   and all instant quick refactors.

use std::cell::RefCell;
use std::rc::Rc;

use glcode_index::refactor::{
    available_refactorings, count_expression_occurrences, identifier_at, parse_signature_at,
    plan_change_signature, plan_copy_file_or_class, plan_encapsulate_field, plan_extract_constant,
    plan_extract_field, plan_extract_interface, plan_extract_method, plan_extract_parameter,
    plan_extract_variable, plan_inline_symbol, plan_introduce_parameter_object,
    plan_invert_boolean, plan_move_symbol, plan_pull_members_up, plan_push_members_down,
    plan_quick_refactor, plan_safe_delete_symbol, plan_unwrap_statement, ChangeSignatureSpec,
    RefactorActionId, RefactorPlan, SignatureParam,
};
use glcode_index::symbols::Language;
use gtk::prelude::*;

use super::editor;
use super::refactor_preview;
use super::style::add_class;
use super::App;

/// Returns `(rel_path, content, sel_start, sel_end, head)` for the active editor tab.
fn active_ctx(app: &App) -> Option<(String, String, usize, usize, usize)> {
    let wb = app.state.borrow();
    let tab = wb.active_tab()?;
    if tab.doc.is_large_file() || tab.doc.read_only {
        return None;
    }
    let p = tab.doc.cursors.primary();
    Some((
        tab.rel_path.clone(),
        tab.doc.buffer.to_string(),
        p.start(),
        p.end(),
        p.head,
    ))
}

fn finish_plan(app: &Rc<App>, mut plan: RefactorPlan, force_preview: bool) {
    if plan.is_empty() && plan.conflicts.is_empty() {
        app.state.borrow_mut().status_message = app.t("status-refactor-no-changes");
        app.refresh_status();
        return;
    }
    let need_preview = force_preview
        || !plan.conflicts.is_empty()
        || !plan.optional_edits.is_empty()
        || !plan.deleted_files.is_empty()
        || plan.files_affected() > 1;
    if need_preview && !refactor_preview::show_refactor_plan(app, &mut plan) {
        app.editor.pane_canvas().grab_focus();
        return;
    }
    app.state.borrow_mut().apply_refactor_plan(&plan);
    app.refresh_all();
    if plan.created_files.is_empty() {
        app.editor.pane_canvas().grab_focus();
    } else {
        // The created file was opened in the primary pane.
        app.editor.canvas.grab_focus();
    }
}

fn show_error(app: &Rc<App>, msg: &str) {
    app.state.borrow_mut().status_message = msg.to_string();
    app.refresh_status();
}

/// JetBrains `Ctrl+Alt+Shift+T` — `Refactor This…` numbered quick-list popup anchored at caret.
pub(crate) fn show_refactor_this(app: &Rc<App>) {
    let Some((rel, content, sel_s, sel_e, _)) = active_ctx(app) else {
        return;
    };
    let items = available_refactorings(&content, &rel, sel_s, sel_e);
    if items.is_empty() {
        show_error(app, &app.t("status-no-refactorings"));
        return;
    }

    let in_split = app.editor.editing_split.get();
    let pop = super::one_shot_popover(app.editor.pane_canvas());
    pop.set_modal(true);
    pop.set_position(gtk::PositionType::Bottom);
    pop.set_constrain_to(gtk::PopoverConstraint::Window);
    add_class(&pop, "glc-cs-pop");
    if let Some(rect) = app.editor.caret_rect(&app.state.borrow()) {
        pop.set_pointing_to(&rect);
    }

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_size_request(340, -1);

    let hdr = gtk::Label::new(Some(&app.t("refactor-this-title")));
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

    let muted = app.state.borrow().theme.ui.text_muted.clone();
    let actions: Rc<Vec<RefactorActionId>> = Rc::new(items.iter().map(|i| i.id).collect());
    for (idx, item) in items.iter().enumerate() {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.set_margin_top(2);
        h.set_margin_bottom(2);
        let num_str = if idx < 9 {
            format!("{}.", idx + 1)
        } else {
            " ".into()
        };
        let num = gtk::Label::new(Some(&num_str));
        add_class(&num, "glc-quick-num");
        h.pack_start(&num, false, false, 0);

        let title = gtk::Label::new(Some(&item.title));
        title.set_halign(gtk::Align::Start);
        h.pack_start(&title, true, true, 0);

        let live_sc = match item.id {
            RefactorActionId::RenameSymbol => app.shortcut_for("glcode.rename"),
            RefactorActionId::ChangeSignature => app.shortcut_for("glcode.changeSignature"),
            RefactorActionId::ExtractVariable => app.shortcut_for("glcode.extractVariable"),
            RefactorActionId::ExtractConstant => app.shortcut_for("glcode.extractConstant"),
            RefactorActionId::ExtractMethod => app.shortcut_for("glcode.extractMethod"),
            RefactorActionId::ExtractParameter => app.shortcut_for("glcode.extractParameter"),
            RefactorActionId::ExtractField => app.shortcut_for("glcode.extractField"),
            RefactorActionId::InlineSymbol => app.shortcut_for("glcode.inlineSymbol"),
            RefactorActionId::SafeDelete => app.shortcut_for("glcode.safeDelete"),
            RefactorActionId::MoveSymbol => app.shortcut_for("glcode.moveSymbol"),
            RefactorActionId::CopyFileOrClass => app.shortcut_for("glcode.copyClassOrFile"),
            RefactorActionId::UnwrapStatement => app.shortcut_for("glcode.unwrapStatement"),
            RefactorActionId::OptimizeImports => app.shortcut_for("glcode.optimizeImports"),
            RefactorActionId::ReformatCode => app.shortcut_for("glcode.formatDocument"),
            _ => item.shortcut.to_string(),
        };
        if !live_sc.is_empty() {
            let sc = gtk::Label::new(None);
            sc.set_markup(&format!(
                "<span foreground='{muted}' size='small'>{}</span>",
                glib::markup_escape_text(&live_sc)
            ));
            h.pack_end(&sc, false, false, 0);
        }
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&h);
        list.add(&row);
    }

    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_max_content_height(360);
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
        let acts = Rc::clone(&actions);
        list.connect_row_activated(move |_, row| {
            let idx = row.widget_name().parse::<usize>().ok();
            pop_c.popdown();
            if let Some(id) = idx.and_then(|i| acts.get(i).copied()) {
                editor::run_in_pane(&app, in_split, || run_refactor_action(&app, id));
            }
        });
    }
    {
        let app = Rc::clone(app);
        let pop_c = pop.clone();
        let acts = Rc::clone(&actions);
        let list_c = list.clone();
        pop.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            if ev.keyval() == key::Escape {
                pop_c.popdown();
                editor::run_in_pane(&app, in_split, || app.editor.pane_canvas().grab_focus());
                return glib::Propagation::Stop;
            }
            if let Some(ch) = ev.keyval().to_unicode() {
                if let Some(d) = ch.to_digit(10) {
                    if d >= 1 && (d as usize) <= acts.len() {
                        let id = acts[d as usize - 1];
                        pop_c.popdown();
                        editor::run_in_pane(&app, in_split, || run_refactor_action(&app, id));
                        return glib::Propagation::Stop;
                    }
                }
            }
            if ev.keyval() == key::Return || ev.keyval() == key::KP_Enter {
                let idx = list_c
                    .selected_row()
                    .and_then(|r| r.widget_name().parse::<usize>().ok())
                    .unwrap_or(0);
                pop_c.popdown();
                if let Some(&id) = acts.get(idx) {
                    editor::run_in_pane(&app, in_split, || run_refactor_action(&app, id));
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }

    pop.popup();
    list.grab_focus();
}

/// Central entry point executing ANY `RefactorActionId` across all supported languages.
pub(crate) fn run_refactor_action(app: &Rc<App>, id: RefactorActionId) {
    match id {
        RefactorActionId::RenameSymbol => dialog_rename(app),
        RefactorActionId::ChangeSignature => dialog_change_signature(app),
        RefactorActionId::ExtractVariable => dialog_extract_var_or_const(app, false),
        RefactorActionId::ExtractConstant => dialog_extract_var_or_const(app, true),
        RefactorActionId::ExtractMethod => dialog_extract_method(app),
        RefactorActionId::ExtractParameter => dialog_extract_param_or_field(app, true),
        RefactorActionId::ExtractField => dialog_extract_param_or_field(app, false),
        RefactorActionId::ExtractInterface => dialog_extract_interface(app),
        RefactorActionId::IntroduceParameterObject => dialog_introduce_param_object(app),
        RefactorActionId::MoveSymbol => dialog_move_symbol(app),
        RefactorActionId::CopyFileOrClass => dialog_copy_file_or_class(app),
        RefactorActionId::InlineSymbol => {
            let Some((rel, _, _, _, head)) = active_ctx(app) else {
                return;
            };
            let res = app
                .state
                .borrow()
                .with_project_snapshot(|snap| plan_inline_symbol(snap, &rel, head));
            match res {
                Ok(plan) => finish_plan(app, plan, false),
                Err(e) => show_error(app, &e),
            }
        }
        RefactorActionId::SafeDelete => {
            let Some((rel, _, _, _, head)) = active_ctx(app) else {
                return;
            };
            let res = app
                .state
                .borrow()
                .with_project_snapshot(|snap| plan_safe_delete_symbol(snap, &rel, head));
            match res {
                Ok(plan) => finish_plan(app, plan, true),
                Err(e) => show_error(app, &e),
            }
        }
        RefactorActionId::EncapsulateFields => {
            let Some((rel, content, _, _, head)) = active_ctx(app) else {
                return;
            };
            match plan_encapsulate_field(&content, &rel, head) {
                Some(plan) => finish_plan(app, plan, false),
                None => show_error(app, "Place caret on a struct/class field to encapsulate"),
            }
        }
        RefactorActionId::PullMembersUp => {
            let Some((rel, _, _, _, head)) = active_ctx(app) else {
                return;
            };
            let res = app
                .state
                .borrow()
                .with_project_snapshot(|snap| plan_pull_members_up(snap, &rel, head));
            match res {
                Ok(plan) => finish_plan(app, plan, true),
                Err(e) => show_error(app, &e),
            }
        }
        RefactorActionId::PushMembersDown => {
            let Some((rel, _, _, _, head)) = active_ctx(app) else {
                return;
            };
            let res = app
                .state
                .borrow()
                .with_project_snapshot(|snap| plan_push_members_down(snap, &rel, head));
            match res {
                Ok(plan) => finish_plan(app, plan, true),
                Err(e) => show_error(app, &e),
            }
        }
        RefactorActionId::InvertBoolean => {
            let Some((rel, content, _, _, head)) = active_ctx(app) else {
                return;
            };
            match plan_invert_boolean(&content, &rel, head) {
                Some(plan) => finish_plan(app, plan, false),
                None => show_error(app, "Place caret on a boolean literal or condition"),
            }
        }
        RefactorActionId::UnwrapStatement => {
            let Some((rel, content, _, _, head)) = active_ctx(app) else {
                return;
            };
            match plan_unwrap_statement(&content, &rel, head) {
                Some(plan) => finish_plan(app, plan, false),
                None => show_error(
                    app,
                    "Place caret inside an if/for/while/try block to unwrap",
                ),
            }
        }
        RefactorActionId::OptimizeImports => {
            let res = app.state.borrow_mut().optimize_imports_active();
            if let Err(e) = res {
                show_error(app, &e);
            } else {
                app.after_edit();
            }
        }
        RefactorActionId::ReformatCode => {
            let res = app.state.borrow_mut().format_active_file();
            if let Err(e) = res {
                show_error(app, &e);
            } else {
                app.after_edit();
            }
        }
        quick => {
            let Some((rel, content, sel_s, sel_e, _)) = active_ctx(app) else {
                return;
            };
            match plan_quick_refactor(&content, &rel, sel_s, sel_e, quick) {
                Some(plan) => finish_plan(app, plan, false),
                None => show_error(app, "Quick refactoring is not applicable at caret"),
            }
        }
    }
}

// ----------------------------------------------------------------------------------------
// Reusable Compact Refactoring Input Dialogs
// ----------------------------------------------------------------------------------------

fn prompt_single_field(
    app: &App,
    title: &str,
    label: &str,
    initial: &str,
    checkbox_label: Option<&str>,
    checkbox_default: bool,
) -> Option<(String, bool)> {
    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(title);
    dialog.set_default_size(440, -1);

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(14);
    body.set_margin_bottom(8);

    let heading = gtk::Label::new(Some(title));
    add_class(&heading, "glc-refactor-title");
    heading.set_halign(gtk::Align::Start);
    body.pack_start(&heading, false, false, 0);

    let lbl = gtk::Label::new(Some(label));
    lbl.set_halign(gtk::Align::Start);
    add_class(&lbl, "glc-muted");
    body.pack_start(&lbl, false, false, 0);

    let entry = gtk::Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    body.pack_start(&entry, false, false, 0);

    let check = checkbox_label.map(|t| {
        let cb = gtk::CheckButton::with_label(t);
        cb.set_active(checkbox_default);
        body.pack_start(&cb, false, false, 2);
        cb
    });

    dialog.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dialog.add_button(&app.t("refactor-do"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    ok.set_can_default(true);
    ok.grab_default();

    dialog.show_all();
    entry.grab_focus();
    entry.select_region(0, -1);

    let resp = dialog.run();
    let val = entry.text().to_string();
    let checked = check.is_some_and(|c| c.is_active());
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    (resp == gtk::ResponseType::Accept && !val.trim().is_empty()).then_some((val, checked))
}

fn prompt_two_fields(
    app: &App,
    title: &str,
    label1: &str,
    initial1: &str,
    label2: &str,
    initial2: &str,
) -> Option<(String, String)> {
    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(title);
    dialog.set_default_size(460, -1);

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(14);
    body.set_margin_bottom(8);

    let heading = gtk::Label::new(Some(title));
    add_class(&heading, "glc-refactor-title");
    heading.set_halign(gtk::Align::Start);
    body.pack_start(&heading, false, false, 0);

    let l1 = gtk::Label::new(Some(label1));
    l1.set_halign(gtk::Align::Start);
    add_class(&l1, "glc-muted");
    let e1 = gtk::Entry::new();
    e1.set_text(initial1);
    e1.set_activates_default(true);

    let l2 = gtk::Label::new(Some(label2));
    l2.set_halign(gtk::Align::Start);
    add_class(&l2, "glc-muted");
    let e2 = gtk::Entry::new();
    e2.set_text(initial2);
    e2.set_activates_default(true);

    body.pack_start(&l1, false, false, 0);
    body.pack_start(&e1, false, false, 0);
    body.pack_start(&l2, false, false, 2);
    body.pack_start(&e2, false, false, 0);

    dialog.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dialog.add_button(&app.t("refactor-do"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    ok.set_can_default(true);
    ok.grab_default();

    dialog.show_all();
    e1.grab_focus();
    e1.select_region(0, -1);

    let resp = dialog.run();
    let v1 = e1.text().to_string();
    let v2 = e2.text().to_string();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    (resp == gtk::ResponseType::Accept && !v1.trim().is_empty()).then_some((v1, v2))
}

// ----------------------------------------------------------------------------------------
// Specific Refactoring Dialogs
// ----------------------------------------------------------------------------------------

fn dialog_rename(app: &Rc<App>) {
    let Some((rel, content, _, _, head)) = active_ctx(app) else {
        return;
    };
    let lang = Language::from_path(&rel);
    let Some((old_name, _, _)) = identifier_at(&content, head, lang) else {
        show_error(app, "Place caret on an identifier to rename");
        return;
    };
    let Some((new_name, preview)) = prompt_single_field(
        app,
        &format!("{} `{old_name}`", app.t("refactor-rename")),
        &app.t("refactor-new-name"),
        &old_name,
        Some(&app.t("refactor-preview-changes")),
        false,
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    app.state.borrow_mut().ensure_lsp_synced();
    let plan = app.state.borrow().plan_rename_at_caret(&new_name);
    match plan {
        Ok(p) => finish_plan(app, p, preview),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_extract_var_or_const(app: &Rc<App>, is_const: bool) {
    let Some((rel, content, sel_s, sel_e, _)) = active_ctx(app) else {
        return;
    };
    let occs = count_expression_occurrences(&content, sel_s, sel_e, Language::from_path(&rel));
    let title = if is_const {
        app.t("refactor-extract-const")
    } else {
        app.t("refactor-extract-var")
    };
    let default_name = if is_const { "EXTRACTED_VALUE" } else { "value" };
    let cb_label = (occs > 1).then(|| format!("Replace all {occs} occurrences"));
    let Some((name, replace_all)) = prompt_single_field(
        app,
        &title,
        &app.t("refactor-new-name"),
        default_name,
        cb_label.as_deref(),
        occs > 1,
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    let res = if is_const {
        plan_extract_constant(&content, &rel, sel_s, sel_e, &name, replace_all)
    } else {
        plan_extract_variable(&content, &rel, sel_s, sel_e, &name, replace_all)
    };
    match res {
        Ok(plan) => finish_plan(app, plan, false),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_extract_method(app: &Rc<App>) {
    let Some((rel, content, sel_s, sel_e, _)) = active_ctx(app) else {
        return;
    };
    let Some((name, _)) = prompt_single_field(
        app,
        &app.t("refactor-extract-method"),
        &app.t("refactor-method-name"),
        "extractedHelper",
        None,
        false,
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    match plan_extract_method(&content, &rel, sel_s, sel_e, &name) {
        Ok(plan) => finish_plan(app, plan, false),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_extract_param_or_field(app: &Rc<App>, is_param: bool) {
    let Some((rel, content, sel_s, sel_e, _)) = active_ctx(app) else {
        return;
    };
    let title = if is_param {
        app.t("refactor-extract-param")
    } else {
        app.t("refactor-extract-field")
    };
    let Some((name, ty)) = prompt_two_fields(
        app,
        &title,
        &app.t("refactor-new-name"),
        if is_param { "param" } else { "field" },
        &app.t("refactor-optional-type"),
        "",
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    let res = if is_param {
        app.state.borrow().with_project_snapshot(|snap| {
            plan_extract_parameter(snap, &rel, sel_s, sel_e, &name, &ty)
        })
    } else {
        plan_extract_field(&content, &rel, sel_s, sel_e, &name, &ty)
    };
    match res {
        Ok(plan) => finish_plan(app, plan, is_param),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_extract_interface(app: &Rc<App>) {
    let Some((rel, content, _, _, head)) = active_ctx(app) else {
        return;
    };
    let Some((iface, _)) = prompt_single_field(
        app,
        &app.t("refactor-extract-interface"),
        &app.t("refactor-interface-name"),
        "ServiceInterface",
        None,
        false,
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    match plan_extract_interface(&content, &rel, head, &iface) {
        Ok(plan) => finish_plan(app, plan, false),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_introduce_param_object(app: &Rc<App>) {
    let Some((rel, content, _, _, head)) = active_ctx(app) else {
        return;
    };
    let Some((obj_name, _)) = prompt_single_field(
        app,
        &app.t("refactor-param-object"),
        &app.t("refactor-param-object-name"),
        "Params",
        None,
        false,
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    match plan_introduce_parameter_object(&content, &rel, head, &obj_name) {
        Ok(plan) => finish_plan(app, plan, false),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_move_symbol(app: &Rc<App>) {
    let Some((rel, _, _, _, head)) = active_ctx(app) else {
        return;
    };
    let default_target = if let Some((dir, name)) = rel.rsplit_once('/') {
        format!("{dir}/moved_{name}")
    } else {
        format!("moved_{rel}")
    };
    let Some((target, _)) = prompt_single_field(
        app,
        &app.t("refactor-move-symbol"),
        &app.t("refactor-target-file"),
        &default_target,
        None,
        false,
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    let res = app
        .state
        .borrow()
        .with_project_snapshot(|snap| plan_move_symbol(snap, &rel, head, &target));
    match res {
        Ok(plan) => finish_plan(app, plan, true),
        Err(e) => show_error(app, &e),
    }
}

fn dialog_copy_file_or_class(app: &Rc<App>) {
    let Some((rel, _, _, _, _)) = active_ctx(app) else {
        return;
    };
    let default_copy = if let Some((stem, ext)) = rel.rsplit_once('.') {
        format!("{stem}_copy.{ext}")
    } else {
        format!("{rel}_copy")
    };
    let Some((target, new_sym)) = prompt_two_fields(
        app,
        &app.t("refactor-copy"),
        &app.t("refactor-target-file"),
        &default_copy,
        &app.t("refactor-new-primary-symbol"),
        "",
    ) else {
        app.editor.pane_canvas().grab_focus();
        return;
    };
    let opt_sym = (!new_sym.trim().is_empty()).then_some(new_sym.as_str());
    let res = app
        .state
        .borrow()
        .with_project_snapshot(|snap| plan_copy_file_or_class(snap, &rel, &target, opt_sym));
    match res {
        Ok(plan) => finish_plan(app, plan, true),
        Err(e) => show_error(app, &e),
    }
}

/// JetBrains `Ctrl+F6` — full interactive Change Signature dialog with editable parameter rows,
/// Add/Remove/Reorder, Return Type, Name, and live signature preview!
fn dialog_change_signature(app: &Rc<App>) {
    let Some((rel, content, _, _, head)) = active_ctx(app) else {
        return;
    };
    let Some(sig) = parse_signature_at(&content, &rel, head) else {
        show_error(
            app,
            "Place caret on or inside a function/method to change its signature",
        );
        return;
    };

    let dialog = gtk::Dialog::new();
    dialog.set_transient_for(Some(&app.window));
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_title(&format!(
        "{} — {}",
        app.t("refactor-change-signature"),
        sig.name
    ));
    dialog.set_default_size(640, 480);

    let body = dialog.content_area();
    body.set_spacing(8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(14);
    body.set_margin_bottom(8);

    // Top row: Name + Return Type
    let top_grid = gtk::Grid::new();
    top_grid.set_row_spacing(6);
    top_grid.set_column_spacing(10);
    let name_lbl = gtk::Label::new(Some(&app.t("refactor-method-name")));
    name_lbl.set_halign(gtk::Align::Start);
    let name_entry = gtk::Entry::new();
    name_entry.set_text(&sig.name);
    name_entry.set_hexpand(true);
    let ret_lbl = gtk::Label::new(Some(&app.t("refactor-return-type")));
    ret_lbl.set_halign(gtk::Align::Start);
    let ret_entry = gtk::Entry::new();
    ret_entry.set_text(&sig.return_type);
    ret_entry.set_hexpand(true);
    top_grid.attach(&name_lbl, 0, 0, 1, 1);
    top_grid.attach(&name_entry, 1, 0, 1, 1);
    top_grid.attach(&ret_lbl, 2, 0, 1, 1);
    top_grid.attach(&ret_entry, 3, 0, 1, 1);
    body.pack_start(&top_grid, false, false, 0);

    // Parameters header + Add button
    let param_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let p_title = gtk::Label::new(Some(&app.t("refactor-parameters")));
    add_class(&p_title, "glc-section-title");
    p_title.set_halign(gtk::Align::Start);
    let add_btn = gtk::Button::with_label("+ Add");
    add_class(&add_btn, "glc-outline");
    param_hdr.pack_start(&p_title, true, true, 0);
    param_hdr.pack_end(&add_btn, false, false, 0);
    body.pack_start(&param_hdr, false, false, 0);

    let rows_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_min_content_height(180);
    add_class(&scroll, "glc-refactor-scroll");
    scroll.add(&rows_box);
    body.pack_start(&scroll, true, true, 0);

    // Live signature preview
    let preview_lbl = gtk::Label::new(None);
    add_class(&preview_lbl, "glc-hover-sig");
    preview_lbl.set_halign(gtk::Align::Start);
    preview_lbl.set_xalign(0.0);
    preview_lbl.set_ellipsize(pango::EllipsizeMode::End);
    body.pack_start(&preview_lbl, false, false, 0);

    let params_state: Rc<RefCell<Vec<SignatureParam>>> = Rc::new(RefCell::new(sig.params.clone()));

    let update_preview = {
        let name_e = name_entry.clone();
        let ret_e = ret_entry.clone();
        let prev = preview_lbl.clone();
        let state = Rc::clone(&params_state);
        Rc::new(move || {
            let ps = state.borrow();
            let plist: Vec<String> = ps
                .iter()
                .map(|p| {
                    if p.param_type.is_empty() {
                        p.name.clone()
                    } else if sig.lang == Language::Go {
                        format!("{} {}", p.name, p.param_type)
                    } else {
                        format!("{}: {}", p.name, p.param_type)
                    }
                })
                .collect();
            let ret = ret_e.text();
            let ret_s = if ret.trim().is_empty() {
                String::new()
            } else {
                format!(" -> {}", ret.trim())
            };
            prev.set_text(&format!(
                "{}({}){ret_s}",
                name_e.text().trim(),
                plist.join(", ")
            ));
        })
    };

    // Helper to rebuild the parameter editor rows whenever items are added/removed/reordered.
    type RebuildFn = Rc<RefCell<Option<Box<dyn Fn()>>>>;
    let rebuild_slot: RebuildFn = Rc::new(RefCell::new(None));
    {
        let rows_c = rows_box.clone();
        let state = Rc::clone(&params_state);
        let up_prev = Rc::clone(&update_preview);
        let slot_c = Rc::clone(&rebuild_slot);
        *rebuild_slot.borrow_mut() = Some(Box::new(move || {
            for child in rows_c.children() {
                rows_c.remove(&child);
            }
            let len = state.borrow().len();
            for idx in 0..len {
                let p = state.borrow()[idx].clone();
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.set_margin_start(6);
                row.set_margin_end(6);
                row.set_margin_top(3);
                row.set_margin_bottom(3);

                let e_name = gtk::Entry::new();
                e_name.set_placeholder_text(Some("name"));
                e_name.set_text(&p.name);
                e_name.set_width_chars(14);
                {
                    let st = Rc::clone(&state);
                    let up = Rc::clone(&up_prev);
                    e_name.connect_changed(move |e| {
                        if let Some(item) = st.borrow_mut().get_mut(idx) {
                            item.name = e.text().to_string();
                        }
                        up();
                    });
                }

                let e_type = gtk::Entry::new();
                e_type.set_placeholder_text(Some("type"));
                e_type.set_text(&p.param_type);
                e_type.set_width_chars(14);
                {
                    let st = Rc::clone(&state);
                    let up = Rc::clone(&up_prev);
                    e_type.connect_changed(move |e| {
                        if let Some(item) = st.borrow_mut().get_mut(idx) {
                            item.param_type = e.text().to_string();
                        }
                        up();
                    });
                }

                let e_def = gtk::Entry::new();
                e_def.set_placeholder_text(Some("default at call sites"));
                e_def.set_text(&p.default_value);
                e_def.set_width_chars(12);
                e_def.set_sensitive(p.orig_index.is_none());
                {
                    let st = Rc::clone(&state);
                    e_def.connect_changed(move |e| {
                        if let Some(item) = st.borrow_mut().get_mut(idx) {
                            item.default_value = e.text().to_string();
                        }
                    });
                }

                let up_btn = gtk::Button::with_label("↑");
                add_class(&up_btn, "glc-find-toggle");
                up_btn.set_sensitive(idx > 0);
                {
                    let st = Rc::clone(&state);
                    let sl = Rc::clone(&slot_c);
                    up_btn.connect_clicked(move |_| {
                        if idx > 0 {
                            st.borrow_mut().swap(idx - 1, idx);
                            if let Some(ref f) = *sl.borrow() {
                                f();
                            }
                        }
                    });
                }

                let dn_btn = gtk::Button::with_label("↓");
                add_class(&dn_btn, "glc-find-toggle");
                dn_btn.set_sensitive(idx + 1 < len);
                {
                    let st = Rc::clone(&state);
                    let sl = Rc::clone(&slot_c);
                    dn_btn.connect_clicked(move |_| {
                        if idx + 1 < st.borrow().len() {
                            st.borrow_mut().swap(idx, idx + 1);
                            if let Some(ref f) = *sl.borrow() {
                                f();
                            }
                        }
                    });
                }

                let del_btn = gtk::Button::with_label("✕");
                add_class(&del_btn, "glc-find-toggle");
                {
                    let st = Rc::clone(&state);
                    let sl = Rc::clone(&slot_c);
                    del_btn.connect_clicked(move |_| {
                        if idx < st.borrow().len() {
                            st.borrow_mut().remove(idx);
                            if let Some(ref f) = *sl.borrow() {
                                f();
                            }
                        }
                    });
                }

                row.pack_start(&e_name, true, true, 0);
                row.pack_start(&e_type, true, true, 0);
                row.pack_start(&e_def, true, true, 0);
                row.pack_start(&up_btn, false, false, 0);
                row.pack_start(&dn_btn, false, false, 0);
                row.pack_start(&del_btn, false, false, 0);
                rows_c.pack_start(&row, false, false, 0);
            }
            rows_c.show_all();
            up_prev();
        }));
    }

    if let Some(ref f) = *rebuild_slot.borrow() {
        f();
    }
    {
        let up = Rc::clone(&update_preview);
        name_entry.connect_changed(move |_| up());
    }
    {
        let up = Rc::clone(&update_preview);
        ret_entry.connect_changed(move |_| up());
    }
    {
        let st = Rc::clone(&params_state);
        let sl = Rc::clone(&rebuild_slot);
        add_btn.connect_clicked(move |_| {
            let n = st.borrow().len() + 1;
            st.borrow_mut().push(SignatureParam {
                orig_index: None,
                name: format!("arg{n}"),
                param_type: String::new(),
                default_value: "0".into(),
            });
            if let Some(ref f) = *sl.borrow() {
                f();
            }
        });
    }

    dialog.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dialog.add_button(&app.t("refactor-do"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    ok.set_can_default(true);
    ok.grab_default();

    dialog.show_all();
    let resp = dialog.run();
    let spec = ChangeSignatureSpec {
        new_name: name_entry.text().to_string(),
        params: params_state.borrow().clone(),
        new_return_type: ret_entry.text().to_string(),
    };
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    // The rebuild closure and its slot reference each other: break the cycle.
    rebuild_slot.borrow_mut().take();

    if resp != gtk::ResponseType::Accept {
        app.editor.pane_canvas().grab_focus();
        return;
    }

    let res = app
        .state
        .borrow()
        .with_project_snapshot(|snap| plan_change_signature(snap, &rel, head, &spec));
    match res {
        Ok(plan) => finish_plan(app, plan, true),
        Err(e) => show_error(app, &e),
    }
}
