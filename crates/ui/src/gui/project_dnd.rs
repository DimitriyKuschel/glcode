//! Drag and drop for the Project view and editor area:
//! - drag rows inside the tree to move them into a directory (Ctrl+drag copies), with the
//!   target folder highlighted, auto-expand on hover and auto-scroll near the edges;
//! - drop files from a file manager into the tree (copied into the folder under the pointer);
//! - drag rows out of the tree to other applications (`text/uri-list`);
//! - drop files onto the editor to open them, or onto the terminal to paste quoted paths.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;

use super::assets::{icon_surface, scaled};
use super::panels::{COL_IS_DIR, COL_KEY};
use super::project_menu::{self, display_name, parent_rel, selected_targets, Target};
use super::style::{add_class, file_type_color, Rgb};
use super::App;
use crate::fileops::{rel_is_same_or_inside, TransferMode};
use crate::icons::IconId;

const URI_LIST: &str = "text/uri-list";
const EDGE_SCROLL_ZONE: i32 = 28;

/// Per-window drag and drop state.
#[derive(Default)]
pub(crate) struct DndState {
    /// Rows being dragged out of the tree (captured at drag-begin).
    items: RefCell<Vec<Target>>,
    /// While set, the tree selection cannot change: a press on an already selected row may be
    /// the start of a multi-row drag, so the selection collapses only on release.
    block_selection: Rc<Cell<bool>>,
    pending_click: RefCell<Option<gtk::TreePath>>,
    hover: RefCell<Option<gtk::TreePath>>,
    expand_timer: RefCell<Option<glib::SourceId>>,
    scroll_dir: Rc<Cell<i32>>,
    scroll_timer: RefCell<Option<glib::SourceId>>,
    /// "Don't ask again" for move confirmations (this session).
    dont_ask_move: Cell<bool>,
    /// The last left-button press landed on a row (drags may only start from rows).
    press_on_row: Cell<bool>,
}

impl DndState {
    /// Re-enables selection changes (called before programmatic selection updates).
    pub fn reset_selection_block(&self) {
        self.block_selection.set(false);
        self.pending_click.borrow_mut().take();
    }

    fn stop_timers(&self) {
        if let Some(id) = self.expand_timer.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.scroll_timer.borrow_mut().take() {
            id.remove();
        }
        self.scroll_dir.set(0);
        self.hover.borrow_mut().take();
    }
}

fn uri_targets() -> [gtk::TargetEntry; 1] {
    [gtk::TargetEntry::new(
        URI_LIST,
        gtk::TargetFlags::empty(),
        0,
    )]
}

fn row_key(store: &gtk::TreeStore, iter: &gtk::TreeIter) -> (String, bool) {
    (
        store
            .value(iter, COL_KEY as i32)
            .get::<String>()
            .unwrap_or_default(),
        store
            .value(iter, COL_IS_DIR as i32)
            .get::<bool>()
            .unwrap_or(false),
    )
}

/// Folder (workspace-relative) receiving a drop at widget coordinates, plus the tree row to
/// highlight. Dropping on a file targets its folder; empty space targets the project root.
fn drop_target(app: &App, x: i32, y: i32) -> (String, Option<gtk::TreePath>) {
    let tree = &app.panels.project_tree;
    let store = &app.panels.project_store;
    if let Some((Some(path), _)) = tree.dest_row_at_pos(x, y) {
        if let Some(iter) = store.iter(&path) {
            let (key, is_dir) = row_key(store, &iter);
            if is_dir {
                return (key, Some(path));
            }
            return match store.iter_parent(&iter) {
                Some(parent) => (row_key(store, &parent).0, store.path(&parent)),
                None => (parent_rel(&key), None),
            };
        }
    }
    let root_row = store
        .iter_first()
        .filter(|it| row_key(store, it) == (String::new(), true))
        .and_then(|it| store.path(&it));
    (String::new(), root_row)
}

/// Whether moving/copying the dragged `items` into `dir` makes sense.
fn internal_drop_allowed(items: &[Target], dir: &str, action: gdk::DragAction) -> bool {
    if items.is_empty() || items.iter().any(|t| t.rel.is_empty()) {
        return false;
    }
    // Never into itself or one of its own subdirectories.
    if items
        .iter()
        .any(|t| t.is_dir && rel_is_same_or_inside(dir, &t.rel) && !t.rel.is_empty())
    {
        return false;
    }
    // Moving into the folder the items already live in is a no-op.
    !(action == gdk::DragAction::MOVE && items.iter().all(|t| parent_rel(&t.rel) == dir))
}

fn is_internal(app: &App, ctx: &gdk::DragContext) -> bool {
    ctx.drag_get_source_widget()
        .is_some_and(|w| w == *app.panels.project_tree.upcast_ref::<gtk::Widget>())
}

/// Tree-internal drags move by default (Ctrl restricts the offer to copy); external drops copy.
fn choose_action(ctx: &gdk::DragContext, internal: bool) -> gdk::DragAction {
    let offered = ctx.actions();
    if internal {
        if offered.contains(gdk::DragAction::MOVE) {
            gdk::DragAction::MOVE
        } else {
            gdk::DragAction::COPY
        }
    } else if offered.contains(gdk::DragAction::COPY) {
        gdk::DragAction::COPY
    } else if offered.contains(gdk::DragAction::MOVE) {
        gdk::DragAction::MOVE
    } else {
        gdk::DragAction::empty()
    }
}

/// Drag icon: file/folder glyph plus a label ("main.go" or "3 items") on a rounded pill.
fn drag_icon(app: &App, items: &[Target]) -> Option<cairo::ImageSurface> {
    let tree = &app.panels.project_tree;
    let (label, icon, tint, bg, border) = {
        let wb = app.state.borrow();
        let (label, icon, tint) = match items {
            [one] => {
                let name = display_name(app, &one.rel);
                if one.is_dir {
                    (name, IconId::Folder, wb.theme.ui.text_muted.clone())
                } else {
                    let color = file_type_color(&name).to_string();
                    (name, IconId::FileCode, color)
                }
            }
            many => (
                wb.l10n
                    .t_args("dnd-items", &[("count", &many.len().to_string())]),
                IconId::Layers,
                wb.theme.ui.accent.clone(),
            ),
        };
        (
            label,
            icon,
            tint,
            Rgb::hex(&wb.theme.ui.panel_bg),
            Rgb::hex(&wb.theme.ui.accent),
        )
    };
    let layout = tree.create_pango_layout(Some(&label));
    let (tw, th) = layout.pixel_size();
    let icon_px = scaled(16);
    let (w, h) = (tw + icon_px + 26, th.max(icon_px) + 12);
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let cr = cairo::Context::new(&surface).ok()?;
    let r = 7.0;
    let (fw, fh) = (w as f64 - 1.0, h as f64 - 1.0);
    cr.new_sub_path();
    cr.arc(fw - r, r + 0.5, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(fw - r, fh - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(
        r + 0.5,
        fh - r,
        r,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        r + 0.5,
        r + 0.5,
        r,
        std::f64::consts::PI,
        1.5 * std::f64::consts::PI,
    );
    cr.close_path();
    bg.set_alpha(&cr, 0.96);
    let _ = cr.fill_preserve();
    border.set_alpha(&cr, 0.9);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    if let Some(glyph) = icon_surface(icon, &tint, 16, 1) {
        let _ = cr.set_source_surface(&glyph, 9.0, ((h - icon_px) / 2) as f64);
        let _ = cr.paint();
    }
    gtk::render_layout(
        &tree.style_context(),
        &cr,
        f64::from(icon_px + 15),
        ((h - th) / 2) as f64,
        &layout,
    );
    drop(cr);
    // Hotspot outside the pill: it floats below-right of the pointer, keeping the folder
    // under the pointer readable.
    surface.set_device_offset(16.0, 14.0);
    Some(surface)
}

/// Renders a Wayland-safe floating pill drag icon for reordering editor or terminal tabs.
pub(crate) fn tab_drag_icon(
    app: &App,
    icon: IconId,
    tint: &str,
    label: &str,
) -> Option<cairo::ImageSurface> {
    let widget = &app.panels.project_tree;
    let (bg, border) = {
        let wb = app.state.borrow();
        (
            Rgb::hex(&wb.theme.ui.panel_bg),
            Rgb::hex(&wb.theme.ui.accent),
        )
    };
    let layout = widget.create_pango_layout(Some(label));
    let (tw, th) = layout.pixel_size();
    let icon_px = scaled(14);
    let (w, h) = (tw + icon_px + 24, th.max(icon_px) + 10);
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let cr = cairo::Context::new(&surface).ok()?;
    let r = 6.0;
    let (fw, fh) = (w as f64 - 1.0, h as f64 - 1.0);
    cr.new_sub_path();
    cr.arc(fw - r, r + 0.5, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(fw - r, fh - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(
        r + 0.5,
        fh - r,
        r,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        r + 0.5,
        r + 0.5,
        r,
        std::f64::consts::PI,
        1.5 * std::f64::consts::PI,
    );
    cr.close_path();
    bg.set_alpha(&cr, 0.96);
    let _ = cr.fill_preserve();
    border.set_alpha(&cr, 0.9);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    if let Some(glyph) = icon_surface(icon, tint, 14, 1) {
        let _ = cr.set_source_surface(&glyph, 8.0, ((h - icon_px) / 2) as f64);
        let _ = cr.paint();
    }
    gtk::render_layout(
        &widget.style_context(),
        &cr,
        f64::from(icon_px + 14),
        ((h - th) / 2) as f64,
        &layout,
    );
    drop(cr);
    surface.set_device_offset(12.0, 12.0);
    Some(surface)
}

fn confirm_move(app: &App, items: &[PathBuf], dir: &str) -> bool {
    if app.dnd.dont_ask_move.get() {
        return true;
    }
    let (title, note, move_label, dont_ask, cancel) = {
        let wb = app.state.borrow();
        let dir_name = if dir.is_empty() {
            wb.detection.name.clone()
        } else {
            dir.to_string()
        };
        let title = match items {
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
        };
        (
            title,
            wb.l10n.t("dnd-move-note"),
            wb.l10n.t("dnd-move"),
            wb.l10n.t("dnd-dont-ask"),
            wb.l10n.t("ui-cancel"),
        )
    };
    let dialog = gtk::MessageDialog::new(
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Other,
        gtk::ButtonsType::None,
        &title,
    );
    dialog.set_secondary_text(Some(&note));
    let check = gtk::CheckButton::with_label(&dont_ask);
    add_class(&check, "glc-dialog-check");
    if let Ok(area) = dialog.message_area().downcast::<gtk::Box>() {
        area.pack_start(&check, false, false, 4);
        check.show();
    }
    dialog.add_button(&cancel, gtk::ResponseType::Cancel);
    let ok = dialog.add_button(&move_label, gtk::ResponseType::Accept);
    add_class(&ok, "suggested-action");
    dialog.set_default_response(gtk::ResponseType::Accept);
    // Enter must confirm the move, never silently tick "don't ask again".
    ok.grab_focus();
    let resp = dialog.run();
    let remember = check.is_active();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    let accepted = resp == gtk::ResponseType::Accept;
    if accepted && remember {
        app.dnd.dont_ask_move.set(true);
    }
    accepted
}

fn perform_drop(
    app: &Rc<App>,
    paths: Vec<PathBuf>,
    dir: String,
    internal: bool,
    action: gdk::DragAction,
) {
    let mode = if action == gdk::DragAction::MOVE {
        TransferMode::Move
    } else {
        TransferMode::Copy
    };
    if internal && mode == TransferMode::Move {
        project_menu::move_with_references(app, &paths, &dir, || confirm_move(app, &paths, &dir));
        app.panels.project_tree.grab_focus();
        return;
    }
    project_menu::transfer_in_background(app, &paths, &dir, mode, |_| {});
    app.panels.project_tree.grab_focus();
}

fn uris_to_paths(data: &gtk::SelectionData) -> Vec<PathBuf> {
    data.uris()
        .iter()
        .filter_map(|u| gio::File::for_uri(u).path())
        .collect()
}

fn ensure_scroll_timer(app: &Rc<App>) {
    if app.dnd.scroll_timer.borrow().is_some() {
        return;
    }
    let app2 = Rc::clone(app);
    let id = glib::timeout_add_local(Duration::from_millis(40), move || {
        let dir = app2.dnd.scroll_dir.get();
        if dir == 0 {
            app2.dnd.scroll_timer.borrow_mut().take();
            return glib::ControlFlow::Break;
        }
        if let Some(adj) = app2.panels.project_tree.vadjustment() {
            let max = adj.upper() - adj.page_size();
            adj.set_value(
                (adj.value() + dir as f64 * 14.0).clamp(adj.lower(), max.max(adj.lower())),
            );
        }
        glib::ControlFlow::Continue
    });
    *app.dnd.scroll_timer.borrow_mut() = Some(id);
}

/// Expands a collapsed folder after the pointer rests on it for a moment during a drag.
fn schedule_expand(app: &Rc<App>, path: Option<gtk::TreePath>) {
    let same = *app.dnd.hover.borrow() == path;
    if same {
        return;
    }
    if let Some(id) = app.dnd.expand_timer.borrow_mut().take() {
        id.remove();
    }
    *app.dnd.hover.borrow_mut() = path.clone();
    let Some(path) = path else { return };
    let tree = &app.panels.project_tree;
    let store = &app.panels.project_store;
    let expandable = store
        .iter(&path)
        .is_some_and(|it| row_key(store, &it).1 && store.iter_has_child(&it))
        && !tree.row_expanded(&path);
    if !expandable {
        return;
    }
    let app2 = Rc::clone(app);
    let id = glib::timeout_add_local_once(Duration::from_millis(650), move || {
        app2.dnd.expand_timer.borrow_mut().take();
        if *app2.dnd.hover.borrow() == Some(path.clone()) {
            app2.panels.project_tree.expand_row(&path, false);
        }
    });
    *app.dnd.expand_timer.borrow_mut() = Some(id);
}

pub(crate) fn connect(app: &Rc<App>) {
    let tree = &app.panels.project_tree;

    // ---- selection guard for multi-row drags ----
    {
        let block = Rc::clone(&app.dnd.block_selection);
        tree.selection()
            .set_select_function(Some(Box::new(move |_, _, _, _| !block.get())));
    }
    {
        let app = Rc::clone(app);
        tree.connect_button_press_event(move |tree, ev| {
            let plain = !ev
                .state()
                .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK);
            app.dnd.reset_selection_block();
            if ev.button() == 1 {
                let (x, y) = ev.position();
                let on_row = matches!(
                    tree.path_at_pos(x as i32, y as i32),
                    Some((Some(_), _, _, _))
                );
                app.dnd.press_on_row.set(on_row);
            }
            if ev.button() == 1 && ev.event_type() == gdk::EventType::ButtonPress && plain {
                let (x, y) = ev.position();
                if let Some((Some(path), _, _, _)) = tree.path_at_pos(x as i32, y as i32) {
                    let selection = tree.selection();
                    if selection.path_is_selected(&path) && selection.count_selected_rows() > 1 {
                        app.dnd.block_selection.set(true);
                        *app.dnd.pending_click.borrow_mut() = Some(path);
                    }
                }
            }
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        tree.connect_button_release_event(move |tree, ev| {
            if ev.button() == 1 {
                let pending = app.dnd.pending_click.borrow_mut().take();
                app.dnd.block_selection.set(false);
                if let Some(path) = pending {
                    // A plain click (no drag) on one row of a multi-selection selects just it.
                    tree.set_cursor(&path, None::<&gtk::TreeViewColumn>, false);
                }
            }
            glib::Propagation::Proceed
        });
    }

    // ---- drag source ----
    tree.drag_source_set(
        gdk::ModifierType::BUTTON1_MASK,
        &uri_targets(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    {
        let app = Rc::clone(app);
        tree.connect_drag_begin(move |_, ctx| {
            app.dnd.pending_click.borrow_mut().take();
            let items: Vec<Target> = if app.dnd.press_on_row.get() {
                selected_targets(&app)
                    .into_iter()
                    .filter(|t| !t.rel.is_empty())
                    .collect()
            } else {
                Vec::new()
            };
            if items.is_empty() {
                // Started on empty space or the project root: nothing to drag.
                app.dnd.block_selection.set(false);
                let ctx = ctx.clone();
                glib::idle_add_local_once(move || ctx.drag_cancel());
                return;
            }
            if let Some(icon) = drag_icon(&app, &items) {
                ctx.drag_set_icon_surface(&icon);
            }
            *app.dnd.items.borrow_mut() = items;
        });
    }
    {
        let app = Rc::clone(app);
        tree.connect_drag_data_get(move |_, _, data, _, _| {
            let root = app.state.borrow().workspace_root.clone();
            let uris: Vec<String> = app
                .dnd
                .items
                .borrow()
                .iter()
                .map(|t| gio::File::for_path(root.join(&t.rel)).uri().to_string())
                .collect();
            let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
            data.set_uris(&refs);
        });
    }
    {
        let app = Rc::clone(app);
        tree.connect_drag_end(move |_, _| {
            app.dnd.block_selection.set(false);
            app.dnd.items.borrow_mut().clear();
            app.dnd.stop_timers();
        });
    }
    {
        // Another application moved our files away: re-scan instead of touching the model.
        let app = Rc::clone(app);
        tree.connect_drag_data_delete(move |tree, _| {
            tree.stop_signal_emission_by_name("drag-data-delete");
            let app = Rc::clone(&app);
            glib::idle_add_local_once(move || {
                app.state.borrow_mut().refresh_after_fs_change();
                project_menu::after_fs_change(&app, None);
            });
        });
    }

    // ---- drop target: the tree ----
    tree.drag_dest_set(
        gtk::DestDefaults::empty(),
        &uri_targets(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    {
        let app = Rc::clone(app);
        tree.connect_drag_motion(move |tree, ctx, x, y, time| {
            let internal = is_internal(&app, ctx);
            let action = choose_action(ctx, internal);
            let (dir, row) = drop_target(&app, x, y);
            let allowed = !action.is_empty()
                && (!internal || internal_drop_allowed(&app.dnd.items.borrow(), &dir, action));
            if allowed {
                tree.set_drag_dest_row(row.as_ref(), gtk::TreeViewDropPosition::IntoOrAfter);
                ctx.drag_status(action, time);
            } else {
                tree.set_drag_dest_row(None, gtk::TreeViewDropPosition::IntoOrAfter);
                ctx.drag_status(gdk::DragAction::empty(), time);
            }
            schedule_expand(&app, tree.dest_row_at_pos(x, y).and_then(|(p, _)| p));
            let height = tree.allocated_height();
            let scroll = if y < EDGE_SCROLL_ZONE {
                -1
            } else if y > height - EDGE_SCROLL_ZONE {
                1
            } else {
                0
            };
            app.dnd.scroll_dir.set(scroll);
            if scroll != 0 {
                ensure_scroll_timer(&app);
            }
            true
        });
    }
    {
        let app = Rc::clone(app);
        tree.connect_drag_leave(move |tree, _, _| {
            tree.set_drag_dest_row(None, gtk::TreeViewDropPosition::IntoOrAfter);
            app.dnd.stop_timers();
        });
    }
    tree.connect_drag_drop(move |tree, ctx, _, _, time| {
        tree.drag_get_data(ctx, &gdk::Atom::intern(URI_LIST), time);
        true
    });
    {
        let app = Rc::clone(app);
        tree.connect_drag_data_received(move |tree, ctx, x, y, data, _, time| {
            tree.stop_signal_emission_by_name("drag-data-received");
            let internal = is_internal(&app, ctx);
            let action = choose_action(ctx, internal);
            let paths = uris_to_paths(data);
            let (dir, _) = drop_target(&app, x, y);
            let ok = !paths.is_empty()
                && !action.is_empty()
                && (!internal || internal_drop_allowed(&app.dnd.items.borrow(), &dir, action));
            // We perform the transfer ourselves, so the source must never delete anything.
            ctx.drag_finish(ok, false, time);
            tree.set_drag_dest_row(None, gtk::TreeViewDropPosition::IntoOrAfter);
            app.dnd.stop_timers();
            if ok {
                let app = Rc::clone(&app);
                glib::idle_add_local_once(move || perform_drop(&app, paths, dir, internal, action));
            }
        });
    }

    // ---- drop target: editor (open files) ----
    app.editor.canvas.drag_dest_set(
        gtk::DestDefaults::ALL,
        &uri_targets(),
        gdk::DragAction::COPY,
    );
    {
        let app = Rc::clone(app);
        app.editor
            .canvas
            .clone()
            .connect_drag_data_received(move |_, _, _, _, data, _, _| {
                let files: Vec<String> = {
                    let wb = app.state.borrow();
                    uris_to_paths(data)
                        .into_iter()
                        .filter(|p| p.is_file())
                        .map(|p| {
                            wb.rel_path_of(&p)
                                .unwrap_or_else(|| p.to_string_lossy().to_string())
                        })
                        .collect()
                };
                if files.is_empty() {
                    return;
                }
                let app = Rc::clone(&app);
                glib::idle_add_local_once(move || {
                    for rel in &files {
                        app.open_file(rel, None);
                    }
                });
            });
    }

    // ---- drop target: terminal (paste quoted paths) ----
    app.terminal.canvas.drag_dest_set(
        gtk::DestDefaults::ALL,
        &uri_targets(),
        gdk::DragAction::COPY,
    );
    {
        let app = Rc::clone(app);
        app.terminal
            .canvas
            .clone()
            .connect_drag_data_received(move |_, _, _, _, data, _, _| {
                let quoted: Vec<String> = uris_to_paths(data)
                    .iter()
                    .map(|p| glcode_common::shell_quote(&p.to_string_lossy()))
                    .collect();
                if !quoted.is_empty() {
                    app.terminal
                        .write(format!("{} ", quoted.join(" ")).as_bytes());
                    app.terminal.canvas.grab_focus();
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(rel: &str, is_dir: bool) -> Target {
        Target {
            rel: rel.into(),
            is_dir,
        }
    }

    #[test]
    fn rejects_drops_into_self_and_noop_moves() {
        let mv = gdk::DragAction::MOVE;
        let cp = gdk::DragAction::COPY;
        assert!(internal_drop_allowed(&[t("src/a.go", false)], "pkg", mv));
        assert!(!internal_drop_allowed(&[t("src/a.go", false)], "src", mv));
        assert!(internal_drop_allowed(&[t("src/a.go", false)], "src", cp));
        assert!(!internal_drop_allowed(&[t("src", true)], "src", mv));
        assert!(!internal_drop_allowed(&[t("src", true)], "src/nested", cp));
        assert!(internal_drop_allowed(&[t("src/x", true)], "", mv));
        assert!(!internal_drop_allowed(&[t("", true)], "pkg", mv));
        assert!(!internal_drop_allowed(&[], "pkg", mv));
    }
}
