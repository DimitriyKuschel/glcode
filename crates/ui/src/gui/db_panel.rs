//! JetBrains DataGrip-style Database Tool Window:
//! - Left pane: Hierarchical **Database Explorer** (`Data Source → Schema → tables/views → columns/keys/indexes`)
//!   with quick toolbar (`+`, Properties, Refresh/Introspect, New Console, ER Diagram, Disconnect, Remove),
//!   live filter bar, double-click actions, and full right-click context menus.
//! - Right pane: Multi-tab workspace supporting:
//!   1. **SQL Query Consoles** (`Ctrl+Enter` execute statement at caret / selection, `Ctrl+Shift+Enter`
//!      execute script, `Ctrl+Space` schema-aware SQL autocomplete, EXPLAIN plan, searchable Query History,
//!      Result Grid / Output / Explain / DDL views, row filter, CSV/JSON/SQL export, 1-click Sample Schema).
//!   2. **Transactional Table Data Editors** (live `WHERE` filter, clickable column sorting, inline cell
//!      editing, Add/Delete rows, transactional SQL preview `BEGIN; ... COMMIT;`, Submit/Revert, Export).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use glcode_db::{
    export_csv, export_json, export_sql_inserts_for, generate_ddl_for, qualified_table_ident,
    statement_at_offset_for, CellValue, DbEngineKind, ExplainNode, QueryResult, SchemaTree,
    SortDirection, SqlCompletionKind, TableEditSession,
};
use gtk::prelude::*;

use super::assets::{icon_image, icon_surface};
use super::db_dialogs::{
    show_datasource_dialog, show_er_diagram_dialog, show_insert_row_dialog, show_sql_preview_dialog,
};
use super::style::{add_class, set_class};
use super::App;
use crate::icons::IconId;

const ECOL_ICON: u32 = 0;
const ECOL_MARKUP: u32 = 1;
const ECOL_KIND: u32 = 2; // "ds" | "schema" | "folder" | "table" | "view" | "col" | "fk" | "idx"
const ECOL_DS_ID: u32 = 3;
const ECOL_OBJ_NAME: u32 = 4; // table/view/column name
const ECOL_SCHEMA: u32 = 5;

/// Shortcut of Set to NULL in the table editor grid.
const SET_NULL_SHORTCUT: &str = "Ctrl+Alt+N";

thread_local! {
    static ACTIVE_DB_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
    static ACTIVE_DB_POPOVER: RefCell<Option<gtk::Popover>> = const { RefCell::new(None) };
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    sw.add(child);
    sw
}

fn default_console_sql(engine: DbEngineKind) -> String {
    match engine {
        DbEngineKind::MySql | DbEngineKind::MariaDb => {
            "-- Ctrl+Enter: execute current statement · Ctrl+Shift+Enter: execute all · Ctrl+Space: SQL autocomplete\nSELECT VERSION() AS version, DATABASE() AS current_db;\n".into()
        }
        DbEngineKind::Postgres => {
            "-- Ctrl+Enter: execute current statement · Ctrl+Shift+Enter: execute all · Ctrl+Space: SQL autocomplete\nSELECT version(), current_database();\n".into()
        }
        DbEngineKind::Redis => {
            "# Ctrl+Enter: execute command (e.g. PING, INFO server, KEYS *)\nPING\n".into()
        }
        DbEngineKind::Sqlite => {
            "-- Ctrl+Enter: execute current statement · Ctrl+Shift+Enter: execute all · Ctrl+Space: SQL autocomplete\nSELECT 'GLCode Database Ready' AS status, sqlite_version() AS sqlite_version;\n".into()
        }
    }
}

fn datasource_engine(app: &App, ds_id: &str) -> DbEngineKind {
    app.state
        .borrow()
        .db_datasources
        .iter()
        .find(|d| d.id == ds_id)
        .map(|d| d.engine)
        .unwrap_or(DbEngineKind::Sqlite)
}

fn datasource_label_with_engine(name: &str, engine: DbEngineKind) -> String {
    let eng = engine.display_name();
    if name
        .to_ascii_lowercase()
        .contains(&eng.to_ascii_lowercase())
    {
        name.to_string()
    } else {
        format!("{name} ({eng})")
    }
}

// ----------------------------------------------------------------------------------------
// Workspace Tabs Model (Console tabs + Table Data Editor tabs)
// ----------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResultViewMode {
    Grid,
    Output,
    Explain,
    Ddl,
}

#[derive(Clone)]
struct ConsoleTabData {
    ds_id: String,
    sql_text: String,
    last_result: Option<QueryResult>,
    output_log: String,
    explain_nodes: Vec<ExplainNode>,
    ddl_text: String,
    result_mode: ResultViewMode,
    row_filter: String,
    last_error: Option<String>,
}

#[derive(Clone)]
struct TableTabData {
    ds_id: String,
    schema_name: String,
    table_name: String,
    where_clause: String,
    limit: usize,
    session: Option<TableEditSession>,
    last_error: Option<String>,
}

#[derive(Clone)]
enum DbTabKind {
    Console(ConsoleTabData),
    Table(TableTabData),
}

/// Where a table load result goes once it arrives.
struct TableTarget {
    tab_id: u64,
    table_name: String,
    schema_name: String,
    engine: DbEngineKind,
    pk_cols: Vec<String>,
    /// Columns from the cached schema. Their names are used for a load that returns no rows:
    /// `mysql --xml` names fields only on rows, so an empty MySQL/MariaDB table would otherwise
    /// open with no columns to add a row into. Their types tell how binary and `BIT` columns were
    /// read (`MySqlCliAdapter::table_select_list`).
    columns: Vec<glcode_db::ColumnSchema>,
}

#[derive(Clone)]
struct DbWorkspaceTab {
    id: u64,
    title: String,
    kind: DbTabKind,
}

// ----------------------------------------------------------------------------------------
// DbPanel Widget & State
// ----------------------------------------------------------------------------------------

pub(crate) struct DbPanel {
    pub root: gtk::Paned,

    // Explorer (left)
    add_btn: gtk::Button,
    props_btn: gtk::Button,
    refresh_btn: gtk::Button,
    new_console_btn: gtk::Button,
    er_btn: gtk::Button,
    disconnect_btn: gtk::Button,
    remove_btn: gtk::Button,
    explorer_filter: gtk::SearchEntry,
    explorer_store: gtk::TreeStore,
    explorer_tree: gtk::TreeView,
    explorer_stack: gtk::Stack,
    explorer_empty: gtk::Label,

    // Workspace (right)
    tab_strip: gtk::Box,
    add_tab_btn: gtk::Button,
    work_stack: gtk::Stack,

    // Console view
    console_exec_btn: gtk::Button,
    console_exec_lbl: gtk::Label,
    console_exec_all_btn: gtk::Button,
    console_explain_btn: gtk::Button,
    console_ds_combo: gtk::ComboBoxText,
    console_complete_btn: gtk::Button,
    console_history_btn: gtk::Button,
    console_sample_btn: gtk::Button,
    /// Console tab whose text is currently in `sql_view`. While it stays the same, the buffer
    /// (which may hold typed-but-not-executed SQL) is the source of truth, not the model.
    displayed_console: Cell<Option<u64>>,
    sql_view: gtk::TextView,
    res_mode_grid: gtk::Button,
    res_mode_output: gtk::Button,
    res_mode_explain: gtk::Button,
    res_mode_ddl: gtk::Button,
    res_filter_entry: gtk::SearchEntry,
    res_export_btn: gtk::Button,
    res_status: gtk::Label,
    res_stack: gtk::Stack,
    res_grid_scroll: gtk::ScrolledWindow,
    res_output_view: gtk::TextView,
    res_explain_view: gtk::TextView,
    res_ddl_view: gtk::TextView,

    // Table Data Editor view
    tbl_reload_btn: gtk::Button,
    tbl_where_entry: gtk::Entry,
    tbl_limit_combo: gtk::ComboBoxText,
    tbl_add_row_btn: gtk::Button,
    tbl_del_row_btn: gtk::Button,
    tbl_submit_btn: gtk::Button,
    tbl_revert_btn: gtk::Button,
    tbl_preview_sql_btn: gtk::Button,
    tbl_export_btn: gtk::Button,
    tbl_pending_badge: gtk::Label,
    tbl_status: gtk::Label,
    tbl_grid_scroll: gtk::ScrolledWindow,
    tbl_selected_orig_row: Rc<Cell<Option<usize>>>,

    // Runtime state
    tabs: RefCell<Vec<DbWorkspaceTab>>,
    active_tab_id: Cell<u64>,
    next_tab_id: Cell<u64>,
    selected_ds_id: RefCell<Option<String>>,
    syncing_ui: Cell<bool>,
    highlighting_sql: Cell<bool>,
}

impl DbPanel {
    pub fn new() -> Self {
        let mk_icon_btn = || {
            let b = gtk::Button::new();
            add_class(&b, "glc-icon");
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            b
        };

        // ---- Left Explorer ----
        let exp_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        exp_box.set_size_request(240, -1);

        let exp_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        add_class(&exp_bar, "glc-db-toolbar");
        let add_btn = mk_icon_btn();
        let props_btn = mk_icon_btn();
        let refresh_btn = mk_icon_btn();
        let new_console_btn = mk_icon_btn();
        let er_btn = mk_icon_btn();
        let disconnect_btn = mk_icon_btn();
        let remove_btn = mk_icon_btn();
        exp_bar.pack_start(&add_btn, false, false, 0);
        exp_bar.pack_start(&props_btn, false, false, 0);
        exp_bar.pack_start(&refresh_btn, false, false, 0);
        exp_bar.pack_start(&new_console_btn, false, false, 0);
        exp_bar.pack_start(&er_btn, false, false, 0);
        exp_bar.pack_end(&remove_btn, false, false, 0);
        exp_bar.pack_end(&disconnect_btn, false, false, 0);

        let explorer_filter = gtk::SearchEntry::new();
        add_class(&explorer_filter, "glc-db-filter");
        explorer_filter.set_margin_start(6);
        explorer_filter.set_margin_end(6);
        explorer_filter.set_margin_top(4);
        explorer_filter.set_margin_bottom(4);

        let explorer_store = gtk::TreeStore::new(&[
            cairo::Surface::static_type(),
            String::static_type(),
            String::static_type(),
            String::static_type(),
            String::static_type(),
            String::static_type(),
        ]);
        let explorer_tree = gtk::TreeView::with_model(&explorer_store);
        explorer_tree.set_headers_visible(false);
        explorer_tree.set_show_expanders(true);
        explorer_tree.set_level_indentation(4);
        explorer_tree.set_activate_on_single_click(false);
        let ecol = gtk::TreeViewColumn::new();
        let eicon = gtk::CellRendererPixbuf::new();
        eicon.set_padding(2, 3);
        TreeViewColumnExt::pack_start(&ecol, &eicon, false);
        TreeViewColumnExt::add_attribute(&ecol, &eicon, "surface", ECOL_ICON as i32);
        let etext = gtk::CellRendererText::new();
        etext.set_padding(4, 3);
        etext.set_property("ellipsize", pango::EllipsizeMode::End);
        TreeViewColumnExt::pack_start(&ecol, &etext, true);
        TreeViewColumnExt::add_attribute(&ecol, &etext, "markup", ECOL_MARKUP as i32);
        explorer_tree.append_column(&ecol);

        let explorer_empty = gtk::Label::new(None);
        add_class(&explorer_empty, "glc-empty");
        explorer_empty.set_line_wrap(true);
        explorer_empty.set_justify(gtk::Justification::Center);
        explorer_empty.set_margin_top(28);
        explorer_empty.set_margin_start(14);
        explorer_empty.set_margin_end(14);

        let explorer_stack = gtk::Stack::new();
        explorer_stack.add_named(&scrolled(&explorer_tree), "tree");
        explorer_stack.add_named(&explorer_empty, "empty");

        exp_box.pack_start(&exp_bar, false, false, 0);
        exp_box.pack_start(&explorer_filter, false, false, 0);
        exp_box.pack_start(&explorer_stack, true, true, 0);

        // ---- Right Workspace ----
        let right_box = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&tab_bar, "glc-db-tabbar");
        let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let tab_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        tab_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        tab_scroll.add(&tab_strip);
        let add_tab_btn = mk_icon_btn();
        tab_bar.pack_start(&tab_scroll, true, true, 0);
        tab_bar.pack_end(&add_tab_btn, false, false, 0);

        // ---- Mode 1: SQL Console View ----
        let console_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let c_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&c_bar, "glc-db-toolbar");

        let console_exec_btn = gtk::Button::new();
        add_class(&console_exec_btn, "glc-accent");
        let console_exec_lbl = gtk::Label::new(Some("Execute"));
        console_exec_btn.add(&console_exec_lbl);

        let console_exec_all_btn = gtk::Button::with_label("▶▶");
        add_class(&console_exec_all_btn, "glc-outline");

        let console_explain_btn = gtk::Button::with_label("EXPLAIN");
        add_class(&console_explain_btn, "glc-outline");
        add_class(&console_explain_btn, "glc-small");

        let console_ds_combo = gtk::ComboBoxText::new();
        let console_complete_btn = gtk::Button::with_label("Ctrl+Space");
        add_class(&console_complete_btn, "glc-small");
        console_complete_btn.set_relief(gtk::ReliefStyle::None);

        let console_history_btn = mk_icon_btn();
        let console_sample_btn = gtk::Button::new();
        add_class(&console_sample_btn, "glc-outline");
        add_class(&console_sample_btn, "glc-small");

        c_bar.pack_start(&console_exec_btn, false, false, 0);
        c_bar.pack_start(&console_exec_all_btn, false, false, 0);
        c_bar.pack_start(&console_explain_btn, false, false, 0);
        c_bar.pack_start(&console_ds_combo, false, false, 4);
        c_bar.pack_start(&console_complete_btn, false, false, 0);
        c_bar.pack_end(&console_sample_btn, false, false, 0);
        c_bar.pack_end(&console_history_btn, false, false, 0);

        let sql_view = gtk::TextView::new();
        sql_view.set_monospace(true);
        sql_view.set_left_margin(10);
        sql_view.set_right_margin(10);
        sql_view.set_top_margin(6);
        sql_view.set_bottom_margin(6);
        sql_view.set_wrap_mode(gtk::WrapMode::WordChar);
        let sql_sw = scrolled(&sql_view);
        sql_sw.set_min_content_height(78);

        // Results pane under SQL console
        let res_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let res_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&res_bar, "glc-db-toolbar");
        let res_mode_grid = gtk::Button::with_label("Result");
        let res_mode_output = gtk::Button::with_label("Output");
        let res_mode_explain = gtk::Button::with_label("Explain Plan");
        let res_mode_ddl = gtk::Button::with_label("DDL");
        for b in [
            &res_mode_grid,
            &res_mode_output,
            &res_mode_explain,
            &res_mode_ddl,
        ] {
            add_class(b, "glc-bottom-tab");
            b.set_can_focus(false);
        }
        let res_filter_entry = gtk::SearchEntry::new();
        add_class(&res_filter_entry, "glc-db-filter");
        res_filter_entry.set_width_chars(18);
        let res_export_btn = gtk::Button::with_label("Export ▾");
        add_class(&res_export_btn, "glc-outline");
        add_class(&res_export_btn, "glc-small");
        let res_status = gtk::Label::new(None);
        add_class(&res_status, "glc-muted");
        add_class(&res_status, "glc-small");
        res_status.set_ellipsize(pango::EllipsizeMode::End);

        res_bar.pack_start(&res_mode_grid, false, false, 0);
        res_bar.pack_start(&res_mode_output, false, false, 0);
        res_bar.pack_start(&res_mode_explain, false, false, 0);
        res_bar.pack_start(&res_mode_ddl, false, false, 0);
        res_bar.pack_start(&res_status, true, true, 8);
        res_bar.pack_end(&res_export_btn, false, false, 0);
        res_bar.pack_end(&res_filter_entry, false, false, 0);

        let res_grid_scroll =
            gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        res_grid_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);

        let mk_ro_text = || {
            let tv = gtk::TextView::new();
            tv.set_editable(false);
            tv.set_monospace(true);
            tv.set_left_margin(10);
            tv.set_top_margin(8);
            tv.set_wrap_mode(gtk::WrapMode::WordChar);
            tv
        };
        let res_output_view = mk_ro_text();
        let res_explain_view = mk_ro_text();
        let res_ddl_view = mk_ro_text();

        let res_stack = gtk::Stack::new();
        res_stack.add_named(&res_grid_scroll, "grid");
        res_stack.add_named(&scrolled(&res_output_view), "output");
        res_stack.add_named(&scrolled(&res_explain_view), "explain");
        res_stack.add_named(&scrolled(&res_ddl_view), "ddl");

        res_box.pack_start(&res_bar, false, false, 0);
        res_box.pack_start(&res_stack, true, true, 0);

        let console_paned = gtk::Paned::new(gtk::Orientation::Vertical);
        console_paned.pack1(&sql_sw, false, false);
        console_paned.pack2(&res_box, true, false);
        console_paned.set_position(115);

        console_box.pack_start(&c_bar, false, false, 0);
        console_box.pack_start(&console_paned, true, true, 0);

        // ---- Mode 2: Table Data Editor View ----
        let table_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let t_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&t_bar, "glc-db-toolbar");

        let tbl_reload_btn = mk_icon_btn();
        let tbl_add_row_btn = mk_icon_btn();
        let tbl_del_row_btn = mk_icon_btn();
        let tbl_submit_btn = gtk::Button::with_label("✓ Submit");
        add_class(&tbl_submit_btn, "glc-accent");
        add_class(&tbl_submit_btn, "glc-small");
        let tbl_revert_btn = mk_icon_btn();
        let tbl_preview_sql_btn = gtk::Button::with_label("SQL");
        add_class(&tbl_preview_sql_btn, "glc-outline");
        add_class(&tbl_preview_sql_btn, "glc-small");

        let tbl_where_entry = gtk::Entry::new();
        add_class(&tbl_where_entry, "glc-db-filter");
        add_class(&tbl_where_entry, "glc-mono");
        tbl_where_entry.set_hexpand(true);

        let tbl_limit_combo = gtk::ComboBoxText::new();
        for lim in ["100", "500", "1000", "5000"] {
            tbl_limit_combo.append(Some(lim), lim);
        }
        tbl_limit_combo.set_active_id(Some("500"));

        let tbl_export_btn = gtk::Button::with_label("Export ▾");
        add_class(&tbl_export_btn, "glc-outline");
        add_class(&tbl_export_btn, "glc-small");

        let tbl_pending_badge = gtk::Label::new(None);
        add_class(&tbl_pending_badge, "glc-pill");
        add_class(&tbl_pending_badge, "glc-warning");
        tbl_pending_badge.set_no_show_all(true);

        let tbl_status = gtk::Label::new(None);
        add_class(&tbl_status, "glc-muted");
        add_class(&tbl_status, "glc-small");
        tbl_status.set_margin_start(8);
        tbl_status.set_margin_end(8);
        tbl_status.set_halign(gtk::Align::Start);

        t_bar.pack_start(&tbl_reload_btn, false, false, 0);
        t_bar.pack_start(&tbl_add_row_btn, false, false, 0);
        t_bar.pack_start(&tbl_del_row_btn, false, false, 0);
        t_bar.pack_start(&tbl_submit_btn, false, false, 2);
        t_bar.pack_start(&tbl_revert_btn, false, false, 0);
        t_bar.pack_start(&tbl_preview_sql_btn, false, false, 0);
        t_bar.pack_start(&tbl_pending_badge, false, false, 4);
        t_bar.pack_start(&tbl_where_entry, true, true, 4);
        t_bar.pack_start(&tbl_limit_combo, false, false, 0);
        t_bar.pack_end(&tbl_export_btn, false, false, 0);

        let tbl_grid_scroll =
            gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        tbl_grid_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);

        table_box.pack_start(&t_bar, false, false, 0);
        table_box.pack_start(&tbl_grid_scroll, true, true, 0);
        table_box.pack_start(&tbl_status, false, false, 3);

        let work_stack = gtk::Stack::new();
        work_stack.add_named(&console_box, "console");
        work_stack.add_named(&table_box, "table");

        right_box.pack_start(&tab_bar, false, false, 0);
        right_box.pack_start(&work_stack, true, true, 0);

        let root = gtk::Paned::new(gtk::Orientation::Horizontal);
        root.pack1(&exp_box, false, false);
        root.pack2(&right_box, true, false);
        root.set_position(275);

        let default_tab = DbWorkspaceTab {
            id: 1,
            title: "console_1".into(),
            kind: DbTabKind::Console(ConsoleTabData {
                ds_id: "scratch-sqlite".into(),
                sql_text: "-- Ctrl+Enter: execute current statement · Ctrl+Shift+Enter: execute all · Ctrl+Space: SQL autocomplete\nSELECT 'GLCode Database Ready' AS status, sqlite_version() AS sqlite_version;\n".into(),
                last_result: None,
                output_log: String::new(),
                explain_nodes: Vec::new(),
                ddl_text: String::new(),
                result_mode: ResultViewMode::Grid,
                row_filter: String::new(),
                last_error: None,
            }),
        };

        Self {
            root,
            add_btn,
            props_btn,
            refresh_btn,
            new_console_btn,
            er_btn,
            disconnect_btn,
            remove_btn,
            explorer_filter,
            explorer_store,
            explorer_tree,
            explorer_stack,
            explorer_empty,
            tab_strip,
            add_tab_btn,
            work_stack,
            console_exec_btn,
            console_exec_lbl,
            console_exec_all_btn,
            console_explain_btn,
            console_ds_combo,
            console_complete_btn,
            console_history_btn,
            console_sample_btn,
            displayed_console: Cell::new(None),
            sql_view,
            res_mode_grid,
            res_mode_output,
            res_mode_explain,
            res_mode_ddl,
            res_filter_entry,
            res_export_btn,
            res_status,
            res_stack,
            res_grid_scroll,
            res_output_view,
            res_explain_view,
            res_ddl_view,
            tbl_reload_btn,
            tbl_where_entry,
            tbl_limit_combo,
            tbl_add_row_btn,
            tbl_del_row_btn,
            tbl_submit_btn,
            tbl_revert_btn,
            tbl_preview_sql_btn,
            tbl_export_btn,
            tbl_pending_badge,
            tbl_status,
            tbl_grid_scroll,
            tbl_selected_orig_row: Rc::new(Cell::new(None)),
            tabs: RefCell::new(vec![default_tab]),
            active_tab_id: Cell::new(1),
            next_tab_id: Cell::new(2),
            selected_ds_id: RefCell::new(None),
            syncing_ui: Cell::new(false),
            highlighting_sql: Cell::new(false),
        }
    }

    pub fn reset_for_workspace(&self) {
        *self.selected_ds_id.borrow_mut() = None;
        self.explorer_store.clear();
        let default_tab = DbWorkspaceTab {
            id: 1,
            title: "console_1".into(),
            kind: DbTabKind::Console(ConsoleTabData {
                ds_id: "scratch-sqlite".into(),
                sql_text: "-- Ctrl+Enter: execute current statement · Ctrl+Shift+Enter: execute all · Ctrl+Space: SQL autocomplete\nSELECT 'GLCode Database Ready' AS status, sqlite_version() AS sqlite_version;\n".into(),
                last_result: None,
                output_log: String::new(),
                explain_nodes: Vec::new(),
                ddl_text: String::new(),
                result_mode: ResultViewMode::Grid,
                row_filter: String::new(),
                last_error: None,
            }),
        };
        *self.tabs.borrow_mut() = vec![default_tab];
        self.active_tab_id.set(1);
        self.next_tab_id.set(2);
    }

    pub fn apply_labels(&self, app: &App) {
        let (l10n, accent, muted, success, err) = {
            let wb = app.state.borrow();
            (
                wb.l10n.clone(),
                wb.theme.ui.accent.clone(),
                wb.theme.ui.text_muted.clone(),
                wb.theme.ui.success.clone(),
                wb.theme.ui.error.clone(),
            )
        };
        let scale = self.root.scale_factor();

        let set_btn_icon = |btn: &gtk::Button, icon: IconId, color: &str, tip: &str| {
            btn.set_image(Some(&icon_image(icon, color, 15, scale)));
            btn.set_always_show_image(true);
            btn.set_tooltip_text(Some(tip));
        };
        set_btn_icon(
            &self.add_btn,
            IconId::Plus,
            &accent,
            &l10n.t("db-new-datasource"),
        );
        set_btn_icon(
            &self.props_btn,
            IconId::Sliders,
            &muted,
            &l10n.t("db-properties"),
        );
        set_btn_icon(
            &self.refresh_btn,
            IconId::Refresh,
            &muted,
            &l10n.t("db-refresh"),
        );
        set_btn_icon(
            &self.new_console_btn,
            IconId::Terminal,
            &accent,
            &l10n.t("db-new-console"),
        );
        set_btn_icon(&self.er_btn, IconId::Diagram, &muted, &l10n.t("db-show-er"));
        set_btn_icon(
            &self.disconnect_btn,
            IconId::Plug,
            &muted,
            &l10n.t("db-disconnect"),
        );
        set_btn_icon(
            &self.remove_btn,
            IconId::Minus,
            &err,
            &l10n.t("db-remove-ds"),
        );
        set_btn_icon(
            &self.add_tab_btn,
            IconId::Plus,
            &muted,
            &l10n.t("db-new-console"),
        );
        set_btn_icon(
            &self.console_history_btn,
            IconId::History,
            &muted,
            &l10n.t("db-history"),
        );

        set_btn_icon(
            &self.tbl_reload_btn,
            IconId::Refresh,
            &muted,
            &l10n.t("ui-refresh"),
        );
        set_btn_icon(
            &self.tbl_add_row_btn,
            IconId::Plus,
            &success,
            &l10n.t("db-add-row"),
        );
        set_btn_icon(
            &self.tbl_del_row_btn,
            IconId::Trash,
            &err,
            &l10n.t("db-delete-row"),
        );
        set_btn_icon(
            &self.tbl_revert_btn,
            IconId::Undo,
            &muted,
            &l10n.t("db-revert-changes"),
        );

        self.explorer_filter
            .set_placeholder_text(Some(&l10n.t("db-filter-explorer")));
        self.explorer_empty.set_text(&l10n.t("db-explorer-empty"));

        self.console_exec_lbl
            .set_text(&format!("▶ {}", l10n.t("ui-execute")));
        self.console_exec_btn
            .set_tooltip_text(Some(&format!("{} (Ctrl+Enter)", l10n.t("db-exec-stmt"))));
        self.console_exec_all_btn.set_tooltip_text(Some(&format!(
            "{} (Ctrl+Shift+Enter)",
            l10n.t("db-exec-all")
        )));
        self.console_explain_btn
            .set_tooltip_text(Some(&l10n.t("db-explain")));
        self.console_complete_btn
            .set_tooltip_text(Some(&l10n.t("db-autocomplete")));
        self.console_sample_btn.set_label(&l10n.t("db-load-sample"));

        self.res_mode_grid.set_label(&l10n.t("db-result-grid"));
        self.res_mode_output.set_label(&l10n.t("db-result-output"));
        self.res_mode_explain
            .set_label(&l10n.t("db-result-explain"));
        self.res_mode_ddl.set_label(&l10n.t("db-result-ddl"));
        self.res_filter_entry
            .set_placeholder_text(Some(&l10n.t("db-filter-rows")));
        self.res_export_btn
            .set_label(&format!("{} ▾", l10n.t("db-export")));

        self.tbl_submit_btn
            .set_label(&format!("✓ {}", l10n.t("db-submit-changes")));
        self.tbl_preview_sql_btn
            .set_tooltip_text(Some(&l10n.t("db-preview-sql")));
        self.tbl_where_entry
            .set_placeholder_text(Some(&l10n.t("db-where-placeholder")));
        self.tbl_export_btn
            .set_label(&format!("{} ▾", l10n.t("db-export")));
    }

    pub fn refresh(self: &DbPanel, app: &Rc<App>) {
        self.apply_labels(app);
        self.refresh_explorer(app);
        self.refresh_ds_combo(app);
        self.refresh_workspace_tabs(app);
        self.refresh_active_workspace_view(app);
    }

    fn effective_selected_ds(&self, app: &App) -> Option<String> {
        if let Some(id) = self.selected_ds_id.borrow().clone() {
            if app.state.borrow().db_datasources.iter().any(|d| d.id == id) {
                return Some(id);
            }
        }
        let wb = app.state.borrow();
        if !wb.active_db_id.is_empty() && wb.db_datasources.iter().any(|d| d.id == wb.active_db_id)
        {
            return Some(wb.active_db_id.clone());
        }
        wb.db_datasources.first().map(|d| d.id.clone())
    }

    // ---- Database Explorer Tree ----

    fn refresh_explorer(&self, app: &App) {
        let filter = self.explorer_filter.text().trim().to_ascii_lowercase();
        let (datasources, connected_set, schemas, l10n, accent, success, warn, info, muted) = {
            let wb = app.state.borrow();
            let ds = wb.db_datasources.clone();
            let mut conn = HashSet::new();
            let mut sch = Vec::new();
            for d in &ds {
                if wb.db_manager.is_connected(&d.id) {
                    conn.insert(d.id.clone());
                }
                sch.push((d.id.clone(), wb.db_manager.cached_schema(&d.id).cloned()));
            }
            (
                ds,
                conn,
                sch,
                wb.l10n.clone(),
                wb.theme.ui.accent.clone(),
                wb.theme.ui.success.clone(),
                wb.theme.ui.warning.clone(),
                wb.theme.ui.info.clone(),
                wb.theme.ui.text_muted.clone(),
            )
        };

        self.explorer_store.clear();
        if datasources.is_empty() {
            self.explorer_stack.set_visible_child_name("empty");
            return;
        }
        self.explorer_stack.set_visible_child_name("tree");

        let scale = self.explorer_tree.scale_factor();
        let db_ok_icon = icon_surface(IconId::Database, &success, 15, scale);
        let db_idle_icon = icon_surface(IconId::Database, &muted, 15, scale);
        let folder_icon = icon_surface(IconId::Folder, &muted, 14, scale);
        let table_icon = icon_surface(IconId::Table, &accent, 14, scale);
        let view_icon = icon_surface(IconId::Eye, &info, 14, scale);
        let pk_icon = icon_surface(IconId::Key, &warn, 13, scale);
        let col_icon = icon_surface(IconId::Columns, &muted, 13, scale);

        let tables_lbl = l10n.t("db-tables");
        let views_lbl = l10n.t("db-views");
        let keys_lbl = l10n.t("db-keys");
        let idx_lbl = l10n.t("db-indexes");

        for ds in &datasources {
            let is_conn = connected_set.contains(&ds.id);
            let dot = if is_conn {
                format!("<span foreground='{success}'>●</span> ")
            } else {
                String::new()
            };
            let eng = ds.engine.display_name();
            let ds_markup = if ds
                .name
                .to_ascii_lowercase()
                .contains(&eng.to_ascii_lowercase())
            {
                format!("{dot}<b>{}</b>", esc(&ds.name))
            } else {
                format!(
                    "{dot}<b>{}</b>  <span foreground='{muted}' size='small'>{}</span>",
                    esc(&ds.name),
                    esc(eng)
                )
            };
            let ds_iter = self.explorer_store.insert_with_values(
                None,
                None,
                &[
                    (ECOL_ICON, if is_conn { &db_ok_icon } else { &db_idle_icon }),
                    (ECOL_MARKUP, &ds_markup),
                    (ECOL_KIND, &"ds"),
                    (ECOL_DS_ID, &ds.id),
                    (ECOL_OBJ_NAME, &ds.name),
                    (ECOL_SCHEMA, &""),
                ],
            );

            let schema_opt = schemas
                .iter()
                .find(|(id, _)| id == &ds.id)
                .and_then(|(_, s)| s.as_ref());

            if let Some(tree) = schema_opt {
                let schema_names: Vec<String> = if tree.schemas.is_empty() {
                    vec!["main".into()]
                } else {
                    tree.schemas.clone()
                };

                for sname in &schema_names {
                    let s_tables: Vec<_> = tree
                        .tables
                        .iter()
                        .filter(|t| t.schema == *sname || schema_names.len() == 1)
                        .filter(|t| {
                            filter.is_empty()
                                || t.name.to_ascii_lowercase().contains(&filter)
                                || t.columns
                                    .iter()
                                    .any(|c| c.name.to_ascii_lowercase().contains(&filter))
                        })
                        .collect();
                    let s_views: Vec<_> = tree
                        .views
                        .iter()
                        .filter(|v| v.schema == *sname || schema_names.len() == 1)
                        .filter(|v| {
                            filter.is_empty() || v.name.to_ascii_lowercase().contains(&filter)
                        })
                        .collect();

                    let s_markup = format!(
                        "{}  <span foreground='{muted}' size='small'>({} · {})</span>",
                        esc(sname),
                        s_tables.len(),
                        s_views.len()
                    );
                    let s_iter = self.explorer_store.insert_with_values(
                        Some(&ds_iter),
                        None,
                        &[
                            (ECOL_ICON, &folder_icon),
                            (ECOL_MARKUP, &s_markup),
                            (ECOL_KIND, &"schema"),
                            (ECOL_DS_ID, &ds.id),
                            (ECOL_OBJ_NAME, sname),
                            (ECOL_SCHEMA, sname),
                        ],
                    );

                    // Tables folder
                    let tf_markup = format!(
                        "{tables_lbl} <span foreground='{muted}' size='small'>({})</span>",
                        s_tables.len()
                    );
                    let tf_iter = self.explorer_store.insert_with_values(
                        Some(&s_iter),
                        None,
                        &[
                            (ECOL_ICON, &folder_icon),
                            (ECOL_MARKUP, &tf_markup),
                            (ECOL_KIND, &"folder"),
                            (ECOL_DS_ID, &ds.id),
                            (ECOL_OBJ_NAME, &tables_lbl),
                            (ECOL_SCHEMA, sname),
                        ],
                    );

                    for tbl in s_tables {
                        let t_markup = format!(
                            "{}  <span foreground='{muted}' size='small'>({} cols)</span>",
                            esc(&tbl.name),
                            tbl.columns.len()
                        );
                        let t_iter = self.explorer_store.insert_with_values(
                            Some(&tf_iter),
                            None,
                            &[
                                (ECOL_ICON, &table_icon),
                                (ECOL_MARKUP, &t_markup),
                                (ECOL_KIND, &"table"),
                                (ECOL_DS_ID, &ds.id),
                                (ECOL_OBJ_NAME, &tbl.name),
                                (ECOL_SCHEMA, &tbl.schema),
                            ],
                        );

                        for col in &tbl.columns {
                            let badge = if col.is_primary_key {
                                format!("<span foreground='{warn}' weight='bold'>PK</span> ")
                            } else {
                                String::new()
                            };
                            let nn = if col.nullable { "" } else { " NOT NULL" };
                            let c_markup = format!(
                                "{badge}{}  <span foreground='{muted}' size='small'>{}{nn}</span>",
                                esc(&col.name),
                                esc(&col.data_type)
                            );
                            self.explorer_store.insert_with_values(
                                Some(&t_iter),
                                None,
                                &[
                                    (
                                        ECOL_ICON,
                                        if col.is_primary_key {
                                            &pk_icon
                                        } else {
                                            &col_icon
                                        },
                                    ),
                                    (ECOL_MARKUP, &c_markup),
                                    (ECOL_KIND, &"col"),
                                    (ECOL_DS_ID, &ds.id),
                                    (ECOL_OBJ_NAME, &col.name),
                                    (ECOL_SCHEMA, &tbl.name),
                                ],
                            );
                        }

                        if !tbl.foreign_keys.is_empty() {
                            let fk_markup = format!(
                                "{keys_lbl} <span foreground='{muted}' size='small'>({})</span>",
                                tbl.foreign_keys.len()
                            );
                            let fk_folder = self.explorer_store.insert_with_values(
                                Some(&t_iter),
                                None,
                                &[
                                    (ECOL_ICON, &pk_icon),
                                    (ECOL_MARKUP, &fk_markup),
                                    (ECOL_KIND, &"folder"),
                                    (ECOL_DS_ID, &ds.id),
                                    (ECOL_OBJ_NAME, &keys_lbl),
                                    (ECOL_SCHEMA, &tbl.name),
                                ],
                            );
                            for fk in &tbl.foreign_keys {
                                let label = format!(
                                    "{} → {}.{}",
                                    fk.from_columns.join(","),
                                    fk.to_table,
                                    fk.to_columns.join(",")
                                );
                                self.explorer_store.insert_with_values(
                                    Some(&fk_folder),
                                    None,
                                    &[
                                        (ECOL_ICON, &pk_icon),
                                        (ECOL_MARKUP, &esc(&label)),
                                        (ECOL_KIND, &"fk"),
                                        (ECOL_DS_ID, &ds.id),
                                        (ECOL_OBJ_NAME, &label),
                                        (ECOL_SCHEMA, &tbl.name),
                                    ],
                                );
                            }
                        }

                        if !tbl.indexes.is_empty() {
                            let ix_markup = format!(
                                "{idx_lbl} <span foreground='{muted}' size='small'>({})</span>",
                                tbl.indexes.len()
                            );
                            let ix_folder = self.explorer_store.insert_with_values(
                                Some(&t_iter),
                                None,
                                &[
                                    (ECOL_ICON, &folder_icon),
                                    (ECOL_MARKUP, &ix_markup),
                                    (ECOL_KIND, &"folder"),
                                    (ECOL_DS_ID, &ds.id),
                                    (ECOL_OBJ_NAME, &idx_lbl),
                                    (ECOL_SCHEMA, &tbl.name),
                                ],
                            );
                            for idx in &tbl.indexes {
                                let u = if idx.unique { "UNIQUE " } else { "" };
                                let label = format!("{u}{} ({})", idx.name, idx.columns.join(", "));
                                self.explorer_store.insert_with_values(
                                    Some(&ix_folder),
                                    None,
                                    &[
                                        (ECOL_ICON, &col_icon),
                                        (ECOL_MARKUP, &esc(&label)),
                                        (ECOL_KIND, &"idx"),
                                        (ECOL_DS_ID, &ds.id),
                                        (ECOL_OBJ_NAME, &idx.name),
                                        (ECOL_SCHEMA, &tbl.name),
                                    ],
                                );
                            }
                        }
                    }

                    // Views folder
                    if !s_views.is_empty() {
                        let vf_markup = format!(
                            "{views_lbl} <span foreground='{muted}' size='small'>({})</span>",
                            s_views.len()
                        );
                        let vf_iter = self.explorer_store.insert_with_values(
                            Some(&s_iter),
                            None,
                            &[
                                (ECOL_ICON, &folder_icon),
                                (ECOL_MARKUP, &vf_markup),
                                (ECOL_KIND, &"folder"),
                                (ECOL_DS_ID, &ds.id),
                                (ECOL_OBJ_NAME, &views_lbl),
                                (ECOL_SCHEMA, sname),
                            ],
                        );
                        for v in s_views {
                            let v_iter = self.explorer_store.insert_with_values(
                                Some(&vf_iter),
                                None,
                                &[
                                    (ECOL_ICON, &view_icon),
                                    (ECOL_MARKUP, &esc(&v.name)),
                                    (ECOL_KIND, &"view"),
                                    (ECOL_DS_ID, &ds.id),
                                    (ECOL_OBJ_NAME, &v.name),
                                    (ECOL_SCHEMA, &v.schema),
                                ],
                            );
                            for col in &v.columns {
                                let c_markup = format!(
                                    "{}  <span foreground='{muted}' size='small'>{}</span>",
                                    esc(&col.name),
                                    esc(&col.data_type)
                                );
                                self.explorer_store.insert_with_values(
                                    Some(&v_iter),
                                    None,
                                    &[
                                        (ECOL_ICON, &col_icon),
                                        (ECOL_MARKUP, &c_markup),
                                        (ECOL_KIND, &"col"),
                                        (ECOL_DS_ID, &ds.id),
                                        (ECOL_OBJ_NAME, &col.name),
                                        (ECOL_SCHEMA, &v.name),
                                    ],
                                );
                            }
                        }
                    }

                    if let Some(p) = self.explorer_store.path(&ds_iter) {
                        self.explorer_tree.expand_row(&p, false);
                    }
                    if let Some(p) = self.explorer_store.path(&s_iter) {
                        self.explorer_tree.expand_row(&p, false);
                    }
                    if let Some(p) = self.explorer_store.path(&tf_iter) {
                        self.explorer_tree.expand_row(&p, false);
                    }
                }
            }
        }
    }

    fn refresh_ds_combo(&self, app: &App) {
        self.syncing_ui.set(true);
        self.console_ds_combo.remove_all();
        let datasources = app.state.borrow().db_datasources.clone();
        for ds in &datasources {
            self.console_ds_combo.append(
                Some(&ds.id),
                &datasource_label_with_engine(&ds.name, ds.engine),
            );
        }
        let active_ds = self.with_active_tab(|tab| match &tab.kind {
            DbTabKind::Console(c) => Some(c.ds_id.clone()),
            DbTabKind::Table(t) => Some(t.ds_id.clone()),
        });
        let target = active_ds
            .flatten()
            .or_else(|| self.effective_selected_ds(app));
        if let Some(id) = target {
            if !self.console_ds_combo.set_active_id(Some(&id)) && !datasources.is_empty() {
                self.console_ds_combo.set_active(Some(0));
            }
        }
        self.syncing_ui.set(false);
    }

    // ---- Multi-tab workspace bar ----

    fn with_active_tab<R>(&self, f: impl FnOnce(&DbWorkspaceTab) -> R) -> Option<R> {
        let tabs = self.tabs.borrow();
        let aid = self.active_tab_id.get();
        let tab = tabs.iter().find(|t| t.id == aid).or_else(|| tabs.first())?;
        Some(f(tab))
    }

    fn with_active_tab_mut<R>(&self, f: impl FnOnce(&mut DbWorkspaceTab) -> R) -> Option<R> {
        let mut tabs = self.tabs.borrow_mut();
        let aid = self.active_tab_id.get();
        let idx = tabs
            .iter()
            .position(|t| t.id == aid)
            .or_else(|| (!tabs.is_empty()).then_some(0))?;
        Some(f(&mut tabs[idx]))
    }

    /// Like [`Self::with_active_tab_mut`] for a specific tab: background results belong to the
    /// tab that started the work, even if the user switched tabs meanwhile.
    fn with_tab_mut<R>(&self, id: u64, f: impl FnOnce(&mut DbWorkspaceTab) -> R) -> Option<R> {
        let mut tabs = self.tabs.borrow_mut();
        tabs.iter_mut().find(|t| t.id == id).map(f)
    }

    fn save_active_sql_buffer(&self) {
        if self.syncing_ui.get() {
            return;
        }
        if let Some(buf) = self.sql_view.buffer() {
            let txt = buf
                .text(&buf.start_iter(), &buf.end_iter(), false)
                .map(|s| s.to_string())
                .unwrap_or_default();
            self.with_active_tab_mut(|tab| {
                if let DbTabKind::Console(ref mut c) = tab.kind {
                    c.sql_text = txt;
                }
            });
        }
    }

    fn refresh_workspace_tabs(&self, app: &Rc<App>) {
        for c in self.tab_strip.children() {
            self.tab_strip.remove(&c);
        }
        let scale = self.root.scale_factor();
        let (accent, muted) = {
            let wb = app.state.borrow();
            (wb.theme.ui.accent.clone(), wb.theme.ui.text_muted.clone())
        };
        let active_id = self.active_tab_id.get();
        let tabs_snap = self.tabs.borrow().clone();

        for tab in tabs_snap {
            let is_active = tab.id == active_id;
            let btn = gtk::Button::new();
            add_class(&btn, "glc-db-tab");
            set_class(&btn, "glc-active", is_active);
            btn.set_relief(gtk::ReliefStyle::None);
            btn.set_can_focus(false);

            let h = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            let icon = match &tab.kind {
                DbTabKind::Console(_) => IconId::Terminal,
                DbTabKind::Table(_) => IconId::Table,
            };
            h.pack_start(
                &icon_image(icon, if is_active { &accent } else { &muted }, 13, scale),
                false,
                false,
                0,
            );
            let lbl = gtk::Label::new(Some(&tab.title));
            h.pack_start(&lbl, false, false, 0);

            if self.tabs.borrow().len() > 1 {
                let close = gtk::Button::new();
                add_class(&close, "glc-tiny");
                close.set_relief(gtk::ReliefStyle::None);
                close.set_can_focus(false);
                close.add(&icon_image(IconId::Close, &muted, 10, scale));
                let app_c = Rc::clone(app);
                let tid = tab.id;
                close.connect_clicked(move |_| {
                    app_c.panels.db_panel.close_tab(&app_c, tid);
                });
                h.pack_start(&close, false, false, 0);
            }
            btn.add(&h);

            let app_c = Rc::clone(app);
            let tid = tab.id;
            btn.connect_clicked(move |_| {
                let db = &app_c.panels.db_panel;
                db.save_active_sql_buffer();
                db.active_tab_id.set(tid);
                db.refresh_workspace_tabs(&app_c);
                db.refresh_ds_combo(&app_c);
                db.refresh_active_workspace_view(&app_c);
            });
            self.tab_strip.pack_start(&btn, false, false, 0);
        }
        self.tab_strip.show_all();
    }

    fn close_tab(&self, app: &Rc<App>, tab_id: u64) {
        self.save_active_sql_buffer();
        {
            let mut tabs = self.tabs.borrow_mut();
            if tabs.len() <= 1 {
                return;
            }
            tabs.retain(|t| t.id != tab_id);
            if self.active_tab_id.get() == tab_id {
                if let Some(first) = tabs.first() {
                    self.active_tab_id.set(first.id);
                }
            }
        }
        self.refresh_workspace_tabs(app);
        self.refresh_ds_combo(app);
        self.refresh_active_workspace_view(app);
    }

    pub fn open_new_console(&self, app: &Rc<App>, ds_id: &str, initial_sql: Option<&str>) {
        self.save_active_sql_buffer();
        let id = self.next_tab_id.get();
        self.next_tab_id.set(id + 1);
        let (ds_name, engine) = app
            .state
            .borrow()
            .db_datasources
            .iter()
            .find(|d| d.id == ds_id)
            .map(|d| (d.name.clone(), d.engine))
            .unwrap_or_else(|| (ds_id.to_string(), DbEngineKind::Sqlite));
        let title = format!("console_{id} [{ds_name}]");
        let sql = match initial_sql {
            Some(s) => s.to_string(),
            None => default_console_sql(engine),
        };
        self.tabs.borrow_mut().push(DbWorkspaceTab {
            id,
            title,
            kind: DbTabKind::Console(ConsoleTabData {
                ds_id: ds_id.to_string(),
                sql_text: sql,
                last_result: None,
                output_log: String::new(),
                explain_nodes: Vec::new(),
                ddl_text: String::new(),
                result_mode: ResultViewMode::Grid,
                row_filter: String::new(),
                last_error: None,
            }),
        });
        self.active_tab_id.set(id);
        self.refresh_workspace_tabs(app);
        self.refresh_ds_combo(app);
        self.refresh_active_workspace_view(app);
        self.sql_view.grab_focus();
    }

    pub fn open_table_tab(&self, app: &Rc<App>, ds_id: &str, schema_name: &str, table_name: &str) {
        self.save_active_sql_buffer();
        // Reuse an existing tab only for the same (ds_id, schema, table).
        let existing_id = self.tabs.borrow().iter().find_map(|t| match &t.kind {
            DbTabKind::Table(td)
                if td.ds_id == ds_id
                    && td.schema_name == schema_name
                    && td.table_name == table_name =>
            {
                Some(t.id)
            }
            _ => None,
        });
        let tab_id = if let Some(id) = existing_id {
            id
        } else {
            let id = self.next_tab_id.get();
            self.next_tab_id.set(id + 1);
            self.tabs.borrow_mut().push(DbWorkspaceTab {
                id,
                title: table_name.to_string(),
                kind: DbTabKind::Table(TableTabData {
                    ds_id: ds_id.to_string(),
                    schema_name: schema_name.to_string(),
                    table_name: table_name.to_string(),
                    where_clause: String::new(),
                    limit: 500,
                    session: None,
                    last_error: None,
                }),
            });
            id
        };
        self.active_tab_id.set(tab_id);
        self.reload_active_table(app);
    }

    /// Reports a table-editor Submit; reloads the table if it is still the active tab.
    fn finish_submit(&self, app: &Rc<App>, tab_id: u64, res: Result<u64, String>) {
        match res {
            Ok(n) => {
                let msg = app
                    .state
                    .borrow()
                    .l10n
                    .t_args("db-committed", &[("count", &n.to_string())]);
                app.state.borrow_mut().status_message = msg;
                if self.active_tab_id.get() == tab_id {
                    self.reload_active_table(app);
                }
                app.refresh_status();
            }
            Err(_) => self.refresh_active_workspace_view(app),
        }
    }

    fn reload_active_table(&self, app: &Rc<App>) {
        let params = self.with_active_tab(|tab| match &tab.kind {
            DbTabKind::Table(td) => Some((
                td.ds_id.clone(),
                td.schema_name.clone(),
                td.table_name.clone(),
                td.where_clause.clone(),
                td.limit,
            )),
            _ => None,
        });
        let Some(Some((ds_id, schema_name, table_name, where_clause, limit))) = params else {
            return;
        };

        let engine = datasource_engine(app, &ds_id);
        let qualified = qualified_table_ident(engine, &schema_name, &table_name);
        let (pk_cols, columns) = app
            .state
            .borrow()
            .db_manager
            .cached_schema(&ds_id)
            .and_then(|s| s.find_table_in(&schema_name, &table_name))
            .map(|t| (t.primary_key_columns(), t.columns.clone()))
            .unwrap_or_default();
        let select_list = match engine {
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                glcode_db::MySqlCliAdapter::table_select_list(&columns)
            }
            _ => None,
        };
        let mut sql = format!(
            "SELECT {} FROM {qualified}",
            select_list.as_deref().unwrap_or("*")
        );
        if !where_clause.trim().is_empty() {
            // The filter is a raw SQL expression typed by the user, but it must stay a single
            // expression: `;` would run a second statement (bypassing read-only mode) and a
            // comment would swallow the LIMIT and load the whole table.
            if !glcode_db::is_single_sql_expression(where_clause.trim(), engine) {
                let msg = app.t("db-filter-invalid");
                self.with_active_tab_mut(|tab| {
                    if let DbTabKind::Table(ref mut td) = tab.kind {
                        td.last_error = Some(msg.clone());
                    }
                });
                app.state.borrow_mut().status_message = msg;
                app.refresh_status();
                self.refresh_active_workspace_view(app);
                return;
            }
            sql.push_str(&format!(" WHERE ({})", where_clause.trim()));
        }
        if limit > 0 {
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        sql.push(';');

        // The result belongs to this tab even if the user switches tabs while it loads.
        let tab_id = self.active_tab_id.get();
        let target = TableTarget {
            tab_id,
            table_name,
            schema_name,
            engine,
            pk_cols,
            columns,
        };
        let jobs = app
            .state
            .borrow()
            .db_manager
            .network_jobs(&ds_id, &sql, false);
        match jobs {
            Ok(Some(jobs)) => {
                super::bg::run(
                    app,
                    move || {
                        jobs.first()
                            .map(|j| (j.sql().to_string(), j.run()))
                            .unwrap_or_else(|| {
                                (
                                    String::new(),
                                    Err(glcode_db::DbError::InvalidSql("empty".into())),
                                )
                            })
                    },
                    move |app, (sql, res)| {
                        let res = {
                            let mut wb = app.state.borrow_mut();
                            let outcome = vec![(sql, res)];
                            wb.db_manager.finish_network_jobs(&ds_id, &outcome);
                            outcome.into_iter().next().map(|(_, r)| r).unwrap()
                        };
                        app.panels.db_panel.apply_table_result(app, target, res);
                    },
                );
            }
            Ok(None) => {
                let res = app
                    .state
                    .borrow_mut()
                    .db_manager
                    .execute_query(&ds_id, &sql);
                self.apply_table_result(app, target, res);
            }
            Err(e) => self.apply_table_result(app, target, Err(e)),
        }
    }

    fn apply_table_result(
        &self,
        app: &Rc<App>,
        target: TableTarget,
        res: glcode_db::DbResult<glcode_db::QueryResult>,
    ) {
        if let Some(tab) = self
            .tabs
            .borrow_mut()
            .iter_mut()
            .find(|t| t.id == target.tab_id)
        {
            if let DbTabKind::Table(ref mut td) = tab.kind {
                match res {
                    Ok(mut qr) => {
                        if qr.columns.is_empty() {
                            qr.columns = target.columns.iter().map(|c| c.name.clone()).collect();
                        }
                        if matches!(target.engine, DbEngineKind::MySql | DbEngineKind::MariaDb) {
                            glcode_db::MySqlCliAdapter::decode_table_result(
                                &mut qr,
                                &target.columns,
                            );
                        }
                        let mut sess =
                            TableEditSession::new(&target.table_name, target.pk_cols, qr)
                                .with_engine(target.engine);
                        if !target.schema_name.is_empty() && target.schema_name != "main" {
                            sess = sess.with_schema(&target.schema_name);
                        }
                        td.session = Some(sess);
                        td.last_error = None;
                    }
                    Err(e) => {
                        td.last_error = Some(e.to_string());
                    }
                }
            }
        }
        self.tbl_selected_orig_row.set(None);
        self.refresh_workspace_tabs(app);
        self.refresh_active_workspace_view(app);
    }

    // ---- Active Workspace View Refresh ----

    fn refresh_active_workspace_view(&self, app: &Rc<App>) {
        let Some(tab) = self.with_active_tab(|t| t.clone()) else {
            return;
        };
        match tab.kind {
            DbTabKind::Console(c) => {
                self.work_stack.set_visible_child_name("console");
                if self.displayed_console.get() == Some(tab.id) {
                    // Same console still shown: keep what the user typed (refreshes are
                    // triggered by unrelated file/git changes) and store it in the model.
                    self.save_active_sql_buffer();
                } else if let Some(buf) = self.sql_view.buffer() {
                    self.syncing_ui.set(true);
                    buf.set_text(&c.sql_text);
                    self.syncing_ui.set(false);
                }
                self.displayed_console.set(Some(tab.id));
                self.syncing_ui.set(true);
                self.console_ds_combo.set_active_id(Some(&c.ds_id));
                self.res_filter_entry.set_text(&c.row_filter);
                self.syncing_ui.set(false);
                self.apply_sql_highlighting(app);

                // "Load Sample Schema" only for SQLite datasources that have no tables yet (it
                // inserts demo rows into `users`/`products`/`orders`).
                let show_sample = {
                    let wb = app.state.borrow();
                    let is_sqlite = wb
                        .db_datasources
                        .iter()
                        .find(|d| d.id == c.ds_id)
                        .is_some_and(|d| d.engine == DbEngineKind::Sqlite);
                    let has_tables = wb
                        .db_manager
                        .cached_schema(&c.ds_id)
                        .is_some_and(|s| !s.tables.is_empty());
                    is_sqlite && !has_tables
                };
                self.console_sample_btn.set_visible(show_sample);

                self.render_console_results(app, &c);
            }
            DbTabKind::Table(td) => {
                self.work_stack.set_visible_child_name("table");
                self.syncing_ui.set(true);
                if self.tbl_where_entry.text().as_str() != td.where_clause {
                    self.tbl_where_entry.set_text(&td.where_clause);
                }
                self.tbl_limit_combo
                    .set_active_id(Some(&td.limit.to_string()));
                self.syncing_ui.set(false);
                self.render_table_editor(app, &td);
            }
        }
    }

    fn render_console_results(&self, app: &Rc<App>, c: &ConsoleTabData) {
        set_class(
            &self.res_mode_grid,
            "glc-active",
            c.result_mode == ResultViewMode::Grid,
        );
        set_class(
            &self.res_mode_output,
            "glc-active",
            c.result_mode == ResultViewMode::Output,
        );
        set_class(
            &self.res_mode_explain,
            "glc-active",
            c.result_mode == ResultViewMode::Explain,
        );
        set_class(
            &self.res_mode_ddl,
            "glc-active",
            c.result_mode == ResultViewMode::Ddl,
        );

        let page = match c.result_mode {
            ResultViewMode::Grid => "grid",
            ResultViewMode::Output => "output",
            ResultViewMode::Explain => "explain",
            ResultViewMode::Ddl => "ddl",
        };
        self.res_stack.set_visible_child_name(page);

        let (l10n, err_hex) = {
            let wb = app.state.borrow();
            (wb.l10n.clone(), wb.theme.ui.error.clone())
        };

        if let Some(ref err) = c.last_error {
            self.res_status
                .set_markup(&format!("<span foreground='{err_hex}'>{}</span>", esc(err)));
            self.res_status.set_tooltip_text(Some(err));
        } else if let Some(ref res) = c.last_result {
            self.res_status.set_tooltip_text(None);
            if res.columns.is_empty() {
                self.res_status.set_text(&l10n.t_args(
                    "db-affected-rows",
                    &[
                        ("count", &res.affected_rows.to_string()),
                        ("ms", &res.elapsed_ms.to_string()),
                    ],
                ));
            } else {
                self.res_status.set_text(&format!(
                    "{} {} · {} ms",
                    res.rows.len(),
                    l10n.t("ui-rows"),
                    res.elapsed_ms
                ));
            }
        } else {
            self.res_status.set_tooltip_text(None);
            self.res_status.set_text(&l10n.t("ui-sql-hint"));
        }

        if let Some(buf) = self.res_output_view.buffer() {
            buf.set_text(&c.output_log);
        }
        if let Some(buf) = self.res_explain_view.buffer() {
            buf.set_text(&format_explain_tree(&c.explain_nodes, 0));
        }
        if let Some(buf) = self.res_ddl_view.buffer() {
            buf.set_text(&c.ddl_text);
        }

        // Rebuild result grid
        if let Some(child) = self.res_grid_scroll.child() {
            self.res_grid_scroll.remove(&child);
        }
        let Some(ref res) = c.last_result else {
            return;
        };
        if res.columns.is_empty() {
            let msg = gtk::Label::new(Some(&l10n.t_args(
                "db-affected-rows",
                &[
                    ("count", &res.affected_rows.to_string()),
                    ("ms", &res.elapsed_ms.to_string()),
                ],
            )));
            add_class(&msg, "glc-empty");
            msg.set_margin_top(24);
            self.res_grid_scroll.add(&msg);
            self.res_grid_scroll.show_all();
            return;
        }

        let needle = c.row_filter.trim().to_ascii_lowercase();
        let ncols = res.columns.len().clamp(1, 64);
        let types = vec![String::static_type(); ncols];
        let store = gtk::ListStore::new(&types);
        for row in res.rows.iter().take(2000) {
            if !needle.is_empty()
                && !row.iter().any(|cell| {
                    cell.to_display_string()
                        .to_ascii_lowercase()
                        .contains(&needle)
                })
            {
                continue;
            }
            let iter = store.append();
            for (i, cell) in row.iter().take(ncols).enumerate() {
                store.set_value(&iter, i as u32, &cell.to_display_string().to_value());
            }
        }
        let grid = gtk::TreeView::with_model(&store);
        add_class(&grid, "glc-grid");
        add_class(&grid, "glc-mono");
        grid.set_grid_lines(gtk::TreeViewGridLines::Both);
        for (i, name) in res.columns.iter().take(ncols).enumerate() {
            let col = gtk::TreeViewColumn::new();
            col.set_title(&name.replace('_', "__"));
            col.set_resizable(true);
            col.set_min_width(85);
            col.set_sort_column_id(i as i32);
            let cell = gtk::CellRendererText::new();
            cell.set_padding(8, 3);
            TreeViewColumnExt::pack_start(&col, &cell, true);
            TreeViewColumnExt::add_attribute(&col, &cell, "text", i as i32);
            grid.append_column(&col);
        }
        self.res_grid_scroll.add(&grid);
        self.res_grid_scroll.show_all();
    }

    /// Stages `value` for `column` of the loaded table-editor row `orig_row` and redraws the
    /// grid; a refused edit is shown in the status line.
    fn stage_table_cell(&self, app: &Rc<App>, orig_row: usize, column: &str, value: CellValue) {
        self.with_active_tab_mut(|tab| {
            if let DbTabKind::Table(ref mut td) = tab.kind {
                td.last_error = td
                    .session
                    .as_mut()
                    .and_then(|s| s.stage_cell_edit(orig_row, column, value).err())
                    .map(|e| e.to_string());
            }
        });
        self.refresh_active_workspace_view(app);
    }

    fn render_table_editor(&self, app: &Rc<App>, td: &TableTabData) {
        if let Some(child) = self.tbl_grid_scroll.child() {
            self.tbl_grid_scroll.remove(&child);
        }
        let (l10n, err_hex, muted_hex) = {
            let wb = app.state.borrow();
            (
                wb.l10n.clone(),
                wb.theme.ui.error.clone(),
                wb.theme.ui.text_muted.clone(),
            )
        };

        if let Some(ref err) = td.last_error {
            self.tbl_status
                .set_markup(&format!("<span foreground='{err_hex}'>{}</span>", esc(err)));
            self.tbl_status.set_tooltip_text(Some(err));
        } else {
            self.tbl_status.set_tooltip_text(None);
        }

        let Some(ref sess) = td.session else {
            self.tbl_pending_badge.hide();
            self.tbl_submit_btn.set_sensitive(false);
            self.tbl_revert_btn.set_sensitive(false);
            self.tbl_preview_sql_btn.set_sensitive(false);
            return;
        };

        let pending_count =
            sess.pending_edits.len() + sess.pending_inserts.len() + sess.pending_deletes.len();
        if pending_count > 0 {
            self.tbl_pending_badge.set_text(&l10n.t_args(
                "db-pending-changes",
                &[("count", &pending_count.to_string())],
            ));
            self.tbl_pending_badge.show();
        } else {
            self.tbl_pending_badge.hide();
        }
        self.tbl_submit_btn.set_sensitive(pending_count > 0);
        self.tbl_revert_btn.set_sensitive(pending_count > 0);
        self.tbl_preview_sql_btn.set_sensitive(pending_count > 0);

        let vis = sess.visible_rows();
        if td.last_error.is_none() {
            let pk_info = if sess.primary_key_columns.is_empty() {
                String::new()
            } else {
                format!(" · PK({})", sess.primary_key_columns.join(", "))
            };
            self.tbl_status.set_text(&format!(
                "{} {} (+{} new) · {} ms{pk_info}",
                vis.len(),
                l10n.t("ui-rows"),
                sess.pending_inserts.len(),
                sess.result.elapsed_ms
            ));
        }

        let ncols = sess.result.columns.len().clamp(1, 64);
        // Column 0..ncols = display strings; Column ncols = original row index (-1 for pending
        // inserts); Column ncols + 1 + i = whether cell i is SQL NULL. NULL is drawn dimmed and
        // italic, so it can be told from the text "NULL".
        let null_col = |ci: usize| (ncols + 1 + ci) as u32;
        let mut types = vec![String::static_type(); ncols];
        types.push(i32::static_type());
        types.extend(vec![bool::static_type(); ncols]);
        let store = gtk::ListStore::new(&types);

        // `None`: a new row's cell left to the column default, drawn like NULL as `DEFAULT`.
        let append_row = |row: &mut dyn Iterator<Item = Option<&CellValue>>, orig_idx: i32| {
            let iter = store.append();
            for (ci, cell) in row.take(ncols).enumerate() {
                let (text, dim) = match cell {
                    Some(cell) => (cell.to_display_string(), cell.is_null()),
                    None => ("DEFAULT".to_string(), true),
                };
                store.set_value(&iter, ci as u32, &text.to_value());
                store.set_value(&iter, null_col(ci), &dim.to_value());
            }
            store.set_value(&iter, ncols as u32, &orig_idx.to_value());
        };
        for (orig_idx, row) in &vis {
            append_row(&mut row.iter().map(Some), *orig_idx as i32);
        }
        for ins_row in &sess.pending_inserts {
            append_row(&mut ins_row.iter().map(Option::as_ref), -1);
        }

        let grid = gtk::TreeView::with_model(&store);
        add_class(&grid, "glc-grid");
        add_class(&grid, "glc-mono");
        grid.set_grid_lines(gtk::TreeViewGridLines::Both);

        // Track selected original row index for Delete Row action
        {
            let sel_slot = Rc::clone(&self.tbl_selected_orig_row);
            let store_c = store.clone();
            grid.selection().connect_changed(move |sel| {
                let idx = sel.selected().and_then(|(_, iter)| {
                    let v = store_c
                        .value(&iter, ncols as i32)
                        .get::<i32>()
                        .unwrap_or(-1);
                    (v >= 0).then_some(v as usize)
                });
                sel_slot.set(idx);
            });
        }

        for (ci, col_name) in sess.result.columns.iter().take(ncols).enumerate() {
            let col = gtk::TreeViewColumn::new();
            let mut title = col_name.replace('_', "__");
            if let Some(ref sp) = sess.sort {
                if sp.column.eq_ignore_ascii_case(col_name) {
                    title.push_str(match sp.direction {
                        SortDirection::Ascending => " ▲",
                        SortDirection::Descending => " ▼",
                    });
                }
            }
            col.set_title(&title);
            col.set_resizable(true);
            col.set_clickable(true);
            col.set_min_width(90);

            // Click column header to toggle ASC/DESC sort
            {
                let app_c = Rc::clone(app);
                let cname = col_name.clone();
                col.connect_clicked(move |_| {
                    let db = &app_c.panels.db_panel;
                    db.with_active_tab_mut(|tab| {
                        if let DbTabKind::Table(ref mut td) = tab.kind {
                            if let Some(ref mut s) = td.session {
                                let next_dir = match &s.sort {
                                    Some(sp)
                                        if sp.column.eq_ignore_ascii_case(&cname)
                                            && sp.direction == SortDirection::Ascending =>
                                    {
                                        SortDirection::Descending
                                    }
                                    _ => SortDirection::Ascending,
                                };
                                s.set_sort(&cname, next_dir);
                            }
                        }
                    });
                    db.refresh_active_workspace_view(&app_c);
                });
            }

            // Inline editable cell renderer!
            let cell = gtk::CellRendererText::new();
            cell.set_padding(8, 3);
            cell.set_property("editable", true);
            cell.set_property("foreground", &muted_hex);
            cell.set_property("style", pango::Style::Italic);
            // Typed text is stored as it is, and leaving an editor without changing its text
            // stages nothing. A NULL cell's editor starts empty, so opening and leaving it
            // keeps NULL, while typing `NULL` stores that text.
            let touched = Rc::new(Cell::new(false));
            {
                let store_c = store.clone();
                let touched = Rc::clone(&touched);
                let null_col = null_col(ci) as i32;
                cell.connect_editing_started(move |_, editable, path| {
                    touched.set(false);
                    let Some(entry) = editable.downcast_ref::<gtk::Entry>() else {
                        return;
                    };
                    let is_null = store_c.iter(&path).is_some_and(|iter| {
                        store_c
                            .value(&iter, null_col)
                            .get::<bool>()
                            .unwrap_or(false)
                    });
                    if is_null {
                        entry.set_text("");
                    }
                    let touched = Rc::clone(&touched);
                    entry.connect_changed(move |_| touched.set(true));
                });
            }
            {
                let app_c = Rc::clone(app);
                let store_c = store.clone();
                let cname = col_name.clone();
                cell.connect_edited(move |_, path, new_text| {
                    if !touched.get() {
                        return;
                    }
                    let Some(iter) = store_c.iter(&path) else {
                        return;
                    };
                    let orig = store_c
                        .value(&iter, ncols as i32)
                        .get::<i32>()
                        .unwrap_or(-1);
                    if orig < 0 {
                        return;
                    }
                    let db = &app_c.panels.db_panel;
                    let col_type = db
                        .with_active_tab(|tab| match &tab.kind {
                            DbTabKind::Table(td) => table_column_types(
                                &app_c,
                                &td.ds_id,
                                &td.schema_name,
                                &td.table_name,
                            )
                            .into_iter()
                            .find(|(n, _)| n == &cname)
                            .map(|(_, t)| t),
                            _ => None,
                        })
                        .flatten();
                    let val = glcode_db::editor::parse_cell_input(new_text, col_type.as_deref());
                    db.stage_table_cell(&app_c, orig as usize, &cname, val);
                });
            }

            TreeViewColumnExt::pack_start(&col, &cell, true);
            TreeViewColumnExt::add_attribute(&col, &cell, "text", ci as i32);
            TreeViewColumnExt::add_attribute(&col, &cell, "foreground-set", null_col(ci) as i32);
            TreeViewColumnExt::add_attribute(&col, &cell, "style-set", null_col(ci) as i32);
            grid.append_column(&col);
        }

        // Set to NULL, from a cell's context menu or with Ctrl+Alt+N on the cursor cell. Like
        // inline editing, it applies to loaded rows, not to rows staged for insertion.
        let col_names: Vec<String> = sess.result.columns.iter().take(ncols).cloned().collect();
        let store_c = store.clone();
        let target_cell = Rc::new(
            move |grid: &gtk::TreeView, path: &gtk::TreePath, column: &gtk::TreeViewColumn| {
                let ci = grid.columns().iter().position(|c| c == column)?;
                let iter = store_c.iter(path)?;
                let orig = store_c.value(&iter, ncols as i32).get::<i32>().ok()?;
                Some((usize::try_from(orig).ok()?, col_names.get(ci)?.clone()))
            },
        );
        {
            let app_c = Rc::clone(app);
            let target_cell = Rc::clone(&target_cell);
            let label = l10n.t("db-set-null");
            grid.connect_button_press_event(move |grid, ev| {
                // Clicks on the column headers arrive here too, in header coordinates that
                // `path_at_pos` would map onto a row; only the rows area is a cell.
                if ev.button() != 3
                    || ev.event_type() != gdk::EventType::ButtonPress
                    || ev.window() != grid.bin_window()
                {
                    return glib::Propagation::Proceed;
                }
                let (x, y) = ev.position();
                let Some((Some(path), Some(column), _, _)) = grid.path_at_pos(x as i32, y as i32)
                else {
                    return glib::Propagation::Proceed;
                };
                grid.set_cursor(&path, Some(&column), false);
                let Some((row, cname)) = target_cell(grid, &path, &column) else {
                    return glib::Propagation::Stop;
                };
                let menu = gtk::Menu::new();
                add_class(&menu, "glc-context-menu");
                menu.set_reserve_toggle_size(false);
                let item = gtk::MenuItem::new();
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 24);
                let lbl = gtk::Label::new(Some(&label));
                lbl.set_halign(gtk::Align::Start);
                h.pack_start(&lbl, true, true, 0);
                let sc = gtk::Label::new(Some(SET_NULL_SHORTCUT));
                add_class(&sc, "glc-muted");
                add_class(&sc, "glc-small");
                h.pack_end(&sc, false, false, 0);
                item.add(&h);
                let app_c = Rc::clone(&app_c);
                item.connect_activate(move |_| {
                    app_c
                        .panels
                        .db_panel
                        .stage_table_cell(&app_c, row, &cname, CellValue::Null);
                });
                menu.append(&item);
                menu.show_all();
                ACTIVE_DB_MENU.with(|s| *s.borrow_mut() = Some(menu.clone()));
                menu.popup_at_pointer(Some(ev));
                glib::Propagation::Stop
            });
        }
        {
            let app_c = Rc::clone(app);
            grid.connect_key_press_event(move |grid, ev| {
                if super::keymap_dialog::event_to_shortcut_string(ev).as_deref()
                    != Some(SET_NULL_SHORTCUT)
                {
                    return glib::Propagation::Proceed;
                }
                if let (Some(path), Some(column)) = grid.cursor() {
                    if let Some((row, cname)) = target_cell(grid, &path, &column) {
                        app_c.panels.db_panel.stage_table_cell(
                            &app_c,
                            row,
                            &cname,
                            CellValue::Null,
                        );
                    }
                }
                glib::Propagation::Stop
            });
        }

        self.tbl_grid_scroll.add(&grid);
        self.tbl_grid_scroll.show_all();
    }

    // ---- Execution Actions ----

    pub fn execute_console(&self, app: &Rc<App>, execute_all: bool) {
        self.save_active_sql_buffer();
        let (ds_id, sql_to_run) = {
            let Some(buf) = self.sql_view.buffer() else {
                return;
            };
            let full = buf
                .text(&buf.start_iter(), &buf.end_iter(), false)
                .map(|s| s.to_string())
                .unwrap_or_default();
            let ds_id = self
                .with_active_tab(|tab| match &tab.kind {
                    DbTabKind::Console(c) => Some(c.ds_id.clone()),
                    _ => None,
                })
                .flatten()
                .or_else(|| self.effective_selected_ds(app))
                .unwrap_or_else(|| "scratch-sqlite".into());
            let engine = datasource_engine(app, &ds_id);

            let chosen = if let Some((s, e)) = buf.selection_bounds() {
                let sel = buf
                    .text(&s, &e, false)
                    .map(|t| t.to_string())
                    .unwrap_or_default();
                if !sel.trim().is_empty() {
                    sel
                } else {
                    full.clone()
                }
            } else if execute_all {
                full.clone()
            } else {
                let cursor_chars = buf.cursor_position().max(0) as usize;
                let cursor_byte = full
                    .char_indices()
                    .nth(cursor_chars)
                    .map(|(b, _)| b)
                    .unwrap_or(full.len());
                statement_at_offset_for(&full, cursor_byte, engine)
                    .map(|sp| sp.sql)
                    .unwrap_or(full)
            };
            (ds_id, chosen)
        };

        if sql_to_run.trim().is_empty() {
            return;
        }

        // Network engines run their CLI client off the UI thread (an unreachable host used
        // to freeze the IDE); embedded SQLite stays inline.
        let jobs = app
            .state
            .borrow()
            .db_manager
            .network_jobs(&ds_id, &sql_to_run, execute_all);
        let res = match jobs {
            Ok(Some(jobs)) => {
                self.with_active_tab_mut(|tab| {
                    if let DbTabKind::Console(ref mut c) = tab.kind {
                        c.output_log.push_str(&format!(
                            "> {}\n…\n",
                            sql_to_run.lines().next().unwrap_or("")
                        ));
                    }
                });
                self.refresh_active_workspace_view(app);
                let ds = ds_id.clone();
                let sql = sql_to_run.clone();
                super::bg::run(
                    app,
                    move || {
                        let mut out = Vec::with_capacity(jobs.len());
                        for job in &jobs {
                            let r = job.run();
                            let failed = r.is_err();
                            out.push((job.sql().to_string(), r));
                            if failed {
                                break;
                            }
                        }
                        out
                    },
                    move |app, results| {
                        let res = {
                            let mut wb = app.state.borrow_mut();
                            wb.db_manager.finish_network_jobs(&ds, &results);
                            let res: Result<Vec<QueryResult>, String> = results
                                .into_iter()
                                .map(|(_, r)| r.map_err(|e| e.to_string()))
                                .collect();
                            if let Ok(ref rs) = res {
                                wb.record_sql_results(&ds, rs);
                            }
                            res
                        };
                        app.panels
                            .db_panel
                            .apply_console_results(app, &ds, &sql, res);
                    },
                );
                return;
            }
            Ok(None) => {
                let mut wb = app.state.borrow_mut();
                if execute_all {
                    wb.execute_sql_script_on(&ds_id, &sql_to_run)
                } else {
                    wb.execute_sql_on(&ds_id, &sql_to_run).map(|r| vec![r])
                }
            }
            Err(e) => Err(e.to_string()),
        };
        self.apply_console_results(app, &ds_id, &sql_to_run, res);
    }

    fn apply_console_results(
        &self,
        app: &Rc<App>,
        ds_id: &str,
        sql_to_run: &str,
        res: Result<Vec<QueryResult>, String>,
    ) {
        let maybe_ddl = {
            let up = sql_to_run.to_ascii_uppercase();
            up.contains("CREATE ") || up.contains("DROP ") || up.contains("ALTER ")
        };
        let reintrospect = res.is_ok() && maybe_ddl;

        self.with_active_tab_mut(|tab| {
            if let DbTabKind::Console(ref mut c) = tab.kind {
                match res {
                    Ok(results) => {
                        c.last_error = None;
                        for r in &results {
                            c.output_log.push_str(&format!(
                                "> {}\nOK ({} rows, {} affected, {} ms)\n\n",
                                r.sql.lines().next().unwrap_or(""),
                                r.rows.len(),
                                r.affected_rows,
                                r.elapsed_ms
                            ));
                        }
                        if let Some(last) = results.into_iter().last() {
                            c.result_mode = if last.columns.is_empty() {
                                ResultViewMode::Output
                            } else {
                                ResultViewMode::Grid
                            };
                            c.last_result = Some(last);
                        }
                    }
                    Err(err) => {
                        c.last_error = Some(err.clone());
                        c.output_log.push_str(&format!("> ERROR: {err}\n\n"));
                        c.result_mode = ResultViewMode::Output;
                    }
                }
            }
        });

        // DDL (CREATE/DROP/ALTER) changes the schema: reload it, then the explorer.
        if reintrospect {
            introspect_async(app, ds_id, |app, _| {
                app.panels.db_panel.refresh_explorer(app);
            });
        } else {
            self.refresh_explorer(app);
        }
        self.refresh_active_workspace_view(app);
        app.refresh_status();
    }

    fn run_explain(&self, app: &Rc<App>) {
        self.save_active_sql_buffer();
        let (ds_id, stmt) = {
            let Some(buf) = self.sql_view.buffer() else {
                return;
            };
            let full = buf
                .text(&buf.start_iter(), &buf.end_iter(), false)
                .map(|s| s.to_string())
                .unwrap_or_default();
            let cursor_chars = buf.cursor_position().max(0) as usize;
            let cursor_byte = full
                .char_indices()
                .nth(cursor_chars)
                .map(|(b, _)| b)
                .unwrap_or(full.len());
            let ds_id = self
                .with_active_tab(|t| match &t.kind {
                    DbTabKind::Console(c) => Some(c.ds_id.clone()),
                    _ => None,
                })
                .flatten()
                .unwrap_or_else(|| "scratch-sqlite".into());
            let engine = datasource_engine(app, &ds_id);
            let stmt = statement_at_offset_for(&full, cursor_byte, engine)
                .map(|s| s.sql)
                .unwrap_or(full);
            (ds_id, stmt)
        };
        if stmt.trim().is_empty() {
            return;
        }
        let tab_id = self.active_tab_id.get();
        // Network engines run EXPLAIN off the UI thread; embedded SQLite stays inline.
        let det = app.state.borrow().db_manager.detach(&ds_id);
        match det {
            Ok(Some(det)) => {
                app.state.borrow_mut().status_message = app.t("db-explain-running");
                app.refresh_status();
                super::bg::run(
                    app,
                    move || det.explain(&stmt),
                    move |app, res| {
                        app.state.borrow_mut().status_message.clear();
                        app.panels.db_panel.apply_explain(app, tab_id, res);
                        app.refresh_status();
                    },
                );
            }
            Ok(None) => {
                let res = app
                    .state
                    .borrow_mut()
                    .db_manager
                    .explain_query(&ds_id, &stmt);
                self.apply_explain(app, tab_id, res);
            }
            Err(e) => self.apply_explain(app, tab_id, Err(e)),
        }
    }

    fn apply_explain(
        &self,
        app: &Rc<App>,
        tab_id: u64,
        res: glcode_db::DbResult<Vec<ExplainNode>>,
    ) {
        self.with_tab_mut(tab_id, |tab| {
            if let DbTabKind::Console(ref mut c) = tab.kind {
                match res {
                    Ok(nodes) => {
                        c.explain_nodes = nodes;
                        c.last_error = None;
                        c.result_mode = ResultViewMode::Explain;
                    }
                    Err(e) => {
                        c.last_error = Some(e.to_string());
                        c.result_mode = ResultViewMode::Output;
                    }
                }
            }
        });
        self.refresh_active_workspace_view(app);
    }

    fn introspect_datasource(&self, app: &Rc<App>, ds_id: &str) {
        introspect_async(app, ds_id, |app, res| {
            let msg = match res {
                Ok(tree) => app.state.borrow().l10n.t_args(
                    "db-introspect-done",
                    &[
                        ("name", &tree.database),
                        ("tables", &tree.tables.len().to_string()),
                        ("views", &tree.views.len().to_string()),
                    ],
                ),
                Err(err) => app
                    .state
                    .borrow()
                    .l10n
                    .t_args("db-error", &[("err", &err.to_string())]),
            };
            app.state.borrow_mut().status_message = msg;
            let db = &app.panels.db_panel;
            db.refresh_explorer(app);
            db.refresh_active_workspace_view(app);
            app.refresh_status();
        });
    }

    fn show_sql_completion_popover(&self, app: &Rc<App>) {
        let Some(buf) = self.sql_view.buffer() else {
            return;
        };
        let full = buf
            .text(&buf.start_iter(), &buf.end_iter(), false)
            .map(|s| s.to_string())
            .unwrap_or_default();
        let cursor_chars = buf.cursor_position().max(0) as usize;
        let cursor_byte = full
            .char_indices()
            .nth(cursor_chars)
            .map(|(b, _)| b)
            .unwrap_or(full.len());
        let ds_id = self
            .with_active_tab(|t| match &t.kind {
                DbTabKind::Console(c) => Some(c.ds_id.clone()),
                _ => None,
            })
            .flatten()
            .unwrap_or_else(|| "scratch-sqlite".into());

        let items = app
            .state
            .borrow()
            .db_manager
            .complete_sql(&ds_id, &full, cursor_byte);
        if items.is_empty() {
            return;
        }

        let pop = super::one_shot_popover(&self.sql_view);
        add_class(&pop, "glc-cs-pop");
        let list = gtk::ListBox::new();
        add_class(&list, "glc-cs-list");
        list.set_activate_on_single_click(true);

        // Compute prefix length before cursor to replace cleanly
        let before = &full[..cursor_byte];
        let prefix_chars = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .count();

        let (accent, success, warn, muted) = {
            let wb = app.state.borrow();
            (
                wb.theme.ui.accent.clone(),
                wb.theme.ui.success.clone(),
                wb.theme.ui.warning.clone(),
                wb.theme.ui.text_muted.clone(),
            )
        };

        for item in items.iter().take(25) {
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let (tag, col) = match item.kind {
                SqlCompletionKind::Table => ("T", accent.as_str()),
                SqlCompletionKind::View => ("V", accent.as_str()),
                SqlCompletionKind::Column => ("C", success.as_str()),
                SqlCompletionKind::Alias => ("A", warn.as_str()),
                SqlCompletionKind::Function => ("ƒ", warn.as_str()),
                SqlCompletionKind::Keyword => ("K", muted.as_str()),
            };
            let badge = gtk::Label::new(None);
            badge.set_markup(&format!(
                "<span foreground='{col}' weight='bold'>{tag}</span>"
            ));
            add_class(&badge, "glc-cs-badge");
            let lbl = gtk::Label::new(Some(&item.label));
            add_class(&lbl, "glc-mono");
            lbl.set_halign(gtk::Align::Start);
            h.pack_start(&badge, false, false, 0);
            h.pack_start(&lbl, true, true, 0);
            if let Some(ref det) = item.detail {
                let dl = gtk::Label::new(Some(det));
                add_class(&dl, "glc-muted");
                add_class(&dl, "glc-small");
                h.pack_end(&dl, false, false, 0);
            }
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&item.insert_text);
            row.add(&h);
            list.add(&row);
        }

        let sw = scrolled(&list);
        sw.set_min_content_width(340);
        sw.set_max_content_height(240);
        sw.set_propagate_natural_height(true);
        pop.add(&sw);
        pop.show_all();

        let sql_view = self.sql_view.clone();
        let pop_c = pop.clone();
        list.connect_row_activated(move |_, row| {
            let insert = row.widget_name().to_string();
            pop_c.popdown();
            if let Some(buf) = sql_view.buffer() {
                let cur_pos = buf.cursor_position();
                let start_pos = (cur_pos - prefix_chars as i32).max(0);
                let mut s_it = buf.iter_at_offset(start_pos);
                let mut e_it = buf.iter_at_offset(cur_pos);
                buf.delete(&mut s_it, &mut e_it);
                buf.insert(&mut s_it, &insert);
            }
            sql_view.grab_focus();
        });

        ACTIVE_DB_POPOVER.with(|s| *s.borrow_mut() = Some(pop.clone()));
        pop.popup();
    }

    fn show_history_popover(&self, app: &Rc<App>, anchor: &gtk::Button) {
        let (entries, l10n) = {
            let wb = app.state.borrow();
            (wb.db_manager.history().entries().to_vec(), wb.l10n.clone())
        };
        let pop = super::one_shot_popover(anchor);
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
        vbox.set_size_request(440, -1);

        let hdr = gtk::Label::new(Some(&l10n.t("db-history").to_uppercase()));
        add_class(&hdr, "glc-section-title");
        hdr.set_halign(gtk::Align::Start);
        hdr.set_margin_start(8);
        hdr.set_margin_top(4);
        vbox.pack_start(&hdr, false, false, 0);

        if entries.is_empty() {
            let empty = gtk::Label::new(Some(&l10n.t("db-no-history")));
            add_class(&empty, "glc-muted");
            empty.set_margin_top(16);
            empty.set_margin_bottom(16);
            vbox.pack_start(&empty, false, false, 0);
        } else {
            let list = gtk::ListBox::new();
            list.set_activate_on_single_click(true);
            for entry in entries.iter().rev().take(40) {
                let row_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
                row_box.set_margin_start(8);
                row_box.set_margin_end(8);
                row_box.set_margin_top(4);
                row_box.set_margin_bottom(4);
                let one_line: String = entry.sql.split_whitespace().collect::<Vec<_>>().join(" ");
                let sql_l = gtk::Label::new(Some(&one_line));
                add_class(&sql_l, "glc-mono");
                sql_l.set_halign(gtk::Align::Start);
                sql_l.set_ellipsize(pango::EllipsizeMode::End);
                sql_l.set_max_width_chars(56);
                let meta = gtk::Label::new(Some(&format!(
                    "{} · {} rows · {} ms{}",
                    entry.connection_id,
                    entry.row_count,
                    entry.elapsed_ms,
                    if entry.success { "" } else { " · ERROR" }
                )));
                add_class(&meta, "glc-muted");
                add_class(&meta, "glc-small");
                meta.set_halign(gtk::Align::Start);
                row_box.pack_start(&sql_l, false, false, 0);
                row_box.pack_start(&meta, false, false, 0);
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&entry.sql);
                row.add(&row_box);
                list.add(&row);
            }
            let app_c = Rc::clone(app);
            let pop_c = pop.clone();
            list.connect_row_activated(move |_, row| {
                let sql = row.widget_name().to_string();
                pop_c.popdown();
                if let Some(buf) = app_c.panels.db_panel.sql_view.buffer() {
                    buf.set_text(&sql);
                }
                app_c.panels.db_panel.sql_view.grab_focus();
            });
            let sw = scrolled(&list);
            sw.set_max_content_height(300);
            sw.set_propagate_natural_height(true);
            vbox.pack_start(&sw, true, true, 0);
        }

        vbox.show_all();
        pop.add(&vbox);
        ACTIVE_DB_POPOVER.with(|s| *s.borrow_mut() = Some(pop.clone()));
        pop.popup();
    }

    fn show_export_menu(
        &self,
        app: &Rc<App>,
        anchor: &gtk::Button,
        res: QueryResult,
        table_name: String,
        engine: DbEngineKind,
    ) {
        let l10n = app.state.borrow().l10n.clone();
        let menu = gtk::Menu::new();
        add_class(&menu, "glc-context-menu");
        menu.set_reserve_toggle_size(false);

        let add_item = |label: &str, f: Box<dyn Fn()>| {
            let item = gtk::MenuItem::with_label(label);
            item.connect_activate(move |_| f());
            menu.append(&item);
        };

        {
            let res_c = res.clone();
            let app_c = Rc::clone(app);
            add_item(
                &l10n.t("db-export-csv"),
                Box::new(move || {
                    export_to_file(&app_c, "export.csv", &export_csv(&res_c));
                }),
            );
        }
        {
            let res_c = res.clone();
            let app_c = Rc::clone(app);
            add_item(
                &l10n.t("db-export-json"),
                Box::new(move || {
                    if let Ok(json) = export_json(&res_c) {
                        export_to_file(&app_c, "export.json", &json);
                    }
                }),
            );
        }
        {
            let res_c = res.clone();
            let app_c = Rc::clone(app);
            let tname = table_name.clone();
            add_item(
                &l10n.t("db-export-sql"),
                Box::new(move || {
                    let sql = export_sql_inserts_for(&tname, &res_c, engine);
                    export_to_file(&app_c, &format!("{tname}.sql"), &sql);
                }),
            );
        }
        menu.append(&gtk::SeparatorMenuItem::new());
        {
            let res_c = res.clone();
            add_item(
                &l10n.t("db-copy-csv"),
                Box::new(move || {
                    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&export_csv(&res_c));
                }),
            );
        }
        {
            let res_c = res;
            add_item(
                &l10n.t("db-copy-json"),
                Box::new(move || {
                    if let Ok(json) = export_json(&res_c) {
                        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&json);
                    }
                }),
            );
        }

        menu.show_all();
        ACTIVE_DB_MENU.with(|s| *s.borrow_mut() = Some(menu.clone()));
        menu.popup_at_widget(
            anchor,
            gdk::Gravity::SouthWest,
            gdk::Gravity::NorthWest,
            None,
        );
    }

    fn apply_sql_highlighting(&self, app: &App) {
        if self.highlighting_sql.replace(true) {
            return;
        }
        let Some(buf) = self.sql_view.buffer() else {
            self.highlighting_sql.set(false);
            return;
        };
        let (kw_col, str_col, cmt_col, num_col) = {
            let wb = app.state.borrow();
            let s = &wb.theme.syntax;
            (
                s.keyword.clone(),
                s.string.clone(),
                s.comment.clone(),
                s.number.clone(),
            )
        };
        if let Some(tags) = buf.tag_table() {
            let ensure = |name: &str, col: &str, bold: bool| {
                let tag = match tags.lookup(name) {
                    Some(t) => t,
                    None => {
                        let t = gtk::TextTag::new(Some(name));
                        tags.add(&t);
                        t
                    }
                };
                tag.set_foreground(Some(col));
                if bold {
                    tag.set_weight(700);
                }
            };
            ensure("sql-kw", &kw_col, true);
            ensure("sql-str", &str_col, false);
            ensure("sql-cmt", &cmt_col, false);
            ensure("sql-num", &num_col, false);
        }

        let start = buf.start_iter();
        let end = buf.end_iter();
        buf.remove_all_tags(&start, &end);
        let text = buf
            .text(&start, &end, false)
            .map(|s| s.to_string())
            .unwrap_or_default();

        const KWS: &[&str] = &[
            "SELECT",
            "FROM",
            "WHERE",
            "JOIN",
            "INNER",
            "LEFT",
            "RIGHT",
            "FULL",
            "CROSS",
            "ON",
            "AS",
            "AND",
            "OR",
            "NOT",
            "IN",
            "IS",
            "NULL",
            "LIKE",
            "ILIKE",
            "BETWEEN",
            "EXISTS",
            "GROUP",
            "BY",
            "HAVING",
            "ORDER",
            "ASC",
            "DESC",
            "LIMIT",
            "OFFSET",
            "DISTINCT",
            "UNION",
            "ALL",
            "INSERT",
            "INTO",
            "VALUES",
            "UPDATE",
            "SET",
            "DELETE",
            "RETURNING",
            "CREATE",
            "TABLE",
            "VIEW",
            "INDEX",
            "ALTER",
            "ADD",
            "COLUMN",
            "DROP",
            "IF",
            "PRIMARY",
            "KEY",
            "FOREIGN",
            "REFERENCES",
            "UNIQUE",
            "DEFAULT",
            "AUTOINCREMENT",
            "BEGIN",
            "COMMIT",
            "ROLLBACK",
            "EXPLAIN",
            "QUERY",
            "PLAN",
            "WITH",
            "CASE",
            "WHEN",
            "THEN",
            "ELSE",
            "END",
            "PRAGMA",
            "COUNT",
            "SUM",
            "AVG",
            "MIN",
            "MAX",
        ];

        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        let mut i = 0usize;
        while i < n {
            // Line comment `-- ...`
            if chars[i] == '-' && i + 1 < n && chars[i + 1] == '-' {
                let s = i;
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
                let si = buf.iter_at_offset(s as i32);
                let ei = buf.iter_at_offset(i as i32);
                buf.apply_tag_by_name("sql-cmt", &si, &ei);
                continue;
            }
            // Single-quoted string
            if chars[i] == '\'' {
                let s = i;
                i += 1;
                while i < n {
                    if chars[i] == '\'' {
                        i += 1;
                        if i < n && chars[i] == '\'' {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                let si = buf.iter_at_offset(s as i32);
                let ei = buf.iter_at_offset(i as i32);
                buf.apply_tag_by_name("sql-str", &si, &ei);
                continue;
            }
            // Quoted identifiers (`ident` or "ident"): skip so embedded keywords aren't highlighted
            if chars[i] == '`' || chars[i] == '"' {
                let q = chars[i];
                i += 1;
                while i < n {
                    if chars[i] == q {
                        i += 1;
                        if i < n && chars[i] == q {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            // Number
            if chars[i].is_ascii_digit() {
                let s = i;
                while i < n && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let si = buf.iter_at_offset(s as i32);
                let ei = buf.iter_at_offset(i as i32);
                buf.apply_tag_by_name("sql-num", &si, &ei);
                continue;
            }
            // Keyword
            if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
                let s = i;
                while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[s..i].iter().collect();
                if KWS.contains(&word.to_ascii_uppercase().as_str()) {
                    let si = buf.iter_at_offset(s as i32);
                    let ei = buf.iter_at_offset(i as i32);
                    buf.apply_tag_by_name("sql-kw", &si, &ei);
                }
                continue;
            }
            i += 1;
        }
        self.highlighting_sql.set(false);
    }

    // ---- Signal Wiring ----

    pub fn connect(&self, app: &Rc<App>) {
        // Explorer toolbar: `+` New Data Source menu
        {
            let app = Rc::clone(app);
            self.add_btn.connect_clicked(move |btn| {
                let l10n = app.state.borrow().l10n.clone();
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
                    let app_c = Rc::clone(&app);
                    item.connect_activate(move |_| {
                        let app_c = Rc::clone(&app_c);
                        glib::idle_add_local_once(move || {
                            if show_datasource_dialog(&app_c, None, Some(eng)) {
                                app_c.panels.db_panel.refresh(&app_c);
                            }
                        });
                    });
                    menu.append(&item);
                }
                menu.append(&gtk::SeparatorMenuItem::new());
                let auto_item = gtk::MenuItem::with_label(&l10n.t("db-auto-discover"));
                {
                    let app_c = Rc::clone(&app);
                    auto_item.connect_activate(move |_| {
                        let added = app_c.state.borrow_mut().rediscover_db_datasources();
                        app_c.state.borrow_mut().status_message =
                            format!("Auto-discovered {} data source(s)", added.len());
                        app_c.panels.db_panel.refresh(&app_c);
                        app_c.refresh_status();
                    });
                }
                menu.append(&auto_item);

                menu.show_all();
                ACTIVE_DB_MENU.with(|s| *s.borrow_mut() = Some(menu.clone()));
                menu.popup_at_widget(btn, gdk::Gravity::SouthWest, gdk::Gravity::NorthWest, None);
            });
        }

        // Properties button
        {
            let app = Rc::clone(app);
            self.props_btn.connect_clicked(move |_| {
                let ds = app.panels.db_panel.effective_selected_ds(&app);
                if show_datasource_dialog(&app, ds.as_deref(), None) {
                    app.panels.db_panel.refresh(&app);
                }
            });
        }

        // Refresh / Introspect button
        {
            let app = Rc::clone(app);
            self.refresh_btn.connect_clicked(move |_| {
                if let Some(ds) = app.panels.db_panel.effective_selected_ds(&app) {
                    app.panels.db_panel.introspect_datasource(&app, &ds);
                }
            });
        }

        // New Console button (explorer toolbar & tab bar `+`)
        for btn in [&self.new_console_btn, &self.add_tab_btn] {
            let app = Rc::clone(app);
            btn.connect_clicked(move |_| {
                let ds = app
                    .panels
                    .db_panel
                    .effective_selected_ds(&app)
                    .unwrap_or_else(|| "scratch-sqlite".into());
                app.panels.db_panel.open_new_console(&app, &ds, None);
            });
        }

        // ER Diagram button
        {
            let app = Rc::clone(app);
            self.er_btn.connect_clicked(move |_| {
                let Some(ds) = app.panels.db_panel.effective_selected_ds(&app) else {
                    return;
                };
                let cached = app.state.borrow().db_manager.cached_schema(&ds).cloned();
                match cached {
                    Some(tree) => show_er_diagram_dialog(&app, &tree),
                    None => introspect_async(&app, &ds, |app, res| {
                        show_er_diagram_dialog(app, &res.unwrap_or_default());
                    }),
                }
            });
        }

        // Disconnect button
        {
            let app = Rc::clone(app);
            self.disconnect_btn.connect_clicked(move |_| {
                if let Some(ds) = app.panels.db_panel.effective_selected_ds(&app) {
                    app.state.borrow_mut().db_manager.disconnect(&ds);
                    app.panels.db_panel.refresh_explorer(&app);
                }
            });
        }

        // Remove Data Source button
        {
            let app = Rc::clone(app);
            self.remove_btn.connect_clicked(move |_| {
                let Some(ds_id) = app.panels.db_panel.effective_selected_ds(&app) else {
                    return;
                };
                let ds_name = app
                    .state
                    .borrow()
                    .db_datasources
                    .iter()
                    .find(|d| d.id == ds_id)
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| ds_id.clone());
                let (title, note, del_lbl) = {
                    let wb = app.state.borrow();
                    (
                        wb.l10n
                            .t_args("db-remove-ds-confirm", &[("name", &ds_name)]),
                        wb.l10n.t("db-remove-ds-note"),
                        wb.l10n.t("fs-delete"),
                    )
                };
                if super::git_dialogs::confirm_git(&app, &title, &note, &del_lbl, true) {
                    let _ = app.state.borrow_mut().remove_db_datasource(&ds_id);
                    app.panels.db_panel.refresh(&app);
                }
            });
        }

        // Explorer filter
        {
            let app = Rc::clone(app);
            self.explorer_filter.connect_search_changed(move |_| {
                app.panels.db_panel.refresh_explorer(&app);
            });
        }

        // Explorer selection tracking
        {
            let app = Rc::clone(app);
            self.explorer_tree.selection().connect_changed(move |sel| {
                if let Some((model, iter)) = sel.selected() {
                    let ds_id = model
                        .value(&iter, ECOL_DS_ID as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    if !ds_id.is_empty() {
                        *app.panels.db_panel.selected_ds_id.borrow_mut() = Some(ds_id);
                    }
                }
            });
        }

        // Explorer double-click: DataSource -> introspect & expand; Table/View -> open Table Data Editor!
        {
            let app = Rc::clone(app);
            self.explorer_tree
                .connect_row_activated(move |tree, path, _| {
                    let store = &app.panels.db_panel.explorer_store;
                    let Some(iter) = store.iter(path) else { return };
                    let kind = store
                        .value(&iter, ECOL_KIND as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let ds_id = store
                        .value(&iter, ECOL_DS_ID as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let obj = store
                        .value(&iter, ECOL_OBJ_NAME as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let schema = store
                        .value(&iter, ECOL_SCHEMA as i32)
                        .get::<String>()
                        .unwrap_or_default();

                    match kind.as_str() {
                        "ds" => {
                            app.panels.db_panel.introspect_datasource(&app, &ds_id);
                        }
                        "table" | "view" => {
                            app.panels
                                .db_panel
                                .open_table_tab(&app, &ds_id, &schema, &obj);
                        }
                        "col" => {
                            if let Some(buf) = app.panels.db_panel.sql_view.buffer() {
                                buf.insert_at_cursor(&obj);
                            }
                        }
                        _ => {
                            if tree.row_expanded(path) {
                                tree.collapse_row(path);
                            } else {
                                tree.expand_row(path, false);
                            }
                        }
                    }
                });
        }

        // Explorer right-click context menu
        {
            let app = Rc::clone(app);
            self.explorer_tree
                .connect_button_press_event(move |tree, ev| {
                    if ev.event_type() != gdk::EventType::ButtonPress || ev.button() != 3 {
                        return glib::Propagation::Proceed;
                    }
                    let (x, y) = ev.position();
                    let Some((Some(path), _, _, _)) = tree.path_at_pos(x as i32, y as i32) else {
                        return glib::Propagation::Proceed;
                    };
                    tree.selection().unselect_all();
                    tree.selection().select_path(&path);
                    let store = &app.panels.db_panel.explorer_store;
                    let Some(iter) = store.iter(&path) else {
                        return glib::Propagation::Proceed;
                    };
                    let kind = store
                        .value(&iter, ECOL_KIND as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let ds_id = store
                        .value(&iter, ECOL_DS_ID as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let obj = store
                        .value(&iter, ECOL_OBJ_NAME as i32)
                        .get::<String>()
                        .unwrap_or_default();
                    let schema = store
                        .value(&iter, ECOL_SCHEMA as i32)
                        .get::<String>()
                        .unwrap_or_default();

                    let l10n = app.state.borrow().l10n.clone();
                    let menu = gtk::Menu::new();
                    add_class(&menu, "glc-context-menu");
                    menu.set_reserve_toggle_size(false);

                    let add_act = |label: &str, f: Box<dyn Fn()>| {
                        let it = gtk::MenuItem::with_label(label);
                        it.connect_activate(move |_| f());
                        menu.append(&it);
                    };

                    match kind.as_str() {
                        "ds" => {
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                add_act(
                                    &l10n.t("db-new-console"),
                                    Box::new(move || {
                                        a.panels.db_panel.open_new_console(&a, &id, None);
                                    }),
                                );
                            }
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                add_act(
                                    &l10n.t("db-refresh"),
                                    Box::new(move || {
                                        a.panels.db_panel.introspect_datasource(&a, &id);
                                    }),
                                );
                            }
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                add_act(
                                    &l10n.t("db-show-er"),
                                    Box::new(move || {
                                        introspect_async(&a, &id, |app, res| {
                                            show_er_diagram_dialog(app, &res.unwrap_or_default());
                                        });
                                    }),
                                );
                            }
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                add_act(
                                    &l10n.t("db-properties"),
                                    Box::new(move || {
                                        if show_datasource_dialog(&a, Some(&id), None) {
                                            a.panels.db_panel.refresh(&a);
                                        }
                                    }),
                                );
                            }
                            menu.append(&gtk::SeparatorMenuItem::new());
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                add_act(
                                    &l10n.t("db-disconnect"),
                                    Box::new(move || {
                                        a.state.borrow_mut().db_manager.disconnect(&id);
                                        a.panels.db_panel.refresh_explorer(&a);
                                    }),
                                );
                            }
                        }
                        "table" | "view" => {
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                let s = schema.clone();
                                let o = obj.clone();
                                add_act(
                                    &l10n.t("db-view-data"),
                                    Box::new(move || {
                                        a.panels.db_panel.open_table_tab(&a, &id, &s, &o);
                                    }),
                                );
                            }
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                let s = schema.clone();
                                let o = obj.clone();
                                add_act(
                                    &l10n.t("db-quick-select"),
                                    Box::new(move || {
                                        let engine = datasource_engine(&a, &id);
                                        let q = format!(
                                            "SELECT * FROM {} LIMIT 100;",
                                            qualified_table_ident(engine, &s, &o)
                                        );
                                        a.panels.db_panel.open_new_console(&a, &id, Some(&q));
                                        a.panels.db_panel.execute_console(&a, false);
                                    }),
                                );
                            }
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                let s = schema.clone();
                                let o = obj.clone();
                                add_act(
                                    &l10n.t("db-quick-count"),
                                    Box::new(move || {
                                        let engine = datasource_engine(&a, &id);
                                        let q = format!(
                                            "SELECT COUNT(*) AS row_count FROM {};",
                                            qualified_table_ident(engine, &s, &o)
                                        );
                                        a.panels.db_panel.open_new_console(&a, &id, Some(&q));
                                        a.panels.db_panel.execute_console(&a, false);
                                    }),
                                );
                            }
                            {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                let o = obj.clone();
                                add_act(
                                    &l10n.t("db-generate-ddl"),
                                    Box::new(move || {
                                        let engine = datasource_engine(&a, &id);
                                        let ddl = a
                                            .state
                                            .borrow()
                                            .db_manager
                                            .cached_schema(&id)
                                            .and_then(|s| {
                                                s.find_table(&o)
                                                    .map(|t| generate_ddl_for(t, engine))
                                                    .or_else(|| {
                                                        s.find_view(&o)
                                                            .map(|v| v.definition.clone())
                                                    })
                                            })
                                            .unwrap_or_default();
                                        if !ddl.is_empty() {
                                            show_sql_preview_dialog(
                                                &a,
                                                &format!("DDL — {o}"),
                                                &ddl,
                                            );
                                        }
                                    }),
                                );
                            }
                            menu.append(&gtk::SeparatorMenuItem::new());
                            {
                                let o = obj.clone();
                                add_act(
                                    &l10n.t("db-copy-name"),
                                    Box::new(move || {
                                        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&o);
                                    }),
                                );
                            }
                            if kind == "table" {
                                let a = Rc::clone(&app);
                                let id = ds_id.clone();
                                let s = schema.clone();
                                let o = obj.clone();
                                let confirm_msg = l10n.t_args("db-drop-confirm", &[("table", &o)]);
                                let del_lbl = l10n.t("fs-delete");
                                add_act(
                                    &l10n.t("db-drop-table"),
                                    Box::new(move || {
                                        if super::git_dialogs::confirm_git(
                                            &a,
                                            &confirm_msg,
                                            "",
                                            &del_lbl,
                                            true,
                                        ) {
                                            let engine = datasource_engine(&a, &id);
                                            let q = format!(
                                                "DROP TABLE {};",
                                                qualified_table_ident(engine, &s, &o)
                                            );
                                            let _ = a
                                                .state
                                                .borrow_mut()
                                                .db_manager
                                                .execute_query(&id, &q);
                                            a.panels.db_panel.introspect_datasource(&a, &id);
                                        }
                                    }),
                                );
                            }
                        }
                        _ => {
                            let o = obj.clone();
                            add_act(
                                &l10n.t("db-copy-name"),
                                Box::new(move || {
                                    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&o);
                                }),
                            );
                        }
                    }

                    menu.show_all();
                    ACTIVE_DB_MENU.with(|s| *s.borrow_mut() = Some(menu.clone()));
                    menu.popup_at_pointer(Some(ev));
                    glib::Propagation::Stop
                });
        }

        // Console actions
        {
            let app = Rc::clone(app);
            self.console_exec_btn
                .connect_clicked(move |_| app.panels.db_panel.execute_console(&app, false));
        }
        {
            let app = Rc::clone(app);
            self.console_exec_all_btn
                .connect_clicked(move |_| app.panels.db_panel.execute_console(&app, true));
        }
        {
            let app = Rc::clone(app);
            self.console_explain_btn
                .connect_clicked(move |_| app.panels.db_panel.run_explain(&app));
        }
        {
            let app = Rc::clone(app);
            self.console_complete_btn
                .connect_clicked(move |_| app.panels.db_panel.show_sql_completion_popover(&app));
        }
        {
            let app = Rc::clone(app);
            self.console_history_btn.connect_clicked(move |btn| {
                app.panels.db_panel.show_history_popover(&app, btn);
            });
        }
        {
            let app = Rc::clone(app);
            self.console_sample_btn.connect_clicked(move |_| {
                let ds_id = app
                    .panels
                    .db_panel
                    .with_active_tab(|t| match &t.kind {
                        DbTabKind::Console(c) => Some(c.ds_id.clone()),
                        _ => None,
                    })
                    .flatten()
                    .unwrap_or_else(|| "scratch-sqlite".into());
                let has_tables = {
                    let mut wb = app.state.borrow_mut();
                    let cached = wb
                        .db_manager
                        .cached_schema(&ds_id)
                        .map(|s| !s.tables.is_empty());
                    match cached {
                        Some(v) => v,
                        None => wb
                            .db_manager
                            .introspect_schema(&ds_id)
                            .map(|s| !s.tables.is_empty())
                            .unwrap_or(true),
                    }
                };
                if has_tables {
                    let msg = app.t("db-sample-not-empty");
                    app.state.borrow_mut().status_message = msg;
                    app.refresh_status();
                    return;
                }
                if !crate::gui::git_dialogs::confirm_git(
                    &app,
                    &app.t("db-load-sample"),
                    &app.t("db-sample-confirm"),
                    &app.t("db-load-sample"),
                    false,
                ) {
                    return;
                }
                let res = app.state.borrow_mut().db_manager.seed_sample_sqlite(&ds_id);
                if let Ok(tree) = res {
                    let msg = app.state.borrow().l10n.t_args(
                        "db-sample-loaded",
                        &[
                            ("tables", &tree.tables.len().to_string()),
                            ("views", &tree.views.len().to_string()),
                        ],
                    );
                    app.state.borrow_mut().status_message = msg;
                    if let Some(buf) = app.panels.db_panel.sql_view.buffer() {
                        buf.set_text("SELECT u.full_name, p.title, o.quantity, o.status\nFROM orders o\nJOIN users u ON u.id = o.user_id\nJOIN products p ON p.id = o.product_id\nORDER BY o.id;\n");
                    }
                    app.panels.db_panel.execute_console(&app, false);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.console_ds_combo.connect_changed(move |c| {
                let db = &app.panels.db_panel;
                if db.syncing_ui.get() {
                    return;
                }
                if let Some(id) = c.active_id() {
                    let id_s = id.to_string();
                    db.with_active_tab_mut(|tab| {
                        if let DbTabKind::Console(ref mut ct) = tab.kind {
                            ct.ds_id = id_s.clone();
                        }
                    });
                    *db.selected_ds_id.borrow_mut() = Some(id_s.clone());
                    app.state.borrow_mut().active_db_id = id_s;
                    db.refresh_active_workspace_view(&app);
                }
            });
        }

        // SQL editor keybindings (Ctrl+Enter, Ctrl+Shift+Enter, Ctrl+Space) & live highlighting
        {
            let app = Rc::clone(app);
            self.sql_view.connect_key_press_event(move |_, ev| {
                use gdk::keys::constants as key;
                let mods = ev.state();
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                if ctrl && (ev.keyval() == key::Return || ev.keyval() == key::KP_Enter) {
                    app.panels.db_panel.execute_console(&app, shift);
                    return glib::Propagation::Stop;
                }
                if ctrl && ev.keyval() == key::space {
                    app.panels.db_panel.show_sql_completion_popover(&app);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        if let Some(buf) = self.sql_view.buffer() {
            let app = Rc::clone(app);
            buf.connect_changed(move |_| {
                app.panels.db_panel.apply_sql_highlighting(&app);
            });
        }

        // Result sub-view switchers
        for (btn, mode) in [
            (&self.res_mode_grid, ResultViewMode::Grid),
            (&self.res_mode_output, ResultViewMode::Output),
            (&self.res_mode_explain, ResultViewMode::Explain),
            (&self.res_mode_ddl, ResultViewMode::Ddl),
        ] {
            let app = Rc::clone(app);
            btn.connect_clicked(move |_| {
                let db = &app.panels.db_panel;
                if mode == ResultViewMode::Ddl {
                    let ds_id = db
                        .with_active_tab(|t| match &t.kind {
                            DbTabKind::Console(c) => Some(c.ds_id.clone()),
                            _ => None,
                        })
                        .flatten()
                        .unwrap_or_else(|| "scratch-sqlite".into());
                    let engine = datasource_engine(&app, &ds_id);
                    let all_ddl = app
                        .state
                        .borrow()
                        .db_manager
                        .cached_schema(&ds_id)
                        .map(|s| {
                            s.tables
                                .iter()
                                .map(|t| generate_ddl_for(t, engine))
                                .collect::<Vec<_>>()
                                .join("\n\n")
                        })
                        .unwrap_or_default();
                    db.with_active_tab_mut(|tab| {
                        if let DbTabKind::Console(ref mut c) = tab.kind {
                            c.ddl_text = all_ddl;
                            c.result_mode = mode;
                        }
                    });
                } else {
                    db.with_active_tab_mut(|tab| {
                        if let DbTabKind::Console(ref mut c) = tab.kind {
                            c.result_mode = mode;
                        }
                    });
                }
                db.refresh_active_workspace_view(&app);
            });
        }

        // Console result row filter & export
        {
            let app = Rc::clone(app);
            self.res_filter_entry.connect_search_changed(move |e| {
                let db = &app.panels.db_panel;
                if db.syncing_ui.get() {
                    return;
                }
                let q = e.text().to_string();
                db.with_active_tab_mut(|tab| {
                    if let DbTabKind::Console(ref mut c) = tab.kind {
                        c.row_filter = q;
                    }
                });
                db.refresh_active_workspace_view(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.res_export_btn.connect_clicked(move |btn| {
                let res = app
                    .panels
                    .db_panel
                    .with_active_tab(|t| match &t.kind {
                        DbTabKind::Console(c) => {
                            c.last_result.clone().map(|qr| (c.ds_id.clone(), qr))
                        }
                        _ => None,
                    })
                    .flatten();
                if let Some((ds_id, qr)) = res {
                    let engine = datasource_engine(&app, &ds_id);
                    app.panels.db_panel.show_export_menu(
                        &app,
                        btn,
                        qr,
                        "query_result".into(),
                        engine,
                    );
                }
            });
        }

        // ---- Table Data Editor actions ----
        {
            let app = Rc::clone(app);
            self.tbl_reload_btn.connect_clicked(move |_| {
                app.panels.db_panel.reload_active_table(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_where_entry.connect_activate(move |e| {
                let db = &app.panels.db_panel;
                let w = e.text().to_string();
                db.with_active_tab_mut(|tab| {
                    if let DbTabKind::Table(ref mut td) = tab.kind {
                        td.where_clause = w;
                    }
                });
                db.reload_active_table(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_limit_combo.connect_changed(move |c| {
                let db = &app.panels.db_panel;
                if db.syncing_ui.get() {
                    return;
                }
                if let Some(id) = c.active_id() {
                    if let Ok(lim) = id.parse::<usize>() {
                        db.with_active_tab_mut(|tab| {
                            if let DbTabKind::Table(ref mut td) = tab.kind {
                                td.limit = lim;
                            }
                        });
                        db.reload_active_table(&app);
                    }
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_add_row_btn.connect_clicked(move |_| {
                let info = app
                    .panels
                    .db_panel
                    .with_active_tab(|tab| match &tab.kind {
                        DbTabKind::Table(td) => td.session.as_ref().map(|s| {
                            let types = table_column_types(
                                &app,
                                &td.ds_id,
                                &td.schema_name,
                                &td.table_name,
                            );
                            let col_types: Vec<Option<String>> = s
                                .result
                                .columns
                                .iter()
                                .map(|c| types.iter().find(|(n, _)| n == c).map(|(_, t)| t.clone()))
                                .collect();
                            let defaulted = columns_with_default(
                                &app,
                                &td.ds_id,
                                &td.schema_name,
                                &td.table_name,
                            );
                            let has_default: Vec<bool> = s
                                .result
                                .columns
                                .iter()
                                .map(|c| defaulted.contains(c))
                                .collect();
                            let cols = s.result.columns.clone();
                            (td.table_name.clone(), cols, col_types, has_default)
                        }),
                        _ => None,
                    })
                    .flatten();
                let Some((tname, cols, col_types, has_default)) = info else {
                    return;
                };
                if let Some(vals) =
                    show_insert_row_dialog(&app, &tname, &cols, &col_types, &has_default)
                {
                    app.panels.db_panel.with_active_tab_mut(|tab| {
                        if let DbTabKind::Table(ref mut td) = tab.kind {
                            if let Some(ref mut s) = td.session {
                                if let Err(e) = s.stage_insert(vals) {
                                    td.last_error = Some(e.to_string());
                                }
                            }
                        }
                    });
                    app.panels.db_panel.refresh_active_workspace_view(&app);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_del_row_btn.connect_clicked(move |_| {
                let db = &app.panels.db_panel;
                let Some(orig_row) = db.tbl_selected_orig_row.get() else {
                    return;
                };
                db.with_active_tab_mut(|tab| {
                    if let DbTabKind::Table(ref mut td) = tab.kind {
                        if let Some(ref mut s) = td.session {
                            if let Err(e) = s.stage_delete(orig_row) {
                                td.last_error = Some(e.to_string());
                            }
                        }
                    }
                });
                db.tbl_selected_orig_row.set(None);
                db.refresh_active_workspace_view(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_revert_btn.connect_clicked(move |_| {
                let db = &app.panels.db_panel;
                db.with_active_tab_mut(|tab| {
                    if let DbTabKind::Table(ref mut td) = tab.kind {
                        if let Some(ref mut s) = td.session {
                            s.discard_changes();
                        }
                        td.last_error = None;
                    }
                });
                db.refresh_active_workspace_view(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_preview_sql_btn.connect_clicked(move |_| {
                let sql_opt = app
                    .panels
                    .db_panel
                    .with_active_tab(|tab| match &tab.kind {
                        DbTabKind::Table(td) => td
                            .session
                            .as_ref()
                            .and_then(|s| s.preview_sql().ok())
                            .filter(|s| !s.is_empty()),
                        _ => None,
                    })
                    .flatten();
                if let Some(sql) = sql_opt {
                    show_sql_preview_dialog(&app, &app.t("db-preview-sql"), &sql);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_submit_btn.connect_clicked(move |btn| {
                let db = &app.panels.db_panel;
                // Network engines submit off the UI thread. The worker gets a copy of the
                // session: on success the table is reloaded anyway, on failure the pending
                // edits stay in the tab untouched.
                let network = db
                    .with_active_tab(|tab| match &tab.kind {
                        DbTabKind::Table(td) => td.session.as_ref().map(|s| {
                            let det = app.state.borrow().db_manager.detach(&td.ds_id);
                            (tab.id, td.ds_id.clone(), s.clone(), det)
                        }),
                        _ => None,
                    })
                    .flatten();
                if let Some((tab_id, ds_id, mut session, Ok(Some(det)))) = network {
                    let preview = session.preview_sql().unwrap_or_default();
                    btn.set_sensitive(false);
                    super::bg::run(
                        &app,
                        move || det.apply_table_edits(&mut session),
                        move |app, res| {
                            let db = &app.panels.db_panel;
                            let res = res.map_err(|e| e.to_string());
                            if let Ok(n) = res {
                                app.state
                                    .borrow_mut()
                                    .db_manager
                                    .record_submitted_edits(&ds_id, preview, n);
                            }
                            db.with_tab_mut(tab_id, |tab| {
                                if let DbTabKind::Table(ref mut td) = tab.kind {
                                    td.last_error = res.as_ref().err().cloned();
                                }
                            });
                            db.finish_submit(app, tab_id, res);
                        },
                    );
                    return;
                }
                let mut res_out: Option<Result<u64, String>> = None;
                db.with_active_tab_mut(|tab| {
                    if let DbTabKind::Table(ref mut td) = tab.kind {
                        if let Some(ref mut s) = td.session {
                            let r = app
                                .state
                                .borrow_mut()
                                .db_manager
                                .apply_table_edits(&td.ds_id, s)
                                .map_err(|e| e.to_string());
                            if let Err(ref e) = r {
                                td.last_error = Some(e.clone());
                            } else {
                                td.last_error = None;
                            }
                            res_out = Some(r);
                        }
                    }
                });
                if let Some(res) = res_out {
                    db.finish_submit(&app, db.active_tab_id.get(), res);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.tbl_export_btn.connect_clicked(move |btn| {
                let info =
                    app.panels
                        .db_panel
                        .with_active_tab(|tab| match &tab.kind {
                            DbTabKind::Table(td) => td.session.as_ref().map(|s| {
                                (td.ds_id.clone(), td.table_name.clone(), s.result.clone())
                            }),
                            _ => None,
                        })
                        .flatten();
                if let Some((ds_id, tname, qr)) = info {
                    let engine = datasource_engine(&app, &ds_id);
                    app.panels
                        .db_panel
                        .show_export_menu(&app, btn, qr, tname, engine);
                }
            });
        }
    }
}

/// Loads `ds_id`'s schema into the manager's cache, then calls `done` on the GTK thread.
/// Network engines are introspected on a worker thread (an unreachable host used to freeze
/// the IDE); embedded SQLite stays inline, so `done` may run before this returns.
fn introspect_async(
    app: &Rc<App>,
    ds_id: &str,
    done: impl FnOnce(&Rc<App>, glcode_db::DbResult<SchemaTree>) + 'static,
) {
    let det = app.state.borrow().db_manager.detach(ds_id);
    match det {
        Ok(Some(det)) => {
            let id = ds_id.to_string();
            super::bg::run(
                app,
                move || det.introspect(),
                move |app, res| {
                    if let Ok(tree) = &res {
                        let mut wb = app.state.borrow_mut();
                        wb.db_manager.mark_connected(&id);
                        wb.db_manager.cache_schema(&id, tree.clone());
                    }
                    done(app, res);
                },
            );
        }
        Ok(None) => {
            let res = app.state.borrow_mut().db_manager.introspect_schema(ds_id);
            done(app, res);
        }
        Err(e) => done(app, Err(e)),
    }
}

fn export_to_file(app: &App, default_name: &str, content: &str) {
    let dlg = gtk::FileChooserDialog::with_buttons(
        Some(&app.t("db-export")),
        Some(&app.window),
        gtk::FileChooserAction::Save,
        &[
            (&app.t("ui-cancel"), gtk::ResponseType::Cancel),
            (&app.t("ui-save"), gtk::ResponseType::Accept),
        ],
    );
    let _ = dlg.set_current_folder(&app.state.borrow().workspace_root);
    dlg.set_current_name(default_name);
    let resp = dlg.run();
    if resp == gtk::ResponseType::Accept {
        if let Some(path) = dlg.filename() {
            let msg = match std::fs::write(&path, content) {
                Ok(()) => {
                    let p = path.display().to_string();
                    app.state
                        .borrow()
                        .l10n
                        .t_args("db-exported", &[("path", &p)])
                }
                Err(e) => app
                    .state
                    .borrow()
                    .l10n
                    .t_args("db-export-failed", &[("error", &e.to_string())]),
            };
            app.state.borrow_mut().status_message = msg;
            app.refresh_status();
        }
    }
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
}

fn format_explain_tree(nodes: &[ExplainNode], depth: usize) -> String {
    let mut out = String::new();
    let pad = "  ".repeat(depth);
    for node in nodes {
        out.push_str(&format!("{pad}▸ {}", node.detail));
        if let Some(cost) = node.estimated_cost {
            out.push_str(&format!("  [cost={cost:.2}]"));
        }
        if let Some(rows) = node.estimated_rows {
            out.push_str(&format!("  [rows={rows}]"));
        }
        out.push('\n');
        if !node.children.is_empty() {
            out.push_str(&format_explain_tree(&node.children, depth + 1));
        }
    }
    out
}

/// Columns whose value the database supplies when a new row leaves them out: a default,
/// `serial`, identity or `AUTO_INCREMENT`.
fn columns_with_default(app: &App, ds_id: &str, schema: &str, table: &str) -> Vec<String> {
    app.state
        .borrow()
        .db_manager
        .cached_schema(ds_id)
        .and_then(|s| s.find_table_in(schema, table))
        .map(|t| {
            t.columns
                .iter()
                .filter(|c| c.default_value.is_some() || c.is_auto_increment)
                .map(|c| c.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// `(column name, SQL type)` of `schema.table` from the cached schema of `ds_id`.
fn table_column_types(app: &App, ds_id: &str, schema: &str, table: &str) -> Vec<(String, String)> {
    app.state
        .borrow()
        .db_manager
        .cached_schema(ds_id)
        .and_then(|s| s.find_table_in(schema, table))
        .map(|t| {
            t.columns
                .iter()
                .map(|c| (c.name.clone(), c.data_type.clone()))
                .collect()
        })
        .unwrap_or_default()
}
