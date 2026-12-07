//! Interactive Cairo Entity-Relationship (ER) Diagram viewer with smooth zooming,
//! 2D panning, table search & relation highlighting, and a floating navigation minimap.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use glcode_db::{ErDiagram, ErNode, SchemaTree};
use gtk::prelude::*;

use crate::er_layout::{
    ErLayout, ErMinimapGeometry, ErViewport, ER_CARD_HEADER_H, ER_CARD_ROW_H, ER_MAX_ZOOM,
    ER_MIN_ZOOM,
};
use crate::icons::IconId;

use super::assets::icon_image;
use super::style::{add_class, set_class, Rgb};
use super::App;

#[derive(Debug, Clone, Copy)]
enum DragMode {
    None,
    CanvasPan {
        start_sx: f64,
        start_sy: f64,
        last_sx: f64,
        last_sy: f64,
        moved: bool,
    },
    MinimapViewport {
        grab_offset_wx: f64,
        grab_offset_wy: f64,
    },
    MinimapCenter,
}

struct ErViewState {
    vp: ErViewport,
    initialized: bool,
    show_minimap: bool,
    hover_minimap: bool,
    drag: DragMode,
    selected_node: Option<usize>,
    search_query: String,
    search_cursor: usize,
    updating_ui: bool,
}

impl Default for ErViewState {
    fn default() -> Self {
        Self {
            vp: ErViewport::default(),
            initialized: false,
            show_minimap: true,
            hover_minimap: false,
            drag: DragMode::None,
            selected_node: None,
            search_query: String::new(),
            search_cursor: 0,
            updating_ui: false,
        }
    }
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let pi = std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -pi * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, pi * 0.5);
    cr.arc(x + r, y + h - r, r, pi * 0.5, pi);
    cr.arc(x + r, y + r, r, pi, pi * 1.5);
    cr.close_path();
}

fn set_cursor(area: &gtk::DrawingArea, name: &str) {
    if let Some(win) = area.window() {
        let cur = gdk::Cursor::from_name(&win.display(), name);
        win.set_cursor(cur.as_ref());
    }
}

fn find_node_idx(nodes: &[ErNode], table_ref: &str) -> Option<usize> {
    nodes
        .iter()
        .position(|n| n.table_name == table_ref || n.id == table_ref)
        .or_else(|| {
            let tail = table_ref.rsplit('.').next().unwrap_or(table_ref);
            nodes
                .iter()
                .position(|n| n.table_name.eq_ignore_ascii_case(tail))
        })
}

fn matching_nodes(nodes: &[ErNode], query: &str) -> Vec<usize> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            n.table_name.to_ascii_lowercase().contains(&q)
                || n.schema.to_ascii_lowercase().contains(&q)
                || n.columns
                    .iter()
                    .any(|c| c.name.to_ascii_lowercase().contains(&q))
        })
        .map(|(i, _)| i)
        .collect()
}

pub(crate) fn show_er_diagram_dialog(app: &App, schema: &SchemaTree) {
    let (l10n, theme) = {
        let wb = app.state.borrow();
        (wb.l10n.clone(), wb.theme.clone())
    };
    let er: ErDiagram = schema.to_er_diagram();

    let dlg = gtk::Dialog::with_buttons(
        Some(&format!("{} — {}", l10n.t("db-er-title"), schema.database)),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(&l10n.t("ui-close"), gtk::ResponseType::Close)],
    );
    dlg.set_default_size(1140, 740);
    dlg.set_resizable(true);

    let copy_btn = gtk::Button::with_label(&l10n.t("db-er-copy-mermaid"));
    add_class(&copy_btn, "glc-outline");
    let mermaid_src = er.to_mermaid();
    dlg.add_action_widget(&copy_btn, gtk::ResponseType::Other(1));

    if er.nodes.is_empty() {
        let empty = gtk::Label::new(Some(&l10n.t("db-er-empty")));
        add_class(&empty, "glc-empty");
        empty.set_margin_top(60);
        dlg.content_area().pack_start(&empty, true, true, 0);
    } else {
        let layout = Rc::new(ErLayout::compute(&er));
        let er_rc = Rc::new(er);
        let state = Rc::new(RefCell::new(ErViewState::default()));
        let icon_fg = theme.ui.text_primary.clone();

        // Check if multiple distinct schemas exist so card headers can show schema.table.
        let distinct_schemas: HashSet<&str> = er_rc
            .nodes
            .iter()
            .map(|n| n.schema.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        let multi_schema = distinct_schemas.len() > 1;

        // Pre-resolve edge endpoints `(from_idx, to_idx)` once.
        let resolved_edges: Rc<Vec<(usize, usize, usize)>> = Rc::new(
            er_rc
                .edges
                .iter()
                .enumerate()
                .filter_map(|(ei, e)| {
                    let fi = find_node_idx(&er_rc.nodes, &e.from_table)?;
                    let ti = find_node_idx(&er_rc.nodes, &e.to_table)?;
                    Some((ei, fi, ti))
                })
                .collect(),
        );

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // ---- Top toolbar: stats + search + zoom controls + fit + minimap toggle ----
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&toolbar, "glc-er-toolbar");
        toolbar.set_margin_start(8);
        toolbar.set_margin_end(8);
        toolbar.set_margin_top(6);
        toolbar.set_margin_bottom(6);

        let stats_lbl = gtk::Label::new(Some(&l10n.t_args(
            "db-er-stats",
            &[
                ("tables", &er_rc.nodes.len().to_string()),
                ("relations", &er_rc.edges.len().to_string()),
            ],
        )));
        add_class(&stats_lbl, "glc-muted");
        add_class(&stats_lbl, "glc-small");
        toolbar.pack_start(&stats_lbl, false, false, 4);

        let search_entry = gtk::SearchEntry::new();
        search_entry.set_placeholder_text(Some(&l10n.t("db-er-search-placeholder")));
        search_entry.set_width_chars(22);
        toolbar.pack_start(&search_entry, false, false, 6);

        let match_lbl = gtk::Label::new(None);
        add_class(&match_lbl, "glc-muted");
        add_class(&match_lbl, "glc-small");
        toolbar.pack_start(&match_lbl, false, false, 2);

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        toolbar.pack_start(&spacer, true, true, 0);

        // Minimap toggle button
        let minimap_btn = gtk::ToggleButton::new();
        minimap_btn.set_active(true);
        add_class(&minimap_btn, "glc-outline");
        add_class(&minimap_btn, "glc-active");
        minimap_btn.set_tooltip_text(Some(&l10n.t("db-er-minimap-tip")));
        let mm_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        mm_box.pack_start(
            &icon_image(IconId::Minimap, &icon_fg, 14, 1),
            false,
            false,
            0,
        );
        mm_box.pack_start(
            &gtk::Label::new(Some(&l10n.t("db-er-minimap"))),
            false,
            false,
            0,
        );
        minimap_btn.add(&mm_box);

        // Fit-to-view button
        let fit_btn = gtk::Button::new();
        add_class(&fit_btn, "glc-outline");
        fit_btn.set_tooltip_text(Some(&l10n.t("db-er-zoom-fit-tip")));
        let fit_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        fit_box.pack_start(
            &icon_image(IconId::Crosshair, &icon_fg, 14, 1),
            false,
            false,
            0,
        );
        fit_box.pack_start(
            &gtk::Label::new(Some(&l10n.t("db-er-zoom-fit"))),
            false,
            false,
            0,
        );
        fit_btn.add(&fit_box);

        // Zoom Out / Slider / Percentage (Reset 100%) / Zoom In
        let zoom_out_btn = gtk::Button::new();
        zoom_out_btn.set_image(Some(&icon_image(IconId::Minus, &icon_fg, 14, 1)));
        add_class(&zoom_out_btn, "glc-outline");
        add_class(&zoom_out_btn, "glc-icon");
        zoom_out_btn.set_tooltip_text(Some(&l10n.t("db-er-zoom-out")));

        let zoom_scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            ER_MIN_ZOOM * 100.0,
            ER_MAX_ZOOM * 100.0,
            5.0,
        );
        zoom_scale.set_draw_value(false);
        zoom_scale.set_width_request(96);
        zoom_scale.set_value(100.0);
        add_class(&zoom_scale, "glc-zoom-scale");

        let zoom_pct_btn = gtk::Button::with_label("100%");
        add_class(&zoom_pct_btn, "glc-outline");
        add_class(&zoom_pct_btn, "glc-mono");
        zoom_pct_btn.set_width_request(54);
        zoom_pct_btn.set_tooltip_text(Some(&l10n.t("db-er-zoom-reset")));

        let zoom_in_btn = gtk::Button::new();
        zoom_in_btn.set_image(Some(&icon_image(IconId::Plus, &icon_fg, 14, 1)));
        add_class(&zoom_in_btn, "glc-outline");
        add_class(&zoom_in_btn, "glc-icon");
        zoom_in_btn.set_tooltip_text(Some(&l10n.t("db-er-zoom-in")));

        toolbar.pack_end(&minimap_btn, false, false, 0);
        toolbar.pack_end(&fit_btn, false, false, 0);
        toolbar.pack_end(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            2,
        );
        toolbar.pack_end(&zoom_in_btn, false, false, 0);
        toolbar.pack_end(&zoom_pct_btn, false, false, 0);
        toolbar.pack_end(&zoom_scale, false, false, 0);
        toolbar.pack_end(&zoom_out_btn, false, false, 0);

        root.pack_start(&toolbar, false, false, 0);
        root.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            0,
        );

        // ---- Main interactive Cairo canvas ----
        let area = gtk::DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_can_focus(true);
        area.add_events(
            gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::BUTTON1_MOTION_MASK
                | gdk::EventMask::BUTTON2_MOTION_MASK
                | gdk::EventMask::LEAVE_NOTIFY_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::KEY_PRESS_MASK,
        );
        root.pack_start(&area, true, true, 0);

        // ---- Subtle bottom navigation hint bar ----
        root.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            0,
        );
        let hint_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        add_class(&hint_bar, "glc-er-statusbar");
        hint_bar.set_margin_start(10);
        hint_bar.set_margin_end(10);
        hint_bar.set_margin_top(4);
        hint_bar.set_margin_bottom(4);
        let hint_lbl = gtk::Label::new(Some(&l10n.t("db-er-hint")));
        hint_lbl.set_halign(gtk::Align::Start);
        add_class(&hint_lbl, "glc-muted");
        add_class(&hint_lbl, "glc-small");
        hint_bar.pack_start(&hint_lbl, true, true, 0);
        root.pack_start(&hint_bar, false, false, 0);

        dlg.content_area().pack_start(&root, true, true, 0);

        // Helper closure to sync toolbar zoom label + slider with `state.vp`.
        let sync_zoom_ui: Rc<dyn Fn()> = {
            let state = Rc::clone(&state);
            let zoom_pct_btn = zoom_pct_btn.clone();
            let zoom_scale = zoom_scale.clone();
            Rc::new(move || {
                let pct = {
                    let mut st = state.borrow_mut();
                    st.updating_ui = true;
                    st.vp.zoom_percent()
                };
                zoom_pct_btn.set_label(&format!("{pct}%"));
                zoom_scale.set_value(pct as f64);
                state.borrow_mut().updating_ui = false;
            })
        };

        // Track last allocation for resize clamping & initial auto-fit.
        let last_alloc = Rc::new(Cell::new((0.0f64, 0.0f64)));
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            let last_alloc = Rc::clone(&last_alloc);
            area.connect_size_allocate(move |w, alloc| {
                let cw = alloc.width() as f64;
                let ch = alloc.height() as f64;
                if cw < 16.0 || ch < 16.0 {
                    return;
                }
                let prev = last_alloc.get();
                if (prev.0 - cw).abs() < 0.5 && (prev.1 - ch).abs() < 0.5 {
                    return;
                }
                last_alloc.set((cw, ch));
                let did_init = {
                    let mut st = state.borrow_mut();
                    if !st.initialized {
                        st.initialized = true;
                        st.vp
                            .fit_to_view(cw, ch, layout.world_w, layout.world_h, 1.0);
                        true
                    } else {
                        st.vp.clamp_pan(cw, ch, layout.world_w, layout.world_h);
                        false
                    }
                };
                if did_init {
                    sync_zoom_ui();
                }
                w.queue_draw();
            });
        }

        // ---- Toolbar button & slider handlers ----
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            zoom_in_btn.connect_clicked(move |_| {
                let alloc = area.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                state.borrow_mut().vp.step_zoom(
                    true,
                    cw * 0.5,
                    ch * 0.5,
                    cw,
                    ch,
                    layout.world_w,
                    layout.world_h,
                );
                sync_zoom_ui();
                area.queue_draw();
            });
        }

        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            zoom_out_btn.connect_clicked(move |_| {
                let alloc = area.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                state.borrow_mut().vp.step_zoom(
                    false,
                    cw * 0.5,
                    ch * 0.5,
                    cw,
                    ch,
                    layout.world_w,
                    layout.world_h,
                );
                sync_zoom_ui();
                area.queue_draw();
            });
        }

        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            zoom_pct_btn.connect_clicked(move |_| {
                let alloc = area.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                state.borrow_mut().vp.set_zoom_around(
                    1.0,
                    cw * 0.5,
                    ch * 0.5,
                    cw,
                    ch,
                    layout.world_w,
                    layout.world_h,
                );
                sync_zoom_ui();
                area.queue_draw();
            });
        }

        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let zoom_pct_btn = zoom_pct_btn.clone();
            zoom_scale.connect_value_changed(move |sc| {
                if state.borrow().updating_ui {
                    return;
                }
                let target = (sc.value() / 100.0).clamp(ER_MIN_ZOOM, ER_MAX_ZOOM);
                let alloc = area.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                let pct = {
                    let mut st = state.borrow_mut();
                    st.vp.set_zoom_around(
                        target,
                        cw * 0.5,
                        ch * 0.5,
                        cw,
                        ch,
                        layout.world_w,
                        layout.world_h,
                    );
                    st.vp.zoom_percent()
                };
                zoom_pct_btn.set_label(&format!("{pct}%"));
                area.queue_draw();
            });
        }

        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            fit_btn.connect_clicked(move |_| {
                let alloc = area.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                state
                    .borrow_mut()
                    .vp
                    .fit_to_view(cw, ch, layout.world_w, layout.world_h, 1.5);
                sync_zoom_ui();
                area.queue_draw();
            });
        }

        {
            let state = Rc::clone(&state);
            let area = area.clone();
            minimap_btn.connect_toggled(move |btn| {
                let active = btn.is_active();
                set_class(btn, "glc-active", active);
                state.borrow_mut().show_minimap = active;
                area.queue_draw();
            });
        }

        // ---- Table search / jump ----
        {
            let state = Rc::clone(&state);
            let er_rc = Rc::clone(&er_rc);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let match_lbl = match_lbl.clone();
            search_entry.connect_search_changed(move |entry| {
                let q = entry.text().to_string();
                let matches = matching_nodes(&er_rc.nodes, &q);
                {
                    let mut st = state.borrow_mut();
                    st.search_query = q.clone();
                    st.search_cursor = 0;
                    if let Some(&first) = matches.first() {
                        st.selected_node = Some(first);
                        let alloc = area.allocation();
                        let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                        let (cx, cy) = layout.rects[first].center();
                        st.vp
                            .center_on_world(cx, cy, cw, ch, layout.world_w, layout.world_h);
                    }
                }
                if q.trim().is_empty() {
                    match_lbl.set_text("");
                } else {
                    match_lbl.set_text(&format!(
                        "{}/{}",
                        if matches.is_empty() { 0 } else { 1 },
                        matches.len()
                    ));
                }
                area.queue_draw();
            });
        }

        {
            let state = Rc::clone(&state);
            let er_rc = Rc::clone(&er_rc);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let match_lbl = match_lbl.clone();
            search_entry.connect_activate(move |entry| {
                let q = entry.text().to_string();
                let matches = matching_nodes(&er_rc.nodes, &q);
                if matches.is_empty() {
                    return;
                }
                let next_pos = {
                    let mut st = state.borrow_mut();
                    st.search_cursor = (st.search_cursor + 1) % matches.len();
                    let idx = matches[st.search_cursor];
                    st.selected_node = Some(idx);
                    let alloc = area.allocation();
                    let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                    let (cx, cy) = layout.rects[idx].center();
                    st.vp
                        .center_on_world(cx, cy, cw, ch, layout.world_w, layout.world_h);
                    st.search_cursor
                };
                match_lbl.set_text(&format!("{}/{}", next_pos + 1, matches.len()));
                area.queue_draw();
            });
        }

        // ---- Mouse press (pan canvas, click/drag minimap, select/double-click table) ----
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            area.connect_button_press_event(move |w, ev| {
                w.grab_focus();
                let (sx, sy) = ev.position();
                let alloc = w.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);

                let mm = {
                    let st = state.borrow();
                    if st.show_minimap {
                        ErMinimapGeometry::compute(cw, ch, layout.world_w, layout.world_h)
                    } else {
                        None
                    }
                };

                // Double-click: on minimap or empty canvas -> Fit; on table card -> focus @ >=100%.
                if ev.event_type() == gdk::EventType::DoubleButtonPress && ev.button() == 1 {
                    let mut zoom_changed = false;
                    {
                        let mut st = state.borrow_mut();
                        st.drag = DragMode::None;
                        if mm.is_some_and(|m| m.contains(sx, sy)) {
                            st.vp
                                .fit_to_view(cw, ch, layout.world_w, layout.world_h, 1.5);
                            zoom_changed = true;
                        } else {
                            let (wx, wy) = st.vp.screen_to_world(sx, sy);
                            if let Some(idx) = layout.hit_test(wx, wy) {
                                st.selected_node = Some(idx);
                                let target_zoom = st.vp.zoom.max(1.0);
                                if (target_zoom - st.vp.zoom).abs() > 1e-4 {
                                    st.vp.zoom = target_zoom;
                                    zoom_changed = true;
                                }
                                let (cx, cy) = layout.rects[idx].center();
                                st.vp.center_on_world(
                                    cx,
                                    cy,
                                    cw,
                                    ch,
                                    layout.world_w,
                                    layout.world_h,
                                );
                            } else {
                                st.vp
                                    .fit_to_view(cw, ch, layout.world_w, layout.world_h, 1.5);
                                zoom_changed = true;
                            }
                        }
                    }
                    if zoom_changed {
                        sync_zoom_ui();
                    }
                    w.queue_draw();
                    return glib::Propagation::Stop;
                }

                if ev.event_type() != gdk::EventType::ButtonPress {
                    return glib::Propagation::Proceed;
                }

                // Minimap click / drag
                if ev.button() == 1 {
                    if let Some(m) = mm.filter(|m| m.contains(sx, sy)) {
                        let (click_wx, click_wy) = m.minimap_to_world(sx, sy);
                        {
                            let mut st = state.borrow_mut();
                            if m.viewport_contains(&st.vp, cw, ch, sx, sy) {
                                let (center_wx, center_wy) =
                                    st.vp.screen_to_world(cw * 0.5, ch * 0.5);
                                st.drag = DragMode::MinimapViewport {
                                    grab_offset_wx: click_wx - center_wx,
                                    grab_offset_wy: click_wy - center_wy,
                                };
                            } else {
                                st.vp.center_on_world(
                                    click_wx,
                                    click_wy,
                                    cw,
                                    ch,
                                    layout.world_w,
                                    layout.world_h,
                                );
                                st.drag = DragMode::MinimapCenter;
                            }
                        }
                        set_cursor(w, "grabbing");
                        w.queue_draw();
                        return glib::Propagation::Stop;
                    }
                }

                // Main canvas pan (Left or Middle mouse button)
                if ev.button() == 1 || ev.button() == 2 {
                    state.borrow_mut().drag = DragMode::CanvasPan {
                        start_sx: sx,
                        start_sy: sy,
                        last_sx: sx,
                        last_sy: sy,
                        moved: false,
                    };
                    if ev.button() == 2 {
                        set_cursor(w, "grabbing");
                    }
                    return glib::Propagation::Stop;
                }

                glib::Propagation::Proceed
            });
        }

        // ---- Mouse motion (pan / minimap drag / hover cursor feedback) ----
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            area.connect_motion_notify_event(move |w, ev| {
                let (sx, sy) = ev.position();
                let alloc = w.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);

                let mut need_redraw = false;
                let mut cursor_name: Option<&'static str> = None;
                {
                    let mut st = state.borrow_mut();
                    let mm = if st.show_minimap {
                        ErMinimapGeometry::compute(cw, ch, layout.world_w, layout.world_h)
                    } else {
                        None
                    };

                    match st.drag {
                        DragMode::CanvasPan {
                            start_sx,
                            start_sy,
                            last_sx,
                            last_sy,
                            mut moved,
                        } => {
                            if !moved && (sx - start_sx).hypot(sy - start_sy) > 4.0 {
                                moved = true;
                            }
                            if moved {
                                st.vp.pan_by(
                                    sx - last_sx,
                                    sy - last_sy,
                                    cw,
                                    ch,
                                    layout.world_w,
                                    layout.world_h,
                                );
                                cursor_name = Some("grabbing");
                                need_redraw = true;
                            }
                            st.drag = DragMode::CanvasPan {
                                start_sx,
                                start_sy,
                                last_sx: sx,
                                last_sy: sy,
                                moved,
                            };
                        }
                        DragMode::MinimapViewport {
                            grab_offset_wx,
                            grab_offset_wy,
                        } => {
                            if let Some(m) = mm {
                                let (wx, wy) = m.minimap_to_world(sx, sy);
                                st.vp.center_on_world(
                                    wx - grab_offset_wx,
                                    wy - grab_offset_wy,
                                    cw,
                                    ch,
                                    layout.world_w,
                                    layout.world_h,
                                );
                                cursor_name = Some("grabbing");
                                need_redraw = true;
                            }
                        }
                        DragMode::MinimapCenter => {
                            if let Some(m) = mm {
                                let (wx, wy) = m.minimap_to_world(sx, sy);
                                st.vp.center_on_world(
                                    wx,
                                    wy,
                                    cw,
                                    ch,
                                    layout.world_w,
                                    layout.world_h,
                                );
                                cursor_name = Some("grabbing");
                                need_redraw = true;
                            }
                        }
                        DragMode::None => {
                            let over_mm = mm.is_some_and(|m| m.contains(sx, sy));
                            if over_mm != st.hover_minimap {
                                st.hover_minimap = over_mm;
                                need_redraw = true;
                            }
                            cursor_name =
                                Some(if let Some(m) = mm.filter(|m| m.contains(sx, sy)) {
                                    if m.viewport_contains(&st.vp, cw, ch, sx, sy) {
                                        "grab"
                                    } else {
                                        "pointer"
                                    }
                                } else {
                                    let (wx, wy) = st.vp.screen_to_world(sx, sy);
                                    if layout.hit_test(wx, wy).is_some() {
                                        "pointer"
                                    } else {
                                        "grab"
                                    }
                                });
                        }
                    }
                }
                if let Some(c) = cursor_name {
                    set_cursor(w, c);
                }
                if need_redraw {
                    w.queue_draw();
                }
                glib::Propagation::Proceed
            });
        }

        // ---- Mouse release (finalize drag or select table on clean click) ----
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            area.connect_button_release_event(move |w, ev| {
                let (sx, sy) = ev.position();
                let alloc = w.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);

                let (need_redraw, cur) = {
                    let mut st = state.borrow_mut();
                    let prev = st.drag;
                    st.drag = DragMode::None;
                    let mut redraw = false;
                    if let DragMode::CanvasPan {
                        start_sx,
                        start_sy,
                        moved: false,
                        ..
                    } = prev
                    {
                        if ev.button() == 1 {
                            let (wx, wy) = st.vp.screen_to_world(start_sx, start_sy);
                            let hit = layout.hit_test(wx, wy);
                            if st.selected_node != hit {
                                st.selected_node = hit;
                                redraw = true;
                            }
                        }
                    }
                    let mm = if st.show_minimap {
                        ErMinimapGeometry::compute(cw, ch, layout.world_w, layout.world_h)
                    } else {
                        None
                    };
                    let c = if mm.is_some_and(|m| m.contains(sx, sy)) {
                        "grab"
                    } else {
                        let (wx, wy) = st.vp.screen_to_world(sx, sy);
                        if layout.hit_test(wx, wy).is_some() {
                            "pointer"
                        } else {
                            "grab"
                        }
                    };
                    (redraw, c)
                };
                set_cursor(w, cur);
                if need_redraw {
                    w.queue_draw();
                }
                glib::Propagation::Proceed
            });
        }

        // ---- Pointer leave clears minimap hover highlight ----
        {
            let state = Rc::clone(&state);
            area.connect_leave_notify_event(move |w, _| {
                let changed = {
                    let mut st = state.borrow_mut();
                    let was = st.hover_minimap;
                    st.hover_minimap = false;
                    was
                };
                if changed {
                    w.queue_draw();
                }
                glib::Propagation::Proceed
            });
        }

        // ---- Mouse wheel & trackpad scroll (Ctrl+Scroll / minimap scroll = zoom; plain = pan) ----
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            area.connect_scroll_event(move |w, ev| {
                let (mut dx, mut dy) = match ev.direction() {
                    gdk::ScrollDirection::Up => (0.0, -1.0),
                    gdk::ScrollDirection::Down => (0.0, 1.0),
                    gdk::ScrollDirection::Left => (-1.0, 0.0),
                    gdk::ScrollDirection::Right => (1.0, 0.0),
                    _ => ev.delta(),
                };
                if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
                    return glib::Propagation::Stop;
                }

                let (sx, sy) = ev.position();
                let alloc = w.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);
                let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
                let over_mm = {
                    let st = state.borrow();
                    st.show_minimap
                        && ErMinimapGeometry::compute(cw, ch, layout.world_w, layout.world_h)
                            .is_some_and(|m| m.contains(sx, sy))
                };

                if ctrl || over_mm {
                    let step = dy.clamp(-3.0, 3.0);
                    let factor = 1.15f64.powf(-step);
                    let (ax, ay) = if over_mm && !ctrl {
                        (cw * 0.5, ch * 0.5)
                    } else {
                        (sx, sy)
                    };
                    state.borrow_mut().vp.zoom_by_factor(
                        factor,
                        ax,
                        ay,
                        cw,
                        ch,
                        layout.world_w,
                        layout.world_h,
                    );
                    sync_zoom_ui();
                    w.queue_draw();
                } else {
                    if ev.state().contains(gdk::ModifierType::SHIFT_MASK) && dx.abs() < 1e-6 {
                        dx = dy;
                        dy = 0.0;
                    }
                    state.borrow_mut().vp.pan_by(
                        -dx * 52.0,
                        -dy * 52.0,
                        cw,
                        ch,
                        layout.world_w,
                        layout.world_h,
                    );
                    w.queue_draw();
                }
                glib::Propagation::Stop
            });
        }

        // ---- Keyboard shortcuts (+/-/0/F/M/Arrows/Ctrl+F/Escape) ----
        {
            let state = Rc::clone(&state);
            let layout = Rc::clone(&layout);
            let area = area.clone();
            let search_entry = search_entry.clone();
            let minimap_btn = minimap_btn.clone();
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            dlg.connect_key_press_event(move |_, ev| {
                use gdk::keys::constants as key;

                let kv = ev.keyval();
                let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
                let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                let search_focused = search_entry.has_focus();

                // Ctrl+F focuses table search from anywhere
                if ctrl && (kv == key::f || kv == key::F) {
                    search_entry.grab_focus();
                    search_entry.select_region(0, -1);
                    return glib::Propagation::Stop;
                }

                // Escape clears search/selection first before closing the dialog
                if kv == key::Escape {
                    if search_focused || !search_entry.text().is_empty() {
                        search_entry.set_text("");
                        area.grab_focus();
                        return glib::Propagation::Stop;
                    }
                    let cleared = {
                        let mut st = state.borrow_mut();
                        st.selected_node.take().is_some()
                    };
                    if cleared {
                        area.queue_draw();
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }

                // Don't hijack typing while user is entering text in the search field
                if search_focused && !ctrl {
                    return glib::Propagation::Proceed;
                }

                let alloc = area.allocation();
                let (cw, ch) = (alloc.width().max(1) as f64, alloc.height().max(1) as f64);

                match kv {
                    key::plus | key::equal | key::KP_Add => {
                        state.borrow_mut().vp.step_zoom(
                            true,
                            cw * 0.5,
                            ch * 0.5,
                            cw,
                            ch,
                            layout.world_w,
                            layout.world_h,
                        );
                        sync_zoom_ui();
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    key::minus | key::underscore | key::KP_Subtract => {
                        state.borrow_mut().vp.step_zoom(
                            false,
                            cw * 0.5,
                            ch * 0.5,
                            cw,
                            ch,
                            layout.world_w,
                            layout.world_h,
                        );
                        sync_zoom_ui();
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    key::_0 | key::KP_0 => {
                        state.borrow_mut().vp.set_zoom_around(
                            1.0,
                            cw * 0.5,
                            ch * 0.5,
                            cw,
                            ch,
                            layout.world_w,
                            layout.world_h,
                        );
                        sync_zoom_ui();
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    key::_1 | key::KP_1 if ctrl => {
                        state.borrow_mut().vp.fit_to_view(
                            cw,
                            ch,
                            layout.world_w,
                            layout.world_h,
                            1.5,
                        );
                        sync_zoom_ui();
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    key::f | key::F if !ctrl => {
                        state.borrow_mut().vp.fit_to_view(
                            cw,
                            ch,
                            layout.world_w,
                            layout.world_h,
                            1.5,
                        );
                        sync_zoom_ui();
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    key::m | key::M if !ctrl => {
                        minimap_btn.set_active(!minimap_btn.is_active());
                        glib::Propagation::Stop
                    }
                    key::Left | key::Right | key::Up | key::Down if !search_focused => {
                        let step = if shift { 160.0 } else { 64.0 };
                        let (dx, dy) = match kv {
                            key::Left => (step, 0.0),
                            key::Right => (-step, 0.0),
                            key::Up => (0.0, step),
                            _ => (0.0, -step),
                        };
                        state.borrow_mut().vp.pan_by(
                            dx,
                            dy,
                            cw,
                            ch,
                            layout.world_w,
                            layout.world_h,
                        );
                        area.queue_draw();
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }

        // ---- Main Cairo draw handler (world canvas + floating navigation minimap) ----
        {
            let state = Rc::clone(&state);
            let er_rc = Rc::clone(&er_rc);
            let layout = Rc::clone(&layout);
            let resolved_edges = Rc::clone(&resolved_edges);
            let minimap_title = l10n.t("db-er-minimap");
            let sync_zoom_ui = Rc::clone(&sync_zoom_ui);
            area.connect_draw(move |w, cr| {
                let alloc = w.allocation();
                let cw = alloc.width().max(1) as f64;
                let ch = alloc.height().max(1) as f64;

                // Ensure initial fit even if draw fires before size_allocate.
                let did_init = {
                    let mut st = state.borrow_mut();
                    if !st.initialized && cw > 16.0 && ch > 16.0 {
                        st.initialized = true;
                        st.vp
                            .fit_to_view(cw, ch, layout.world_w, layout.world_h, 1.0);
                        true
                    } else {
                        false
                    }
                };
                if did_init {
                    sync_zoom_ui();
                }

                let (vp, show_minimap, hover_minimap, selected_node, search_query) = {
                    let st = state.borrow();
                    (
                        st.vp,
                        st.show_minimap,
                        st.hover_minimap,
                        st.selected_node,
                        st.search_query.clone(),
                    )
                };

                let bg = Rgb::hex(&theme.ui.editor_bg);
                let card_bg = Rgb::hex(&theme.ui.panel_bg);
                let border = Rgb::hex(&theme.ui.border);
                let accent = Rgb::hex(&theme.ui.accent);
                let fg = Rgb::hex(&theme.ui.text_primary);
                let muted = Rgb::hex(&theme.ui.text_muted);
                let warn = Rgb::hex(&theme.ui.warning);
                let info = Rgb::hex(&theme.ui.info);

                // 1. Background fill
                bg.set(cr);
                let _ = cr.paint();

                // 2. Subtle world-aligned dot grid (fades gracefully at low zoom)
                if vp.zoom >= 0.35 {
                    let step = 28.0 * vp.zoom;
                    if step >= 10.0 {
                        let dot_alpha = ((vp.zoom - 0.35) / 0.45).clamp(0.0, 1.0) * 0.16;
                        muted.set_alpha(cr, dot_alpha);
                        let start_x = vp.pan_x.rem_euclid(step);
                        let start_y = vp.pan_y.rem_euclid(step);
                        let mut x = start_x;
                        while x < cw {
                            let mut y = start_y;
                            while y < ch {
                                cr.rectangle(x, y, 1.4, 1.4);
                                y += step;
                            }
                            x += step;
                        }
                        let _ = cr.fill();
                    }
                }

                let matched_set: HashSet<usize> = matching_nodes(&er_rc.nodes, &search_query)
                    .into_iter()
                    .collect();
                let mut neighbor_set: HashSet<usize> = HashSet::new();
                if let Some(sel) = selected_node {
                    for &(_, fi, ti) in resolved_edges.iter() {
                        if fi == sel {
                            neighbor_set.insert(ti);
                        }
                        if ti == sel {
                            neighbor_set.insert(fi);
                        }
                    }
                }

                let sc = w.style_context();
                let draw_text = |text: &str,
                                 fd: &pango::FontDescription,
                                 col: Rgb,
                                 x: f64,
                                 y: f64,
                                 max_w: Option<f64>| {
                    let layout_p = w.create_pango_layout(Some(text));
                    layout_p.set_font_description(Some(fd));
                    if let Some(mw) = max_w {
                        layout_p.set_width((mw.max(8.0) * pango::SCALE as f64) as i32);
                        layout_p.set_ellipsize(pango::EllipsizeMode::End);
                    }
                    let attrs = pango::AttrList::new();
                    let (r, g, b) = col.to_pango();
                    attrs.insert(pango::AttrColor::new_foreground(r, g, b));
                    layout_p.set_attributes(Some(&attrs));
                    gtk::render_layout(&sc, cr, x, y, &layout_p);
                };

                // 3. World-space diagram rendering
                let (vis_x0, vis_y0, vis_x1, vis_y1) = vp.visible_world_rect(cw, ch);
                let _ = cr.save();
                cr.translate(vp.pan_x, vp.pan_y);
                cr.scale(vp.zoom, vp.zoom);

                // 3a. Foreign-key relationship curves underneath table cards
                let mut edge_fd = pango::FontDescription::from_string("Sans");
                edge_fd.set_absolute_size(10.5 * pango::SCALE as f64);
                let show_edge_labels = vp.zoom >= 0.48;

                for &(ei, fi, ti) in resolved_edges.iter() {
                    let edge = &er_rc.edges[ei];
                    let fr = layout.rects[fi];
                    let tr = layout.rects[ti];

                    let is_highlighted = selected_node.is_some_and(|sel| sel == fi || sel == ti);
                    let edge_alpha = if selected_node.is_some() {
                        if is_highlighted {
                            0.96
                        } else {
                            0.22
                        }
                    } else {
                        0.76
                    };
                    let line_w = if is_highlighted { 2.4 } else { 1.7 };
                    let edge_col = if is_highlighted {
                        warn.mix(accent, 0.45)
                    } else {
                        accent
                    };

                    edge_col.set_alpha(cr, edge_alpha);
                    cr.set_line_width(line_w);

                    let (label_x, label_y);
                    if fi == ti {
                        // Self-referencing FK loop on the right side of the card
                        let sx = fr.x + fr.w;
                        let sy = fr.y + ER_CARD_HEADER_H + 14.0;
                        let ex = fr.x + fr.w;
                        let ey = (fr.y + fr.h - 14.0).max(sy + 18.0);
                        let loop_x = sx + 44.0;
                        cr.move_to(sx, sy);
                        cr.curve_to(loop_x, sy, loop_x, ey, ex, ey);
                        let _ = cr.stroke();
                        cr.arc(ex, ey, 3.5, 0.0, std::f64::consts::TAU);
                        let _ = cr.fill();
                        label_x = loop_x + 4.0;
                        label_y = (sy + ey) * 0.5;
                    } else if (fr.x - tr.x).abs() < 1.0 {
                        // Same column: arc cleanly outside the right side so it doesn't slash across cards
                        let sx = fr.x + fr.w;
                        let sy = fr.y + fr.h * 0.5;
                        let ex = tr.x + tr.w;
                        let ey = tr.y + tr.h * 0.5;
                        let bulge = 46.0 + ((ey - sy).abs() * 0.08).min(48.0);
                        cr.move_to(sx, sy);
                        cr.curve_to(sx + bulge, sy, ex + bulge, ey, ex, ey);
                        let _ = cr.stroke();
                        cr.arc(ex, ey, 3.5, 0.0, std::f64::consts::TAU);
                        let _ = cr.fill();
                        label_x = sx + bulge * 0.78;
                        label_y = (sy + ey) * 0.5;
                    } else {
                        let (sx, sy) = if fr.x < tr.x {
                            (fr.x + fr.w, fr.y + fr.h * 0.5)
                        } else {
                            (fr.x, fr.y + fr.h * 0.5)
                        };
                        let (ex, ey) = if fr.x < tr.x {
                            (tr.x, tr.y + tr.h * 0.5)
                        } else {
                            (tr.x + tr.w, tr.y + tr.h * 0.5)
                        };
                        let mid_x = (sx + ex) * 0.5;
                        cr.move_to(sx, sy);
                        cr.curve_to(mid_x, sy, mid_x, ey, ex, ey);
                        let _ = cr.stroke();
                        cr.arc(ex, ey, 3.5, 0.0, std::f64::consts::TAU);
                        let _ = cr.fill();
                        label_x = mid_x;
                        label_y = (sy + ey) * 0.5 - 8.0;
                    }

                    if show_edge_labels && (selected_node.is_none() || is_highlighted) {
                        let label_txt =
                            format!("{} ({})", edge.cardinality, edge.from_columns.join(","));
                        let measure = w.create_pango_layout(Some(&label_txt));
                        measure.set_font_description(Some(&edge_fd));
                        let (lw, lh) = measure.pixel_size();
                        let lx = label_x - lw as f64 * 0.5;
                        let ly = label_y - lh as f64 * 0.5;
                        bg.set_alpha(cr, 0.92);
                        rounded_rect(
                            cr,
                            lx - 4.0,
                            ly - 1.5,
                            lw as f64 + 8.0,
                            lh as f64 + 3.0,
                            3.0,
                        );
                        let _ = cr.fill();
                        draw_text(&label_txt, &edge_fd, edge_col, lx, ly, None);
                    }
                }

                // 3b. Table cards (viewport-culled, with LOD at very low zoom)
                let mut tfd = pango::FontDescription::from_string("Sans Bold");
                tfd.set_absolute_size(12.0 * pango::SCALE as f64);
                let mut cfd = pango::FontDescription::from_string("Monospace");
                cfd.set_absolute_size(11.0 * pango::SCALE as f64);
                let full_detail = vp.zoom >= 0.36;

                for (idx, (node, r)) in er_rc.nodes.iter().zip(layout.rects.iter()).enumerate() {
                    if !r.intersects(vis_x0 - 24.0, vis_y0 - 24.0, vis_x1 + 24.0, vis_y1 + 24.0) {
                        continue;
                    }
                    let is_selected = selected_node == Some(idx);
                    let is_matched = matched_set.contains(&idx);
                    let is_neighbor = neighbor_set.contains(&idx);

                    // Soft card drop shadow
                    Rgb(0.0, 0.0, 0.0).set_alpha(cr, 0.18);
                    rounded_rect(cr, r.x + 2.0, r.y + 3.0, r.w, r.h, 6.0);
                    let _ = cr.fill();

                    // Card body
                    card_bg.set(cr);
                    rounded_rect(cr, r.x, r.y, r.w, r.h, 6.0);
                    let _ = cr.fill();

                    // Header strip (clipped to rounded card shape)
                    let _ = cr.save();
                    rounded_rect(cr, r.x, r.y, r.w, r.h, 6.0);
                    cr.clip();
                    if is_selected {
                        accent.set_alpha(cr, 0.36);
                    } else if is_matched {
                        warn.set_alpha(cr, 0.30);
                    } else if is_neighbor {
                        accent.set_alpha(cr, 0.28);
                    } else {
                        accent.set_alpha(cr, 0.20);
                    }
                    cr.rectangle(r.x, r.y, r.w, ER_CARD_HEADER_H);
                    let _ = cr.fill();
                    let _ = cr.restore();

                    // Card outline & header divider
                    if is_selected {
                        accent.set(cr);
                        cr.set_line_width(2.0);
                    } else if is_matched {
                        warn.set(cr);
                        cr.set_line_width(1.8);
                    } else if is_neighbor {
                        accent.set_alpha(cr, 0.75);
                        cr.set_line_width(1.4);
                    } else {
                        border.set(cr);
                        cr.set_line_width(1.0);
                    }
                    rounded_rect(cr, r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, 6.0);
                    let _ = cr.stroke();

                    border.set(cr);
                    cr.set_line_width(1.0);
                    cr.move_to(r.x, r.y + ER_CARD_HEADER_H);
                    cr.line_to(r.x + r.w, r.y + ER_CARD_HEADER_H);
                    let _ = cr.stroke();

                    // Table title
                    let title = if multi_schema && !node.schema.is_empty() {
                        format!("{}.{}", node.schema, node.table_name)
                    } else {
                        node.table_name.clone()
                    };
                    draw_text(&title, &tfd, fg, r.x + 10.0, r.y + 7.0, Some(r.w - 20.0));

                    // Columns (full text at normal zoom; lightweight schematic bars at ultra-low zoom)
                    if full_detail {
                        for (ci, col) in node.columns.iter().enumerate() {
                            let cy = r.y + ER_CARD_HEADER_H + 6.0 + (ci as f64) * ER_CARD_ROW_H;
                            let prefix = if col.is_primary_key {
                                "PK "
                            } else if col.is_foreign_key {
                                "FK "
                            } else {
                                "   "
                            };
                            let col_color = if col.is_primary_key {
                                warn
                            } else if col.is_foreign_key {
                                info
                            } else {
                                fg
                            };

                            let measure_t = w.create_pango_layout(Some(&col.data_type));
                            measure_t.set_font_description(Some(&cfd));
                            let (raw_tw, _) = measure_t.pixel_size();
                            let max_type_w = (r.w * 0.38).min(raw_tw as f64);
                            let name_max_w = (r.w - 26.0 - max_type_w).max(60.0);

                            draw_text(
                                &format!("{prefix}{}", col.name),
                                &cfd,
                                col_color,
                                r.x + 10.0,
                                cy,
                                Some(name_max_w),
                            );
                            draw_text(
                                &col.data_type,
                                &cfd,
                                muted,
                                r.x + r.w - max_type_w - 10.0,
                                cy,
                                Some(max_type_w),
                            );
                        }
                    } else {
                        for (ci, col) in node.columns.iter().enumerate() {
                            let cy = r.y + ER_CARD_HEADER_H + 10.0 + (ci as f64) * ER_CARD_ROW_H;
                            let bar_col = if col.is_primary_key {
                                warn
                            } else if col.is_foreign_key {
                                info
                            } else {
                                muted
                            };
                            bar_col.set_alpha(cr, 0.45);
                            let bar_w = (r.w - 24.0) * (0.45 + ((ci * 17) % 5) as f64 * 0.1);
                            cr.rectangle(r.x + 10.0, cy, bar_w, 5.0);
                            let _ = cr.fill();
                        }
                    }
                }

                let _ = cr.restore();

                // 4. Floating Navigation Minimap Overlay (screen space, bottom-right)
                if show_minimap {
                    if let Some(mm) =
                        ErMinimapGeometry::compute(cw, ch, layout.world_w, layout.world_h)
                    {
                        // Drop shadow
                        Rgb(0.0, 0.0, 0.0).set_alpha(cr, 0.28);
                        rounded_rect(cr, mm.x, mm.y + 3.0, mm.w, mm.h, 8.0);
                        let _ = cr.fill();

                        // Panel background
                        card_bg.set_alpha(cr, 0.94);
                        rounded_rect(cr, mm.x, mm.y, mm.w, mm.h, 8.0);
                        let _ = cr.fill();

                        // Outer border (accent-tinted on hover)
                        if hover_minimap {
                            accent.set_alpha(cr, 0.78);
                            cr.set_line_width(1.3);
                        } else {
                            border.set_alpha(cr, 0.95);
                            cr.set_line_width(1.0);
                        }
                        rounded_rect(cr, mm.x + 0.5, mm.y + 0.5, mm.w - 1.0, mm.h - 1.0, 8.0);
                        let _ = cr.stroke();

                        // Compact minimap header label + live zoom %
                        let mut mm_fd = pango::FontDescription::from_string("Sans");
                        mm_fd.set_absolute_size(9.5 * pango::SCALE as f64);
                        draw_text(
                            &minimap_title,
                            &mm_fd,
                            muted,
                            mm.x + 8.0,
                            mm.y + 4.0,
                            Some(mm.w - 52.0),
                        );
                        let pct_str = format!("{}%", vp.zoom_percent());
                        let pct_layout = w.create_pango_layout(Some(&pct_str));
                        pct_layout.set_font_description(Some(&mm_fd));
                        let (pw, _) = pct_layout.pixel_size();
                        draw_text(
                            &pct_str,
                            &mm_fd,
                            muted,
                            mm.x + mm.w - pw as f64 - 8.0,
                            mm.y + 4.0,
                            None,
                        );

                        // Inner diagram area background
                        bg.set_alpha(cr, 0.82);
                        rounded_rect(cr, mm.inner_x, mm.inner_y, mm.inner_w, mm.inner_h, 4.0);
                        let _ = cr.fill();

                        // Clip miniature content to inner box
                        let _ = cr.save();
                        rounded_rect(cr, mm.inner_x, mm.inner_y, mm.inner_w, mm.inner_h, 4.0);
                        cr.clip();

                        // Miniature FK edges
                        for &(_, fi, ti) in resolved_edges.iter() {
                            let (fcx, fcy) = layout.rects[fi].center();
                            let (tcx, tcy) = layout.rects[ti].center();
                            let (x1, y1) = mm.world_to_minimap(fcx, fcy);
                            let (x2, y2) = mm.world_to_minimap(tcx, tcy);
                            let hi = selected_node.is_some_and(|s| s == fi || s == ti);
                            if hi {
                                warn.set_alpha(cr, 0.85);
                                cr.set_line_width(1.2);
                            } else {
                                accent.set_alpha(cr, 0.42);
                                cr.set_line_width(0.8);
                            }
                            cr.move_to(x1, y1);
                            cr.line_to(x2, y2);
                            let _ = cr.stroke();
                        }

                        // Miniature table cards
                        let mini_card_body = bg.mix(fg, 0.16);
                        for (idx, r) in layout.rects.iter().enumerate() {
                            let (mx, my) = mm.world_to_minimap(r.x, r.y);
                            let mw = (r.w * mm.scale).max(3.0);
                            let mh = (r.h * mm.scale).max(3.0);
                            let mhdr = (ER_CARD_HEADER_H * mm.scale).clamp(1.5, mh * 0.5);

                            let is_sel = selected_node == Some(idx);
                            let is_match = matched_set.contains(&idx);

                            if is_sel {
                                accent.set_alpha(cr, 0.85);
                            } else if is_match {
                                warn.set_alpha(cr, 0.85);
                            } else {
                                mini_card_body.set_alpha(cr, 0.92);
                            }
                            cr.rectangle(mx, my, mw, mh);
                            let _ = cr.fill();

                            // Header accent bar
                            if !is_sel && !is_match {
                                accent.set_alpha(cr, 0.72);
                                cr.rectangle(mx, my, mw, mhdr);
                                let _ = cr.fill();
                            }
                        }

                        // Live viewport indicator rectangle
                        let (vx, vy, vw, vh) = mm.viewport_rect(&vp, cw, ch);
                        accent.set_alpha(cr, 0.18);
                        cr.rectangle(vx, vy, vw, vh);
                        let _ = cr.fill();

                        accent.set_alpha(cr, 0.95);
                        cr.set_line_width(1.5);
                        cr.rectangle(vx + 0.5, vy + 0.5, (vw - 1.0).max(1.0), (vh - 1.0).max(1.0));
                        let _ = cr.stroke();

                        let _ = cr.restore();
                    }
                }

                glib::Propagation::Stop
            });
        }
    }

    dlg.show_all();
    loop {
        let r = dlg.run();
        if r == gtk::ResponseType::Other(1) {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&mermaid_src);
            continue;
        }
        break;
    }
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
}
