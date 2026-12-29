//! Custom Cairo + Pango JetBrains-grade code editor canvas.
//!
//! Features:
//! - True Pango layout with syntax highlighting + LSP semantic overlay + inlay hints
//! - Interactive Code Folding (`▾`/`▸` gutter chevrons + clickable `[ ... N lines ]` pills)
//! - Gutter: line numbers, breakpoints, bookmarks (anonymous + `[0-9]`/`[A-Z]` mnemonic badges),
//!   clickable lightbulb (`Alt+Enter`), run markers (`▶`), fold chevrons, and VCS diff bars
//! - Matching bracket outlines, live symbol occurrence highlighting, in-file find match highlights
//! - LSP + framework diagnostic squiggles, right-edge inspection stripe bar, clickable top-right
//!   inspection traffic light (`✓` / `✕ N  ⚠ M`)
//! - `Ctrl+Hover` link underline + `Ctrl+Click` Go to Declaration/Usages
//! - Mouse dwell hover tooltip (`380 ms`) + live caret-anchored completion & parameter info
//! - Right-click JetBrains context menu + full JetBrains keyboard editing & refactoring shortcuts
//! - Secondary Split Editor pane (`Split Right` / `Split Down` / `Unsplit`)

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use glcode_core::linters::DiagnosticSeverity;
use glcode_core::settings::EditorSettings;
use glcode_core::themes::Theme;
use glcode_editor::{find_matching_bracket, CursorSet, MoveDirection, Selection, TokenKind};
use glcode_index::refactor::{identifier_at, RefactorActionId};
use glcode_index::symbols::Language;
use glcode_vcs::GutterChangeKind;
use gtk::prelude::*;

use super::completion;
use super::editor_find;
use super::editor_menu;
use super::git_gutter_popup;
use super::keymap_dialog;
use super::popups;
use super::refactor_ui;
use super::scroll;
use super::style::{add_class, set_class, Rgb};
use super::App;
use crate::code_sense;
use crate::layout::SplitOrientation;
use crate::workbench::{OpenTab, WorkbenchState};

const MINIMAP_W: f64 = 90.0;
const MINIMAP_LINE_H: f64 = 2.0;
const STRIPE_W: f64 = 12.0;
const STICKY_MAX_LINES: usize = 4000;
/// How long the hover popup stays after the pointer leaves the editor or the popup: enough to
/// move from one to the other.
const HOVER_LEAVE_GRACE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy)]
pub(crate) struct Metrics {
    pub char_w: f64,
    /// Cell width without letter spacing: line numbers in the gutter are drawn without it.
    pub digit_w: f64,
    pub line_h: f64,
    pub text_dy: f64,
}

/// Letter spacing range in px. Below it the cells of small fonts would overlap; above it the
/// text no longer reads as words.
pub(crate) const LETTER_SPACING_MIN: f32 = -2.0;
pub(crate) const LETTER_SPACING_MAX: f32 = 10.0;

/// `editor.letter_spacing` within [`LETTER_SPACING_MIN`]..[`LETTER_SPACING_MAX`]; 0 if it is
/// no number.
pub(crate) fn letter_spacing(es: &EditorSettings) -> f32 {
    let spacing = es.letter_spacing;
    if spacing.is_finite() {
        spacing.clamp(LETTER_SPACING_MIN, LETTER_SPACING_MAX)
    } else {
        0.0
    }
}

/// The family list the editor draws with: `editor.font_family`, and `editor.fallback_font` for
/// the characters those fonts lack. The fallback goes right after the font that the list
/// resolves to, ahead of generic families such as `monospace`: Fontconfig expands those first
/// (CJK locales put their own fonts there), and a fallback behind them would never be used.
pub(crate) fn editor_families(ctx: &pango::Context, es: &EditorSettings) -> String {
    let fallback = es.fallback_font.trim();
    if fallback.is_empty() {
        return es.font_family.clone();
    }
    let resolved = ctx
        .load_font(&editor_font(&es.font_family, 13.0))
        .and_then(|font| font.describe().family())
        .filter(|family| !family.is_empty());
    match resolved {
        Some(primary) => format!("{primary}, {fallback}, {}", es.font_family),
        None => format!("{}, {fallback}", es.font_family),
    }
}

/// The editor font: `family` at `size_px` pixels.
pub(crate) fn editor_font(family: &str, size_px: f64) -> pango::FontDescription {
    let mut desc = pango::FontDescription::new();
    desc.set_family(family);
    desc.set_absolute_size(size_px * pango::SCALE as f64);
    desc
}

/// Text attributes of the editor font from the settings: letter spacing, and ligatures off
/// (`liga` and `calt`, as fonts like Fira Code and JetBrains Mono draw theirs with contextual
/// alternates) when the settings say so or letter spacing is set, which would pull a ligature's
/// parts apart.
pub(crate) fn font_attrs(es: &EditorSettings) -> pango::AttrList {
    let attrs = pango::AttrList::new();
    let spacing = (letter_spacing(es) as f64 * pango::SCALE as f64).round() as i32;
    if !es.font_ligatures || spacing != 0 {
        attrs.insert(pango::AttrFontFeatures::new("liga 0, calt 0"));
    }
    if spacing != 0 {
        attrs.insert(pango::AttrInt::new_letter_spacing(spacing));
    }
    attrs
}

/// Cell width and row height of `desc` with the line height and letter spacing from the
/// settings.
pub(crate) fn measure_font(
    ctx: &pango::Context,
    desc: &pango::FontDescription,
    es: &EditorSettings,
) -> Metrics {
    let size_px = desc.size() as f64 / pango::SCALE as f64;
    let layout = pango::Layout::new(ctx);
    layout.set_font_description(Some(desc));
    let width = |cells: usize| {
        layout.set_text(&"M".repeat(cells));
        layout.size().0 as f64 / pango::SCALE as f64
    };
    let digit_w = (width(20) / 20.0).max(1.0);
    let natural_h = layout.size().1 as f64 / pango::SCALE as f64;
    layout.set_attributes(Some(&font_attrs(es)));
    // The difference of two runs leaves out the spacing Pango adds at a run's ends.
    let char_w = ((width(40) - width(20)) / 20.0).max(1.0);
    let line_height = es.line_height;
    let factor = if line_height > 0.9 {
        line_height as f64
    } else {
        1.45
    };
    let line_h = (size_px * factor).max(natural_h + 2.0).round();
    let text_dy = ((line_h - natural_h) / 2.0).floor();
    Metrics {
        char_w,
        digit_w,
        line_h,
        text_dy,
    }
}

/// Sets a tab stop every `tab_size` cells, as the editor draws tabs.
pub(crate) fn set_tab_stops(layout: &pango::Layout, char_w: f64, tab_size: usize) {
    let mut tabs = pango::TabArray::new(1, false);
    let tab_w = char_w * tab_size.max(1) as f64 * pango::SCALE as f64;
    tabs.set_tab(0, pango::TabAlign::Left, tab_w as i32);
    layout.set_tabs(Some(&tabs));
}

/// Draws a dot for each space and an arrow for each tab of `text` from byte `from` on, over the
/// line that `layout` draws with its first row at `(x0, top)` and rows `line_h` apart.
fn draw_whitespace(
    cr: &cairo::Context,
    layout: &pango::Layout,
    text: &str,
    from: usize,
    (x0, top): (f64, f64),
    line_h: f64,
    color: Rgb,
) {
    let mid_y = top + line_h / 2.0;
    if !text[from..].contains([' ', '\t']) {
        return;
    }
    // One pass over the line's characters: `index_to_pos` per character costs much more.
    let mut spaces = Vec::new();
    let mut tabs = Vec::new();
    let mut iter = layout.iter();
    loop {
        let i = iter.index() as usize;
        if i >= from {
            let marks = match text.as_bytes().get(i) {
                Some(b' ') => Some(&mut spaces),
                Some(b'\t') => Some(&mut tabs),
                _ => None,
            };
            if let Some(marks) = marks {
                let extents = iter.char_extents();
                let scale = pango::SCALE as f64;
                let x1 = x0 + extents.x() as f64 / scale;
                // Rows below the first when soft wrap breaks the line.
                let row = f64::from(layout.index_to_line_x(i as i32, false).0.max(0)) * line_h;
                marks.push((x1, x1 + extents.width() as f64 / scale, row));
            }
        }
        if !iter.next_char() {
            break;
        }
    }
    color.set_alpha(cr, 0.6);
    for (x1, x2, row) in spaces {
        // A pixel-aligned square: a circle this small looks the same and fills slower.
        let side = ((x2 - x1) * 0.2).round().max(2.0);
        let x = ((x1 + x2 - side) / 2.0).round();
        cr.rectangle(x, (mid_y + row - side / 2.0).round(), side, side);
    }
    let _ = cr.fill();
    for (x1, x2, row) in tabs {
        let y = (mid_y + row).floor() + 0.5;
        // A tab that advances one column is a single cell wide: less padding, a smaller head.
        let pad = if x2 - x1 >= 8.0 { 2.0 } else { 1.0 };
        let (start, end) = (x1.round() + pad, x2.round() - pad);
        if end - start < 2.0 {
            continue;
        }
        let head = ((end - start) / 2.0).min(3.0);
        cr.move_to(start, y);
        cr.line_to(end, y);
        cr.move_to(end - head, y - head);
        cr.line_to(end, y);
        cr.line_to(end - head, y + head);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

/// The visual row of `layout` that byte `i` is in (more than one row when soft wrap breaks the
/// line) and its x in px from the layout's left.
fn row_x(layout: &pango::Layout, i: usize) -> (usize, f64) {
    let (row, x) = layout.index_to_line_x(i as i32, false);
    (row.max(0) as usize, x as f64 / pango::SCALE as f64)
}

/// The rows of `layout` that bytes `a..b` cover, as `(row, x1, x2)` in px from its left with
/// `x1 <= x2`; a row with text of both directions may give several spans.
fn row_spans(layout: &pango::Layout, a: usize, b: usize) -> Vec<(usize, f64, f64)> {
    let scale = pango::SCALE as f64;
    let mut spans = Vec::new();
    for row in 0..layout.line_count() {
        let Some(line) = layout.line_readonly(row) else {
            continue;
        };
        let start = line.start_index() as usize;
        let (s, e) = (a.max(start), b.min(start + line.length() as usize));
        if s < e {
            for &[x1, x2] in line.x_ranges(s as i32, e as i32).as_chunks::<2>().0 {
                let (x1, x2) = (f64::from(x1) / scale, f64::from(x2) / scale);
                spans.push((row as usize, x1, x2));
            }
        }
    }
    spans
}

/// Draws `layout` for a line whose first row starts at `(x, top)`: each row `line_h` below the
/// last and `text_dy` into its band, clipped to it, so a row with a taller glyph (a fallback
/// font, an emoji) keeps the rows below it on the editor's grid.
fn render_rows(
    sc: &gtk::StyleContext,
    cr: &cairo::Context,
    layout: &pango::Layout,
    (x, top): (f64, f64),
    text_dy: f64,
    line_h: f64,
) {
    if layout.line_count() <= 1 {
        gtk::render_layout(sc, cr, x, top + text_dy, layout);
        return;
    }
    let scale = pango::SCALE as f64;
    let (_, clip_top, _, clip_bottom) = cr.clip_extents().unwrap_or((0.0, f64::MIN, 0.0, f64::MAX));
    let mut iter = layout.iter();
    let mut band = top;
    loop {
        // Rows outside the clip (a block caret's cell, the pane) are not drawn.
        if band + line_h > clip_top && band < clip_bottom {
            let row_y = iter.line_extents().1.y();
            let _ = cr.save();
            cr.rectangle(x - 1e4, band, 2e5, line_h);
            cr.clip();
            let origin = band + text_dy - f64::from(row_y) / scale;
            gtk::render_layout(sc, cr, x, origin, layout);
            let _ = cr.restore();
        }
        band += line_h;
        if !iter.next_line() {
            break;
        }
    }
}

/// The byte that a hit on `row` of `layout` stands for: after the grapheme hit on its trailing
/// side, except past the end of a row that wraps, where it stays before the break.
fn hit_byte(
    layout: &pango::Layout,
    row: &pango::LayoutLine,
    wraps: bool,
    hit: pango::HitPosition,
) -> usize {
    let text = layout.text();
    let byte = (hit.index().max(0) as usize).min(text.len());
    let step: usize = text[byte..]
        .chars()
        .take(hit.trailing().max(0) as usize)
        .map(char::len_utf8)
        .sum();
    let row_end = (row.start_index() + row.length()) as usize;
    if wraps && byte + step >= row_end {
        byte
    } else {
        byte + step
    }
}

#[derive(Debug, Clone, Copy)]
struct Geo {
    num_left: f64,
    num_right: f64,
    icon_x: f64,
    fold_x: f64,
    diff_x: f64,
    gutter_w: f64,
    text_x: f64,
    text_right: f64,
    minimap_x: Option<f64>,
    stripe_x: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerZone {
    Text,
    Link,
    Gutter,
    GutterDiff,
    Minimap,
    Stripe,
    TrafficLight,
}

type StickyKey = (String, usize, usize, usize, u64);
type OccurKey = (String, usize, usize, u64);
type OccurCache = Option<(OccurKey, Vec<(usize, usize)>)>;
/// What a pane's rows depend on: file, content version, scroll line, wrap width, line height,
/// tab size and the collapsed folds (hashed).
type RowsKey = (String, u64, usize, u64, u64, usize, u64);
/// Each drawn buffer line of a pane with soft wrap: the line, the y of its first row, its height.
type PaintedRows = Option<(RowsKey, Vec<(usize, f64, f64)>)>;

pub(crate) struct EditorView {
    /// Input method for the editor canvas (dead keys, Compose, CJK input methods). Typed text
    /// arrives through its `commit` signal.
    pub im: gtk::IMMulticontext,
    pub root: gtk::Box,
    pub canvas: gtk::DrawingArea,
    pub adj: gtk::Adjustment,
    metrics: Cell<Metrics>,
    font: RefCell<pango::FontDescription>,
    ui_font: RefCell<pango::FontDescription>,
    visible_rows: Cell<usize>,
    scroll_x: Cell<f64>,
    scroll_accum: Cell<f64>,
    caret_on: Cell<bool>,
    drag_anchor: Cell<Option<usize>>,
    minimap_drag: Cell<bool>,
    syncing: Cell<bool>,
    hover_gutter_line: Cell<Option<usize>>,
    hover_diff_hunk: Cell<Option<usize>>,
    active_diff_hunk: Cell<Option<(usize, usize)>>,
    pointer_zone: Cell<Option<PointerZone>>,
    ctrl_hover_span: Cell<Option<(usize, usize)>>,
    hover_gen: Cell<u64>,
    lsp_sync_gen: Cell<u64>,
    sticky_lines: RefCell<Vec<usize>>,
    /// Where `draw_pane` last put the lines of the primary and the split pane with soft wrap:
    /// clicks and caret moves find their rows without laying the lines out again.
    painted_rows: RefCell<PaintedRows>,
    split_painted_rows: RefCell<PaintedRows>,
    sticky_cache: RefCell<Option<(StickyKey, Vec<usize>)>>,
    occur_cache: RefCell<OccurCache>,
    traffic_rect: Cell<(f64, f64, f64, f64)>,

    // Secondary split pane widgets
    pub split_box: gtk::Box,
    pub split_hdr: gtk::Box,
    pub split_tab_combo: gtk::ComboBoxText,
    pub split_orient_btn: gtk::Button,
    pub split_swap_btn: gtk::Button,
    pub split_close_btn: gtk::Button,
    pub split_canvas: gtk::DrawingArea,
    pub split_adj: gtk::Adjustment,
    split_visible_rows: Cell<usize>,
    split_scroll_line: Cell<usize>,
    split_scroll_x: Cell<f64>,
    split_scroll_accum: Cell<f64>,
    split_syncing: Cell<bool>,
    split_drag_anchor: Cell<Option<usize>>,
    split_minimap_drag: Cell<bool>,
    split_hover_gutter_line: Cell<Option<usize>>,
    split_hover_diff_hunk: Cell<Option<usize>>,
    split_pointer_zone: Cell<Option<PointerZone>>,
    split_sticky_lines: RefCell<Vec<usize>>,
    split_sticky_cache: RefCell<Option<(StickyKey, Vec<usize>)>>,
    split_traffic_rect: Cell<(f64, f64, f64, f64)>,
    split_tabs_sig: RefCell<String>,
    pub editing_split: Cell<bool>,
    /// While [`run_in_split`] lends the active tab to the split pane: the path of the primary
    /// pane's own tab, which the primary pane and its tab strip and breadcrumbs keep showing.
    pub primary_tab: RefCell<Option<String>>,
}

/// Returns ordered list of 0-based buffer lines visible after applying code folds.
fn visible_buffer_lines(tab: &OpenTab) -> Vec<usize> {
    let total = tab.doc.buffer.line_count().max(1);
    if !tab.doc.folds.has_collapsed() {
        return (0..total).collect();
    }
    let mut out = Vec::with_capacity(total);
    for l in 0..total {
        if !tab.doc.folds.is_line_hidden(l) {
            out.push(l);
        }
    }
    if out.is_empty() {
        out.push(0);
    }
    out
}

fn buffer_line_to_vis_row(vis: &[usize], line0: usize) -> usize {
    match vis.binary_search(&line0) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1).min(vis.len().saturating_sub(1)),
    }
}

impl EditorView {
    pub fn new(wb: &WorkbenchState) -> Self {
        let canvas = gtk::DrawingArea::new();
        canvas.set_can_focus(true);
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        add_class(&canvas, "glc-editor");
        canvas.add_events(
            gdk::EventMask::KEY_PRESS_MASK
                | gdk::EventMask::KEY_RELEASE_MASK
                | gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::BUTTON1_MOTION_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::ENTER_NOTIFY_MASK
                | gdk::EventMask::LEAVE_NOTIFY_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::FOCUS_CHANGE_MASK,
        );

        let adj = gtk::Adjustment::new(0.0, 0.0, 1.0, 1.0, 10.0, 1.0);
        let vscroll = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&adj));
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        add_class(&root, "glc-editor");
        root.pack_start(&canvas, true, true, 0);
        root.pack_start(&vscroll, false, false, 0);

        // Secondary split pane (hidden on startup; shown on Split Right / Split Down)
        let split_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let split_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        add_class(&split_hdr, "glc-split-header");
        split_hdr.set_size_request(-1, 30);
        let split_tab_combo = gtk::ComboBoxText::new();
        split_tab_combo.set_hexpand(true);
        split_tab_combo.set_valign(gtk::Align::Center);
        split_tab_combo.set_can_focus(false);
        for cell in split_tab_combo.cells() {
            if let Ok(text) = cell.downcast::<gtk::CellRendererText>() {
                text.set_property("ellipsize", pango::EllipsizeMode::Middle);
            }
        }
        let split_orient_btn = gtk::Button::with_label("⬌/⬍");
        add_class(&split_orient_btn, "glc-tiny");
        split_orient_btn.set_relief(gtk::ReliefStyle::None);
        split_orient_btn.set_can_focus(false);
        let split_swap_btn = gtk::Button::with_label("⇄");
        add_class(&split_swap_btn, "glc-tiny");
        split_swap_btn.set_relief(gtk::ReliefStyle::None);
        split_swap_btn.set_can_focus(false);
        let split_close_btn = gtk::Button::with_label("✕");
        add_class(&split_close_btn, "glc-tiny");
        split_close_btn.set_relief(gtk::ReliefStyle::None);
        split_close_btn.set_can_focus(false);
        split_hdr.pack_start(&split_tab_combo, true, true, 0);
        split_hdr.pack_end(&split_close_btn, false, false, 0);
        split_hdr.pack_end(&split_orient_btn, false, false, 0);
        split_hdr.pack_end(&split_swap_btn, false, false, 0);

        let split_canvas = gtk::DrawingArea::new();
        split_canvas.set_can_focus(true);
        split_canvas.set_hexpand(true);
        split_canvas.set_vexpand(true);
        add_class(&split_canvas, "glc-editor");
        split_canvas.add_events(
            gdk::EventMask::KEY_PRESS_MASK
                | gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::BUTTON1_MOTION_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::LEAVE_NOTIFY_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::FOCUS_CHANGE_MASK,
        );
        let split_adj = gtk::Adjustment::new(0.0, 0.0, 1.0, 1.0, 10.0, 1.0);
        let split_vscroll = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&split_adj));
        let split_body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        add_class(&split_body, "glc-editor");
        split_body.pack_start(&split_canvas, true, true, 0);
        split_body.pack_start(&split_vscroll, false, false, 0);
        split_box.pack_start(&split_hdr, false, false, 0);
        split_box.pack_start(&split_body, true, true, 0);

        let view = Self {
            root,
            canvas,
            im: gtk::IMMulticontext::new(),
            adj,
            metrics: Cell::new(Metrics {
                char_w: 8.0,
                digit_w: 8.0,
                line_h: 20.0,
                text_dy: 2.0,
            }),
            font: RefCell::new(pango::FontDescription::new()),
            ui_font: RefCell::new(pango::FontDescription::new()),
            visible_rows: Cell::new(30),
            scroll_x: Cell::new(0.0),
            scroll_accum: Cell::new(0.0),
            caret_on: Cell::new(true),
            drag_anchor: Cell::new(None),
            minimap_drag: Cell::new(false),
            syncing: Cell::new(false),
            hover_gutter_line: Cell::new(None),
            hover_diff_hunk: Cell::new(None),
            active_diff_hunk: Cell::new(None),
            pointer_zone: Cell::new(None),
            ctrl_hover_span: Cell::new(None),
            hover_gen: Cell::new(0),
            lsp_sync_gen: Cell::new(0),
            sticky_lines: RefCell::new(Vec::new()),
            painted_rows: RefCell::new(None),
            split_painted_rows: RefCell::new(None),
            sticky_cache: RefCell::new(None),
            occur_cache: RefCell::new(None),
            traffic_rect: Cell::new((0.0, 0.0, 0.0, 0.0)),
            split_box,
            split_hdr,
            split_tab_combo,
            split_orient_btn,
            split_swap_btn,
            split_close_btn,
            split_canvas,
            split_adj,
            split_visible_rows: Cell::new(30),
            split_scroll_line: Cell::new(0),
            split_scroll_x: Cell::new(0.0),
            split_scroll_accum: Cell::new(0.0),
            split_syncing: Cell::new(false),
            split_drag_anchor: Cell::new(None),
            split_minimap_drag: Cell::new(false),
            split_hover_gutter_line: Cell::new(None),
            split_hover_diff_hunk: Cell::new(None),
            split_pointer_zone: Cell::new(None),
            split_sticky_lines: RefCell::new(Vec::new()),
            split_sticky_cache: RefCell::new(None),
            split_traffic_rect: Cell::new((0.0, 0.0, 0.0, 0.0)),
            split_tabs_sig: RefCell::new(String::new()),
            editing_split: Cell::new(false),
            primary_tab: RefCell::new(None),
        };
        view.update_font(wb);
        view
    }

    /// Recomputes font description and cell metrics from editor settings and the font zoom.
    pub fn update_font(&self, wb: &WorkbenchState) {
        let es = &wb.settings.editor;
        let ctx = self.canvas.pango_context();
        let desc = editor_font(&editor_families(&ctx, es), wb.editor_font_size() as f64);
        self.metrics.set(measure_font(&ctx, &desc, es));
        // Rows laid out with the old font are stale.
        self.painted_rows.replace(None);
        self.split_painted_rows.replace(None);
        *self.font.borrow_mut() = desc;

        let mut ui =
            pango::FontDescription::from_string("Inter, Ubuntu, Cantarell, Noto Sans, sans-serif");
        ui.set_absolute_size(12.0 * pango::SCALE as f64);
        *self.ui_font.borrow_mut() = ui;
    }

    pub fn reset_horizontal_scroll(&self) {
        self.scroll_x.set(0.0);
    }

    pub fn reset_split_horizontal_scroll(&self) {
        self.split_scroll_x.set(0.0);
    }

    /// Starts a new hover generation: dwell and hide timers started for an older one do nothing.
    pub(crate) fn next_hover_gen(&self) -> u64 {
        let gen = self.hover_gen.get().wrapping_add(1);
        self.hover_gen.set(gen);
        gen
    }

    pub fn wake_caret(&self) {
        self.caret_on.set(true);
    }

    pub fn visible_rows(&self) -> usize {
        self.visible_rows.get().max(1)
    }

    pub fn split_visible_rows(&self) -> usize {
        self.split_visible_rows.get().max(1)
    }

    fn geo(&self, wb: &WorkbenchState, tab: Option<&OpenTab>, width: f64, _height: f64) -> Geo {
        let m = self.metrics.get();
        let total = tab.map(|t| t.doc.buffer.line_count()).unwrap_or(1);
        let digits = total.to_string().len().max(3) as f64;
        let num_left = 10.0;
        let num_right = num_left + digits * m.digit_w;
        let icon_x = num_right + 6.0;
        let fold_x = icon_x + 19.0;
        let diff_x = fold_x + 14.0;
        let gutter_w = diff_x + 3.0 + 5.0;
        let stripe_x = (width - STRIPE_W).max(gutter_w + 40.0);
        let minimap_x = if wb.settings.editor.minimap && width > 360.0 {
            Some((stripe_x - MINIMAP_W).max(gutter_w + 40.0))
        } else {
            None
        };
        Geo {
            num_left,
            num_right,
            icon_x,
            fold_x,
            diff_x,
            gutter_w,
            text_x: gutter_w + 8.0,
            text_right: minimap_x.unwrap_or(stripe_x),
            minimap_x,
            stripe_x,
        }
    }

    fn text_layout(&self, text: &str, color: Rgb) -> pango::Layout {
        let layout = self.canvas.create_pango_layout(Some(text));
        layout.set_font_description(Some(&self.font.borrow()));
        let attrs = pango::AttrList::new();
        let (r, g, b) = color.to_pango();
        attrs.insert(pango::AttrColor::new_foreground(r, g, b));
        layout.set_attributes(Some(&attrs));
        layout
    }

    fn small_ui_layout(&self, text: &str, color: Rgb, bold: bool) -> pango::Layout {
        let layout = self.canvas.create_pango_layout(Some(text));
        let mut f = self.ui_font.borrow().clone();
        f.set_absolute_size(11.0 * pango::SCALE as f64);
        if bold {
            f.set_weight(pango::Weight::Bold);
        }
        layout.set_font_description(Some(&f));
        let attrs = pango::AttrList::new();
        let (r, g, b) = color.to_pango();
        attrs.insert(pango::AttrColor::new_foreground(r, g, b));
        layout.set_attributes(Some(&attrs));
        layout
    }

    /// The width that lines wrap at in `canvas` with soft wrap (`editor.word_wrap`) on.
    fn wrap_width(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        canvas: &gtk::DrawingArea,
    ) -> Option<f64> {
        if !wb.settings.editor.word_wrap {
            return None;
        }
        let alloc = canvas.allocation();
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let m = self.metrics.get();
        // A cell is kept free for the caret at the end of a row.
        Some((g.text_right - g.text_x - m.char_w).max(m.char_w * 8.0))
    }

    /// The layout of buffer line `line0`. With `wrap`, it breaks into rows of at most that
    /// width; [`render_rows`] draws them one editor line apart.
    fn line_layout(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        line0: usize,
        wrap: Option<f64>,
    ) -> (pango::Layout, String) {
        let raw = tab.doc.buffer.line(line0);
        let text = raw.trim_end_matches(['\r', '\n']).to_string();
        let layout = self.canvas.create_pango_layout(Some(&text));
        layout.set_font_description(Some(&self.font.borrow()));
        let m = self.metrics.get();
        let (tab_size, _) = wb.settings.editor.indent_for(tab.doc.language.id());
        set_tab_stops(&layout, m.char_w, tab_size);

        let attrs = font_attrs(&wb.settings.editor);
        let (r, g, b) = Rgb::hex(&wb.theme.ui.text_primary).to_pango();
        attrs.insert(pango::AttrColor::new_foreground(r, g, b));
        for sp in tab.doc.highlight_line(line0) {
            let s = sp.start.min(text.len());
            let e = sp.end.min(text.len());
            if e <= s || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
                continue;
            }
            let (r, g, b) = Rgb::hex(token_color_hex(&wb.theme, sp.kind)).to_pango();
            let mut color = pango::AttrColor::new_foreground(r, g, b);
            color.set_start_index(s as u32);
            color.set_end_index(e as u32);
            attrs.insert(color);
            if sp.kind == TokenKind::Comment {
                let mut italic = pango::AttrInt::new_style(pango::Style::Italic);
                italic.set_start_index(s as u32);
                italic.set_end_index(e as u32);
                attrs.insert(italic);
            }
        }
        layout.set_attributes(Some(&attrs));
        if let Some(width) = wrap {
            let scale = pango::SCALE as f64;
            layout.set_width((width * scale) as i32);
            layout.set_wrap(pango::WrapMode::WordChar);
            // Rows a full line apart: `render_rows` clips each to its band, and no part of a
            // neighbour may reach into it.
            layout.set_spacing((m.line_h * scale) as i32);
        }
        (layout, text)
    }

    fn x_of(layout: &pango::Layout, byte_in_line: usize) -> f64 {
        layout.index_to_pos(byte_in_line as i32).x() as f64 / pango::SCALE as f64
    }

    /// Canvas of the pane being edited: the split pane's inside [`run_in_split`], otherwise
    /// the primary one.
    /// Index of the primary pane's tab, also while [`run_in_split`] lends the active one.
    pub fn primary_tab_index(&self, wb: &WorkbenchState) -> usize {
        self.primary_tab
            .borrow()
            .as_ref()
            .and_then(|path| wb.open_tabs.iter().position(|t| &t.rel_path == path))
            .unwrap_or(wb.active_tab)
    }

    /// The tabs the panes show: the primary pane's and, when split, the split pane's.
    pub fn shown_tabs(&self, wb: &WorkbenchState) -> Vec<usize> {
        let mut shown = vec![self.primary_tab_index(wb)];
        if self.split_box.is_visible() {
            shown.extend(wb.secondary_tab);
        }
        shown
    }

    pub fn pane_canvas(&self) -> &gtk::DrawingArea {
        if self.editing_split.get() {
            &self.split_canvas
        } else {
            &self.canvas
        }
    }

    /// Returns the pixel rectangle of the primary caret inside [`Self::pane_canvas`] (used to
    /// anchor Code Sense popups).
    pub fn caret_rect(&self, wb: &WorkbenchState) -> Option<gdk::Rectangle> {
        let tab = wb.active_tab()?;
        let (scroll_line, scroll_x) = if self.editing_split.get() {
            (self.split_scroll_line.get(), self.split_scroll_x.get())
        } else {
            (tab.scroll_line, self.scroll_x.get())
        };
        let m = self.metrics.get();
        let alloc = self.pane_canvas().allocation();
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let head = tab.doc.cursors.primary().head;
        let line0 = tab.doc.buffer.byte_to_line(head);
        let canvas = self.pane_canvas();
        let line_start = tab.doc.buffer.line_to_byte(line0);
        let (layout, _) = self.line_layout(wb, tab, line0, self.wrap_width(wb, tab, canvas));
        let col = head.saturating_sub(line_start).min(layout.text().len());
        let (row, caret_x) = row_x(&layout, col);
        let scroll_x = if wb.settings.editor.word_wrap {
            0.0
        } else {
            scroll_x
        };
        // The caret's line from the top of the pane: off screen it is clamped to an edge.
        let vis = visible_buffer_lines(tab);
        let above = buffer_line_to_vis_row(&vis, line0) < buffer_line_to_vis_row(&vis, scroll_line);
        let top = if above {
            0.0
        } else {
            self.line_top(wb, (tab, &vis), canvas, scroll_line, line0)
                .unwrap_or(alloc.height() as f64)
        };
        let y =
            (top + row as f64 * m.line_h).clamp(0.0, (alloc.height() as f64 - m.line_h).max(0.0));
        let x = (g.text_x - scroll_x + caret_x)
            .clamp(g.text_x, (alloc.width() as f64 - 16.0).max(g.text_x));
        Some(gdk::Rectangle::new(x as i32, y as i32, 2, m.line_h as i32))
    }

    fn cached_occurrences(&self, wb: &WorkbenchState, tab: &OpenTab) -> Vec<(usize, usize)> {
        let key: OccurKey = (
            tab.rel_path.clone(),
            tab.doc.cursors.primary().head,
            tab.doc.buffer.len_bytes(),
            tab.doc.content_version(),
        );
        if let Some((ref k, ref occs)) = *self.occur_cache.borrow() {
            if *k == key {
                return occs.clone();
            }
        }
        let occs = code_sense::occurrences_in_active_file(wb);
        *self.occur_cache.borrow_mut() = Some((key, occs.clone()));
        occs
    }

    // ------------------------------------------------------------------------------------
    // Unified Editor Pane Rendering (shared by primary and secondary split panes)
    // ------------------------------------------------------------------------------------

    fn draw(&self, app: &App, cr: &cairo::Context) {
        let wb = app.state.borrow();
        let alloc = self.canvas.allocation();
        let (width, height) = (alloc.width() as f64, alloc.height() as f64);
        let ui = &wb.theme.ui;
        let m = self.metrics.get();
        self.visible_rows
            .set(((height / m.line_h).floor() as usize).max(1));

        Rgb::hex(&ui.editor_bg).set(cr);
        let _ = cr.paint();

        let Some(tab) = wb.open_tabs.get(self.primary_tab_index(&wb)) else {
            self.traffic_rect.set((0.0, 0.0, 0.0, 0.0));
            self.sticky_lines.borrow_mut().clear();
            self.draw_empty_state(&wb, cr, width, height);
            return;
        };
        self.draw_pane(
            &wb,
            tab,
            &self.canvas,
            cr,
            tab.scroll_line,
            self.scroll_x.get(),
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pane(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        canvas: &gtk::DrawingArea,
        cr: &cairo::Context,
        scroll_line: usize,
        scroll_x: f64,
        is_primary: bool,
    ) {
        let alloc = canvas.allocation();
        let (width, height) = (alloc.width() as f64, alloc.height() as f64);
        let ui = &wb.theme.ui;
        let m = self.metrics.get();
        let vis_rows = ((height / m.line_h).floor() as usize).max(1);
        if is_primary {
            self.visible_rows.set(vis_rows);
        } else {
            self.split_visible_rows.set(vis_rows);
        }

        let g = self.geo(wb, Some(tab), width, height);
        let sc = canvas.style_context();
        // Soft wrap fits every row in the pane.
        let scroll_x = if wb.settings.editor.word_wrap {
            0.0
        } else {
            scroll_x
        };

        let fg = Rgb::hex(&ui.text_primary);
        let muted = Rgb::hex(&ui.text_muted);
        let editor_bg = Rgb::hex(&ui.editor_bg);
        let gutter_bg = Rgb::hex(&ui.gutter_bg);
        let border = Rgb::hex(&ui.border);
        let accent = Rgb::hex(&ui.accent);
        let selection = Rgb::hex(&ui.selection_bg);
        let active_line = Rgb::hex(&ui.active_line_bg);
        let error = Rgb::hex(&ui.error);
        let warning = Rgb::hex(&ui.warning);
        let success = Rgb::hex(&ui.success);
        let info = Rgb::hex(&ui.info);
        let has_focus = canvas.has_focus();

        let total = tab.doc.buffer.line_count().max(1);
        let vis = visible_buffer_lines(tab);
        let start_vis = buffer_line_to_vis_row(&vis, scroll_line.min(total - 1));
        let rows = (height / m.line_h).ceil() as usize + 1;
        let end_vis = (start_vis + rows).min(vis.len());
        let visible_slice = &vis[start_vis..end_vis];

        let primary = tab.doc.cursors.primary();
        let cur_line = tab.doc.buffer.byte_to_line(primary.head);
        let selections: Vec<Selection> = tab.doc.cursors.selections().to_vec();
        let base_x = g.text_x - scroll_x;
        let tab_size = wb
            .settings
            .editor
            .indent_for(tab.doc.language.id())
            .0
            .max(1);
        let same_as_active = wb
            .active_tab()
            .is_some_and(|active| active.rel_path == tab.rel_path);

        // Collect all diagnostics for this file (both workspace diagnostics and live LSP diagnostics).
        let mut file_diags: Vec<(usize, usize, usize, DiagnosticSeverity)> = Vec::new();
        for d in wb
            .diagnostics
            .iter()
            .filter(|d| d.rel_path == tab.rel_path && d.line > 0)
        {
            let l0 = d.line as usize - 1;
            let c0 = d.column.saturating_sub(1) as usize;
            file_diags.push((l0, c0, 0, d.severity));
        }
        for d in &tab.doc.diagnostics {
            let sev = match d.severity {
                glcode_editor::DiagnosticSeverity::Error => DiagnosticSeverity::Error,
                glcode_editor::DiagnosticSeverity::Warning => DiagnosticSeverity::Warning,
                glcode_editor::DiagnosticSeverity::Info => DiagnosticSeverity::Info,
                glcode_editor::DiagnosticSeverity::Hint => DiagnosticSeverity::Hint,
            };
            file_diags.push((d.start_line, d.start_col, d.end_col, sev));
        }
        let err_count = file_diags
            .iter()
            .filter(|(_, _, _, s)| *s == DiagnosticSeverity::Error)
            .count();
        let warn_count = file_diags
            .iter()
            .filter(|(_, _, _, s)| *s == DiagnosticSeverity::Warning)
            .count();

        // Matching brackets & live occurrences
        // Search a window around the caret instead of copying the whole buffer every frame.
        let bracket_pair = if !tab.doc.is_large_file() {
            const WINDOW: usize = 64 * 1024;
            let len = tab.doc.buffer.len_bytes();
            let start = tab
                .doc
                .buffer
                .snap_to_char_boundary(primary.head.saturating_sub(WINDOW));
            let end = tab
                .doc
                .buffer
                .snap_to_char_boundary((primary.head + WINDOW).min(len));
            let window = tab.doc.buffer.slice(start..end);
            find_matching_bracket(&window, primary.head - start)
                .map(|(a, b)| (a + start, b + start))
        } else {
            None
        };
        let occurrences = if same_as_active {
            self.cached_occurrences(wb, tab)
        } else {
            Vec::new()
        };
        let ctrl_link = if is_primary {
            self.ctrl_hover_span.get()
        } else {
            None
        };

        // Gutter background
        gutter_bg.set(cr);
        cr.rectangle(0.0, 0.0, g.gutter_w, height);
        let _ = cr.fill();

        // ---- Text pass (clipped to text area) ----
        let _ = cr.save();
        cr.rectangle(
            g.gutter_w,
            0.0,
            (g.text_right - g.gutter_w).max(0.0),
            height,
        );
        cr.clip();

        let active_hunk_range = self.active_diff_hunk.get().and_then(|(t_idx, h_idx)| {
            let matches_tab = wb
                .open_tabs
                .get(t_idx)
                .is_some_and(|t| t.rel_path == tab.rel_path);
            if matches_tab {
                tab.gutter_diff.get(h_idx).cloned()
            } else {
                None
            }
        });

        // The right margin: under the text, over the line backgrounds, down to the bottom.
        let right_margin = wb.settings.editor.right_margin;
        let margin_x = Some((base_x + right_margin as f64 * m.char_w).floor())
            .filter(|x| right_margin > 0 && *x > g.gutter_w && *x < g.text_right);
        let draw_margin = |y: f64, h: f64| {
            if let Some(x) = margin_x {
                border.set(cr);
                cr.rectangle(x, y, 1.0, h);
                let _ = cr.fill();
            }
        };

        let show_whitespace = wb.settings.editor.show_whitespace.as_str();
        let caret_shape = wb.settings.editor.caret_shape.as_str();
        let caret_visible = self.caret_on.get() || !wb.settings.editor.caret_blink || !has_focus;

        let mut prev_indent_cols = 0usize;
        // With soft wrap a buffer line takes `rows` rows; `painted` keeps where each line went
        // for the gutter.
        let wrap = self.wrap_width(wb, tab, canvas);
        let mut painted: Vec<(usize, f64, f64)> = Vec::new();
        let mut next_y = 0.0;
        for &line0 in visible_slice {
            let y = next_y;
            if y >= height {
                break;
            }
            let (layout, text) = self.line_layout(wb, tab, line0, wrap);
            let rows = if wrap.is_some() {
                layout.line_count().max(1)
            } else {
                1
            };
            let line_px = f64::from(rows) * m.line_h;
            next_y += line_px;
            painted.push((line0, y, line_px));
            let line_start = tab.doc.buffer.line_to_byte(line0);
            let line_end = line_start + text.len();
            // The top of the row that byte `i` of the line is in, and its x.
            let at = |i: usize| {
                let (row, x) = row_x(&layout, i);
                (y + row as f64 * m.line_h, base_x + x)
            };
            // The rows that bytes `a..b` cover: `(top, x1, x2)`.
            let spans = |a: usize, b: usize| {
                row_spans(&layout, a, b)
                    .into_iter()
                    .map(|(row, x1, x2)| (y + row as f64 * m.line_h, base_x + x1, base_x + x2))
                    .collect::<Vec<_>>()
            };

            if line0 == cur_line && primary.is_empty() {
                active_line.set(cr);
                cr.rectangle(g.gutter_w, y, (g.text_right - g.gutter_w).max(0.0), line_px);
                let _ = cr.fill();
            }

            // Highlight lines of the actively inspected VCS gutter hunk while its popover is open!
            if let Some(ref ah) = active_hunk_range {
                let ln1 = line0 as u32 + 1;
                let hit = if ah.kind == GutterChangeKind::Deleted {
                    ln1 == ah.start_line
                } else {
                    ln1 >= ah.start_line && ln1 <= ah.end_line
                };
                if hit {
                    let hcol = match ah.kind {
                        GutterChangeKind::Added => Rgb::hex(&ui.git_added),
                        GutterChangeKind::Modified => Rgb::hex(&ui.git_modified),
                        GutterChangeKind::Deleted => Rgb::hex(&ui.git_deleted),
                    };
                    hcol.set_alpha(cr, 0.14);
                    cr.rectangle(g.gutter_w, y, (g.text_right - g.gutter_w).max(0.0), line_px);
                    let _ = cr.fill();
                }
            }

            // Symbol occurrence highlights (soft accent tint)
            for &(os, oe) in &occurrences {
                if oe <= line_start || os >= line_end {
                    continue;
                }
                let a = os.max(line_start) - line_start;
                let b = oe.min(line_end) - line_start;
                accent.set_alpha(cr, 0.14);
                for (y, x1, x2) in spans(a, b) {
                    cr.rectangle(x1, y + 1.0, (x2 - x1).max(2.0), m.line_h - 2.0);
                }
                let _ = cr.fill();
            }

            // In-File Find matches (amber boxes; active selection gets crisp border), in the
            // pane whose file was searched.
            {
                for fm in wb.in_file_matches_for(tab) {
                    if fm.end <= line_start || fm.start >= line_end {
                        continue;
                    }
                    let a = fm.start.max(line_start) - line_start;
                    let b = fm.end.min(line_end) - line_start;
                    let is_active = fm.start == primary.start() && fm.end == primary.end();
                    for (y, x1, x2) in spans(a, b) {
                        warning.set_alpha(cr, if is_active { 0.38 } else { 0.20 });
                        cr.rectangle(x1, y + 1.0, (x2 - x1).max(2.0), m.line_h - 2.0);
                        let _ = cr.fill();
                        if is_active {
                            warning.set(cr);
                            cr.set_line_width(1.2);
                            let w = (x2 - x1).max(2.0) - 1.0;
                            cr.rectangle(x1 + 0.5, y + 1.5, w, m.line_h - 3.0);
                            let _ = cr.stroke();
                        }
                    }
                }
            }

            // Matching bracket highlight boxes
            if let Some((b1, b2)) = bracket_pair {
                for bpos in [b1, b2] {
                    if bpos >= line_start && bpos < line_end {
                        let rel = bpos - line_start;
                        let Some(&(y, x1, x2)) = spans(rel, (rel + 1).min(text.len())).first()
                        else {
                            continue;
                        };
                        accent.set_alpha(cr, 0.22);
                        cr.rectangle(x1, y + 1.0, (x2 - x1).max(m.char_w), m.line_h - 2.0);
                        let _ = cr.fill();
                        accent.set_alpha(cr, 0.65);
                        cr.set_line_width(1.0);
                        cr.rectangle(
                            x1 + 0.5,
                            y + 1.5,
                            (x2 - x1).max(m.char_w) - 1.0,
                            m.line_h - 3.0,
                        );
                        let _ = cr.stroke();
                    }
                }
            }

            // Selections
            for sel in selections.iter().filter(|s| !s.is_empty()) {
                let (s, e) = (sel.start(), sel.end());
                if e < line_start || s > line_end || (e == line_start && s < line_start) {
                    continue;
                }
                let a = s.max(line_start) - line_start;
                let b = e.min(line_end) - line_start;
                let mut rows = spans(a, b);
                if e > line_end {
                    // The selection goes on past the line break.
                    let (row_y, x) = at(text.len());
                    match rows.last_mut() {
                        Some(last) if last.0 == row_y => last.2 += m.char_w * 0.6,
                        _ => rows.push((row_y, x, x + m.char_w * 0.6)),
                    }
                }
                if has_focus {
                    selection.set(cr);
                } else {
                    selection.set_alpha(cr, 0.6);
                }
                for (y, x1, x2) in rows {
                    cr.rectangle(x1, y, (x2 - x1).max(1.0), m.line_h);
                }
                let _ = cr.fill();
            }

            // Indent guides
            if wb.settings.editor.indent_guides {
                let trimmed = text.trim_start();
                let indent_cols = if trimmed.is_empty() {
                    prev_indent_cols
                } else {
                    let mut cols = 0usize;
                    for ch in text.chars() {
                        match ch {
                            ' ' => cols += 1,
                            '\t' => cols += tab_size - cols % tab_size,
                            _ => break,
                        }
                    }
                    cols
                };
                prev_indent_cols = indent_cols;
                let levels = indent_cols / tab_size;
                border.set_alpha(cr, 0.65);
                for lvl in 0..levels {
                    let x = (base_x + (lvl * tab_size) as f64 * m.char_w).floor() + 0.5;
                    if x > g.gutter_w {
                        cr.rectangle(x, y, 1.0, line_px);
                    }
                }
                let _ = cr.fill();
            }

            draw_margin(y, line_px);
            render_rows(&sc, cr, &layout, (base_x, y), m.text_dy, m.line_h);
            let whitespace_from = match show_whitespace {
                "all" => Some(0),
                "trailing" => Some(text.trim_end_matches([' ', '\t']).len()),
                _ => None,
            };
            if let Some(from) = whitespace_from {
                draw_whitespace(cr, &layout, &text, from, (base_x, y), m.line_h, muted);
            }

            // Ctrl+Hover link underline
            if let Some((ls, le)) = ctrl_link {
                if le > line_start && ls < line_end {
                    let a = ls.max(line_start) - line_start;
                    let b = le.min(line_end) - line_start;
                    accent.set(cr);
                    cr.set_line_width(1.2);
                    for (y, x1, x2) in spans(a, b) {
                        cr.move_to(x1, y + m.line_h - 3.0);
                        cr.line_to(x2, y + m.line_h - 3.0);
                    }
                    let _ = cr.stroke();
                }
            }

            // Folds, inlay hints and blame go after the end of the line's last row.
            let (end_y, end_x) = at(text.len());

            // Collapsed fold pill `[ ... N lines ]`
            if let Some(fr) = tab.doc.folds.fold_starting_at(line0) {
                if tab.doc.folds.is_folded(line0) {
                    let hidden_n = fr.end_line.saturating_sub(fr.start_line);
                    let pill_txt = format!(" … {hidden_n} lines ");
                    let px = end_x + 8.0;
                    let pl = self.small_ui_layout(&pill_txt, muted, false);
                    let (pw, ph) = pl.pixel_size();
                    border.set_alpha(cr, 0.85);
                    cr.rectangle(px, end_y + 2.0, pw as f64 + 6.0, m.line_h - 4.0);
                    let _ = cr.fill();
                    gtk::render_layout(
                        &sc,
                        cr,
                        px + 3.0,
                        end_y + ((m.line_h - ph as f64) / 2.0).floor(),
                        &pl,
                    );
                }
            }

            // Inlay hints on this line (drawn after line end or inline subtly)
            let mut end_extra_x = end_x + 10.0;
            if wb.settings.editor.inlay_hints {
                for h in tab
                    .doc
                    .inlay_hints
                    .iter()
                    .filter(|h| h.line == line0)
                    .take(4)
                {
                    let hl = self.small_ui_layout(&h.label, muted, false);
                    let (hw, hh) = hl.pixel_size();
                    muted.set_alpha(cr, 0.13);
                    cr.rectangle(end_extra_x, end_y + 2.0, hw as f64 + 8.0, m.line_h - 4.0);
                    let _ = cr.fill();
                    gtk::render_layout(
                        &sc,
                        cr,
                        end_extra_x + 4.0,
                        end_y + ((m.line_h - hh as f64) / 2.0).floor(),
                        &hl,
                    );
                    end_extra_x += hw as f64 + 14.0;
                }
            }

            // Inline Git Blame annotation (toggled via Editor → Git → Annotate with Git Blame)
            if wb.show_git_blame && !tab.blame.is_empty() {
                let ln1 = (line0 + 1) as u32;
                if let Ok(bi) = tab.blame.binary_search_by_key(&ln1, |b| b.line) {
                    let bl = &tab.blame[bi];
                    let summary: String = bl.summary.chars().take(48).collect();
                    let label = format!("  · {} ({}) — {}", bl.author, bl.commit_short, summary);
                    let bl_layout = self.small_ui_layout(&label, muted, false);
                    let (_, bh) = bl_layout.pixel_size();
                    gtk::render_layout(
                        &sc,
                        cr,
                        end_extra_x + 6.0,
                        end_y + ((m.line_h - bh as f64) / 2.0).floor(),
                        &bl_layout,
                    );
                }
            }

            // Inspection squiggles under exact range or trimmed line content
            for &(dl, sc0, ec0, sev) in file_diags.iter().filter(|(l, _, _, _)| *l == line0) {
                let _ = dl;
                let color = match sev {
                    DiagnosticSeverity::Error => error,
                    DiagnosticSeverity::Warning => warning,
                    _ => info,
                };
                let (a, b) = if ec0 > sc0 {
                    (char_col_to_byte(&text, sc0), char_col_to_byte(&text, ec0))
                } else {
                    (text.len() - text.trim_start().len(), text.trim_end().len())
                };
                let rows = spans(a, b);
                if rows.is_empty() {
                    // An empty range or line: a short squiggle where it starts.
                    let (y, x) = at(a);
                    draw_squiggle(cr, color, x, x + m.char_w * 2.0, y + m.line_h - 2.5);
                }
                for (y, x1, x2) in rows {
                    draw_squiggle(cr, color, x1, x2.max(x1 + m.char_w), y + m.line_h - 2.5);
                }
            }

            // Carets
            if caret_visible {
                for sel in &selections {
                    if sel.head < line_start || sel.head > line_end {
                        continue;
                    }
                    let col = sel.head - line_start;
                    // The character after the caret, its whole grapheme cluster (a combining
                    // mark, an emoji sequence); its width is negative in right-to-left text.
                    let pos = layout.index_to_pos(col as i32);
                    let scale = pango::SCALE as f64;
                    let x = (base_x + pos.x() as f64 / scale).floor();
                    // The top of the caret's row: with soft wrap it may be below the line's.
                    let line_y = y;
                    let y = y + row_x(&layout, col).0 as f64 * m.line_h;
                    if has_focus {
                        accent.set(cr);
                    } else {
                        muted.set_alpha(cr, 0.5);
                    }
                    // A block or an underline covers that character, or a cell at the end of
                    // the line.
                    let cell = || {
                        if pos.width() == 0 {
                            return (x, m.char_w.round());
                        }
                        let (a, b) = (pos.x(), pos.x() + pos.width());
                        let left = (base_x + a.min(b) as f64 / scale).floor();
                        let right = (base_x + a.max(b) as f64 / scale).floor();
                        (left, (right - left).max(2.0))
                    };
                    match caret_shape {
                        "block" if has_focus => {
                            let (x, w) = cell();
                            cr.rectangle(x, y, w, m.line_h);
                            let _ = cr.fill();
                            // The character under the block, in the background colour.
                            let inverse = layout.copy();
                            let attrs = layout
                                .attributes()
                                .and_then(|a| a.copy())
                                .unwrap_or_default();
                            let (r, g, b) = editor_bg.to_pango();
                            attrs.change(pango::AttrColor::new_foreground(r, g, b));
                            inverse.set_attributes(Some(&attrs));
                            let _ = cr.save();
                            cr.rectangle(x, y, w, m.line_h);
                            cr.clip();
                            render_rows(&sc, cr, &inverse, (base_x, line_y), m.text_dy, m.line_h);
                            let _ = cr.restore();
                        }
                        "block" => {
                            let (x, w) = cell();
                            cr.set_line_width(1.0);
                            cr.rectangle(x + 0.5, y + 0.5, w - 1.0, m.line_h - 1.0);
                            let _ = cr.stroke();
                        }
                        "underline" => {
                            let (x, w) = cell();
                            cr.rectangle(x, y + m.line_h - 3.0, w, 2.0);
                            let _ = cr.fill();
                        }
                        _ => {
                            cr.rectangle(x, y + 2.0, 2.0, m.line_h - 4.0);
                            let _ = cr.fill();
                        }
                    }
                }
            }
        }
        if let Some(width) = wrap {
            let key = self.rows_key(wb, tab, scroll_line, width);
            let cache = if is_primary {
                &self.painted_rows
            } else {
                &self.split_painted_rows
            };
            *cache.borrow_mut() = Some((key, painted.clone()));
        }
        let rows_end = next_y;
        if rows_end < height {
            draw_margin(rows_end, height - rows_end);
        }
        let _ = cr.restore();

        // ---- Gutter pass ----
        let markers: Vec<_> = wb
            .index
            .run_markers()
            .iter()
            .filter(|mk| mk.rel_path == tab.rel_path)
            .collect();
        let abs_path = wb.workspace_root.join(&tab.rel_path);
        let bp_lines: Vec<u32> = wb
            .breakpoints
            .all()
            .into_iter()
            .filter(|b| b.file.as_deref() == Some(abs_path.as_path()))
            .filter_map(|b| b.line)
            .collect();
        let hover_line = if is_primary {
            self.hover_gutter_line.get()
        } else {
            self.split_hover_gutter_line.get()
        };
        let bp_cx = (g.num_left + g.num_right) / 2.0 + m.digit_w * 0.3;

        // Markers sit on a line's first row; change bars run along all of its rows.
        for &(line0, y, line_px) in &painted {
            let line1 = line0 as u32 + 1;
            let has_bp = bp_lines.contains(&line1);
            let bm = wb.bookmark_at(&tab.rel_path, line1);

            if has_bp {
                error.set(cr);
                cr.arc(
                    bp_cx,
                    y + m.line_h / 2.0,
                    (m.line_h * 0.3).min(6.5),
                    0.0,
                    std::f64::consts::TAU,
                );
                let _ = cr.fill();
            } else {
                let color = if line0 == cur_line {
                    fg
                } else {
                    muted.mix(editor_bg, 0.2)
                };
                let num = self.text_layout(&line1.to_string(), color);
                let (lw, _) = num.pixel_size();
                gtk::render_layout(&sc, cr, g.num_right - lw as f64, y + m.text_dy, &num);
                if hover_line == Some(line0) {
                    error.set_alpha(cr, 0.32);
                    cr.arc(
                        bp_cx,
                        y + m.line_h / 2.0,
                        (m.line_h * 0.28).min(6.0),
                        0.0,
                        std::f64::consts::TAU,
                    );
                    let _ = cr.fill();
                }
            }

            // Icon column: Bookmark badge > Run marker > Caret-line Lightbulb
            if let Some(bm) = bm {
                if let Some(ch) = bm.mnemonic {
                    warning.set(cr);
                    cr.rectangle(g.icon_x + 1.0, y + 3.0, 14.0, (m.line_h - 6.0).max(12.0));
                    let _ = cr.fill();
                    let bl = self.small_ui_layout(&ch.to_string(), editor_bg, true);
                    let (bw, bh) = bl.pixel_size();
                    gtk::render_layout(
                        &sc,
                        cr,
                        g.icon_x + 8.0 - bw as f64 / 2.0,
                        y + (m.line_h - bh as f64) / 2.0,
                        &bl,
                    );
                } else {
                    // Clean-room bookmark ribbon
                    warning.set(cr);
                    let rx = g.icon_x + 3.0;
                    let ry = y + 3.0;
                    let rw = 9.0;
                    let rh = (m.line_h - 6.0).min(13.0);
                    cr.move_to(rx, ry);
                    cr.line_to(rx + rw, ry);
                    cr.line_to(rx + rw, ry + rh);
                    cr.line_to(rx + rw / 2.0, ry + rh - 3.0);
                    cr.line_to(rx, ry + rh);
                    cr.close_path();
                    let _ = cr.fill();
                }
            } else if markers.iter().any(|mk| mk.line == line1) {
                let cy = y + m.line_h / 2.0;
                let s = (m.line_h * 0.6).min(11.0);
                success.set(cr);
                cr.move_to(g.icon_x + 3.0, cy - s / 2.0);
                cr.line_to(g.icon_x + 3.0 + s * 0.86, cy);
                cr.line_to(g.icon_x + 3.0, cy + s / 2.0);
                cr.close_path();
                let _ = cr.fill();
            } else if line0 == cur_line && has_focus {
                // Clickable JetBrains Lightbulb (`Alt+Enter`)
                let has_diag_here = file_diags.iter().any(|(l, _, _, _)| *l == line0);
                let bulb_color = if has_diag_here { error } else { warning };
                draw_lightbulb(cr, bulb_color, g.icon_x + 8.0, y + m.line_h / 2.0);
            }

            // Fold chevron column (`▾` expanded / `▸` collapsed)
            if tab.doc.folds.fold_starting_at(line0).is_some() {
                let folded = tab.doc.folds.is_folded(line0);
                let cx = g.fold_x + 6.0;
                let cy = y + m.line_h / 2.0;
                if folded {
                    accent.set(cr);
                    cr.move_to(cx - 2.5, cy - 4.0);
                    cr.line_to(cx + 3.5, cy);
                    cr.line_to(cx - 2.5, cy + 4.0);
                    cr.close_path();
                    let _ = cr.fill();
                } else {
                    muted.set_alpha(cr, 0.75);
                    cr.set_line_width(1.3);
                    cr.move_to(cx - 3.5, cy - 1.8);
                    cr.line_to(cx, cy + 2.2);
                    cr.line_to(cx + 3.5, cy - 1.8);
                    let _ = cr.stroke();
                }
            }

            // VCS gutter diff bar (widens cleanly on hover / when actively inspected)
            let hover_hunk = if is_primary {
                self.hover_diff_hunk.get()
            } else {
                self.split_hover_diff_hunk.get()
            };
            let active_hunk_idx = self.active_diff_hunk.get().and_then(|(t_idx, h_idx)| {
                wb.open_tabs
                    .get(t_idx)
                    .is_some_and(|t| t.rel_path == tab.rel_path)
                    .then_some(h_idx)
            });
            for (h_idx, hunk) in tab.gutter_diff.iter().enumerate() {
                if line1 >= hunk.start_line && line1 <= hunk.end_line {
                    let color = match hunk.kind {
                        GutterChangeKind::Added => &ui.git_added,
                        GutterChangeKind::Modified => &ui.git_modified,
                        GutterChangeKind::Deleted => &ui.git_deleted,
                    };
                    let emphasized = hover_hunk == Some(h_idx) || active_hunk_idx == Some(h_idx);
                    Rgb::hex(color).set(cr);
                    if hunk.kind == GutterChangeKind::Deleted {
                        let extra = if emphasized { 1.5 } else { 0.0 };
                        cr.move_to(g.diff_x - 1.0 - extra, y + line_px - 4.0 - extra);
                        cr.line_to(g.diff_x + 4.5 + extra, y + line_px);
                        cr.line_to(g.diff_x - 1.0 - extra, y + line_px + 4.0 + extra);
                        cr.close_path();
                    } else {
                        let w = if emphasized { 5.0 } else { 3.0 };
                        let x = if emphasized { g.diff_x - 1.0 } else { g.diff_x };
                        cr.rectangle(x, y, w, line_px);
                    }
                    let _ = cr.fill();
                }
            }
        }

        // ---- Sticky scope headers ----
        let start_buf = visible_slice.first().copied().unwrap_or(0);
        let mut sticky = Vec::new();
        let sticky_cache_cell = if is_primary {
            &self.sticky_cache
        } else {
            &self.split_sticky_cache
        };
        if wb.settings.editor.sticky_scroll && start_buf > 0 && total <= STICKY_MAX_LINES {
            let key: StickyKey = (
                tab.rel_path.clone(),
                start_buf,
                tab.doc.buffer.len_bytes(),
                total,
                tab.doc.content_version(),
            );
            let cached = sticky_cache_cell
                .borrow()
                .as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, lines)| lines.clone());
            sticky = match cached {
                Some(lines) => lines,
                None => {
                    let lines: Vec<usize> = tab
                        .doc
                        .sticky_scroll(start_buf, 3)
                        .into_iter()
                        .map(|h| h.line)
                        .filter(|l| *l < start_buf)
                        .collect();
                    *sticky_cache_cell.borrow_mut() = Some((key, lines.clone()));
                    lines
                }
            };
        }
        if !sticky.is_empty() {
            let band_h = sticky.len() as f64 * m.line_h;
            editor_bg.mix(gutter_bg, 0.5).set(cr);
            cr.rectangle(0.0, 0.0, g.text_right, band_h);
            let _ = cr.fill();
            for (i, line0) in sticky.iter().enumerate() {
                let y = i as f64 * m.line_h;
                let num = self.text_layout(&(line0 + 1).to_string(), muted);
                let (lw, _) = num.pixel_size();
                gtk::render_layout(&sc, cr, g.num_right - lw as f64, y + m.text_dy, &num);
                let _ = cr.save();
                cr.rectangle(
                    g.gutter_w,
                    y,
                    (g.text_right - g.gutter_w).max(0.0),
                    m.line_h,
                );
                cr.clip();
                let (layout, _) = self.line_layout(wb, tab, *line0, None);
                gtk::render_layout(&sc, cr, base_x, y + m.text_dy, &layout);
                let _ = cr.restore();
            }
            border.set(cr);
            cr.rectangle(0.0, band_h, g.text_right, 1.0);
            let _ = cr.fill();
        }
        if is_primary {
            *self.sticky_lines.borrow_mut() = sticky;
        } else {
            *self.split_sticky_lines.borrow_mut() = sticky;
        }

        // ---- Minimap (rendered identically on BOTH primary and split panes when enabled) ----
        if let Some(mx) = g.minimap_x {
            editor_bg.mix(gutter_bg, 0.6).set(cr);
            cr.rectangle(mx, 0.0, MINIMAP_W, height);
            let _ = cr.fill();
            border.set_alpha(cr, 0.6);
            cr.rectangle(mx, 0.0, 1.0, height);
            let _ = cr.fill();

            let (mm_start, capacity) = minimap_window(total, start_buf, vis_rows, height);
            let last = (mm_start + capacity).min(total);

            // VCS diff highlights on the minimap (left colored margin bar + soft row tint)
            for hunk in &tab.gutter_diff {
                let hs0 = hunk.start_line.saturating_sub(1) as usize;
                let he0 = hunk.end_line.saturating_sub(1) as usize;
                if he0 < mm_start || hs0 >= last {
                    continue;
                }
                let cs = hs0.max(mm_start);
                let ce = he0.min(last.saturating_sub(1));
                let hy = 4.0 + (cs - mm_start) as f64 * MINIMAP_LINE_H;
                let hh = if hunk.kind == GutterChangeKind::Deleted {
                    3.0
                } else {
                    ((ce - cs + 1) as f64 * MINIMAP_LINE_H).max(3.0)
                };
                let col = match hunk.kind {
                    GutterChangeKind::Added => Rgb::hex(&ui.git_added),
                    GutterChangeKind::Modified => Rgb::hex(&ui.git_modified),
                    GutterChangeKind::Deleted => Rgb::hex(&ui.git_deleted),
                };
                col.set_alpha(cr, 0.16);
                cr.rectangle(mx + 1.0, hy, MINIMAP_W - 1.0, hh);
                let _ = cr.fill();
                col.set_alpha(cr, 0.92);
                cr.rectangle(mx + 1.5, hy, 3.5, hh);
                let _ = cr.fill();
            }

            let max_w = MINIMAP_W - 14.0;
            for (i, line0) in (mm_start..last).enumerate() {
                let y = 4.0 + i as f64 * MINIMAP_LINE_H;
                let raw = tab.doc.buffer.line(line0);
                let text = raw.trim_end_matches(['\r', '\n']);
                if text.trim().is_empty() {
                    continue;
                }
                let spans = tab.doc.highlight_line(line0);
                let mut col = 0usize;
                let mut run_start: Option<(usize, Rgb)> = None;
                let flush = |cr: &cairo::Context, from: usize, to: usize, color: Rgb| {
                    let x1 = mx + 7.0 + from as f64 * 0.85;
                    let x2 = (mx + 7.0 + to as f64 * 0.85).min(mx + 7.0 + max_w);
                    if x2 > x1 {
                        color.set_alpha(cr, 0.7);
                        cr.rectangle(x1, y, x2 - x1, MINIMAP_LINE_H - 0.6);
                        let _ = cr.fill();
                    }
                };
                for (byte, ch) in text.char_indices() {
                    if col > 110 {
                        break;
                    }
                    let w = if ch == '\t' {
                        tab_size - col % tab_size
                    } else {
                        1
                    };
                    if ch.is_whitespace() {
                        if let Some((from, color)) = run_start.take() {
                            flush(cr, from, col, color);
                        }
                    } else {
                        let color = spans
                            .iter()
                            .find(|s| byte >= s.start && byte < s.end)
                            .map(|s| Rgb::hex(token_color_hex(&wb.theme, s.kind)))
                            .unwrap_or(fg);
                        match run_start {
                            Some((_, c)) if c == color => {}
                            Some((from, c)) => {
                                flush(cr, from, col, c);
                                run_start = Some((col, color));
                            }
                            None => run_start = Some((col, color)),
                        }
                    }
                    col += w;
                }
                if let Some((from, color)) = run_start {
                    flush(cr, from, col, color);
                }
            }
            let vy = 4.0 + (start_buf.saturating_sub(mm_start)) as f64 * MINIMAP_LINE_H;
            let vh = (vis_rows as f64 * MINIMAP_LINE_H).max(12.0);
            let dragging_mm = if is_primary {
                self.minimap_drag.get()
            } else {
                self.split_minimap_drag.get()
            };
            fg.set_alpha(cr, if dragging_mm { 0.16 } else { 0.09 });
            cr.rectangle(mx + 1.0, vy, MINIMAP_W - 1.0, vh);
            let _ = cr.fill();
        }

        // ---- Right-edge JetBrains Inspection Stripe Bar ----
        let sx = g.stripe_x;
        gutter_bg.set(cr);
        cr.rectangle(sx, 0.0, STRIPE_W, height);
        let _ = cr.fill();
        border.set_alpha(cr, 0.5);
        cr.rectangle(sx, 0.0, 1.0, height);
        let _ = cr.fill();

        let denom = total.max(1) as f64;
        // Git diff change markers along the right overview stripe (always visible, clickable!)
        for hunk in &tab.gutter_diff {
            let hs0 = hunk.start_line.saturating_sub(1) as f64;
            let he0 = hunk.end_line.saturating_sub(1) as f64;
            let ty = ((hs0 / denom) * (height - 8.0)) + 4.0;
            let th = if hunk.kind == GutterChangeKind::Deleted {
                3.5
            } else {
                (((he0 - hs0 + 1.0) / denom) * (height - 8.0)).max(4.0)
            };
            let col = match hunk.kind {
                GutterChangeKind::Added => Rgb::hex(&ui.git_added),
                GutterChangeKind::Modified => Rgb::hex(&ui.git_modified),
                GutterChangeKind::Deleted => Rgb::hex(&ui.git_deleted),
            };
            col.set_alpha(cr, 0.9);
            cr.rectangle(sx + 1.5, ty, 4.5, th);
            let _ = cr.fill();
        }
        // Bookmarks ticks
        for bm in wb.bookmarks.iter().filter(|b| b.rel_path == tab.rel_path) {
            let ty = ((bm.line.saturating_sub(1) as f64 / denom) * (height - 8.0)) + 4.0;
            warning.set(cr);
            cr.rectangle(sx + 2.0, ty, STRIPE_W - 4.0, 3.0);
            let _ = cr.fill();
        }
        // In-file find match ticks
        {
            for fm in wb.in_file_matches_for(tab).iter().take(200) {
                let l0 = tab.doc.buffer.byte_to_line(fm.start);
                let ty = ((l0 as f64 / denom) * (height - 8.0)) + 4.0;
                warning.set_alpha(cr, 0.75);
                cr.rectangle(sx + 2.0, ty, STRIPE_W - 4.0, 2.0);
                let _ = cr.fill();
            }
        }
        // Occurrence ticks
        for &(os, _) in occurrences.iter().take(100) {
            let l0 = tab.doc.buffer.byte_to_line(os);
            let ty = ((l0 as f64 / denom) * (height - 8.0)) + 4.0;
            accent.set_alpha(cr, 0.6);
            cr.rectangle(sx + 3.0, ty, STRIPE_W - 6.0, 2.0);
            let _ = cr.fill();
        }
        // Diagnostics ticks (errors on top)
        for &(dl, _, _, sev) in &file_diags {
            let ty = ((dl as f64 / denom) * (height - 8.0)) + 4.0;
            let color = match sev {
                DiagnosticSeverity::Error => error,
                DiagnosticSeverity::Warning => warning,
                _ => info,
            };
            color.set(cr);
            cr.rectangle(sx + 2.0, ty, STRIPE_W - 3.0, 3.0);
            let _ = cr.fill();
        }

        // ---- Top-Right Inspection Traffic Light (`✓` or `✕ N  ⚠ M`, clickable → F2) ----
        let (tl_text, tl_color) = if err_count > 0 {
            (format!("✕ {err_count}  ⚠ {warn_count}"), error)
        } else if warn_count > 0 {
            (format!("⚠ {warn_count}"), warning)
        } else {
            ("✓".to_string(), success)
        };
        let tl_layout = self.small_ui_layout(&tl_text, tl_color, true);
        let (tw, th) = tl_layout.pixel_size();
        let pill_w = tw as f64 + 14.0;
        let pill_h = (th as f64 + 6.0).max(20.0);
        let pill_x = g.text_right - pill_w - 8.0;
        let pill_y = 6.0;
        let rect = if pill_x > g.gutter_w + 40.0 {
            gutter_bg.set_alpha(cr, 0.92);
            cr.rectangle(pill_x, pill_y, pill_w, pill_h);
            let _ = cr.fill();
            border.set(cr);
            cr.set_line_width(1.0);
            cr.rectangle(pill_x + 0.5, pill_y + 0.5, pill_w - 1.0, pill_h - 1.0);
            let _ = cr.stroke();
            gtk::render_layout(
                &sc,
                cr,
                pill_x + 7.0,
                pill_y + ((pill_h - th as f64) / 2.0).floor(),
                &tl_layout,
            );
            (pill_x, pill_y, pill_w, pill_h)
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        if is_primary {
            self.traffic_rect.set(rect);
        } else {
            self.split_traffic_rect.set(rect);
        }
    }

    pub fn split_scroll_line(&self) -> usize {
        self.split_scroll_line.get()
    }

    pub fn set_split_scroll_line(&self, line: usize) {
        self.split_scroll_line.set(line);
    }

    /// Synchronizes the secondary split pane header (open-tab picker, orientation toggle, focus ring).
    pub fn sync_split_chrome(&self, app: &App) {
        let (sig, tabs, sec_idx, orient, orient_tip, swap_tip, close_tip) = {
            let wb = app.state.borrow();
            let sec = wb
                .secondary_tab
                .filter(|&i| i < wb.open_tabs.len())
                .unwrap_or(wb.active_tab);
            let tabs: Vec<(String, bool)> = wb
                .open_tabs
                .iter()
                .map(|t| (t.rel_path.clone(), t.doc.dirty))
                .collect();
            let sig = format!(
                "{}|{}",
                sec,
                tabs.iter()
                    .map(|(p, d)| format!("{p}:{d}"))
                    .collect::<Vec<_>>()
                    .join(";")
            );
            let orient = wb.layout.editor_split;
            let orient_sc = match orient {
                SplitOrientation::Vertical => wb.keymap.shortcut_for("glcode.splitHorizontal"),
                _ => wb.keymap.shortcut_for("glcode.splitVertical"),
            };
            let orient_base = wb.l10n.t("ui-split-toggle-dir");
            let orient_tip = match orient_sc {
                Some(sc) => format!("{orient_base}  ({sc})"),
                None => orient_base,
            };
            let swap_tip = wb.l10n.t("ui-split-swap");
            let close_base = wb.l10n.t("action-unsplit");
            let close_tip = match wb.keymap.shortcut_for("glcode.unsplit") {
                Some(sc) => format!("{close_base}  ({sc})"),
                None => close_base,
            };
            (sig, tabs, sec, orient, orient_tip, swap_tip, close_tip)
        };

        if *self.split_tabs_sig.borrow() != sig {
            *self.split_tabs_sig.borrow_mut() = sig;
            self.split_syncing.set(true);
            self.split_tab_combo.remove_all();
            for (idx, (rel, dirty)) in tabs.iter().enumerate() {
                let label = if *dirty {
                    format!("{rel} ●")
                } else {
                    rel.clone()
                };
                self.split_tab_combo.append(Some(&idx.to_string()), &label);
            }
            if !tabs.is_empty() {
                let _ = self
                    .split_tab_combo
                    .set_active_id(Some(&sec_idx.to_string()));
            }
            self.split_syncing.set(false);
        }

        self.split_orient_btn.set_label(match orient {
            SplitOrientation::Vertical => "⬍",
            _ => "⬌",
        });
        self.split_orient_btn.set_tooltip_text(Some(&orient_tip));
        self.split_swap_btn.set_tooltip_text(Some(&swap_tip));
        self.split_close_btn.set_tooltip_text(Some(&close_tip));
        set_class(
            &app.chrome.breadcrumbs_wrap,
            "glc-split-focused",
            orient != SplitOrientation::Single && self.canvas.has_focus(),
        );
        set_class(
            &self.split_hdr,
            "glc-split-focused",
            self.split_canvas.has_focus(),
        );
    }

    fn sync_split_scrollbar(&self, wb: &WorkbenchState) {
        let rows = self.split_visible_rows() as f64;
        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let total = wb
            .open_tabs
            .get(sec_idx)
            .map(|t| t.doc.buffer.line_count().max(1) as f64)
            .unwrap_or(1.0);
        let value = self.split_scroll_line.get() as f64;
        let upper = (total - 1.0) + rows;
        if (self.split_adj.upper() - upper).abs() > 0.5
            || (self.split_adj.page_size() - rows).abs() > 0.5
            || (self.split_adj.value() - value).abs() > 0.5
        {
            self.split_syncing.set(true);
            self.split_adj
                .configure(value, 0.0, upper, 3.0, (rows - 2.0).max(1.0), rows);
            self.split_syncing.set(false);
        }
    }

    fn in_split_traffic_light(&self, x: f64, y: f64) -> bool {
        let (tx, ty, tw, th) = self.split_traffic_rect.get();
        tw > 0.0 && x >= tx && x <= tx + tw && y >= ty && y <= ty + th
    }

    fn split_zone_at(&self, wb: &WorkbenchState, x: f64, y: f64) -> PointerZone {
        if self.in_split_traffic_light(x, y) {
            return PointerZone::TrafficLight;
        }
        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let alloc = self.split_canvas.allocation();
        let g = self.geo(
            wb,
            wb.open_tabs.get(sec_idx),
            alloc.width() as f64,
            alloc.height() as f64,
        );
        if x >= g.stripe_x {
            PointerZone::Stripe
        } else if g.minimap_x.is_some_and(|mx| x >= mx && x < g.stripe_x) {
            PointerZone::Minimap
        } else if x < g.gutter_w {
            if x >= g.diff_x - 3.0 {
                if let (Some(tab), Some(line0)) = (
                    wb.open_tabs.get(sec_idx),
                    self.split_buffer_line_at_y(wb, y),
                ) {
                    if find_gutter_hunk_at(tab, line0 as u32 + 1).is_some() {
                        return PointerZone::GutterDiff;
                    }
                }
            }
            PointerZone::Gutter
        } else {
            PointerZone::Text
        }
    }

    fn rows_key(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        scroll_line: usize,
        wrap: f64,
    ) -> RowsKey {
        use std::hash::{Hash, Hasher};
        let line_h = self.metrics.get().line_h;
        let (path, version) = (tab.rel_path.clone(), tab.doc.content_version());
        let tab_size = wb.settings.editor.indent_for(tab.doc.language.id()).0;
        let mut folds = std::collections::hash_map::DefaultHasher::new();
        tab.doc
            .folds
            .collapsed_starts()
            .for_each(|l| l.hash(&mut folds));
        let (wrap, line_h) = (wrap.to_bits(), line_h.to_bits());
        (
            path,
            version,
            scroll_line,
            wrap,
            line_h,
            tab_size,
            folds.finish(),
        )
    }

    /// The lines `draw_pane` last put in `canvas`, if it drew this state with soft wrap.
    fn painted_rows(
        &self,
        wb: &WorkbenchState,
        (tab, canvas): (&OpenTab, &gtk::DrawingArea),
        scroll_line: usize,
        wrap: Option<f64>,
    ) -> Option<Vec<(usize, f64, f64)>> {
        let key = self.rows_key(wb, tab, scroll_line, wrap?);
        let cache = if canvas == &self.split_canvas {
            &self.split_painted_rows
        } else {
            &self.painted_rows
        };
        let cache = cache.borrow();
        cache
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, rows)| rows.clone())
    }

    /// The buffer line at `y` in `canvas` scrolled to `scroll_line`, and the y of its first row
    /// (lines take several rows with soft wrap). Above the first row it is the line before it;
    /// below the last, the last line.
    fn line_at_y(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        canvas: &gtk::DrawingArea,
        scroll_line: usize,
        y: f64,
    ) -> Option<(usize, f64)> {
        let m = self.metrics.get();
        let wrap = self.wrap_width(wb, tab, canvas);
        if y >= 0.0 {
            let painted = self.painted_rows(wb, (tab, canvas), scroll_line, wrap);
            if let Some(&(line0, top, _)) = painted
                .as_deref()
                .and_then(|rows| rows.iter().find(|&&(_, top, h)| y < top + h))
            {
                return Some((line0, top));
            }
        }
        let vis = visible_buffer_lines(tab);
        let start = buffer_line_to_vis_row(&vis, scroll_line);
        if y < 0.0 {
            let top = if start == 0 { 0.0 } else { -m.line_h };
            return vis.get(start.saturating_sub(1)).map(|&l| (l, top));
        }
        let mut top = 0.0;
        let mut last = None;
        for &line0 in vis.get(start..).unwrap_or_default() {
            let rows = match wrap {
                Some(_) => self.line_layout(wb, tab, line0, wrap).0.line_count().max(1),
                None => 1,
            };
            let bottom = top + f64::from(rows) * m.line_h;
            if y < bottom {
                return Some((line0, top));
            }
            last = Some((line0, top));
            top = bottom;
        }
        last
    }

    /// The folded line whose fold pill (past the end of its last row) is at `(x, y)`.
    fn folded_line_end_hit(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        canvas: &gtk::DrawingArea,
        scroll_line: usize,
        scroll_x: f64,
        (x, y): (f64, f64),
    ) -> Option<usize> {
        let (line0, top) = self.line_at_y(wb, tab, canvas, scroll_line, y)?;
        if !tab.doc.folds.is_folded(line0) {
            return None;
        }
        let alloc = canvas.allocation();
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let (layout, text) = self.line_layout(wb, tab, line0, self.wrap_width(wb, tab, canvas));
        let (row, end) = row_x(&layout, text.len());
        let m = self.metrics.get();
        let scroll_x = if wb.settings.editor.word_wrap {
            0.0
        } else {
            scroll_x
        };
        let on_last_row = y >= top + row as f64 * m.line_h;
        (on_last_row && x >= g.text_x - scroll_x + end + 4.0).then_some(line0)
    }

    /// The y of the first row of `line0` in `canvas` scrolled to `scroll_line`, if it is at or
    /// below the top and starts on screen.
    fn line_top(
        &self,
        wb: &WorkbenchState,
        (tab, vis): (&OpenTab, &[usize]),
        canvas: &gtk::DrawingArea,
        scroll_line: usize,
        line0: usize,
    ) -> Option<f64> {
        let m = self.metrics.get();
        let height = canvas.allocation().height() as f64;
        let start = buffer_line_to_vis_row(vis, scroll_line);
        let wrap = self.wrap_width(wb, tab, canvas);
        if let Some(rows) = self.painted_rows(wb, (tab, canvas), scroll_line, wrap) {
            if let Some(&(_, top, _)) = rows.iter().find(|&&(l, _, _)| l == line0) {
                return Some(top);
            }
        }
        let mut top = 0.0;
        for &line in vis.get(start..).unwrap_or_default() {
            if line == line0 {
                return Some(top);
            }
            if top >= height {
                return None;
            }
            let rows = match wrap {
                Some(_) => self.line_layout(wb, tab, line, wrap).0.line_count().max(1),
                None => 1,
            };
            top += f64::from(rows) * m.line_h;
        }
        None
    }

    /// The byte offset at `(x, y)` in `canvas` scrolled to `scroll_line` and `scroll_x`.
    fn offset_in(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        canvas: &gtk::DrawingArea,
        (scroll_line, scroll_x): (usize, f64),
        (x, y): (f64, f64),
    ) -> Option<usize> {
        let alloc = canvas.allocation();
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let (line0, top) = self.line_at_y(wb, tab, canvas, scroll_line, y)?;
        let wrap = self.wrap_width(wb, tab, canvas);
        let scroll_x = if wrap.is_some() { 0.0 } else { scroll_x };
        let (layout, text) = self.line_layout(wb, tab, line0, wrap);
        // The row on the editor's grid, as `render_rows` draws it.
        let rows = layout.line_count().max(1);
        let m = self.metrics.get();
        let row = (((y - top) / m.line_h).floor().max(0.0) as i32).min(rows - 1);
        let row_line = layout.line_readonly(row)?;
        let px = ((x - g.text_x + scroll_x).max(0.0) * pango::SCALE as f64) as i32;
        let byte = hit_byte(&layout, &row_line, row + 1 < rows, row_line.x_to_index(px));
        Some(tab.doc.buffer.line_to_byte(line0) + byte.min(text.len()))
    }

    fn split_buffer_line_at_y(&self, wb: &WorkbenchState, y: f64) -> Option<usize> {
        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let tab = wb.open_tabs.get(sec_idx)?;
        let scroll = self.split_scroll_line.get();
        self.line_at_y(wb, tab, &self.split_canvas, scroll, y)
            .map(|(line0, _)| line0)
    }

    fn split_offset_at(&self, wb: &WorkbenchState, x: f64, y: f64) -> Option<usize> {
        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let tab = wb.open_tabs.get(sec_idx)?;
        let scroll = (self.split_scroll_line.get(), self.split_scroll_x.get());
        self.offset_in(wb, tab, &self.split_canvas, scroll, (x, y))
    }

    fn split_minimap_scroll(&self, wb: &WorkbenchState, y: f64) {
        let alloc = self.split_canvas.allocation();
        let height = alloc.height() as f64;
        let visible = self.split_visible_rows();
        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let Some(tab) = wb.open_tabs.get(sec_idx) else {
            return;
        };
        let total = tab.doc.buffer.line_count().max(1);
        let (mm_start, _) = minimap_window(total, self.split_scroll_line.get(), visible, height);
        let line = mm_start as f64 + ((y - 4.0) / MINIMAP_LINE_H) - visible as f64 / 2.0;
        let max = total.saturating_sub(1);
        self.split_scroll_line
            .set((line.max(0.0) as usize).min(max));
    }

    fn set_split_pointer(&self, zone: PointerZone) {
        if self.split_pointer_zone.get() == Some(zone) {
            return;
        }
        self.split_pointer_zone.set(Some(zone));
        if let Some(win) = self.split_canvas.window() {
            let display = win.display();
            let name = match zone {
                PointerZone::Text => "text",
                PointerZone::Link
                | PointerZone::TrafficLight
                | PointerZone::GutterDiff
                | PointerZone::Stripe => "pointer",
                PointerZone::Gutter | PointerZone::Minimap => "default",
            };
            let cursor = gdk::Cursor::from_name(&display, name);
            win.set_cursor(cursor.as_ref());
        }
    }

    /// With soft wrap, Up and Down move the active tab's carets by one row, which may stay in
    /// the same buffer line, keeping their x. Returns false, moving nothing, with soft wrap off.
    pub(crate) fn move_by_row(&self, wb: &mut WorkbenchState, up: bool, extend: bool) -> bool {
        let canvas = self.pane_canvas();
        let Some(tab) = wb.active_tab() else {
            return false;
        };
        let Some(wrap) = self.wrap_width(wb, tab, canvas) else {
            return false;
        };
        let buffer = &tab.doc.buffer;
        let vis = visible_buffer_lines(tab);
        let layout_of = |line: usize| self.line_layout(wb, tab, line, Some(wrap)).0;
        let rows_of = |layout: &pango::Layout| layout.line_count().max(1) as usize;
        let scale = pango::SCALE as f64;
        let primary = tab.doc.cursors.primary_index();
        let mut moved = Vec::new();
        for (i, sel) in tab.doc.cursors.selections().iter().enumerate() {
            let line = buffer.byte_to_line(sel.head);
            let layout = layout_of(line);
            let col = (sel.head - buffer.line_to_byte(line)).min(layout.text().len());
            let (row, x) = row_x(&layout, col);
            let next = buffer_line_to_vis_row(&vis, line);
            let target = match (up, row) {
                (true, 0) => next
                    .checked_sub(1)
                    .and_then(|v| vis.get(v))
                    .map(|&l| (l, layout_of(l)))
                    .map(|(l, lay)| {
                        let last = rows_of(&lay) - 1;
                        (l, lay, last)
                    }),
                (true, row) => Some((line, layout, row - 1)),
                (false, row) if row + 1 < rows_of(&layout) => Some((line, layout, row + 1)),
                (false, _) => vis.get(next + 1).map(|&l| (l, layout_of(l), 0)),
            };
            // At the first or last row of the text the caret stays.
            let head = target.map_or(sel.head, |(l, lay, r)| {
                let Some(row_line) = lay.line_readonly(r as i32) else {
                    return sel.head;
                };
                let hit = row_line.x_to_index((x * scale) as i32);
                let byte = hit_byte(&lay, &row_line, r + 1 < rows_of(&lay), hit);
                buffer.line_to_byte(l) + byte.min(lay.text().len())
            });
            let anchor = if extend { sel.anchor } else { head };
            moved.push((i == primary, Selection::new(anchor, head)));
        }
        // The primary caret goes last, which `CursorSet::from_selections` takes as primary.
        moved.sort_by_key(|(is_primary, _)| *is_primary);
        if let Some(tab) = wb.active_tab_mut() {
            tab.doc.cursors =
                CursorSet::from_selections(moved.into_iter().map(|(_, s)| s).collect());
        }
        true
    }

    /// With soft wrap: the scroll line that shows the primary caret of `tab` in `canvas`, with a
    /// row under it, when `scroll_line` does not; the caret's line goes to the top when it is
    /// above, else the pane scrolls down just enough.
    fn wrapped_scroll_for_caret(
        &self,
        wb: &WorkbenchState,
        tab: &OpenTab,
        canvas: &gtk::DrawingArea,
        scroll_line: usize,
    ) -> Option<usize> {
        let wrap = self.wrap_width(wb, tab, canvas);
        let m = self.metrics.get();
        let height = canvas.allocation().height() as f64;
        let head = tab.doc.cursors.primary().head;
        let line = tab.doc.buffer.byte_to_line(head);
        let (layout, text) = self.line_layout(wb, tab, line, wrap);
        let col = (head - tab.doc.buffer.line_to_byte(line)).min(text.len());
        let (row, _) = row_x(&layout, col);
        let vis = visible_buffer_lines(tab);
        let cur = buffer_line_to_vis_row(&vis, line);
        if cur < buffer_line_to_vis_row(&vis, scroll_line) {
            return vis.get(cur).copied();
        }
        let needed = (row + 2) as f64 * m.line_h;
        let fits = self
            .line_top(wb, (tab, &vis), canvas, scroll_line, line)
            .is_some_and(|top| top + needed <= height);
        if fits {
            return None;
        }
        let mut first = cur;
        let mut used = needed;
        while first > 0 {
            let above = self.line_layout(wb, tab, vis[first - 1], wrap).0;
            let h = f64::from(above.line_count().max(1)) * m.line_h;
            if used + h > height {
                break;
            }
            used += h;
            first -= 1;
        }
        Some(vis[first])
    }

    pub fn reveal_split_caret(&self, wb: &WorkbenchState) {
        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let Some(tab) = wb.open_tabs.get(sec_idx) else {
            return;
        };
        let m = self.metrics.get();
        let alloc = self.split_canvas.allocation();
        let rows = ((alloc.height() as f64 / m.line_h).floor() as usize).max(1);
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let head = tab.doc.cursors.primary().head;
        let line = tab.doc.buffer.byte_to_line(head);
        if wb.settings.editor.word_wrap {
            self.split_scroll_x.set(0.0);
            let scroll = self.split_scroll_line.get();
            if let Some(line) = self.wrapped_scroll_for_caret(wb, tab, &self.split_canvas, scroll) {
                self.split_scroll_line.set(line);
            }
            return;
        }
        let byte_in_line = head - tab.doc.buffer.line_to_byte(line);
        let (layout, _) = self.line_layout(wb, tab, line, None);
        let caret_x = Self::x_of(&layout, byte_in_line);
        let text_w = (g.text_right - g.text_x).max(m.char_w * 8.0);
        let sx = self.split_scroll_x.get();
        if caret_x - sx > text_w - m.char_w * 3.0 {
            self.split_scroll_x.set(caret_x - text_w + m.char_w * 8.0);
        } else if caret_x < sx {
            self.split_scroll_x.set((caret_x - m.char_w * 8.0).max(0.0));
        }

        let vis = visible_buffer_lines(tab);
        let cur_vis = buffer_line_to_vis_row(&vis, line);
        let start_vis = buffer_line_to_vis_row(&vis, self.split_scroll_line.get());
        if cur_vis < start_vis {
            self.split_scroll_line.set(vis[cur_vis]);
        } else if cur_vis + 1 >= start_vis + rows {
            let new_vis = (cur_vis + 2)
                .saturating_sub(rows)
                .min(vis.len().saturating_sub(1));
            self.split_scroll_line.set(vis[new_vis]);
        }
    }

    /// Renders the secondary split editor canvas (identical visual fidelity to the primary pane).
    fn draw_split(&self, app: &App, cr: &cairo::Context) {
        let wb = app.state.borrow();
        let alloc = self.split_canvas.allocation();
        let (width, height) = (alloc.width() as f64, alloc.height() as f64);
        let ui = &wb.theme.ui;
        let m = self.metrics.get();
        self.split_visible_rows
            .set(((height / m.line_h).floor() as usize).max(1));

        Rgb::hex(&ui.editor_bg).set(cr);
        let _ = cr.paint();

        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
        let Some(tab) = wb.open_tabs.get(sec_idx) else {
            self.split_traffic_rect.set((0.0, 0.0, 0.0, 0.0));
            self.split_sticky_lines.borrow_mut().clear();
            let sc = self.split_canvas.style_context();
            let msg = self.small_ui_layout(
                &wb.l10n.t("ui-no-file-open"),
                Rgb::hex(&ui.text_muted),
                false,
            );
            let (mw, mh) = msg.pixel_size();
            gtk::render_layout(
                &sc,
                cr,
                ((width - mw as f64) / 2.0).max(8.0),
                ((height - mh as f64) / 2.0).max(8.0),
                &msg,
            );
            return;
        };
        self.draw_pane(
            &wb,
            tab,
            &self.split_canvas,
            cr,
            self.split_scroll_line.get(),
            self.split_scroll_x.get(),
            false,
        );
    }

    fn draw_empty_state(&self, wb: &WorkbenchState, cr: &cairo::Context, width: f64, height: f64) {
        let sc = self.canvas.style_context();
        let ui = &wb.theme.ui;
        let muted = Rgb::hex(&ui.text_muted);
        let fg = Rgb::hex(&ui.text_primary);
        let t = |k: &str| wb.l10n.t(k);
        let ks = |aid: &str| wb.keymap.shortcut_for(aid).unwrap_or("—").to_string();
        let rows: Vec<(String, String)> = vec![
            (
                t("search-everywhere")
                    .split(" (")
                    .next()
                    .unwrap_or("")
                    .to_string(),
                ks("glcode.searchEverywhere"),
            ),
            (t("ui-goto-file"), ks("glcode.gotoFile")),
            (t("ui-find-action"), ks("glcode.actionPalette")),
            (t("recent-files-title"), ks("glcode.recentFiles")),
            (t("action-split-right"), ks("glcode.splitVertical")),
            (t("action-split-down"), ks("glcode.splitHorizontal")),
            (t("ui-keymap-configure"), ks("glcode.openKeymap")),
            (t("panel-project"), ks("glcode.toggleProjectTree")),
            (t("panel-terminal"), ks("glcode.toggleTerminal")),
        ];
        let font = self.ui_font.borrow().clone();
        let mk = |text: &str, color: Rgb, bold: bool| {
            let layout = self.canvas.create_pango_layout(Some(text));
            let mut f = font.clone();
            if bold {
                f.set_weight(pango::Weight::Semibold);
            }
            layout.set_font_description(Some(&f));
            let attrs = pango::AttrList::new();
            let (r, g, b) = color.to_pango();
            attrs.insert(pango::AttrColor::new_foreground(r, g, b));
            layout.set_attributes(Some(&attrs));
            layout
        };
        let row_h = 28.0;
        let block_w = 420.0;
        let x0 = ((width - block_w) / 2.0).max(16.0);
        let y0 = ((height - rows.len() as f64 * row_h) / 2.0).max(16.0);
        let title = mk(&t("ui-no-file-open"), fg, true);
        let (tw, _) = title.pixel_size();
        gtk::render_layout(&sc, cr, (width - tw as f64) / 2.0, y0 - 40.0, &title);
        for (i, (label, keys)) in rows.iter().enumerate() {
            let y = y0 + i as f64 * row_h;
            let l = mk(label, muted, false);
            gtk::render_layout(&sc, cr, x0, y, &l);
            let k = mk(keys, Rgb::hex(&ui.accent), true);
            let (kw, _) = k.pixel_size();
            gtk::render_layout(&sc, cr, x0 + block_w - kw as f64, y, &k);
        }
    }

    // ------------------------------------------------------------------------------------
    // Hit testing & scrolling helpers (fold-aware)
    // ------------------------------------------------------------------------------------

    fn in_traffic_light(&self, x: f64, y: f64) -> bool {
        let (tx, ty, tw, th) = self.traffic_rect.get();
        tw > 0.0 && x >= tx && x <= tx + tw && y >= ty && y <= ty + th
    }

    fn zone_at(&self, wb: &WorkbenchState, x: f64, y: f64) -> PointerZone {
        if self.in_traffic_light(x, y) {
            return PointerZone::TrafficLight;
        }
        let alloc = self.canvas.allocation();
        let g = self.geo(
            wb,
            wb.active_tab(),
            alloc.width() as f64,
            alloc.height() as f64,
        );
        if x >= g.stripe_x {
            PointerZone::Stripe
        } else if g.minimap_x.is_some_and(|mx| x >= mx && x < g.stripe_x) {
            PointerZone::Minimap
        } else if x < g.gutter_w {
            if x >= g.diff_x - 3.0 {
                if let (Some(tab), Some(line0)) = (wb.active_tab(), self.gutter_line_at(wb, y)) {
                    if find_gutter_hunk_at(tab, line0 as u32 + 1).is_some() {
                        return PointerZone::GutterDiff;
                    }
                }
            }
            PointerZone::Gutter
        } else {
            PointerZone::Text
        }
    }

    fn buffer_line_at_y(&self, wb: &WorkbenchState, y: f64) -> Option<usize> {
        let tab = wb.active_tab()?;
        self.line_at_y(wb, tab, &self.canvas, tab.scroll_line, y)
            .map(|(line0, _)| line0)
    }

    /// Maps a pointer position to a document byte offset (fold-aware).
    fn offset_at(&self, wb: &WorkbenchState, x: f64, y: f64) -> Option<usize> {
        let tab = wb.active_tab()?;
        let scroll = (tab.scroll_line, self.scroll_x.get());
        self.offset_in(wb, tab, &self.canvas, scroll, (x, y))
    }

    fn gutter_line_at(&self, wb: &WorkbenchState, y: f64) -> Option<usize> {
        self.buffer_line_at_y(wb, y)
    }

    fn scroll_to_line(&self, wb: &mut WorkbenchState, line: usize) {
        if let Some(tab) = wb.active_tab_mut() {
            let max = tab.doc.buffer.line_count().saturating_sub(1);
            tab.scroll_line = line.min(max);
        }
    }

    fn minimap_scroll(&self, wb: &mut WorkbenchState, y: f64) {
        let alloc = self.canvas.allocation();
        let height = alloc.height() as f64;
        let visible = self.visible_rows();
        let Some(tab) = wb.active_tab() else { return };
        let total = tab.doc.buffer.line_count().max(1);
        let (mm_start, _) = minimap_window(total, tab.scroll_line, visible, height);
        let line = mm_start as f64 + ((y - 4.0) / MINIMAP_LINE_H) - visible as f64 / 2.0;
        self.scroll_to_line(wb, line.max(0.0) as usize);
    }

    /// Scrolls so that the primary caret is visible (vertically and horizontally, unfolding if hidden).
    pub fn reveal_caret(&self, wb: &mut WorkbenchState) {
        let rows = self.visible_rows();
        let m = self.metrics.get();
        let alloc = self.canvas.allocation();
        if let Some(tab) = wb.active_tab_mut() {
            let head = tab.doc.cursors.primary().head;
            let line = tab.doc.buffer.byte_to_line(head);
            if let Some(fr) = tab.doc.folds.enclosing_collapsed_fold(line).cloned() {
                tab.doc.folds.unfold(fr.start_line);
            }
        }
        let Some(tab) = wb.active_tab() else { return };
        if wb.settings.editor.word_wrap {
            self.scroll_x.set(0.0);
            let scroll = self.wrapped_scroll_for_caret(wb, tab, &self.canvas, tab.scroll_line);
            if let (Some(line), Some(tab)) = (scroll, wb.active_tab_mut()) {
                tab.scroll_line = line;
            }
            return;
        }
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let head = tab.doc.cursors.primary().head;
        let line = tab.doc.buffer.byte_to_line(head);
        let byte_in_line = head - tab.doc.buffer.line_to_byte(line);
        let (layout, _) = self.line_layout(wb, tab, line, None);
        let caret_x = Self::x_of(&layout, byte_in_line);

        let text_w = (g.text_right - g.text_x).max(m.char_w * 8.0);
        let sx = self.scroll_x.get();
        if caret_x - sx > text_w - m.char_w * 3.0 {
            self.scroll_x.set(caret_x - text_w + m.char_w * 8.0);
        } else if caret_x < sx {
            self.scroll_x.set((caret_x - m.char_w * 8.0).max(0.0));
        }

        let vis = visible_buffer_lines(tab);
        let cur_vis = buffer_line_to_vis_row(&vis, line);
        let start_vis = buffer_line_to_vis_row(&vis, tab.scroll_line);
        if let Some(tab) = wb.active_tab_mut() {
            if cur_vis < start_vis {
                tab.scroll_line = vis[cur_vis];
            } else if cur_vis + 1 >= start_vis + rows {
                let new_vis = (cur_vis + 2)
                    .saturating_sub(rows)
                    .min(vis.len().saturating_sub(1));
                tab.scroll_line = vis[new_vis];
            }
        }
    }

    pub fn sync_scrollbar(&self, wb: &WorkbenchState) {
        let rows = self.visible_rows() as f64;
        let (total, value) = wb
            .active_tab()
            .map(|t| {
                (
                    t.doc.buffer.line_count().max(1) as f64,
                    t.scroll_line as f64,
                )
            })
            .unwrap_or((1.0, 0.0));
        let upper = (total - 1.0) + rows;
        if (self.adj.upper() - upper).abs() > 0.5
            || (self.adj.page_size() - rows).abs() > 0.5
            || (self.adj.value() - value).abs() > 0.5
        {
            self.syncing.set(true);
            self.adj
                .configure(value, 0.0, upper, 3.0, (rows - 2.0).max(1.0), rows);
            self.syncing.set(false);
        }
    }

    fn select_word_in_tab(tab: &mut OpenTab, offset: usize) {
        let line = tab.doc.buffer.byte_to_line(offset);
        let line_start = tab.doc.buffer.line_to_byte(line);
        let raw = tab.doc.buffer.line(line);
        let text = raw.trim_end_matches(['\r', '\n']);
        let rel = (offset - line_start).min(text.len());
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut s = rel;
        while s > 0 {
            let Some(c) = text[..s].chars().next_back() else {
                break;
            };
            if !is_word(c) {
                break;
            }
            s -= c.len_utf8();
        }
        let mut e = rel;
        while e < text.len() {
            let Some(c) = text[e..].chars().next() else {
                break;
            };
            if !is_word(c) {
                break;
            }
            e += c.len_utf8();
        }
        if e > s {
            tab.doc.cursors =
                CursorSet::from_selections(vec![Selection::new(line_start + s, line_start + e)]);
        }
    }

    fn select_word_at(wb: &mut WorkbenchState, offset: usize) {
        if let Some(tab) = wb.active_tab_mut() {
            Self::select_word_in_tab(tab, offset);
        }
    }

    pub fn set_active_diff_hunk(&self, hunk: Option<(usize, usize)>) {
        self.active_diff_hunk.set(hunk);
    }

    /// Computes a popover anchor rectangle right next to the VCS gutter bar for `hunk_idx`.
    pub fn hunk_anchor_rect(
        &self,
        wb: &WorkbenchState,
        is_primary: bool,
        tab_idx: usize,
        hunk_idx: usize,
    ) -> Option<gdk::Rectangle> {
        let tab = wb.open_tabs.get(tab_idx)?;
        let hunk = tab.gutter_diff.get(hunk_idx)?;
        let canvas = if is_primary {
            &self.canvas
        } else {
            &self.split_canvas
        };
        let alloc = canvas.allocation();
        let g = self.geo(wb, Some(tab), alloc.width() as f64, alloc.height() as f64);
        let m = self.metrics.get();
        let vis = visible_buffer_lines(tab);
        let scroll = if is_primary {
            tab.scroll_line
        } else {
            self.split_scroll_line.get()
        };
        let start_vis = buffer_line_to_vis_row(&vis, scroll);
        let target = hunk.start_line.saturating_sub(1) as usize;
        let top = if buffer_line_to_vis_row(&vis, target) < start_vis {
            0.0
        } else {
            self.line_top(wb, (tab, &vis), canvas, scroll, target)
                .unwrap_or(alloc.height() as f64)
        };
        let y = top.clamp(4.0, (alloc.height() as f64 - m.line_h - 4.0).max(4.0));
        Some(gdk::Rectangle::new(
            (g.diff_x + 4.0) as i32,
            y as i32,
            4,
            m.line_h.max(16.0) as i32,
        ))
    }

    fn stripe_scroll_to_y(&self, wb: &mut WorkbenchState, y: f64, is_primary: bool) {
        let canvas = if is_primary {
            &self.canvas
        } else {
            &self.split_canvas
        };
        let height = (canvas.allocated_height() as f64 - 8.0).max(1.0);
        let frac = ((y - 4.0) / height).clamp(0.0, 1.0);
        if is_primary {
            let total = wb
                .active_tab()
                .map(|t| t.doc.buffer.line_count().max(1))
                .unwrap_or(1);
            let line1 = ((frac * (total as f64)).floor() as u32 + 1).min(total as u32);
            wb.jump_active_to_line(line1);
        } else {
            let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
            if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                let total = tab.doc.buffer.line_count().max(1);
                let line0 = ((frac * (total as f64)).floor() as usize).min(total.saturating_sub(1));
                let off = tab.doc.buffer.line_to_byte(line0);
                tab.doc.cursors = CursorSet::new(off);
                self.split_scroll_line.set(line0.saturating_sub(5));
            }
        }
    }

    fn set_pointer(&self, zone: PointerZone) {
        if self.pointer_zone.get() == Some(zone) {
            return;
        }
        self.pointer_zone.set(Some(zone));
        if let Some(win) = self.canvas.window() {
            let display = win.display();
            let name = match zone {
                PointerZone::Text => "text",
                PointerZone::Link
                | PointerZone::TrafficLight
                | PointerZone::GutterDiff
                | PointerZone::Stripe => "pointer",
                PointerZone::Gutter | PointerZone::Minimap => "default",
            };
            let cursor = gdk::Cursor::from_name(&display, name);
            win.set_cursor(cursor.as_ref());
        }
    }
}

fn find_gutter_hunk_at(tab: &OpenTab, line1: u32) -> Option<usize> {
    tab.gutter_diff.iter().position(|h| {
        if h.kind == GutterChangeKind::Deleted {
            h.start_line == line1 || h.start_line + 1 == line1
        } else {
            line1 >= h.start_line && line1 <= h.end_line
        }
    })
}

fn char_col_to_byte(text: &str, col_chars: usize) -> usize {
    text.char_indices()
        .nth(col_chars)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

fn draw_lightbulb(cr: &cairo::Context, color: Rgb, cx: f64, cy: f64) {
    color.set(cr);
    cr.arc(cx, cy - 1.5, 4.2, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    cr.rectangle(cx - 2.2, cy + 2.5, 4.4, 2.2);
    let _ = cr.fill();
}

fn minimap_window(total: usize, start: usize, visible: usize, height: f64) -> (usize, usize) {
    let capacity = (((height - 8.0) / MINIMAP_LINE_H).floor() as usize).max(1);
    if total <= capacity {
        return (0, capacity);
    }
    let scrollable = total.saturating_sub(visible).max(1) as f64;
    let ratio = (start as f64 / scrollable).clamp(0.0, 1.0);
    let mm_start = (ratio * (total - capacity) as f64).round() as usize;
    (mm_start, capacity)
}

fn draw_squiggle(cr: &cairo::Context, color: Rgb, x1: f64, x2: f64, y: f64) {
    color.set(cr);
    cr.set_line_width(1.1);
    let mut x = x1;
    let mut up = true;
    cr.move_to(x, y);
    while x < x2 {
        x += 2.2;
        cr.line_to(x, if up { y - 2.0 } else { y });
        up = !up;
    }
    let _ = cr.stroke();
}

pub(crate) fn token_color_hex(theme: &Theme, kind: TokenKind) -> &str {
    match kind {
        TokenKind::Keyword => &theme.syntax.keyword,
        TokenKind::Type => &theme.syntax.type_name,
        TokenKind::Function => &theme.syntax.function,
        TokenKind::String => &theme.syntax.string,
        TokenKind::Number => &theme.syntax.number,
        TokenKind::Comment => &theme.syntax.comment,
        TokenKind::Operator | TokenKind::Punctuation => &theme.syntax.operator,
        TokenKind::Attribute => &theme.syntax.attribute,
        TokenKind::Variable => &theme.syntax.variable,
        TokenKind::Constant => &theme.syntax.constant,
        TokenKind::Tag => &theme.syntax.tag,
        TokenKind::Property => &theme.syntax.property,
        TokenKind::Plain => &theme.ui.text_primary,
    }
}

/// Schedules a debounced LSP document sync (250 ms) after keystrokes.
fn schedule_lsp_sync(app: &Rc<App>) {
    let gen = app.editor.lsp_sync_gen.get().wrapping_add(1);
    app.editor.lsp_sync_gen.set(gen);
    let app = Rc::clone(app);
    glib::timeout_add_local_once(Duration::from_millis(250), move || {
        if app.editor.lsp_sync_gen.get() == gen {
            app.state.borrow_mut().sync_changed_tabs_to_lsp();
        }
    });
}

// ----------------------------------------------------------------------------------------
// Signal wiring
// ----------------------------------------------------------------------------------------

pub(crate) fn connect(app: &Rc<App>) {
    let view = &app.editor;

    {
        let app = Rc::clone(app);
        view.canvas.connect_draw(move |_, cr| {
            app.editor.draw(&app, cr);
            app.editor.sync_scrollbar(&app.state.borrow());
            glib::Propagation::Stop
        });
    }

    // Secondary split canvas draw, scrollbar, mouse, keyboard, and header controls
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_draw(move |_, cr| {
            app.editor.draw_split(&app, cr);
            app.editor.sync_split_scrollbar(&app.state.borrow());
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        view.split_adj.connect_value_changed(move |adj| {
            if app.editor.split_syncing.get() {
                return;
            }
            let value = adj.value().round() as usize;
            if app.editor.split_scroll_line.get() != value {
                app.editor.split_scroll_line.set(value);
                app.editor.split_canvas.queue_draw();
            }
        });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_scroll_event(move |_, ev| {
            let ed = &app.editor;
            let m = ed.metrics.get();
            // One notch: 6 columns horizontally, 3 lines vertically.
            let (mut dx, mut dy) = scroll::notches(ev, (m.char_w * 6.0, m.line_h * 3.0));
            if ev.state().contains(gdk::ModifierType::CONTROL_MASK) {
                app.zoom_font_by_wheel(dy);
                return glib::Propagation::Stop;
            }
            if ev.state().contains(gdk::ModifierType::SHIFT_MASK) && dx == 0.0 {
                dx = dy;
                dy = 0.0;
            }
            let max = {
                let wb = app.state.borrow();
                let idx = wb.secondary_tab.unwrap_or(wb.active_tab);
                wb.open_tabs
                    .get(idx)
                    .map(|t| t.doc.buffer.line_count().saturating_sub(1))
                    .unwrap_or(0)
            };
            let acc = ed.split_scroll_accum.get() + dy * 3.0;
            let whole = acc.trunc();
            ed.split_scroll_accum.set(acc - whole);
            let cur = ed.split_scroll_line.get() as f64;
            ed.split_scroll_line
                .set((cur + whole).clamp(0.0, max as f64) as usize);
            // Soft wrap fits every row in the pane: there is nothing to scroll sideways.
            if dx != 0.0 && !app.state.borrow().settings.editor.word_wrap {
                ed.split_scroll_x
                    .set((ed.split_scroll_x.get() + dx * m.char_w * 6.0).max(0.0));
            }
            ed.split_canvas.queue_draw();
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas
            .connect_button_press_event(move |widget, ev| {
                widget.grab_focus();
                let ed = &app.editor;
                ed.wake_caret();
                app.code_sense.hide_all();
                let (x, y) = ev.position();

                if ev.button() == 3 {
                    {
                        let mut wb = app.state.borrow_mut();
                        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
                        if let Some(off) = ed.split_offset_at(&wb, x, y) {
                            if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                                let p = tab.doc.cursors.primary();
                                if p.is_empty() || off < p.start() || off > p.end() {
                                    tab.doc.cursors = CursorSet::new(off);
                                }
                            }
                        }
                    }
                    ed.split_canvas.queue_draw();
                    ed.canvas.queue_draw();
                    editor_menu::show_editor_context_menu(&app, ev);
                    return glib::Propagation::Stop;
                }
                if ev.button() != 1 {
                    return glib::Propagation::Proceed;
                }

                let mut run_marker: Option<String> = None;

                {
                    let mut wb = app.state.borrow_mut();
                    let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
                    if wb.open_tabs.get(sec_idx).is_none() {
                        return glib::Propagation::Stop;
                    }
                    let zone = ed.split_zone_at(&wb, x, y);
                    let sticky = ed.split_sticky_lines.borrow().clone();
                    let sticky_row = (y / ed.metrics.get().line_h).floor() as usize;
                    match zone {
                        PointerZone::TrafficLight => {
                            if let Some(tab) = wb.open_tabs.get(sec_idx) {
                                let cur_line =
                                    tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
                                let mut diag_lines: Vec<usize> = wb
                                    .diagnostics
                                    .iter()
                                    .filter(|d| d.rel_path == tab.rel_path && d.line > 0)
                                    .map(|d| d.line as usize - 1)
                                    .chain(tab.doc.diagnostics.iter().map(|d| d.start_line))
                                    .collect();
                                diag_lines.sort_unstable();
                                diag_lines.dedup();
                                if let Some(&target_line) = diag_lines
                                    .iter()
                                    .find(|&&l| l > cur_line)
                                    .or_else(|| diag_lines.first())
                                {
                                    if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                                        let off = tab.doc.buffer.line_to_byte(target_line);
                                        tab.doc.cursors = CursorSet::new(off);
                                    }
                                    ed.reveal_split_caret(&wb);
                                }
                            }
                        }
                        PointerZone::Minimap => {
                            ed.split_minimap_drag.set(true);
                            ed.split_minimap_scroll(&wb, y);
                        }
                        PointerZone::Stripe => {
                            ed.stripe_scroll_to_y(&mut wb, y, false);
                        }
                        PointerZone::GutterDiff => {
                            if let Some(line0) = ed.split_buffer_line_at_y(&wb, y) {
                                if let Some(h_idx) = wb
                                    .open_tabs
                                    .get(sec_idx)
                                    .and_then(|t| find_gutter_hunk_at(t, line0 as u32 + 1))
                                {
                                    let rect = ed.hunk_anchor_rect(&wb, false, sec_idx, h_idx);
                                    if let Some(r) = rect {
                                        let a = Rc::clone(&app);
                                        let c = ed.split_canvas.clone();
                                        glib::idle_add_local_once(move || {
                                            git_gutter_popup::show_hunk_popover(
                                                &a, &c, false, sec_idx, h_idx, r,
                                            );
                                        });
                                    }
                                }
                            }
                        }
                        _ if sticky_row < sticky.len() => {
                            let line0 = sticky[sticky_row];
                            if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                                let off = tab.doc.buffer.line_to_byte(line0);
                                tab.doc.cursors = CursorSet::new(off);
                            }
                            ed.split_scroll_line.set(line0);
                        }
                        PointerZone::Gutter => {
                            if let Some(line0) = ed.split_buffer_line_at_y(&wb, y) {
                                let alloc = ed.split_canvas.allocation();
                                let g = ed.geo(
                                    &wb,
                                    wb.open_tabs.get(sec_idx),
                                    alloc.width() as f64,
                                    alloc.height() as f64,
                                );
                                let line1 = line0 as u32 + 1;
                                let rel_path = wb.open_tabs[sec_idx].rel_path.clone();
                                let has_fold = wb.open_tabs[sec_idx]
                                    .doc
                                    .folds
                                    .fold_starting_at(line0)
                                    .is_some();
                                let marker = wb
                                    .index
                                    .run_markers()
                                    .iter()
                                    .find(|m| m.rel_path == rel_path && m.line == line1)
                                    .map(|m| m.id.clone());
                                if x >= g.fold_x - 2.0 && has_fold {
                                    wb.open_tabs[sec_idx].doc.refresh_folds_if_stale();
                                    wb.open_tabs[sec_idx].doc.folds.toggle(line0);
                                } else if let (Some(id), true) =
                                    (marker, x >= g.icon_x - 2.0 && x < g.fold_x)
                                {
                                    run_marker = Some(id);
                                } else {
                                    let abs = wb.workspace_root.join(rel_path);
                                    let existing = wb
                                        .breakpoints
                                        .all()
                                        .into_iter()
                                        .find(|b| {
                                            b.file.as_deref() == Some(abs.as_path())
                                                && b.line == Some(line1)
                                        })
                                        .map(|b| b.id);
                                    match existing {
                                        Some(id) => {
                                            wb.breakpoints.remove(id);
                                        }
                                        None => {
                                            wb.breakpoints.add_line(abs, line1);
                                        }
                                    }
                                }
                            }
                        }
                        PointerZone::Text | PointerZone::Link => {
                            let clicked_folded = wb.open_tabs.get(sec_idx).and_then(|tab| {
                                let canvas = &ed.split_canvas;
                                let scroll = ed.split_scroll_line.get();
                                ed.folded_line_end_hit(
                                    &wb,
                                    tab,
                                    canvas,
                                    scroll,
                                    ed.split_scroll_x.get(),
                                    (x, y),
                                )
                            });
                            if let Some(l0) = clicked_folded {
                                wb.open_tabs[sec_idx].doc.folds.toggle(l0);
                            } else if let Some(offset) = ed.split_offset_at(&wb, x, y) {
                                if ev.event_type() == gdk::EventType::DoubleButtonPress {
                                    if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                                        EditorView::select_word_in_tab(tab, offset);
                                    }
                                    ed.split_drag_anchor.set(None);
                                } else if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                                    let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                                    let alt = ev.state().contains(gdk::ModifierType::MOD1_MASK);
                                    let anchor = if shift {
                                        tab.doc.cursors.primary().anchor
                                    } else {
                                        offset
                                    };
                                    if alt && !shift {
                                        tab.doc.cursors.add_caret(offset);
                                    } else {
                                        tab.doc.cursors =
                                            CursorSet::from_selections(vec![Selection::new(
                                                anchor, offset,
                                            )]);
                                        tab.doc.reset_selection_history();
                                    }
                                    ed.split_drag_anchor.set(Some(anchor));
                                }
                            }
                        }
                    }
                }
                if let Some(id) = run_marker {
                    app.run_marker(&id);
                }
                ed.sync_split_chrome(&app);
                ed.split_canvas.queue_draw();
                ed.canvas.queue_draw();
                glib::Propagation::Stop
            });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_button_release_event(move |_, _| {
            app.editor.split_drag_anchor.set(None);
            if app.editor.split_minimap_drag.replace(false) {
                app.editor.split_canvas.queue_draw();
            }
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_motion_notify_event(move |_, ev| {
            let ed = &app.editor;
            let (x, y) = ev.position();
            let dragging = ev.state().contains(gdk::ModifierType::BUTTON1_MASK);

            if dragging && ed.split_minimap_drag.get() {
                ed.set_split_pointer(PointerZone::Minimap);
                ed.split_minimap_scroll(&app.state.borrow(), y);
                ed.split_canvas.queue_draw();
                return glib::Propagation::Stop;
            }
            if dragging {
                if let Some(anchor) = ed.split_drag_anchor.get() {
                    let height = ed.split_canvas.allocated_height() as f64;
                    {
                        let mut wb = app.state.borrow_mut();
                        let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
                        if y < 0.0 {
                            let s = ed.split_scroll_line.get().saturating_sub(1);
                            ed.split_scroll_line.set(s);
                        } else if y > height {
                            let max = wb
                                .open_tabs
                                .get(sec_idx)
                                .map(|t| t.doc.buffer.line_count().saturating_sub(1))
                                .unwrap_or(0);
                            let s = (ed.split_scroll_line.get() + 1).min(max);
                            ed.split_scroll_line.set(s);
                        }
                        if let Some(offset) = ed.split_offset_at(&wb, x, y.clamp(0.0, height - 1.0))
                        {
                            if let Some(tab) = wb.open_tabs.get_mut(sec_idx) {
                                tab.doc.cursors = CursorSet::from_selections(vec![Selection::new(
                                    anchor, offset,
                                )]);
                            }
                        }
                    }
                    ed.split_canvas.queue_draw();
                    ed.canvas.queue_draw();
                    return glib::Propagation::Stop;
                }
            }

            let (zone, hover, hover_diff) = {
                let wb = app.state.borrow();
                let z = ed.split_zone_at(&wb, x, y);
                let h = if matches!(z, PointerZone::Gutter | PointerZone::GutterDiff) {
                    ed.split_buffer_line_at_y(&wb, y)
                } else {
                    None
                };
                let hd = if z == PointerZone::GutterDiff {
                    let sec_idx = wb.secondary_tab.unwrap_or(wb.active_tab);
                    h.and_then(|l0| {
                        wb.open_tabs
                            .get(sec_idx)
                            .and_then(|t| find_gutter_hunk_at(t, l0 as u32 + 1))
                    })
                } else {
                    None
                };
                (z, h, hd)
            };
            ed.set_split_pointer(zone);
            if hover != ed.split_hover_gutter_line.get()
                || hover_diff != ed.split_hover_diff_hunk.get()
            {
                ed.split_hover_gutter_line.set(hover);
                ed.split_hover_diff_hunk.set(hover_diff);
                ed.split_canvas.queue_draw();
            }
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_leave_notify_event(move |_, _| {
            if app.editor.split_hover_gutter_line.replace(None).is_some()
                || app.editor.split_hover_diff_hunk.replace(None).is_some()
            {
                app.editor.split_canvas.queue_draw();
            }
            app.editor.split_pointer_zone.set(None);
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas
            .connect_key_press_event(move |_, ev| handle_split_key(&app, ev));
    }
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_focus_in_event(move |_, _| {
            app.editor.wake_caret();
            set_class(&app.editor.split_hdr, "glc-split-focused", true);
            app.editor.split_canvas.queue_draw();
            app.editor.canvas.queue_draw();
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        view.split_canvas.connect_focus_out_event(move |_, _| {
            set_class(&app.editor.split_hdr, "glc-split-focused", false);
            app.editor.split_canvas.queue_draw();
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        view.split_tab_combo.connect_changed(move |combo| {
            if app.editor.split_syncing.get() {
                return;
            }
            if let Some(id) = combo.active_id() {
                if let Ok(idx) = id.parse::<usize>() {
                    let scroll = {
                        let mut wb = app.state.borrow_mut();
                        if idx < wb.open_tabs.len() {
                            wb.secondary_tab = Some(idx);
                            wb.open_tabs[idx].scroll_line
                        } else {
                            return;
                        }
                    };
                    app.editor.split_scroll_line.set(scroll);
                    app.editor.reset_split_horizontal_scroll();
                    app.editor.split_canvas.queue_draw();
                }
            }
        });
    }
    {
        let app = Rc::clone(app);
        view.split_orient_btn.connect_clicked(move |_| {
            let cur = app.state.borrow().layout.editor_split;
            let next = match cur {
                SplitOrientation::Vertical => SplitOrientation::Horizontal,
                _ => SplitOrientation::Vertical,
            };
            app.set_editor_split(next);
        });
    }
    {
        let app = Rc::clone(app);
        view.split_swap_btn.connect_clicked(move |_| {
            app.swap_split_panes();
        });
    }
    {
        let app = Rc::clone(app);
        view.split_close_btn.connect_clicked(move |_| {
            app.set_editor_split(SplitOrientation::Single);
        });
    }

    {
        let app = Rc::clone(app);
        view.adj.connect_value_changed(move |adj| {
            if app.editor.syncing.get() {
                return;
            }
            let value = adj.value().round() as usize;
            let changed = {
                let mut wb = app.state.borrow_mut();
                match wb.active_tab_mut() {
                    Some(tab) if tab.scroll_line != value => {
                        tab.scroll_line = value;
                        true
                    }
                    _ => false,
                }
            };
            if changed {
                app.code_sense.hide_hover();
                app.editor.canvas.queue_draw();
            }
        });
    }

    // Mouse press: right-click context menu, traffic light, gutter (breakpoints / run / lightbulb / fold),
    // Ctrl+Click goto-definition, double-click word, Alt+Click multi-caret, selection drag.
    {
        let app = Rc::clone(app);
        view.canvas.connect_button_press_event(move |widget, ev| {
            widget.grab_focus();
            let ed = &app.editor;
            ed.wake_caret();
            app.code_sense.hide_all();

            let (x, y) = ev.position();

            // Right click -> JetBrains Editor Context Menu!
            if ev.button() == 3 {
                {
                    let mut wb = app.state.borrow_mut();
                    if let Some(off) = ed.offset_at(&wb, x, y) {
                        if let Some(tab) = wb.active_tab_mut() {
                            let p = tab.doc.cursors.primary();
                            if p.is_empty() || off < p.start() || off > p.end() {
                                tab.doc.cursors = CursorSet::new(off);
                            }
                        }
                    }
                }
                app.after_cursor_move(false);
                editor_menu::show_editor_context_menu(&app, ev);
                return glib::Propagation::Stop;
            }
            if ev.button() != 1 {
                return glib::Propagation::Proceed;
            }

            let mut run_marker: Option<String> = None;
            let mut open_context_actions = false;
            let mut goto_offset: Option<usize> = None;
            let mut jump_next_error = false;
            let mut open_gutter_hunk: Option<(usize, usize, gdk::Rectangle)> = None;

            {
                let mut wb = app.state.borrow_mut();
                if wb.active_tab().is_none() {
                    return glib::Propagation::Stop;
                }
                let zone = ed.zone_at(&wb, x, y);
                let sticky = ed.sticky_lines.borrow().clone();
                let sticky_row = (y / ed.metrics.get().line_h).floor() as usize;
                match zone {
                    PointerZone::TrafficLight => {
                        jump_next_error = true;
                    }
                    PointerZone::Minimap => {
                        ed.minimap_drag.set(true);
                        ed.minimap_scroll(&mut wb, y);
                    }
                    PointerZone::Stripe => {
                        ed.stripe_scroll_to_y(&mut wb, y, true);
                    }
                    PointerZone::GutterDiff => {
                        if let Some(line0) = ed.gutter_line_at(&wb, y) {
                            let tab_idx = wb.active_tab;
                            if let Some(h_idx) = wb
                                .open_tabs
                                .get(tab_idx)
                                .and_then(|t| find_gutter_hunk_at(t, line0 as u32 + 1))
                            {
                                if let Some(rect) = ed.hunk_anchor_rect(&wb, true, tab_idx, h_idx) {
                                    open_gutter_hunk = Some((tab_idx, h_idx, rect));
                                }
                            }
                        }
                    }
                    _ if sticky_row < sticky.len() => {
                        let line1 = sticky[sticky_row] as u32 + 1;
                        wb.jump_active_to_line(line1);
                    }
                    PointerZone::Gutter => {
                        if let Some(line0) = ed.gutter_line_at(&wb, y) {
                            let alloc = ed.canvas.allocation();
                            let g = ed.geo(
                                &wb,
                                wb.active_tab(),
                                alloc.width() as f64,
                                alloc.height() as f64,
                            );
                            let line1 = line0 as u32 + 1;
                            let cur_line = wb
                                .active_tab()
                                .map(|t| t.doc.buffer.byte_to_line(t.doc.cursors.primary().head));
                            let has_fold = wb
                                .active_tab()
                                .is_some_and(|t| t.doc.folds.fold_starting_at(line0).is_some());
                            let marker = wb
                                .active_file_run_markers()
                                .into_iter()
                                .find(|m| m.line == line1);

                            if x >= g.fold_x - 2.0 && has_fold {
                                wb.toggle_fold_at_line(line0);
                            } else if let (Some(m), true) =
                                (marker, x >= g.icon_x - 2.0 && x < g.fold_x)
                            {
                                run_marker = Some(m.id);
                            } else if cur_line == Some(line0)
                                && x >= g.icon_x - 2.0
                                && x < g.fold_x
                                && wb
                                    .active_tab()
                                    .is_some_and(|t| wb.bookmark_at(&t.rel_path, line1).is_none())
                            {
                                open_context_actions = true;
                            } else if let Some(rel) = wb.active_tab().map(|t| t.rel_path.clone()) {
                                let abs = wb.workspace_root.join(rel);
                                let existing = wb
                                    .breakpoints
                                    .all()
                                    .into_iter()
                                    .find(|b| {
                                        b.file.as_deref() == Some(abs.as_path())
                                            && b.line == Some(line1)
                                    })
                                    .map(|b| b.id);
                                match existing {
                                    Some(id) => {
                                        wb.breakpoints.remove(id);
                                    }
                                    None => {
                                        wb.breakpoints.add_line(abs, line1);
                                    }
                                }
                            }
                        }
                    }
                    PointerZone::Text | PointerZone::Link => {
                        // Clicking past line end on a folded line unfolds it!
                        let clicked_folded = wb.active_tab().and_then(|tab| {
                            let scroll = (tab.scroll_line, ed.scroll_x.get());
                            ed.folded_line_end_hit(&wb, tab, &ed.canvas, scroll.0, scroll.1, (x, y))
                        });
                        if let Some(l0) = clicked_folded {
                            wb.toggle_fold_at_line(l0);
                        } else if let Some(offset) = ed.offset_at(&wb, x, y) {
                            let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
                            if ctrl {
                                if let Some(tab) = wb.active_tab_mut() {
                                    tab.doc.cursors = CursorSet::new(offset);
                                }
                                goto_offset = Some(offset);
                            } else if ev.event_type() == gdk::EventType::DoubleButtonPress {
                                EditorView::select_word_at(&mut wb, offset);
                                ed.drag_anchor.set(None);
                            } else if let Some(tab) = wb.active_tab_mut() {
                                let shift = ev.state().contains(gdk::ModifierType::SHIFT_MASK);
                                let alt = ev.state().contains(gdk::ModifierType::MOD1_MASK);
                                let anchor = if shift {
                                    tab.doc.cursors.primary().anchor
                                } else {
                                    offset
                                };
                                if alt && !shift {
                                    tab.doc.cursors.add_caret(offset);
                                } else {
                                    tab.doc.cursors =
                                        CursorSet::from_selections(vec![Selection::new(
                                            anchor, offset,
                                        )]);
                                    tab.doc.reset_selection_history();
                                }
                                ed.drag_anchor.set(Some(anchor));
                            }
                        }
                    }
                }
            }

            if let Some((t_idx, h_idx, rect)) = open_gutter_hunk {
                git_gutter_popup::show_hunk_popover(&app, &ed.canvas, true, t_idx, h_idx, rect);
            } else if jump_next_error {
                app.dispatch_gui_action("glcode.nextError");
            } else if let Some(id) = run_marker {
                app.run_marker(&id);
            } else if open_context_actions {
                popups::show_context_actions(&app);
            } else if let Some(off) = goto_offset {
                app.goto_definition_at(off);
            } else {
                app.after_cursor_move(false);
            }
            glib::Propagation::Stop
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_button_release_event(move |_, _| {
            app.editor.drag_anchor.set(None);
            if app.editor.minimap_drag.replace(false) {
                app.editor.canvas.queue_draw();
            }
            glib::Propagation::Proceed
        });
    }

    // Motion: selection drag, minimap drag, Ctrl+Hover link underline, and 380ms dwell hover tooltip!
    {
        let app = Rc::clone(app);
        view.canvas.connect_motion_notify_event(move |_, ev| {
            let ed = &app.editor;
            let (x, y) = ev.position();
            let dragging = ev.state().contains(gdk::ModifierType::BUTTON1_MASK);
            let ctrl = ev.state().contains(gdk::ModifierType::CONTROL_MASK);
            let mut zone = ed.zone_at(&app.state.borrow(), x, y);

            if dragging && ed.minimap_drag.get() {
                ed.set_pointer(PointerZone::Minimap);
                ed.minimap_scroll(&mut app.state.borrow_mut(), y);
                ed.canvas.queue_draw();
                return glib::Propagation::Stop;
            }
            if dragging {
                if let Some(anchor) = ed.drag_anchor.get() {
                    {
                        let mut wb = app.state.borrow_mut();
                        let height = ed.canvas.allocated_height() as f64;
                        if y < 0.0 {
                            if let Some(tab) = wb.active_tab_mut() {
                                tab.scroll_line = tab.scroll_line.saturating_sub(1);
                            }
                        } else if y > height {
                            if let Some(tab) = wb.active_tab_mut() {
                                let max = tab.doc.buffer.line_count().saturating_sub(1);
                                tab.scroll_line = (tab.scroll_line + 1).min(max);
                            }
                        }
                        if let Some(offset) = ed.offset_at(&wb, x, y.clamp(0.0, height - 1.0)) {
                            if let Some(tab) = wb.active_tab_mut() {
                                tab.doc.cursors = CursorSet::from_selections(vec![Selection::new(
                                    anchor, offset,
                                )]);
                            }
                        }
                    }
                    app.after_cursor_move(false);
                }
                return glib::Propagation::Stop;
            }

            // Ctrl+Hover link highlight
            let new_link = if ctrl && zone == PointerZone::Text {
                let wb = app.state.borrow();
                ed.offset_at(&wb, x, y).and_then(|off| {
                    let tab = wb.active_tab()?;
                    let content = tab.doc.buffer.to_string();
                    let lang = Language::from_path(&tab.rel_path);
                    identifier_at(&content, off, lang).map(|(_, s, e)| (s, e))
                })
            } else {
                None
            };
            if new_link.is_some() {
                zone = PointerZone::Link;
            }
            if new_link != ed.ctrl_hover_span.get() {
                ed.ctrl_hover_span.set(new_link);
                ed.canvas.queue_draw();
            }
            ed.set_pointer(zone);

            let (hover, hover_diff) = {
                let wb = app.state.borrow();
                let h = if matches!(zone, PointerZone::Gutter | PointerZone::GutterDiff) {
                    ed.gutter_line_at(&wb, y)
                } else {
                    None
                };
                let hd = if zone == PointerZone::GutterDiff {
                    h.and_then(|l0| {
                        wb.active_tab()
                            .and_then(|t| find_gutter_hunk_at(t, l0 as u32 + 1))
                    })
                } else {
                    None
                };
                (h, hd)
            };
            if hover != ed.hover_gutter_line.get() || hover_diff != ed.hover_diff_hunk.get() {
                ed.hover_gutter_line.set(hover);
                ed.hover_diff_hunk.set(hover_diff);
                ed.canvas.queue_draw();
            }

            // Dwell hover tooltip (380 ms when over text and no modal/completion open)
            let gen = ed.next_hover_gen();
            if zone == PointerZone::Text && !ctrl && !app.code_sense.is_completion_open() {
                let app2 = Rc::clone(&app);
                glib::timeout_add_local_once(Duration::from_millis(380), move || {
                    if app2.editor.hover_gen.get() != gen
                        || app2.code_sense.is_completion_open()
                        || app2.search.is_open()
                        || app2.find.is_open()
                    {
                        return;
                    }
                    let pos = {
                        let wb = app2.state.borrow();
                        let off = app2.editor.offset_at(&wb, x, y);
                        off.and_then(|o| {
                            let tab = wb.active_tab()?;
                            Some(tab.doc.buffer.byte_to_line_col(o))
                        })
                    };
                    if let Some((l0, c0)) = pos {
                        let m = app2.editor.metrics.get();
                        let rect = gdk::Rectangle::new(x as i32, y as i32, 4, m.line_h as i32);
                        completion::show_hover_at(&app2, l0, c0, rect, false);
                    }
                });
            }
            glib::Propagation::Proceed
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_leave_notify_event(move |_, _| {
            hide_hover_unless_pointer_returns(&app);
            if app.editor.hover_gutter_line.replace(None).is_some()
                || app.editor.hover_diff_hunk.replace(None).is_some()
                || app.editor.ctrl_hover_span.replace(None).is_some()
            {
                app.editor.canvas.queue_draw();
            }
            app.editor.pointer_zone.set(None);
            glib::Propagation::Proceed
        });
    }
    // The pointer over the editor or the hover popup keeps the popup open, so that its text can
    // be selected. Entering counts, not only moving: when the popup opens, its window covers
    // the pointer until it is cut to the shape of the popup.
    {
        let hover_pop = &app.code_sense.hover_pop;
        hover_pop.add_events(gdk::EventMask::ENTER_NOTIFY_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
        for widget in [
            view.canvas.upcast_ref::<gtk::Widget>(),
            hover_pop.upcast_ref(),
        ] {
            let app = Rc::clone(app);
            widget.connect_enter_notify_event(move |_, _| {
                app.editor.next_hover_gen();
                glib::Propagation::Proceed
            });
        }
        let app = Rc::clone(app);
        hover_pop.connect_leave_notify_event(move |_, ev| {
            // Moving onto a selectable label inside the popup is not leaving it, and neither is
            // opening the label's context menu (Copy), which grabs the pointer.
            if ev.mode() == gdk::CrossingMode::Normal && ev.detail() != gdk::NotifyType::Inferior {
                hide_hover_unless_pointer_returns(&app);
            }
            glib::Propagation::Proceed
        });
    }

    // Clear Ctrl+Hover underline when Ctrl is released
    {
        let app = Rc::clone(app);
        view.canvas.connect_key_release_event(move |_, ev| {
            use gdk::keys::constants as key;
            if matches!(ev.keyval(), key::Control_L | key::Control_R)
                && app.editor.ctrl_hover_span.replace(None).is_some()
            {
                app.editor.set_pointer(PointerZone::Text);
                app.editor.canvas.queue_draw();
            }
            glib::Propagation::Proceed
        });
    }

    // Smooth + discrete scrolling
    {
        let app = Rc::clone(app);
        view.canvas.connect_scroll_event(move |_, ev| {
            let ed = &app.editor;
            app.code_sense.hide_hover();
            let m = ed.metrics.get();
            // One notch: 6 columns horizontally, 3 lines vertically.
            let (mut dx, mut dy) = scroll::notches(ev, (m.char_w * 6.0, m.line_h * 3.0));
            if ev.state().contains(gdk::ModifierType::CONTROL_MASK) {
                app.zoom_font_by_wheel(dy);
                return glib::Propagation::Stop;
            }
            if ev.state().contains(gdk::ModifierType::SHIFT_MASK) && dx == 0.0 {
                dx = dy;
                dy = 0.0;
            }
            {
                let mut wb = app.state.borrow_mut();
                if let Some(tab) = wb.active_tab_mut() {
                    let acc = ed.scroll_accum.get() + dy * 3.0;
                    let whole = acc.trunc();
                    ed.scroll_accum.set(acc - whole);
                    let max = tab.doc.buffer.line_count().saturating_sub(1) as f64;
                    tab.scroll_line = (tab.scroll_line as f64 + whole).clamp(0.0, max) as usize;
                }
            }
            // Soft wrap fits every row in the pane: there is nothing to scroll sideways.
            if dx != 0.0 && !app.state.borrow().settings.editor.word_wrap {
                ed.scroll_x
                    .set((ed.scroll_x.get() + dx * m.char_w * 6.0).max(0.0));
            }
            ed.canvas.queue_draw();
            glib::Propagation::Stop
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas
            .connect_key_press_event(move |_, ev| handle_key(&app, ev));
    }
    {
        // Input method plumbing: client window, focus, key releases and committed text.
        let im = view.im.clone();
        view.canvas.connect_realize(move |w| {
            im.set_client_window(w.window().as_ref());
        });
        let im = view.im.clone();
        view.canvas.connect_key_release_event(move |_, ev| {
            if im.filter_keypress(ev) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        let app = Rc::clone(app);
        view.im
            .connect_commit(move |_, text| insert_committed_text(&app, text));
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_focus_in_event(move |_, _| {
            app.editor.im.focus_in();
            app.editor.wake_caret();
            let is_split = app.state.borrow().layout.editor_split != SplitOrientation::Single;
            set_class(&app.chrome.breadcrumbs_wrap, "glc-split-focused", is_split);
            set_class(&app.editor.split_hdr, "glc-split-focused", false);
            app.editor.canvas.queue_draw();
            if is_split {
                app.editor.split_canvas.queue_draw();
            }
            glib::Propagation::Proceed
        });
    }
    {
        let app = Rc::clone(app);
        view.canvas.connect_focus_out_event(move |_, _| {
            app.editor.im.focus_out();
            set_class(&app.chrome.breadcrumbs_wrap, "glc-split-focused", false);
            app.editor.canvas.queue_draw();
            glib::Propagation::Proceed
        });
    }
    // Another panel getting the focus (a click, Alt+F12) hides the hover popup, which would
    // cover it. The editor and the popup itself (selecting its text) keep it. The whole window
    // losing the focus changes nothing here.
    {
        let on_focus = Rc::clone(app);
        app.window.connect_set_focus(move |_, focus| {
            let app = &on_focus;
            let keep = focus.is_some_and(|w| {
                w == app.editor.canvas.upcast_ref::<gtk::Widget>()
                    || w.is_ancestor(&app.code_sense.hover_pop)
            });
            if !keep && app.code_sense.hover_pop.is_visible() {
                app.code_sense.hide_hover();
            }
        });
    }

    // Caret blink (only while primary or split editor is focused, with `editor.caret_blink`).
    {
        let app = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(560), move || {
            let ed = &app.editor;
            let blink = app
                .state
                .try_borrow()
                .is_ok_and(|wb| wb.settings.editor.caret_blink);
            if blink && (ed.canvas.has_focus() || ed.split_canvas.has_focus()) {
                ed.caret_on.set(!ed.caret_on.get());
                if ed.canvas.has_focus() {
                    ed.canvas.queue_draw();
                }
                if ed.split_canvas.has_focus() {
                    ed.split_canvas.queue_draw();
                }
            }
            glib::ControlFlow::Continue
        });
    }
}

pub(crate) fn selected_text(wb: &WorkbenchState) -> Option<String> {
    let tab = wb.active_tab()?;
    let parts: Vec<String> = tab
        .doc
        .cursors
        .selections()
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| tab.doc.buffer.slice(s.range()))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Text of the primary selection (used to prefill Find in Files / In-File Find).
pub(crate) fn primary_selection_text(wb: &WorkbenchState) -> Option<String> {
    let tab = wb.active_tab()?;
    let sel = tab.doc.cursors.primary();
    (!sel.is_empty()).then(|| tab.doc.buffer.slice(sel.range()))
}

/// Selects the whole primary line (including its line break) for line-wise copy/cut.
pub(crate) fn select_current_line(wb: &mut WorkbenchState) {
    if let Some(tab) = wb.active_tab_mut() {
        let line = tab.doc.buffer.byte_to_line(tab.doc.cursors.primary().head);
        let start = tab.doc.buffer.line_to_byte(line);
        let end = if line + 1 < tab.doc.buffer.line_count() {
            tab.doc.buffer.line_to_byte(line + 1)
        } else {
            tab.doc.buffer.len_bytes()
        };
        tab.doc.cursors = CursorSet::from_selections(vec![Selection::new(start, end)]);
    }
}

/// Called when the pointer leaves the editor or the hover popup: cancels a pending hover and
/// hides an open popup after [`HOVER_LEAVE_GRACE`], unless a new hover generation starts by then:
/// the pointer enters or moves over the editor or enters the popup, or a popup opens.
fn hide_hover_unless_pointer_returns(app: &Rc<App>) {
    let gen = app.editor.next_hover_gen();
    if !app.code_sense.hover_pop.is_visible() {
        return;
    }
    let app = Rc::clone(app);
    glib::timeout_add_local_once(HOVER_LEAVE_GRACE, move || {
        if app.editor.hover_gen.get() == gen {
            app.code_sense.hide_hover();
        }
    });
}

/// Decides whether typing `ch` should auto-open/refresh the Code Completion popup.
/// Inserts text committed by the input method like typed characters (auto-pairing for single
/// characters, plain insertion for longer IME commits).
fn insert_committed_text(app: &Rc<App>, text: &str) {
    if text.is_empty() || app.state.borrow().active_tab().is_none() {
        return;
    }
    let in_split = app.editor.editing_split.get();
    let mut chars = text.chars();
    let single = match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    };
    {
        let mut wb = app.state.borrow_mut();
        let handled = single
            .filter(|c| !c.is_control())
            .map(|c| wb.type_char_smart(c).unwrap_or(false))
            .unwrap_or(false);
        if !handled {
            let _ = wb.type_text(text);
        }
    }
    app.after_edit();
    schedule_lsp_sync(app);
    if !in_split {
        if let Some(ch) = single {
            maybe_auto_code_sense(app, ch);
        }
    }
}

fn maybe_auto_code_sense(app: &Rc<App>, ch: char) {
    if ch == '(' || ch == ',' {
        completion::show_parameter_info(app, false);
        app.code_sense.hide_completion();
        return;
    }
    if ch == ')' {
        app.code_sense.hide_param_info();
        app.code_sense.hide_completion();
        return;
    }
    let trigger = matches!(ch, '.' | ':' | '>' | '$');
    if trigger {
        completion::show_completion(app, 120, false);
        return;
    }
    if ch.is_ascii_alphanumeric() || ch == '_' {
        // Count identifier chars before caret.
        let pref_len = {
            let wb = app.state.borrow();
            wb.active_tab()
                .map(|t| {
                    let head = t.doc.cursors.primary().head;
                    let ln = t.doc.buffer.byte_to_line(head);
                    let ls = t.doc.buffer.line_to_byte(ln);
                    let before = t.doc.buffer.slice(ls..head);
                    before
                        .chars()
                        .rev()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                        .count()
                })
                .unwrap_or(0)
        };
        if pref_len >= 2 || app.code_sense.is_completion_open() {
            completion::show_completion(app, 60, false);
        }
    } else if app.code_sense.is_completion_open() {
        app.code_sense.hide_completion();
    }
}

/// Handles keyboard input when the secondary split pane has focus.
fn handle_split_key(app: &Rc<App>, ev: &gdk::EventKey) -> glib::Propagation {
    if app.state.borrow().open_tabs.is_empty() {
        return glib::Propagation::Proceed;
    }
    let prop = run_in_split(app, || handle_key(app, ev));
    app.editor.sync_split_chrome(app);
    app.editor.split_canvas.queue_draw();
    app.editor.canvas.queue_draw();
    prop
}

/// Runs `f` with the split pane's tab as the active tab (the model's editing actions all
/// target `active_tab`), then hands the primary pane its tab back unless `f` switched tabs
/// itself. Used for keys typed in the split pane and for its context menu.
pub(crate) fn run_in_split<R>(app: &Rc<App>, f: impl FnOnce() -> R) -> R {
    if app.editor.editing_split.get() {
        return f();
    }
    let (orig_path, sec_path) = {
        let mut wb = app.state.borrow_mut();
        let orig = wb.active_tab;
        let sec = wb
            .secondary_tab
            .filter(|&i| i < wb.open_tabs.len())
            .unwrap_or(orig);
        let path = |i: usize| wb.open_tabs.get(i).map(|t| t.rel_path.clone());
        let paths = (path(orig), path(sec));
        wb.active_tab = sec;
        paths
    };
    app.editor.editing_split.set(true);
    app.editor.primary_tab.replace(orig_path.clone());
    let out = f();
    app.editor.primary_tab.replace(None);
    app.editor.editing_split.set(false);
    // Hand the primary pane its tab back, found by path (tabs may have moved), unless `f` went
    // to another tab or closed this one: then the tab strip and breadcrumbs show the new one.
    let moved_on = {
        let mut wb = app.state.borrow_mut();
        let active = wb.active_tab().map(|t| t.rel_path.clone());
        let orig = orig_path
            .as_ref()
            .and_then(|p| wb.open_tabs.iter().position(|t| &t.rel_path == p));
        match orig {
            Some(i) if active.is_some() && active == sec_path => {
                wb.active_tab = i;
                false
            }
            _ => true,
        }
    };
    if moved_on {
        app.refresh_tabs();
        app.refresh_breadcrumbs();
    }
    out
}

/// Runs a popup's action in the pane the popup was opened from. Popup rows fire after
/// [`run_in_split`] has handed the primary pane its tab back, so a popup reads
/// `editing_split` while it opens and passes it here as `in_split`.
pub(crate) fn run_in_pane<R>(app: &Rc<App>, in_split: bool, f: impl FnOnce() -> R) -> R {
    if in_split {
        return run_in_split(app, f);
    }
    if !app.editor.editing_split.get() {
        return f();
    }
    // A primary-pane action while the split pane has the active tab (`F3` typed in the split
    // pane for a search in the primary pane): give the primary pane its tab back for `f`.
    let (split_tab, primary) = {
        let mut wb = app.state.borrow_mut();
        let split_tab = wb.active_tab;
        let primary = app.editor.primary_tab_index(&wb);
        wb.active_tab = primary;
        (split_tab, primary)
    };
    app.editor.editing_split.set(false);
    let out = f();
    app.editor.editing_split.set(true);
    let mut wb = app.state.borrow_mut();
    if wb.active_tab == primary && split_tab < wb.open_tabs.len() {
        wb.active_tab = split_tab;
    }
    out
}

fn handle_key(app: &Rc<App>, ev: &gdk::EventKey) -> glib::Propagation {
    use gdk::keys::constants as key;
    let kv = ev.keyval();
    let mods = ev.state();
    let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
    let alt = mods.contains(gdk::ModifierType::MOD1_MASK);
    let in_split = app.editor.editing_split.get();
    app.editor.wake_caret();

    if app.state.borrow().active_tab().is_none() {
        return glib::Propagation::Proceed;
    }

    // 1. Intercept navigation / accept / escape when Code Completion popup is open!
    if !in_split && completion::handle_completion_key(app, ev) {
        return glib::Propagation::Stop;
    }

    // Dismiss hover tooltip on any non-modifier keypress
    if !matches!(
        kv,
        key::Control_L | key::Control_R | key::Shift_L | key::Shift_R | key::Alt_L | key::Alt_R
    ) {
        app.code_sense.hide_hover();
    }

    // 2. Live Keymap resolution (respects active preset + user overrides + Russian/non-Latin layouts!)
    let shortcut = keymap_dialog::event_to_shortcut_string(ev);
    let resolved_action = shortcut
        .as_deref()
        .and_then(|sc| app.state.borrow().keymap.resolve(sc).map(str::to_string));

    enum Outcome {
        Edited(Option<char>),
        Moved,
        Consumed,
        Ignored,
    }
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);

    let mapped_outcome = match resolved_action.as_deref() {
        // Code Sense & Navigation
        Some("glcode.codeCompletion") => {
            if !in_split {
                completion::show_completion(app, 260, true);
            }
            Some(Outcome::Consumed)
        }
        Some("glcode.showContextActions") => {
            if !in_split {
                popups::show_context_actions(app);
            }
            Some(Outcome::Consumed)
        }
        Some("glcode.quickDoc") => {
            if !in_split {
                completion::show_quick_doc_at_caret(app);
            }
            Some(Outcome::Consumed)
        }
        Some("glcode.parameterInfo") => {
            if !in_split {
                completion::show_parameter_info(app, true);
            }
            Some(Outcome::Consumed)
        }
        Some("glcode.quickDefinition") => {
            if !in_split {
                popups::show_quick_definition(app);
            }
            Some(Outcome::Consumed)
        }
        Some("glcode.gotoDeclaration") => {
            app.dispatch_gui_action("glcode.gotoDeclaration");
            Some(Outcome::Consumed)
        }
        Some("glcode.gotoImplementation") => {
            app.dispatch_gui_action("glcode.gotoImplementation");
            Some(Outcome::Consumed)
        }
        Some("glcode.gotoTypeDefinition") => {
            app.dispatch_gui_action("glcode.gotoTypeDefinition");
            Some(Outcome::Consumed)
        }
        Some("glcode.findUsages") => {
            app.dispatch_gui_action("glcode.findUsages");
            Some(Outcome::Consumed)
        }
        Some("glcode.showUsages") => {
            app.dispatch_gui_action("glcode.showUsages");
            Some(Outcome::Consumed)
        }

        // Refactoring
        Some("glcode.refactorThis") => {
            refactor_ui::show_refactor_this(app);
            Some(Outcome::Consumed)
        }
        Some("glcode.rename") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::RenameSymbol);
            Some(Outcome::Consumed)
        }
        Some("glcode.changeSignature") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ChangeSignature);
            Some(Outcome::Consumed)
        }
        Some("glcode.extractVariable") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ExtractVariable);
            Some(Outcome::Consumed)
        }
        Some("glcode.extractConstant") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ExtractConstant);
            Some(Outcome::Consumed)
        }
        Some("glcode.extractMethod") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ExtractMethod);
            Some(Outcome::Consumed)
        }
        Some("glcode.extractParameter") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ExtractParameter);
            Some(Outcome::Consumed)
        }
        Some("glcode.extractField") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ExtractField);
            Some(Outcome::Consumed)
        }
        Some("glcode.inlineSymbol") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::InlineSymbol);
            Some(Outcome::Consumed)
        }
        Some("glcode.safeDelete") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::SafeDelete);
            Some(Outcome::Consumed)
        }
        Some("glcode.moveSymbol") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::MoveSymbol);
            Some(Outcome::Consumed)
        }
        Some("glcode.copyClassOrFile") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::CopyFileOrClass);
            Some(Outcome::Consumed)
        }
        Some("glcode.unwrapStatement") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::UnwrapStatement);
            Some(Outcome::Consumed)
        }
        Some("glcode.optimizeImports") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::OptimizeImports);
            Some(Outcome::Consumed)
        }
        Some("glcode.formatDocument") => {
            refactor_ui::run_refactor_action(app, RefactorActionId::ReformatCode);
            Some(Outcome::Consumed)
        }

        // Generate / Surround / Live Templates / In-File Find & Replace
        Some("glcode.generate") => {
            popups::show_generate_menu(app);
            Some(Outcome::Consumed)
        }
        Some("glcode.surroundWith") => {
            popups::show_surround_with(app);
            Some(Outcome::Consumed)
        }
        Some("glcode.liveTemplate") => {
            popups::show_live_templates(app);
            Some(Outcome::Consumed)
        }
        Some("glcode.findInFile") => {
            let prefill = primary_selection_text(&app.state.borrow());
            editor_find::open(app, false, prefill.as_deref());
            Some(Outcome::Consumed)
        }
        Some("glcode.replaceInFile") => {
            let prefill = primary_selection_text(&app.state.borrow());
            editor_find::open(app, true, prefill.as_deref());
            Some(Outcome::Consumed)
        }
        Some("glcode.findNext") => {
            editor_find::jump_match(app, true);
            Some(Outcome::Consumed)
        }
        Some("glcode.findPrev") => {
            editor_find::jump_match(app, false);
            Some(Outcome::Consumed)
        }

        // Diagnostics, Methods & Folding
        Some(
            id @ ("glcode.nextError"
            | "glcode.prevError"
            | "glcode.nextMethod"
            | "glcode.prevMethod"
            | "glcode.foldCollapse"
            | "glcode.foldExpand"
            | "glcode.foldCollapseAll"
            | "glcode.foldExpandAll"),
        ) => {
            app.dispatch_gui_action(id);
            Some(Outcome::Consumed)
        }

        // Editing, Multi-Cursor, Selection & Clipboard
        Some("glcode.undo") => {
            let _ = app.state.borrow_mut().undo();
            Some(Outcome::Edited(None))
        }
        Some("glcode.redo") => {
            let _ = app.state.borrow_mut().redo();
            Some(Outcome::Edited(None))
        }
        Some("glcode.deleteLine") => {
            let _ = app.state.borrow_mut().delete_line();
            Some(Outcome::Edited(None))
        }
        Some("glcode.duplicateLine") => {
            let _ = app.state.borrow_mut().duplicate_line();
            Some(Outcome::Edited(None))
        }
        Some("glcode.extendSelection") => {
            app.state.borrow_mut().extend_selection();
            Some(Outcome::Moved)
        }
        Some("glcode.shrinkSelection") => {
            app.state.borrow_mut().shrink_selection();
            Some(Outcome::Moved)
        }
        Some("glcode.selectNextOccurrence") => {
            app.state.borrow_mut().select_next_occurrence();
            Some(Outcome::Moved)
        }
        Some("glcode.unselectOccurrence") => {
            let mut wb = app.state.borrow_mut();
            if let Some(tab) = wb.active_tab_mut() {
                if tab.doc.cursors.len() > 1 {
                    let mut sels = tab.doc.cursors.selections().to_vec();
                    sels.pop();
                    tab.doc.cursors = CursorSet::from_selections(sels);
                }
            }
            Some(Outcome::Moved)
        }
        Some("glcode.selectAllOccurrences") => {
            app.state.borrow_mut().select_all_occurrences();
            Some(Outcome::Moved)
        }
        Some("glcode.toggleLineComment") => {
            let _ = app.state.borrow_mut().toggle_line_comment();
            Some(Outcome::Edited(None))
        }
        Some("glcode.toggleBlockComment") => {
            let _ = app.state.borrow_mut().toggle_block_comment();
            Some(Outcome::Edited(None))
        }
        Some("glcode.moveLineUp" | "glcode.moveStatementUp") => {
            let _ = app.state.borrow_mut().move_lines(true);
            Some(Outcome::Edited(None))
        }
        Some("glcode.moveLineDown" | "glcode.moveStatementDown") => {
            let _ = app.state.borrow_mut().move_lines(false);
            Some(Outcome::Edited(None))
        }
        Some("glcode.joinLines") => {
            let _ = app.state.borrow_mut().join_lines();
            Some(Outcome::Edited(None))
        }
        Some("glcode.toggleCase") => {
            let _ = app.state.borrow_mut().toggle_case();
            Some(Outcome::Edited(None))
        }
        Some("glcode.completeStatement") => {
            let _ = app.state.borrow_mut().complete_statement();
            Some(Outcome::Edited(None))
        }
        Some("glcode.startNewLineBefore") => {
            let _ = app.state.borrow_mut().start_new_line(true);
            Some(Outcome::Edited(None))
        }
        Some("glcode.startNewLine") => {
            let _ = app.state.borrow_mut().start_new_line(false);
            Some(Outcome::Edited(None))
        }
        Some("glcode.selectAll") => {
            let mut wb = app.state.borrow_mut();
            if let Some(tab) = wb.active_tab_mut() {
                tab.doc.cursors.select_all(&tab.doc.buffer);
            }
            Some(Outcome::Moved)
        }
        Some("glcode.copy") => {
            let mut wb = app.state.borrow_mut();
            let text = match selected_text(&wb) {
                Some(t) => t,
                None => {
                    let saved = wb.active_tab().map(|t| t.doc.cursors.clone());
                    select_current_line(&mut wb);
                    let t = selected_text(&wb).unwrap_or_default();
                    if let (Some(saved), Some(tab)) = (saved, wb.active_tab_mut()) {
                        tab.doc.cursors = saved;
                    }
                    t
                }
            };
            clipboard.set_text(&text);
            Some(Outcome::Consumed)
        }
        Some("glcode.cut") => {
            let mut wb = app.state.borrow_mut();
            if selected_text(&wb).is_none() {
                select_current_line(&mut wb);
            }
            if let Some(text) = selected_text(&wb) {
                clipboard.set_text(&text);
                let _ = wb.backspace();
            }
            Some(Outcome::Edited(None))
        }
        Some("glcode.paste") => {
            if let Some(text) = clipboard.wait_for_text() {
                let normalized = text.replace("\r\n", "\n");
                let _ = app.state.borrow_mut().type_text(&normalized);
            }
            Some(Outcome::Edited(None))
        }
        _ => None,
    };

    // 3. Standard text input, cursor motion & secondary clipboard aliases (Ctrl+Insert / Shift+Insert)
    let outcome = if let Some(out) = mapped_outcome {
        out
    } else if ctrl && !alt && !shift && kv == key::Insert {
        let mut wb = app.state.borrow_mut();
        let text = match selected_text(&wb) {
            Some(t) => t,
            None => {
                let saved = wb.active_tab().map(|t| t.doc.cursors.clone());
                select_current_line(&mut wb);
                let t = selected_text(&wb).unwrap_or_default();
                if let (Some(saved), Some(tab)) = (saved, wb.active_tab_mut()) {
                    tab.doc.cursors = saved;
                }
                t
            }
        };
        clipboard.set_text(&text);
        Outcome::Consumed
    } else if shift && !ctrl && !alt && kv == key::Insert {
        if let Some(text) = clipboard.wait_for_text() {
            let normalized = text.replace("\r\n", "\n");
            let _ = app.state.borrow_mut().type_text(&normalized);
        }
        Outcome::Edited(None)
    } else if ctrl && !alt && (kv == key::Home || kv == key::End) {
        let dir = if kv == key::Home {
            MoveDirection::DocumentStart
        } else {
            MoveDirection::DocumentEnd
        };
        app.state.borrow_mut().move_cursor(dir, shift);
        Outcome::Moved
    } else if !ctrl && !alt && (kv == key::Return || kv == key::KP_Enter) {
        let _ = app.state.borrow_mut().smart_enter();
        Outcome::Edited(None)
    } else if !ctrl && !alt && kv == key::BackSpace {
        let _ = app.state.borrow_mut().smart_backspace();
        Outcome::Edited(None)
    } else if !ctrl && !alt && (kv == key::Delete || kv == key::KP_Delete) {
        let _ = app.state.borrow_mut().delete_forward();
        Outcome::Edited(None)
    } else if (kv == key::ISO_Left_Tab || (kv == key::Tab && shift)) && !ctrl && !alt {
        let _ = app.state.borrow_mut().indent_lines(true);
        Outcome::Edited(None)
    } else if kv == key::Tab && !shift && !ctrl && !alt {
        let _ = app.state.borrow_mut().handle_tab_or_postfix();
        Outcome::Edited(None)
    } else if kv == key::Escape {
        app.code_sense.hide_all();
        if app.editor_find.is_open() {
            editor_find::close(app);
        } else {
            let mut wb = app.state.borrow_mut();
            if let Some(tab) = wb.active_tab_mut() {
                let head = tab.doc.cursors.primary().head;
                tab.doc.cursors = CursorSet::new(head);
                tab.doc.reset_selection_history();
            }
        }
        Outcome::Moved
    } else if !alt
        && matches!(
            kv,
            key::Left
                | key::Right
                | key::Up
                | key::Down
                | key::Home
                | key::End
                | key::KP_Left
                | key::KP_Right
                | key::KP_Up
                | key::KP_Down
        )
    {
        let dir = match kv {
            key::Left | key::KP_Left if ctrl => MoveDirection::WordLeft,
            key::Right | key::KP_Right if ctrl => MoveDirection::WordRight,
            key::Left | key::KP_Left => MoveDirection::Left,
            key::Right | key::KP_Right => MoveDirection::Right,
            key::Up | key::KP_Up => MoveDirection::Up,
            key::Down | key::KP_Down => MoveDirection::Down,
            key::Home => MoveDirection::LineStart,
            _ => MoveDirection::LineEnd,
        };
        let mut wb = app.state.borrow_mut();
        let by_row = matches!(dir, MoveDirection::Up | MoveDirection::Down)
            && app
                .editor
                .move_by_row(&mut wb, dir == MoveDirection::Up, shift);
        if !by_row {
            wb.move_cursor(dir, shift);
        }
        if let Some(tab) = wb.active_tab_mut() {
            tab.doc.reset_selection_history();
        }
        Outcome::Moved
    } else if !alt && (kv == key::Page_Up || kv == key::Page_Down) {
        let rows = app.editor.visible_rows().saturating_sub(2).max(1);
        let mut wb = app.state.borrow_mut();
        let dir = if kv == key::Page_Up {
            MoveDirection::Up
        } else {
            MoveDirection::Down
        };
        for _ in 0..rows {
            wb.move_cursor(dir, shift);
        }
        if !in_split {
            if let Some(tab) = wb.active_tab_mut() {
                let max = tab.doc.buffer.line_count().saturating_sub(1);
                tab.scroll_line = if kv == key::Page_Up {
                    tab.scroll_line.saturating_sub(rows)
                } else {
                    (tab.scroll_line + rows).min(max)
                };
            }
        }
        Outcome::Moved
    } else if !ctrl && !alt {
        // The input method sees printable keys first: dead keys, Compose sequences and CJK
        // input produce text through its `commit` signal (see `insert_committed_text`).
        if app.editor.im.filter_keypress(ev) {
            return glib::Propagation::Stop;
        }
        match kv.to_unicode() {
            Some(ch) if !ch.is_control() => {
                let mut wb = app.state.borrow_mut();
                let handled = wb.type_char_smart(ch).unwrap_or(false);
                if !handled {
                    let mut buf = [0u8; 4];
                    let _ = wb.type_text(ch.encode_utf8(&mut buf));
                }
                Outcome::Edited(Some(ch))
            }
            _ => Outcome::Ignored,
        }
    } else {
        Outcome::Ignored
    };

    match outcome {
        Outcome::Edited(typed_ch) => {
            app.after_edit();
            schedule_lsp_sync(app);
            if !in_split {
                if let Some(ch) = typed_ch {
                    maybe_auto_code_sense(app, ch);
                } else if app.code_sense.is_completion_open() {
                    // Keep completion list synced after Backspace!
                    completion::show_completion(app, 60, false);
                }
            }
            glib::Propagation::Stop
        }
        Outcome::Moved => {
            app.code_sense.hide_param_info();
            app.after_cursor_move(true);
            glib::Propagation::Stop
        }
        Outcome::Consumed => glib::Propagation::Stop,
        Outcome::Ignored => glib::Propagation::Proceed,
    }
}
