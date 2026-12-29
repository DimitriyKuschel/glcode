//! JetBrains DataGrip-style Database dialogs:
//! - "Data Sources and Drivers" connection manager (General / SSH-SSL / Options + Test Connection)
//! - Interactive Cairo ER Diagram viewer (+ Mermaid copy)
//! - SQL DDL / Transactional DML Preview dialog
//! - Insert Row & Quick Create Table dialogs.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use glcode_db::{
    load_db_password, parse_user_connection_url, probe_db_drivers, CellValue, ConnectionConfig,
    DbEngineKind, SchemaTree, SshTunnelConfig, SslMode,
};
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::add_class;
use super::App;
use crate::icons::IconId;

thread_local! {
    static ACTIVE_DS_ADD_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

fn form_label(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_halign(gtk::Align::End);
    l.set_xalign(1.0);
    add_class(&l, "glc-muted");
    l
}

fn sanitize_ds_id(base: &str, existing: &[ConnectionConfig]) -> String {
    let mut slug: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let slug = slug.trim_matches('-').to_string();
    let slug = if slug.is_empty() {
        "datasource".into()
    } else {
        slug
    };
    if !existing.iter().any(|c| c.id == slug) {
        return slug;
    }
    for n in 2..1000 {
        let cand = format!("{slug}-{n}");
        if !existing.iter().any(|c| c.id == cand) {
            return cand;
        }
    }
    format!("{slug}-{}", std::process::id())
}

fn new_default_config(engine: DbEngineKind, existing: &[ConnectionConfig]) -> ConnectionConfig {
    let name = format!("{} Local", engine.display_name());
    let id = sanitize_ds_id(engine.as_str(), existing);
    match engine {
        DbEngineKind::Sqlite => ConnectionConfig::sqlite(id, name, "database.sqlite"),
        DbEngineKind::Postgres => ConnectionConfig::network(
            id,
            name,
            DbEngineKind::Postgres,
            "127.0.0.1",
            Some(5432),
            Some("postgres".into()),
            Some("postgres".into()),
            None,
        ),
        DbEngineKind::MySql => ConnectionConfig::network(
            id,
            name,
            DbEngineKind::MySql,
            "127.0.0.1",
            Some(3306),
            Some("app".into()),
            Some("root".into()),
            None,
        ),
        DbEngineKind::MariaDb => ConnectionConfig::network(
            id,
            name,
            DbEngineKind::MariaDb,
            "127.0.0.1",
            Some(3306),
            Some("app".into()),
            Some("root".into()),
            None,
        ),
        DbEngineKind::Redis => ConnectionConfig::network(
            id,
            name,
            DbEngineKind::Redis,
            "127.0.0.1",
            Some(6379),
            Some("0".into()),
            None,
            None,
        ),
    }
}

fn pick_file(parent: &gtk::Dialog, save: bool, start: &PathBuf, title: &str) -> Option<String> {
    let action = if save {
        gtk::FileChooserAction::Save
    } else {
        gtk::FileChooserAction::Open
    };
    let dlg = gtk::FileChooserDialog::with_buttons(
        Some(title),
        Some(parent),
        action,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("OK", gtk::ResponseType::Accept),
        ],
    );
    let _ = dlg.set_current_folder(start);
    if save {
        dlg.set_current_name("database.sqlite");
    }
    let resp = dlg.run();
    let chosen = if resp == gtk::ResponseType::Accept {
        dlg.filename().map(|p| p.display().to_string())
    } else {
        None
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    chosen
}

struct DsDialogModel {
    configs: Vec<ConnectionConfig>,
    passwords: BTreeMap<String, String>,
    remember_passwords: BTreeMap<String, bool>,
    deleted_ids: Vec<String>,
    selected_id: Option<String>,
    workspace_root: PathBuf,
}

fn disable_combo_scroll(combo: &gtk::ComboBoxText) {
    combo.connect_scroll_event(|c, _| {
        c.stop_signal_emission_by_name("scroll-event");
        glib::Propagation::Proceed
    });
}

/// Opens the JetBrains-style "Data Sources and Drivers" modal dialog.
/// Returns `true` if changes were applied.
pub(crate) fn show_datasource_dialog(
    app: &Rc<App>,
    initial_select_id: Option<&str>,
    precreate_engine: Option<DbEngineKind>,
) -> bool {
    let (
        l10n,
        workspace_root,
        mut configs,
        initial_passwords,
        mut remember_passwords,
        accent_hex,
        muted_hex,
        err_hex,
        ok_hex,
    ) = {
        let wb = app.state.borrow();
        let mut pws = BTreeMap::new();
        let mut rem = BTreeMap::new();
        for c in &wb.db_datasources {
            let is_keyring = c
                .password_secret_key
                .as_deref()
                .is_some_and(|k| k.starts_with("keyring:"));
            let is_env = c
                .password_secret_key
                .as_deref()
                .is_some_and(|k| k.starts_with("env:"));
            // Default to remembering passwords for saved keyring entries and custom configs,
            // while keeping `.env` auto-discovered configs bound to their env ref unless changed.
            rem.insert(c.id.clone(), is_keyring || !is_env);
            if let Some(sp) = wb.db_manager.session_password(&c.id) {
                pws.insert(c.id.clone(), sp.to_string());
            } else if is_keyring {
                if let Some(key) = c.password_secret_key.as_deref() {
                    if let Some(saved) = load_db_password(key) {
                        pws.insert(c.id.clone(), saved);
                    }
                }
            }
        }
        (
            wb.l10n.clone(),
            wb.workspace_root.clone(),
            wb.db_datasources.clone(),
            pws,
            rem,
            wb.theme.ui.accent.clone(),
            wb.theme.ui.text_muted.clone(),
            wb.theme.ui.error.clone(),
            wb.theme.ui.success.clone(),
        )
    };
    let t = |k: &str| l10n.t(k);

    let selected_id = if let Some(eng) = precreate_engine {
        let cfg = new_default_config(eng, &configs);
        let id = cfg.id.clone();
        remember_passwords.insert(id.clone(), true);
        configs.push(cfg);
        Some(id)
    } else {
        initial_select_id
            .map(str::to_string)
            .or_else(|| configs.first().map(|c| c.id.clone()))
    };

    let model = Rc::new(RefCell::new(DsDialogModel {
        configs,
        passwords: initial_passwords,
        remember_passwords,
        deleted_ids: Vec::new(),
        selected_id,
        workspace_root,
    }));

    let dialog = gtk::Dialog::with_buttons(
        Some(&t("db-ds-dialog-title")),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dialog.set_default_size(880, 580);

    let _ = dialog.add_button(&t("ui-cancel"), gtk::ResponseType::Cancel);
    let btn_apply = gtk::Button::with_label(&t("rc-apply"));
    add_class(&btn_apply, "glc-outline");
    dialog.add_action_widget(&btn_apply, gtk::ResponseType::Other(1));
    let btn_ok = dialog.add_button(&t("ui-ok"), gtk::ResponseType::Ok);
    add_class(&btn_ok, "suggested-action");

    let content = dialog.content_area();
    content.set_spacing(0);
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_position(270);
    content.pack_start(&paned, true, true, 0);

    // ---- Left pane: data source list ----
    let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
    add_class(&left, "glc-rc-sidebar");
    left.set_size_request(240, -1);

    let scale = app.window.scale_factor();
    let left_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    add_class(&left_bar, "glc-rc-toolbar");

    let add_btn = gtk::Button::new();
    add_class(&add_btn, "glc-icon");
    add_btn.set_relief(gtk::ReliefStyle::None);
    add_btn.add(&icon_image(IconId::Plus, &accent_hex, 15, scale));
    add_btn.set_tooltip_text(Some(&t("db-new-datasource")));

    let del_btn = gtk::Button::new();
    add_class(&del_btn, "glc-icon");
    del_btn.set_relief(gtk::ReliefStyle::None);
    del_btn.add(&icon_image(IconId::Minus, &err_hex, 15, scale));
    del_btn.set_tooltip_text(Some(&t("db-remove-ds")));

    let dup_btn = gtk::Button::new();
    add_class(&dup_btn, "glc-icon");
    dup_btn.set_relief(gtk::ReliefStyle::None);
    dup_btn.add(&icon_image(IconId::Copy, &muted_hex, 14, scale));
    dup_btn.set_tooltip_text(Some(&t("rc-duplicate")));

    let auto_btn = gtk::Button::with_label(&t("rc-auto-detect"));
    add_class(&auto_btn, "glc-small");
    auto_btn.set_relief(gtk::ReliefStyle::None);

    left_bar.pack_start(&add_btn, false, false, 0);
    left_bar.pack_start(&del_btn, false, false, 0);
    left_bar.pack_start(&dup_btn, false, false, 0);
    left_bar.pack_end(&auto_btn, false, false, 0);
    left.pack_start(&left_bar, false, false, 0);

    let ds_list = gtk::ListBox::new();
    ds_list.set_selection_mode(gtk::SelectionMode::Single);
    let ds_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    ds_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    ds_scroll.add(&ds_list);
    left.pack_start(&ds_scroll, true, true, 0);
    paned.pack1(&left, false, false);

    // ---- Right pane: General / SSH-SSL / Options ----
    let right_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let right_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    right_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    right_scroll.add(&right_container);
    paned.pack2(&right_scroll, true, false);

    let l10n_rc = Rc::new(l10n);
    let syncing_list = Rc::new(Cell::new(false));
    let applied_any = Rc::new(Cell::new(false));

    type CbHolder = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_list_holder: CbHolder = Rc::new(RefCell::new(None));
    let rebuild_form_holder: CbHolder = Rc::new(RefCell::new(None));

    let rebuild_list: Rc<dyn Fn()> = {
        let model = Rc::clone(&model);
        let ds_list = ds_list.clone();
        let syncing = Rc::clone(&syncing_list);
        let accent = accent_hex.clone();
        Rc::new(move || {
            syncing.set(true);
            for child in ds_list.children() {
                ds_list.remove(&child);
            }
            let m = model.borrow();
            let mut sel_row: Option<gtk::ListBoxRow> = None;
            for cfg in &m.configs {
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                h.set_margin_start(10);
                h.set_margin_end(8);
                h.set_margin_top(6);
                h.set_margin_bottom(6);
                h.pack_start(
                    &icon_image(IconId::Database, &accent, 16, scale),
                    false,
                    false,
                    0,
                );
                let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
                let name_lbl = gtk::Label::new(Some(&cfg.name));
                name_lbl.set_halign(gtk::Align::Start);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                add_class(&name_lbl, "glc-bold");
                let sub = gtk::Label::new(Some(&cfg.redacted_uri()));
                sub.set_halign(gtk::Align::Start);
                sub.set_ellipsize(pango::EllipsizeMode::Middle);
                add_class(&sub, "glc-muted");
                add_class(&sub, "glc-small");
                v.pack_start(&name_lbl, false, false, 0);
                v.pack_start(&sub, false, false, 0);
                h.pack_start(&v, true, true, 0);

                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&cfg.id);
                row.add(&h);
                ds_list.add(&row);
                if m.selected_id.as_deref() == Some(cfg.id.as_str()) {
                    sel_row = Some(row);
                }
            }
            ds_list.show_all();
            if let Some(r) = sel_row {
                ds_list.select_row(Some(&r));
            }
            syncing.set(false);
        })
    };
    *rebuild_list_holder.borrow_mut() = Some(Rc::clone(&rebuild_list));

    let rebuild_form: Rc<dyn Fn()> = {
        let app = Rc::clone(app);
        let model = Rc::clone(&model);
        let container = right_container.clone();
        let dlg = dialog.clone();
        let l10n = Rc::clone(&l10n_rc);
        let list_holder = Rc::clone(&rebuild_list_holder);
        let form_holder = Rc::clone(&rebuild_form_holder);
        let ok_hex = ok_hex.clone();
        let err_hex = err_hex.clone();
        Rc::new(move || {
            for child in container.children() {
                container.remove(&child);
            }
            let sel_id = match model.borrow().selected_id.clone() {
                Some(id) => id,
                None => {
                    let empty = gtk::Label::new(Some(&l10n.t("db-explorer-empty")));
                    add_class(&empty, "glc-empty");
                    empty.set_line_wrap(true);
                    empty.set_margin_top(60);
                    empty.set_margin_start(32);
                    empty.set_margin_end(32);
                    container.pack_start(&empty, true, true, 0);
                    container.show_all();
                    return;
                }
            };
            let cfg_snap = match model
                .borrow()
                .configs
                .iter()
                .find(|c| c.id == sel_id)
                .cloned()
            {
                Some(c) => c,
                None => return,
            };
            let pw_snap = model
                .borrow()
                .passwords
                .get(&sel_id)
                .cloned()
                .unwrap_or_default();
            let rem_snap = model
                .borrow()
                .remember_passwords
                .get(&sel_id)
                .copied()
                .unwrap_or(true);

            let nb = gtk::Notebook::new();
            nb.set_margin_start(14);
            nb.set_margin_end(14);
            nb.set_margin_top(10);
            nb.set_margin_bottom(10);

            // ---- Tab 1: General ----
            let gen_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
            gen_box.set_margin_start(14);
            gen_box.set_margin_end(14);
            gen_box.set_margin_top(12);
            gen_box.set_margin_bottom(12);

            let grid = gtk::Grid::new();
            grid.set_row_spacing(8);
            grid.set_column_spacing(10);
            let mut r = 0i32;

            let url_entry = gtk::Entry::new();
            url_entry.set_hexpand(true);
            url_entry.set_text(&cfg_snap.redacted_uri());
            add_class(&url_entry, "glc-mono");
            let syncing_url = Rc::new(Cell::new(false));

            let refresh_url = {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let url_entry = url_entry.clone();
                let syncing_url = Rc::clone(&syncing_url);
                Rc::new(move || {
                    if let Some(c) = model.borrow().configs.iter().find(|c| c.id == sel_id) {
                        syncing_url.set(true);
                        url_entry.set_text(&c.redacted_uri());
                        syncing_url.set(false);
                    }
                })
            };

            // Name
            let name_ent = gtk::Entry::new();
            name_ent.set_hexpand(true);
            name_ent.set_text(&cfg_snap.name);
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let list_holder = Rc::clone(&list_holder);
                name_ent.connect_changed(move |e| {
                    if let Some(c) = model
                        .borrow_mut()
                        .configs
                        .iter_mut()
                        .find(|c| c.id == sel_id)
                    {
                        c.name = e.text().to_string();
                    }
                    if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                        cb();
                    }
                });
            }
            grid.attach(&form_label(&l10n.t("db-field-name")), 0, r, 1, 1);
            grid.attach(&name_ent, 1, r, 3, 1);
            r += 1;

            // Engine
            let eng_combo = gtk::ComboBoxText::new();
            for eng in [
                DbEngineKind::Postgres,
                DbEngineKind::MySql,
                DbEngineKind::MariaDb,
                DbEngineKind::Sqlite,
                DbEngineKind::Redis,
            ] {
                eng_combo.append(Some(eng.as_str()), eng.display_name());
            }
            eng_combo.set_active_id(Some(cfg_snap.engine.as_str()));
            disable_combo_scroll(&eng_combo);
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let list_holder = Rc::clone(&list_holder);
                let form_holder = Rc::clone(&form_holder);
                eng_combo.connect_changed(move |c| {
                    let Some(id) = c.active_id() else { return };
                    let new_eng = match id.as_str() {
                        "postgres" => DbEngineKind::Postgres,
                        "mysql" => DbEngineKind::MySql,
                        "mariadb" => DbEngineKind::MariaDb,
                        "redis" => DbEngineKind::Redis,
                        _ => DbEngineKind::Sqlite,
                    };
                    let changed = {
                        let mut m = model.borrow_mut();
                        if let Some(cfg) = m.configs.iter_mut().find(|x| x.id == sel_id) {
                            if cfg.engine != new_eng {
                                cfg.engine = new_eng;
                                cfg.port = new_eng.default_port();
                                if new_eng == DbEngineKind::Sqlite {
                                    cfg.host = None;
                                    cfg.username = None;
                                    if cfg.database.is_none() {
                                        cfg.database = Some(":memory:".into());
                                    }
                                } else {
                                    if cfg.host.is_none() {
                                        cfg.host = Some("127.0.0.1".into());
                                    }
                                }
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if changed {
                        if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                            cb();
                        }
                        if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                            glib::idle_add_local_once(move || cb());
                        }
                    }
                });
            }
            grid.attach(&form_label(&l10n.t("db-field-engine")), 0, r, 1, 1);
            grid.attach(&eng_combo, 1, r, 3, 1);
            r += 1;

            if cfg_snap.engine == DbEngineKind::Sqlite {
                let file_ent = gtk::Entry::new();
                file_ent.set_hexpand(true);
                file_ent.set_text(cfg_snap.database.as_deref().unwrap_or(":memory:"));
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    let refresh_url = Rc::clone(&refresh_url);
                    file_ent.connect_changed(move |e| {
                        let v = e.text().trim().to_string();
                        if let Some(c) = model
                            .borrow_mut()
                            .configs
                            .iter_mut()
                            .find(|c| c.id == sel_id)
                        {
                            c.database = if v.is_empty() {
                                Some(":memory:".into())
                            } else {
                                Some(v)
                            };
                        }
                        refresh_url();
                    });
                }
                let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let btn_open = gtk::Button::with_label(&l10n.t("rc-browse"));
                add_class(&btn_open, "glc-outline");
                {
                    let dlg = dlg.clone();
                    let ws = model.borrow().workspace_root.clone();
                    let ent = file_ent.clone();
                    btn_open.connect_clicked(move |_| {
                        if let Some(p) = pick_file(&dlg, false, &ws, "Open SQLite Database") {
                            ent.set_text(&p);
                        }
                    });
                }
                let btn_new = gtk::Button::with_label(&l10n.t("db-create-sqlite"));
                add_class(&btn_new, "glc-outline");
                {
                    let dlg = dlg.clone();
                    let ws = model.borrow().workspace_root.clone();
                    let ent = file_ent.clone();
                    btn_new.connect_clicked(move |_| {
                        if let Some(p) = pick_file(&dlg, true, &ws, "Create SQLite Database") {
                            ent.set_text(&p);
                        }
                    });
                }
                let btn_mem = gtk::Button::with_label(&l10n.t("db-in-memory"));
                add_class(&btn_mem, "glc-outline");
                {
                    let ent = file_ent.clone();
                    btn_mem.connect_clicked(move |_| ent.set_text(":memory:"));
                }
                btn_box.pack_start(&btn_open, false, false, 0);
                btn_box.pack_start(&btn_new, false, false, 0);
                btn_box.pack_start(&btn_mem, false, false, 0);

                grid.attach(&form_label(&l10n.t("db-field-file")), 0, r, 1, 1);
                grid.attach(&file_ent, 1, r, 2, 1);
                grid.attach(&btn_box, 3, r, 1, 1);
                r += 1;
            } else {
                // Host + Port
                let host_ent = gtk::Entry::new();
                host_ent.set_hexpand(true);
                host_ent.set_text(cfg_snap.host.as_deref().unwrap_or("127.0.0.1"));
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    let refresh_url = Rc::clone(&refresh_url);
                    host_ent.connect_changed(move |e| {
                        let v = e.text().trim().to_string();
                        if let Some(c) = model
                            .borrow_mut()
                            .configs
                            .iter_mut()
                            .find(|c| c.id == sel_id)
                        {
                            c.host = (!v.is_empty()).then_some(v);
                        }
                        refresh_url();
                    });
                }
                let port_ent = gtk::Entry::new();
                port_ent.set_width_chars(7);
                port_ent.set_text(
                    &cfg_snap
                        .effective_port()
                        .map(|p| p.to_string())
                        .unwrap_or_default(),
                );
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    let refresh_url = Rc::clone(&refresh_url);
                    port_ent.connect_changed(move |e| {
                        let p = e.text().trim().parse::<u16>().ok();
                        if let Some(c) = model
                            .borrow_mut()
                            .configs
                            .iter_mut()
                            .find(|c| c.id == sel_id)
                        {
                            c.port = p;
                        }
                        refresh_url();
                    });
                }
                grid.attach(&form_label(&l10n.t("db-field-host")), 0, r, 1, 1);
                grid.attach(&host_ent, 1, r, 1, 1);
                grid.attach(&form_label(&l10n.t("db-field-port")), 2, r, 1, 1);
                grid.attach(&port_ent, 3, r, 1, 1);
                r += 1;

                // Database
                let db_ent = gtk::Entry::new();
                db_ent.set_hexpand(true);
                db_ent.set_text(cfg_snap.database.as_deref().unwrap_or(""));
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    let refresh_url = Rc::clone(&refresh_url);
                    db_ent.connect_changed(move |e| {
                        let v = e.text().trim().to_string();
                        if let Some(c) = model
                            .borrow_mut()
                            .configs
                            .iter_mut()
                            .find(|c| c.id == sel_id)
                        {
                            c.database = (!v.is_empty()).then_some(v);
                        }
                        refresh_url();
                    });
                }
                grid.attach(&form_label(&l10n.t("db-field-database")), 0, r, 1, 1);
                grid.attach(&db_ent, 1, r, 3, 1);
                r += 1;

                // User
                if cfg_snap.engine != DbEngineKind::Redis {
                    let user_ent = gtk::Entry::new();
                    user_ent.set_hexpand(true);
                    user_ent.set_text(cfg_snap.username.as_deref().unwrap_or(""));
                    {
                        let model = Rc::clone(&model);
                        let sel_id = sel_id.clone();
                        let refresh_url = Rc::clone(&refresh_url);
                        user_ent.connect_changed(move |e| {
                            let v = e.text().trim().to_string();
                            if let Some(c) = model
                                .borrow_mut()
                                .configs
                                .iter_mut()
                                .find(|c| c.id == sel_id)
                            {
                                c.username = (!v.is_empty()).then_some(v);
                            }
                            refresh_url();
                        });
                    }
                    grid.attach(&form_label(&l10n.t("db-field-user")), 0, r, 1, 1);
                    grid.attach(&user_ent, 1, r, 3, 1);
                    r += 1;
                }

                // Password + Show/Hide toggle + Remember password checkbox
                let pw_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let pw_ent = gtk::Entry::new();
                pw_ent.set_hexpand(true);
                pw_ent.set_visibility(false);
                pw_ent.set_text(&pw_snap);
                if cfg_snap
                    .password_secret_key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("keyring:"))
                    && pw_snap.is_empty()
                {
                    pw_ent.set_placeholder_text(Some(&l10n.t("db-password-saved-placeholder")));
                }
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    pw_ent.connect_changed(move |e| {
                        let v = e.text().to_string();
                        let mut m = model.borrow_mut();
                        if v.is_empty() {
                            m.passwords.remove(&sel_id);
                        } else {
                            m.passwords.insert(sel_id.clone(), v);
                        }
                    });
                }

                let eye_btn = gtk::ToggleButton::new();
                add_class(&eye_btn, "glc-icon");
                eye_btn.set_relief(gtk::ReliefStyle::None);
                eye_btn.set_can_focus(false);
                eye_btn.set_tooltip_text(Some(&l10n.t("db-password-show-tip")));
                eye_btn.add(&icon_image(IconId::Eye, &muted_hex, 14, scale));
                {
                    let pw_e = pw_ent.clone();
                    eye_btn.connect_toggled(move |b| {
                        pw_e.set_visibility(b.is_active());
                    });
                }
                pw_row.pack_start(&pw_ent, true, true, 0);
                pw_row.pack_end(&eye_btn, false, false, 0);

                grid.attach(&form_label(&l10n.t("db-field-password")), 0, r, 1, 1);
                grid.attach(&pw_row, 1, r, 3, 1);
                r += 1;

                let rem_chk = gtk::CheckButton::with_label(&l10n.t("db-remember-password"));
                rem_chk.set_active(rem_snap);
                rem_chk.set_can_focus(false);
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    rem_chk.connect_toggled(move |c| {
                        let on = c.is_active();
                        let mut m = model.borrow_mut();
                        m.remember_passwords.insert(sel_id.clone(), on);
                        if !on {
                            if let Some(cfg) = m.configs.iter_mut().find(|x| x.id == sel_id) {
                                if cfg
                                    .password_secret_key
                                    .as_deref()
                                    .is_some_and(|k| k.starts_with("keyring:"))
                                {
                                    cfg.password_secret_key = None;
                                }
                            }
                        }
                    });
                }
                grid.attach(&rem_chk, 1, r, 3, 1);
                r += 1;

                // Secret reference (env:VAR)
                let sec_ent = gtk::Entry::new();
                sec_ent.set_hexpand(true);
                sec_ent.set_placeholder_text(Some("env:POSTGRES_PASSWORD"));
                sec_ent.set_text(cfg_snap.password_secret_key.as_deref().unwrap_or(""));
                {
                    let model = Rc::clone(&model);
                    let sel_id = sel_id.clone();
                    sec_ent.connect_changed(move |e| {
                        let v = e.text().trim().to_string();
                        if let Some(c) = model
                            .borrow_mut()
                            .configs
                            .iter_mut()
                            .find(|c| c.id == sel_id)
                        {
                            c.password_secret_key = (!v.is_empty()).then_some(v);
                        }
                    });
                }
                grid.attach(&form_label(&l10n.t("db-field-secret-key")), 0, r, 1, 1);
                grid.attach(&sec_ent, 1, r, 3, 1);
                r += 1;
            }

            // Read-only checkbox
            let ro_chk = gtk::CheckButton::with_label(&l10n.t("db-field-readonly"));
            ro_chk.set_active(cfg_snap.read_only);
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                ro_chk.connect_toggled(move |c| {
                    if let Some(cfg) = model
                        .borrow_mut()
                        .configs
                        .iter_mut()
                        .find(|x| x.id == sel_id)
                    {
                        cfg.read_only = c.is_active();
                    }
                });
            }
            grid.attach(&ro_chk, 1, r, 3, 1);
            r += 1;

            // Connection URL (editable: press Enter to parse URL into fields!)
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let syncing_url = Rc::clone(&syncing_url);
                let form_holder = Rc::clone(&form_holder);
                let list_holder = Rc::clone(&list_holder);
                url_entry.connect_activate(move |e| {
                    if syncing_url.get() {
                        return;
                    }
                    if let Some((parsed, pw)) = parse_user_connection_url(e.text().as_str()) {
                        {
                            let mut m = model.borrow_mut();
                            if let Some(c) = m.configs.iter_mut().find(|x| x.id == sel_id) {
                                c.engine = parsed.engine;
                                c.host = parsed.host;
                                c.port = parsed.port;
                                c.database = parsed.database;
                                c.username = parsed.username;
                                c.ssl_mode = parsed.ssl_mode;
                            }
                            if let Some(p) = pw {
                                m.passwords.insert(sel_id.clone(), p);
                            }
                        }
                        if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                            cb();
                        }
                        if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                            glib::idle_add_local_once(move || cb());
                        }
                    }
                });
            }
            grid.attach(&form_label(&l10n.t("db-field-url")), 0, r, 1, 1);
            grid.attach(&url_entry, 1, r, 3, 1);

            gen_box.pack_start(&grid, false, false, 0);

            // Test Connection row + inline banner
            let test_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            test_row.set_margin_top(6);
            let test_btn = gtk::Button::new();
            add_class(&test_btn, "glc-outline");
            let tb_h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            tb_h.pack_start(
                &icon_image(IconId::Plug, &ok_hex, 14, scale),
                false,
                false,
                0,
            );
            tb_h.pack_start(
                &gtk::Label::new(Some(&l10n.t("db-test-connection"))),
                false,
                false,
                0,
            );
            test_btn.add(&tb_h);
            let test_res_lbl = gtk::Label::new(None);
            test_res_lbl.set_halign(gtk::Align::Start);
            test_res_lbl.set_line_wrap(true);
            test_res_lbl.set_no_show_all(true);
            test_row.pack_start(&test_btn, false, false, 0);
            test_row.pack_start(&test_res_lbl, true, true, 0);
            gen_box.pack_start(&test_row, false, false, 0);

            {
                let app_c = Rc::clone(&app);
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let l10n = Rc::clone(&l10n);
                let res_lbl = test_res_lbl.clone();
                let ok_c = ok_hex.clone();
                let err_c = err_hex.clone();
                test_btn.connect_clicked(move |btn| {
                    let (cfg_opt, pw_opt, ws_root) = {
                        let m = model.borrow();
                        (
                            m.configs.iter().find(|c| c.id == sel_id).cloned(),
                            m.passwords.get(&sel_id).cloned(),
                            m.workspace_root.clone(),
                        )
                    };
                    let Some(cfg) = cfg_opt else { return };
                    // Always test the settings as edited in the dialog; a password already
                    // entered this session is reused when the field is empty.
                    let mut mgr = glcode_db::DatabaseManager::new();
                    mgr.set_workspace_root(&ws_root);
                    let id = cfg.id.clone();
                    mgr.add_connection(cfg);
                    let pw = pw_opt.or_else(|| {
                        app_c
                            .state
                            .borrow()
                            .db_manager
                            .session_password(&id)
                            .map(str::to_owned)
                    });
                    mgr.set_session_password(&id, pw);
                    let show = {
                        let l10n = Rc::clone(&l10n);
                        let res_lbl = res_lbl.clone();
                        let (ok_c, err_c) = (ok_c.clone(), err_c.clone());
                        move |res: glcode_db::DbResult<glcode_db::ConnectionTestResult>| {
                            let markup = match res {
                                Ok(ok) => {
                                    let txt = l10n.t_args(
                                        "db-test-ok",
                                        &[
                                            ("info", &ok.server_info),
                                            ("ms", &ok.elapsed_ms.to_string()),
                                        ],
                                    );
                                    format!(
                                        "<span foreground='{ok_c}' weight='bold'>✓ {}</span>",
                                        glib::markup_escape_text(&txt)
                                    )
                                }
                                Err(err) => {
                                    let txt =
                                        l10n.t_args("db-test-fail", &[("err", &err.to_string())]);
                                    format!(
                                        "<span foreground='{err_c}'>✗ {}</span>",
                                        glib::markup_escape_text(&txt)
                                    )
                                }
                            };
                            res_lbl.set_markup(&markup);
                            res_lbl.show();
                        }
                    };
                    match mgr.detach(&id) {
                        // Network engines connect off the UI thread: an unreachable host used
                        // to freeze the dialog (and the IDE) until the client timed out.
                        Ok(Some(det)) => {
                            res_lbl.set_text(&l10n.t("db-test-running"));
                            res_lbl.show();
                            btn.set_sensitive(false);
                            let btn = btn.clone();
                            super::bg::run(
                                &app_c,
                                move || det.test(),
                                move |_, res| {
                                    btn.set_sensitive(true);
                                    show(res);
                                },
                            );
                        }
                        Ok(None) => show(mgr.test_connection(&id)),
                        Err(e) => show(Err(e)),
                    }
                });
            }

            nb.append_page(
                &gen_box,
                Some(&gtk::Label::new(Some(&l10n.t("db-tab-general")))),
            );

            // ---- Tab 2: SSH / SSL ----
            let sec_grid = gtk::Grid::new();
            sec_grid.set_row_spacing(8);
            sec_grid.set_column_spacing(10);
            sec_grid.set_margin_start(14);
            sec_grid.set_margin_end(14);
            sec_grid.set_margin_top(12);
            sec_grid.set_margin_bottom(12);
            let mut sr = 0i32;

            let ssl_combo = gtk::ComboBoxText::new();
            for m in [
                SslMode::Disable,
                SslMode::Prefer,
                SslMode::Require,
                SslMode::VerifyCa,
                SslMode::VerifyFull,
            ] {
                ssl_combo.append(Some(m.as_str()), m.as_str());
            }
            ssl_combo.set_active_id(Some(cfg_snap.ssl_mode.as_str()));
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                ssl_combo.connect_changed(move |c| {
                    if let Some(id) = c.active_id() {
                        if let Some(cfg) = model
                            .borrow_mut()
                            .configs
                            .iter_mut()
                            .find(|x| x.id == sel_id)
                        {
                            cfg.ssl_mode = SslMode::parse(id.as_str());
                        }
                    }
                });
            }
            sec_grid.attach(&form_label(&l10n.t("db-field-ssl-mode")), 0, sr, 1, 1);
            sec_grid.attach(&ssl_combo, 1, sr, 2, 1);
            sr += 1;

            let ca_ent = gtk::Entry::new();
            ca_ent.set_hexpand(true);
            ca_ent.set_text(cfg_snap.ssl_ca_cert.as_deref().unwrap_or(""));
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                ca_ent.connect_changed(move |e| {
                    let v = e.text().trim().to_string();
                    if let Some(cfg) = model
                        .borrow_mut()
                        .configs
                        .iter_mut()
                        .find(|x| x.id == sel_id)
                    {
                        cfg.ssl_ca_cert = (!v.is_empty()).then_some(v);
                    }
                });
            }
            sec_grid.attach(&form_label(&l10n.t("db-field-ssl-ca")), 0, sr, 1, 1);
            sec_grid.attach(&ca_ent, 1, sr, 2, 1);
            sr += 1;

            let ssh_chk = gtk::CheckButton::with_label(&l10n.t("db-field-use-ssh"));
            ssh_chk.set_active(cfg_snap.ssh_tunnel.is_some());
            sec_grid.attach(&ssh_chk, 1, sr, 2, 1);
            sr += 1;

            let ssh_host = gtk::Entry::new();
            ssh_host.set_hexpand(true);
            ssh_host.set_text(
                cfg_snap
                    .ssh_tunnel
                    .as_ref()
                    .map(|s| s.host.as_str())
                    .unwrap_or(""),
            );
            let ssh_port = gtk::Entry::new();
            ssh_port.set_text(
                &cfg_snap
                    .ssh_tunnel
                    .as_ref()
                    .map(|s| s.port.to_string())
                    .unwrap_or_else(|| "22".into()),
            );
            let ssh_user = gtk::Entry::new();
            ssh_user.set_hexpand(true);
            ssh_user.set_text(
                cfg_snap
                    .ssh_tunnel
                    .as_ref()
                    .map(|s| s.username.as_str())
                    .unwrap_or(""),
            );
            let ssh_key = gtk::Entry::new();
            ssh_key.set_hexpand(true);
            ssh_key.set_text(
                cfg_snap
                    .ssh_tunnel
                    .as_ref()
                    .and_then(|s| s.identity_file.as_deref())
                    .unwrap_or(""),
            );
            let ssh_lport = gtk::Entry::new();
            ssh_lport.set_text(
                &cfg_snap
                    .ssh_tunnel
                    .as_ref()
                    .and_then(|s| s.local_bind_port)
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
            );

            let sync_ssh = {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let ssh_chk = ssh_chk.clone();
                let ssh_host = ssh_host.clone();
                let ssh_port = ssh_port.clone();
                let ssh_user = ssh_user.clone();
                let ssh_key = ssh_key.clone();
                let ssh_lport = ssh_lport.clone();
                Rc::new(move || {
                    let on = ssh_chk.is_active();
                    ssh_host.set_sensitive(on);
                    ssh_port.set_sensitive(on);
                    ssh_user.set_sensitive(on);
                    ssh_key.set_sensitive(on);
                    ssh_lport.set_sensitive(on);
                    if let Some(cfg) = model
                        .borrow_mut()
                        .configs
                        .iter_mut()
                        .find(|x| x.id == sel_id)
                    {
                        if on {
                            let mut t = SshTunnelConfig::new(
                                ssh_host.text().trim().to_string(),
                                ssh_user.text().trim().to_string(),
                            );
                            t.port = ssh_port.text().trim().parse().unwrap_or(22);
                            let k = ssh_key.text().trim().to_string();
                            t.identity_file = (!k.is_empty()).then_some(k);
                            t.local_bind_port = ssh_lport.text().trim().parse().ok();
                            cfg.ssh_tunnel = Some(t);
                        } else {
                            cfg.ssh_tunnel = None;
                        }
                    }
                })
            };
            sync_ssh();
            {
                let f = Rc::clone(&sync_ssh);
                ssh_chk.connect_toggled(move |_| f());
            }
            for ent in [&ssh_host, &ssh_port, &ssh_user, &ssh_key, &ssh_lport] {
                let f = Rc::clone(&sync_ssh);
                ent.connect_changed(move |_| f());
            }

            sec_grid.attach(&form_label(&l10n.t("db-field-ssh-host")), 0, sr, 1, 1);
            sec_grid.attach(&ssh_host, 1, sr, 2, 1);
            sr += 1;
            sec_grid.attach(&form_label(&l10n.t("db-field-ssh-port")), 0, sr, 1, 1);
            sec_grid.attach(&ssh_port, 1, sr, 2, 1);
            sr += 1;
            sec_grid.attach(&form_label(&l10n.t("db-field-ssh-user")), 0, sr, 1, 1);
            sec_grid.attach(&ssh_user, 1, sr, 2, 1);
            sr += 1;
            sec_grid.attach(&form_label(&l10n.t("db-field-ssh-key")), 0, sr, 1, 1);
            sec_grid.attach(&ssh_key, 1, sr, 2, 1);
            sr += 1;
            sec_grid.attach(&form_label(&l10n.t("db-field-ssh-local-port")), 0, sr, 1, 1);
            sec_grid.attach(&ssh_lport, 1, sr, 2, 1);

            nb.append_page(
                &sec_grid,
                Some(&gtk::Label::new(Some(&l10n.t("db-tab-ssh-ssl")))),
            );

            // ---- Tab 3: Options & Driver Status ----
            let opt_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
            opt_box.set_margin_start(14);
            opt_box.set_margin_end(14);
            opt_box.set_margin_top(12);
            opt_box.set_margin_bottom(12);

            let drv_hdr = gtk::Label::new(Some(&l10n.t("db-driver-status").to_uppercase()));
            add_class(&drv_hdr, "glc-section-title");
            drv_hdr.set_halign(gtk::Align::Start);
            opt_box.pack_start(&drv_hdr, false, false, 0);

            for st in probe_db_drivers() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let eng_l = gtk::Label::new(Some(st.engine.display_name()));
                add_class(&eng_l, "glc-bold");
                eng_l.set_size_request(110, -1);
                eng_l.set_halign(gtk::Align::Start);
                let drv_l = gtk::Label::new(Some(&st.driver_name));
                add_class(&drv_l, "glc-mono");
                add_class(&drv_l, "glc-muted");
                drv_l.set_halign(gtk::Align::Start);
                let not_inst = l10n.t("ui-not-installed");
                let badge = gtk::Label::new(Some(if st.available { "OK" } else { &not_inst }));
                add_class(&badge, "glc-pill");
                add_class(
                    &badge,
                    if st.available {
                        "glc-success"
                    } else {
                        "glc-warning"
                    },
                );
                row.pack_start(&eng_l, false, false, 0);
                row.pack_start(&drv_l, true, true, 0);
                row.pack_end(&badge, false, false, 0);
                opt_box.pack_start(&row, false, false, 2);
            }

            if let Some(ref origin) = cfg_snap.discovered_from {
                opt_box.pack_start(
                    &gtk::Separator::new(gtk::Orientation::Horizontal),
                    false,
                    false,
                    6,
                );
                let orig = gtk::Label::new(Some(&format!("Auto-discovered from: {origin}")));
                add_class(&orig, "glc-muted");
                add_class(&orig, "glc-small");
                orig.set_halign(gtk::Align::Start);
                opt_box.pack_start(&orig, false, false, 0);
            }

            nb.append_page(
                &opt_box,
                Some(&gtk::Label::new(Some(&l10n.t("db-tab-options")))),
            );

            container.pack_start(&nb, true, true, 0);
            container.show_all();
        })
    };
    *rebuild_form_holder.borrow_mut() = Some(Rc::clone(&rebuild_form));

    // Selection wiring
    {
        let model = Rc::clone(&model);
        let syncing = Rc::clone(&syncing_list);
        let form_holder = Rc::clone(&rebuild_form_holder);
        ds_list.connect_row_selected(move |_, row| {
            if syncing.get() {
                return;
            }
            if let Some(r) = row {
                let id = r.widget_name().to_string();
                model.borrow_mut().selected_id = Some(id);
                if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                    cb();
                }
            }
        });
    }

    // `+` Add Data Source engine picker menu
    {
        let model = Rc::clone(&model);
        let list_holder = Rc::clone(&rebuild_list_holder);
        let form_holder = Rc::clone(&rebuild_form_holder);
        add_btn.connect_clicked(move |btn| {
            let menu = gtk::Menu::new();
            add_class(&menu, "glc-context-menu");
            menu.set_reserve_toggle_size(false);
            for eng in [
                DbEngineKind::Postgres,
                DbEngineKind::MySql,
                DbEngineKind::MariaDb,
                DbEngineKind::Sqlite,
                DbEngineKind::Redis,
            ] {
                let item = gtk::MenuItem::with_label(eng.display_name());
                let model = Rc::clone(&model);
                let list_holder = Rc::clone(&list_holder);
                let form_holder = Rc::clone(&form_holder);
                item.connect_activate(move |_| {
                    {
                        let mut m = model.borrow_mut();
                        let cfg = new_default_config(eng, &m.configs);
                        let id = cfg.id.clone();
                        m.remember_passwords.insert(id.clone(), true);
                        m.configs.push(cfg);
                        m.selected_id = Some(id);
                    }
                    if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                        cb();
                    }
                    if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                        cb();
                    }
                });
                menu.append(&item);
            }
            menu.show_all();
            ACTIVE_DS_ADD_MENU.with(|s| *s.borrow_mut() = Some(menu.clone()));
            menu.popup_at_widget(btn, gdk::Gravity::SouthWest, gdk::Gravity::NorthWest, None);
        });
    }

    // `-` Remove
    {
        let model = Rc::clone(&model);
        let list_holder = Rc::clone(&rebuild_list_holder);
        let form_holder = Rc::clone(&rebuild_form_holder);
        del_btn.connect_clicked(move |_| {
            {
                let mut m = model.borrow_mut();
                if let Some(sel) = m.selected_id.clone() {
                    m.configs.retain(|c| c.id != sel);
                    m.passwords.remove(&sel);
                    m.remember_passwords.remove(&sel);
                    m.deleted_ids.push(sel);
                    m.selected_id = m.configs.first().map(|c| c.id.clone());
                }
            }
            if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    // Duplicate
    {
        let model = Rc::clone(&model);
        let list_holder = Rc::clone(&rebuild_list_holder);
        let form_holder = Rc::clone(&rebuild_form_holder);
        dup_btn.connect_clicked(move |_| {
            {
                let mut m = model.borrow_mut();
                if let Some(sel) = m.selected_id.clone() {
                    if let Some(mut copy) = m.configs.iter().find(|c| c.id == sel).cloned() {
                        copy.name = format!("{} (Copy)", copy.name);
                        copy.id = sanitize_ds_id(&copy.name, &m.configs);
                        if copy
                            .password_secret_key
                            .as_deref()
                            .is_some_and(|k| k.starts_with("keyring:"))
                        {
                            copy.password_secret_key = None;
                        }
                        let id = copy.id.clone();
                        if let Some(pw) = m.passwords.get(&sel).cloned() {
                            m.passwords.insert(id.clone(), pw);
                        }
                        let rem = m.remember_passwords.get(&sel).copied().unwrap_or(true);
                        m.remember_passwords.insert(id.clone(), rem);
                        m.configs.push(copy);
                        m.selected_id = Some(id);
                    }
                }
            }
            if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    // Auto-discover from project
    {
        let model = Rc::clone(&model);
        let list_holder = Rc::clone(&rebuild_list_holder);
        let form_holder = Rc::clone(&rebuild_form_holder);
        auto_btn.connect_clicked(move |_| {
            let ws = model.borrow().workspace_root.clone();
            let found = glcode_db::discover_datasources_from_workspace(&ws);
            {
                let mut m = model.borrow_mut();
                for ds in found {
                    if !m.configs.iter().any(|c| c.id == ds.id) {
                        m.selected_id = Some(ds.id.clone());
                        m.configs.push(ds);
                    }
                }
            }
            if let Some(cb) = list_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = form_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    let apply_fn = {
        let app = Rc::clone(app);
        let model = Rc::clone(&model);
        let applied = Rc::clone(&applied_any);
        Rc::new(move || {
            let m = model.borrow();
            let mut wb = app.state.borrow_mut();
            for del_id in &m.deleted_ids {
                let _ = wb.remove_db_datasource(del_id);
            }
            for cfg in &m.configs {
                let remember = m.remember_passwords.get(&cfg.id).copied().unwrap_or(false);
                let pw = m.passwords.get(&cfg.id).cloned().or_else(|| {
                    // If the user explicitly emptied a previously saved keyring password, pass Some("") so it gets cleared.
                    cfg.password_secret_key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("keyring:"))
                        .then(String::new)
                });
                let _ = wb.save_db_datasource_with_remember(cfg.clone(), pw, remember);
            }
            if let Some(ref sel) = m.selected_id {
                wb.active_db_id = sel.clone();
            }
            applied.set(true);
        })
    };

    rebuild_list();
    rebuild_form();
    dialog.show_all();
    let resp = loop {
        let r = dialog.run();
        if r == gtk::ResponseType::Other(1) {
            apply_fn();
            continue;
        }
        break r;
    };
    ACTIVE_DS_ADD_MENU.with(|s| *s.borrow_mut() = None);
    dialog.hide();
    unsafe {
        dialog.destroy();
    }

    if resp == gtk::ResponseType::Ok {
        apply_fn();
    }
    // The rebuild closures and their holders reference each other. Break the cycles, or the
    // closures and the model they capture (with every password typed into the dialog) stay
    // in memory for the rest of the session.
    rebuild_list_holder.borrow_mut().take();
    rebuild_form_holder.borrow_mut().take();
    model.borrow_mut().passwords.clear();
    applied_any.get()
}

// ----------------------------------------------------------------------------------------
// SQL Preview Dialog (DDL / DML)
// ----------------------------------------------------------------------------------------

pub(crate) fn show_sql_preview_dialog(app: &App, title: &str, sql: &str) {
    let l10n = app.state.borrow().l10n.clone();
    let dlg = gtk::Dialog::with_buttons(
        Some(title),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(&l10n.t("ui-close"), gtk::ResponseType::Close)],
    );
    dlg.set_default_size(640, 420);

    let copy_btn = gtk::Button::with_label(&l10n.t("fs-copy"));
    add_class(&copy_btn, "glc-outline");
    dlg.add_action_widget(&copy_btn, gtk::ResponseType::Other(1));

    let tv = gtk::TextView::new();
    tv.set_editable(false);
    tv.set_monospace(true);
    tv.set_left_margin(12);
    tv.set_right_margin(12);
    tv.set_top_margin(10);
    tv.set_bottom_margin(10);
    tv.set_wrap_mode(gtk::WrapMode::WordChar);
    if let Some(buf) = tv.buffer() {
        buf.set_text(sql);
    }
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.add(&tv);
    dlg.content_area().pack_start(&sw, true, true, 0);
    dlg.show_all();
    loop {
        let r = dlg.run();
        if r == gtk::ResponseType::Other(1) {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(sql);
            continue;
        }
        break;
    }
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
}

// ----------------------------------------------------------------------------------------
// Insert New Row Dialog
// ----------------------------------------------------------------------------------------

/// Asks for the values of a new row: per column a typed value, NULL, or the column's DEFAULT
/// (`None`, left out of the INSERT). `has_default` preselects DEFAULT for columns whose value
/// the database supplies (a default, `serial`, identity, `AUTO_INCREMENT`).
pub(crate) fn show_insert_row_dialog(
    app: &App,
    table: &str,
    columns: &[String],
    column_types: &[Option<String>],
    has_default: &[bool],
) -> Option<Vec<Option<CellValue>>> {
    let l10n = app.state.borrow().l10n.clone();
    let title = l10n.t_args("db-new-row-title", &[("table", table)]);
    let dlg = gtk::Dialog::with_buttons(
        Some(&title),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dlg.set_default_size(460, 320);
    let _ = dlg.add_button(&l10n.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dlg.add_button(&l10n.t("db-add-row"), gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");

    let grid = gtk::Grid::new();
    grid.set_row_spacing(8);
    grid.set_column_spacing(10);
    grid.set_margin_start(16);
    grid.set_margin_end(16);
    grid.set_margin_top(12);
    grid.set_margin_bottom(12);

    // Every field has its own NULL and DEFAULT switches; one of them is on until something is
    // typed, so typed text (including the word `NULL` and, with both off, the empty string) is
    // stored as it is.
    let mut fields = Vec::with_capacity(columns.len());
    for (i, col) in columns.iter().enumerate() {
        let lbl = form_label(col);
        let ent = gtk::Entry::new();
        ent.set_hexpand(true);
        let null = gtk::CheckButton::with_label("NULL");
        let default = gtk::CheckButton::with_label("DEFAULT");
        if has_default.get(i).copied().unwrap_or(false) {
            default.set_active(true);
        } else {
            null.set_active(true);
        }
        {
            let (null, default) = (null.downgrade(), default.downgrade());
            ent.connect_changed(move |e| {
                if e.text().is_empty() {
                    return;
                }
                for b in [&null, &default].into_iter().filter_map(|b| b.upgrade()) {
                    b.set_active(false);
                }
            });
        }
        // Switching one on switches the other off and clears the typed value.
        for (this, other) in [(&null, &default), (&default, &null)] {
            let (ent, other) = (ent.downgrade(), other.downgrade());
            this.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                if let Some(other) = other.upgrade() {
                    other.set_active(false);
                }
                if let Some(ent) = ent.upgrade() {
                    ent.set_text("");
                }
            });
        }
        grid.attach(&lbl, 0, i as i32, 1, 1);
        grid.attach(&ent, 1, i as i32, 1, 1);
        grid.attach(&null, 2, i as i32, 1, 1);
        grid.attach(&default, 3, i as i32, 1, 1);
        fields.push((ent, null, default));
    }

    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.add(&grid);
    dlg.content_area().pack_start(&sw, true, true, 0);
    dlg.show_all();
    let resp = dlg.run();
    let result = if resp == gtk::ResponseType::Accept {
        Some(
            fields
                .iter()
                .enumerate()
                .map(|(i, (e, null, default))| {
                    if default.is_active() {
                        None
                    } else if null.is_active() {
                        Some(CellValue::Null)
                    } else {
                        Some(glcode_db::editor::parse_cell_input(
                            e.text().as_str(),
                            column_types.get(i).and_then(|t| t.as_deref()),
                        ))
                    }
                })
                .collect(),
        )
    } else {
        None
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    result
}

// ----------------------------------------------------------------------------------------
// Visual Cairo Entity-Relationship (ER) Diagram Dialog
// ----------------------------------------------------------------------------------------

pub(crate) fn show_er_diagram_dialog(app: &App, schema: &SchemaTree) {
    super::er_diagram::show_er_diagram_dialog(app, schema);
}
