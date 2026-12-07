//! Headless UI scene-graph renderer & deterministic SVG/ASCII snapshot engine.
//!
//! Enables automated UI layout verification, visual snapshot diffing, and keyboard navigation
//! scenario tests in headless CI environments with zero display server required.

use serde::{Deserialize, Serialize};

use glcode_editor::{HighlightSpan, TokenKind};

use crate::layout::ComputedWorkbenchGeometry;
use crate::workbench::WorkbenchState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedEditorLine {
    pub line_1based: u32,
    pub text: String,
    pub has_run_marker: bool,
    pub spans: Vec<HighlightSpan>,
}

/// Complete serializable visual frame produced by the headless UI renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneFrame {
    pub viewport_w: u32,
    pub viewport_h: u32,
    pub theme_id: String,
    pub window_bg: String,
    pub editor_bg: String,
    pub accent: String,
    pub geometry: ComputedWorkbenchGeometry,
    pub title: String,
    pub tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub visible_lines: Vec<RenderedEditorLine>,
    pub search_modal_open: bool,
    pub search_hits_count: usize,
    pub status_text: String,
}

/// Renders a deterministic `SceneFrame` snapshot of `wb` at `(viewport_w, viewport_h)`.
pub fn render_headless_frame(wb: &WorkbenchState, viewport_w: u32, viewport_h: u32) -> SceneFrame {
    let geometry = wb.layout.compute_geometry(viewport_w, viewport_h);
    let max_lines = (geometry.editor_primary.height / 20).max(1) as usize;
    let markers = wb.active_file_run_markers();

    let mut visible_lines = Vec::new();
    if let Some(tab) = wb.active_tab() {
        let total = tab.doc.buffer.line_count();
        let start = tab.scroll_line.min(total);
        let end = (start + max_lines).min(total);
        for line0 in start..end {
            let line1 = line0 as u32 + 1;
            let raw = tab.doc.buffer.line(line0);
            let clean = raw.trim_end_matches(['\r', '\n']).to_string();
            let spans = tab.doc.highlight_line(line0);
            let has_run_marker = markers.iter().any(|m| m.line == line1);
            visible_lines.push(RenderedEditorLine {
                line_1based: line1,
                text: clean,
                has_run_marker,
                spans,
            });
        }
    }

    SceneFrame {
        viewport_w,
        viewport_h,
        theme_id: wb.theme.id.clone(),
        window_bg: wb.theme.ui.window_bg.clone(),
        editor_bg: wb.theme.ui.editor_bg.clone(),
        accent: wb.theme.ui.accent.clone(),
        geometry,
        title: format!("GLCode — {}", wb.detection.name),
        tabs: wb.open_tabs.iter().map(|t| t.rel_path.clone()).collect(),
        active_tab: wb.active_tab().map(|t| t.rel_path.clone()),
        visible_lines,
        search_modal_open: wb.search_modal.open,
        search_hits_count: wb
            .search_modal
            .response
            .as_ref()
            .map(|r| r.hits.len())
            .unwrap_or(0),
        status_text: wb.status_message.clone(),
    }
}

/// Renders a deterministic visual SVG snapshot of `frame` for golden UI regression testing.
pub fn render_scene_svg(frame: &SceneFrame) -> String {
    let g = &frame.geometry;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}">"#,
        frame.viewport_w, frame.viewport_h, frame.viewport_w, frame.viewport_h
    );
    svg.push_str(&format!(
        r#"<rect x="0" y="0" width="{}" height="{}" fill="{}"/>"#,
        frame.viewport_w, frame.viewport_h, frame.window_bg
    ));
    svg.push_str(&format!(
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{}" stroke="{}"/>"#,
        g.editor_primary.x,
        g.editor_primary.y,
        g.editor_primary.width,
        g.editor_primary.height,
        frame.editor_bg,
        frame.accent
    ));
    if let Some(left) = g.left_dock {
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{}" opacity="0.85"/>"#,
            left.x, left.y, left.width, left.height, frame.window_bg
        ));
    }
    if let Some(bottom) = g.bottom_dock {
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{}" opacity="0.9"/>"#,
            bottom.x, bottom.y, bottom.width, bottom.height, frame.window_bg
        ));
    }
    for (idx, line) in frame.visible_lines.iter().take(30).enumerate() {
        let y = g.editor_primary.y + 24 + (idx as u32 * 18);
        let escaped = xml_escape(&line.text);
        let has_kw = line.spans.iter().any(|s| s.kind == TokenKind::Keyword);
        let marker = if line.has_run_marker { "▶ " } else { "  " };
        svg.push_str(&format!(
            r#"<text x="{}" y="{y}" font-family="monospace" font-size="12" fill="{}">{}{:>3} {}</text>"#,
            g.editor_primary.x + 12,
            if has_kw { &frame.accent } else { "#E3E8F1" },
            marker,
            line.line_1based,
            escaped
        ));
    }
    if frame.search_modal_open {
        let mw = 560u32.min(frame.viewport_w.saturating_sub(40));
        let mx = (frame.viewport_w.saturating_sub(mw)) / 2;
        svg.push_str(&format!(
            r#"<rect x="{mx}" y="64" width="{mw}" height="280" rx="8" fill="{}" stroke="{}" stroke-width="2"/>"#,
            frame.window_bg, frame.accent
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// Compact ASCII summary snapshot for fast diffable CI regression assertions.
pub fn render_scene_ascii(frame: &SceneFrame) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "=== {} [theme={} {}x{}] ===\n",
        frame.title, frame.theme_id, frame.viewport_w, frame.viewport_h
    ));
    out.push_str(&format!(
        "TABS: {} | ACTIVE: {}\n",
        frame.tabs.join(", "),
        frame.active_tab.as_deref().unwrap_or("<none>")
    ));
    if frame.search_modal_open {
        out.push_str(&format!(
            "[MODAL: Search Everywhere ({} hits)]\n",
            frame.search_hits_count
        ));
    }
    for line in frame.visible_lines.iter().take(12) {
        let m = if line.has_run_marker { '>' } else { ' ' };
        out.push_str(&format!("{m}{:>4} | {}\n", line.line_1based, line.text));
    }
    out.push_str(&format!("STATUS: {}\n", frame.status_text));
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
