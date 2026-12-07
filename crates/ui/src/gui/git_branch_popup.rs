//! Clean-room Header & Status-Bar Branch Switcher Popover (Ctrl+Shift+`).
//!
//! Features:
//! - Live search filtering across quick actions, Recent, Local, Remote branches, and Tags
//! - Collapsible `/` folder grouping (`feature/...`, `fix/...`, `origin/...`)
//! - Current branch badge, tracking upstream label, ahead/behind (`↑N ↓M`), and favorite stars
//! - Wayland-safe inline drill-down action page (Checkout, New Branch from…, Merge, Rebase,
//!   Compare, Highlight/Filter in Graph, Rename, Delete) without fragile nested popup menus.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use glcode_vcs::BranchDetail;
use gtk::prelude::*;

use super::assets::icon_image;
use super::git_dialogs::{
    action_checkout, action_checkout_remote, action_delete_branch, action_delete_tag, action_fetch,
    compare_refs, show_checkout_rev_dialog, show_merge_dialog, show_new_branch_dialog,
    show_pull_dialog, show_push_dialog, show_rebase_dialog, show_rename_branch_dialog,
    show_stash_dialog, show_unstash_dialog, BranchFolder,
};
use super::style::add_class;
use super::{App, BottomTool};
use crate::icons::IconId;

thread_local! {
    static ACTIVE_POPOVER: RefCell<Option<gtk::Popover>> = const { RefCell::new(None) };
}

type RebuildHolder = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type AppAction = Box<dyn Fn(&Rc<App>)>;

#[derive(Debug, Clone)]
enum TargetRef {
    Local(BranchDetail),
    Remote(BranchDetail),
    Tag(String),
}

fn clear_box(b: &gtk::Box) {
    for c in b.children() {
        b.remove(&c);
    }
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

/// Opens the Branch Switcher popover anchored to `anchor` (header branch widget or status bar).
pub(crate) fn show_branches_popover(app: &Rc<App>, anchor: &impl IsA<gtk::Widget>) {
    if app.state.borrow().git_repo.is_none() {
        app.show_bottom(BottomTool::Git, false);
        return;
    }

    // Refresh lightweight branch/tag/recent data before rendering so counts are always live!
    {
        let mut wb = app.state.borrow_mut();
        if let Some(repo) = wb.git_repo.clone() {
            wb.git_branch = repo.current_branch().ok();
            wb.git_branches = repo.branches_detailed(true).unwrap_or_default();
            wb.git_tags = repo.tags().unwrap_or_default();
            wb.git_recent_branches = repo.recent_branches(8);
        }
    }

    let pop = super::one_shot_popover(anchor);
    pop.set_position(gtk::PositionType::Bottom);
    add_class(&pop, "glc-git-branch-pop");

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_transition_duration(120);
    stack.set_size_request(430, 520);

    // ---- Page 1: Main Search + Quick Actions + Folder Tree ----
    let main_page = gtk::Box::new(gtk::Orientation::Vertical, 4);

    let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    search_row.set_margin_start(4);
    search_row.set_margin_end(4);
    search_row.set_margin_top(2);

    let search_entry = gtk::Entry::new();
    search_entry.set_placeholder_text(Some(&app.t("git-search-branches")));
    let scale = anchor.scale_factor();
    let muted = app.state.borrow().theme.ui.text_muted.clone();

    let fetch_btn = gtk::Button::new();
    add_class(&fetch_btn, "glc-icon");
    fetch_btn.set_relief(gtk::ReliefStyle::None);
    fetch_btn.set_tooltip_text(Some(&app.t("git-fetch")));
    fetch_btn.add(&icon_image(IconId::GitFetch, &muted, 15, scale));
    {
        let a = Rc::clone(app);
        let p = pop.clone();
        fetch_btn.connect_clicked(move |_| {
            p.popdown();
            action_fetch(&a);
        });
    }

    let log_btn = gtk::Button::new();
    add_class(&log_btn, "glc-icon");
    log_btn.set_relief(gtk::ReliefStyle::None);
    log_btn.set_tooltip_text(Some(&app.t("git-tab-log")));
    log_btn.add(&icon_image(IconId::History, &muted, 15, scale));
    {
        let a = Rc::clone(app);
        let p = pop.clone();
        log_btn.connect_clicked(move |_| {
            p.popdown();
            a.show_bottom(BottomTool::Git, false);
            a.panels.git_panel.show_log_tab(&a);
        });
    }

    search_row.pack_start(&search_entry, true, true, 0);
    search_row.pack_end(&log_btn, false, false, 0);
    search_row.pack_end(&fetch_btn, false, false, 0);

    let content_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.add(&content_box);

    main_page.pack_start(&search_row, false, false, 0);
    main_page.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        2,
    );
    main_page.pack_start(&sw, true, true, 0);

    // ---- Page 2: Branch / Tag Drill-Down Action Page ----
    let action_page = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let action_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let action_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    action_sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    action_sw.add(&action_box);
    action_page.pack_start(&action_sw, true, true, 0);

    stack.add_named(&main_page, "main");
    stack.add_named(&action_page, "actions");
    stack.set_visible_child_name("main");

    let collapsed_dirs: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::from([
        "group:remote".to_string(),
        "group:tags".to_string(),
    ])));

    let rebuild: Rc<dyn Fn()> = {
        let app = Rc::clone(app);
        let pop = pop.clone();
        let stack = stack.clone();
        let search_entry = search_entry.clone();
        let content_box = content_box.clone();
        let action_box = action_box.clone();
        let collapsed = Rc::clone(&collapsed_dirs);

        // Self-referential rebuild closure via RefCell holder so folder toggles can re-render!
        let holder: RebuildHolder = Rc::new(RefCell::new(None));
        let holder_c = Rc::clone(&holder);
        // The holder and the closure reference each other; break the cycle when the popup
        // closes, or both (with everything they captured) live forever.
        {
            let holder = Rc::clone(&holder);
            pop.connect_closed(move |_| {
                holder.borrow_mut().take();
            });
        }

        let f: Rc<dyn Fn()> = Rc::new(move || {
            let query = search_entry.text().trim().to_ascii_lowercase();
            let searching = !query.is_empty();
            clear_box(&content_box);

            let (branches, tags, recent, favorites, theme, cur_branch) = {
                let wb = app.state.borrow();
                (
                    wb.git_branches.clone(),
                    wb.git_tags.clone(),
                    wb.git_recent_branches.clone(),
                    wb.git_favorite_branches.clone(),
                    wb.theme.clone(),
                    wb.git_branch.clone().unwrap_or_else(|| "HEAD".into()),
                )
            };
            let muted = theme.ui.text_muted.as_str();
            let accent = theme.ui.accent.as_str();
            let warn = theme.ui.warning.as_str();
            let success = theme.ui.success.as_str();
            let scale = content_box.scale_factor();

            let open_actions = {
                let app = Rc::clone(&app);
                let pop = pop.clone();
                let stack = stack.clone();
                let action_box = action_box.clone();
                let cur_branch = cur_branch.clone();
                let holder_c = Rc::clone(&holder_c);
                Rc::new(move |target: TargetRef| {
                    build_action_page(
                        &app,
                        &pop,
                        &stack,
                        &action_box,
                        &cur_branch,
                        target,
                        Rc::clone(&holder_c),
                    );
                    stack.set_visible_child_name("actions");
                })
            };

            // 1. Quick Actions
            let quick_actions: Vec<(IconId, String, String, AppAction)> = vec![
                (
                    IconId::GitPull,
                    app.t("git-update-project"),
                    app.shortcut_for("glcode.gitPull"),
                    Box::new(show_pull_dialog),
                ),
                (
                    IconId::GitCommit,
                    app.t("git-ctx-commit"),
                    app.shortcut_for("glcode.gitCommit"),
                    Box::new(|a| {
                        a.show_bottom(BottomTool::Git, false);
                        a.panels.git_panel.show_commit_tab(a);
                    }),
                ),
                (
                    IconId::GitPush,
                    app.t("git-push"),
                    app.shortcut_for("glcode.gitPush"),
                    Box::new(show_push_dialog),
                ),
                (
                    IconId::Plus,
                    app.t("git-new-branch"),
                    app.shortcut_for("glcode.gitNewBranch"),
                    Box::new(|a| show_new_branch_dialog(a, None)),
                ),
                (
                    IconId::GitTag,
                    app.t("git-checkout-rev"),
                    String::new(),
                    Box::new(show_checkout_rev_dialog),
                ),
                (
                    IconId::GitStash,
                    app.t("git-stash-changes"),
                    app.shortcut_for("glcode.gitStash"),
                    Box::new(show_stash_dialog),
                ),
                (
                    IconId::History,
                    app.t("git-unstash-changes"),
                    String::new(),
                    Box::new(show_unstash_dialog),
                ),
            ];
            let mut any_quick = false;
            for (icon, title, kbd, cb) in quick_actions {
                if searching && !title.to_ascii_lowercase().contains(&query) {
                    continue;
                }
                any_quick = true;
                let btn = gtk::Button::new();
                btn.set_relief(gtk::ReliefStyle::None);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.pack_start(&icon_image(icon, muted, 14, scale), false, false, 0);
                let lbl = gtk::Label::new(Some(&title));
                lbl.set_halign(gtk::Align::Start);
                row.pack_start(&lbl, true, true, 0);
                if !kbd.is_empty() {
                    let k = gtk::Label::new(Some(&kbd));
                    add_class(&k, "glc-muted");
                    add_class(&k, "glc-small");
                    row.pack_end(&k, false, false, 0);
                }
                btn.add(&row);
                let a = Rc::clone(&app);
                let p = pop.clone();
                btn.connect_clicked(move |_| {
                    p.popdown();
                    cb(&a);
                });
                content_box.pack_start(&btn, false, false, 0);
            }
            if any_quick {
                content_box.pack_start(
                    &gtk::Separator::new(gtk::Orientation::Horizontal),
                    false,
                    false,
                    3,
                );
            }

            let make_group_header = |group_key: &str, title: &str, count: usize| -> bool {
                let is_open = searching || !collapsed.borrow().contains(group_key);
                let btn = gtk::Button::new();
                btn.set_relief(gtk::ReliefStyle::None);
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let chev = if is_open {
                    IconId::ChevronDown
                } else {
                    IconId::ChevronRight
                };
                h.pack_start(&icon_image(chev, muted, 12, scale), false, false, 0);
                let lbl = gtk::Label::new(None);
                lbl.set_markup(&format!(
                    "<span foreground='{muted}' weight='bold'>{}</span>  <span foreground='{muted}' size='small'>{count}</span>",
                    esc(title)
                ));
                lbl.set_halign(gtk::Align::Start);
                h.pack_start(&lbl, true, true, 0);
                btn.add(&h);
                let gk = group_key.to_string();
                let col = Rc::clone(&collapsed);
                let hc = Rc::clone(&holder_c);
                btn.connect_clicked(move |_| {
                    {
                        let mut set = col.borrow_mut();
                        if !set.insert(gk.clone()) {
                            set.remove(&gk);
                        }
                    }
                    if let Some(ref f) = *hc.borrow() {
                        f();
                    }
                });
                content_box.pack_start(&btn, false, false, 0);
                is_open
            };

            let render_branch_row = |br: &BranchDetail, leaf_name: &str, indent_px: i32| {
                let btn = gtk::Button::new();
                btn.set_relief(gtk::ReliefStyle::None);
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                h.set_margin_start(indent_px);

                let is_fav = favorites.contains(&br.name);
                let (icon, col) = if is_fav {
                    (IconId::Star, warn)
                } else if br.is_current {
                    (IconId::GitBranch, accent)
                } else if br.is_remote {
                    (IconId::Cloud, muted)
                } else {
                    (IconId::GitBranch, muted)
                };
                h.pack_start(&icon_image(icon, col, 14, scale), false, false, 0);

                let name_lbl = gtk::Label::new(None);
                if br.is_current {
                    name_lbl.set_markup(&format!(
                        "<span foreground='{accent}' weight='bold'>{}</span>",
                        esc(leaf_name)
                    ));
                } else {
                    name_lbl.set_text(leaf_name);
                }
                name_lbl.set_halign(gtk::Align::Start);
                name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                h.pack_start(&name_lbl, true, true, 0);

                if br.ahead > 0 || br.behind > 0 {
                    let mut track = String::new();
                    if br.ahead > 0 {
                        track.push_str(&format!(
                            "<span foreground='{success}'>↑{}</span>",
                            br.ahead
                        ));
                    }
                    if br.behind > 0 {
                        if !track.is_empty() {
                            track.push(' ');
                        }
                        track.push_str(&format!("<span foreground='{warn}'>↓{}</span>", br.behind));
                    }
                    let tr = gtk::Label::new(None);
                    tr.set_markup(&track);
                    add_class(&tr, "glc-small");
                    h.pack_end(&tr, false, false, 2);
                }

                if let Some(ref up) = br.upstream {
                    let up_lbl = gtk::Label::new(Some(up));
                    add_class(&up_lbl, "glc-muted");
                    add_class(&up_lbl, "glc-small");
                    up_lbl.set_ellipsize(pango::EllipsizeMode::Start);
                    up_lbl.set_max_width_chars(22);
                    h.pack_end(&up_lbl, false, false, 2);
                }
                h.pack_end(
                    &icon_image(IconId::ChevronRight, muted, 11, scale),
                    false,
                    false,
                    0,
                );

                btn.add(&h);
                let oa = Rc::clone(&open_actions);
                let target = if br.is_remote {
                    TargetRef::Remote(br.clone())
                } else {
                    TargetRef::Local(br.clone())
                };
                btn.connect_clicked(move |_| oa(target.clone()));
                content_box.pack_start(&btn, false, false, 0);
            };

            #[allow(clippy::too_many_arguments)]
            fn render_folder(
                content_box: &gtk::Box,
                prefix: &str,
                folder: &BranchFolder<&BranchDetail>,
                depth: i32,
                searching: bool,
                collapsed: &Rc<RefCell<HashSet<String>>>,
                holder_c: &RebuildHolder,
                muted: &str,
                scale: i32,
                render_leaf: &dyn Fn(&BranchDetail, &str, i32),
            ) {
                for (fname, sub) in &folder.folders {
                    let key = format!("dir:{prefix}/{fname}");
                    let is_open = searching || !collapsed.borrow().contains(&key);
                    let btn = gtk::Button::new();
                    btn.set_relief(gtk::ReliefStyle::None);
                    let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    h.set_margin_start(depth * 14);
                    h.pack_start(
                        &icon_image(
                            if is_open {
                                IconId::ChevronDown
                            } else {
                                IconId::ChevronRight
                            },
                            muted,
                            11,
                            scale,
                        ),
                        false,
                        false,
                        0,
                    );
                    h.pack_start(
                        &icon_image(IconId::Folder, muted, 14, scale),
                        false,
                        false,
                        0,
                    );
                    let lbl = gtk::Label::new(Some(fname));
                    lbl.set_halign(gtk::Align::Start);
                    h.pack_start(&lbl, true, true, 0);
                    btn.add(&h);
                    let k = key.clone();
                    let col = Rc::clone(collapsed);
                    let hc = Rc::clone(holder_c);
                    btn.connect_clicked(move |_| {
                        {
                            let mut set = col.borrow_mut();
                            if !set.insert(k.clone()) {
                                set.remove(&k);
                            }
                        }
                        if let Some(ref f) = *hc.borrow() {
                            f();
                        }
                    });
                    content_box.pack_start(&btn, false, false, 0);
                    if is_open {
                        render_folder(
                            content_box,
                            &format!("{prefix}/{fname}"),
                            sub,
                            depth + 1,
                            searching,
                            collapsed,
                            holder_c,
                            muted,
                            scale,
                            render_leaf,
                        );
                    }
                }
                for (leaf, br) in &folder.leaves {
                    render_leaf(br, leaf, depth * 14 + 12);
                }
            }

            let matches = |s: &str| !searching || s.to_ascii_lowercase().contains(&query);

            // 2. Recent branches
            let recent_branches: Vec<&BranchDetail> = recent
                .iter()
                .filter_map(|name| branches.iter().find(|b| !b.is_remote && b.name == *name))
                .filter(|b| matches(&b.name))
                .collect();
            if !recent_branches.is_empty()
                && make_group_header("group:recent", &app.t("git-recent"), recent_branches.len())
            {
                for br in recent_branches {
                    render_branch_row(br, &br.name, 14);
                }
            }

            // 3. Local branches (favorites sorted first, then folder-grouped on `/`)
            let mut local_list: Vec<&BranchDetail> = branches
                .iter()
                .filter(|b| !b.is_remote && matches(&b.name))
                .collect();
            local_list.sort_by(|a, b| {
                let fa = favorites.contains(&a.name);
                let fb = favorites.contains(&b.name);
                fb.cmp(&fa)
                    .then_with(|| b.is_current.cmp(&a.is_current))
                    .then_with(|| a.name.cmp(&b.name))
            });
            if !local_list.is_empty()
                && make_group_header("group:local", &app.t("git-local"), local_list.len())
            {
                let mut tree: BranchFolder<&BranchDetail> = BranchFolder::default();
                for br in local_list {
                    tree.insert(&br.name, br);
                }
                render_folder(
                    &content_box,
                    "local",
                    &tree,
                    1,
                    searching,
                    &collapsed,
                    &holder_c,
                    muted,
                    scale,
                    &render_branch_row,
                );
            }

            // 4. Remote branches (grouped by remote -> `/` folders)
            let remote_list: Vec<&BranchDetail> = branches
                .iter()
                .filter(|b| b.is_remote && matches(&b.name))
                .collect();
            if !remote_list.is_empty()
                && make_group_header("group:remote", &app.t("git-remote"), remote_list.len())
            {
                let mut tree: BranchFolder<&BranchDetail> = BranchFolder::default();
                for br in remote_list {
                    tree.insert(&br.name, br);
                }
                render_folder(
                    &content_box,
                    "remote",
                    &tree,
                    1,
                    searching,
                    &collapsed,
                    &holder_c,
                    muted,
                    scale,
                    &render_branch_row,
                );
            }

            // 5. Tags
            let tag_list: Vec<_> = tags.iter().filter(|t| matches(&t.name)).collect();
            if !tag_list.is_empty()
                && make_group_header("group:tags", &app.t("git-tags"), tag_list.len())
            {
                for tag in tag_list.iter().take(120) {
                    let btn = gtk::Button::new();
                    btn.set_relief(gtk::ReliefStyle::None);
                    let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    h.set_margin_start(16);
                    h.pack_start(
                        &icon_image(IconId::GitTag, warn, 14, scale),
                        false,
                        false,
                        0,
                    );
                    let lbl = gtk::Label::new(Some(&tag.name));
                    lbl.set_halign(gtk::Align::Start);
                    lbl.set_ellipsize(pango::EllipsizeMode::End);
                    let sha = gtk::Label::new(Some(&tag.commit_short));
                    add_class(&sha, "glc-mono");
                    add_class(&sha, "glc-muted");
                    add_class(&sha, "glc-small");
                    h.pack_start(&lbl, true, true, 0);
                    h.pack_end(&sha, false, false, 2);
                    h.pack_end(
                        &icon_image(IconId::ChevronRight, muted, 11, scale),
                        false,
                        false,
                        0,
                    );
                    btn.add(&h);
                    let oa = Rc::clone(&open_actions);
                    let tn = tag.name.clone();
                    btn.connect_clicked(move |_| oa(TargetRef::Tag(tn.clone())));
                    content_box.pack_start(&btn, false, false, 0);
                }
            }

            content_box.show_all();
        });
        *holder.borrow_mut() = Some(Rc::clone(&f));
        f
    };

    rebuild();
    {
        let rb = Rc::clone(&rebuild);
        search_entry.connect_changed(move |_| rb());
    }
    {
        let p = pop.clone();
        search_entry.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                p.popdown();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }

    pop.add(&stack);
    pop.show_all();
    pop.popup();
    search_entry.grab_focus();
    ACTIVE_POPOVER.with(|slot| *slot.borrow_mut() = Some(pop));
}

fn build_action_page(
    app: &Rc<App>,
    pop: &gtk::Popover,
    stack: &gtk::Stack,
    action_box: &gtk::Box,
    cur_branch: &str,
    target: TargetRef,
    rebuild_main: RebuildHolder,
) {
    clear_box(action_box);
    let scale = action_box.scale_factor();
    let (muted, warn) = {
        let wb = app.state.borrow();
        (wb.theme.ui.text_muted.clone(), wb.theme.ui.warning.clone())
    };

    let (title, is_local, is_current, name) = match &target {
        TargetRef::Local(b) => (b.name.clone(), true, b.is_current, b.name.clone()),
        TargetRef::Remote(b) => (b.name.clone(), false, false, b.name.clone()),
        TargetRef::Tag(t) => (format!("tag: {t}"), false, false, t.clone()),
    };

    // Header: ← Back | Title | Favorite Star (for local branches)
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    hdr.set_margin_start(4);
    hdr.set_margin_end(4);
    hdr.set_margin_top(2);
    let back_btn = gtk::Button::new();
    add_class(&back_btn, "glc-icon");
    back_btn.set_relief(gtk::ReliefStyle::None);
    back_btn.add(&icon_image(IconId::ArrowLeft, &muted, 15, scale));
    {
        let st = stack.clone();
        back_btn.connect_clicked(move |_| st.set_visible_child_name("main"));
    }
    let title_lbl = gtk::Label::new(Some(&title));
    add_class(&title_lbl, "glc-bold");
    title_lbl.set_halign(gtk::Align::Start);
    title_lbl.set_ellipsize(pango::EllipsizeMode::Middle);

    hdr.pack_start(&back_btn, false, false, 0);
    hdr.pack_start(&title_lbl, true, true, 0);

    if is_local {
        let is_fav = app.state.borrow().git_favorite_branches.contains(&name);
        let fav_btn = gtk::Button::new();
        add_class(&fav_btn, "glc-icon");
        fav_btn.set_relief(gtk::ReliefStyle::None);
        fav_btn.set_tooltip_text(Some("Toggle Favorite"));
        fav_btn.add(&icon_image(
            IconId::Star,
            if is_fav { &warn } else { &muted },
            15,
            scale,
        ));
        {
            let a = Rc::clone(app);
            let n = name.clone();
            let rm = Rc::clone(&rebuild_main);
            let st = stack.clone();
            fav_btn.connect_clicked(move |_| {
                a.state.borrow_mut().toggle_favorite_branch(&n);
                if let Some(ref f) = *rm.borrow() {
                    f();
                }
                st.set_visible_child_name("main");
            });
        }
        hdr.pack_end(&fav_btn, false, false, 0);
    }

    action_box.pack_start(&hdr, false, false, 0);
    action_box.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        3,
    );

    let add_btn = |icon: IconId, label: String, cb: AppAction| {
        let btn = gtk::Button::new();
        btn.set_relief(gtk::ReliefStyle::None);
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.pack_start(&icon_image(icon, &muted, 14, scale), false, false, 0);
        let l = gtk::Label::new(Some(&label));
        l.set_halign(gtk::Align::Start);
        h.pack_start(&l, true, true, 0);
        btn.add(&h);
        let a = Rc::clone(app);
        let p = pop.clone();
        btn.connect_clicked(move |_| {
            p.popdown();
            cb(&a);
        });
        action_box.pack_start(&btn, false, false, 0);
    };

    match target {
        TargetRef::Local(br) => {
            if !is_current {
                let n = br.name.clone();
                add_btn(
                    IconId::Check,
                    app.t("git-checkout"),
                    Box::new(move |a| action_checkout(a, &n)),
                );
            }
            {
                let n = br.name.clone();
                let lbl = app
                    .state
                    .borrow()
                    .l10n
                    .t_args("git-new-branch-from", &[("ref", &n)]);
                add_btn(
                    IconId::Plus,
                    lbl,
                    Box::new(move |a| show_new_branch_dialog(a, Some(&n))),
                );
            }
            action_box.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                3,
            );
            if !is_current {
                let n = br.name.clone();
                add_btn(
                    IconId::GitMerge,
                    format!("Merge '{}' into '{cur_branch}'…", br.name),
                    Box::new(move |a| show_merge_dialog(a, Some(&n))),
                );
                let n2 = br.name.clone();
                add_btn(
                    IconId::GitBranch,
                    format!("Rebase '{cur_branch}' onto '{}'…", br.name),
                    Box::new(move |a| show_rebase_dialog(a, Some(&n2))),
                );
                let n3 = br.name.clone();
                add_btn(
                    IconId::GitDiff,
                    app.t("git-compare-current"),
                    Box::new(move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &n3, Some("HEAD"), None);
                        }
                    }),
                );
                action_box.pack_start(
                    &gtk::Separator::new(gtk::Orientation::Horizontal),
                    false,
                    false,
                    3,
                );
            }
            {
                let n = br.name.clone();
                add_btn(
                    IconId::Crosshair,
                    app.t("git-highlight-branch"),
                    Box::new(move |a| {
                        a.show_bottom(BottomTool::Git, false);
                        a.panels.git_panel.show_log_tab(a);
                        a.panels
                            .git_panel
                            .graph
                            .highlight_branch(a, Some(n.clone()));
                    }),
                );
            }
            {
                let n = br.name.clone();
                add_btn(
                    IconId::Filter,
                    app.t("git-filter-by-branch"),
                    Box::new(move |a| {
                        a.show_bottom(BottomTool::Git, false);
                        a.panels.git_panel.show_log_tab(a);
                        a.panels.git_panel.filter_by_branch(a, Some(n.clone()));
                    }),
                );
            }
            action_box.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                3,
            );
            if is_current {
                add_btn(
                    IconId::GitPush,
                    app.t("git-push"),
                    Box::new(show_push_dialog),
                );
            }
            {
                let n = br.name.clone();
                add_btn(
                    IconId::Pencil,
                    app.t("git-rename-branch"),
                    Box::new(move |a| show_rename_branch_dialog(a, &n)),
                );
            }
            if !is_current {
                let n = br.name.clone();
                add_btn(
                    IconId::Trash,
                    app.t("git-delete-branch"),
                    Box::new(move |a| action_delete_branch(a, &n, false, false)),
                );
            }
        }
        TargetRef::Remote(br) => {
            {
                let n = br.name.clone();
                add_btn(
                    IconId::Check,
                    app.t("git-checkout-remote"),
                    Box::new(move |a| action_checkout_remote(a, &n)),
                );
            }
            {
                let n = br.name.clone();
                let lbl = app
                    .state
                    .borrow()
                    .l10n
                    .t_args("git-new-branch-from", &[("ref", &n)]);
                add_btn(
                    IconId::Plus,
                    lbl,
                    Box::new(move |a| show_new_branch_dialog(a, Some(&n))),
                );
            }
            action_box.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                3,
            );
            {
                let n = br.name.clone();
                add_btn(
                    IconId::GitMerge,
                    format!("Merge '{}' into '{cur_branch}'…", br.name),
                    Box::new(move |a| show_merge_dialog(a, Some(&n))),
                );
            }
            {
                let n = br.name.clone();
                add_btn(
                    IconId::GitBranch,
                    format!("Rebase '{cur_branch}' onto '{}'…", br.name),
                    Box::new(move |a| show_rebase_dialog(a, Some(&n))),
                );
            }
            {
                let n = br.name.clone();
                add_btn(
                    IconId::GitDiff,
                    app.t("git-compare-current"),
                    Box::new(move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &n, Some("HEAD"), None);
                        }
                    }),
                );
            }
            action_box.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                3,
            );
            {
                let n = br.name.clone();
                add_btn(
                    IconId::Filter,
                    app.t("git-filter-by-branch"),
                    Box::new(move |a| {
                        a.show_bottom(BottomTool::Git, false);
                        a.panels.git_panel.show_log_tab(a);
                        a.panels.git_panel.filter_by_branch(a, Some(n.clone()));
                    }),
                );
            }
            {
                let n = br.name.clone();
                add_btn(
                    IconId::Trash,
                    app.t("git-delete-branch"),
                    Box::new(move |a| action_delete_branch(a, &n, true, false)),
                );
            }
        }
        TargetRef::Tag(tag) => {
            {
                let t = tag.clone();
                add_btn(
                    IconId::Check,
                    app.t("git-checkout"),
                    Box::new(move |a| action_checkout(a, &t)),
                );
            }
            {
                let t = tag.clone();
                let lbl = app
                    .state
                    .borrow()
                    .l10n
                    .t_args("git-new-branch-from", &[("ref", &t)]);
                add_btn(
                    IconId::Plus,
                    lbl,
                    Box::new(move |a| show_new_branch_dialog(a, Some(&t))),
                );
            }
            {
                let t = tag.clone();
                add_btn(
                    IconId::GitDiff,
                    app.t("git-compare-current"),
                    Box::new(move |a| {
                        let repo = a.state.borrow().git_repo.clone();
                        if let Some(repo) = repo {
                            compare_refs(a, &repo, &t, Some("HEAD"), None);
                        }
                    }),
                );
            }
            action_box.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                3,
            );
            {
                let t = tag.clone();
                add_btn(
                    IconId::Trash,
                    app.t("git-delete-tag"),
                    Box::new(move |a| action_delete_tag(a, &t)),
                );
            }
        }
    }

    action_box.show_all();
}
