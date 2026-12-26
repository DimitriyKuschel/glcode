//! Project view context menu (right click, Menu key) and the actions behind it:
//! New File / Directory (also Alt+Insert), Cut / Copy / Paste (interoperable with desktop file
//! managers through `x-special/gnome-copied-files` and `text/uri-list`), Copy Path, Find in
//! Files scoped to a directory, Rename (Shift+F6), Delete to Trash, Run, Open In (also a browser,
//! over the built-in web server), Git Add / Rollback and Reload from Disk. Every listed item is
//! backed by a working action.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use gtk::prelude::*;

use super::assets::icon_image;
use super::git_branch_popup;
use super::git_dialogs;
use super::panels::{self, COL_IS_DIR, COL_KEY};
use super::prompt::{self, PromptSpec};
use super::refactor_preview::{self, Choice};
use super::style::{add_class, file_type_color};
use super::{find, App, BottomTool};
use crate::fileops::TransferMode;
use crate::icons::IconId;
use glcode_core::web_server;
use glcode_index::refactor::{MovePlan, PathMove};

/// A selected Project view row: workspace-relative path (`""` = project root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub rel: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Copy)]
enum PathKind {
    Absolute,
    FromRoot,
    FileName,
}

#[derive(Debug, Clone, Copy)]
enum OpenIn {
    FileManager,
    Terminal,
    DefaultApp,
    Browser,
}

thread_local! {
    /// Keeps the popped-up menu alive until the next one replaces it.
    static ACTIVE_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

const GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";

// ----------------------------------------------------------------------------------------
// Selection helpers
// ----------------------------------------------------------------------------------------

pub(crate) fn parent_rel(rel: &str) -> String {
    rel.rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default()
}

pub(crate) fn display_name(app: &App, rel: &str) -> String {
    if rel.is_empty() {
        app.state.borrow().detection.name.clone()
    } else {
        rel.rsplit('/').next().unwrap_or(rel).to_string()
    }
}

/// Selected rows, with entries nested inside another selected directory removed.
pub(crate) fn selected_targets(app: &App) -> Vec<Target> {
    let store = &app.panels.project_store;
    let (paths, _) = app.panels.project_tree.selection().selected_rows();
    let mut targets: Vec<Target> = paths
        .iter()
        .filter_map(|p| store.iter(p))
        .map(|it| Target {
            rel: store
                .value(&it, COL_KEY as i32)
                .get::<String>()
                .unwrap_or_default(),
            is_dir: store
                .value(&it, COL_IS_DIR as i32)
                .get::<bool>()
                .unwrap_or(false),
        })
        .collect();
    let dirs: Vec<String> = targets
        .iter()
        .filter(|t| t.is_dir)
        .map(|t| t.rel.clone())
        .collect();
    targets.retain(|t| {
        !dirs.iter().any(|d| {
            *d != t.rel
                && (d.is_empty()
                    || t.rel
                        .strip_prefix(d.as_str())
                        .is_some_and(|r| r.starts_with('/')))
        })
    });
    targets
}

/// Directory that New / Paste / Find act on for the current selection.
fn context_dir(targets: &[Target]) -> String {
    match targets {
        [t] if t.is_dir => t.rel.clone(),
        [t] => parent_rel(&t.rel),
        _ => String::new(),
    }
}

fn rels(targets: &[Target]) -> Vec<String> {
    targets.iter().map(|t| t.rel.clone()).collect()
}

// ----------------------------------------------------------------------------------------
// Menu construction
// ----------------------------------------------------------------------------------------

struct Look {
    scale: i32,
    muted: String,
    success: String,
}

fn menu_item(
    look: &Look,
    icon: Option<(IconId, &str)>,
    label: &str,
    mnemonic: bool,
    accel: Option<&str>,
) -> gtk::MenuItem {
    let item = gtk::MenuItem::new();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    match icon {
        Some((id, color)) => {
            row.pack_start(&icon_image(id, color, 16, look.scale), false, false, 0)
        }
        None => {
            let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            slot.set_size_request(16, 16);
            row.pack_start(&slot, false, false, 0);
        }
    }
    let lbl = if mnemonic {
        let l = gtk::Label::with_mnemonic(label);
        l.set_mnemonic_widget(Some(&item));
        l
    } else {
        gtk::Label::new(Some(label))
    };
    lbl.set_xalign(0.0);
    row.pack_start(&lbl, true, true, 0);
    if let Some(text) = accel {
        let al = gtk::Label::new(Some(text));
        add_class(&al, "glc-accel");
        al.set_ellipsize(pango::EllipsizeMode::Middle);
        al.set_max_width_chars(34);
        row.pack_end(&al, false, false, 0);
    }
    item.add(&row);
    item
}

fn new_menu() -> gtk::Menu {
    let menu = gtk::Menu::new();
    add_class(&menu, "glc-context-menu");
    menu.set_reserve_toggle_size(false);
    menu
}

/// Runs `f` once the menu has closed and released its grab (dialogs and popups need focus).
fn on_activate(item: &gtk::MenuItem, app: &Rc<App>, f: impl Fn(&Rc<App>) + 'static) {
    let app = Rc::clone(app);
    let f = Rc::new(f);
    item.connect_activate(move |_| {
        let app = Rc::clone(&app);
        let f = Rc::clone(&f);
        glib::idle_add_local_once(move || f(&app));
    });
}

fn separator(menu: &gtk::Menu) {
    menu.append(&gtk::SeparatorMenuItem::new());
}

fn new_submenu(app: &Rc<App>, look: &Look, dir: &str) -> gtk::Menu {
    let t = |k: &str| app.t(k);
    let sub = new_menu();
    let file = menu_item(
        look,
        Some((IconId::FilePlus, &look.muted)),
        &t("ctx-new-file"),
        true,
        None,
    );
    {
        let dir = dir.to_string();
        on_activate(&file, app, move |app| action_new(app, &dir, false));
    }
    sub.append(&file);
    let folder = menu_item(
        look,
        Some((IconId::FolderPlus, &look.muted)),
        &t("ctx-new-dir"),
        true,
        None,
    );
    {
        let dir = dir.to_string();
        on_activate(&folder, app, move |app| action_new(app, &dir, true));
    }
    sub.append(&folder);
    sub
}

fn build_menu(app: &Rc<App>, targets: &[Target]) -> gtk::Menu {
    let t = |k: &str| app.t(k);
    let (look, has_git, markers, root_abs) = {
        let wb = app.state.borrow();
        let look = Look {
            scale: app.panels.project_tree.scale_factor(),
            muted: wb.theme.ui.text_muted.clone(),
            success: wb.theme.ui.success.clone(),
        };
        let markers = match targets {
            [one] if !one.is_dir => wb.run_markers_for(&one.rel),
            _ => Vec::new(),
        };
        (
            look,
            wb.git_repo.is_some(),
            markers,
            wb.workspace_root.clone(),
        )
    };
    let single = targets.len() <= 1;
    let has_root = targets.is_empty() || targets.iter().any(|t| t.rel.is_empty());
    let dir = context_dir(targets);
    let menu = new_menu();

    let sc = |aid: &str| {
        let s = app.shortcut_for(aid);
        (!s.is_empty()).then_some(s)
    };

    // New ▸
    if single {
        let new_sc = sc("glcode.generate");
        let new = menu_item(&look, None, &t("ctx-new"), true, new_sc.as_deref());
        new.set_submenu(Some(&new_submenu(app, &look, &dir)));
        menu.append(&new);
        separator(&menu);
    }

    // Clipboard group
    if !has_root {
        let cut_sc = sc("glcode.cut");
        let cut = menu_item(
            &look,
            Some((IconId::Scissors, &look.muted)),
            &t("ctx-cut"),
            true,
            cut_sc.as_deref(),
        );
        let tg = targets.to_vec();
        on_activate(&cut, app, move |app| action_copy(app, &tg, true));
        menu.append(&cut);
        let copy_sc = sc("glcode.copy");
        let copy = menu_item(
            &look,
            Some((IconId::Copy, &look.muted)),
            &t("ctx-copy"),
            true,
            copy_sc.as_deref(),
        );
        let tg = targets.to_vec();
        on_activate(&copy, app, move |app| action_copy(app, &tg, false));
        menu.append(&copy);
    }
    {
        let path_targets: Vec<Target> = if targets.is_empty() {
            vec![Target {
                rel: String::new(),
                is_dir: true,
            }]
        } else {
            targets.to_vec()
        };
        let copy_path = menu_item(&look, None, &t("ctx-copy-path"), true, None);
        let sub = new_menu();
        for (kind, key, accel) in [
            (PathKind::Absolute, "ctx-copy-abs", "Ctrl+Shift+C"),
            (PathKind::FromRoot, "ctx-copy-rel", "Ctrl+Alt+Shift+C"),
            (PathKind::FileName, "ctx-copy-name", ""),
        ] {
            let preview = path_text(&root_abs, app, &path_targets, kind);
            let first = preview.lines().next().unwrap_or("").to_string();
            let shown = if accel.is_empty() {
                first
            } else {
                accel.to_string()
            };
            // No tooltips on menu items: on Wayland a tooltip is itself a popup and would sit on
            // top of the popup stack, which breaks opening the next submenu.
            let item = menu_item(&look, None, &t(key), false, Some(&shown));
            let tg = path_targets.clone();
            on_activate(&item, app, move |app| action_copy_path(app, &tg, kind));
            sub.append(&item);
        }
        copy_path.set_submenu(Some(&sub));
        menu.append(&copy_path);
    }
    let paste_sc = sc("glcode.paste");
    let paste = menu_item(
        &look,
        Some((IconId::Paste, &look.muted)),
        &t("ctx-paste"),
        true,
        paste_sc.as_deref(),
    );
    paste.set_sensitive(clipboard_has_files());
    {
        let dir = dir.clone();
        on_activate(&paste, app, move |app| action_paste(app, &dir));
    }
    menu.append(&paste);
    separator(&menu);

    // Search
    let find_sc = sc("glcode.findInFiles");
    let find_item = menu_item(
        &look,
        Some((IconId::Search, &look.muted)),
        &t("ctx-find"),
        true,
        find_sc.as_deref(),
    );
    {
        let scope = if single { dir.clone() } else { String::new() };
        on_activate(&find_item, app, move |app| find::open(app, &scope, None));
    }
    menu.append(&find_item);
    separator(&menu);

    // Refactor-ish group
    if !has_root {
        if let [one] = targets {
            let ren_sc = sc("glcode.rename");
            let rename = menu_item(
                &look,
                Some((IconId::Pencil, &look.muted)),
                &t("ctx-rename"),
                true,
                ren_sc.as_deref(),
            );
            let one = one.clone();
            on_activate(&rename, app, move |app| action_rename(app, &one));
            menu.append(&rename);
        }
        let delete = menu_item(
            &look,
            Some((IconId::Trash, &look.muted)),
            &t("ctx-delete"),
            true,
            Some("Delete"),
        );
        let tg = targets.to_vec();
        on_activate(&delete, app, move |app| action_delete(app, &tg));
        menu.append(&delete);
        separator(&menu);
    }

    // Run
    if !markers.is_empty() {
        if markers.len() == 1 {
            let m = &markers[0];
            let label = app
                .state
                .borrow()
                .l10n
                .t_args("ctx-run-target", &[("name", &m.display_name)]);
            let item = menu_item(
                &look,
                Some((IconId::Play, &look.success)),
                &label,
                false,
                None,
            );
            let id = m.id.clone();
            on_activate(&item, app, move |app| app.run_marker(&id));
            menu.append(&item);
        } else {
            let run = menu_item(
                &look,
                Some((IconId::Play, &look.success)),
                &t("ctx-run"),
                true,
                None,
            );
            let sub = new_menu();
            for m in markers.iter().take(24) {
                let item = menu_item(
                    &look,
                    Some((IconId::Play, &look.success)),
                    &m.display_name,
                    false,
                    Some(&format!(":{}", m.line)),
                );
                let id = m.id.clone();
                on_activate(&item, app, move |app| app.run_marker(&id));
                sub.append(&item);
            }
            run.set_submenu(Some(&sub));
            menu.append(&run);
        }
        separator(&menu);
    }

    // Open In ▸
    if single {
        let target = targets.first().cloned().unwrap_or(Target {
            rel: String::new(),
            is_dir: true,
        });
        let open_in = menu_item(
            &look,
            Some((IconId::ExternalLink, &look.muted)),
            &t("ctx-open-in"),
            true,
            None,
        );
        let sub = new_menu();
        let mut entries = vec![
            (OpenIn::FileManager, IconId::Folder, "ctx-open-files"),
            (OpenIn::Terminal, IconId::Terminal, "ctx-open-terminal"),
        ];
        if !target.is_dir {
            entries.push((OpenIn::DefaultApp, IconId::ExternalLink, "ctx-open-default"));
        }
        if !target.is_dir && web_server::is_previewable(Path::new(&target.rel)) {
            entries.push((OpenIn::Browser, IconId::ExternalLink, "ctx-open-browser"));
        }
        for (kind, icon, key) in entries {
            let item = menu_item(&look, Some((icon, &look.muted)), &t(key), false, None);
            let tg = target.clone();
            if matches!(
                kind,
                OpenIn::FileManager | OpenIn::DefaultApp | OpenIn::Browser
            ) {
                // Run directly during `activate` while the Wayland/X11 event serial &
                // timestamp are still live so `xdg_activation_v1` raises the external window.
                let app = Rc::clone(app);
                item.connect_activate(move |_| action_open_in(&app, &tg, kind));
            } else {
                on_activate(&item, app, move |app| action_open_in(app, &tg, kind));
            }
            sub.append(&item);
        }
        open_in.set_submenu(Some(&sub));
        menu.append(&open_in);
        separator(&menu);
    }

    // Git ▸ (full JetBrains-equivalent Git submenu) and reload
    if has_git {
        let git_targets: Vec<Target> = if targets.is_empty() {
            vec![Target {
                rel: String::new(),
                is_dir: true,
            }]
        } else {
            targets.to_vec()
        };
        let primary_rel = git_targets
            .first()
            .map(|t| t.rel.clone())
            .unwrap_or_default();
        let git = menu_item(
            &look,
            Some((IconId::GitBranch, &look.muted)),
            &t("ctx-git"),
            true,
            None,
        );
        let sub = new_menu();

        // Commit / Add / Unstage
        let commit_item = menu_item(
            &look,
            Some((IconId::GitCommit, &look.muted)),
            &t("git-ctx-commit"),
            false,
            sc("glcode.gitCommit").as_deref(),
        );
        on_activate(&commit_item, app, |app| {
            app.show_bottom(BottomTool::Git, false);
            app.panels.git_panel.show_commit_tab(app);
        });
        sub.append(&commit_item);

        let add = menu_item(
            &look,
            Some((IconId::Plus, &look.muted)),
            &t("ctx-git-add"),
            true,
            sc("glcode.gitAdd").as_deref(),
        );
        {
            let tg = git_targets.clone();
            on_activate(&add, app, move |app| action_git_add(app, &tg));
        }
        sub.append(&add);

        let unstage = menu_item(
            &look,
            Some((IconId::Minus, &look.muted)),
            &t("git-ctx-unstage"),
            false,
            None,
        );
        {
            let tg = git_targets.clone();
            on_activate(&unstage, app, move |app| action_git_unstage(app, &tg));
        }
        sub.append(&unstage);

        separator(&sub);

        // Diff / Compare / History / Rollback
        let show_diff = menu_item(
            &look,
            Some((IconId::GitDiff, &look.muted)),
            &t("git-show-diff"),
            false,
            sc("glcode.gitDiff").as_deref(),
        );
        {
            let rel = primary_rel.clone();
            on_activate(&show_diff, app, move |app| {
                git_dialogs::show_working_diff_dialog(
                    app,
                    (!rel.is_empty()).then_some(rel.as_str()),
                );
            });
        }
        sub.append(&show_diff);

        let cmp_rev = menu_item(&look, None, &t("git-compare-rev"), false, None);
        {
            let rel = primary_rel.clone();
            on_activate(&cmp_rev, app, move |app| {
                git_dialogs::show_history_dialog(app, &rel);
            });
        }
        sub.append(&cmp_rev);

        let cmp_br = menu_item(&look, None, &t("git-compare-branch"), false, None);
        {
            let rel = primary_rel.clone();
            on_activate(&cmp_br, app, move |app| {
                git_dialogs::show_compare_with_branch_dialog(
                    app,
                    (!rel.is_empty()).then_some(rel.as_str()),
                );
            });
        }
        sub.append(&cmp_br);

        let history = menu_item(
            &look,
            Some((IconId::History, &look.muted)),
            &t("git-show-history"),
            false,
            None,
        );
        {
            let rel = primary_rel.clone();
            on_activate(&history, app, move |app| {
                git_dialogs::show_history_dialog(app, &rel);
            });
        }
        sub.append(&history);

        let rollback = menu_item(
            &look,
            Some((IconId::Undo, &look.muted)),
            &t("ctx-git-rollback"),
            true,
            sc("glcode.gitRollback").as_deref(),
        );
        rollback.set_sensitive(
            !app.state
                .borrow()
                .git_rollback_plan(&rels(&git_targets))
                .repo_paths
                .is_empty(),
        );
        {
            let tg = git_targets;
            on_activate(&rollback, app, move |app| action_git_rollback(app, &tg));
        }
        sub.append(&rollback);

        separator(&sub);

        // Push / Pull / Fetch
        let push = menu_item(
            &look,
            Some((IconId::GitPush, &look.muted)),
            &t("git-push"),
            false,
            sc("glcode.gitPush").as_deref(),
        );
        on_activate(&push, app, git_dialogs::show_push_dialog);
        sub.append(&push);

        let pull = menu_item(
            &look,
            Some((IconId::GitPull, &look.muted)),
            &t("git-pull"),
            false,
            sc("glcode.gitPull").as_deref(),
        );
        on_activate(&pull, app, git_dialogs::show_pull_dialog);
        sub.append(&pull);

        let fetch = menu_item(
            &look,
            Some((IconId::GitFetch, &look.muted)),
            &t("git-fetch"),
            false,
            sc("glcode.gitFetch").as_deref(),
        );
        on_activate(&fetch, app, git_dialogs::action_fetch);
        sub.append(&fetch);

        separator(&sub);

        // Merge / Rebase
        let merge = menu_item(
            &look,
            Some((IconId::GitMerge, &look.muted)),
            &t("git-merge"),
            false,
            None,
        );
        on_activate(&merge, app, |app| git_dialogs::show_merge_dialog(app, None));
        sub.append(&merge);

        let rebase = menu_item(
            &look,
            Some((IconId::GitBranch, &look.muted)),
            &t("git-rebase"),
            false,
            None,
        );
        on_activate(&rebase, app, |app| {
            git_dialogs::show_rebase_dialog(app, None)
        });
        sub.append(&rebase);

        separator(&sub);

        // Branches / New Branch / New Tag / Reset HEAD
        let branches = menu_item(
            &look,
            Some((IconId::GitBranch, &look.muted)),
            &t("git-branches"),
            false,
            sc("glcode.gitBranches").as_deref(),
        );
        on_activate(&branches, app, |app| {
            git_branch_popup::show_branches_popover(app, &app.chrome.branch_btn);
        });
        sub.append(&branches);

        let new_br = menu_item(
            &look,
            Some((IconId::Plus, &look.muted)),
            &t("git-new-branch"),
            false,
            sc("glcode.gitNewBranch").as_deref(),
        );
        on_activate(&new_br, app, |app| {
            git_dialogs::show_new_branch_dialog(app, None)
        });
        sub.append(&new_br);

        let new_tag = menu_item(
            &look,
            Some((IconId::GitTag, &look.muted)),
            &t("git-new-tag"),
            false,
            None,
        );
        on_activate(&new_tag, app, |app| {
            git_dialogs::show_new_tag_dialog(app, None)
        });
        sub.append(&new_tag);

        let reset = menu_item(
            &look,
            Some((IconId::Undo, &look.muted)),
            &t("git-reset-head"),
            false,
            None,
        );
        on_activate(&reset, app, |app| {
            git_dialogs::show_reset_dialog(app, "HEAD")
        });
        sub.append(&reset);

        separator(&sub);

        // Stash / Unstash
        let stash = menu_item(
            &look,
            Some((IconId::GitStash, &look.muted)),
            &t("git-stash-changes"),
            false,
            sc("glcode.gitStash").as_deref(),
        );
        on_activate(&stash, app, git_dialogs::show_stash_dialog);
        sub.append(&stash);

        let unstash = menu_item(&look, None, &t("git-unstash-changes"), false, None);
        on_activate(&unstash, app, git_dialogs::show_unstash_dialog);
        sub.append(&unstash);

        separator(&sub);

        // Remotes / Clone
        let remotes = menu_item(
            &look,
            Some((IconId::Cloud, &look.muted)),
            &t("git-manage-remotes"),
            false,
            None,
        );
        on_activate(&remotes, app, git_dialogs::show_remotes_dialog);
        sub.append(&remotes);

        let clone = menu_item(&look, None, &t("git-clone"), false, None);
        on_activate(&clone, app, git_dialogs::show_clone_dialog);
        sub.append(&clone);

        git.set_submenu(Some(&sub));
        menu.append(&git);
    }
    {
        let reload_sc = sc("glcode.reloadFromDisk");
        let reload = menu_item(
            &look,
            Some((IconId::Refresh, &look.muted)),
            &t("ctx-reload"),
            true,
            reload_sc.as_deref(),
        );
        let tg = targets.to_vec();
        on_activate(&reload, app, move |app| action_reload(app, &tg));
        menu.append(&reload);
    }

    // Drop a trailing separator.
    let children = menu.children();
    if let Some(last) = children.last() {
        if last.is::<gtk::SeparatorMenuItem>() {
            menu.remove(last);
        }
    }
    menu.show_all();
    menu
}

fn popup(app: &App, menu: gtk::Menu, event: Option<&gdk::Event>) {
    let tree = &app.panels.project_tree;
    menu.set_attach_widget(Some(tree));
    app.dnd.reset_selection_block();
    match event {
        Some(ev) => menu.popup_at_pointer(Some(ev)),
        None => {
            let (paths, _) = tree.selection().selected_rows();
            match (paths.first(), tree.bin_window()) {
                (Some(path), Some(win)) => {
                    let col = tree.column(0);
                    let rect = tree.cell_area(Some(path), col.as_ref());
                    let anchor = gdk::Rectangle::new(rect.x() + 28, rect.y(), 1, rect.height());
                    menu.popup_at_rect(
                        &win,
                        &anchor,
                        gdk::Gravity::SouthWest,
                        gdk::Gravity::NorthWest,
                        None,
                    );
                }
                _ => menu.popup_at_widget(
                    tree,
                    gdk::Gravity::NorthWest,
                    gdk::Gravity::NorthWest,
                    None,
                ),
            }
        }
    }
    ACTIVE_MENU.with(|m| *m.borrow_mut() = Some(menu));
}

/// Shows the full context menu for the current selection.
pub(crate) fn show_context_menu(app: &Rc<App>, event: Option<&gdk::Event>) {
    let targets = selected_targets(app);
    let menu = build_menu(app, &targets);
    popup(app, menu, event);
}

fn new_only_menu(app: &Rc<App>) -> gtk::Menu {
    let targets = selected_targets(app);
    let look = {
        let wb = app.state.borrow();
        Look {
            scale: app.panels.project_tree.scale_factor(),
            muted: wb.theme.ui.text_muted.clone(),
            success: wb.theme.ui.success.clone(),
        }
    };
    let menu = new_submenu(app, &look, &context_dir(&targets));
    menu.show_all();
    menu
}

/// Alt+Insert: the "New" submenu on its own, at the selected row.
fn show_new_menu(app: &Rc<App>) {
    let menu = new_only_menu(app);
    popup(app, menu, None);
}

/// Project view header "+" button: the "New" submenu below the button.
pub(crate) fn show_new_menu_at(app: &Rc<App>, anchor: &gtk::Button) {
    let menu = new_only_menu(app);
    menu.set_attach_widget(Some(anchor));
    menu.popup_at_widget(
        anchor,
        gdk::Gravity::SouthWest,
        gdk::Gravity::NorthWest,
        None,
    );
    ACTIVE_MENU.with(|m| *m.borrow_mut() = Some(menu));
}

// ----------------------------------------------------------------------------------------
// Refresh after a filesystem change
// ----------------------------------------------------------------------------------------

pub(crate) fn after_fs_change(app: &Rc<App>, select: Option<&str>) {
    app.resync_fs_watcher();
    app.refresh_all();
    if let Some(rel) = select {
        panels::select_in_tree(app, rel);
    }
    app.editor.canvas.queue_draw();
}

fn report(app: &Rc<App>, msg: String) {
    app.state.borrow_mut().status_message = msg;
    app.refresh_editor_chrome();
}

/// Modal confirmation. `safe_default` makes Enter choose Cancel (for irreversible actions).
fn confirm(
    app: &App,
    title: &str,
    detail: &str,
    accept_label: &str,
    destructive: bool,
    safe_default: bool,
) -> bool {
    let dialog = gtk::MessageDialog::new(
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Other,
        gtk::ButtonsType::None,
        title,
    );
    if !detail.is_empty() {
        dialog.set_secondary_text(Some(detail));
    }
    dialog.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok = dialog.add_button(accept_label, gtk::ResponseType::Accept);
    add_class(
        &ok,
        if destructive {
            "destructive-action"
        } else {
            "suggested-action"
        },
    );
    dialog.set_default_response(if safe_default {
        gtk::ResponseType::Cancel
    } else {
        gtk::ResponseType::Accept
    });
    let resp = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    resp == gtk::ResponseType::Accept
}

// ----------------------------------------------------------------------------------------
// Actions
// ----------------------------------------------------------------------------------------

fn action_new(app: &Rc<App>, dir: &str, is_dir: bool) {
    let (title, hint, context, color) = {
        let wb = app.state.borrow();
        let where_ = if dir.is_empty() {
            wb.detection.name.clone()
        } else {
            dir.to_string()
        };
        (
            wb.l10n.t(if is_dir {
                "fs-new-dir-title"
            } else {
                "fs-new-file-title"
            }),
            wb.l10n.t(if is_dir {
                "fs-new-dir-hint"
            } else {
                "fs-new-file-hint"
            }),
            wb.l10n.t_args("fs-in-dir", &[("dir", &where_)]),
            wb.theme.ui.text_muted.clone(),
        )
    };
    let spec = PromptSpec {
        icon: if is_dir {
            IconId::FolderPlus
        } else {
            IconId::FilePlus
        },
        icon_color: color,
        title: &title,
        context: &context,
        placeholder: &hint,
        initial: "",
        select: None,
    };
    let dir = dir.to_string();
    let app2 = Rc::clone(app);
    prompt::open(app, spec, move |name| {
        let rel = app2.state.borrow_mut().create_entry(&dir, name, is_dir)?;
        let app = Rc::clone(&app2);
        glib::idle_add_local_once(move || {
            after_fs_change(&app, Some(&rel));
            if !is_dir {
                app.open_file(&rel, None);
            } else {
                app.panels.project_tree.grab_focus();
            }
        });
        Ok(())
    });
}

fn action_rename(app: &Rc<App>, target: &Target) {
    if target.rel.is_empty() {
        return;
    }
    let name = display_name(app, &target.rel);
    let (title, hint, color) = {
        let wb = app.state.borrow();
        let color = if target.is_dir {
            wb.theme.ui.text_muted.clone()
        } else {
            file_type_color(&name).to_string()
        };
        (
            wb.l10n.t("fs-rename-title"),
            wb.l10n.t_args("fs-rename-hint", &[("name", &name)]),
            color,
        )
    };
    // Pre-select the stem so typing replaces the name but keeps the extension.
    let stem_chars = match name.rfind('.') {
        Some(idx) if idx > 0 && !target.is_dir => name[..idx].chars().count() as i32,
        _ => name.chars().count() as i32,
    };
    let parent = parent_rel(&target.rel);
    let spec = PromptSpec {
        icon: if target.is_dir {
            IconId::Folder
        } else {
            IconId::FileCode
        },
        icon_color: color,
        title: &title,
        context: &parent,
        placeholder: &hint,
        initial: &name,
        select: Some((0, stem_chars)),
    };
    let rel = target.rel.clone();
    let is_dir = target.is_dir;
    let app2 = Rc::clone(app);
    prompt::open(app, spec, move |new_name| {
        // Validate in the prompt (errors keep it open); plan and preview after it closes.
        let new_rel = app2.state.borrow().check_rename(&rel, new_name)?;
        if new_rel != rel {
            let app = Rc::clone(&app2);
            let rel = rel.clone();
            glib::idle_add_local_once(move || rename_with_references(&app, &rel, &new_rel, is_dir));
        }
        Ok(())
    });
}

/// Renames an entry, previewing and applying import / module-path updates first.
fn rename_with_references(app: &Rc<App>, rel: &str, new_rel: &str, is_dir: bool) {
    let moves = [PathMove {
        old: rel.to_string(),
        new: new_rel.to_string(),
        is_dir,
    }];
    let plan = app.state.borrow().plan_entry_moves(&moves);
    let choice = if plan.is_empty() {
        Choice::EntryOnly
    } else {
        let title = {
            let wb = app.state.borrow();
            let old = display_name(app, rel);
            let new = new_rel.rsplit('/').next().unwrap_or(new_rel).to_string();
            wb.l10n
                .t_args("ref-title-rename", &[("old", &old), ("new", &new)])
        };
        refactor_preview::show(app, &title, &plan, false)
    };
    if choice == Choice::Cancel {
        app.panels.project_tree.grab_focus();
        return;
    }
    let new_name = new_rel.rsplit('/').next().unwrap_or(new_rel).to_string();
    let res = app.state.borrow_mut().rename_entry(rel, &new_name);
    match res {
        Ok(done) => {
            if choice == Choice::WithReferences {
                apply_plan(app, &plan);
            }
            after_fs_change(app, Some(&done));
        }
        Err(err) => {
            app.state.borrow_mut().status_message = err;
            after_fs_change(app, None);
        }
    }
    app.panels.project_tree.grab_focus();
}

/// Applies reference edits and joins their summary with the rename/move status message.
pub(crate) fn apply_plan(app: &Rc<App>, plan: &MovePlan) {
    let mut wb = app.state.borrow_mut();
    let before = wb.status_message.clone();
    wb.apply_reference_edits(plan);
    wb.status_message = format!("{before} · {}", wb.status_message);
}

/// Moves `paths` into `dir` (Cut/Paste, drag and drop), previewing reference updates when
/// imports would change. With `confirm`, a plain confirmation is shown when nothing needs
/// updating (drag and drop); returns `false` if the user cancelled.
pub(crate) fn move_with_references(
    app: &Rc<App>,
    paths: &[PathBuf],
    dir: &str,
    confirm: impl FnOnce() -> bool,
) -> bool {
    let moves = app.state.borrow().planned_moves(paths, dir);
    let plan = app.state.borrow().plan_entry_moves(&moves);
    let choice = if plan.is_empty() {
        if !confirm() {
            return false;
        }
        Choice::EntryOnly
    } else {
        let title = {
            let wb = app.state.borrow();
            let dir_name = if dir.is_empty() {
                wb.detection.name.clone()
            } else {
                dir.to_string()
            };
            match paths {
                [one] => {
                    let name = one
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    wb.l10n
                        .t_args("dnd-move-one", &[("name", &name), ("dir", &dir_name)])
                }
                many => wb.l10n.t_args(
                    "dnd-move-many",
                    &[("count", &many.len().to_string()), ("dir", &dir_name)],
                ),
            }
        };
        refactor_preview::show(app, &title, &plan, true)
    };
    if choice == Choice::Cancel {
        return false;
    }
    let res = app
        .state
        .borrow_mut()
        .transfer_entries(paths, dir, TransferMode::Move);
    match res {
        Ok(created) => {
            if choice == Choice::WithReferences {
                apply_plan(app, &plan);
            }
            after_fs_change(app, created.first().map(String::as_str));
        }
        Err(err) => {
            app.state.borrow_mut().status_message = err;
            after_fs_change(app, None);
        }
    }
    true
}

fn action_delete(app: &Rc<App>, targets: &[Target]) {
    let targets: Vec<Target> = targets
        .iter()
        .filter(|t| !t.rel.is_empty())
        .cloned()
        .collect();
    if targets.is_empty() {
        return;
    }
    let (title, detail, delete_label) = {
        let wb = app.state.borrow();
        let title = match targets.as_slice() {
            [one] => wb
                .l10n
                .t_args("fs-delete-one", &[("name", &display_name(app, &one.rel))]),
            many => wb
                .l10n
                .t_args("fs-delete-many", &[("count", &many.len().to_string())]),
        };
        let dirty = wb
            .tabs_under(&rels(&targets))
            .iter()
            .any(|&i| wb.open_tabs[i].doc.dirty);
        let mut detail = wb.l10n.t("fs-delete-note");
        if dirty {
            detail.push('\n');
            detail.push_str(&wb.l10n.t("fs-delete-dirty"));
        }
        (title, detail, wb.l10n.t("fs-delete"))
    };
    if !confirm(app, &title, &detail, &delete_label, true, false) {
        return;
    }
    let root = app.state.borrow().workspace_root.clone();
    let mut removed = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for t in &targets {
        let file = gio::File::for_path(root.join(&t.rel));
        match file.trash(gio::Cancellable::NONE) {
            Ok(()) => removed.push(t.rel.clone()),
            Err(err) => failed.push((t.rel.clone(), err.message().to_string())),
        }
    }
    if !removed.is_empty() {
        app.state.borrow_mut().forget_removed_entries(&removed);
    }
    if let Some((_, err)) = failed.first() {
        let (title, label) = {
            let wb = app.state.borrow();
            (
                wb.l10n.t_args("fs-trash-failed", &[("error", err)]),
                wb.l10n.t("fs-delete-permanently"),
            )
        };
        let names: Vec<String> = failed.iter().map(|(r, _)| r.clone()).collect();
        if confirm(app, &title, &names.join("\n"), &label, true, true) {
            let res = app.state.borrow_mut().delete_entries_permanently(&names);
            if let Err(e) = res {
                app.state.borrow_mut().status_message = e;
            }
        }
    }
    after_fs_change(app, None);
    app.panels.project_tree.grab_focus();
}

fn path_text(root: &Path, app: &App, targets: &[Target], kind: PathKind) -> String {
    targets
        .iter()
        .map(|t| match kind {
            PathKind::Absolute => crate::fileops::join_rel(root, &t.rel)
                .to_string_lossy()
                .to_string(),
            PathKind::FromRoot => {
                if t.rel.is_empty() {
                    ".".to_string()
                } else {
                    t.rel.clone()
                }
            }
            PathKind::FileName => display_name(app, &t.rel),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn action_copy_path(app: &Rc<App>, targets: &[Target], kind: PathKind) {
    let root = app.state.borrow().workspace_root.clone();
    let text = path_text(&root, app, targets, kind);
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text);
    let shown = text.lines().next().unwrap_or("").to_string();
    let msg = app
        .state
        .borrow()
        .l10n
        .t_args("status-copied", &[("text", &shown)]);
    report(app, msg);
}

/// Puts files on the clipboard for this app and for desktop file managers.
fn action_copy(app: &Rc<App>, targets: &[Target], cut: bool) {
    let targets: Vec<Target> = targets
        .iter()
        .filter(|t| !t.rel.is_empty())
        .cloned()
        .collect();
    if targets.is_empty() {
        return;
    }
    let root = app.state.borrow().workspace_root.clone();
    let paths: Vec<PathBuf> = targets.iter().map(|t| root.join(&t.rel)).collect();
    let uris: Vec<String> = paths
        .iter()
        .map(|p| gio::File::for_path(p).uri().to_string())
        .collect();
    let text: String = paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let special = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    let entries = [
        gtk::TargetEntry::new(GNOME_COPIED_FILES, gtk::TargetFlags::empty(), 0),
        gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::empty(), 1),
        gtk::TargetEntry::new("UTF8_STRING", gtk::TargetFlags::empty(), 2),
        gtk::TargetEntry::new("text/plain;charset=utf-8", gtk::TargetFlags::empty(), 2),
        gtk::TargetEntry::new("text/plain", gtk::TargetFlags::empty(), 2),
        gtk::TargetEntry::new("STRING", gtk::TargetFlags::empty(), 2),
    ];
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.set_with_data(&entries, move |_, sel, info| match info {
        0 => sel.set(&sel.target(), 8, special.as_bytes()),
        1 => {
            let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
            sel.set_uris(&refs);
        }
        _ => {
            sel.set_text(&text);
        }
    });
    let shown = match targets.as_slice() {
        [one] => display_name(app, &one.rel),
        many => many.len().to_string(),
    };
    let msg = app
        .state
        .borrow()
        .l10n
        .t_args("status-copied", &[("text", &shown)]);
    report(app, msg);
}

fn clipboard_has_files() -> bool {
    let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    cb.wait_is_target_available(&gdk::Atom::intern(GNOME_COPIED_FILES))
        || cb.wait_is_uris_available()
}

/// Reads files from the clipboard (ours or a file manager's) and whether they were cut.
fn read_file_clipboard() -> Option<(Vec<PathBuf>, TransferMode)> {
    let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    if let Some(data) = cb.wait_for_contents(&gdk::Atom::intern(GNOME_COPIED_FILES)) {
        let raw = String::from_utf8_lossy(&data.data()).to_string();
        let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
        let mode = match lines.next() {
            Some("cut") => TransferMode::Move,
            _ => TransferMode::Copy,
        };
        let paths: Vec<PathBuf> = lines.filter_map(|u| gio::File::for_uri(u).path()).collect();
        if !paths.is_empty() {
            return Some((paths, mode));
        }
    }
    let paths: Vec<PathBuf> = cb
        .wait_for_uris()
        .iter()
        .filter_map(|u| gio::File::for_uri(u).path())
        .collect();
    if !paths.is_empty() {
        return Some((paths, TransferMode::Copy));
    }
    let text = cb.wait_for_text()?;
    let paths: Vec<PathBuf> = text
        .lines()
        .map(|l| PathBuf::from(l.trim()))
        .filter(|p| p.is_absolute() && p.exists())
        .collect();
    (!paths.is_empty()).then_some((paths, TransferMode::Copy))
}

fn action_paste(app: &Rc<App>, dir: &str) {
    let Some((paths, mode)) = read_file_clipboard() else {
        return;
    };
    let inside = {
        let wb = app.state.borrow();
        paths.iter().any(|p| wb.rel_path_of(p).is_some())
    };
    if mode == TransferMode::Move && inside {
        if move_with_references(app, &paths, dir, || true) {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).clear();
        }
        app.panels.project_tree.grab_focus();
        return;
    }
    transfer_in_background(app, &paths, dir, mode, move |ok| {
        if ok && mode == TransferMode::Move {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).clear();
        }
    });
    app.panels.project_tree.grab_focus();
}

/// Copies or moves `paths` into the workspace directory `dir` on a worker thread (a large
/// tree used to freeze the IDE while it was pasted), then refreshes the tree and selects the
/// first new entry. `then(succeeded)` runs on the GTK thread afterwards.
pub(crate) fn transfer_in_background(
    app: &Rc<App>,
    paths: &[PathBuf],
    dir: &str,
    mode: TransferMode,
    then: impl FnOnce(bool) + 'static,
) {
    let job = app.state.borrow().plan_transfer(paths, dir, mode);
    let job = match job {
        Ok(job) => job,
        Err(err) => {
            app.state.borrow_mut().status_message = err;
            after_fs_change(app, None);
            then(false);
            return;
        }
    };
    app.set_status_notice(&app.t("status-transfer-running"));
    super::bg::run(
        app,
        move || job.run(),
        move |app, outcome| {
            let res = app.state.borrow_mut().finish_transfer(outcome);
            match res {
                Ok(created) => {
                    after_fs_change(app, created.first().map(String::as_str));
                    then(true);
                }
                Err(err) => {
                    app.state.borrow_mut().status_message = err;
                    after_fs_change(app, None);
                    then(false);
                }
            }
        },
    );
}

/// Resolves an absolute path for revealing in a file manager: `(target_path, dir_path, is_dir)`.
/// Uses actual filesystem metadata and walks up to the nearest existing directory if deleted.
fn resolve_reveal_target(abs: &Path) -> (PathBuf, PathBuf, bool) {
    let mut current = abs.to_path_buf();
    while !current.exists() {
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    let resolved = std::fs::canonicalize(&current).unwrap_or(current);
    let is_dir = resolved.is_dir();
    let dir_path = if is_dir {
        resolved.clone()
    } else {
        resolved
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| resolved.clone())
    };
    (resolved, dir_path, is_dir)
}

/// Creates a `gdk::AppLaunchContext` bound to the IDE window and current click timestamp,
/// plus a real Wayland `xdg_activation_v1` / X11 startup notification token when available.
fn make_launch_context(
    app: &App,
    path: &Path,
    mime_hint: Option<&str>,
) -> (Option<gdk::AppLaunchContext>, u32, String) {
    let ts = gtk::current_event_time();
    let ctx = app.window.display().app_launch_context();
    if let Some(ref c) = ctx {
        c.set_timestamp(ts);
        if let Some(screen) = gtk::prelude::GtkWindowExt::screen(&app.window) {
            c.set_screen(&screen);
        }
    }
    let file = gio::File::for_path(path);
    let app_info = mime_hint
        .and_then(|m| gio::AppInfo::default_for_type(m, false))
        .or_else(|| file.query_default_handler(gio::Cancellable::NONE).ok());
    let startup_id = ctx
        .as_ref()
        .zip(app_info.as_ref())
        .and_then(|(c, info)| c.startup_notify_id(info, std::slice::from_ref(&file)))
        .map(|s| s.to_string())
        .unwrap_or_default();
    (ctx, ts, startup_id)
}

fn apply_startup_env(cmd: &mut Command, startup_id: &str) {
    if !startup_id.is_empty() {
        cmd.env("XDG_ACTIVATION_TOKEN", startup_id);
        cmd.env("DESKTOP_STARTUP_ID", startup_id);
    }
}

fn spawn_file_manager_cli(
    target_path: PathBuf,
    dir_path: PathBuf,
    is_dir: bool,
    startup_id: String,
) {
    std::thread::spawn(move || {
        // 1. Try `xdg-open <dir>` and inspect its exit status.
        let mut xdg = Command::new("xdg-open");
        xdg.arg(&dir_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_startup_env(&mut xdg, &startup_id);
        if let Ok(st) = xdg.status() {
            if st.success() {
                return;
            }
        }

        // 2. Try `gio open <dir>`.
        let mut gio_cmd = Command::new("gio");
        gio_cmd
            .arg("open")
            .arg(&dir_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_startup_env(&mut gio_cmd, &startup_id);
        if let Ok(st) = gio_cmd.status() {
            if st.success() {
                return;
            }
        }

        // 3. Direct desktop file manager fallback (preserves file selection on Nautilus/Dolphin).
        let candidates: &[(&str, bool)] = &[
            ("nautilus", true),
            ("dolphin", true),
            ("nemo", false),
            ("thunar", false),
            ("pcmanfm", false),
            ("caja", false),
            ("cosmic-files", false),
        ];
        for &(bin, supports_select) in candidates {
            let mut cmd = Command::new(bin);
            if supports_select && !is_dir {
                cmd.arg("--select").arg(&target_path);
            } else if bin == "nautilus" {
                cmd.arg("--new-window").arg(&dir_path);
            } else {
                cmd.arg(&dir_path);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            apply_startup_env(&mut cmd, &startup_id);
            if cmd.spawn().is_ok() {
                return;
            }
        }
    });
}

fn open_in_file_manager_fallback(
    app: &Rc<App>,
    target_path: &Path,
    dir_path: &Path,
    is_dir: bool,
    ts: u32,
) {
    let dir_uri = gio::File::for_path(dir_path).uri().to_string();
    if gtk::show_uri_on_window(Some(&app.window), &dir_uri, ts).is_ok() {
        return;
    }
    let (ctx, _, startup_id) = make_launch_context(app, dir_path, Some("inode/directory"));
    if gio::AppInfo::launch_default_for_uri(&dir_uri, ctx.as_ref()).is_ok() {
        return;
    }
    spawn_file_manager_cli(
        target_path.to_path_buf(),
        dir_path.to_path_buf(),
        is_dir,
        startup_id,
    );
}

/// Opens `abs` in the default web browser: over the built-in web server when it serves the
/// file, otherwise as a `file://` URL ([`App::preview_url`]).
pub(crate) fn open_in_browser(app: &Rc<App>, abs: &Path) {
    // The browser reads the file from disk: save it first, as leaving the window would.
    app.auto_save_dirty_tabs();
    let (url, status) = app.preview_url(abs);
    let ts = gtk::current_event_time();
    let ctx = app.window.display().app_launch_context();
    if let Some(ctx) = &ctx {
        ctx.set_timestamp(ts);
    }
    // The `http` handler is the browser, also for a `file://` URL that would open elsewhere
    // by default (an SVG in an image viewer).
    let launched = gio::AppInfo::default_for_uri_scheme("http")
        .is_some_and(|browser| browser.launch_uris(&[&url], ctx.as_ref()).is_ok());
    if !launched && gtk::show_uri_on_window(Some(&app.window), &url, ts).is_err() {
        let _ = Command::new("xdg-open")
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    app.state.borrow_mut().status_message = status;
    app.refresh_status();
}

fn launch_default_app(app: &Rc<App>, abs: &Path) {
    let (ctx, ts, startup_id) = make_launch_context(app, abs, None);
    let uri = gio::File::for_path(abs).uri().to_string();
    if gtk::show_uri_on_window(Some(&app.window), &uri, ts).is_ok() {
        return;
    }
    if gio::AppInfo::launch_default_for_uri(&uri, ctx.as_ref()).is_ok() {
        return;
    }
    let path = abs.to_path_buf();
    std::thread::spawn(move || {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_startup_env(&mut cmd, &startup_id);
        let _ = cmd.spawn();
    });
}

/// Reveals `abs` in the desktop file manager using `org.freedesktop.FileManager1` with a live
/// Wayland/X11 startup activation token (falling back to `gtk::show_uri_on_window`,
/// `gio::AppInfo`, `xdg-open`, `gio open`, or direct file manager binary launch).
pub(crate) fn reveal_path_in_file_manager(app: &Rc<App>, abs: &Path) {
    let (target_path, dir_path, is_dir) = resolve_reveal_target(abs);
    let uri = gio::File::for_path(&target_path).uri().to_string();
    let (_ctx, ts, startup_id) = make_launch_context(app, &target_path, Some("inode/directory"));

    app.state.borrow_mut().status_message =
        format!("Opening in file manager: {}", target_path.display());
    app.refresh_status();

    // On Wayland, calling FileManager1 with an empty `startup_id` lets the compositor suppress
    // raising the window while D-Bus still replies Ok(()). Only use FileManager1 when we either
    // have a live activation token or are not on Wayland; otherwise use the window-aware fallback.
    let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    if on_wayland && startup_id.is_empty() {
        open_in_file_manager_fallback(app, &target_path, &dir_path, is_dir, ts);
        return;
    }

    match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(conn) => {
            let method = if is_dir { "ShowFolders" } else { "ShowItems" };
            let params = file_manager1_params(&uri, &startup_id);
            let app_cb = Rc::clone(app);
            let target_cb = target_path.clone();
            let dir_cb = dir_path.clone();
            conn.call(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1",
                method,
                Some(&params),
                None,
                gio::DBusCallFlags::NONE,
                8000,
                gio::Cancellable::NONE,
                move |res| {
                    if res.is_err() {
                        open_in_file_manager_fallback(&app_cb, &target_cb, &dir_cb, is_dir, ts);
                    }
                },
            );
        }
        Err(_) => open_in_file_manager_fallback(app, &target_path, &dir_path, is_dir, ts),
    }
}

fn file_manager1_params(uri: &str, startup_id: &str) -> glib::Variant {
    (vec![uri.to_string()], startup_id.to_string()).to_variant()
}

fn action_open_in(app: &Rc<App>, target: &Target, kind: OpenIn) {
    let abs = app.state.borrow().abs_path(&target.rel);
    match kind {
        OpenIn::FileManager => reveal_path_in_file_manager(app, &abs),
        OpenIn::DefaultApp => launch_default_app(app, &abs),
        OpenIn::Browser => open_in_browser(app, &abs),
        OpenIn::Terminal => {
            let dir = if abs.is_dir() {
                abs
            } else {
                abs.parent().map(Path::to_path_buf).unwrap_or(abs)
            };
            app.show_bottom(BottomTool::Terminal, true);
            app.terminal.open_tab_in(app, &dir);
        }
    }
}

fn action_git_add(app: &Rc<App>, targets: &[Target]) {
    let res = app.state.borrow_mut().git_add_entries(&rels(targets));
    if let Err(err) = res {
        app.state.borrow_mut().status_message = err;
    }
    after_fs_change(app, targets.first().map(|t| t.rel.as_str()));
}

fn action_git_unstage(app: &Rc<App>, targets: &[Target]) {
    let res = app.state.borrow_mut().git_unstage_entries(&rels(targets));
    match res {
        Ok(()) => app.state.borrow_mut().status_message = "Unstaged selected entries".into(),
        Err(err) => app.state.borrow_mut().status_message = err,
    }
    after_fs_change(app, targets.first().map(|t| t.rel.as_str()));
}

fn action_git_rollback(app: &Rc<App>, targets: &[Target]) {
    let plan = app.state.borrow().git_rollback_plan(&rels(targets));
    if plan.repo_paths.is_empty() {
        let msg = app.t("fs-nothing-to-rollback");
        report(app, msg);
        return;
    }
    let (title, note, label) = {
        let wb = app.state.borrow();
        let mut note = wb.l10n.t("fs-rollback-note");
        note.push_str("\n\n");
        for p in plan.repo_paths.iter().take(8) {
            note.push_str(p);
            note.push('\n');
        }
        if plan.repo_paths.len() > 8 {
            note.push_str(&format!("… +{}", plan.repo_paths.len() - 8));
        }
        (
            wb.l10n.t_args(
                "fs-rollback-title",
                &[("count", &plan.repo_paths.len().to_string())],
            ),
            note.trim_end().to_string(),
            wb.l10n.t("fs-rollback"),
        )
    };
    if !confirm(app, &title, &note, &label, true, false) {
        return;
    }
    let res = app.state.borrow_mut().git_rollback(&plan);
    if let Err(err) = res {
        app.state.borrow_mut().status_message = err;
    }
    after_fs_change(app, None);
}

fn action_reload(app: &Rc<App>, targets: &[Target]) {
    let (tabs, dirty) = {
        let wb = app.state.borrow();
        let tabs = if targets.is_empty() {
            Vec::new()
        } else {
            wb.tabs_under(&rels(targets))
        };
        let dirty = tabs.iter().any(|&i| wb.open_tabs[i].doc.dirty);
        (tabs, dirty)
    };
    if dirty {
        let (title, label) = (app.t("fs-reload-dirty"), app.t("fs-reload"));
        if !confirm(app, &title, "", &label, true, false) {
            return;
        }
    }
    if !tabs.is_empty() {
        app.state.borrow_mut().reload_tabs(&tabs);
    }
    app.synchronize_from_disk();
}

// ----------------------------------------------------------------------------------------
// Signal wiring
// ----------------------------------------------------------------------------------------

pub(crate) fn connect(app: &Rc<App>) {
    let tree = &app.panels.project_tree;
    {
        let app = Rc::clone(app);
        tree.connect_button_press_event(move |tree, ev| {
            if ev.event_type() != gdk::EventType::ButtonPress || ev.button() != 3 {
                return glib::Propagation::Proceed;
            }
            let (x, y) = ev.position();
            let selection = tree.selection();
            match tree.path_at_pos(x as i32, y as i32) {
                Some((Some(path), _, _, _)) => {
                    if !selection.path_is_selected(&path) {
                        tree.set_cursor(&path, None::<&gtk::TreeViewColumn>, false);
                        selection.unselect_all();
                        selection.select_path(&path);
                    }
                }
                _ => selection.unselect_all(),
            }
            tree.grab_focus();
            let event: &gdk::Event = ev;
            show_context_menu(&app, Some(event));
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        tree.connect_popup_menu(move |_| {
            show_context_menu(&app, None);
            true
        });
    }
    {
        let app = Rc::clone(app);
        tree.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            let kv = ev.keyval();
            let mods = ev.state();
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let alt = mods.contains(gdk::ModifierType::MOD1_MASK);
            let lower = kv.to_lower();
            let targets = selected_targets(&app);
            let non_root: Vec<Target> = targets
                .iter()
                .filter(|t| !t.rel.is_empty())
                .cloned()
                .collect();
            if (kv == key::Delete || kv == key::KP_Delete) && !ctrl && !alt {
                action_delete(&app, &non_root);
            } else if (shift && kv == key::F6) || (kv == key::F2 && !ctrl && !alt) {
                if let [one] = non_root.as_slice() {
                    action_rename(&app, one);
                }
            } else if alt && !ctrl && (kv == key::Insert || kv == key::KP_Insert) {
                show_new_menu(&app);
            } else if ctrl && !alt && (kv == key::minus || kv == key::KP_Subtract) {
                panels::collapse_all(&app);
            } else if ctrl && alt && shift && lower == key::c {
                let tg = if targets.is_empty() {
                    vec![Target {
                        rel: String::new(),
                        is_dir: true,
                    }]
                } else {
                    targets
                };
                action_copy_path(&app, &tg, PathKind::FromRoot);
            } else if ctrl && shift && !alt && lower == key::c {
                let tg = if targets.is_empty() {
                    vec![Target {
                        rel: String::new(),
                        is_dir: true,
                    }]
                } else {
                    targets
                };
                action_copy_path(&app, &tg, PathKind::Absolute);
            } else if ctrl && !shift && !alt && lower == key::c {
                action_copy(&app, &non_root, false);
            } else if ctrl && !shift && !alt && lower == key::x {
                action_copy(&app, &non_root, true);
            } else if ctrl && !shift && !alt && lower == key::v {
                action_paste(&app, &context_dir(&targets));
            } else if ctrl
                && alt
                && !shift
                && lower == key::a
                && app.state.borrow().git_repo.is_some()
            {
                action_git_add(&app, &targets);
            } else if ctrl
                && alt
                && !shift
                && lower == key::z
                && app.state.borrow().git_repo.is_some()
            {
                action_git_rollback(&app, &targets);
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
    }
}

/// Directory scope for Ctrl+Shift+F when the Project view has focus.
pub(crate) fn find_scope_from_selection(app: &App) -> String {
    let targets = selected_targets(app);
    match targets.as_slice() {
        [one] => context_dir(std::slice::from_ref(one)),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_reveal_target_handles_file_dir_and_missing_child() {
        let root = std::env::temp_dir().join(format!("glcode-reveal-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("demo.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let (t_file, d_file, is_dir_file) = resolve_reveal_target(&file);
        assert!(!is_dir_file);
        assert_eq!(t_file, std::fs::canonicalize(&file).unwrap());
        assert_eq!(d_file, std::fs::canonicalize(&sub).unwrap());

        let (t_dir, d_dir, is_dir_dir) = resolve_reveal_target(&sub);
        assert!(is_dir_dir);
        assert_eq!(t_dir, std::fs::canonicalize(&sub).unwrap());
        assert_eq!(d_dir, t_dir);

        let missing = sub.join("does-not-exist/nested.rs");
        let (t_miss, d_miss, is_dir_miss) = resolve_reveal_target(&missing);
        assert!(is_dir_miss);
        assert_eq!(t_miss, std::fs::canonicalize(&sub).unwrap());
        assert_eq!(d_miss, t_miss);

        let params = file_manager1_params("file:///tmp/demo.rs", "token-123");
        assert_eq!(params.type_().as_str(), "(ass)");

        let _ = std::fs::remove_dir_all(&root);
    }
}
