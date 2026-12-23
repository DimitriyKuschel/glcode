//! JetBrains-style Code Sense floating popups anchored to the editor caret/pointer:
//! - Code Completion (`Ctrl+Space` & live auto-popup): kind badge, CamelHump highlight, detail,
//!   live documentation side-preview, `↑/↓/PgUp/PgDn/Enter/Tab/Esc`.
//! - Parameter Info (`Ctrl+P` & auto inside `(...)`): highlights the active parameter.
//! - Quick Documentation / Hover (`Ctrl+Q` & mouse dwell): diagnostics + signature + doc comment.

use std::cell::RefCell;
use std::rc::Rc;

use glcode_core::linters::DiagnosticSeverity;
use gtk::prelude::*;

use super::style::add_class;
use super::App;
use crate::code_sense::{self, CompletionCandidate, CompletionKind, HoverInfo, SignatureHint};

pub(crate) struct CodeSensePopups {
    // Code Completion
    pub comp_pop: gtk::Popover,
    comp_list: gtk::ListBox,
    comp_scroll: gtk::ScrolledWindow,
    comp_doc_box: gtk::Box,
    comp_doc_label: gtk::Label,
    candidates: RefCell<Vec<CompletionCandidate>>,

    // Parameter Info (`Ctrl+P`)
    pub param_pop: gtk::Popover,
    param_label: gtk::Label,

    // Quick Documentation / Hover (`Ctrl+Q` & mouse dwell)
    pub hover_pop: gtk::Popover,
    hover_box: gtk::Box,
}

impl CodeSensePopups {
    pub fn new(anchor: &gtk::DrawingArea) -> Self {
        // ---- Completion Popover ----
        let comp_pop = gtk::Popover::new(Some(anchor));
        comp_pop.set_modal(false);
        comp_pop.set_position(gtk::PositionType::Bottom);
        comp_pop.set_constrain_to(gtk::PopoverConstraint::Window);
        add_class(&comp_pop, "glc-cs-pop");

        let comp_root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let comp_list = gtk::ListBox::new();
        comp_list.set_selection_mode(gtk::SelectionMode::Browse);
        comp_list.set_activate_on_single_click(false);
        add_class(&comp_list, "glc-cs-list");
        let comp_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        comp_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        comp_scroll.set_min_content_width(340);
        comp_scroll.set_max_content_height(260);
        comp_scroll.set_propagate_natural_height(true);
        comp_scroll.add(&comp_list);

        let comp_doc_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        add_class(&comp_doc_box, "glc-cs-doc");
        comp_doc_box.set_size_request(240, -1);
        let comp_doc_label = gtk::Label::new(None);
        comp_doc_label.set_halign(gtk::Align::Start);
        comp_doc_label.set_valign(gtk::Align::Start);
        comp_doc_label.set_xalign(0.0);
        comp_doc_label.set_line_wrap(true);
        comp_doc_label.set_max_width_chars(38);
        comp_doc_box.pack_start(&comp_doc_label, false, false, 0);
        comp_doc_box.set_no_show_all(true);

        comp_root.pack_start(&comp_scroll, true, true, 0);
        comp_root.pack_start(&comp_doc_box, false, false, 0);
        comp_root.show_all();
        comp_pop.add(&comp_root);

        // ---- Parameter Info Popover ----
        let param_pop = gtk::Popover::new(Some(anchor));
        param_pop.set_modal(false);
        param_pop.set_position(gtk::PositionType::Top);
        param_pop.set_constrain_to(gtk::PopoverConstraint::Window);
        add_class(&param_pop, "glc-cs-pop");
        add_class(&param_pop, "glc-param-pop");
        let param_label = gtk::Label::new(None);
        param_label.set_margin_start(10);
        param_label.set_margin_end(10);
        param_label.set_margin_top(6);
        param_label.set_margin_bottom(6);
        param_label.set_line_wrap(true);
        param_label.set_max_width_chars(78);
        param_label.show();
        param_pop.add(&param_label);

        // ---- Hover / Quick Doc Popover ----
        let hover_pop = gtk::Popover::new(Some(anchor));
        hover_pop.set_modal(false);
        hover_pop.set_position(gtk::PositionType::Top);
        hover_pop.set_constrain_to(gtk::PopoverConstraint::Window);
        add_class(&hover_pop, "glc-cs-pop");
        let hover_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        hover_box.set_margin_start(10);
        hover_box.set_margin_end(10);
        hover_box.set_margin_top(8);
        hover_box.set_margin_bottom(8);
        hover_box.set_size_request(280, -1);
        hover_box.show();
        hover_pop.add(&hover_box);

        Self {
            comp_pop,
            comp_list,
            comp_scroll,
            comp_doc_box,
            comp_doc_label,
            candidates: RefCell::new(Vec::new()),
            param_pop,
            param_label,
            hover_pop,
            hover_box,
        }
    }

    pub fn is_completion_open(&self) -> bool {
        self.comp_pop.is_visible()
    }

    pub fn hide_all(&self) {
        self.comp_pop.popdown();
        self.param_pop.popdown();
        self.hover_pop.popdown();
    }

    pub fn hide_completion(&self) {
        self.comp_pop.popdown();
    }

    pub fn hide_hover(&self) {
        self.hover_pop.popdown();
    }

    pub fn hide_param_info(&self) {
        self.param_pop.popdown();
    }
}

fn kind_color(theme: &glcode_core::themes::Theme, kind: CompletionKind) -> &str {
    match kind {
        CompletionKind::Function | CompletionKind::Method => &theme.syntax.function,
        CompletionKind::Class | CompletionKind::Struct | CompletionKind::Enum => {
            &theme.syntax.type_name
        }
        CompletionKind::Interface | CompletionKind::Trait => &theme.ui.info,
        CompletionKind::Keyword => &theme.syntax.keyword,
        CompletionKind::Postfix | CompletionKind::Template | CompletionKind::Snippet => {
            &theme.ui.warning
        }
        CompletionKind::Constant => &theme.syntax.constant,
        CompletionKind::Module => &theme.ui.success,
        CompletionKind::Variable | CompletionKind::Field => &theme.ui.accent,
    }
}

fn highlight_label(label: &str, positions: &[usize], accent: &str) -> String {
    let mut out = String::new();
    for (i, ch) in label.chars().enumerate() {
        let s = glib::markup_escape_text(&ch.to_string()).to_string();
        if positions.contains(&i) {
            out.push_str(&format!(
                "<span foreground='{accent}' weight='bold'>{s}</span>"
            ));
        } else {
            out.push_str(&s);
        }
    }
    out
}

fn update_doc_preview(app: &App) {
    let cs = &app.code_sense;
    let idx = cs
        .comp_list
        .selected_row()
        .and_then(|r| r.widget_name().parse::<usize>().ok());
    let cands = cs.candidates.borrow();
    if let Some(cand) = idx.and_then(|i| cands.get(i)) {
        if let Some(ref doc) = cand.documentation {
            let trimmed: String = doc.trim().chars().take(420).collect();
            if !trimmed.is_empty() {
                cs.comp_doc_label.set_text(&trimmed);
                cs.comp_doc_label.show();
                cs.comp_doc_box.show();
                return;
            }
        }
    }
    cs.comp_doc_box.hide();
}

/// Opens or refreshes the caret-anchored Code Completion popup.
pub(crate) fn show_completion(app: &Rc<App>, allow_lsp_wait_ms: u64, explicit: bool) {
    let cands = {
        app.state.borrow_mut().ensure_lsp_synced();
        let wb = app.state.borrow();
        code_sense::complete_at_caret(&wb, allow_lsp_wait_ms)
    };
    if cands.is_empty() {
        app.code_sense.hide_completion();
        if explicit {
            app.state.borrow_mut().status_message = app.t("status-no-completions");
            app.refresh_status();
        }
        return;
    }

    let Some(rect) = app.editor.caret_rect(&app.state.borrow()) else {
        return;
    };

    let cs = &app.code_sense;
    for child in cs.comp_list.children() {
        cs.comp_list.remove(&child);
    }

    let theme = app.state.borrow().theme.clone();
    let accent = theme.ui.accent.clone();
    let muted = theme.ui.text_muted.clone();

    for (idx, c) in cands.iter().enumerate() {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let badge = gtk::Label::new(None);
        add_class(&badge, "glc-cs-badge");
        let kc = kind_color(&theme, c.kind);
        badge.set_markup(&format!(
            "<span foreground='{kc}' weight='bold'>{}</span>",
            glib::markup_escape_text(c.kind.badge())
        ));
        badge.set_xalign(0.5);
        h.pack_start(&badge, false, false, 0);

        let lbl = gtk::Label::new(None);
        add_class(&lbl, "glc-mono");
        lbl.set_markup(&highlight_label(&c.label, &c.match_positions, &accent));
        lbl.set_halign(gtk::Align::Start);
        h.pack_start(&lbl, false, false, 0);

        if !c.detail.is_empty() {
            let det = gtk::Label::new(None);
            det.set_markup(&format!(
                "<span foreground='{muted}' size='small'>{}</span>",
                glib::markup_escape_text(&c.detail)
            ));
            det.set_ellipsize(pango::EllipsizeMode::End);
            det.set_max_width_chars(30);
            det.set_halign(gtk::Align::End);
            h.pack_end(&det, true, true, 0);
        }

        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&h);
        cs.comp_list.add(&row);
    }

    *cs.candidates.borrow_mut() = cands;
    cs.comp_list.show_all();
    if let Some(first) = cs.comp_list.row_at_index(0) {
        cs.comp_list.select_row(Some(&first));
    }
    update_doc_preview(app);

    cs.comp_pop.set_pointing_to(&rect);
    cs.comp_pop.popup();
    // Ensure editor canvas keeps focus so the user can keep typing to filter live!
    app.editor.canvas.grab_focus();
}

pub(crate) fn move_selection(app: &App, delta: i32) {
    let cs = &app.code_sense;
    let count = cs.comp_list.children().len() as i32;
    if count == 0 {
        return;
    }
    let cur = cs.comp_list.selected_row().map(|r| r.index()).unwrap_or(-1);
    let next = (cur + delta).rem_euclid(count);
    if let Some(row) = cs.comp_list.row_at_index(next) {
        cs.comp_list.select_row(Some(&row));
        let alloc = row.allocation();
        cs.comp_scroll
            .vadjustment()
            .clamp_page(alloc.y() as f64, (alloc.y() + alloc.height()) as f64);
        update_doc_preview(app);
    }
}

pub(crate) fn accept_selected(app: &Rc<App>) -> bool {
    let cs = &app.code_sense;
    let idx = cs
        .comp_list
        .selected_row()
        .and_then(|r| r.widget_name().parse::<usize>().ok())
        .unwrap_or(0);
    let cand = cs.candidates.borrow().get(idx).cloned();
    cs.hide_completion();
    let Some(cand) = cand else {
        return false;
    };
    let ok = app
        .state
        .borrow_mut()
        .accept_completion(&cand)
        .unwrap_or(false);
    if ok {
        app.after_edit();
    }
    ok
}

/// Intercepts navigation/confirm/dismiss keys when the completion popup is open.
pub(crate) fn handle_completion_key(app: &Rc<App>, ev: &gdk::EventKey) -> bool {
    use gdk::keys::constants as key;
    if !app.code_sense.is_completion_open() {
        return false;
    }
    match ev.keyval() {
        key::Down => {
            move_selection(app, 1);
            true
        }
        key::Up => {
            move_selection(app, -1);
            true
        }
        key::Page_Down => {
            move_selection(app, 6);
            true
        }
        key::Page_Up => {
            move_selection(app, -6);
            true
        }
        key::Return | key::KP_Enter | key::Tab => {
            accept_selected(app);
            true
        }
        key::Escape => {
            app.code_sense.hide_completion();
            true
        }
        _ => false,
    }
}

/// Shows Parameter Info (`Ctrl+P` or automatic inside call parens) above the caret.
pub(crate) fn show_parameter_info(app: &Rc<App>, explicit: bool) {
    let hint: Option<SignatureHint> = {
        app.state.borrow_mut().ensure_lsp_synced();
        let wb = app.state.borrow();
        code_sense::signature_help_at_caret(&wb)
    };
    let Some(hint) = hint else {
        app.code_sense.hide_param_info();
        if explicit {
            app.state.borrow_mut().status_message = app.t("status-no-param-info");
            app.refresh_status();
        }
        return;
    };
    let Some(rect) = app.editor.caret_rect(&app.state.borrow()) else {
        return;
    };
    let accent = app.state.borrow().theme.ui.accent.clone();
    let muted = app.state.borrow().theme.ui.text_muted.clone();

    let markup = if hint.parameters.is_empty() {
        glib::markup_escape_text(&hint.label).to_string()
    } else {
        let formatted_params: Vec<String> = hint
            .parameters
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let esc = glib::markup_escape_text(p);
                if i == hint.active_parameter {
                    format!(
                        "<span foreground='{accent}' weight='bold' underline='single'>{esc}</span>"
                    )
                } else {
                    format!("<span foreground='{muted}'>{esc}</span>")
                }
            })
            .collect();
        if let Some(open) = hint.label.find('(') {
            if let Some(close) = hint.label.rfind(')') {
                format!(
                    "{}({}){}",
                    glib::markup_escape_text(&hint.label[..open]),
                    formatted_params.join(", "),
                    glib::markup_escape_text(&hint.label[close + 1..])
                )
            } else {
                formatted_params.join(", ")
            }
        } else {
            formatted_params.join(", ")
        }
    };
    app.code_sense.param_label.set_markup(&markup);
    app.code_sense.param_pop.set_pointing_to(&rect);
    app.code_sense.param_pop.popup();
    app.editor.canvas.grab_focus();
}

/// Shows Quick Documentation (`Ctrl+Q`) at the caret or mouse Hover at `(line0, col0)`.
pub(crate) fn show_hover_at(
    app: &Rc<App>,
    line0: usize,
    col0: usize,
    rect: gdk::Rectangle,
    explicit: bool,
) {
    let info: HoverInfo = {
        app.state.borrow_mut().ensure_lsp_synced();
        let wb = app.state.borrow();
        code_sense::hover_at(&wb, line0, col0)
    };
    if info.is_empty() {
        app.code_sense.hide_hover();
        if explicit {
            app.state.borrow_mut().status_message = app.t("status-no-quick-doc");
            app.refresh_status();
        }
        return;
    }

    let cs = &app.code_sense;
    for child in cs.hover_box.children() {
        cs.hover_box.remove(&child);
    }

    let theme = app.state.borrow().theme.clone();
    for (sev, msg) in &info.diagnostics {
        let color = match sev {
            DiagnosticSeverity::Error => &theme.ui.error,
            DiagnosticSeverity::Warning => &theme.ui.warning,
            _ => &theme.ui.info,
        };
        let lbl = gtk::Label::new(None);
        lbl.set_markup(&format!(
            "<span foreground='{color}' weight='bold'>●</span> {}",
            glib::markup_escape_text(msg)
        ));
        lbl.set_halign(gtk::Align::Start);
        lbl.set_xalign(0.0);
        lbl.set_line_wrap(true);
        lbl.set_max_width_chars(64);
        cs.hover_box.pack_start(&lbl, false, false, 0);
    }

    if let Some(ref sig) = info.signature {
        let lbl = gtk::Label::new(Some(sig));
        add_class(&lbl, "glc-hover-sig");
        lbl.set_halign(gtk::Align::Start);
        lbl.set_xalign(0.0);
        lbl.set_selectable(true);
        lbl.set_line_wrap(true);
        lbl.set_max_width_chars(66);
        cs.hover_box.pack_start(&lbl, false, false, 0);
    }

    if let Some(ref doc) = info.documentation {
        let clean: String = doc.trim().chars().take(900).collect();
        let lbl = gtk::Label::new(Some(&clean));
        lbl.set_halign(gtk::Align::Start);
        lbl.set_xalign(0.0);
        lbl.set_selectable(true);
        lbl.set_line_wrap(true);
        lbl.set_max_width_chars(66);
        cs.hover_box.pack_start(&lbl, false, false, 0);
    }

    if let Some(ref loc) = info.location {
        let lbl = gtk::Label::new(None);
        lbl.set_markup(&format!(
            "<span foreground='{}' size='small'>{}</span>",
            theme.ui.text_muted,
            glib::markup_escape_text(loc)
        ));
        lbl.set_halign(gtk::Align::End);
        cs.hover_box.pack_start(&lbl, false, false, 0);
    }

    cs.hover_box.show_all();
    cs.hover_pop.set_pointing_to(&rect);
    // A timer started for an earlier popup must not hide this one.
    app.editor.next_hover_gen();
    cs.hover_pop.popup();
    if explicit {
        app.editor.canvas.grab_focus();
    }
}

pub(crate) fn show_quick_doc_at_caret(app: &Rc<App>) {
    let pos = {
        let wb = app.state.borrow();
        let Some(tab) = wb.active_tab() else { return };
        let (l0, c0) = tab
            .doc
            .buffer
            .byte_to_line_col(tab.doc.cursors.primary().head);
        let rect = app.editor.caret_rect(&wb);
        rect.map(|r| (l0, c0, r))
    };
    if let Some((l0, c0, rect)) = pos {
        show_hover_at(app, l0, c0, rect, true);
    }
}

pub(crate) fn connect(app: &Rc<App>) {
    let cs = &app.code_sense;
    {
        let app = Rc::clone(app);
        cs.comp_list.connect_row_selected(move |_, _| {
            update_doc_preview(&app);
        });
    }
    {
        let app = Rc::clone(app);
        cs.comp_list.connect_row_activated(move |_, _| {
            accept_selected(&app);
        });
    }
}
