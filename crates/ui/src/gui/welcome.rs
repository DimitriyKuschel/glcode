//! Welcome screen: recent projects (from the SQLite state DB) with instant filtering,
//! custom project titles, removing entries from the recent list, "Open Folder…", and
//! "Open Current Directory".

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use glcode_core::l10n::{Locale, Localizer};
use glcode_core::settings::Settings;
use glcode_core::state::{RecentProject, WorkspaceStateDb};
use glcode_core::themes::Theme;
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::{add_class, Rgb};
use super::tab_groups::{self, prompt_text_dialog};
use crate::icons::IconId;

thread_local! {
    static ACTIVE_WELCOME_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

const AVATAR_COLORS: [&str; 8] = [
    "#4E8FE8", "#3FB6A8", "#9A6FE0", "#E07A4E", "#D9A63A", "#4CAF6E", "#D9607A", "#5A9FD6",
];

fn initials(name: &str) -> String {
    let parts: Vec<&str> = name
        .split(['-', '_', ' ', '.'])
        .filter(|p| !p.is_empty())
        .collect();
    let mut out = String::new();
    for p in parts.iter().take(2) {
        if let Some(c) = p.chars().next() {
            out.extend(c.to_uppercase());
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out
}

fn avatar(name: &str) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_size_request(34, 34);
    area.set_valign(gtk::Align::Center);
    let hash = name
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let color = Rgb::hex(AVATAR_COLORS[hash as usize % AVATAR_COLORS.len()]);
    let text = initials(name);
    area.connect_draw(move |w, cr| {
        let (wd, ht) = (w.allocated_width() as f64, w.allocated_height() as f64);
        let r = 8.0;
        cr.new_sub_path();
        cr.arc(wd - r, r, r, -std::f64::consts::FRAC_PI_2, 0.0);
        cr.arc(wd - r, ht - r, r, 0.0, std::f64::consts::FRAC_PI_2);
        cr.arc(
            r,
            ht - r,
            r,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::PI,
        );
        cr.arc(r, r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
        cr.close_path();
        color.set(cr);
        let _ = cr.fill();
        let layout = w.create_pango_layout(Some(&text));
        let mut font = pango::FontDescription::from_string("Sans Bold");
        font.set_absolute_size(12.5 * pango::SCALE as f64);
        layout.set_font_description(Some(&font));
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrColor::new_foreground(65535, 65535, 65535));
        layout.set_attributes(Some(&attrs));
        let (tw, th) = layout.pixel_size();
        gtk::render_layout(
            &w.style_context(),
            cr,
            (wd - tw as f64) / 2.0,
            (ht - th as f64) / 2.0,
            &layout,
        );
        glib::Propagation::Stop
    });
    area
}

fn open_state_db() -> Option<WorkspaceStateDb> {
    crate::workbench::user_state_db_path().and_then(|p| WorkspaceStateDb::open(&p).ok())
}

fn load_recent_projects() -> Vec<RecentProject> {
    open_state_db()
        .and_then(|db| db.list_recent_projects(60).ok())
        .unwrap_or_default()
}

/// Shows the welcome window and blocks until a project folder is chosen (or the window is closed).
pub(crate) fn run_welcome_screen(l10n: &mut Localizer, theme: &Theme) -> Option<PathBuf> {
    let selected: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
    let closing_for_open = Rc::new(Cell::new(false));
    let l10n_rc = Rc::new(RefCell::new(l10n.clone()));
    let t = |k: &str| l10n_rc.borrow().t(k);

    let win = gtk::Window::new(gtk::WindowType::Toplevel);
    win.set_title("GLCode");
    win.set_default_size(880, 560);
    win.set_position(gtk::WindowPosition::Center);
    win.set_icon_list(&super::assets::app_icon_list());
    let header = gtk::HeaderBar::new();
    header.set_show_close_button(true);
    header.set_title(Some("GLCode"));
    win.set_titlebar(Some(&header));
    {
        let closing = Rc::clone(&closing_for_open);
        win.connect_delete_event(move |_, _| {
            if !closing.get() {
                gtk::main_quit();
            }
            glib::Propagation::Proceed
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    win.add(&root);

    // ---- Sidebar ----
    let side = gtk::Box::new(gtk::Orientation::Vertical, 6);
    add_class(&side, "glc-welcome-side");
    side.set_size_request(220, -1);
    let brand = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    brand.set_margin_start(16);
    brand.set_margin_top(18);
    brand.set_margin_bottom(14);
    let logo = super::assets::app_logo_image(36, win.scale_factor());
    logo.set_valign(gtk::Align::Center);
    brand.pack_start(&logo, false, false, 0);
    let brand_text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let name = gtk::Label::new(Some("GLCode"));
    add_class(&name, "glc-bold");
    name.set_halign(gtk::Align::Start);
    let version = gtk::Label::new(Some(env!("CARGO_PKG_VERSION")));
    add_class(&version, "glc-muted");
    add_class(&version, "glc-small");
    version.set_halign(gtk::Align::Start);
    brand_text.pack_start(&name, false, false, 0);
    brand_text.pack_start(&version, false, false, 0);
    brand.pack_start(&brand_text, false, false, 0);
    side.pack_start(&brand, false, false, 0);

    let nav = gtk::Button::new();
    let nav_label = gtk::Label::new(Some(&t("ui-projects")));
    nav_label.set_halign(gtk::Align::Start);
    nav.add(&nav_label);
    add_class(&nav, "glc-active");
    nav.set_margin_start(10);
    nav.set_margin_end(10);
    side.pack_start(&nav, false, false, 0);

    // Language selector at the bottom of the welcome sidebar (EN default, RU, UK, DE, FR).
    let lang_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    lang_box.set_margin_start(12);
    lang_box.set_margin_end(12);
    lang_box.set_margin_bottom(14);
    let lang_lbl = gtk::Label::new(Some(&t("ui-language").to_uppercase()));
    add_class(&lang_lbl, "glc-section-title");
    lang_lbl.set_halign(gtk::Align::Start);
    let lang_combo = gtk::ComboBoxText::new();
    for &loc in Locale::ALL {
        lang_combo.append(Some(loc.code()), loc.native_name());
    }
    lang_combo.set_active_id(Some(l10n_rc.borrow().locale().code()));
    lang_box.pack_start(&lang_lbl, false, false, 0);
    lang_box.pack_start(&lang_combo, false, false, 0);
    side.pack_end(&lang_box, false, false, 0);
    root.pack_start(&side, false, false, 0);

    // ---- Main area ----
    let main = gtk::Box::new(gtk::Orientation::Vertical, 14);
    main.set_margin_start(28);
    main.set_margin_end(28);
    main.set_margin_top(22);
    main.set_margin_bottom(22);
    root.pack_start(&main, true, true, 0);

    let title = gtk::Label::new(Some(&t("ui-recent-projects")));
    add_class(&title, "glc-welcome-title");
    title.set_halign(gtk::Align::Start);
    let subtitle = gtk::Label::new(Some(&t("ui-welcome-subtitle")));
    add_class(&subtitle, "glc-muted");
    subtitle.set_halign(gtk::Align::Start);
    let titles = gtk::Box::new(gtk::Orientation::Vertical, 2);
    titles.pack_start(&title, false, false, 0);
    titles.pack_start(&subtitle, false, false, 0);
    main.pack_start(&titles, false, false, 0);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(&t("ui-search-projects")));
    search.set_hexpand(true);
    let btn_open_folder = gtk::Button::with_label(&t("ui-open-folder"));
    add_class(&btn_open_folder, "glc-accent");
    let btn_open_cwd = gtk::Button::with_label(&t("ui-open-cwd"));
    add_class(&btn_open_cwd, "glc-outline");
    actions.pack_start(&search, true, true, 0);
    actions.pack_start(&btn_open_cwd, false, false, 0);
    actions.pack_start(&btn_open_folder, false, false, 0);
    main.pack_start(&actions, false, false, 0);

    let recent_list = gtk::ListBox::new();
    recent_list.set_activate_on_single_click(true);
    let empty = gtk::Label::new(Some(&t("ui-no-recent")));
    add_class(&empty, "glc-empty");
    empty.set_margin_top(40);
    empty.show();
    recent_list.set_placeholder(Some(&empty));
    let recent_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    recent_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    recent_scroll.add(&recent_list);
    main.pack_start(&recent_scroll, true, true, 0);

    let finish = {
        let sel = Rc::clone(&selected);
        let closing = Rc::clone(&closing_for_open);
        let w = win.clone();
        Rc::new(move |dir: PathBuf| {
            *sel.borrow_mut() = Some(dir);
            closing.set(true);
            w.hide();
            gtk::main_quit();
        })
    };

    // Live recent-projects model `(RecentProject, search_haystack)`.
    let recent_model: Rc<RefCell<Vec<(RecentProject, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let home = dirs::home_dir().map(|h| h.to_string_lossy().to_string());
    let muted = theme.ui.text_muted.clone();
    let warn_hex = theme.ui.warning.clone();

    type RebuildCell = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_holder: RebuildCell = Rc::new(RefCell::new(None));

    let do_rename = {
        let w = win.clone();
        let l10n = Rc::clone(&l10n_rc);
        let holder = Rc::clone(&rebuild_holder);
        Rc::new(move |proj: &RecentProject| {
            let initial = proj.custom_title.as_deref().unwrap_or(&proj.name);
            let loc_snap = l10n.borrow().clone();
            if let Some(new_title) = prompt_text_dialog(
                &w,
                &loc_snap,
                &loc_snap.t("project-rename-title"),
                &loc_snap.t("project-rename-hint"),
                initial,
                true,
            ) {
                if let Some(db) = open_state_db() {
                    let arg = (!new_title.is_empty()).then_some(new_title.as_str());
                    let _ = db.set_project_title(Path::new(&proj.path), arg);
                }
                if let Some(cb) = holder.borrow().as_ref().cloned() {
                    glib::idle_add_local_once(move || cb());
                }
            }
        })
    };

    let do_remove = {
        let holder = Rc::clone(&rebuild_holder);
        Rc::new(move |path_str: &str| {
            if let Some(db) = open_state_db() {
                let _ = db.remove_recent_project(Path::new(path_str));
            }
            if let Some(cb) = holder.borrow().as_ref().cloned() {
                glib::idle_add_local_once(move || cb());
            }
        })
    };

    let rebuild: Rc<dyn Fn()> = {
        let recent_list = recent_list.clone();
        let recent_model = Rc::clone(&recent_model);
        let l10n = Rc::clone(&l10n_rc);
        let win = win.clone();
        let home = home.clone();
        let muted = muted.clone();
        let warn_hex = warn_hex.clone();
        let do_rename = Rc::clone(&do_rename);
        let do_remove = Rc::clone(&do_remove);

        Rc::new(move || {
            for child in recent_list.children() {
                recent_list.remove(&child);
            }
            let projects = load_recent_projects();
            {
                let mut m = recent_model.borrow_mut();
                m.clear();
                for p in &projects {
                    let hay = format!("{} {} {}", p.display_name(), p.name, p.path).to_lowercase();
                    m.push((p.clone(), hay));
                }
            }
            let scale = win.scale_factor();
            let (rename_tip, remove_tip, missing_badge) = {
                let l = l10n.borrow();
                (
                    l.t("project-rename"),
                    l.t("project-remove-recent"),
                    l.t("project-missing"),
                )
            };

            for proj in &projects {
                let display = proj.display_name().to_string();
                let exists = Path::new(&proj.path).is_dir();

                let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row_box.set_margin_start(10);
                row_box.set_margin_end(8);
                row_box.set_margin_top(7);
                row_box.set_margin_bottom(7);
                row_box.pack_start(&avatar(&display), false, false, 0);

                let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
                let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let n = gtk::Label::new(Some(&display));
                add_class(&n, "glc-bold");
                if !exists {
                    add_class(&n, "glc-muted");
                }
                n.set_halign(gtk::Align::Start);
                title_row.pack_start(&n, false, false, 0);

                if proj.custom_title.is_some() && proj.display_name() != proj.name {
                    let orig = gtk::Label::new(None);
                    orig.set_markup(&format!(
                        "<span foreground='{muted}' size='small'>({})</span>",
                        glib::markup_escape_text(&proj.name)
                    ));
                    orig.set_halign(gtk::Align::Start);
                    title_row.pack_start(&orig, false, false, 0);
                }
                if !exists {
                    let miss = gtk::Label::new(None);
                    miss.set_markup(&format!(
                        "<span foreground='{warn_hex}' size='small'>· {}</span>",
                        glib::markup_escape_text(&missing_badge)
                    ));
                    miss.set_halign(gtk::Align::Start);
                    title_row.pack_start(&miss, false, false, 0);
                }

                let shown_path = match home.as_deref() {
                    Some(h) if proj.path.starts_with(h) => format!("~{}", &proj.path[h.len()..]),
                    _ => proj.path.clone(),
                };
                let p = gtk::Label::new(None);
                p.set_markup(&format!(
                    "<span foreground='{muted}'>{}</span>",
                    glib::markup_escape_text(&shown_path)
                ));
                p.set_halign(gtk::Align::Start);
                p.set_ellipsize(pango::EllipsizeMode::Middle);

                texts.pack_start(&title_row, false, false, 0);
                texts.pack_start(&p, false, false, 0);
                row_box.pack_start(&texts, true, true, 0);

                // Inline action buttons: Rename project title + Remove from recent list
                let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
                btn_box.set_valign(gtk::Align::Center);

                let rename_btn = gtk::Button::new();
                add_class(&rename_btn, "glc-icon");
                rename_btn.set_relief(gtk::ReliefStyle::None);
                rename_btn.set_can_focus(false);
                rename_btn.add(&icon_image(IconId::Pencil, &muted, 14, scale));
                rename_btn.set_tooltip_text(Some(&rename_tip));
                {
                    let proj_c = proj.clone();
                    let do_rename = Rc::clone(&do_rename);
                    rename_btn.connect_clicked(move |_| do_rename(&proj_c));
                }
                btn_box.pack_start(&rename_btn, false, false, 0);

                let remove_btn = gtk::Button::new();
                add_class(&remove_btn, "glc-icon");
                remove_btn.set_relief(gtk::ReliefStyle::None);
                remove_btn.set_can_focus(false);
                remove_btn.add(&icon_image(IconId::Close, &muted, 14, scale));
                remove_btn.set_tooltip_text(Some(&remove_tip));
                {
                    let path_c = proj.path.clone();
                    let do_remove = Rc::clone(&do_remove);
                    remove_btn.connect_clicked(move |_| do_remove(&path_c));
                }
                btn_box.pack_start(&remove_btn, false, false, 0);
                row_box.pack_end(&btn_box, false, false, 0);

                let row = gtk::ListBoxRow::new();
                row.add(&row_box);
                recent_list.add(&row);
            }
            recent_list.show_all();
            recent_list.invalidate_filter();
        })
    };
    *rebuild_holder.borrow_mut() = Some(Rc::clone(&rebuild));
    rebuild();

    // Right-click context menu on any recent project row (connected on ListBox, which has a GdkWindow).
    {
        let model = Rc::clone(&recent_model);
        let l10n = Rc::clone(&l10n_rc);
        let do_rename = Rc::clone(&do_rename);
        let do_remove = Rc::clone(&do_remove);
        let finish = Rc::clone(&finish);
        let holder = Rc::clone(&rebuild_holder);
        recent_list.connect_button_press_event(move |list, ev| {
            if ev.event_type() != gdk::EventType::ButtonPress || ev.button() != 3 {
                return glib::Propagation::Proceed;
            }
            let (_, y) = ev.position();
            let Some(row) = list.row_at_y(y as i32) else {
                return glib::Propagation::Proceed;
            };
            list.select_row(Some(&row));
            let idx = row.index();
            let Some(proj_c) = (idx >= 0)
                .then(|| model.borrow().get(idx as usize).map(|(p, _)| p.clone()))
                .flatten()
            else {
                return glib::Propagation::Proceed;
            };

            let menu = tab_groups::new_context_menu();
            let open_item = gtk::MenuItem::with_label(&l10n.borrow().t("ui-open"));
            open_item.set_sensitive(Path::new(&proj_c.path).is_dir());
            {
                let path_b = PathBuf::from(&proj_c.path);
                let finish = Rc::clone(&finish);
                tab_groups::on_menu_activate(&open_item, move || {
                    if path_b.is_dir() {
                        finish(path_b.clone());
                    }
                });
            }
            menu.append(&open_item);

            let ren_item = gtk::MenuItem::with_label(&l10n.borrow().t("project-rename"));
            {
                let p = proj_c.clone();
                let do_rename = Rc::clone(&do_rename);
                tab_groups::on_menu_activate(&ren_item, move || do_rename(&p));
            }
            menu.append(&ren_item);

            if proj_c.custom_title.is_some() {
                let reset_item = gtk::MenuItem::with_label(&l10n.borrow().t("project-reset-title"));
                let path_s = proj_c.path.clone();
                let holder = Rc::clone(&holder);
                tab_groups::on_menu_activate(&reset_item, move || {
                    if let Some(db) = open_state_db() {
                        let _ = db.set_project_title(Path::new(&path_s), None);
                    }
                    if let Some(cb) = holder.borrow().as_ref().cloned() {
                        glib::idle_add_local_once(move || cb());
                    }
                });
                menu.append(&reset_item);
            }

            menu.append(&gtk::SeparatorMenuItem::new());

            let del_item = gtk::MenuItem::with_label(&l10n.borrow().t("project-remove-recent"));
            {
                let path_s = proj_c.path.clone();
                let do_remove = Rc::clone(&do_remove);
                tab_groups::on_menu_activate(&del_item, move || do_remove(&path_s));
            }
            menu.append(&del_item);

            tab_groups::popup_menu_at_pointer(menu, list, ev, &ACTIVE_WELCOME_MENU);
            glib::Propagation::Stop
        });
    }

    // Instant filtering
    {
        let model = Rc::clone(&recent_model);
        let search_c = search.clone();
        recent_list.set_filter_func(Some(Box::new(move |row: &gtk::ListBoxRow| {
            let q = search_c.text().to_lowercase();
            if q.is_empty() {
                return true;
            }
            let idx = row.index();
            idx >= 0
                && model
                    .borrow()
                    .get(idx as usize)
                    .is_some_and(|(_, hay)| hay.contains(&q))
        })));
    }
    {
        let list = recent_list.clone();
        search.connect_search_changed(move |_| list.invalidate_filter());
    }
    {
        let finish = Rc::clone(&finish);
        let w = win.clone();
        btn_open_folder.connect_clicked(move |_| {
            if let Some(dir) = super::pick_folder_dialog(&w) {
                finish(dir);
            }
        });
    }
    {
        let finish = Rc::clone(&finish);
        btn_open_cwd.connect_clicked(move |_| {
            if let Ok(cwd) = std::env::current_dir() {
                finish(cwd);
            }
        });
    }
    {
        let finish = Rc::clone(&finish);
        let model = Rc::clone(&recent_model);
        recent_list.connect_row_activated(move |_, row| {
            let idx = row.index();
            let target = (idx >= 0)
                .then(|| {
                    model
                        .borrow()
                        .get(idx as usize)
                        .map(|(p, _)| PathBuf::from(&p.path))
                })
                .flatten();
            if let Some(p) = target {
                if p.is_dir() {
                    finish(p);
                }
            }
        });
    }
    {
        // Delete key on focused recent list removes the selected entry from the list.
        let model = Rc::clone(&recent_model);
        let do_remove = Rc::clone(&do_remove);
        recent_list.connect_key_press_event(move |list, ev| {
            if ev.keyval() == gdk::keys::constants::Delete {
                if let Some(row) = list.selected_row() {
                    let idx = row.index();
                    let target_path = (idx >= 0)
                        .then(|| {
                            model
                                .borrow()
                                .get(idx as usize)
                                .map(|(p, _)| p.path.clone())
                        })
                        .flatten();
                    if let Some(path_s) = target_path {
                        do_remove(&path_s);
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });
    }
    {
        // Enter in the filter opens the first visible existing project.
        let finish = Rc::clone(&finish);
        let model = Rc::clone(&recent_model);
        let list = recent_list.clone();
        search.connect_activate(move |_| {
            let m = model.borrow();
            for row in list.children() {
                let Ok(row) = row.downcast::<gtk::ListBoxRow>() else {
                    continue;
                };
                if row.is_child_visible() {
                    if let Some((proj, _)) = m.get(row.index().max(0) as usize) {
                        let p = PathBuf::from(&proj.path);
                        if p.is_dir() {
                            finish(p);
                            return;
                        }
                    }
                }
            }
        });
    }

    // Live language switcher on Welcome Screen
    {
        let l10n_rc = Rc::clone(&l10n_rc);
        let nav_label = nav_label.clone();
        let lang_lbl = lang_lbl.clone();
        let title = title.clone();
        let subtitle = subtitle.clone();
        let search = search.clone();
        let btn_open_folder = btn_open_folder.clone();
        let btn_open_cwd = btn_open_cwd.clone();
        let empty = empty.clone();
        let holder = Rc::clone(&rebuild_holder);
        lang_combo.connect_changed(move |c| {
            let Some(id) = c.active_id() else { return };
            let loc = Locale::parse(id.as_str());
            {
                let mut l = l10n_rc.borrow_mut();
                if l.locale() == loc {
                    return;
                }
                l.set_locale(loc);
                nav_label.set_text(&l.t("ui-projects"));
                lang_lbl.set_text(&l.t("ui-language").to_uppercase());
                title.set_text(&l.t("ui-recent-projects"));
                subtitle.set_text(&l.t("ui-welcome-subtitle"));
                search.set_placeholder_text(Some(&l.t("ui-search-projects")));
                btn_open_folder.set_label(&l.t("ui-open-folder"));
                btn_open_cwd.set_label(&l.t("ui-open-cwd"));
                empty.set_text(&l.t("ui-no-recent"));
            }
            if let Some(cfg_path) = crate::workbench::user_settings_path() {
                let mut settings = Settings::load_layered(Some(&cfg_path), None);
                settings.locale = loc.code().to_string();
                let _ = settings.save_to(&cfg_path);
            }
            if let Some(cb) = holder.borrow().as_ref().cloned() {
                glib::idle_add_local_once(move || cb());
            }
        });
    }

    win.show_all();
    search.grab_focus();
    gtk::main();

    *l10n = l10n_rc.borrow().clone();
    tab_groups::clear_active_menu(&ACTIVE_WELCOME_MENU);
    win.hide();
    unsafe {
        win.destroy();
    }
    while gtk::events_pending() {
        gtk::main_iteration();
    }

    let result = selected.borrow().clone();
    result
}
