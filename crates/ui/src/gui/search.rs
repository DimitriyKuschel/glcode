//! Search Everywhere popup (Double Shift): an in-window overlay with scope tabs, highlighted
//! CamelHump matches, keyboard navigation (↑/↓, Enter, Tab, Esc) and click-outside to close.

use std::cell::Cell;
use std::rc::Rc;

use glcode_index::search::{SearchHit, SearchScope};
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::{add_class, file_type_color, set_class};
use super::App;
use crate::icons::IconId;

const SCOPES: [(SearchScope, &str); 6] = [
    (SearchScope::All, "scope-all"),
    (SearchScope::Files, "scope-files"),
    (SearchScope::Types, "scope-types"),
    (SearchScope::Symbols, "scope-symbols"),
    (SearchScope::Actions, "scope-actions"),
    (SearchScope::Endpoints, "scope-endpoints"),
];

pub(crate) struct SearchPopup {
    pub scrim: gtk::DrawingArea,
    pub popup: gtk::Box,
    pub entry: gtk::Entry,
    pub list: gtk::ListBox,
    pub scroll: gtk::ScrolledWindow,
    pub hint: gtk::Label,
    pub empty: gtk::Label,
    pub search_icon: gtk::Image,
    scope_btns: Vec<(SearchScope, gtk::Button, gtk::Label)>,
    scope: Cell<SearchScope>,
    /// Opened from the split pane: an action runs in that pane.
    in_split: Cell<bool>,
}

impl SearchPopup {
    pub fn new() -> Self {
        let scrim = gtk::DrawingArea::new();
        scrim.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
        scrim.set_no_show_all(true);

        let popup = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&popup, "glc-popup");
        popup.set_halign(gtk::Align::Center);
        popup.set_valign(gtk::Align::Start);
        popup.set_margin_top(54);
        popup.set_size_request(700, -1);
        popup.set_no_show_all(true);

        // Scope tabs
        let scopes_row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        scopes_row.set_margin_start(10);
        scopes_row.set_margin_end(10);
        scopes_row.set_margin_top(8);
        let mut scope_btns = Vec::new();
        for (scope, _) in SCOPES {
            let btn = gtk::Button::new();
            let lbl = gtk::Label::new(None);
            btn.add(&lbl);
            btn.set_can_focus(false);
            add_class(&btn, "glc-scope");
            scopes_row.pack_start(&btn, false, false, 0);
            scope_btns.push((scope, btn, lbl));
        }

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

        let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&header, "glc-popup-header");
        header.pack_start(&scopes_row, false, false, 0);
        header.pack_start(&entry_row, false, false, 0);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Browse);
        list.set_activate_on_single_click(true);
        list.set_margin_top(4);
        list.set_margin_bottom(4);
        let empty = gtk::Label::new(None);
        add_class(&empty, "glc-empty");
        empty.set_margin_top(24);
        empty.set_margin_bottom(24);
        empty.show();
        list.set_placeholder(Some(&empty));
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_min_content_height(120);
        scroll.set_max_content_height(380);
        scroll.set_propagate_natural_height(true);
        scroll.add(&list);

        let hint = gtk::Label::new(None);
        add_class(&hint, "glc-muted");
        add_class(&hint, "glc-small");
        hint.set_halign(gtk::Align::Start);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        add_class(&footer, "glc-popup-footer");
        hint.set_margin_start(14);
        hint.set_margin_top(6);
        hint.set_margin_bottom(7);
        footer.pack_start(&hint, true, true, 0);

        popup.pack_start(&header, false, false, 0);
        popup.pack_start(&scroll, true, true, 0);
        popup.pack_start(&footer, false, false, 0);

        Self {
            scrim,
            popup,
            entry,
            list,
            scroll,
            hint,
            empty,
            search_icon,
            scope_btns,
            scope: Cell::new(SearchScope::All),
            in_split: Cell::new(false),
        }
    }

    pub fn is_open(&self) -> bool {
        self.popup.is_visible()
    }

    pub fn apply_labels(&self, app: &App) {
        let wb = app.state.borrow();
        for (scope, _, lbl) in &self.scope_btns {
            let key = SCOPES
                .iter()
                .find(|(s, _)| s == scope)
                .map(|(_, k)| *k)
                .unwrap_or("scope-all");
            lbl.set_text(&wb.l10n.t(key));
        }
        self.entry
            .set_placeholder_text(Some(&wb.l10n.t("ui-search-placeholder")));
        self.hint.set_text(&wb.l10n.t("ui-search-hint"));
        self.empty.set_text(&wb.l10n.t("ui-no-results"));
    }

    fn set_scope(&self, scope: SearchScope) {
        self.scope.set(scope);
        for (s, btn, _) in &self.scope_btns {
            set_class(btn, "glc-active", *s == scope);
        }
    }

    fn selected_index(&self) -> Option<usize> {
        self.list
            .selected_row()
            .and_then(|r| r.widget_name().parse::<usize>().ok())
    }

    fn move_selection(&self, delta: i32) {
        let count = self.list.children().len() as i32;
        if count == 0 {
            return;
        }
        let cur = self.list.selected_row().map(|r| r.index()).unwrap_or(-1);
        let next = (cur + delta).rem_euclid(count);
        if let Some(row) = self.list.row_at_index(next) {
            self.list.select_row(Some(&row));
            let alloc = row.allocation();
            let adj = self.scroll.vadjustment();
            adj.clamp_page(alloc.y() as f64, (alloc.y() + alloc.height()) as f64);
        }
    }
}

fn hit_icon(hit: &SearchHit) -> (IconId, String) {
    match hit.scope {
        SearchScope::Files | SearchScope::Text => {
            let name = hit.file_path.as_deref().unwrap_or(&hit.title);
            (
                IconId::FileCode,
                file_type_color(name.rsplit('/').next().unwrap_or(name)).to_string(),
            )
        }
        SearchScope::Types => (IconId::Layers, String::new()),
        SearchScope::Symbols => (IconId::Layers, String::new()),
        SearchScope::Actions => (IconId::Sparkles, String::new()),
        SearchScope::RunTargets => (IconId::Play, String::new()),
        SearchScope::Endpoints => (IconId::Globe, String::new()),
        SearchScope::All => (IconId::Search, String::new()),
    }
}

fn highlighted_title(title: &str, positions: &[usize], accent: &str) -> String {
    let mut out = String::new();
    for (i, ch) in title.chars().enumerate() {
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

fn populate(app: &App) {
    let sp = &app.search;
    for child in sp.list.children() {
        sp.list.remove(&child);
    }
    let query = sp.entry.text().to_string();
    let mut wb = app.state.borrow_mut();
    wb.query_search_everywhere(&query, sp.scope.get());
    let theme = wb.theme.clone();
    let scale = sp.list.scale_factor();
    let muted = theme.ui.text_muted.clone();
    if let Some(resp) = wb.search_modal.response.as_ref() {
        for (idx, hit) in resp.hits.iter().enumerate() {
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            h.set_margin_start(10);
            h.set_margin_end(10);
            h.set_margin_top(5);
            h.set_margin_bottom(5);
            let (icon, tint) = hit_icon(hit);
            let tint = match hit.scope {
                SearchScope::RunTargets => theme.ui.success.clone(),
                SearchScope::Types => theme.syntax.type_name.clone(),
                SearchScope::Symbols => theme.syntax.function.clone(),
                SearchScope::Endpoints => theme.ui.info.clone(),
                SearchScope::Actions => theme.ui.accent.clone(),
                _ if !tint.is_empty() => tint,
                _ => muted.clone(),
            };
            h.pack_start(&icon_image(icon, &tint, 16, scale), false, false, 0);
            let title = gtk::Label::new(None);
            title.set_markup(&highlighted_title(
                &hit.title,
                &hit.match_positions,
                &theme.ui.accent,
            ));
            title.set_halign(gtk::Align::Start);
            h.pack_start(&title, false, false, 0);
            let sub = gtk::Label::new(Some(&hit.subtitle));
            add_class(&sub, "glc-muted");
            sub.set_ellipsize(pango::EllipsizeMode::Middle);
            sub.set_halign(gtk::Align::Start);
            h.pack_start(&sub, true, true, 0);
            if hit.scope == SearchScope::Actions {
                let live_sc = hit
                    .action_id
                    .as_deref()
                    .and_then(|aid| wb.keymap.shortcut_for(aid))
                    .unwrap_or(hit.detail.as_str());
                if !live_sc.is_empty() {
                    let kbd = gtk::Label::new(Some(live_sc));
                    add_class(&kbd, "glc-kbd");
                    kbd.set_valign(gtk::Align::Center);
                    h.pack_end(&kbd, false, false, 0);
                }
            } else if !hit.detail.is_empty() {
                let detail = gtk::Label::new(Some(&hit.detail));
                add_class(&detail, "glc-muted");
                add_class(&detail, "glc-small");
                detail.set_ellipsize(pango::EllipsizeMode::Start);
                detail.set_max_width_chars(32);
                h.pack_end(&detail, false, false, 0);
            }
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&idx.to_string());
            row.add(&h);
            sp.list.add(&row);
        }
    }
    drop(wb);
    sp.list.show_all();
    if let Some(first) = sp.list.row_at_index(0) {
        sp.list.select_row(Some(&first));
    }
}

pub(crate) fn open(app: &Rc<App>, scope: SearchScope) {
    let sp = &app.search;
    sp.in_split.set(app.editor.editing_split.get());
    sp.set_scope(scope);
    let muted = app.state.borrow().theme.ui.text_muted.clone();
    super::assets::set_icon(
        &sp.search_icon,
        IconId::Search,
        &muted,
        18,
        sp.popup.scale_factor(),
    );
    sp.scrim.show();
    sp.popup.foreach(|child| child.show_all());
    sp.popup.show();
    sp.entry.grab_focus();
    sp.entry.select_region(0, -1);
    populate(app);
}

pub(crate) fn close(app: &App) {
    app.search.popup.hide();
    app.search.scrim.hide();
    app.state.borrow_mut().search_modal.open = false;
    if app.search.in_split.get() {
        app.editor.split_canvas.grab_focus();
    } else {
        app.editor.canvas.grab_focus();
    }
}

fn accept(app: &Rc<App>, idx: usize) {
    let action_id = {
        let mut wb = app.state.borrow_mut();
        wb.search_modal.selected = idx;
        wb.selected_search_action_id()
    };
    if let Some(act_id) = action_id {
        close(app);
        let in_split = app.search.in_split.get();
        super::editor::run_in_pane(app, in_split, || app.dispatch_gui_action(&act_id));
        return;
    }
    let result = app.state.borrow_mut().accept_search_hit();
    close(app);
    match result {
        Ok(Some(msg)) => app.state.borrow_mut().status_message = msg,
        Ok(None) => {}
        Err(err) => app.state.borrow_mut().status_message = err,
    }
    app.after_navigation();
}

pub(crate) fn connect(app: &Rc<App>) {
    let sp = &app.search;
    {
        let app = Rc::clone(app);
        sp.scrim.connect_draw(move |_, cr| {
            let light =
                app.state.borrow().theme.appearance == glcode_core::themes::ThemeAppearance::Light;
            cr.set_source_rgba(0.0, 0.0, 0.0, if light { 0.12 } else { 0.28 });
            let _ = cr.paint();
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        sp.scrim.connect_button_press_event(move |_, _| {
            close(&app);
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        sp.entry.connect_changed(move |_| populate(&app));
    }
    {
        let app = Rc::clone(app);
        sp.entry.connect_activate(move |_| {
            let idx = app.search.selected_index().unwrap_or(0);
            accept(&app, idx);
        });
    }
    {
        let app = Rc::clone(app);
        sp.list.connect_row_activated(move |_, row| {
            if let Ok(idx) = row.widget_name().parse::<usize>() {
                accept(&app, idx);
            }
        });
    }
    {
        let app = Rc::clone(app);
        sp.entry.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            let sp = &app.search;
            match ev.keyval() {
                key::Escape => {
                    close(&app);
                    glib::Propagation::Stop
                }
                key::Down => {
                    sp.move_selection(1);
                    glib::Propagation::Stop
                }
                key::Up => {
                    sp.move_selection(-1);
                    glib::Propagation::Stop
                }
                key::Page_Down => {
                    sp.move_selection(8);
                    glib::Propagation::Stop
                }
                key::Page_Up => {
                    sp.move_selection(-8);
                    glib::Propagation::Stop
                }
                key::Tab | key::ISO_Left_Tab => {
                    let back = ev.keyval() == key::ISO_Left_Tab
                        || ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                    let pos = SCOPES
                        .iter()
                        .position(|(s, _)| *s == sp.scope.get())
                        .unwrap_or(0) as i32;
                    let next =
                        (pos + if back { -1 } else { 1 }).rem_euclid(SCOPES.len() as i32) as usize;
                    sp.set_scope(SCOPES[next].0);
                    populate(&app);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    for (scope, btn, _) in &sp.scope_btns {
        let app = Rc::clone(app);
        let scope = *scope;
        btn.connect_clicked(move |_| {
            app.search.set_scope(scope);
            populate(&app);
            app.search.entry.grab_focus_without_selecting();
        });
    }
}
