//! Backend-agnostic layout, pan/zoom viewport, and navigation minimap geometry
//! for GLCode's interactive Entity-Relationship (ER) diagram viewer.

use glcode_db::ErDiagram;

/// Minimum allowed zoom level (15%).
pub const ER_MIN_ZOOM: f64 = 0.15;
/// Maximum allowed zoom level (300%).
pub const ER_MAX_ZOOM: f64 = 3.0;
/// Clean discrete zoom stops used by +/- toolbar buttons and keyboard shortcuts.
pub const ER_ZOOM_PRESETS: &[f64] = &[
    0.15, 0.25, 0.35, 0.50, 0.67, 0.75, 0.90, 1.0, 1.15, 1.25, 1.50, 1.75, 2.0, 2.5, 3.0,
];

pub const ER_CARD_WIDTH: f64 = 256.0;
pub const ER_CARD_HEADER_H: f64 = 30.0;
pub const ER_CARD_ROW_H: f64 = 20.0;
pub const ER_CARD_GAP_X: f64 = 80.0;
pub const ER_CARD_GAP_Y: f64 = 64.0;
pub const ER_WORLD_PAD: f64 = 48.0;

/// Axis-aligned rectangle of a single table card in ER diagram world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErCardRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl ErCardRect {
    pub fn contains(&self, wx: f64, wy: f64) -> bool {
        wx >= self.x && wx <= self.x + self.w && wy >= self.y && wy <= self.y + self.h
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn intersects(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> bool {
        self.x + self.w >= x0 && self.x <= x1 && self.y + self.h >= y0 && self.y <= y1
    }
}

/// Precomputed world-space layout for all table cards in an [`ErDiagram`].
#[derive(Debug, Clone)]
pub struct ErLayout {
    pub rects: Vec<ErCardRect>,
    pub world_w: f64,
    pub world_h: f64,
}

impl ErLayout {
    /// Computes a clean aspect-balanced grid layout for the tables in `er`.
    pub fn compute(er: &ErDiagram) -> Self {
        let count = er.nodes.len();
        if count == 0 {
            return Self {
                rects: Vec::new(),
                world_w: 800.0,
                world_h: 520.0,
            };
        }

        // Slightly wider than square so diagrams fit widescreen IDE windows comfortably.
        let cols_per_row = (((count as f64) * 1.35).sqrt().ceil() as usize).clamp(1, count);
        let rows = count.div_ceil(cols_per_row);
        let mut row_tops = vec![ER_WORLD_PAD; rows + 1];

        for (i, node) in er.nodes.iter().enumerate() {
            let r = i / cols_per_row;
            let h = Self::card_height(node.columns.len());
            let next_y = row_tops[r] + h + ER_CARD_GAP_Y;
            if next_y > row_tops[r + 1] {
                row_tops[r + 1] = next_y;
            }
        }

        let mut rects = Vec::with_capacity(count);
        let mut max_right = 0.0f64;
        let mut max_bottom = 0.0f64;
        for (i, node) in er.nodes.iter().enumerate() {
            let r = i / cols_per_row;
            let c = i % cols_per_row;
            let x = ER_WORLD_PAD + (c as f64) * (ER_CARD_WIDTH + ER_CARD_GAP_X);
            let y = row_tops[r];
            let h = Self::card_height(node.columns.len());
            max_right = max_right.max(x + ER_CARD_WIDTH);
            max_bottom = max_bottom.max(y + h);
            rects.push(ErCardRect {
                x,
                y,
                w: ER_CARD_WIDTH,
                h,
            });
        }

        Self {
            rects,
            world_w: (max_right + ER_WORLD_PAD).max(360.0),
            world_h: (max_bottom + ER_WORLD_PAD).max(260.0),
        }
    }

    pub fn card_height(column_count: usize) -> f64 {
        ER_CARD_HEADER_H + (column_count.max(1) as f64) * ER_CARD_ROW_H + 12.0
    }

    /// Returns the index of the table card under world coordinate `(wx, wy)`, if any.
    pub fn hit_test(&self, wx: f64, wy: f64) -> Option<usize> {
        self.rects.iter().rposition(|r| r.contains(wx, wy))
    }
}

/// Interactive pan + zoom camera for an ER diagram canvas.
///
/// Transform between world `(wx, wy)` and screen `(sx, sy)` is:
/// `sx = wx * zoom + pan_x`, `sy = wy * zoom + pan_y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErViewport {
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
}

impl Default for ErViewport {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
        }
    }
}

impl ErViewport {
    pub fn zoom_percent(&self) -> i32 {
        (self.zoom * 100.0).round() as i32
    }

    pub fn world_to_screen(&self, wx: f64, wy: f64) -> (f64, f64) {
        (wx * self.zoom + self.pan_x, wy * self.zoom + self.pan_y)
    }

    pub fn screen_to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        let z = self.zoom.max(ER_MIN_ZOOM);
        ((sx - self.pan_x) / z, (sy - self.pan_y) / z)
    }

    /// Returns `(x0, y0, x1, y1)` of the currently visible rectangle in world coordinates.
    pub fn visible_world_rect(&self, canvas_w: f64, canvas_h: f64) -> (f64, f64, f64, f64) {
        let (x0, y0) = self.screen_to_world(0.0, 0.0);
        let (x1, y1) = self.screen_to_world(canvas_w.max(1.0), canvas_h.max(1.0));
        (x0, y0, x1, y1)
    }

    /// Keeps pan bounded so any world point can still be centered (even clear of the
    /// bottom-right minimap), while preventing the diagram from being lost off-screen.
    pub fn clamp_pan(&mut self, canvas_w: f64, canvas_h: f64, world_w: f64, world_h: f64) {
        let cw = canvas_w.max(1.0);
        let ch = canvas_h.max(1.0);
        let ww = world_w.max(1.0) * self.zoom;
        let wh = world_h.max(1.0) * self.zoom;

        let min_x = cw * 0.25 - ww;
        let max_x = cw * 0.75;
        let min_y = ch * 0.25 - wh;
        let max_y = ch * 0.75;

        self.pan_x = self.pan_x.clamp(min_x, max_x);
        self.pan_y = self.pan_y.clamp(min_y, max_y);
    }

    /// Sets zoom to `target_zoom` (clamped to `[ER_MIN_ZOOM, ER_MAX_ZOOM]`) while keeping
    /// the world coordinate under screen point `(anchor_sx, anchor_sy)` fixed in place.
    #[allow(clippy::too_many_arguments)]
    pub fn set_zoom_around(
        &mut self,
        target_zoom: f64,
        anchor_sx: f64,
        anchor_sy: f64,
        canvas_w: f64,
        canvas_h: f64,
        world_w: f64,
        world_h: f64,
    ) {
        let new_zoom = target_zoom.clamp(ER_MIN_ZOOM, ER_MAX_ZOOM);
        let (anchor_wx, anchor_wy) = self.screen_to_world(anchor_sx, anchor_sy);
        self.zoom = new_zoom;
        self.pan_x = anchor_sx - anchor_wx * self.zoom;
        self.pan_y = anchor_sy - anchor_wy * self.zoom;
        self.clamp_pan(canvas_w, canvas_h, world_w, world_h);
    }

    /// Multiplies current zoom by `factor` anchored at `(anchor_sx, anchor_sy)`.
    #[allow(clippy::too_many_arguments)]
    pub fn zoom_by_factor(
        &mut self,
        factor: f64,
        anchor_sx: f64,
        anchor_sy: f64,
        canvas_w: f64,
        canvas_h: f64,
        world_w: f64,
        world_h: f64,
    ) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.set_zoom_around(
            self.zoom * factor,
            anchor_sx,
            anchor_sy,
            canvas_w,
            canvas_h,
            world_w,
            world_h,
        );
    }

    /// Steps to the next higher or lower discrete preset in [`ER_ZOOM_PRESETS`].
    #[allow(clippy::too_many_arguments)]
    pub fn step_zoom(
        &mut self,
        zoom_in: bool,
        anchor_sx: f64,
        anchor_sy: f64,
        canvas_w: f64,
        canvas_h: f64,
        world_w: f64,
        world_h: f64,
    ) {
        let eps = 0.015;
        let next = if zoom_in {
            ER_ZOOM_PRESETS
                .iter()
                .copied()
                .find(|&p| p > self.zoom + eps)
                .unwrap_or(ER_MAX_ZOOM)
        } else {
            ER_ZOOM_PRESETS
                .iter()
                .rev()
                .copied()
                .find(|&p| p < self.zoom - eps)
                .unwrap_or(ER_MIN_ZOOM)
        };
        self.set_zoom_around(
            next, anchor_sx, anchor_sy, canvas_w, canvas_h, world_w, world_h,
        );
    }

    /// Fits the entire diagram into `(canvas_w, canvas_h)` with comfortable padding and
    /// centers it, capping the resulting zoom at `max_zoom`.
    pub fn fit_to_view(
        &mut self,
        canvas_w: f64,
        canvas_h: f64,
        world_w: f64,
        world_h: f64,
        max_zoom: f64,
    ) {
        let cw = canvas_w.max(1.0);
        let ch = canvas_h.max(1.0);
        let ww = world_w.max(1.0);
        let wh = world_h.max(1.0);

        let pad = 28.0;
        let avail_w = (cw - pad * 2.0).max(40.0);
        let avail_h = (ch - pad * 2.0).max(40.0);
        let fit = (avail_w / ww).min(avail_h / wh);
        self.zoom = fit.clamp(ER_MIN_ZOOM, max_zoom.clamp(ER_MIN_ZOOM, ER_MAX_ZOOM));
        self.pan_x = (cw - ww * self.zoom) * 0.5;
        self.pan_y = (ch - wh * self.zoom) * 0.5;
        self.clamp_pan(cw, ch, ww, wh);
    }

    /// Centers the viewport on world coordinate `(wx, wy)`.
    pub fn center_on_world(
        &mut self,
        wx: f64,
        wy: f64,
        canvas_w: f64,
        canvas_h: f64,
        world_w: f64,
        world_h: f64,
    ) {
        self.pan_x = canvas_w * 0.5 - wx * self.zoom;
        self.pan_y = canvas_h * 0.5 - wy * self.zoom;
        self.clamp_pan(canvas_w, canvas_h, world_w, world_h);
    }

    /// Translates the viewport by `(dx, dy)` screen pixels.
    pub fn pan_by(
        &mut self,
        dx: f64,
        dy: f64,
        canvas_w: f64,
        canvas_h: f64,
        world_w: f64,
        world_h: f64,
    ) {
        self.pan_x += dx;
        self.pan_y += dy;
        self.clamp_pan(canvas_w, canvas_h, world_w, world_h);
    }
}

/// Geometry and coordinate mapping for the floating ER navigation minimap overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErMinimapGeometry {
    /// Outer panel rectangle in screen pixels.
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Inner drawable content rectangle in screen pixels.
    pub inner_x: f64,
    pub inner_y: f64,
    pub inner_w: f64,
    pub inner_h: f64,
    /// Uniform scale factor mapping world units to minimap pixels.
    pub scale: f64,
    /// Screen-pixel origin where world `(0, 0)` maps inside the minimap.
    pub content_x: f64,
    pub content_y: f64,
    /// Rendered dimensions of `(world_w, world_h)` inside the minimap.
    pub content_w: f64,
    pub content_h: f64,
}

impl ErMinimapGeometry {
    /// Computes the bottom-right floating minimap placement for the given canvas & world.
    /// Returns `None` if the canvas is too small to display the minimap cleanly.
    pub fn compute(canvas_w: f64, canvas_h: f64, world_w: f64, world_h: f64) -> Option<Self> {
        if canvas_w < 260.0 || canvas_h < 200.0 {
            return None;
        }
        let margin = 14.0;
        let pad = 8.0;
        let header_h = 18.0;

        let w = 224.0f64.min(canvas_w * 0.30).max(128.0);
        let h = 156.0f64.min(canvas_h * 0.30).max(96.0);
        let x = (canvas_w - w - margin).max(margin);
        let y = (canvas_h - h - margin).max(margin);

        let inner_x = x + pad;
        let inner_y = y + header_h + pad * 0.5;
        let inner_w = (w - pad * 2.0).max(24.0);
        let inner_h = (h - header_h - pad * 1.5).max(24.0);

        let ww = world_w.max(1.0);
        let wh = world_h.max(1.0);
        let scale = (inner_w / ww).min(inner_h / wh);
        let content_w = ww * scale;
        let content_h = wh * scale;
        let content_x = inner_x + (inner_w - content_w) * 0.5;
        let content_y = inner_y + (inner_h - content_h) * 0.5;

        Some(Self {
            x,
            y,
            w,
            h,
            inner_x,
            inner_y,
            inner_w,
            inner_h,
            scale,
            content_x,
            content_y,
            content_w,
            content_h,
        })
    }

    pub fn contains(&self, sx: f64, sy: f64) -> bool {
        sx >= self.x && sx <= self.x + self.w && sy >= self.y && sy <= self.y + self.h
    }

    pub fn world_to_minimap(&self, wx: f64, wy: f64) -> (f64, f64) {
        (
            self.content_x + wx * self.scale,
            self.content_y + wy * self.scale,
        )
    }

    pub fn minimap_to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        let s = self.scale.max(1e-6);
        ((sx - self.content_x) / s, (sy - self.content_y) / s)
    }

    /// Projects the live visible viewport into screen-pixel coordinates `(rx, ry, rw, rh)`
    /// clamped inside the minimap inner area with a minimum grabbable size.
    pub fn viewport_rect(
        &self,
        vp: &ErViewport,
        canvas_w: f64,
        canvas_h: f64,
    ) -> (f64, f64, f64, f64) {
        let (wx0, wy0, wx1, wy1) = vp.visible_world_rect(canvas_w, canvas_h);
        let (mut mx0, mut my0) = self.world_to_minimap(wx0, wy0);
        let (mut mx1, mut my1) = self.world_to_minimap(wx1, wy1);

        let min_x = self.inner_x;
        let max_x = self.inner_x + self.inner_w;
        let min_y = self.inner_y;
        let max_y = self.inner_y + self.inner_h;

        mx0 = mx0.clamp(min_x, max_x);
        mx1 = mx1.clamp(min_x, max_x);
        my0 = my0.clamp(min_y, max_y);
        my1 = my1.clamp(min_y, max_y);

        let min_w = 10.0f64.min(self.inner_w);
        let min_h = 8.0f64.min(self.inner_h);
        let mut rw = mx1 - mx0;
        let mut rh = my1 - my0;

        if rw < min_w {
            let cx = (mx0 + mx1) * 0.5;
            mx0 = (cx - min_w * 0.5).clamp(min_x, max_x - min_w);
            rw = min_w;
        }
        if rh < min_h {
            let cy = (my0 + my1) * 0.5;
            my0 = (cy - min_h * 0.5).clamp(min_y, max_y - min_h);
            rh = min_h;
        }

        (mx0, my0, rw, rh)
    }

    pub fn viewport_contains(
        &self,
        vp: &ErViewport,
        canvas_w: f64,
        canvas_h: f64,
        sx: f64,
        sy: f64,
    ) -> bool {
        let (rx, ry, rw, rh) = self.viewport_rect(vp, canvas_w, canvas_h);
        sx >= rx && sx <= rx + rw && sy >= ry && sy <= ry + rh
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_db::{ErColumn, ErNode};

    fn sample_diagram(n: usize) -> ErDiagram {
        let nodes = (0..n)
            .map(|i| ErNode {
                id: format!("public.t{i}"),
                schema: "public".into(),
                table_name: format!("table_{i}"),
                columns: vec![
                    ErColumn {
                        name: "id".into(),
                        data_type: "bigint".into(),
                        is_primary_key: true,
                        is_foreign_key: false,
                        nullable: false,
                    },
                    ErColumn {
                        name: "name".into(),
                        data_type: "text".into(),
                        is_primary_key: false,
                        is_foreign_key: false,
                        nullable: false,
                    },
                ],
                primary_key: vec!["id".into()],
            })
            .collect();
        ErDiagram {
            nodes,
            edges: Vec::new(),
        }
    }

    #[test]
    fn layout_places_cards_without_overlap_and_hit_tests() {
        let er = sample_diagram(9);
        let layout = ErLayout::compute(&er);
        assert_eq!(layout.rects.len(), 9);
        for (i, a) in layout.rects.iter().enumerate() {
            let (cx, cy) = a.center();
            assert_eq!(layout.hit_test(cx, cy), Some(i));
            for (j, b) in layout.rects.iter().enumerate() {
                if i == j {
                    continue;
                }
                assert!(
                    !a.intersects(b.x, b.y, b.x + b.w, b.y + b.h),
                    "cards {i} and {j} must not overlap"
                );
            }
        }
    }

    #[test]
    fn zoom_around_cursor_keeps_world_point_stationary() {
        let mut vp = ErViewport::default();
        let (cw, ch, ww, wh) = (1000.0, 700.0, 2400.0, 1800.0);
        vp.center_on_world(900.0, 600.0, cw, ch, ww, wh);

        let anchor = (320.0, 240.0);
        let before_world = vp.screen_to_world(anchor.0, anchor.1);
        vp.zoom_by_factor(1.5, anchor.0, anchor.1, cw, ch, ww, wh);
        let after_world = vp.screen_to_world(anchor.0, anchor.1);

        assert!((before_world.0 - after_world.0).abs() < 1e-6);
        assert!((before_world.1 - after_world.1).abs() < 1e-6);
        assert_eq!(vp.zoom_percent(), 150);

        // Step zoom respects bounds and presets
        vp.step_zoom(true, 500.0, 350.0, cw, ch, ww, wh);
        assert_eq!(vp.zoom_percent(), 175);
        vp.step_zoom(false, 500.0, 350.0, cw, ch, ww, wh);
        assert_eq!(vp.zoom_percent(), 150);
    }

    #[test]
    fn fit_to_view_shows_entire_large_schema() {
        let mut vp = ErViewport::default();
        let (cw, ch, ww, wh) = (1000.0, 640.0, 3000.0, 2000.0);
        vp.fit_to_view(cw, ch, ww, wh, 1.0);

        assert!(vp.zoom >= ER_MIN_ZOOM && vp.zoom < 1.0);
        let (x0, y0, x1, y1) = vp.visible_world_rect(cw, ch);
        assert!(x0 <= 0.0 && y0 <= 0.0);
        assert!(x1 >= ww && y1 >= wh);
    }

    #[test]
    fn minimap_roundtrips_coordinates_and_tracks_viewport() {
        let (cw, ch, ww, wh) = (1100.0, 720.0, 2400.0, 1600.0);
        let mm = ErMinimapGeometry::compute(cw, ch, ww, wh).expect("minimap must fit");
        assert!(mm.contains(mm.x + 10.0, mm.y + 10.0));
        assert!(!mm.contains(5.0, 5.0));

        let (mx, my) = mm.world_to_minimap(1200.0, 800.0);
        let (wx, wy) = mm.minimap_to_world(mx, my);
        assert!((wx - 1200.0).abs() < 1e-6);
        assert!((wy - 800.0).abs() < 1e-6);

        let mut vp = ErViewport::default();
        vp.set_zoom_around(2.0, 550.0, 360.0, cw, ch, ww, wh);
        vp.center_on_world(1200.0, 800.0, cw, ch, ww, wh);
        let (rx, ry, rw, rh) = mm.viewport_rect(&vp, cw, ch);
        assert!(rw >= 10.0 && rh >= 8.0);
        assert!(mm.viewport_contains(&vp, cw, ch, rx + rw * 0.5, ry + rh * 0.5));

        // Tiny canvas gracefully hides minimap
        assert!(ErMinimapGeometry::compute(200.0, 150.0, ww, wh).is_none());
    }
}
