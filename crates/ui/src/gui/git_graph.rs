//! Custom Cairo + Pango Interactive Git Commit Graph Canvas.
//!
//! Designed specifically to overcome traditional IDE log graph pain points:
//! - Mainline spine pinned cleanly to Lane 0 so the trunk never jumps horizontally
//! - Sticky Lane Header strip at the top showing branch ownership per visible rail
//! - Directional Bézier merge curves with explicit arrowheads pointing into the target node
//! - Inline branch/tag pills + structured `[ source → target · N ]` merge flow badges
//! - Live lineage & merge-loop highlighting (dims unrelated lanes on select/hover)
//! - Virtual "Working Tree" top row connected by a dashed rail to `HEAD`
//! - Full keyboard navigation (`↑`/`↓`, `←`/`→` parent/child, `Home` HEAD, `M` merges)
//!   and direct right-click Git management on any commit.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use glcode_core::themes::{Theme, ThemeAppearance};
use glcode_vcs::{CommitRef, EdgeKind, GraphLayout, GraphRow, LineageHighlight, RefKind};
use gtk::prelude::*;

use super::scroll;
use super::style::{theme_mono_family, Rgb};
use super::App;

const HEADER_H: f64 = 26.0;
const ROW_H: f64 = 28.0;
const LANE_W: f64 = 18.0;
const GRAPH_PAD_LEFT: f64 = 14.0;
const GRAPH_PAD_RIGHT: f64 = 14.0;

/// Active selection in the commit graph canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GraphSelection {
    WorkingTree,
    Commit(usize),
}

type SelectCallback = Box<dyn Fn(&Rc<App>, Option<GraphSelection>)>;
type ContextMenuCallback = Box<dyn Fn(&Rc<App>, GraphSelection, &gdk::EventButton)>;
type ActivateCallback = Box<dyn Fn(&Rc<App>, GraphSelection)>;

pub(crate) struct GitGraphCanvas {
    pub root: gtk::Box,
    pub canvas: gtk::DrawingArea,
    pub adj: gtk::Adjustment,
    scroll_y: Cell<f64>,
    selected: RefCell<Option<GraphSelection>>,
    hovered_visual: Cell<Option<usize>>,
    highlighted_branch: RefCell<Option<String>>,
    cached_lineage: RefCell<Option<LineageHighlight>>,
    sticky_hit_rects: RefCell<Vec<(f64, f64, String)>>,
    ui_font: RefCell<pango::FontDescription>,
    mono_font: RefCell<pango::FontDescription>,
    on_select: RefCell<Option<SelectCallback>>,
    on_context_menu: RefCell<Option<ContextMenuCallback>>,
    on_activate: RefCell<Option<ActivateCallback>>,
}

impl GitGraphCanvas {
    pub fn new() -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let canvas = gtk::DrawingArea::new();
        canvas.set_can_focus(true);
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        canvas.set_has_tooltip(true);
        canvas.add_events(
            gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::LEAVE_NOTIFY_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::KEY_PRESS_MASK,
        );

        let adj = gtk::Adjustment::new(0.0, 0.0, 100.0, ROW_H, ROW_H * 8.0, 200.0);
        let vscroll = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&adj));

        root.pack_start(&canvas, true, true, 0);
        root.pack_end(&vscroll, false, false, 0);

        let mut ui_font = pango::FontDescription::from_string(
            "Inter, Ubuntu, Cantarell, Noto Sans, sans-serif 9.5",
        );
        ui_font.set_absolute_size(12.5 * pango::SCALE as f64);
        let mut mono_font = pango::FontDescription::from_string(&format!(
            "{} 9",
            theme_mono_family().replace('"', "")
        ));
        mono_font.set_absolute_size(11.5 * pango::SCALE as f64);

        Rc::new(Self {
            root,
            canvas,
            adj,
            scroll_y: Cell::new(0.0),
            selected: RefCell::new(None),
            hovered_visual: Cell::new(None),
            highlighted_branch: RefCell::new(None),
            cached_lineage: RefCell::new(None),
            sticky_hit_rects: RefCell::new(Vec::new()),
            ui_font: RefCell::new(ui_font),
            mono_font: RefCell::new(mono_font),
            on_select: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            on_activate: RefCell::new(None),
        })
    }

    pub fn set_callbacks(
        &self,
        on_select: impl Fn(&Rc<App>, Option<GraphSelection>) + 'static,
        on_context_menu: impl Fn(&Rc<App>, GraphSelection, &gdk::EventButton) + 'static,
        on_activate: impl Fn(&Rc<App>, GraphSelection) + 'static,
    ) {
        *self.on_select.borrow_mut() = Some(Box::new(on_select));
        *self.on_context_menu.borrow_mut() = Some(Box::new(on_context_menu));
        *self.on_activate.borrow_mut() = Some(Box::new(on_activate));
    }

    pub fn selected(&self) -> Option<GraphSelection> {
        self.selected.borrow().clone()
    }

    /// Returns whether the virtual "Working Tree" row sits at visual index 0.
    fn show_working_tree_row(app: &App) -> bool {
        let wb = app.state.borrow();
        !wb.git_status.is_empty()
            && wb
                .git_log_filter
                .text
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            && wb
                .git_log_filter
                .author
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            && wb
                .git_log_filter
                .path
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
    }

    fn total_visual_rows(app: &App) -> usize {
        let extra = usize::from(Self::show_working_tree_row(app));
        extra + app.state.borrow().git_graph.rows.len()
    }

    fn visual_to_selection(app: &App, visual_idx: usize) -> Option<GraphSelection> {
        let has_wt = Self::show_working_tree_row(app);
        if has_wt {
            if visual_idx == 0 {
                return Some(GraphSelection::WorkingTree);
            }
            let commit_idx = visual_idx - 1;
            if commit_idx < app.state.borrow().git_graph.rows.len() {
                Some(GraphSelection::Commit(commit_idx))
            } else {
                None
            }
        } else if visual_idx < app.state.borrow().git_graph.rows.len() {
            Some(GraphSelection::Commit(visual_idx))
        } else {
            None
        }
    }

    fn selection_to_visual(app: &App, sel: &GraphSelection) -> Option<usize> {
        let has_wt = Self::show_working_tree_row(app);
        match sel {
            GraphSelection::WorkingTree => has_wt.then_some(0),
            GraphSelection::Commit(idx) => {
                if *idx < app.state.borrow().git_graph.rows.len() {
                    Some(if has_wt { idx + 1 } else { *idx })
                } else {
                    None
                }
            }
        }
    }

    pub fn sync_scrollbar(&self, app: &App) {
        let total = Self::total_visual_rows(app);
        let content_h = (total as f64) * ROW_H + 16.0;
        let view_h = (self.canvas.allocated_height() as f64 - HEADER_H).max(ROW_H);
        let max_scroll = (content_h - view_h).max(0.0);
        let cur = self.scroll_y.get().clamp(0.0, max_scroll);
        self.scroll_y.set(cur);
        self.adj.set_lower(0.0);
        self.adj.set_upper(content_h.max(view_h));
        self.adj.set_page_size(view_h);
        if (self.adj.value() - cur).abs() > 0.5 {
            self.adj.set_value(cur);
        }
    }

    pub fn ensure_visual_visible(&self, app: &App, visual_idx: usize) {
        self.sync_scrollbar(app);
        let view_h = (self.canvas.allocated_height() as f64 - HEADER_H).max(ROW_H);
        let row_top = visual_idx as f64 * ROW_H;
        let row_bot = row_top + ROW_H;
        let cur = self.scroll_y.get();
        let next = if row_top < cur {
            row_top
        } else if row_bot > cur + view_h {
            (row_bot - view_h).max(0.0)
        } else {
            cur
        };
        if (next - cur).abs() > 0.5 {
            self.scroll_y.set(next);
            self.adj.set_value(next);
        }
    }

    pub fn recompute_lineage(&self, app: &App) {
        let wb = app.state.borrow();
        let layout = &wb.git_graph;
        let hl = if let Some(branch) = self.highlighted_branch.borrow().as_deref() {
            let h = layout.reachable_from_ref(branch);
            (!h.highlighted_rows.is_empty()).then_some(h)
        } else if let Some(GraphSelection::Commit(idx)) = self.selected.borrow().as_ref() {
            Some(layout.lineage_of(*idx))
        } else {
            None
        };
        *self.cached_lineage.borrow_mut() = hl;
    }

    pub fn set_selection(&self, app: &Rc<App>, sel: Option<GraphSelection>, scroll: bool) {
        *self.selected.borrow_mut() = sel.clone();
        if sel.is_some() {
            // Selecting an explicit commit transitions from static branch highlight to that commit's lineage.
            *self.highlighted_branch.borrow_mut() = None;
        }
        self.recompute_lineage(app);
        if scroll {
            if let Some(ref s) = sel {
                if let Some(v) = Self::selection_to_visual(app, s) {
                    self.ensure_visual_visible(app, v);
                }
            }
        }
        self.canvas.queue_draw();
        if let Some(cb) = self.on_select.borrow().as_ref() {
            cb(app, sel);
        }
    }

    pub fn highlight_branch(&self, app: &Rc<App>, branch_ref: Option<String>) {
        *self.highlighted_branch.borrow_mut() = branch_ref.clone();
        let tip_row = branch_ref
            .as_deref()
            .and_then(|r| app.state.borrow().git_graph.find_row_by_ref(r));
        if let Some(row) = tip_row {
            *self.selected.borrow_mut() = Some(GraphSelection::Commit(row));
            if let Some(v) = Self::selection_to_visual(app, &GraphSelection::Commit(row)) {
                self.ensure_visual_visible(app, v);
            }
            if let Some(cb) = self.on_select.borrow().as_ref() {
                cb(app, Some(GraphSelection::Commit(row)));
            }
        }
        self.recompute_lineage(app);
        self.canvas.queue_draw();
    }

    pub fn jump_to_hash(&self, app: &Rc<App>, hash: &str) -> bool {
        let row = app.state.borrow().git_graph.find_row_by_hash(hash);
        if let Some(idx) = row {
            self.set_selection(app, Some(GraphSelection::Commit(idx)), true);
            true
        } else {
            false
        }
    }

    pub fn jump_to_head(&self, app: &Rc<App>) {
        let head_row = app.state.borrow().git_graph.head_row;
        if let Some(idx) = head_row {
            self.set_selection(app, Some(GraphSelection::Commit(idx)), true);
        } else if Self::show_working_tree_row(app) {
            self.set_selection(app, Some(GraphSelection::WorkingTree), true);
        }
    }

    pub fn refresh(&self, app: &App) {
        // Clamp existing selection if layout shrank.
        let len = app.state.borrow().git_graph.rows.len();
        let has_wt = Self::show_working_tree_row(app);
        {
            let mut sel = self.selected.borrow_mut();
            match sel.as_ref() {
                Some(GraphSelection::WorkingTree) if !has_wt => *sel = None,
                Some(GraphSelection::Commit(i)) if *i >= len => {
                    *sel = if len > 0 {
                        Some(GraphSelection::Commit(0))
                    } else {
                        None
                    };
                }
                _ => {}
            }
        }
        self.recompute_lineage(app);
        self.sync_scrollbar(app);
        self.canvas.queue_draw();
    }

    pub fn connect(self: &Rc<Self>, app: &Rc<App>) {
        // Scrollbar value changed
        {
            let g = Rc::clone(self);
            self.adj.connect_value_changed(move |adj| {
                g.scroll_y.set(adj.value());
                g.canvas.queue_draw();
            });
        }

        // Size allocate
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas.connect_size_allocate(move |_, _| {
                g.sync_scrollbar(&app);
            });
        }

        // Smooth wheel scrolling
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas.connect_scroll_event(move |_, ev| {
                let delta = match ev.direction() {
                    gdk::ScrollDirection::Up => -ROW_H * 3.0,
                    gdk::ScrollDirection::Down => ROW_H * 3.0,
                    gdk::ScrollDirection::Smooth => {
                        scroll::notches(ev, (1.0, ROW_H * 2.5)).1 * ROW_H * 2.5
                    }
                    _ => 0.0,
                };
                if delta.abs() > 0.01 {
                    let cur = g.scroll_y.get() + delta;
                    g.scroll_y.set(cur.max(0.0));
                    g.sync_scrollbar(&app);
                    g.canvas.queue_draw();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }

        // Motion hover + dynamic tooltip
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas.connect_motion_notify_event(move |_, ev| {
                let (_, y) = ev.position();
                let next = if y >= HEADER_H {
                    let v = ((y - HEADER_H + g.scroll_y.get()) / ROW_H).floor() as isize;
                    if v >= 0 && (v as usize) < Self::total_visual_rows(&app) {
                        Some(v as usize)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if next != g.hovered_visual.get() {
                    g.hovered_visual.set(next);
                    g.canvas.queue_draw();
                }
                glib::Propagation::Proceed
            });
        }
        {
            let g = Rc::clone(self);
            self.canvas.connect_leave_notify_event(move |_, _| {
                if g.hovered_visual.replace(None).is_some() {
                    g.canvas.queue_draw();
                }
                glib::Propagation::Proceed
            });
        }

        // Rich tooltip on hover
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas
                .connect_query_tooltip(move |_, _x, y, _kbd, tooltip| {
                    let yf = y as f64;
                    if yf < HEADER_H {
                        return false;
                    }
                    let v = ((yf - HEADER_H + g.scroll_y.get()) / ROW_H).floor() as isize;
                    if v < 0 {
                        return false;
                    }
                    let Some(sel) = Self::visual_to_selection(&app, v as usize) else {
                        return false;
                    };
                    let wb = app.state.borrow();
                    match sel {
                        GraphSelection::WorkingTree => {
                            let staged = wb.git_status.iter().filter(|s| s.is_staged).count();
                            let unstaged = wb
                                .git_status
                                .iter()
                                .filter(|s| s.is_unstaged || s.is_untracked)
                                .count();
                            tooltip.set_text(Some(&format!(
                                "{}\nStaged: {} · Unstaged/Untracked: {}",
                                wb.l10n.t("git-working-tree"),
                                staged,
                                unstaged
                            )));
                            true
                        }
                        GraphSelection::Commit(idx) => {
                            let Some(row) = wb.git_graph.rows.get(idx) else {
                                return false;
                            };
                            let mut lines = vec![format!("{}  {}", row.short_hash, row.subject)];
                            if let Some(ref br) = row.branch_hint {
                                lines.push(format!("Branch: {br}"));
                            }
                            if let Some(ref mi) = row.merge_info {
                                lines.push(format!(
                                    "Merge: {} → {} ({} commits)",
                                    mi.source_label, mi.target_label, mi.merged_commit_count
                                ));
                            }
                            lines.push(format!(
                                "{} <{}> · {}",
                                row.author,
                                row.author_email,
                                format_short_date(&row.date)
                            ));
                            lines.push(row.hash.clone());
                            tooltip.set_text(Some(&lines.join("\n")));
                            true
                        }
                    }
                });
        }

        // Mouse click (left select / double-click activate / right-click context menu / sticky header click)
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas.connect_button_press_event(move |canvas, ev| {
                canvas.grab_focus();
                let (x, y) = ev.position();

                // Click in sticky lane header highlights that branch!
                if y < HEADER_H && ev.button() == 1 {
                    let hit_branch = g
                        .sticky_hit_rects
                        .borrow()
                        .iter()
                        .find(|(x0, x1, _)| x >= *x0 && x <= *x1)
                        .map(|(_, _, b)| b.clone());
                    if let Some(branch) = hit_branch {
                        let cur = g.highlighted_branch.borrow().clone();
                        if cur.as_deref() == Some(branch.as_str()) {
                            g.highlight_branch(&app, None);
                        } else {
                            g.highlight_branch(&app, Some(branch));
                        }
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }

                let v = ((y - HEADER_H + g.scroll_y.get()) / ROW_H).floor() as isize;
                if v < 0 {
                    return glib::Propagation::Proceed;
                }
                let Some(sel) = Self::visual_to_selection(&app, v as usize) else {
                    return glib::Propagation::Proceed;
                };

                if ev.button() == 1 {
                    g.set_selection(&app, Some(sel.clone()), false);
                    if ev.event_type() == gdk::EventType::DoubleButtonPress {
                        if let Some(cb) = g.on_activate.borrow().as_ref() {
                            cb(&app, sel);
                        }
                    }
                    return glib::Propagation::Stop;
                }
                if ev.button() == 3 {
                    g.set_selection(&app, Some(sel.clone()), false);
                    if let Some(cb) = g.on_context_menu.borrow().as_ref() {
                        cb(&app, sel, ev);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }

        // Keyboard navigation
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas.connect_key_press_event(move |_, ev| {
                use gdk::keys::constants as key;
                let total = Self::total_visual_rows(&app);
                if total == 0 {
                    return glib::Propagation::Proceed;
                }
                let cur_vis = g
                    .selected
                    .borrow()
                    .as_ref()
                    .and_then(|s| Self::selection_to_visual(&app, s))
                    .unwrap_or(0);

                match ev.keyval() {
                    key::Down | key::j => {
                        let next = (cur_vis + 1).min(total - 1);
                        if let Some(sel) = Self::visual_to_selection(&app, next) {
                            g.set_selection(&app, Some(sel), true);
                        }
                        glib::Propagation::Stop
                    }
                    key::Up | key::k => {
                        let next = cur_vis.saturating_sub(1);
                        if let Some(sel) = Self::visual_to_selection(&app, next) {
                            g.set_selection(&app, Some(sel), true);
                        }
                        glib::Propagation::Stop
                    }
                    key::Page_Down => {
                        let page = ((g.canvas.allocated_height() as f64 - HEADER_H) / ROW_H)
                            .max(1.0) as usize;
                        let next = (cur_vis + page).min(total - 1);
                        if let Some(sel) = Self::visual_to_selection(&app, next) {
                            g.set_selection(&app, Some(sel), true);
                        }
                        glib::Propagation::Stop
                    }
                    key::Page_Up => {
                        let page = ((g.canvas.allocated_height() as f64 - HEADER_H) / ROW_H)
                            .max(1.0) as usize;
                        let next = cur_vis.saturating_sub(page);
                        if let Some(sel) = Self::visual_to_selection(&app, next) {
                            g.set_selection(&app, Some(sel), true);
                        }
                        glib::Propagation::Stop
                    }
                    key::Home => {
                        g.jump_to_head(&app);
                        glib::Propagation::Stop
                    }
                    // Left = jump down to First Parent; Right = jump up to Child
                    key::Left => {
                        if let Some(GraphSelection::Commit(idx)) = g.selected() {
                            let parent = app.state.borrow().git_graph.first_parent_of(idx);
                            if let Some(p) = parent {
                                g.set_selection(&app, Some(GraphSelection::Commit(p)), true);
                            }
                        }
                        glib::Propagation::Stop
                    }
                    key::Right => {
                        if let Some(GraphSelection::Commit(idx)) = g.selected() {
                            let child = app.state.borrow().git_graph.child_of(idx);
                            if let Some(c) = child {
                                g.set_selection(&app, Some(GraphSelection::Commit(c)), true);
                            }
                        }
                        glib::Propagation::Stop
                    }
                    // m / M = jump to next / previous merge commit
                    key::m | key::M => {
                        let reverse = ev.keyval() == key::M
                            || ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                        let start = match g.selected() {
                            Some(GraphSelection::Commit(i)) => i,
                            _ => 0,
                        };
                        let target = {
                            let wb = app.state.borrow();
                            let rows = &wb.git_graph.rows;
                            if reverse {
                                rows.iter()
                                    .take(start)
                                    .rev()
                                    .find(|r| r.is_merge)
                                    .map(|r| r.row_index)
                            } else {
                                rows.iter()
                                    .skip(start + 1)
                                    .find(|r| r.is_merge)
                                    .map(|r| r.row_index)
                            }
                        };
                        if let Some(t) = target {
                            g.set_selection(&app, Some(GraphSelection::Commit(t)), true);
                        }
                        glib::Propagation::Stop
                    }
                    key::Return | key::KP_Enter => {
                        if let Some(sel) = g.selected() {
                            if let Some(cb) = g.on_activate.borrow().as_ref() {
                                cb(&app, sel);
                            }
                        }
                        glib::Propagation::Stop
                    }
                    key::Escape => {
                        if g.highlighted_branch.borrow().is_some() {
                            g.highlight_branch(&app, None);
                            return glib::Propagation::Stop;
                        }
                        glib::Propagation::Proceed
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }

        // Cairo Draw!
        {
            let g = Rc::clone(self);
            let app = Rc::clone(app);
            self.canvas.connect_draw(move |canvas, cr| {
                g.draw(&app, canvas, cr);
                glib::Propagation::Stop
            });
        }
    }

    fn draw(&self, app: &App, canvas: &gtk::DrawingArea, cr: &cairo::Context) {
        let w = canvas.allocated_width() as f64;
        let h = canvas.allocated_height() as f64;
        let wb = app.state.borrow();
        let theme = &wb.theme;
        let panel_bg = Rgb::hex(&theme.ui.panel_bg);
        let editor_bg = Rgb::hex(&theme.ui.editor_bg);
        let border = Rgb::hex(&theme.ui.border);
        let fg = Rgb::hex(&theme.ui.text_primary);
        let muted = Rgb::hex(&theme.ui.text_muted);
        let accent = Rgb::hex(&theme.ui.accent);
        let sel_bg = Rgb::hex(&theme.ui.selection_bg);
        let warn = Rgb::hex(&theme.ui.warning);
        let light = theme.appearance == ThemeAppearance::Light;

        // Background
        editor_bg.set(cr);
        let _ = cr.paint();

        let layout = &wb.git_graph;
        let has_wt = Self::show_working_tree_row(app);
        let total_rows = usize::from(has_wt) + layout.rows.len();

        let ui_font = self.ui_font.borrow();
        let mono_font = self.mono_font.borrow();
        let pango_ctx = canvas.pango_context();
        let sc = canvas.style_context();

        if total_rows == 0 {
            let msg = if wb.git_repo.is_none() {
                wb.l10n.t("ui-not-git")
            } else {
                wb.l10n.t("git-no-commits")
            };
            draw_pango_text(
                cr,
                &sc,
                &pango_ctx,
                &ui_font,
                &msg,
                24.0,
                HEADER_H + 24.0,
                w - 48.0,
                muted,
                1.0,
                false,
            );
            return;
        }

        let scroll = self.scroll_y.get();
        let first_vis = (scroll / ROW_H).floor().max(0.0) as usize;
        let visible_count = ((h - HEADER_H) / ROW_H).ceil().max(1.0) as usize + 2;
        let last_vis = (first_vis + visible_count).min(total_rows);

        // Compute dynamic graph column width based on visible rows + overall lanes.
        let mut vis_max_lane = 1usize;
        for vis_i in first_vis..last_vis {
            let commit_idx = if has_wt {
                if vis_i == 0 {
                    continue;
                }
                vis_i - 1
            } else {
                vis_i
            };
            if let Some(row) = layout.rows.get(commit_idx) {
                vis_max_lane = vis_max_lane.max(row.lane + 1);
                for e in row.edges_in.iter().chain(row.edges_out.iter()) {
                    vis_max_lane = vis_max_lane.max(e.from_lane + 1).max(e.to_lane + 1);
                }
            }
        }
        let graph_w =
            (GRAPH_PAD_LEFT + (vis_max_lane.clamp(1, 12) as f64) * LANE_W + GRAPH_PAD_RIGHT)
                .clamp(54.0, (w * 0.36).max(80.0));

        // Right metadata columns (responsive to panel width)
        let show_hash = w > 480.0;
        let show_date = w > 600.0;
        let show_author = w > 760.0;
        let hash_w = if show_hash { 64.0 } else { 0.0 };
        let date_w = if show_date { 96.0 } else { 0.0 };
        let author_w = if show_author { 112.0 } else { 0.0 };
        let meta_total_w = hash_w + date_w + author_w + 14.0;
        let content_right = (w - meta_total_w).max(graph_w + 120.0);

        let palette = branch_palette(theme);
        let selected = self.selected.borrow().clone();
        let hovered = self.hovered_visual.get();
        let lineage = self.cached_lineage.borrow();
        let active_hl = lineage
            .as_ref()
            .filter(|hl| !hl.highlighted_rows.is_empty());

        // ---- Clip & Draw Scrollable Rows ----
        let _ = cr.save();
        cr.rectangle(0.0, HEADER_H, w, (h - HEADER_H).max(0.0));
        cr.clip();

        for vis_i in first_vis..last_vis {
            let y_top = HEADER_H + (vis_i as f64) * ROW_H - scroll;
            let y_mid = y_top + ROW_H * 0.5;
            let y_bot = y_top + ROW_H;

            let is_hovered = hovered == Some(vis_i);

            // Virtual Working Tree row
            if has_wt && vis_i == 0 {
                let is_sel = selected == Some(GraphSelection::WorkingTree);
                if is_sel {
                    sel_bg.set(cr);
                    cr.rectangle(0.0, y_top, w, ROW_H);
                    let _ = cr.fill();
                } else if is_hovered {
                    fg.set_alpha(cr, if light { 0.05 } else { 0.06 });
                    cr.rectangle(0.0, y_top, w, ROW_H);
                    let _ = cr.fill();
                }

                // Dashed vertical line connecting Working Tree -> HEAD lane
                let head_lane = layout
                    .head_row
                    .and_then(|hr| layout.rows.get(hr))
                    .map(|r| r.lane)
                    .unwrap_or(0);
                let x = lane_x(head_lane);
                let _ = cr.save();
                warn.set_alpha(cr, 0.85);
                cr.set_line_width(2.0);
                cr.set_dash(&[3.0, 3.0], 0.0);
                cr.move_to(x, y_mid + 5.0);
                cr.line_to(x, y_bot);
                let _ = cr.stroke();
                let _ = cr.restore();

                // Hollow pulsing-style Working Tree ring
                editor_bg.set(cr);
                cr.arc(x, y_mid, 5.5, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
                warn.set(cr);
                cr.set_line_width(2.2);
                cr.arc(x, y_mid, 5.0, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();

                // Badge + summary text
                let mut tx = graph_w;
                let staged = wb.git_status.iter().filter(|s| s.is_staged).count();
                let unstaged = wb.git_status.iter().filter(|s| !s.is_staged).count();
                let badge = format!("● {}", wb.git_status.len());
                tx += draw_pill(
                    cr, &sc, &pango_ctx, &ui_font, &badge, tx, y_mid, warn, true, light,
                ) + 8.0;
                let summary = format!(
                    "{}  ({} staged · {} unstaged)",
                    wb.l10n.t("git-working-tree"),
                    staged,
                    unstaged
                );
                draw_pango_text(
                    cr,
                    &sc,
                    &pango_ctx,
                    &ui_font,
                    &summary,
                    tx,
                    y_mid - 8.0,
                    (w - tx - 16.0).max(40.0),
                    warn,
                    1.0,
                    true,
                );
                continue;
            }

            let commit_idx = if has_wt { vis_i - 1 } else { vis_i };
            let Some(row) = layout.rows.get(commit_idx) else {
                continue;
            };
            let is_sel = selected == Some(GraphSelection::Commit(commit_idx));
            let in_merge_loop =
                active_hl.is_some_and(|hl| hl.merge_loop_rows.contains(&commit_idx));
            let in_lineage = active_hl.is_none_or(|hl| hl.highlighted_rows.contains(&commit_idx));
            let row_alpha = if in_lineage { 1.0 } else { 0.45 };

            // Row background (selection / merge-loop tint / hover / zebra)
            if is_sel {
                sel_bg.set(cr);
                cr.rectangle(0.0, y_top, w, ROW_H);
                let _ = cr.fill();
                // Crisp left accent bar
                palette[row.color_idx % palette.len()].set(cr);
                cr.rectangle(0.0, y_top, 3.0, ROW_H);
                let _ = cr.fill();
            } else if in_merge_loop {
                palette[row.color_idx % palette.len()]
                    .set_alpha(cr, if light { 0.11 } else { 0.10 });
                cr.rectangle(0.0, y_top, w, ROW_H);
                let _ = cr.fill();
            } else if is_hovered {
                fg.set_alpha(cr, if light { 0.05 } else { 0.055 });
                cr.rectangle(0.0, y_top, w, ROW_H);
                let _ = cr.fill();
            }

            // Carry the dashed Working Tree rail continuously down into `HEAD` even when newer commits on other branches sit above `HEAD`.
            if has_wt {
                if let Some(hr) = layout.head_row {
                    if commit_idx <= hr {
                        let head_lane = layout.rows.get(hr).map(|r| r.lane).unwrap_or(0);
                        let x = lane_x(head_lane);
                        let _ = cr.save();
                        warn.set_alpha(cr, 0.85);
                        cr.set_line_width(2.0);
                        cr.set_dash(&[3.0, 3.0], 0.0);
                        cr.move_to(x, y_top);
                        cr.line_to(x, if commit_idx == hr { y_mid - 6.0 } else { y_bot });
                        let _ = cr.stroke();
                        let _ = cr.restore();
                    }
                }
            }

            // ---- Draw incoming edges (y_top -> y_mid) ----
            for edge in &row.edges_in {
                let edge_lit = active_hl.is_none_or(|hl| {
                    edge.target_row
                        .is_some_and(|tr| hl.highlighted_rows.contains(&tr))
                });
                let col = palette[edge.color_idx % palette.len()];
                let alpha = if edge_lit { 0.95 } else { 0.24 };
                let lw = if edge_lit && active_hl.is_some() {
                    2.4
                } else {
                    1.9
                };
                draw_upper_edge(
                    cr,
                    edge.from_lane,
                    edge.to_lane,
                    y_top,
                    y_mid,
                    col,
                    alpha,
                    lw,
                );
            }

            // ---- Draw outgoing edges (y_mid -> y_bot) ----
            for edge in &row.edges_out {
                let edge_lit = active_hl.is_none_or(|hl| {
                    let src_ok = if edge.from_lane == row.lane {
                        hl.highlighted_rows.contains(&commit_idx)
                    } else {
                        true
                    };
                    let dst_ok = edge
                        .target_row
                        .is_some_and(|tr| hl.highlighted_rows.contains(&tr));
                    src_ok && dst_ok
                });
                let col = palette[edge.color_idx % palette.len()];
                let alpha = if edge_lit { 0.95 } else { 0.24 };
                let lw = if edge_lit && active_hl.is_some() {
                    2.4
                } else {
                    1.9
                };
                draw_lower_edge(
                    cr,
                    edge.from_lane,
                    edge.to_lane,
                    edge.kind,
                    y_mid,
                    y_bot,
                    col,
                    alpha,
                    lw,
                );
            }

            // Subtle faded downward stub when a commit's parent lies beyond the loaded window
            if row.has_truncated_parent {
                let x = lane_x(row.lane);
                let col = palette[row.color_idx % palette.len()];
                let _ = cr.save();
                col.set_alpha(cr, 0.35 * row_alpha);
                cr.set_line_width(1.6);
                cr.set_dash(&[2.5, 2.5], 0.0);
                cr.move_to(x, y_mid + 5.0);
                cr.line_to(x, y_bot);
                let _ = cr.stroke();
                let _ = cr.restore();
            }

            // ---- Draw Commit Node ----
            let nx = lane_x(row.lane);
            let node_col = palette[row.color_idx % palette.len()];
            draw_commit_node(
                cr,
                nx,
                y_mid,
                node_col,
                editor_bg,
                row.is_head,
                row.is_merge,
                row_alpha,
            );

            // ---- Inline Pills + Subject ----
            let mut tx = graph_w;

            // 1) Branch / Tag pills right next to the graph node!
            for rf in row.refs.iter().take(3) {
                if tx + 40.0 > content_right {
                    break;
                }
                let pill_w = draw_ref_pill(
                    cr, &sc, &pango_ctx, &ui_font, rf, tx, y_mid, node_col, accent, warn, light,
                    row_alpha,
                );
                tx += pill_w + 5.0;
            }

            // 2) Structured Merge Flow Pill (`feature/foo → master · 3`)!
            if let Some(ref mi) = row.merge_info {
                if tx + 60.0 < content_right {
                    let merge_src_col = row
                        .edges_out
                        .iter()
                        .find(|e| e.kind == EdgeKind::MergeIn)
                        .map(|e| palette[e.color_idx % palette.len()])
                        .unwrap_or(node_col);
                    let badge_txt = if mi.merged_commit_count > 0 {
                        format!(
                            "⑂ {} → {} · {}",
                            shorten_branch(&mi.source_label, 24),
                            shorten_branch(&mi.target_label, 16),
                            mi.merged_commit_count
                        )
                    } else {
                        format!(
                            "⑂ {} → {}",
                            shorten_branch(&mi.source_label, 24),
                            shorten_branch(&mi.target_label, 16)
                        )
                    };
                    let pw = draw_pill_alpha(
                        cr,
                        &sc,
                        &pango_ctx,
                        &ui_font,
                        &badge_txt,
                        tx,
                        y_mid,
                        merge_src_col,
                        false,
                        light,
                        row_alpha,
                    );
                    tx += pw + 6.0;
                }
            } else if !row.is_mainline && row.refs.is_empty() {
                // On a side branch without a ref pill on this specific commit, show a subtle
                // branch-ownership micro-tag when hovered, selected, or in merge loop!
                if is_sel || is_hovered || in_merge_loop {
                    if let Some(ref br) = row.branch_hint {
                        if tx + 50.0 < content_right {
                            let tag = shorten_branch(br, 20);
                            let pw = draw_pill_alpha(
                                cr, &sc, &pango_ctx, &ui_font, &tag, tx, y_mid, node_col, false,
                                light, 0.85,
                            );
                            tx += pw + 6.0;
                        }
                    }
                }
            }

            // 3) Commit Subject
            let subj_w = (content_right - tx - 8.0).max(20.0);
            let subj_color = if row.is_merge && !is_sel { muted } else { fg };
            draw_pango_text(
                cr,
                &sc,
                &pango_ctx,
                &ui_font,
                &row.subject,
                tx,
                y_mid - 8.0,
                subj_w,
                subj_color,
                row_alpha,
                row.is_head,
            );

            // ---- Right Metadata Columns (Author | Date | Short Hash) ----
            let mut mx = w - 10.0;
            if show_hash {
                mx -= hash_w;
                draw_pango_text(
                    cr,
                    &sc,
                    &pango_ctx,
                    &mono_font,
                    &row.short_hash,
                    mx,
                    y_mid - 7.5,
                    hash_w - 4.0,
                    muted,
                    row_alpha * 0.9,
                    false,
                );
            }
            if show_date {
                mx -= date_w;
                let date_str = format_short_date(&row.date);
                draw_pango_text(
                    cr,
                    &sc,
                    &pango_ctx,
                    &ui_font,
                    &date_str,
                    mx,
                    y_mid - 7.5,
                    date_w - 6.0,
                    muted,
                    row_alpha * 0.85,
                    false,
                );
            }
            if show_author {
                mx -= author_w;
                draw_pango_text(
                    cr,
                    &sc,
                    &pango_ctx,
                    &ui_font,
                    &row.author,
                    mx,
                    y_mid - 7.5,
                    author_w - 8.0,
                    muted,
                    row_alpha * 0.9,
                    false,
                );
            }
        }
        let _ = cr.restore();

        // ---- Draw Sticky Lane Header Strip at Top ----
        panel_bg.set(cr);
        cr.rectangle(0.0, 0.0, w, HEADER_H);
        let _ = cr.fill();
        border.set(cr);
        cr.set_line_width(1.0);
        cr.move_to(0.0, HEADER_H - 0.5);
        cr.line_to(w, HEADER_H - 0.5);
        let _ = cr.stroke();

        let top_commit_row = if has_wt {
            first_vis.saturating_sub(1)
        } else {
            first_vis
        };
        let sticky_lanes =
            layout.sticky_lanes_at(top_commit_row.min(layout.rows.len().saturating_sub(1)));
        let mut hit_rects: Vec<(f64, f64, String)> = Vec::new();
        let mut hx = 8.0;
        let active_branch_hl = self.highlighted_branch.borrow().clone();

        for slot in sticky_lanes.iter().take(6) {
            let Some(ref lbl) = slot.branch_label else {
                continue;
            };
            let col = palette[slot.color_idx % palette.len()];
            let is_hl = active_branch_hl.as_deref() == Some(lbl.as_str());
            let short = format!("● {}", shorten_branch(lbl, 18));
            let target_x = lane_x(slot.lane);
            // Draw small vertical connector tick pointing down to the rail if within view
            if target_x < content_right {
                col.set_alpha(cr, 0.55);
                cr.set_line_width(2.0);
                cr.move_to(target_x, HEADER_H - 4.0);
                cr.line_to(target_x, HEADER_H);
                let _ = cr.stroke();
            }
            if hx + 36.0 < content_right {
                let pw = draw_pill_alpha(
                    cr,
                    &sc,
                    &pango_ctx,
                    &ui_font,
                    &short,
                    hx,
                    HEADER_H * 0.5,
                    col,
                    is_hl,
                    light,
                    1.0,
                );
                hit_rects.push((hx, hx + pw, lbl.clone()));
                hx += pw + 6.0;
            }
        }
        *self.sticky_hit_rects.borrow_mut() = hit_rects;

        // Right column titles in Sticky Header
        let mut mx = w - 10.0;
        if show_hash {
            mx -= hash_w;
            draw_pango_text(
                cr, &sc, &pango_ctx, &ui_font, "SHA", mx, 5.5, hash_w, muted, 0.75, true,
            );
        }
        if show_date {
            mx -= date_w;
            draw_pango_text(
                cr, &sc, &pango_ctx, &ui_font, "Date", mx, 5.5, date_w, muted, 0.75, true,
            );
        }
        if show_author {
            mx -= author_w;
            draw_pango_text(
                cr, &sc, &pango_ctx, &ui_font, "Author", mx, 5.5, author_w, muted, 0.75, true,
            );
        }
    }
}

fn lane_x(lane: usize) -> f64 {
    GRAPH_PAD_LEFT + (lane as f64) * LANE_W + LANE_W * 0.5
}

fn branch_palette(theme: &Theme) -> [Rgb; 8] {
    let light = theme.appearance == ThemeAppearance::Light;
    if light {
        [
            Rgb::hex(&theme.ui.accent),
            Rgb::hex("#1B8A5A"),
            Rgb::hex("#7C4DFF"),
            Rgb::hex("#C67D00"),
            Rgb::hex("#D6336C"),
            Rgb::hex("#0D8A99"),
            Rgb::hex("#D95B26"),
            Rgb::hex("#5E8C14"),
        ]
    } else {
        [
            Rgb::hex(&theme.ui.accent),
            Rgb::hex("#4ADE80"),
            Rgb::hex("#C084FC"),
            Rgb::hex("#FBBF24"),
            Rgb::hex("#FB7185"),
            Rgb::hex("#2DD4BF"),
            Rgb::hex("#FB923C"),
            Rgb::hex("#A3E635"),
        ]
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_upper_edge(
    cr: &cairo::Context,
    from_lane: usize,
    to_lane: usize,
    y_top: f64,
    y_mid: f64,
    col: Rgb,
    alpha: f64,
    lw: f64,
) {
    let x0 = lane_x(from_lane);
    let x1 = lane_x(to_lane);
    col.set_alpha(cr, alpha);
    cr.set_line_width(lw);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.move_to(x0, y_top);
    if from_lane == to_lane {
        cr.line_to(x1, y_mid);
    } else {
        let cy = (y_top + y_mid) * 0.5;
        cr.curve_to(x0, cy, x1, cy, x1, y_mid);
    }
    let _ = cr.stroke();
}

#[allow(clippy::too_many_arguments)]
fn draw_lower_edge(
    cr: &cairo::Context,
    from_lane: usize,
    to_lane: usize,
    kind: EdgeKind,
    y_mid: f64,
    y_bot: f64,
    col: Rgb,
    alpha: f64,
    lw: f64,
) {
    let x0 = lane_x(from_lane);
    let x1 = lane_x(to_lane);
    col.set_alpha(cr, alpha);
    cr.set_line_width(lw);
    cr.set_line_cap(cairo::LineCap::Round);

    if from_lane == to_lane {
        cr.move_to(x0, y_mid);
        cr.line_to(x1, y_bot);
        let _ = cr.stroke();
        return;
    }

    let cy = (y_mid + y_bot) * 0.5;
    cr.move_to(x0, y_mid);
    cr.curve_to(x0, cy, x1, cy, x1, y_bot);
    let _ = cr.stroke();

    // Explicit directional arrowhead on MergeIn curves pointing INTO the target merge node (x0, y_mid)!
    if kind == EdgeKind::MergeIn {
        let dir_x = if x1 > x0 { -1.0 } else { 1.0 };
        let tip_x = x0 - dir_x * 6.5;
        let tip_y = y_mid + 3.0;
        let _ = cr.save();
        col.set_alpha(cr, alpha);
        cr.move_to(tip_x, tip_y);
        cr.line_to(tip_x - dir_x * 4.5, tip_y + 1.5);
        cr.line_to(tip_x - dir_x * 2.0, tip_y + 5.0);
        cr.close_path();
        let _ = cr.fill();
        let _ = cr.restore();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_commit_node(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    col: Rgb,
    bg: Rgb,
    is_head: bool,
    is_merge: bool,
    alpha: f64,
) {
    if is_head {
        // Outer luminous halo for HEAD
        col.set_alpha(cr, 0.28 * alpha);
        cr.arc(x, y, 8.8, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
        col.set_alpha(cr, alpha);
        cr.set_line_width(1.6);
        cr.arc(x, y, 7.2, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
    }

    if is_merge {
        // Distinct merge commit badge: diamond cutout + double ring
        bg.set(cr);
        cr.arc(x, y, 6.2, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
        col.set_alpha(cr, alpha);
        cr.set_line_width(2.0);
        cr.arc(x, y, 5.2, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
        col.set_alpha(cr, alpha);
        cr.arc(x, y, 2.2, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    } else {
        // Crisp filled circle with background cutout ring
        bg.set(cr);
        cr.arc(x, y, 5.6, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
        col.set_alpha(cr, alpha);
        cr.arc(x, y, 4.3, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ref_pill(
    cr: &cairo::Context,
    sc: &gtk::StyleContext,
    ctx: &pango::Context,
    font: &pango::FontDescription,
    rf: &CommitRef,
    x: f64,
    y_mid: f64,
    lane_col: Rgb,
    accent: Rgb,
    warn: Rgb,
    light: bool,
    alpha: f64,
) -> f64 {
    let (text, col, solid) = match &rf.kind {
        RefKind::HeadBranch => (format!("● {}", rf.label), accent, true),
        RefKind::HeadDetached => ("● HEAD".to_string(), warn, true),
        RefKind::SyncedBranch { .. } => (format!("⇄ {}", rf.label), lane_col, false),
        RefKind::LocalBranch => (rf.label.clone(), lane_col, false),
        RefKind::RemoteBranch { .. } => (format!("☁ {}", rf.label), lane_col, false),
        RefKind::Tag => (format!("⚑ {}", rf.label), warn, false),
    };
    draw_pill_alpha(cr, sc, ctx, font, &text, x, y_mid, col, solid, light, alpha)
}

#[allow(clippy::too_many_arguments)]
fn draw_pill(
    cr: &cairo::Context,
    sc: &gtk::StyleContext,
    ctx: &pango::Context,
    font: &pango::FontDescription,
    text: &str,
    x: f64,
    y_mid: f64,
    col: Rgb,
    solid: bool,
    light: bool,
) -> f64 {
    draw_pill_alpha(cr, sc, ctx, font, text, x, y_mid, col, solid, light, 1.0)
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_alpha(
    cr: &cairo::Context,
    sc: &gtk::StyleContext,
    ctx: &pango::Context,
    font: &pango::FontDescription,
    text: &str,
    x: f64,
    y_mid: f64,
    col: Rgb,
    solid: bool,
    light: bool,
    alpha: f64,
) -> f64 {
    let mut small = font.clone();
    small.set_absolute_size(10.8 * pango::SCALE as f64);
    small.set_weight(pango::Weight::Semibold);
    let layout = pango::Layout::new(ctx);
    layout.set_font_description(Some(&small));
    layout.set_text(text);
    let (tw, th) = layout.pixel_size();
    let pad_x = 6.5;
    let pw = tw as f64 + pad_x * 2.0;
    let ph = (th as f64 + 4.0).clamp(17.0, 20.0);
    let y0 = y_mid - ph * 0.5;

    rounded_rect(cr, x, y0, pw, ph, 5.0);
    let text_col = if solid {
        col.set_alpha(cr, 0.92 * alpha);
        let _ = cr.fill();
        if col.luminance() > 0.58 {
            Rgb(0.08, 0.09, 0.11)
        } else {
            Rgb(1.0, 1.0, 1.0)
        }
    } else {
        col.set_alpha(cr, (if light { 0.14 } else { 0.18 }) * alpha);
        let _ = cr.fill_preserve();
        col.set_alpha(cr, 0.55 * alpha);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        col
    };

    let attrs = pango::AttrList::new();
    let (r, g, b) = text_col.to_pango();
    attrs.insert(pango::AttrColor::new_foreground(r, g, b));
    let a16 = (alpha.clamp(0.0, 1.0) * 65535.0).round() as u16;
    if a16 < 65535 {
        attrs.insert(pango::AttrInt::new_foreground_alpha(a16));
    }
    layout.set_attributes(Some(&attrs));
    gtk::render_layout(sc, cr, x + pad_x, y_mid - th as f64 * 0.5, &layout);
    pw
}

#[allow(clippy::too_many_arguments)]
fn draw_pango_text(
    cr: &cairo::Context,
    sc: &gtk::StyleContext,
    ctx: &pango::Context,
    font: &pango::FontDescription,
    text: &str,
    x: f64,
    y: f64,
    max_w: f64,
    col: Rgb,
    alpha: f64,
    bold: bool,
) {
    let layout = pango::Layout::new(ctx);
    if bold {
        let mut f = font.clone();
        f.set_weight(pango::Weight::Bold);
        layout.set_font_description(Some(&f));
    } else {
        layout.set_font_description(Some(font));
    }
    layout.set_width((max_w.max(10.0) * pango::SCALE as f64) as i32);
    layout.set_ellipsize(pango::EllipsizeMode::End);
    layout.set_single_paragraph_mode(true);
    layout.set_text(text);
    let attrs = pango::AttrList::new();
    let (r, g, b) = col.to_pango();
    attrs.insert(pango::AttrColor::new_foreground(r, g, b));
    let a16 = (alpha.clamp(0.0, 1.0) * 65535.0).round() as u16;
    if a16 < 65535 {
        attrs.insert(pango::AttrInt::new_foreground_alpha(a16));
    }
    layout.set_attributes(Some(&attrs));
    gtk::render_layout(sc, cr, x, y, &layout);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5);
    let deg = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -90.0 * deg, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, 90.0 * deg);
    cr.arc(x + r, y + h - r, r, 90.0 * deg, 180.0 * deg);
    cr.arc(x + r, y + r, r, 180.0 * deg, 270.0 * deg);
    cr.close_path();
}

fn shorten_branch(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_string();
    }
    // Preserve last segment for `feature/very-long-name`
    let tail: String = name
        .chars()
        .rev()
        .take(max_chars.saturating_sub(1))
        .collect();
    let rev: String = tail.chars().rev().collect();
    format!("…{rev}")
}

/// Formats an ISO-8601 commit date (`2026-12-03T09:42:10-06:00`) cleanly for compact display.
pub(crate) fn format_short_date(iso: &str) -> String {
    if iso.len() >= 16 {
        let date = &iso[..10];
        let time = &iso[11..16];
        format!("{date} {time}")
    } else {
        iso.to_string()
    }
}

/// Convenience helper for reading the currently selected `GraphRow` from `WorkbenchState`.
pub(crate) fn row_for_selection<'a>(
    layout: &'a GraphLayout,
    sel: &GraphSelection,
) -> Option<&'a GraphRow> {
    match sel {
        GraphSelection::WorkingTree => None,
        GraphSelection::Commit(idx) => layout.rows.get(*idx),
    }
}
