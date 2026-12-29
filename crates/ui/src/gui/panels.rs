//! Tool window contents: Project tree, Structure, Endpoints, TODO (left dock) and
//! Run, Problems, Git, Database, Services (bottom dock), plus their refresh logic.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use glcode_core::linters::DiagnosticSeverity;
use glcode_editor::OutlineKind;
use glcode_plugin_host::PluginState;
use glcode_vcs::FileStatusKind;
use gtk::prelude::*;

use super::assets::{icon_image, icon_surface};
use super::style::{add_class, file_type_color};
use super::App;
use crate::icons::IconId;
use crate::workbench::{ProjectTreeMode, WorkbenchState};

const COL_ICON: u32 = 0;
const COL_MARKUP: u32 = 1;
pub(crate) const COL_KEY: u32 = 2;
pub(crate) const COL_IS_DIR: u32 = 3;
const COL_NAME: u32 = 4;

pub(crate) struct Panels {
    // Left dock
    pub project_page: gtk::Box,
    pub project_mode: gtk::ComboBoxText,
    pub project_store: gtk::TreeStore,
    pub project_tree: gtk::TreeView,
    pub project_stack: gtk::Stack,
    pub project_empty: gtk::Label,
    tree_built: Cell<bool>,
    last_tree_mode: Cell<ProjectTreeMode>,
    expanded_dirs: RefCell<HashSet<String>>,
    pub structure_page: gtk::Stack,
    pub structure_store: gtk::TreeStore,
    pub structure_tree: gtk::TreeView,
    pub structure_empty: gtk::Label,
    pub endpoints_page: gtk::ScrolledWindow,
    pub endpoints_list: gtk::ListBox,
    pub endpoints_empty: gtk::Label,
    pub todo_page: gtk::ScrolledWindow,
    pub todo_list: gtk::ListBox,
    pub todo_empty: gtk::Label,
    pub bookmarks_page: gtk::ScrolledWindow,
    pub bookmarks_list: gtk::ListBox,
    pub bookmarks_empty: gtk::Label,

    // Bottom dock
    pub usages_page: gtk::Box,
    pub usages_header: gtk::Label,
    pub usages_list: gtk::ListBox,
    pub usages_empty: gtk::Label,
    pub run_container: gtk::Box,
    pub run_rerun_btn: gtk::Button,
    pub run_stop_btn: gtk::Button,
    pub run_edit_btn: gtk::Button,
    pub run_clear_btn: gtk::Button,
    pub run_cmd_label: gtk::Label,
    pub run_page: gtk::ScrolledWindow,
    pub run_view: gtk::TextView,
    /// `(bytes of last_run_output already in run_view, fingerprint of its first bytes)`; lets
    /// `refresh_run` append only new lines instead of rebuilding the whole buffer.
    pub run_rendered: std::cell::Cell<(usize, u64)>,
    pub problems_page: gtk::ScrolledWindow,
    pub problems_list: gtk::ListBox,
    pub problems_empty: gtk::Label,
    pub git_panel: super::git_panel::GitPanel,
    pub db_panel: super::db_panel::DbPanel,
    pub docker_panel: super::docker_panel::DockerPanel,
    pub agents_panel: super::agents_panel::AgentsPanel,
    pub integrations_panel: super::integrations_panel::IntegrationsPanel,
    pub services_page: gtk::ScrolledWindow,
    pub services_box: gtk::Box,
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    sw.add(child);
    sw
}

fn empty_label() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_justify(gtk::Justification::Center);
    l.set_line_wrap(true);
    l.set_max_width_chars(36);
    l.set_margin_top(28);
    l.set_margin_start(16);
    l.set_margin_end(16);
    l.set_valign(gtk::Align::Start);
    add_class(&l, "glc-empty");
    l
}

fn list_with_placeholder() -> (gtk::ListBox, gtk::Label) {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);
    let empty = empty_label();
    empty.show();
    list.set_placeholder(Some(&empty));
    (list, empty)
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_halign(gtk::Align::Start);
    l.set_xalign(0.0);
    for c in classes {
        add_class(&l, c);
    }
    l
}

fn ellipsized(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l
}

fn pill(text: &str, variant: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    add_class(&l, "glc-pill");
    if !variant.is_empty() {
        add_class(&l, variant);
    }
    l.set_valign(gtk::Align::Center);
    l
}

fn row_with(child: &impl IsA<gtk::Widget>, key: &str, tooltip: Option<&str>) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_widget_name(key);
    row.add(child);
    if let Some(t) = tooltip {
        row.set_tooltip_text(Some(t));
    }
    row
}

fn clear_list(list: &gtk::ListBox) {
    for child in list.children() {
        list.remove(&child);
    }
}

fn section_header(text: &str) -> gtk::Label {
    let l = label(&text.to_uppercase(), &["glc-section-title"]);
    l.set_margin_start(12);
    l.set_margin_top(10);
    l.set_margin_bottom(4);
    l
}

fn make_tree(store: &gtk::TreeStore, with_icon: bool) -> gtk::TreeView {
    let tree = gtk::TreeView::with_model(store);
    tree.set_headers_visible(false);
    tree.set_enable_tree_lines(false);
    tree.set_activate_on_single_click(true);
    tree.set_show_expanders(true);
    tree.set_level_indentation(4);
    let col = gtk::TreeViewColumn::new();
    if with_icon {
        let icon = gtk::CellRendererPixbuf::new();
        icon.set_padding(2, 3);
        TreeViewColumnExt::pack_start(&col, &icon, false);
        TreeViewColumnExt::add_attribute(&col, &icon, "surface", COL_ICON as i32);
    }
    let text = gtk::CellRendererText::new();
    text.set_padding(4, 3);
    text.set_property("ellipsize", pango::EllipsizeMode::End);
    TreeViewColumnExt::pack_start(&col, &text, true);
    TreeViewColumnExt::add_attribute(&col, &text, "markup", COL_MARKUP as i32);
    tree.append_column(&col);
    tree.set_search_column(COL_NAME as i32);
    tree.set_enable_search(true);
    tree
}

fn tree_store() -> gtk::TreeStore {
    gtk::TreeStore::new(&[
        cairo::Surface::static_type(),
        String::static_type(),
        String::static_type(),
        bool::static_type(),
        String::static_type(),
    ])
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

impl Panels {
    pub fn new() -> Self {
        // ---- Project tree ----
        let project_mode = gtk::ComboBoxText::new();
        add_class(&project_mode, "glc-tree-mode");
        let project_store = tree_store();
        let project_tree = make_tree(&project_store, true);
        project_tree
            .selection()
            .set_mode(gtk::SelectionMode::Multiple);
        // Single click previews a file and keeps keyboard focus in the tree (Delete, Shift+F6,
        // Ctrl+C/V keep working); double click / Enter opens it and focuses the editor.
        project_tree.set_activate_on_single_click(false);
        project_tree.set_rubber_banding(false);
        let project_empty = empty_label();
        let project_stack = gtk::Stack::new();
        project_stack.add_named(&scrolled(&project_tree), "tree");
        project_stack.add_named(&project_empty, "empty");
        let project_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        project_page.pack_start(&project_stack, true, true, 0);

        // ---- Structure ----
        let structure_store = tree_store();
        let structure_tree = make_tree(&structure_store, false);
        let structure_empty = empty_label();
        let structure_page = gtk::Stack::new();
        structure_page.add_named(&scrolled(&structure_tree), "tree");
        structure_page.add_named(&structure_empty, "empty");

        // ---- Endpoints, Bookmarks & TODO ----
        let (endpoints_list, endpoints_empty) = list_with_placeholder();
        let endpoints_page = scrolled(&endpoints_list);
        let (bookmarks_list, bookmarks_empty) = list_with_placeholder();
        let bookmarks_page = scrolled(&bookmarks_list);
        let (todo_list, todo_empty) = list_with_placeholder();
        let todo_page = scrolled(&todo_list);

        // ---- Find Usages ----
        let usages_header = label("", &["glc-section-title"]);
        usages_header.set_margin_start(12);
        usages_header.set_margin_top(6);
        usages_header.set_margin_bottom(4);
        let (usages_list, usages_empty) = list_with_placeholder();
        let usages_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        usages_page.pack_start(&usages_header, false, false, 0);
        usages_page.pack_start(&scrolled(&usages_list), true, true, 0);

        // ---- Run output ----
        let mk_run_btn = || {
            let b = gtk::Button::new();
            add_class(&b, "glc-icon");
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            b.set_valign(gtk::Align::Center);
            b
        };
        let run_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&run_bar, "glc-run-header");
        let run_rerun_btn = mk_run_btn();
        let run_stop_btn = mk_run_btn();
        add_class(&run_stop_btn, "glc-stop");
        run_stop_btn.set_sensitive(false);
        let run_edit_btn = mk_run_btn();
        let run_clear_btn = mk_run_btn();
        let run_cmd_label = ellipsized("", &["glc-muted", "glc-small", "glc-mono"]);
        run_cmd_label.set_margin_start(8);
        run_bar.pack_start(&run_rerun_btn, false, false, 0);
        run_bar.pack_start(&run_stop_btn, false, false, 0);
        run_bar.pack_start(&run_edit_btn, false, false, 0);
        run_bar.pack_start(&run_clear_btn, false, false, 0);
        run_bar.pack_start(&run_cmd_label, true, true, 0);

        let run_view = gtk::TextView::new();
        run_view.set_editable(false);
        run_view.set_cursor_visible(false);
        run_view.set_monospace(true);
        run_view.set_left_margin(12);
        run_view.set_top_margin(8);
        run_view.set_wrap_mode(gtk::WrapMode::WordChar);
        let run_page = scrolled(&run_view);
        add_class(&run_page, "glc-panel");

        let run_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        run_container.pack_start(&run_bar, false, false, 0);
        run_container.pack_start(&run_page, true, true, 0);

        // ---- Problems ----
        let (problems_list, problems_empty) = list_with_placeholder();
        let problems_page = scrolled(&problems_list);

        // ---- Git ----
        let git_panel = super::git_panel::GitPanel::new();

        // ---- Database ----
        let db_panel = super::db_panel::DbPanel::new();

        // ---- Docker Desktop ----
        let docker_panel = super::docker_panel::DockerPanel::new();

        // ---- AI Agents ----
        let agents_panel = super::agents_panel::AgentsPanel::new();

        // ---- GitLab & Asana ----
        let integrations_panel = super::integrations_panel::IntegrationsPanel::new();

        // ---- Services ----
        let services_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        services_box.set_margin_bottom(12);
        let services_page = scrolled(&services_box);

        Self {
            project_page,
            project_mode,
            project_store,
            project_tree,
            project_stack,
            project_empty,
            tree_built: Cell::new(false),
            last_tree_mode: Cell::new(ProjectTreeMode::Files),
            expanded_dirs: RefCell::new(HashSet::new()),
            structure_page,
            structure_store,
            structure_tree,
            structure_empty,
            endpoints_page,
            endpoints_list,
            endpoints_empty,
            todo_page,
            todo_list,
            todo_empty,
            bookmarks_page,
            bookmarks_list,
            bookmarks_empty,
            usages_page,
            usages_header,
            usages_list,
            usages_empty,
            run_container,
            run_rerun_btn,
            run_stop_btn,
            run_edit_btn,
            run_clear_btn,
            run_cmd_label,
            run_page,
            run_view,
            run_rendered: std::cell::Cell::new((0, 0)),
            problems_page,
            problems_list,
            problems_empty,
            git_panel,
            db_panel,
            docker_panel,
            agents_panel,
            integrations_panel,
            services_page,
            services_box,
        }
    }

    /// Forgets expansion state (used when another project is opened).
    pub fn reset_tree_state(&self) {
        self.tree_built.set(false);
        self.last_tree_mode.set(ProjectTreeMode::Files);
        self.expanded_dirs.borrow_mut().clear();
        self.project_store.clear();
        self.git_panel.reset_for_workspace();
        self.db_panel.reset_for_workspace();
    }

    /// Re-applies localized static labels. Strings are collected first so no `WorkbenchState`
    /// borrow is held while GTK emits `changed` signals.
    pub fn apply_labels(&self, app: &App) {
        let (strings, mode_id, success_hex, err_hex, muted_hex) = {
            let wb = app.state.borrow();
            let keys = [
                "ui-tree-files",
                "ui-tree-changed",
                "ui-tree-open",
                "ui-empty-structure",
                "ui-empty-endpoints",
                "ui-empty-todo",
                "ui-empty-problems",
                "ui-empty-bookmarks",
                "ui-empty-usages",
                "rc-rerun",
                "rc-stop",
                "rc-edit-configs",
                "rc-clear-output",
            ];
            let strings: Vec<String> = keys.iter().map(|k| wb.l10n.t(k)).collect();
            let mode_id = match wb.project_tree_mode {
                ProjectTreeMode::Files => "files",
                ProjectTreeMode::Changed => "changed",
                ProjectTreeMode::OpenOnly => "open",
            };
            (
                strings,
                mode_id,
                wb.theme.ui.success.clone(),
                wb.theme.ui.error.clone(),
                wb.theme.ui.text_muted.clone(),
            )
        };
        self.project_mode.remove_all();
        self.project_mode.append(Some("files"), &strings[0]);
        self.project_mode.append(Some("changed"), &strings[1]);
        self.project_mode.append(Some("open"), &strings[2]);
        self.project_mode.set_active_id(Some(mode_id));
        self.structure_empty.set_text(&strings[3]);
        self.endpoints_empty.set_text(&strings[4]);
        self.todo_empty.set_text(&strings[5]);
        self.problems_empty.set_text(&strings[6]);
        self.bookmarks_empty.set_text(&strings[7]);
        self.usages_empty.set_text(&strings[8]);

        let scale = self.run_container.scale_factor();
        let set_btn_icon = |btn: &gtk::Button, icon: IconId, hex: &str| {
            if let Some(child) = btn.child() {
                btn.remove(&child);
            }
            let img = icon_image(icon, hex, 14, scale);
            img.show();
            btn.add(&img);
        };
        set_btn_icon(&self.run_rerun_btn, IconId::Play, &success_hex);
        set_btn_icon(&self.run_stop_btn, IconId::Stop, &err_hex);
        set_btn_icon(&self.run_edit_btn, IconId::Sliders, &muted_hex);
        set_btn_icon(&self.run_clear_btn, IconId::Trash, &muted_hex);
        self.run_rerun_btn.set_tooltip_text(Some(&strings[9]));
        self.run_stop_btn.set_tooltip_text(Some(&strings[10]));
        self.run_edit_btn.set_tooltip_text(Some(&strings[11]));
        self.run_clear_btn.set_tooltip_text(Some(&strings[12]));

        self.git_panel.apply_labels(app);
        self.db_panel.apply_labels(app);
        self.docker_panel.apply_labels(app);
        self.agents_panel.apply_labels(app);
        self.integrations_panel.apply_labels(app);
    }
}

// ----------------------------------------------------------------------------------------
// Project tree
// ----------------------------------------------------------------------------------------

/// Inserts a file row: (parent, rel_path, display_name, muted_suffix).
type FileRowFn<'a> = dyn Fn(Option<&gtk::TreeIter>, &str, &str, Option<&str>) + 'a;

#[derive(Default)]
struct DirNode {
    dirs: BTreeMap<String, DirNode>,
    files: Vec<String>,
    /// Explicitly created (possibly empty) directory: never folded into a compact chain.
    keep: bool,
}

fn git_color(wb: &WorkbenchState, kind: Option<FileStatusKind>) -> Option<&str> {
    match kind? {
        FileStatusKind::Modified
        | FileStatusKind::Renamed
        | FileStatusKind::TypeChanged
        | FileStatusKind::Copied => Some(&wb.theme.ui.git_modified),
        FileStatusKind::Added => Some(&wb.theme.ui.git_added),
        FileStatusKind::Untracked => Some(&wb.theme.ui.warning),
        FileStatusKind::Deleted | FileStatusKind::Conflicted => Some(&wb.theme.ui.git_deleted),
    }
}

fn status_kind(st: &glcode_vcs::FileStatus) -> Option<FileStatusKind> {
    if st.is_conflicted {
        return Some(FileStatusKind::Conflicted);
    }
    if st.is_untracked {
        return Some(FileStatusKind::Untracked);
    }
    st.worktree_status.or(st.index_status)
}

pub(crate) fn refresh_project_tree(app: &App) {
    let wb = app.state.borrow();
    let p = &app.panels;
    let scale = p.project_tree.scale_factor();
    let muted = wb.theme.ui.text_muted.clone();
    let prev_mode = p.last_tree_mode.replace(wb.project_tree_mode);
    let mode_changed = prev_mode != wb.project_tree_mode;

    let first_build = !p.tree_built.replace(true);
    let saved_vscroll = if !first_build && !mode_changed {
        p.project_tree.vadjustment().map(|a| a.value())
    } else {
        None
    };

    let mut selected_keys: HashSet<String> = HashSet::new();
    if !first_build && !mode_changed {
        let (paths, _) = p.project_tree.selection().selected_rows();
        for path in paths {
            if let Some(iter) = p.project_store.iter(&path) {
                if let Ok(key) = p.project_store.value(&iter, COL_KEY as i32).get::<String>() {
                    selected_keys.insert(key);
                }
            }
        }
    }

    if !first_build && prev_mode == ProjectTreeMode::Files {
        let mut live_expanded: HashSet<String> = HashSet::new();
        p.project_tree.map_expanded_rows(|_, path| {
            if let Some(iter) = p.project_store.iter(path) {
                if let Ok(key) = p.project_store.value(&iter, COL_KEY as i32).get::<String>() {
                    live_expanded.insert(key);
                }
            }
        });
        *p.expanded_dirs.borrow_mut() = live_expanded;
    }
    let expanded: HashSet<String> = p.expanded_dirs.borrow().clone();

    p.project_store.clear();
    let git: HashMap<String, Option<FileStatusKind>> = wb
        .git_status
        .iter()
        .filter_map(|s| {
            wb.workspace_rel_from_git_path(&s.path)
                .map(|rel| (rel, status_kind(s)))
        })
        .collect();
    let folder = icon_surface(IconId::Folder, &muted, 16, scale);

    let file_row = |parent: Option<&gtk::TreeIter>, rel: &str, name: &str, suffix: Option<&str>| {
        let icon = icon_surface(IconId::FileCode, file_type_color(name), 16, scale);
        let mut markup = match git.get(rel).and_then(|k| git_color(&wb, *k)) {
            Some(color) => format!("<span foreground='{color}'>{}</span>", esc(name)),
            None => esc(name),
        };
        if let Some(s) = suffix {
            markup.push_str(&format!(
                "  <span foreground='{muted}' size='small'>{}</span>",
                esc(s)
            ));
        }
        p.project_store.insert_with_values(
            parent,
            None,
            &[
                (COL_ICON, &icon),
                (COL_MARKUP, &markup),
                (COL_KEY, &rel.to_string()),
                (COL_IS_DIR, &false),
                (COL_NAME, &name.to_string()),
            ],
        );
    };

    let files = wb.visible_tree_files();
    match wb.project_tree_mode {
        ProjectTreeMode::Files => {
            let mut root = DirNode::default();
            for rel in files.iter().take(20_000) {
                let mut node = &mut root;
                let mut parts = rel.split('/').peekable();
                while let Some(part) = parts.next() {
                    if parts.peek().is_none() {
                        node.files.push(part.to_string());
                    } else {
                        node = node.dirs.entry(part.to_string()).or_default();
                    }
                }
            }
            // Empty directories discovered by the scanner/watcher at every depth plus any
            // explicitly created directories from the Project view.
            let mut empty_dirs: Vec<String> = wb.index.empty_dirs().to_vec();
            empty_dirs.extend(wb.extra_dirs.iter().cloned());
            let mut scan: Vec<String> = vec![String::new()];
            scan.extend(expanded.iter().filter(|k| !k.is_empty()).cloned());
            if first_build {
                scan.extend(root.dirs.keys().cloned());
            }
            empty_dirs.extend(discover_empty_dirs(
                &wb.workspace_root,
                &scan,
                &wb.settings.indexer.excluded_dirs,
            ));
            for dir in &empty_dirs {
                let mut node = &mut root;
                for part in dir.split('/').filter(|p| !p.is_empty()) {
                    node = node.dirs.entry(part.to_string()).or_default();
                }
                node.keep = true;
            }
            let root_markup = format!(
                "<b>{}</b>  <span foreground='{muted}' size='small'>{}</span>",
                esc(&wb.detection.name),
                esc(&shorten_home(&wb.workspace_root.to_string_lossy()))
            );
            let root_iter = p.project_store.insert_with_values(
                None,
                None,
                &[
                    (COL_ICON, &folder),
                    (COL_MARKUP, &root_markup),
                    (COL_KEY, &String::new()),
                    (COL_IS_DIR, &true),
                    (COL_NAME, &wb.detection.name),
                ],
            );

            fn insert_dir(
                store: &gtk::TreeStore,
                parent: &gtk::TreeIter,
                name: &str,
                path: &str,
                node: &DirNode,
                folder: &Option<cairo::Surface>,
                file_row: &FileRowFn,
            ) {
                let mut name = name.to_string();
                let mut path = path.to_string();
                let mut node = node;
                // Compact chains of single-child directories ("cmd/server").
                while node.files.is_empty() && node.dirs.len() == 1 && !node.keep {
                    let Some((child_name, child)) = node.dirs.iter().next() else {
                        break;
                    };
                    name = format!("{name}/{child_name}");
                    path = format!("{path}/{child_name}");
                    node = child;
                }
                let iter = store.insert_with_values(
                    Some(parent),
                    None,
                    &[
                        (COL_ICON, folder),
                        (COL_MARKUP, &esc(&name)),
                        (COL_KEY, &path),
                        (COL_IS_DIR, &true),
                        (COL_NAME, &name),
                    ],
                );
                insert_children(store, &iter, &path, node, folder, file_row);
            }

            fn insert_children(
                store: &gtk::TreeStore,
                parent: &gtk::TreeIter,
                base: &str,
                node: &DirNode,
                folder: &Option<cairo::Surface>,
                file_row: &FileRowFn,
            ) {
                let mut dirs: Vec<(&String, &DirNode)> = node.dirs.iter().collect();
                dirs.sort_by_key(|(n, _)| n.to_lowercase());
                for (name, child) in dirs {
                    let path = if base.is_empty() {
                        name.clone()
                    } else {
                        format!("{base}/{name}")
                    };
                    insert_dir(store, parent, name, &path, child, folder, file_row);
                }
                let mut files: Vec<&String> = node.files.iter().collect();
                files.sort_by_key(|n| n.to_lowercase());
                for name in files {
                    let rel = if base.is_empty() {
                        name.clone()
                    } else {
                        format!("{base}/{name}")
                    };
                    file_row(Some(parent), &rel, name, None);
                }
            }

            insert_children(&p.project_store, &root_iter, "", &root, &folder, &file_row);
        }
        ProjectTreeMode::Changed | ProjectTreeMode::OpenOnly => {
            for rel in &files {
                let (dir, name) = match rel.rsplit_once('/') {
                    Some((d, n)) => (Some(d), n),
                    None => (None, rel.as_str()),
                };
                file_row(None, rel, name, dir);
            }
        }
    }

    if files.is_empty() && wb.project_tree_mode != ProjectTreeMode::Files {
        let text = match wb.project_tree_mode {
            ProjectTreeMode::Changed if wb.git_repo.is_none() => wb.l10n.t("ui-not-git"),
            ProjectTreeMode::Changed => wb.l10n.t("ui-no-changes"),
            ProjectTreeMode::OpenOnly => wb.l10n.t("ui-no-file-open"),
            ProjectTreeMode::Files => String::new(),
        };
        p.project_empty.set_text(&text);
        p.project_stack.set_visible_child_name("empty");
    } else {
        p.project_stack.set_visible_child_name("tree");
    }

    // Restore expansion state (first build: root + first level). Also expand ancestors of
    // previously expanded compacted directories so adding a sibling never collapses a subtree.
    let mut expanded_ancestors: HashSet<String> = HashSet::new();
    for key in &expanded {
        let mut cur = key.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if !expanded_ancestors.insert(parent.to_string()) {
                break;
            }
            cur = parent;
        }
    }
    let tree = &p.project_tree;
    if let Some(root) = p.project_store.iter_first() {
        if wb.project_tree_mode == ProjectTreeMode::Files {
            if let Some(root_path) = p.project_store.path(&root) {
                tree.expand_row(&root_path, false);
            }
        }
    }
    p.project_store.foreach(|model, path, iter| {
        let is_dir = model
            .value(iter, COL_IS_DIR as i32)
            .get::<bool>()
            .unwrap_or(false);
        if is_dir {
            let key = model
                .value(iter, COL_KEY as i32)
                .get::<String>()
                .unwrap_or_default();
            let depth = path.depth();
            if expanded.contains(&key)
                || expanded_ancestors.contains(&key)
                || (first_build && depth <= 2)
            {
                tree.expand_row(path, false);
            }
        }
        false
    });
    drop(wb);

    if first_build || mode_changed {
        reveal_active_in_tree(app);
    } else {
        if !selected_keys.is_empty() {
            let sel = p.project_tree.selection();
            sel.unselect_all();
            p.project_store.foreach(|model, path, iter| {
                let key = model
                    .value(iter, COL_KEY as i32)
                    .get::<String>()
                    .unwrap_or_default();
                if selected_keys.contains(&key) {
                    sel.select_path(path);
                }
                false
            });
        }
        if let Some(vscroll) = saved_vscroll {
            if let Some(adj) = p.project_tree.vadjustment() {
                let max_v = (adj.upper() - adj.page_size()).max(adj.lower());
                adj.set_value(vscroll.clamp(adj.lower(), max_v));
            }
        }
    }
}

/// Collects the leaf directories of `abs` if its subtree holds no files at all (bounded by
/// `budget` entries). Returns `false` as soon as a file is found.
fn dir_only_leaves(
    abs: &std::path::Path,
    rel: &str,
    budget: &mut usize,
    out: &mut Vec<String>,
) -> bool {
    let Ok(entries) = std::fs::read_dir(abs) else {
        return false;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        if *budget == 0 || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            return false;
        }
        *budget -= 1;
        subdirs.push(entry);
    }
    if subdirs.is_empty() {
        out.push(rel.to_string());
        return true;
    }
    let mut leaves = Vec::new();
    for entry in subdirs {
        let child = format!("{rel}/{}", entry.file_name().to_string_lossy());
        if !dir_only_leaves(&entry.path(), &child, budget, &mut leaves) {
            return false;
        }
    }
    out.extend(leaves);
    true
}

/// File-less subdirectory chains below the given workspace-relative directories.
fn discover_empty_dirs(
    root: &std::path::Path,
    parents: &[String],
    excluded: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for parent in parents.iter().take(200) {
        let dir = if parent.is_empty() {
            root.to_path_buf()
        } else {
            root.join(parent)
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten().take(2000) {
            let name = entry.file_name().to_string_lossy().to_string();
            if excluded.contains(&name) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let rel = if parent.is_empty() {
                name
            } else {
                format!("{parent}/{name}")
            };
            let mut budget = 64;
            dir_only_leaves(&entry.path(), &rel, &mut budget, &mut out);
        }
    }
    out
}

/// Expands the tree to the active editor file and selects it (autoscroll from source).
pub(crate) fn reveal_active_in_tree(app: &App) {
    let p = &app.panels;
    app.dnd.reset_selection_block();
    let Some(rel) = app.state.borrow().active_tab().map(|t| t.rel_path.clone()) else {
        p.project_tree.selection().unselect_all();
        return;
    };
    let mut found: Option<gtk::TreePath> = None;
    p.project_store.foreach(|model, path, iter| {
        let is_dir = model
            .value(iter, COL_IS_DIR as i32)
            .get::<bool>()
            .unwrap_or(true);
        let key = model
            .value(iter, COL_KEY as i32)
            .get::<String>()
            .unwrap_or_default();
        if !is_dir && key == rel {
            found = Some(path.clone());
            return true;
        }
        false
    });
    if let Some(path) = found {
        p.project_tree.expand_to_path(&path);
        p.project_tree.selection().unselect_all();
        p.project_tree.selection().select_path(&path);
        p.project_tree
            .scroll_to_cell(Some(&path), None::<&gtk::TreeViewColumn>, false, 0.0, 0.0);
    }
}

/// Collapses every folder, keeping the project root open (Ctrl+- / header button).
pub(crate) fn collapse_all(app: &App) {
    let tree = &app.panels.project_tree;
    tree.collapse_all();
    if app.state.borrow().project_tree_mode == ProjectTreeMode::Files {
        if let Some(root) = app.panels.project_store.iter_first() {
            if let Some(path) = app.panels.project_store.path(&root) {
                tree.expand_row(&path, false);
            }
        }
    }
}

/// Expands to and selects the row for workspace-relative `rel` (file or directory). Falls back
/// to the nearest compacted ancestor row (`cmd/server` for `cmd/server/x`).
pub(crate) fn select_in_tree(app: &App, rel: &str) {
    let p = &app.panels;
    app.dnd.reset_selection_block();
    let mut best: Option<(gtk::TreePath, usize)> = None;
    p.project_store.foreach(|model, path, iter| {
        let key = model
            .value(iter, COL_KEY as i32)
            .get::<String>()
            .unwrap_or_default();
        if key == rel {
            best = Some((path.clone(), usize::MAX));
            return true;
        }
        if !key.is_empty()
            && rel
                .strip_prefix(key.as_str())
                .is_some_and(|r| r.starts_with('/'))
        {
            let len = key.len();
            if best.as_ref().is_none_or(|(_, l)| len > *l) {
                best = Some((path.clone(), len));
            }
        }
        false
    });
    if let Some((path, _)) = best {
        let tree = &p.project_tree;
        tree.expand_to_path(&path);
        tree.set_cursor(&path, None::<&gtk::TreeViewColumn>, false);
        tree.selection().unselect_all();
        tree.selection().select_path(&path);
        tree.scroll_to_cell(Some(&path), None::<&gtk::TreeViewColumn>, true, 0.4, 0.0);
    }
}

fn shorten_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let h = home.to_string_lossy();
        if let Some(rest) = path.strip_prefix(h.as_ref()) {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

// ----------------------------------------------------------------------------------------
// Structure
// ----------------------------------------------------------------------------------------

fn outline_glyph(kind: OutlineKind) -> &'static str {
    match kind {
        OutlineKind::Module => "M",
        OutlineKind::Class => "C",
        OutlineKind::Struct => "S",
        OutlineKind::Interface => "I",
        OutlineKind::Trait => "T",
        OutlineKind::Enum => "E",
        OutlineKind::Impl => "◇",
        OutlineKind::Function => "ƒ",
        OutlineKind::Method => "m",
        OutlineKind::Const => "c",
        OutlineKind::Heading | OutlineKind::Section => "#",
    }
}

fn outline_color(wb: &WorkbenchState, kind: OutlineKind) -> String {
    let s = &wb.theme.syntax;
    match kind {
        OutlineKind::Function | OutlineKind::Method => s.function.clone(),
        OutlineKind::Class | OutlineKind::Struct | OutlineKind::Interface | OutlineKind::Trait => {
            s.type_name.clone()
        }
        OutlineKind::Enum | OutlineKind::Const => s.constant.clone(),
        OutlineKind::Module | OutlineKind::Impl | OutlineKind::Heading | OutlineKind::Section => {
            s.keyword.clone()
        }
    }
}

pub(crate) fn refresh_structure(app: &App) {
    // Debounced after typing: the place for the O(file) fold recomputation.
    {
        let mut wb = app.state.borrow_mut();
        if let Some(tab) = wb.active_tab_mut() {
            if tab.doc.refresh_folds_if_stale() {
                drop(wb);
                app.editor.canvas.queue_draw();
            }
        }
    }
    let wb = app.state.borrow();
    let p = &app.panels;
    p.structure_store.clear();
    let Some(tab) = wb.active_tab() else {
        p.structure_page.set_visible_child_name("empty");
        return;
    };
    let outline = tab.doc.outline();
    if outline.is_empty() {
        p.structure_page.set_visible_child_name("empty");
        return;
    }
    let muted = wb.theme.ui.text_muted.clone();
    let none: Option<cairo::Surface> = None;
    fn add(
        wb: &WorkbenchState,
        store: &gtk::TreeStore,
        parent: Option<&gtk::TreeIter>,
        items: &[glcode_editor::OutlineItem],
        muted: &str,
        none: &Option<cairo::Surface>,
        budget: &mut usize,
    ) {
        for item in items {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let mut markup = format!(
                "<span foreground='{}' weight='bold'>{}</span>  {}",
                outline_color(wb, item.kind),
                outline_glyph(item.kind),
                esc(&item.name)
            );
            if let Some(d) = item.detail.as_deref().filter(|d| !d.is_empty()) {
                markup.push_str(&format!(
                    "  <span foreground='{muted}' size='small'>{}</span>",
                    esc(d)
                ));
            }
            let iter = store.insert_with_values(
                parent,
                None,
                &[
                    (COL_ICON, none),
                    (COL_MARKUP, &markup),
                    (COL_KEY, &(item.start_line + 1).to_string()),
                    (COL_IS_DIR, &!item.children.is_empty()),
                    (COL_NAME, &item.name),
                ],
            );
            add(wb, store, Some(&iter), &item.children, muted, none, budget);
        }
    }
    let mut budget = 2000usize;
    add(
        &wb,
        &p.structure_store,
        None,
        &outline,
        &muted,
        &none,
        &mut budget,
    );
    p.structure_tree.expand_all();
    p.structure_page.set_visible_child_name("tree");
}

// ----------------------------------------------------------------------------------------
// Endpoints, TODO, Problems
// ----------------------------------------------------------------------------------------

fn two_line_row(top: &gtk::Box, bottom_text: &str) -> gtk::Box {
    let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
    v.set_margin_start(12);
    v.set_margin_end(10);
    v.set_margin_top(6);
    v.set_margin_bottom(6);
    v.pack_start(top, false, false, 0);
    v.pack_start(
        &ellipsized(bottom_text, &["glc-muted", "glc-small"]),
        false,
        false,
        0,
    );
    v
}

fn method_variant(method: &str) -> &'static str {
    match method.to_ascii_uppercase().as_str() {
        "GET" => "glc-success",
        "POST" => "glc-info",
        "PUT" | "PATCH" => "glc-warning",
        "DELETE" => "glc-error",
        _ => "glc-accent",
    }
}

pub(crate) fn refresh_endpoints(app: &App) {
    let wb = app.state.borrow();
    let list = &app.panels.endpoints_list;
    clear_list(list);
    for ep in &wb.index.metadata().endpoints {
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        top.pack_start(
            &pill(&ep.method.to_uppercase(), method_variant(&ep.method)),
            false,
            false,
            0,
        );
        top.pack_start(&ellipsized(&ep.path, &["glc-mono"]), true, true, 0);
        let location = format!("{}:{}", ep.rel_path, ep.line);
        let bottom = if ep.handler.is_empty() || ep.handler == ep.rel_path {
            format!("{} · {location}", ep.framework)
        } else {
            format!("{} · {} · {location}", ep.handler, ep.framework)
        };
        let key = format!("{}:{}", ep.rel_path, ep.line);
        list.add(&row_with(&two_line_row(&top, &bottom), &key, Some(&bottom)));
    }
    list.show_all();
}

pub(crate) fn refresh_todos(app: &App) {
    let wb = app.state.borrow();
    let list = &app.panels.todo_list;
    clear_list(list);
    for td in &wb.todos {
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let variant = if td.tag.eq_ignore_ascii_case("FIXME") || td.tag.eq_ignore_ascii_case("BUG")
        {
            "glc-error"
        } else {
            "glc-info"
        };
        top.pack_start(&pill(&td.tag, variant), false, false, 0);
        top.pack_start(&ellipsized(td.text.trim(), &[]), true, true, 0);
        let loc = format!("{}:{}", td.rel_path, td.line);
        list.add(&row_with(
            &two_line_row(&top, &loc),
            &loc,
            Some(td.text.trim()),
        ));
    }
    list.show_all();
}

pub(crate) fn refresh_bookmarks(app: &Rc<App>) {
    let bookmarks = app.state.borrow().bookmarks.clone();
    let list = &app.panels.bookmarks_list;
    clear_list(list);
    let scale = list.scale_factor();
    let muted = app.state.borrow().theme.ui.text_muted.clone();
    for bm in bookmarks {
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let badge_txt = bm
            .mnemonic
            .map(|c| format!("[{c}]"))
            .unwrap_or_else(|| "★".into());
        top.pack_start(&pill(&badge_txt, "glc-warning"), false, false, 0);
        let title = if bm.label.is_empty() {
            bm.rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&bm.rel_path)
                .to_string()
        } else {
            bm.label.clone()
        };
        top.pack_start(&ellipsized(&title, &[]), true, true, 0);

        let del = gtk::Button::new();
        add_class(&del, "glc-tiny");
        del.set_relief(gtk::ReliefStyle::None);
        del.set_can_focus(false);
        del.add(&icon_image(IconId::Close, &muted, 11, scale));
        {
            let app = Rc::clone(app);
            let rel = bm.rel_path.clone();
            let line = bm.line;
            del.connect_clicked(move |_| {
                app.state.borrow_mut().remove_bookmark(&rel, line);
                refresh_bookmarks(&app);
                app.editor.canvas.queue_draw();
            });
        }
        top.pack_end(&del, false, false, 0);

        let loc = format!("{}:{}", bm.rel_path, bm.line);
        list.add(&row_with(&two_line_row(&top, &loc), &loc, Some(&loc)));
    }
    list.show_all();
}

pub(crate) fn refresh_usages(app: &App) {
    let wb = app.state.borrow();
    let list = &app.panels.usages_list;
    clear_list(list);
    if wb.last_usages.is_empty() {
        app.panels.usages_header.set_text("");
    } else {
        app.panels.usages_header.set_text(&format!(
            "USAGES OF `{}` ({})",
            wb.last_usages_symbol,
            wb.last_usages.len()
        ));
    }
    for u in &wb.last_usages {
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.set_margin_start(12);
        h.set_margin_end(10);
        h.set_margin_top(4);
        h.set_margin_bottom(4);
        let variant = match u.kind {
            crate::code_sense::UsageKind::Declaration => "glc-accent",
            crate::code_sense::UsageKind::Write => "glc-warning",
            crate::code_sense::UsageKind::Call => "glc-success",
            _ => "glc-info",
        };
        h.pack_start(&pill(u.kind.label(), variant), false, false, 0);
        h.pack_start(
            &ellipsized(u.line_text.trim(), &["glc-mono"]),
            true,
            true,
            0,
        );
        let loc = format!("{}:{}", u.rel_path, u.line);
        h.pack_end(&label(&loc, &["glc-muted", "glc-small"]), false, false, 0);
        list.add(&row_with(&h, &loc, Some(u.line_text.trim())));
    }
    list.show_all();
}

pub(crate) fn refresh_problems(app: &App) -> usize {
    let wb = app.state.borrow();
    let list = &app.panels.problems_list;
    clear_list(list);
    let scale = list.scale_factor();
    let mut diags: Vec<_> = wb.diagnostics.iter().collect();
    diags.sort_by_key(|d| (severity_rank(d.severity), d.rel_path.clone(), d.line));
    for d in &diags {
        let color = match d.severity {
            DiagnosticSeverity::Error => &wb.theme.ui.error,
            DiagnosticSeverity::Warning => &wb.theme.ui.warning,
            _ => &wb.theme.ui.info,
        };
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        h.set_margin_start(12);
        h.set_margin_end(10);
        h.set_margin_top(5);
        h.set_margin_bottom(5);
        let icon = icon_image(IconId::AlertTriangle, color, 16, scale);
        icon.set_valign(gtk::Align::Start);
        h.pack_start(&icon, false, false, 0);
        let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
        v.pack_start(&ellipsized(&d.message, &[]), false, false, 0);
        let code = d
            .code
            .as_deref()
            .map(|c| format!(" [{c}]"))
            .unwrap_or_default();
        let meta = format!("{}:{} · {}{}", d.rel_path, d.line, d.source, code);
        v.pack_start(
            &ellipsized(&meta, &["glc-muted", "glc-small"]),
            false,
            false,
            0,
        );
        h.pack_start(&v, true, true, 0);
        let key = format!("{}:{}", d.rel_path, d.line);
        list.add(&row_with(&h, &key, Some(&d.message)));
    }
    list.show_all();
    diags.len()
}

fn severity_rank(s: DiagnosticSeverity) -> u8 {
    match s {
        DiagnosticSeverity::Error => 0,
        DiagnosticSeverity::Warning => 1,
        DiagnosticSeverity::Info => 2,
        DiagnosticSeverity::Hint => 3,
    }
}

// ----------------------------------------------------------------------------------------
// Run output
// ----------------------------------------------------------------------------------------

pub(crate) fn refresh_run(app: &App) {
    let wb = app.state.borrow();
    app.panels
        .run_stop_btn
        .set_sensitive(app.run_proc.is_running());
    let active_summary = wb
        .active_run_config_id
        .as_deref()
        .and_then(|id| wb.find_run_configuration(id))
        .map(|cfg| format!("{} — {}", cfg.name, cfg.command_preview()))
        .unwrap_or_default();
    app.panels.run_cmd_label.set_text(&active_summary);
    let Some(buf) = app.panels.run_view.buffer() else {
        return;
    };
    let tags = buf.tag_table();
    let ensure = |name: &str, color: &str| {
        if let Some(tags) = tags.as_ref() {
            match tags.lookup(name) {
                Some(tag) => tag.set_foreground(Some(color)),
                None => {
                    let tag = gtk::TextTag::new(Some(name));
                    tag.set_foreground(Some(color));
                    tags.add(&tag);
                }
            }
        }
    };
    ensure("ok", &wb.theme.ui.success);
    ensure("fail", &wb.theme.ui.error);
    ensure("muted", &wb.theme.ui.text_muted);
    ensure("warn", &wb.theme.ui.warning);

    let out = wb.last_run_output.as_str();
    if out.is_empty() {
        buf.set_text("");
        insert_tagged(&buf, &wb.l10n.t("ui-empty-run"), Some("muted"));
        app.panels.run_rendered.set((0, 0));
        return;
    }
    // Append only what is new when the output just grew; rebuild when it was replaced,
    // cleared or truncated at the front.
    let head_fp = |s: &str| {
        use std::hash::{Hash, Hasher};
        let mut end = s.len().min(256);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s[..end].hash(&mut h);
        h.finish()
    };
    let (rendered_len, rendered_fp) = app.panels.run_rendered.get();
    let fp = head_fp(out);
    // Same beginning and at least as long as what is shown: the output only grew.
    let start = if rendered_len > 0
        && rendered_len <= out.len()
        && out.is_char_boundary(rendered_len)
        && rendered_fp == fp
    {
        rendered_len
    } else {
        buf.set_text("");
        0
    };
    app.panels.run_rendered.set((out.len(), fp));
    for line in out[start..].lines() {
        let trimmed = line.trim_start();
        let tag = if trimmed.starts_with("--- FAIL")
            || trimmed.starts_with("FAIL")
            || trimmed.starts_with("panic")
            || trimmed.starts_with("Blocked")
            || trimmed.contains("error:")
        {
            Some("fail")
        } else if trimmed.starts_with("--- PASS")
            || trimmed.starts_with("ok ")
            || trimmed.starts_with("PASS")
            || trimmed.contains("[exit 0 ")
        {
            Some("ok")
        } else if trimmed.starts_with("[exit") || trimmed.starts_with("=== RUN") {
            Some("muted")
        } else if trimmed.starts_with("warning") {
            Some("warn")
        } else {
            None
        };
        insert_tagged(&buf, &format!("{line}\n"), tag);
    }
}

fn insert_tagged(buf: &gtk::TextBuffer, text: &str, tag: Option<&str>) {
    let start_offset = buf.end_iter().offset();
    let mut end = buf.end_iter();
    buf.insert(&mut end, text);
    if let Some(tag) = tag {
        let start = buf.iter_at_offset(start_offset);
        buf.apply_tag_by_name(tag, &start, &buf.end_iter());
    }
}

// ----------------------------------------------------------------------------------------
// Git
// ----------------------------------------------------------------------------------------

pub(crate) fn refresh_git(app: &Rc<App>) {
    if app.is_tool_visible(super::BottomTool::Git) {
        app.panels.git_panel.refresh(app);
    } else {
        app.panels.git_panel.mark_dirty();
        if app.is_tool_visible(super::BottomTool::Commit) {
            app.panels.git_panel.refresh_commit_tab(app);
        }
    }
}

// ----------------------------------------------------------------------------------------
// Database
// ----------------------------------------------------------------------------------------

pub(crate) fn refresh_db(app: &Rc<App>) {
    app.panels.db_panel.refresh(app);
}

// ----------------------------------------------------------------------------------------
// Services (Docker, Kubernetes, AI agents, plugins)
// ----------------------------------------------------------------------------------------

fn service_row(
    icon: IconId,
    color: &str,
    scale: i32,
    title: &str,
    detail: &str,
    badge: Option<(&str, &str)>,
) -> gtk::Box {
    let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    h.set_margin_start(14);
    h.set_margin_end(14);
    h.set_margin_top(5);
    h.set_margin_bottom(5);
    h.pack_start(&icon_image(icon, color, 16, scale), false, false, 0);
    h.pack_start(&label(title, &["glc-bold"]), false, false, 0);
    h.pack_start(
        &ellipsized(detail, &["glc-muted", "glc-small"]),
        true,
        true,
        0,
    );
    if let Some((text, variant)) = badge {
        h.pack_end(&pill(text, variant), false, false, 0);
    }
    h
}

pub(crate) fn refresh_services(app: &Rc<App>) {
    let wb = app.state.borrow();
    let b = &app.panels.services_box;
    for child in b.children() {
        b.remove(&child);
    }
    let scale = b.scale_factor();
    let muted = wb.theme.ui.text_muted.clone();
    let t = |k: &str| wb.l10n.t(k);

    // Quick jump buttons to the dedicated interactive tool windows
    let quick_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    quick_bar.set_margin_start(12);
    quick_bar.set_margin_end(12);
    quick_bar.set_margin_top(8);
    quick_bar.set_margin_bottom(4);
    for (icon, key, tool) in [
        (IconId::Container, "panel-docker", super::BottomTool::Docker),
        (IconId::Sparkles, "panel-agents", super::BottomTool::Agents),
        (
            IconId::Cloud,
            "panel-integrations",
            super::BottomTool::Integrations,
        ),
    ] {
        let btn = gtk::Button::new();
        add_class(&btn, "glc-outline");
        add_class(&btn, "glc-small");
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        h.pack_start(
            &icon_image(icon, &wb.theme.ui.accent, 14, scale),
            false,
            false,
            0,
        );
        h.pack_start(&gtk::Label::new(Some(&t(key))), false, false, 0);
        btn.add(&h);
        let app_c = Rc::clone(app);
        btn.connect_clicked(move |_| app_c.show_bottom(tool, false));
        quick_bar.pack_start(&btn, false, false, 0);
    }
    b.pack_start(&quick_bar, false, false, 0);

    b.pack_start(&section_header(&t("ui-docker-compose")), false, false, 0);
    match wb.docker_compose.as_ref() {
        Some(comp) if !comp.services.is_empty() => {
            for s in &comp.services {
                let detail = format!(
                    "{} · line {}",
                    s.image.clone().unwrap_or_else(|| "build".into()),
                    s.line
                );
                b.pack_start(
                    &service_row(
                        IconId::Container,
                        &wb.theme.ui.info,
                        scale,
                        &s.name,
                        &detail,
                        None,
                    ),
                    false,
                    false,
                    0,
                );
            }
        }
        _ => {
            let l = label(&t("ui-no-compose"), &["glc-muted"]);
            l.set_margin_start(14);
            b.pack_start(&l, false, false, 2);
        }
    }

    b.pack_start(&section_header(&t("ui-kubernetes")), false, false, 0);
    match wb.k8s_config.as_ref() {
        Some(kc) => {
            let ctx = kc.current_context.clone().unwrap_or_else(|| "-".into());
            let detail = format!(
                "namespace {} · {} contexts",
                kc.current_namespace(),
                kc.contexts.len()
            );
            b.pack_start(
                &service_row(
                    IconId::Cluster,
                    &wb.theme.ui.accent,
                    scale,
                    &ctx,
                    &detail,
                    None,
                ),
                false,
                false,
                0,
            );
        }
        None => {
            let l = label(&t("ui-no-kubeconfig"), &["glc-muted"]);
            l.set_margin_start(14);
            b.pack_start(&l, false, false, 2);
        }
    }

    b.pack_start(&section_header(&t("panel-agents")), false, false, 0);
    let not_installed = t("ui-not-installed");
    for h in &wb.ai_harnesses {
        let (detail, badge) = match h.installed_path.as_deref() {
            Some(path) => (
                format!(
                    "{} · {}",
                    h.binary,
                    h.version.clone().unwrap_or_else(|| path.to_string())
                ),
                ("✓", "glc-success"),
            ),
            None => (h.binary.clone(), (not_installed.as_str(), "")),
        };
        let color = if h.installed_path.is_some() {
            wb.theme.ui.accent.as_str()
        } else {
            muted.as_str()
        };
        b.pack_start(
            &service_row(
                IconId::Sparkles,
                color,
                scale,
                h.kind.display_name(),
                &detail,
                Some(badge),
            ),
            false,
            false,
            0,
        );
    }

    let mut plugins = wb.plugin_host.list_plugins();
    plugins.sort_by(|a, b| {
        a.builtin.cmp(&b.builtin).then_with(|| {
            a.manifest
                .name
                .to_ascii_lowercase()
                .cmp(&b.manifest.name.to_ascii_lowercase())
        })
    });
    let enabled_plugins = plugins
        .iter()
        .filter(|p| p.state == PluginState::Enabled)
        .count();

    let plugins_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    plugins_hdr.set_margin_end(12);
    plugins_hdr.pack_start(
        &section_header(&format!(
            "{}  {}/{}",
            t("ui-plugins"),
            enabled_plugins,
            plugins.len()
        )),
        true,
        true,
        0,
    );
    let manage_btn = gtk::Button::new();
    add_class(&manage_btn, "glc-outline");
    add_class(&manage_btn, "glc-small");
    manage_btn.set_valign(gtk::Align::Center);
    manage_btn.set_margin_top(6);
    let manage_inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    manage_inner.pack_start(
        &icon_image(IconId::Puzzle, &wb.theme.ui.accent, 13, scale),
        false,
        false,
        0,
    );
    manage_inner.pack_start(
        &gtk::Label::new(Some(&t("plugins-manage"))),
        false,
        false,
        0,
    );
    manage_btn.add(&manage_inner);
    {
        let app_c = Rc::clone(app);
        manage_btn.connect_clicked(move |_| {
            super::plugins_dialog::show_plugins_dialog(&app_c, None);
        });
    }
    plugins_hdr.pack_end(&manage_btn, false, false, 0);
    b.pack_start(&plugins_hdr, false, false, 0);

    let enabled_txt = t("plugins-enabled");
    let disabled_txt = t("plugins-disabled");
    let bundled_txt = t("plugins-bundled");
    let installed_txt = t("plugins-user-installed");
    let accent = wb.theme.ui.accent.clone();

    for pl in plugins {
        let is_enabled = pl.state == PluginState::Enabled;
        let origin = if pl.builtin {
            &bundled_txt
        } else {
            &installed_txt
        };
        let badge = if is_enabled {
            (enabled_txt.as_str(), "glc-success")
        } else {
            (disabled_txt.as_str(), "")
        };
        let row_box = service_row(
            IconId::Puzzle,
            if is_enabled { &accent } else { &muted },
            scale,
            &pl.manifest.name,
            &format!("{} · v{} · {origin}", pl.manifest.id, pl.manifest.version),
            Some(badge),
        );
        if !is_enabled {
            add_class(&row_box, "glc-plugin-disabled");
        }
        let row_btn = gtk::Button::new();
        row_btn.set_relief(gtk::ReliefStyle::None);
        row_btn.add(&row_box);
        {
            let app_c = Rc::clone(app);
            let plugin_id = pl.manifest.id.clone();
            row_btn.connect_clicked(move |_| {
                super::plugins_dialog::show_plugins_dialog(&app_c, Some(&plugin_id));
            });
        }
        b.pack_start(&row_btn, false, false, 0);
    }
    b.show_all();
}

// ----------------------------------------------------------------------------------------
// Signal wiring
// ----------------------------------------------------------------------------------------

fn open_key(app: &Rc<App>, key: &str) {
    if let Some((rel, line)) = key.rsplit_once(':') {
        app.open_file(rel, line.parse().ok());
    } else if !key.is_empty() {
        app.open_file(key, None);
    }
}

pub(crate) fn connect(app: &Rc<App>) {
    let p = &app.panels;
    {
        let app = Rc::clone(app);
        p.project_mode.connect_changed(move |c| {
            let mode = match c.active_id().as_deref() {
                Some("changed") => ProjectTreeMode::Changed,
                Some("open") => ProjectTreeMode::OpenOnly,
                _ => ProjectTreeMode::Files,
            };
            let changed = {
                let mut wb = app.state.borrow_mut();
                let changed = wb.project_tree_mode != mode;
                wb.project_tree_mode = mode;
                changed
            };
            if changed {
                let already_refreshed =
                    if matches!(mode, ProjectTreeMode::Changed | ProjectTreeMode::Files) {
                        app.sync_external_changes_now()
                    } else {
                        false
                    };
                if !already_refreshed {
                    refresh_project_tree(&app);
                }
            }
        });
    }
    {
        let app = Rc::clone(app);
        p.project_tree.connect_row_activated(move |tree, path, _| {
            let store = &app.panels.project_store;
            let Some(iter) = store.iter(path) else { return };
            let is_dir = store
                .value(&iter, COL_IS_DIR as i32)
                .get::<bool>()
                .unwrap_or(false);
            let key = store
                .value(&iter, COL_KEY as i32)
                .get::<String>()
                .unwrap_or_default();
            if is_dir {
                if tree.row_expanded(path) {
                    tree.collapse_row(path);
                } else {
                    tree.expand_row(path, false);
                }
            } else if !key.is_empty() {
                app.open_file(&key, None);
            }
        });
    }
    {
        let app = Rc::clone(app);
        p.project_tree
            .connect_button_release_event(move |tree, ev| {
                let plain = !ev
                    .state()
                    .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK);
                if ev.button() != 1 || !plain {
                    return glib::Propagation::Proceed;
                }
                let (x, y) = ev.position();
                let Some((Some(path), _, _, _)) = tree.path_at_pos(x as i32, y as i32) else {
                    return glib::Propagation::Proceed;
                };
                let store = &app.panels.project_store;
                let Some(iter) = store.iter(&path) else {
                    return glib::Propagation::Proceed;
                };
                let is_dir = store
                    .value(&iter, COL_IS_DIR as i32)
                    .get::<bool>()
                    .unwrap_or(true);
                let key = store
                    .value(&iter, COL_KEY as i32)
                    .get::<String>()
                    .unwrap_or_default();
                if !is_dir && !key.is_empty() {
                    let app = Rc::clone(&app);
                    glib::idle_add_local_once(move || {
                        app.open_file(&key, None);
                        app.panels.project_tree.grab_focus();
                    });
                }
                glib::Propagation::Proceed
            });
    }
    {
        let app = Rc::clone(app);
        p.structure_tree.connect_row_activated(move |_, path, _| {
            let store = &app.panels.structure_store;
            let Some(iter) = store.iter(path) else { return };
            let key = store
                .value(&iter, COL_KEY as i32)
                .get::<String>()
                .unwrap_or_default();
            if let Ok(line) = key.parse::<u32>() {
                app.state.borrow_mut().jump_active_to_line(line);
                app.after_cursor_move(true);
                app.editor.canvas.grab_focus();
            }
        });
    }
    for list in [
        &p.endpoints_list,
        &p.bookmarks_list,
        &p.todo_list,
        &p.problems_list,
        &p.usages_list,
    ] {
        let app = Rc::clone(app);
        list.connect_row_activated(move |_, row| open_key(&app, &row.widget_name()));
    }
    p.git_panel.connect(app);
    p.db_panel.connect(app);
    p.docker_panel.connect(app);
    p.agents_panel.connect(app);
    p.integrations_panel.connect(app);
    {
        let app = Rc::clone(app);
        p.run_rerun_btn.connect_clicked(move |_| app.run_selected());
    }
    {
        let app = Rc::clone(app);
        p.run_stop_btn.connect_clicked(move |_| app.stop_running());
    }
    {
        let app = Rc::clone(app);
        p.run_edit_btn
            .connect_clicked(move |_| super::run_config_dialog::show_run_config_dialog(&app, None));
    }
    {
        let app = Rc::clone(app);
        p.run_clear_btn.connect_clicked(move |_| {
            app.state.borrow_mut().last_run_output.clear();
            refresh_run(&app);
        });
    }
}
