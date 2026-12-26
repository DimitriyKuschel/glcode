//! JetBrains-style Editor & Tab Right-Click Context Menus (clean-room).
//!
//! Note: never attach GTK tooltips to `gtk::MenuItem`s — Wayland compositors treat tooltips as
//! popups that break submenu grabs (see `project_menu.rs`).

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use glcode_index::refactor::RefactorActionId;
use gtk::prelude::*;

use super::{
    editor, git_branch_popup, git_dialogs, popups, refactor_ui, tab_groups, App, BottomTool,
};
use crate::layout::SplitOrientation;

thread_local! {
    static ACTIVE_TAB_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

pub(crate) fn cleanup_menus() {
    tab_groups::clear_active_menu(&ACTIVE_TAB_MENU);
}

fn popup_retained_tab_menu(
    menu: gtk::Menu,
    attach_to: &impl IsA<gtk::Widget>,
    ev: &gdk::EventButton,
) {
    tab_groups::popup_menu_at_pointer(menu, attach_to, ev, &ACTIVE_TAB_MENU);
}

thread_local! {
    /// Set while [`show_editor_context_menu`] builds a menu for the split pane: every item
    /// then runs its action against the split pane's tab ([`editor::run_in_split`]). Actions
    /// target `active_tab`, so the split pane's menu used to format, comment or refactor the
    /// primary pane's file instead.
    static SPLIT_MENU_APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn menu_item(
    label: &str,
    shortcut: &str,
    sensitive: bool,
    on_activate: impl Fn() + 'static,
) -> gtk::MenuItem {
    let split_app = SPLIT_MENU_APP.with(|s| s.borrow().clone());
    let on_activate = move || match &split_app {
        Some(app) => editor::run_in_split(app, &on_activate),
        None => on_activate(),
    };
    let item = gtk::MenuItem::new();
    let h = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    let lbl = gtk::Label::new(Some(label));
    lbl.set_halign(gtk::Align::Start);
    h.pack_start(&lbl, true, true, 0);
    if !shortcut.is_empty() {
        let sc = gtk::Label::new(Some(shortcut));
        sc.style_context().add_class("glc-muted");
        sc.style_context().add_class("glc-small");
        sc.set_halign(gtk::Align::End);
        h.pack_end(&sc, false, false, 0);
    }
    item.add(&h);
    item.set_sensitive(sensitive);
    tab_groups::on_menu_activate(&item, on_activate);
    item
}

fn submenu_item(label: &str, sub: &gtk::Menu) -> gtk::MenuItem {
    let item = gtk::MenuItem::new();
    let lbl = gtk::Label::new(Some(label));
    lbl.set_halign(gtk::Align::Start);
    item.add(&lbl);
    item.set_submenu(Some(sub));
    item
}

/// Shows the complete JetBrains Editor Context Menu on right-click.
pub(crate) fn show_editor_context_menu(app: &Rc<App>, ev: &gdk::EventButton) {
    if app.editor.split_canvas.has_focus() {
        SPLIT_MENU_APP.with(|s| *s.borrow_mut() = Some(Rc::clone(app)));
        editor::run_in_split(app, || build_editor_context_menu(app, ev));
        SPLIT_MENU_APP.with(|s| s.borrow_mut().take());
    } else {
        build_editor_context_menu(app, ev);
    }
}

fn build_editor_context_menu(app: &Rc<App>, ev: &gdk::EventButton) {
    let has_tab = app.state.borrow().active_tab().is_some();
    let writable = app
        .state
        .borrow()
        .active_tab()
        .is_some_and(|t| !t.doc.read_only && !t.doc.is_large_file());

    let menu = tab_groups::new_context_menu();
    let t = |k: &str| app.t(k);
    let sc = |aid: &str| app.shortcut_for(aid);

    // 1. Show Context Actions
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("context-actions-title"),
            &sc("glcode.showContextActions"),
            has_tab,
            move || {
                popups::show_context_actions(&a);
            },
        ));
    }

    // 2. Go To ▸
    let goto_sub = tab_groups::new_context_menu();
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-goto-decl"),
            &sc("glcode.gotoDeclaration"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.gotoDeclaration");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-goto-impl"),
            &sc("glcode.gotoImplementation"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.gotoImplementation");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-goto-type-decl"),
            &sc("glcode.gotoTypeDefinition"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.gotoTypeDefinition");
            },
        ));
    }
    goto_sub.append(&gtk::SeparatorMenuItem::new());
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-find-usages"),
            &sc("glcode.findUsages"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.findUsages");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-show-usages"),
            &sc("glcode.showUsages"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.showUsages");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-quick-def"),
            &sc("glcode.quickDefinition"),
            has_tab,
            move || {
                popups::show_quick_definition(&a);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-file-structure"),
            &sc("glcode.fileStructure"),
            has_tab,
            move || {
                popups::show_file_structure(&a);
            },
        ));
    }
    goto_sub.append(&gtk::SeparatorMenuItem::new());
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-nav-back"),
            &sc("glcode.navigateBack"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.navigateBack");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        goto_sub.append(&menu_item(
            &t("action-nav-forward"),
            &sc("glcode.navigateForward"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.navigateForward");
            },
        ));
    }
    menu.append(&submenu_item(&t("menu-goto"), &goto_sub));

    // 3. Refactor ▸ (ALL JetBrains refactorings!)
    let ref_sub = tab_groups::new_context_menu();
    {
        let a = Rc::clone(app);
        ref_sub.append(&menu_item(
            &t("refactor-this-title"),
            &sc("glcode.refactorThis"),
            writable,
            move || {
                refactor_ui::show_refactor_this(&a);
            },
        ));
    }
    ref_sub.append(&gtk::SeparatorMenuItem::new());
    let ref_items: &[(&str, &str, RefactorActionId)] = &[
        (
            "refactor-rename",
            "glcode.rename",
            RefactorActionId::RenameSymbol,
        ),
        (
            "refactor-change-signature",
            "glcode.changeSignature",
            RefactorActionId::ChangeSignature,
        ),
        (
            "refactor-extract-var",
            "glcode.extractVariable",
            RefactorActionId::ExtractVariable,
        ),
        (
            "refactor-extract-const",
            "glcode.extractConstant",
            RefactorActionId::ExtractConstant,
        ),
        (
            "refactor-extract-method",
            "glcode.extractMethod",
            RefactorActionId::ExtractMethod,
        ),
        (
            "refactor-extract-param",
            "glcode.extractParameter",
            RefactorActionId::ExtractParameter,
        ),
        (
            "refactor-extract-field",
            "glcode.extractField",
            RefactorActionId::ExtractField,
        ),
        (
            "refactor-extract-interface",
            "",
            RefactorActionId::ExtractInterface,
        ),
        (
            "refactor-param-object",
            "",
            RefactorActionId::IntroduceParameterObject,
        ),
        (
            "refactor-inline",
            "glcode.inlineSymbol",
            RefactorActionId::InlineSymbol,
        ),
        (
            "refactor-safe-delete",
            "glcode.safeDelete",
            RefactorActionId::SafeDelete,
        ),
        (
            "refactor-move-symbol",
            "glcode.moveSymbol",
            RefactorActionId::MoveSymbol,
        ),
        (
            "refactor-copy",
            "glcode.copyClassOrFile",
            RefactorActionId::CopyFileOrClass,
        ),
        (
            "refactor-encapsulate",
            "",
            RefactorActionId::EncapsulateFields,
        ),
        ("refactor-pull-up", "", RefactorActionId::PullMembersUp),
        ("refactor-push-down", "", RefactorActionId::PushMembersDown),
        ("refactor-invert-bool", "", RefactorActionId::InvertBoolean),
        (
            "refactor-unwrap",
            "glcode.unwrapStatement",
            RefactorActionId::UnwrapStatement,
        ),
    ];
    for &(key, aid, id) in ref_items {
        let a = Rc::clone(app);
        let shortcut = if aid.is_empty() {
            String::new()
        } else {
            sc(aid)
        };
        ref_sub.append(&menu_item(&t(key), &shortcut, writable, move || {
            refactor_ui::run_refactor_action(&a, id);
        }));
    }
    menu.append(&submenu_item(&t("menu-refactor"), &ref_sub));

    // 4. Generate / Surround / Live Template
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-generate"),
            &sc("glcode.generate"),
            writable,
            move || {
                popups::show_generate_menu(&a);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-surround-with"),
            &sc("glcode.surroundWith"),
            writable,
            move || {
                popups::show_surround_with(&a);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-live-template"),
            &sc("glcode.liveTemplate"),
            writable,
            move || {
                popups::show_live_templates(&a);
            },
        ));
    }

    menu.append(&gtk::SeparatorMenuItem::new());

    // 5. Formatting & Imports
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-reformat"),
            &sc("glcode.formatDocument"),
            writable,
            move || {
                a.dispatch_gui_action("glcode.formatDocument");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-optimize-imports"),
            &sc("glcode.optimizeImports"),
            writable,
            move || {
                a.dispatch_gui_action("glcode.optimizeImports");
            },
        ));
    }

    menu.append(&gtk::SeparatorMenuItem::new());

    // 6. Bookmarks ▸
    let bm_sub = tab_groups::new_context_menu();
    {
        let a = Rc::clone(app);
        bm_sub.append(&menu_item(
            &t("bookmark-toggle"),
            &sc("glcode.toggleBookmark"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.toggleBookmark");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        bm_sub.append(&menu_item(
            &t("bookmark-mnemonic-title"),
            &sc("glcode.toggleBookmarkMnemonic"),
            has_tab,
            move || {
                popups::show_mnemonic_chooser(&a);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        bm_sub.append(&menu_item(
            &t("bookmark-show-all"),
            &sc("glcode.showBookmarks"),
            true,
            move || {
                popups::show_bookmarks_popup(&a);
            },
        ));
    }
    menu.append(&submenu_item(&t("panel-bookmarks"), &bm_sub));

    // 7. Folding ▸
    let fold_sub = tab_groups::new_context_menu();
    {
        let a = Rc::clone(app);
        fold_sub.append(&menu_item(
            &t("fold-collapse"),
            &sc("glcode.foldCollapse"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.foldCollapse");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        fold_sub.append(&menu_item(
            &t("fold-expand"),
            &sc("glcode.foldExpand"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.foldExpand");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        fold_sub.append(&menu_item(
            &t("fold-collapse-all"),
            &sc("glcode.foldCollapseAll"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.foldCollapseAll");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        fold_sub.append(&menu_item(
            &t("fold-expand-all"),
            &sc("glcode.foldExpandAll"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.foldExpandAll");
            },
        ));
    }
    menu.append(&submenu_item(&t("menu-folding"), &fold_sub));

    menu.append(&gtk::SeparatorMenuItem::new());

    // 8. Clipboard & Path
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("fs-cut"),
            &sc("glcode.cut"),
            writable,
            move || {
                a.dispatch_gui_action("glcode.cut");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("fs-copy"),
            &sc("glcode.copy"),
            has_tab,
            move || {
                a.dispatch_gui_action("glcode.copy");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("fs-paste"),
            &sc("glcode.paste"),
            writable,
            move || {
                a.dispatch_gui_action("glcode.paste");
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("fs-copy-rel"),
            "Ctrl+Shift+C",
            has_tab,
            move || {
                let rel = a.state.borrow().active_tab().map(|t| t.rel_path.clone());
                if let Some(rel) = rel {
                    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&rel);
                    a.state.borrow_mut().status_message = format!("Copied path: {rel}");
                    a.refresh_status();
                }
            },
        ));
    }

    menu.append(&gtk::SeparatorMenuItem::new());

    // 8.5 Git ▸ (when inside a Git repository)
    if app.state.borrow().git_repo.is_some() {
        let active_rel = app
            .state
            .borrow()
            .active_tab()
            .map(|t| t.rel_path.clone())
            .unwrap_or_default();
        let blame_on = app.state.borrow().show_git_blame;
        let git_sub = tab_groups::new_context_menu();
        {
            let a = Rc::clone(app);
            git_sub.append(&menu_item(
                &t("git-ctx-commit"),
                &sc("glcode.gitCommit"),
                true,
                move || {
                    a.show_bottom(BottomTool::Git, false);
                    a.panels.git_panel.show_commit_tab(&a);
                },
            ));
        }
        {
            let a = Rc::clone(app);
            let rel = active_rel.clone();
            git_sub.append(&menu_item(
                &t("git-show-diff"),
                &sc("glcode.gitDiff"),
                has_tab,
                move || {
                    git_dialogs::show_working_diff_dialog(&a, Some(&rel));
                },
            ));
        }
        {
            let a = Rc::clone(app);
            let rel = active_rel.clone();
            git_sub.append(&menu_item(
                &t("git-compare-branch"),
                "",
                has_tab,
                move || {
                    git_dialogs::show_compare_with_branch_dialog(&a, Some(&rel));
                },
            ));
        }
        {
            let a = Rc::clone(app);
            let rel = active_rel.clone();
            git_sub.append(&menu_item(&t("git-show-history"), "", has_tab, move || {
                git_dialogs::show_history_dialog(&a, &rel);
            }));
        }
        {
            let a = Rc::clone(app);
            let lbl = if blame_on {
                format!("✓ {}", t("git-toggle-blame"))
            } else {
                t("git-toggle-blame")
            };
            git_sub.append(&menu_item(&lbl, "", has_tab, move || {
                let on = {
                    let mut wb = a.state.borrow_mut();
                    wb.show_git_blame = !wb.show_git_blame;
                    wb.ensure_active_blame();
                    wb.show_git_blame
                };
                let msg = a.t(if on { "git-blame-on" } else { "git-blame-off" });
                a.state.borrow_mut().status_message = msg;
                a.refresh_status();
                a.editor.canvas.queue_draw();
            }));
        }
        {
            let a = Rc::clone(app);
            let rel = active_rel.clone();
            git_sub.append(&menu_item(
                &t("ctx-git-add").replace('_', ""),
                &sc("glcode.gitAdd"),
                has_tab,
                move || {
                    let res = a
                        .state
                        .borrow_mut()
                        .git_add_entries(std::slice::from_ref(&rel));
                    if let Err(e) = res {
                        a.state.borrow_mut().status_message = e;
                    }
                    a.refresh_all();
                },
            ));
        }
        {
            let a = Rc::clone(app);
            let rel = active_rel;
            let can_rb = has_tab
                && !a
                    .state
                    .borrow()
                    .git_rollback_plan(std::slice::from_ref(&rel))
                    .repo_paths
                    .is_empty();
            git_sub.append(&menu_item(
                &t("ctx-git-rollback").replace('_', ""),
                &sc("glcode.gitRollback"),
                can_rb,
                move || {
                    let plan = a
                        .state
                        .borrow()
                        .git_rollback_plan(std::slice::from_ref(&rel));
                    if !plan.repo_paths.is_empty()
                        && git_dialogs::confirm_git(
                            &a,
                            &format!("Rollback changes in '{rel}'?"),
                            "Replaces file with HEAD version.",
                            &a.t("fs-rollback"),
                            true,
                        )
                    {
                        let res = a.state.borrow_mut().git_rollback(&plan);
                        if let Err(e) = res {
                            a.state.borrow_mut().status_message = e;
                        }
                        a.refresh_all();
                        a.editor.canvas.queue_draw();
                    }
                },
            ));
        }
        git_sub.append(&gtk::SeparatorMenuItem::new());
        {
            let a = Rc::clone(app);
            git_sub.append(&menu_item(
                &t("git-push"),
                &sc("glcode.gitPush"),
                true,
                move || {
                    git_dialogs::show_push_dialog(&a);
                },
            ));
        }
        {
            let a = Rc::clone(app);
            git_sub.append(&menu_item(
                &t("git-pull"),
                &sc("glcode.gitPull"),
                true,
                move || {
                    git_dialogs::show_pull_dialog(&a);
                },
            ));
        }
        {
            let a = Rc::clone(app);
            git_sub.append(&menu_item(
                &t("git-fetch"),
                &sc("glcode.gitFetch"),
                true,
                move || {
                    git_dialogs::action_fetch(&a);
                },
            ));
        }
        {
            let a = Rc::clone(app);
            git_sub.append(&menu_item(
                &t("git-branches"),
                &sc("glcode.gitBranches"),
                true,
                move || {
                    git_branch_popup::show_branches_popover(&a, &a.chrome.branch_btn);
                },
            ));
        }
        menu.append(&submenu_item(&t("panel-git"), &git_sub));
        menu.append(&gtk::SeparatorMenuItem::new());
    }

    // 9. Split Editor
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-split-right"),
            &sc("glcode.splitVertical"),
            has_tab,
            move || {
                a.set_editor_split(SplitOrientation::Vertical);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-split-down"),
            &sc("glcode.splitHorizontal"),
            has_tab,
            move || {
                a.set_editor_split(SplitOrientation::Horizontal);
            },
        ));
    }
    if app.state.borrow().layout.editor_split != SplitOrientation::Single {
        {
            let a = Rc::clone(app);
            menu.append(&menu_item(&t("ui-split-swap"), "", true, move || {
                a.swap_split_panes();
            }));
        }
        {
            let a = Rc::clone(app);
            menu.append(&menu_item(
                &t("action-unsplit"),
                &sc("glcode.unsplit"),
                true,
                move || {
                    a.set_editor_split(SplitOrientation::Single);
                },
            ));
        }
    }

    popup_retained_tab_menu(menu, &app.editor.canvas, ev);
}

/// Right-click context menu on an Editor Tab.
pub(crate) fn show_tab_context_menu(app: &Rc<App>, tab_idx: usize, ev: &gdk::EventButton) {
    let Some((is_pinned, current_gid, groups)) = ({
        let wb = app.state.borrow();
        wb.open_tabs
            .get(tab_idx)
            .map(|t| (t.pinned, t.group_id.clone(), wb.tab_groups.clone()))
    }) else {
        return;
    };

    let scale = app.window.scale_factor();
    let menu = tab_groups::new_context_menu();
    let t = |k: &str| app.t(k);
    let sc = |aid: &str| app.shortcut_for(aid);

    {
        let a = Rc::clone(app);
        let pin_lbl = if is_pinned {
            t("tab-unpin")
        } else {
            t("tab-pin")
        };
        menu.append(&menu_item(
            &pin_lbl,
            &sc("glcode.togglePinTab"),
            true,
            move || {
                a.toggle_pin_editor_tab(tab_idx);
            },
        ));
    }

    // Add to Group ▸ submenu
    let group_sub = tab_groups::new_context_menu();
    {
        let a = Rc::clone(app);
        group_sub.append(&menu_item(&t("tab-new-group"), "", true, move || {
            a.prompt_new_editor_tab_group(tab_idx);
        }));
    }
    if !groups.is_empty() {
        group_sub.append(&gtk::SeparatorMenuItem::new());
        for g in &groups {
            let item = gtk::MenuItem::new();
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            h.pack_start(
                &tab_groups::color_dot_image(&g.color, 9, scale),
                false,
                false,
                0,
            );
            let lbl = gtk::Label::new(Some(&g.name));
            lbl.set_halign(gtk::Align::Start);
            h.pack_start(&lbl, true, true, 0);
            if current_gid.as_deref() == Some(g.id.as_str()) {
                let chk = gtk::Label::new(Some("✓"));
                chk.style_context().add_class("glc-bold");
                h.pack_end(&chk, false, false, 0);
            }
            item.add(&h);
            let a = Rc::clone(app);
            let gid = g.id.clone();
            tab_groups::on_menu_activate(&item, move || {
                a.assign_editor_tab_to_group(tab_idx, &gid);
            });
            group_sub.append(&item);
        }
    }
    menu.append(&submenu_item(&t("tab-add-to-group"), &group_sub));

    if current_gid.is_some() {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("tab-remove-from-group"),
            "",
            true,
            move || {
                a.remove_editor_tab_from_group(tab_idx);
            },
        ));
    }

    menu.append(&gtk::SeparatorMenuItem::new());

    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("ui-close"),
            &sc("glcode.closeTab"),
            true,
            move || {
                a.close_tab(tab_idx);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(&t("tab-close-others"), "", true, move || {
            a.close_other_tabs(tab_idx);
        }));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(&t("tab-close-unpinned"), "", true, move || {
            a.close_unpinned_tabs();
        }));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(&t("tab-close-all"), "", true, move || {
            a.close_all_tabs();
        }));
    }
    menu.append(&gtk::SeparatorMenuItem::new());
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-split-right"),
            &sc("glcode.splitVertical"),
            true,
            move || {
                a.state.borrow_mut().secondary_tab = Some(tab_idx);
                a.set_editor_split(SplitOrientation::Vertical);
            },
        ));
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-split-down"),
            &sc("glcode.splitHorizontal"),
            true,
            move || {
                a.state.borrow_mut().secondary_tab = Some(tab_idx);
                a.set_editor_split(SplitOrientation::Horizontal);
            },
        ));
    }
    if app.state.borrow().layout.editor_split != SplitOrientation::Single {
        let a = Rc::clone(app);
        menu.append(&menu_item(
            &t("action-unsplit"),
            &sc("glcode.unsplit"),
            true,
            move || {
                a.set_editor_split(SplitOrientation::Single);
            },
        ));
    }
    menu.append(&gtk::SeparatorMenuItem::new());
    {
        let a = Rc::clone(app);
        let open_fm_label = format!(
            "{} → {}",
            t("ctx-open-in").replace('_', ""),
            t("ctx-open-files")
        );
        menu.append(&menu_item(&open_fm_label, "", true, move || {
            let abs = {
                let wb = a.state.borrow();
                wb.open_tabs.get(tab_idx).map(|t| wb.abs_path(&t.rel_path))
            };
            if let Some(path) = abs {
                super::project_menu::reveal_path_in_file_manager(&a, &path);
            }
        }));
    }
    let page = {
        let wb = app.state.borrow();
        wb.open_tabs
            .get(tab_idx)
            .filter(|t| glcode_core::web_server::is_previewable(Path::new(&t.rel_path)))
            .map(|t| wb.abs_path(&t.rel_path))
    };
    if let Some(path) = page {
        let a = Rc::clone(app);
        let label = format!(
            "{} → {}",
            t("ctx-open-in").replace('_', ""),
            t("ctx-open-browser")
        );
        // Run during `activate`, as the Project view's Open In items do: launched later, the
        // browser misses the click's event and may stay behind the IDE on Wayland.
        let item = gtk::MenuItem::with_label(&label);
        item.connect_activate(move |_| super::project_menu::open_in_browser(&a, &path));
        menu.append(&item);
    }
    {
        let a = Rc::clone(app);
        menu.append(&menu_item(&t("fs-copy-rel"), "", true, move || {
            let rel = a
                .state
                .borrow()
                .open_tabs
                .get(tab_idx)
                .map(|t| t.rel_path.clone());
            if let Some(rel) = rel {
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&rel);
                a.state.borrow_mut().status_message = format!("Copied: {rel}");
                a.refresh_status();
            }
        }));
    }
    popup_retained_tab_menu(menu, &app.chrome.tab_scroll, ev);
}

/// Right-click context menu on an Editor Tab Group chip.
pub(crate) fn show_tab_group_context_menu(app: &Rc<App>, gid: &str, ev: &gdk::EventButton) {
    let Some((collapsed, color, l10n)) = ({
        let wb = app.state.borrow();
        wb.tab_groups
            .iter()
            .find(|g| g.id == gid)
            .map(|g| (g.collapsed, g.color.clone(), wb.l10n.clone()))
    }) else {
        return;
    };

    let scale = app.window.scale_factor();
    let menu = tab_groups::new_context_menu();
    let t = |k: &str| app.t(k);

    {
        let a = Rc::clone(app);
        let gid = gid.to_string();
        let lbl = if collapsed {
            t("tab-group-expand")
        } else {
            t("tab-group-collapse")
        };
        menu.append(&menu_item(&lbl, "", true, move || {
            a.toggle_editor_tab_group_collapsed(&gid);
        }));
    }
    {
        let a = Rc::clone(app);
        let gid = gid.to_string();
        menu.append(&menu_item(&t("tab-group-rename"), "", true, move || {
            a.prompt_rename_editor_tab_group(&gid);
        }));
    }
    {
        let a = Rc::clone(app);
        let gid = gid.to_string();
        let color_sub = tab_groups::build_color_submenu(&l10n, &color, scale, move |hex| {
            a.recolor_editor_tab_group(&gid, &hex);
        });
        menu.append(&submenu_item(&t("tab-group-color"), &color_sub));
    }
    menu.append(&gtk::SeparatorMenuItem::new());
    {
        let a = Rc::clone(app);
        let gid = gid.to_string();
        menu.append(&menu_item(&t("tab-group-ungroup"), "", true, move || {
            a.ungroup_editor_tab_group(&gid);
        }));
    }
    {
        let a = Rc::clone(app);
        let gid = gid.to_string();
        menu.append(&menu_item(&t("tab-group-close"), "", true, move || {
            a.close_editor_tab_group(&gid);
        }));
    }
    popup_retained_tab_menu(menu, &app.chrome.tab_scroll, ev);
}
