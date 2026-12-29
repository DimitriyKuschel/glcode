//! JetBrains-style collapsible In-File Find & Replace bar (`Ctrl+F` / `Ctrl+R`).
//!
//! Sits right above the editor canvas, highlights all live matches on the Cairo canvas,
//! displays `N/M` match counter, supports Match Case (`Aa`), Whole Word (`W`), Regex (`.*`),
//! Next (`Enter` / `F3`), Previous (`Shift+Enter` / `Shift+F3`), Replace, Replace All, and `Esc`.

use std::cell::Cell;
use std::rc::Rc;

use glcode_editor::DocumentFindOptions;
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::{add_class, set_class};
use super::{editor, App};
use crate::icons::IconId;

pub(crate) struct EditorFindBar {
    pub revealer: gtk::Revealer,
    find_entry: gtk::Entry,
    replace_row: gtk::Box,
    replace_entry: gtk::Entry,
    count_label: gtk::Label,
    case_btn: gtk::ToggleButton,
    word_btn: gtk::ToggleButton,
    regex_btn: gtk::ToggleButton,
    prev_btn: gtk::Button,
    next_btn: gtk::Button,
    toggle_replace_btn: gtk::ToggleButton,
    replace_btn: gtk::Button,
    replace_all_btn: gtk::Button,
    close_btn: gtk::Button,
    /// Opened from the split pane: it searches that pane's file.
    in_split: Cell<bool>,
}

fn mini_toggle(label: &str) -> gtk::ToggleButton {
    let b = gtk::ToggleButton::with_label(label);
    add_class(&b, "glc-find-toggle");
    b.set_can_focus(false);
    b.set_valign(gtk::Align::Center);
    b
}

impl EditorFindBar {
    pub fn new() -> Self {
        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        revealer.set_transition_duration(120);

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 4);
        add_class(&outer, "glc-editor-find");

        // Row 1: Find
        let find_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let toggle_replace_btn = gtk::ToggleButton::with_label("▸");
        add_class(&toggle_replace_btn, "glc-find-toggle");
        toggle_replace_btn.set_can_focus(false);

        let find_entry = gtk::Entry::new();
        find_entry.set_width_chars(28);
        find_entry.set_hexpand(true);

        let case_btn = mini_toggle("Aa");
        let word_btn = mini_toggle("W");
        let regex_btn = mini_toggle(".*");

        let count_label = gtk::Label::new(None);
        add_class(&count_label, "glc-muted");
        add_class(&count_label, "glc-small");
        count_label.set_width_chars(10);

        let prev_btn = gtk::Button::with_label("↑");
        add_class(&prev_btn, "glc-find-toggle");
        prev_btn.set_can_focus(false);

        let next_btn = gtk::Button::with_label("↓");
        add_class(&next_btn, "glc-find-toggle");
        next_btn.set_can_focus(false);

        let close_btn = gtk::Button::new();
        add_class(&close_btn, "glc-icon");
        close_btn.set_relief(gtk::ReliefStyle::None);
        close_btn.set_can_focus(false);
        close_btn.add(&icon_image(IconId::Close, "#888888", 13, 1));

        find_row.pack_start(&toggle_replace_btn, false, false, 0);
        find_row.pack_start(&find_entry, true, true, 0);
        find_row.pack_start(&case_btn, false, false, 0);
        find_row.pack_start(&word_btn, false, false, 0);
        find_row.pack_start(&regex_btn, false, false, 0);
        find_row.pack_start(&count_label, false, false, 4);
        find_row.pack_start(&prev_btn, false, false, 0);
        find_row.pack_start(&next_btn, false, false, 0);
        find_row.pack_end(&close_btn, false, false, 0);

        // Row 2: Replace
        let replace_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_size_request(24, -1);
        let replace_entry = gtk::Entry::new();
        replace_entry.set_width_chars(28);
        replace_entry.set_hexpand(true);
        let replace_btn = gtk::Button::with_label("Replace");
        add_class(&replace_btn, "glc-outline");
        replace_btn.set_can_focus(false);
        let replace_all_btn = gtk::Button::with_label("Replace All");
        add_class(&replace_all_btn, "glc-outline");
        replace_all_btn.set_can_focus(false);

        replace_row.pack_start(&spacer, false, false, 0);
        replace_row.pack_start(&replace_entry, true, true, 0);
        replace_row.pack_start(&replace_btn, false, false, 0);
        replace_row.pack_start(&replace_all_btn, false, false, 0);
        replace_row.set_no_show_all(true);

        outer.pack_start(&find_row, false, false, 0);
        outer.pack_start(&replace_row, false, false, 0);
        outer.show_all();
        revealer.add(&outer);

        Self {
            revealer,
            find_entry,
            replace_row,
            replace_entry,
            count_label,
            case_btn,
            word_btn,
            regex_btn,
            prev_btn,
            next_btn,
            toggle_replace_btn,
            replace_btn,
            replace_all_btn,
            close_btn,
            in_split: Cell::new(false),
        }
    }

    pub fn is_open(&self) -> bool {
        self.revealer.reveals_child()
    }

    pub fn apply_labels(&self, app: &App) {
        let wb = app.state.borrow();
        let t = |k: &str| wb.l10n.t(k);
        self.find_entry
            .set_placeholder_text(Some(&t("find-in-file-placeholder")));
        self.replace_entry
            .set_placeholder_text(Some(&t("replace-placeholder")));
        self.replace_btn.set_label(&t("action-replace"));
        self.replace_all_btn.set_label(&t("action-replace-all"));
        self.case_btn.set_tooltip_text(Some(&t("find-case")));
        self.word_btn.set_tooltip_text(Some(&t("find-words")));
        self.regex_btn.set_tooltip_text(Some(&t("find-regex")));
    }

    fn current_opts(&self) -> DocumentFindOptions {
        DocumentFindOptions {
            case_sensitive: self.case_btn.is_active(),
            whole_word: self.word_btn.is_active(),
            is_regex: self.regex_btn.is_active(),
        }
    }
}

pub(crate) fn open(app: &Rc<App>, with_replace: bool, prefill: Option<&str>) {
    let bar = &app.editor_find;
    bar.in_split.set(app.editor.editing_split.get());
    bar.revealer.set_reveal_child(true);
    bar.toggle_replace_btn.set_active(with_replace);
    bar.replace_row.set_visible(with_replace);
    bar.toggle_replace_btn
        .set_label(if with_replace { "▾" } else { "▸" });
    if let Some(text) = prefill.filter(|s| !s.is_empty() && !s.contains('\n')) {
        bar.find_entry.set_text(text);
    }
    refresh_matches(app, false);
    if with_replace && !bar.find_entry.text().is_empty() {
        bar.replace_entry.grab_focus();
        bar.replace_entry.select_region(0, -1);
    } else {
        bar.find_entry.grab_focus();
        bar.find_entry.select_region(0, -1);
    }
}

pub(crate) fn close(app: &Rc<App>) {
    app.editor_find.revealer.set_reveal_child(false);
    app.state.borrow_mut().clear_in_file_find();
    let editor = &app.editor;
    editor.canvas.queue_draw();
    editor.split_canvas.queue_draw();
    // The focus stays in the pane that has it, else goes back to the searched one.
    let split_shown = editor.split_box.is_visible();
    let to_split = !editor.canvas.has_focus()
        && split_shown
        && (editor.split_canvas.has_focus() || app.editor_find.in_split.get());
    if to_split {
        editor.split_canvas.grab_focus();
    } else {
        editor.canvas.grab_focus();
    }
}

/// Runs `f` in the pane the bar searches.
fn in_pane<R>(app: &Rc<App>, f: impl FnOnce() -> R) -> R {
    let in_split = app.editor_find.in_split.get() && app.editor.split_box.is_visible();
    editor::run_in_pane(app, in_split, f)
}

pub(crate) fn refresh_matches(app: &Rc<App>, jump: bool) {
    in_pane(app, || refresh_matches_here(app, jump));
}

fn refresh_matches_here(app: &Rc<App>, jump: bool) {
    let bar = &app.editor_find;
    let query = bar.find_entry.text().to_string();
    let opts = bar.current_opts();
    let (total, active_idx) = {
        let mut wb = app.state.borrow_mut();
        wb.update_in_file_find(&query, opts);
        let total = wb.in_file_matches.len();
        let active = if jump && total > 0 {
            wb.jump_in_file_match(true).map(|(i, _)| i)
        } else if total > 0 {
            wb.active_tab().and_then(|t| {
                let head = t.doc.cursors.primary().start();
                wb.in_file_matches
                    .iter()
                    .position(|m| m.start == head)
                    .map(|i| i + 1)
            })
        } else {
            None
        };
        (total, active)
    };
    if query.is_empty() {
        bar.count_label.set_text("");
        set_class(&bar.count_label, "glc-error-text", false);
    } else if total == 0 {
        bar.count_label.set_text("0/0");
        set_class(&bar.count_label, "glc-error-text", true);
    } else {
        let label = match active_idx {
            Some(i) => format!("{i}/{total}"),
            None => format!("{total}"),
        };
        bar.count_label.set_text(&label);
        set_class(&bar.count_label, "glc-error-text", false);
    }
    if jump {
        app.after_cursor_move(true);
    } else {
        app.editor.canvas.queue_draw();
        app.editor.split_canvas.queue_draw();
    }
}

pub(crate) fn jump_match(app: &Rc<App>, forward: bool) {
    in_pane(app, || jump_match_here(app, forward));
}

fn jump_match_here(app: &Rc<App>, forward: bool) {
    let res = app.state.borrow_mut().jump_in_file_match(forward);
    if let Some((idx, total)) = res {
        app.editor_find
            .count_label
            .set_text(&format!("{idx}/{total}"));
        set_class(&app.editor_find.count_label, "glc-error-text", false);
        app.after_cursor_move(true);
    }
}

pub(crate) fn connect(app: &Rc<App>) {
    let bar = &app.editor_find;

    {
        let app = Rc::clone(app);
        bar.find_entry
            .connect_changed(move |_| refresh_matches(&app, false));
    }
    {
        let app = Rc::clone(app);
        bar.find_entry
            .connect_activate(move |_| jump_match(&app, true));
    }
    {
        let app = Rc::clone(app);
        bar.find_entry.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
            match ev.keyval() {
                key::Escape => {
                    close(&app);
                    glib::Propagation::Stop
                }
                key::Return | key::KP_Enter if shift => {
                    jump_match(&app, false);
                    glib::Propagation::Stop
                }
                key::F3 => {
                    jump_match(&app, !shift);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    {
        let app = Rc::clone(app);
        bar.replace_entry.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                close(&app);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        bar.replace_entry.connect_activate(move |_| {
            let rep = app.editor_find.replace_entry.text().to_string();
            in_pane(&app, || {
                if app.state.borrow_mut().in_file_replace_current(&rep) {
                    refresh_matches(&app, false);
                    app.after_edit();
                }
            });
        });
    }
    for btn in [&bar.case_btn, &bar.word_btn, &bar.regex_btn] {
        let app = Rc::clone(app);
        btn.connect_toggled(move |_| refresh_matches(&app, false));
    }
    {
        let app = Rc::clone(app);
        bar.prev_btn
            .connect_clicked(move |_| jump_match(&app, false));
    }
    {
        let app = Rc::clone(app);
        bar.next_btn
            .connect_clicked(move |_| jump_match(&app, true));
    }
    {
        let app = Rc::clone(app);
        bar.toggle_replace_btn.connect_toggled(move |b| {
            let on = b.is_active();
            b.set_label(if on { "▾" } else { "▸" });
            app.editor_find.replace_row.set_visible(on);
        });
    }
    {
        let app = Rc::clone(app);
        bar.replace_btn.connect_clicked(move |_| {
            let rep = app.editor_find.replace_entry.text().to_string();
            in_pane(&app, || {
                if app.state.borrow_mut().in_file_replace_current(&rep) {
                    refresh_matches(&app, false);
                    app.after_edit();
                }
            });
        });
    }
    {
        let app = Rc::clone(app);
        bar.replace_all_btn.connect_clicked(move |_| {
            let rep = app.editor_find.replace_entry.text().to_string();
            in_pane(&app, || {
                if app.state.borrow_mut().in_file_replace_all(&rep) > 0 {
                    refresh_matches(&app, false);
                    app.after_edit();
                }
            });
        });
    }
    {
        let app = Rc::clone(app);
        bar.close_btn.connect_clicked(move |_| close(&app));
    }
}
