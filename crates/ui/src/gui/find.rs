//! Find in Files popup (Ctrl+Shift+F, Project view "Find in Files…"): live trigram-accelerated
//! search over the workspace index with Match case / Words / Regex toggles (Alt+C / Alt+W /
//! Alt+X), project or directory scope, a file mask, and keyboard navigation of the results.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use glcode_index::replace::{
    apply_replace_preview, preview_replace, replace_in_text, FindInFilesQuery,
};
use gtk::prelude::*;

use super::assets::{icon_image, set_icon};
use super::style::{add_class, file_type_color, set_class};
use super::App;
use crate::icons::IconId;

const MAX_MATCHES: usize = 500;

struct Hit {
    rel: String,
    line: u32,
    column: u32,
    length: usize,
}

pub(crate) struct FindPopup {
    pub scrim: gtk::DrawingArea,
    pub popup: gtk::Box,
    title: gtk::Label,
    search_icon: gtk::Image,
    entry: gtk::Entry,
    replace_row: gtk::Box,
    replace_entry: gtk::Entry,
    replace_all_btn: gtk::Button,
    replace_mode: Cell<bool>,
    case_btn: gtk::ToggleButton,
    word_btn: gtk::ToggleButton,
    regex_btn: gtk::ToggleButton,
    scope_project: gtk::Button,
    scope_dir: gtk::Button,
    scope_dir_label: gtk::Label,
    mask: gtk::Entry,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Label,
    summary: gtk::Label,
    hint: gtk::Label,
    dir: RefCell<String>,
    use_dir: Cell<bool>,
    hits: RefCell<Vec<Hit>>,
    generation: Cell<u64>,
}

fn toggle(text: &str) -> gtk::ToggleButton {
    let b = gtk::ToggleButton::with_label(text);
    add_class(&b, "glc-find-toggle");
    b.set_can_focus(false);
    b.set_valign(gtk::Align::Center);
    b
}

impl FindPopup {
    pub fn new() -> Self {
        let scrim = gtk::DrawingArea::new();
        scrim.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
        scrim.set_no_show_all(true);

        let popup = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&popup, "glc-popup");
        popup.set_halign(gtk::Align::Center);
        popup.set_valign(gtk::Align::Start);
        popup.set_margin_top(54);
        popup.set_size_request(820, -1);
        popup.set_no_show_all(true);

        // Title row: title · scope · mask · toggles
        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        title_row.set_margin_start(14);
        title_row.set_margin_end(10);
        title_row.set_margin_top(8);
        let title = gtk::Label::new(None);
        add_class(&title, "glc-prompt-title");
        title.set_margin_end(10);
        title_row.pack_start(&title, false, false, 0);
        let scope_project = gtk::Button::new();
        scope_project.add(&gtk::Label::new(None));
        add_class(&scope_project, "glc-scope");
        scope_project.set_can_focus(false);
        let scope_dir = gtk::Button::new();
        let scope_dir_label = gtk::Label::new(None);
        scope_dir_label.set_ellipsize(pango::EllipsizeMode::Start);
        scope_dir_label.set_max_width_chars(36);
        scope_dir.add(&scope_dir_label);
        add_class(&scope_dir, "glc-scope");
        scope_dir.set_can_focus(false);
        title_row.pack_start(&scope_project, false, false, 0);
        title_row.pack_start(&scope_dir, false, false, 0);
        let case_btn = toggle("Aa");
        let word_btn = toggle("W");
        let regex_btn = toggle(".*");
        title_row.pack_end(&regex_btn, false, false, 0);
        title_row.pack_end(&word_btn, false, false, 0);
        title_row.pack_end(&case_btn, false, false, 0);
        let mask = gtk::Entry::new();
        add_class(&mask, "glc-find-mask");
        mask.set_width_chars(14);
        mask.set_margin_end(8);
        title_row.pack_end(&mask, false, false, 0);

        // Entry row
        let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        entry_row.set_margin_start(14);
        entry_row.set_margin_end(14);
        entry_row.set_margin_top(4);
        entry_row.set_margin_bottom(4);
        let search_icon = gtk::Image::new();
        entry_row.pack_start(&search_icon, false, false, 0);
        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry_row.pack_start(&entry, true, true, 0);

        // Replace row (shown in Replace in Files mode, Ctrl+Shift+R)
        let replace_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        replace_row.set_margin_start(14);
        replace_row.set_margin_end(14);
        replace_row.set_margin_top(2);
        replace_row.set_margin_bottom(6);
        let replace_entry = gtk::Entry::new();
        replace_entry.set_hexpand(true);
        let replace_all_btn = gtk::Button::with_label("Replace All");
        add_class(&replace_all_btn, "glc-accent");
        replace_row.pack_start(&replace_entry, true, true, 0);
        replace_row.pack_end(&replace_all_btn, false, false, 0);
        replace_row.set_no_show_all(true);

        let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&header, "glc-popup-header");
        header.pack_start(&title_row, false, false, 0);
        header.pack_start(&entry_row, false, false, 0);
        header.pack_start(&replace_row, false, false, 0);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Browse);
        list.set_activate_on_single_click(true);
        list.set_margin_top(4);
        list.set_margin_bottom(4);
        let empty = gtk::Label::new(None);
        add_class(&empty, "glc-empty");
        empty.set_margin_top(28);
        empty.set_margin_bottom(28);
        empty.show();
        list.set_placeholder(Some(&empty));
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_min_content_height(140);
        scroll.set_max_content_height(440);
        scroll.set_propagate_natural_height(true);
        scroll.add(&list);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        add_class(&footer, "glc-popup-footer");
        let summary = gtk::Label::new(None);
        add_class(&summary, "glc-small");
        summary.set_halign(gtk::Align::Start);
        summary.set_ellipsize(pango::EllipsizeMode::End);
        let hint = gtk::Label::new(None);
        add_class(&hint, "glc-muted");
        add_class(&hint, "glc-small");
        for l in [&summary, &hint] {
            l.set_margin_top(6);
            l.set_margin_bottom(7);
        }
        summary.set_margin_start(14);
        hint.set_margin_end(14);
        footer.pack_start(&summary, true, true, 0);
        footer.pack_end(&hint, false, false, 0);

        popup.pack_start(&header, false, false, 0);
        popup.pack_start(&scroll, true, true, 0);
        popup.pack_start(&footer, false, false, 0);

        Self {
            scrim,
            popup,
            title,
            search_icon,
            entry,
            replace_row,
            replace_entry,
            replace_all_btn,
            replace_mode: Cell::new(false),
            case_btn,
            word_btn,
            regex_btn,
            scope_project,
            scope_dir,
            scope_dir_label,
            mask,
            list,
            scroll,
            empty,
            summary,
            hint,
            dir: RefCell::new(String::new()),
            use_dir: Cell::new(false),
            hits: RefCell::new(Vec::new()),
            generation: Cell::new(0),
        }
    }

    pub fn is_open(&self) -> bool {
        self.popup.is_visible()
    }

    pub fn apply_labels(&self, app: &App) {
        let wb = app.state.borrow();
        self.title.set_text(&wb.l10n.t("find-title"));
        self.entry
            .set_placeholder_text(Some(&wb.l10n.t("find-placeholder")));
        self.replace_entry
            .set_placeholder_text(Some(&wb.l10n.t("replace-placeholder")));
        self.replace_all_btn
            .set_label(&wb.l10n.t("action-replace-all"));
        self.mask
            .set_placeholder_text(Some(&wb.l10n.t("find-mask")));
        if let Some(lbl) = self
            .scope_project
            .child()
            .and_then(|c| c.downcast::<gtk::Label>().ok())
        {
            lbl.set_text(&wb.l10n.t("find-in-project"));
        }
        self.case_btn
            .set_tooltip_text(Some(&format!("{}  (Alt+C)", wb.l10n.t("find-case"))));
        self.word_btn
            .set_tooltip_text(Some(&format!("{}  (Alt+W)", wb.l10n.t("find-words"))));
        self.regex_btn
            .set_tooltip_text(Some(&format!("{}  (Alt+X)", wb.l10n.t("find-regex"))));
        self.hint.set_text(&wb.l10n.t("find-hint"));
        self.empty.set_text(&wb.l10n.t("find-empty"));
    }

    fn sync_scope(&self, app: &App) {
        let dir = self.dir.borrow().clone();
        self.scope_dir.set_visible(!dir.is_empty());
        let label = app.state.borrow().l10n.t("find-in-dir");
        self.scope_dir_label.set_text(&format!("{label}: {dir}"));
        set_class(
            &self.scope_project,
            "glc-active",
            !self.use_dir.get() || dir.is_empty(),
        );
        set_class(
            &self.scope_dir,
            "glc-active",
            self.use_dir.get() && !dir.is_empty(),
        );
    }

    fn move_selection(&self, delta: i32) {
        let count = self.list.children().len() as i32;
        if count == 0 {
            return;
        }
        let cur = self.list.selected_row().map(|r| r.index()).unwrap_or(-1);
        let next = (cur + delta).clamp(0, count - 1);
        if let Some(row) = self.list.row_at_index(next) {
            self.list.select_row(Some(&row));
            let alloc = row.allocation();
            self.scroll
                .vadjustment()
                .clamp_page(alloc.y() as f64, (alloc.y() + alloc.height()) as f64);
        }
    }
}

/// Escapes glob metacharacters in a literal directory path.
fn glob_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '*' | '?' | '[' | ']' | '{' | '}' => {
                out.push('[');
                out.push(ch);
                out.push(']');
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Builds the include glob from a directory scope and a comma-separated file mask.
fn include_glob(dir: Option<&str>, mask: &str) -> Option<String> {
    let parts: Vec<&str> = mask
        .split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .collect();
    let mask = match parts.as_slice() {
        [] => None,
        [one] => Some(one.to_string()),
        many => Some(format!("{{{}}}", many.join(","))),
    };
    match (dir.filter(|d| !d.is_empty()), mask) {
        (None, None) => None,
        (None, Some(m)) => Some(m),
        (Some(d), None) => Some(format!("{}/**", glob_escape(d))),
        (Some(d), Some(m)) => Some(format!("{}/**/{m}", glob_escape(d))),
    }
}

/// Markup for one result line: leading whitespace trimmed, match highlighted, long lines clipped.
fn line_markup(text: &str, column: u32, length: usize, accent: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = (column.saturating_sub(1) as usize).min(chars.len());
    let end = (start + length).min(chars.len());
    let lead = chars
        .iter()
        .take_while(|c| c.is_whitespace())
        .count()
        .min(start);
    // Keep the match visible on very long lines.
    let from = if start.saturating_sub(lead) > 60 {
        start - 40
    } else {
        lead
    };
    let to = (end + 120).min(chars.len());
    let esc = |s: &[char]| glib::markup_escape_text(&s.iter().collect::<String>()).to_string();
    format!(
        "{}{}<span foreground='{accent}' weight='bold' underline='single'>{}</span>{}{}",
        if from > lead { "…" } else { "" },
        esc(&chars[from..start]),
        esc(&chars[start..end]),
        esc(&chars[end..to]),
        if to < chars.len() { "…" } else { "" },
    )
}

fn run_search(app: &App) {
    let fp = &app.find;
    for child in fp.list.children() {
        fp.list.remove(&child);
    }
    fp.hits.borrow_mut().clear();
    let pattern = fp.entry.text().to_string();
    if pattern.is_empty() {
        fp.summary.set_text("");
        return;
    }
    let dir = fp.dir.borrow().clone();
    let scope_dir = if fp.use_dir.get() {
        Some(dir.as_str())
    } else {
        None
    };
    let query = FindInFilesQuery {
        pattern,
        is_regex: fp.regex_btn.is_active(),
        case_sensitive: fp.case_btn.is_active(),
        whole_word: fp.word_btn.is_active(),
        include_glob: include_glob(scope_dir, &fp.mask.text()),
        exclude_glob: None,
        max_matches: MAX_MATCHES,
    };
    let wb = app.state.borrow();
    let report = match wb.index.find_advanced(&query) {
        Ok(r) => r,
        Err(err) => {
            fp.summary.set_text(&err);
            set_class(&fp.summary, "glc-error-text", true);
            return;
        }
    };
    set_class(&fp.summary, "glc-error-text", false);
    let scale = fp.list.scale_factor();
    let accent = wb.theme.ui.accent.clone();
    let mut files = std::collections::HashSet::new();
    let mut hits = Vec::with_capacity(report.matches.len());
    for (idx, m) in report.matches.iter().enumerate() {
        files.insert(m.rel_path.as_str());
        let name = m.rel_path.rsplit('/').next().unwrap_or(&m.rel_path);
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row_box.set_margin_start(10);
        row_box.set_margin_end(10);
        row_box.set_margin_top(3);
        row_box.set_margin_bottom(3);
        row_box.pack_start(
            &icon_image(IconId::FileCode, file_type_color(name), 16, scale),
            false,
            false,
            0,
        );
        let text = gtk::Label::new(None);
        add_class(&text, "glc-find-line");
        text.set_markup(&line_markup(&m.line_text, m.column, m.length, &accent));
        text.set_halign(gtk::Align::Start);
        text.set_ellipsize(pango::EllipsizeMode::End);
        row_box.pack_start(&text, true, true, 0);
        let loc = gtk::Label::new(Some(&format!("{name} {}", m.line)));
        add_class(&loc, "glc-muted");
        add_class(&loc, "glc-small");
        loc.set_tooltip_text(Some(&m.rel_path));
        row_box.pack_end(&loc, false, false, 0);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&idx.to_string());
        row.add(&row_box);
        fp.list.add(&row);
        hits.push(Hit {
            rel: m.rel_path.clone(),
            line: m.line,
            column: m.column,
            length: m.length,
        });
    }
    let key = if report.truncated {
        "find-summary-more"
    } else {
        "find-summary"
    };
    fp.summary.set_text(&wb.l10n.t_args(
        key,
        &[
            ("matches", &report.matches.len().to_string()),
            ("files", &files.len().to_string()),
        ],
    ));
    drop(wb);
    *fp.hits.borrow_mut() = hits;
    fp.list.show_all();
    if let Some(first) = fp.list.row_at_index(0) {
        fp.list.select_row(Some(&first));
    }
    fp.scroll.vadjustment().set_value(0.0);
}

/// Debounces searches while typing (the index query itself is fast; widget churn is not).
fn schedule_search(app: &Rc<App>) {
    let gen = app.find.generation.get() + 1;
    app.find.generation.set(gen);
    let app = Rc::clone(app);
    glib::timeout_add_local_once(Duration::from_millis(90), move || {
        if app.find.generation.get() == gen && app.find.is_open() {
            run_search(&app);
        }
    });
}

/// Opens Find in Files, scoped to directory `dir` (`""` = whole project), optionally prefilled.
pub(crate) fn open(app: &Rc<App>, dir: &str, prefill: Option<&str>) {
    open_with_mode(app, dir, prefill, false);
}

/// Opens Replace in Files (`Ctrl+Shift+R`), scoped to `dir`.
pub(crate) fn open_replace(app: &Rc<App>, dir: &str, prefill: Option<&str>) {
    open_with_mode(app, dir, prefill, true);
}

fn open_with_mode(app: &Rc<App>, dir: &str, prefill: Option<&str>, replace: bool) {
    let fp = &app.find;
    fp.replace_mode.set(replace);
    *fp.dir.borrow_mut() = dir.to_string();
    fp.use_dir.set(!dir.is_empty());
    let (muted, title_txt) = {
        let wb = app.state.borrow();
        (
            wb.theme.ui.text_muted.clone(),
            wb.l10n.t(if replace {
                "replace-in-files-title"
            } else {
                "find-title"
            }),
        )
    };
    fp.title.set_text(&title_txt);
    set_icon(
        &fp.search_icon,
        IconId::Search,
        &muted,
        18,
        fp.popup.scale_factor(),
    );
    fp.scrim.show();
    fp.popup.foreach(|child| child.show_all());
    fp.replace_row.set_visible(replace);
    if replace {
        fp.replace_row.show_all();
    }
    fp.sync_scope(app);
    fp.popup.show();
    if let Some(text) = prefill.filter(|t| !t.is_empty() && !t.contains('\n')) {
        fp.entry.set_text(text);
    }
    fp.entry.grab_focus();
    fp.entry.select_region(0, -1);
    run_search(app);
}

fn execute_replace_all(app: &Rc<App>) {
    let fp = &app.find;
    let pattern = fp.entry.text().to_string();
    if pattern.is_empty() {
        return;
    }
    let replacement = fp.replace_entry.text().to_string();
    let dir = fp.dir.borrow().clone();
    let scope_dir = if fp.use_dir.get() {
        Some(dir.as_str())
    } else {
        None
    };
    let query = FindInFilesQuery {
        pattern,
        is_regex: fp.regex_btn.is_active(),
        case_sensitive: fp.case_btn.is_active(),
        whole_word: fp.word_btn.is_active(),
        include_glob: include_glob(scope_dir, &fp.mask.text()),
        exclude_glob: None,
        max_matches: 10_000,
    };
    let preview = {
        let wb = app.state.borrow();
        match preview_replace(&wb.index, &query, &replacement) {
            Ok(p) => p,
            Err(err) => {
                fp.summary.set_text(&err);
                set_class(&fp.summary, "glc-error-text", true);
                return;
            }
        }
    };
    if preview.total_replacements == 0 {
        fp.summary.set_text(&app.t("find-no-matches"));
        return;
    }
    let affected: Vec<String> = preview.proposed_files.keys().cloned().collect();
    let open_affected = !app.state.borrow().tabs_under(&affected).is_empty();
    let title = app.state.borrow().l10n.t_args(
        "find-replace-confirm",
        &[
            ("count", &preview.total_replacements.to_string()),
            ("files", &preview.files_affected.to_string()),
        ],
    );
    let confirm = gtk::MessageDialog::new(
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        &title,
    );
    if open_affected {
        confirm.set_secondary_text(Some(&app.t("find-replace-open-note")));
    }
    confirm.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    confirm.add_button(&app.t("action-replace-all"), gtk::ResponseType::Accept);
    confirm.set_default_response(gtk::ResponseType::Accept);
    let resp = confirm.run();
    confirm.hide();
    unsafe {
        confirm.destroy();
    }
    if resp != gtk::ResponseType::Accept {
        return;
    }

    // Files open in the editor are replaced in their buffers: unsaved edits are kept and the
    // change is undoable. Only files that are not open are written to disk.
    let mut disk_preview = preview.clone();
    let mut changed_in_buffers = 0usize;
    {
        let mut wb = app.state.borrow_mut();
        for rel in &affected {
            let Some(idx) = wb.open_tabs.iter().position(|t| &t.rel_path == rel) else {
                continue;
            };
            disk_preview.proposed_files.remove(rel);
            disk_preview.original_fingerprints.remove(rel);
            let text = wb.open_tabs[idx].doc.buffer.to_string();
            if let Ok(Some((new_text, _))) = replace_in_text(&query, &replacement, &text) {
                if wb.replace_tab_text(idx, "Replace in Files", &new_text) {
                    changed_in_buffers += 1;
                }
            }
        }
    }
    let written = {
        let root = app.state.borrow().workspace_root.clone();
        apply_replace_preview(&root, &disk_preview)
    };
    close(app);
    match written {
        Ok(n) => {
            {
                let mut wb = app.state.borrow_mut();
                wb.refresh_after_fs_change();
                let mut msg = wb.l10n.t_args(
                    "find-replace-done",
                    &[
                        ("count", &preview.total_replacements.to_string()),
                        ("files", &(n + changed_in_buffers).to_string()),
                    ],
                );
                if !preview.skipped.is_empty() {
                    let names: Vec<&str> = preview
                        .skipped
                        .iter()
                        .take(5)
                        .map(|(f, _)| f.as_str())
                        .collect();
                    msg.push_str(" · ");
                    msg.push_str(&wb.l10n.t_args(
                        "find-replace-skipped",
                        &[
                            ("count", &preview.skipped.len().to_string()),
                            ("files", &names.join(", ")),
                        ],
                    ));
                }
                wb.status_message = msg;
            }
            app.refresh_all();
        }
        Err(err) => {
            let msg = app
                .state
                .borrow()
                .l10n
                .t_args("find-replace-failed", &[("error", &err.to_string())]);
            app.state.borrow_mut().status_message = msg;
            app.refresh_status();
        }
    }
}

pub(crate) fn close(app: &App) {
    app.find.popup.hide();
    app.find.scrim.hide();
    app.editor.canvas.grab_focus();
}

fn accept(app: &Rc<App>) {
    let idx = app
        .find
        .list
        .selected_row()
        .and_then(|r| r.widget_name().parse::<usize>().ok())
        .unwrap_or(0);
    let target = app
        .find
        .hits
        .borrow()
        .get(idx)
        .map(|h| (h.rel.clone(), h.line, h.column, h.length));
    let Some((rel, line, column, length)) = target else {
        return;
    };
    close(app);
    app.open_file(&rel, Some(line));
    app.state
        .borrow_mut()
        .select_in_active(line, column, length);
    app.after_cursor_move(true);
}

pub(crate) fn connect(app: &Rc<App>) {
    let fp = &app.find;
    {
        let app = Rc::clone(app);
        fp.scrim.connect_draw(move |_, cr| {
            let light =
                app.state.borrow().theme.appearance == glcode_core::themes::ThemeAppearance::Light;
            cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.12 } else { 0.28 });
            let _ = cr.paint();
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        fp.scrim.connect_button_press_event(move |_, _| {
            close(&app);
            glib::Propagation::Stop
        });
    }
    for entry in [&fp.entry, &fp.mask] {
        let app = Rc::clone(app);
        entry.connect_changed(move |_| schedule_search(&app));
    }
    for btn in [&fp.case_btn, &fp.word_btn, &fp.regex_btn] {
        let app = Rc::clone(app);
        btn.connect_toggled(move |_| schedule_search(&app));
    }
    {
        let app = Rc::clone(app);
        fp.scope_project.connect_clicked(move |_| {
            app.find.use_dir.set(false);
            app.find.sync_scope(&app);
            schedule_search(&app);
            app.find.entry.grab_focus_without_selecting();
        });
    }
    {
        let app = Rc::clone(app);
        fp.scope_dir.connect_clicked(move |_| {
            app.find.use_dir.set(true);
            app.find.sync_scope(&app);
            schedule_search(&app);
            app.find.entry.grab_focus_without_selecting();
        });
    }
    {
        let app = Rc::clone(app);
        fp.entry.connect_activate(move |_| accept(&app));
    }
    {
        let app = Rc::clone(app);
        fp.mask.connect_activate(move |_| accept(&app));
    }
    {
        let app = Rc::clone(app);
        fp.list.connect_row_activated(move |list, row| {
            list.select_row(Some(row));
            accept(&app);
        });
    }
    {
        let app = Rc::clone(app);
        fp.replace_all_btn
            .connect_clicked(move |_| execute_replace_all(&app));
    }
    {
        let app = Rc::clone(app);
        fp.replace_entry
            .connect_activate(move |_| execute_replace_all(&app));
    }
    for entry in [&fp.entry, &fp.mask, &fp.replace_entry] {
        let app = Rc::clone(app);
        entry.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            let fp = &app.find;
            let alt = ev.state().contains(gdk::ModifierType::MOD1_MASK);
            let lower = ev.keyval().to_lower();
            if alt {
                let btn = match lower {
                    key::c => Some(&fp.case_btn),
                    key::w => Some(&fp.word_btn),
                    key::x => Some(&fp.regex_btn),
                    _ => None,
                };
                if let Some(btn) = btn {
                    btn.set_active(!btn.is_active());
                    return glib::Propagation::Stop;
                }
            }
            match ev.keyval() {
                key::Escape => close(&app),
                key::Down => fp.move_selection(1),
                key::Up => fp.move_selection(-1),
                key::Page_Down => fp.move_selection(10),
                key::Page_Up => fp.move_selection(-10),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_scoped_include_globs() {
        assert_eq!(include_glob(None, ""), None);
        assert_eq!(include_glob(None, "*.go"), Some("*.go".into()));
        assert_eq!(
            include_glob(Some("internal/auth"), ""),
            Some("internal/auth/**".into())
        );
        assert_eq!(
            include_glob(Some("src"), "*.ts, *.tsx"),
            Some("src/**/{*.ts,*.tsx}".into())
        );
        assert_eq!(include_glob(Some("a[1]"), ""), Some("a[[]1[]]/**".into()));
    }

    #[test]
    fn highlights_match_and_trims_indent() {
        let m = line_markup("\t\tfoo := bar()", 10, 3, "#fff");
        assert!(m.starts_with("foo := "));
        assert!(m.contains(">bar</span>"));
    }
}
