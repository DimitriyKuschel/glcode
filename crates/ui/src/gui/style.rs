//! Theme → GTK CSS bridge.
//!
//! The stock GTK theme (Adwaita & co.) paints buttons, entries and header bars with
//! `background-image` gradients and shadows that ignore plain `background-color`, which made
//! every control render as a white box with unreadable text. This stylesheet resets those
//! properties explicitly and rebuilds every widget from GLCode's own clean-room theme tokens.

use glcode_core::settings::Settings;
use glcode_core::themes::{Theme, ThemeAppearance};
use gtk::prelude::*;

/// RGB color in `0.0..=1.0`, convenient for Cairo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rgb(pub f64, pub f64, pub f64);

impl Rgb {
    pub fn hex(hex: &str) -> Self {
        let (r, g, b) = Theme::parse_hex_rgb(hex);
        Self(r, g, b)
    }

    pub fn set(self, cr: &cairo::Context) {
        cr.set_source_rgb(self.0, self.1, self.2);
    }

    pub fn set_alpha(self, cr: &cairo::Context, a: f64) {
        cr.set_source_rgba(self.0, self.1, self.2, a);
    }

    /// Linear blend towards `other` (`t = 0` → self, `t = 1` → other).
    pub fn mix(self, other: Rgb, t: f64) -> Rgb {
        Rgb(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
            self.2 + (other.2 - self.2) * t,
        )
    }

    pub fn luminance(self) -> f64 {
        0.2126 * self.0 + 0.7152 * self.1 + 0.0722 * self.2
    }

    pub fn to_pango(self) -> (u16, u16, u16) {
        let c = |v: f64| (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        (c(self.0), c(self.1), c(self.2))
    }

    pub fn to_hex(self) -> String {
        let c = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02X}{:02X}{:02X}", c(self.0), c(self.1), c(self.2))
    }
}

/// Text color that stays readable on top of `bg` (used for accent-filled buttons and pills).
pub(crate) fn on_color(bg: &str) -> &'static str {
    if Rgb::hex(bg).luminance() > 0.6 {
        "#111317"
    } else {
        "#FFFFFF"
    }
}

/// Distinct (theme independent) tint for file-type icons in trees, tabs and search results.
pub(crate) fn file_type_color(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower == "dockerfile" || lower.starts_with("compose.") || lower.starts_with("docker-compose")
    {
        return "#4AA3DF";
    }
    if lower == "makefile" {
        return "#B0A07A";
    }
    match lower.rsplit('.').next().unwrap_or("") {
        "go" | "mod" | "sum" => "#3FB6D3",
        "rs" => "#E0885B",
        "ts" | "tsx" | "mts" | "cts" => "#4B8FE8",
        "js" | "jsx" | "mjs" | "cjs" => "#E2BE45",
        "py" | "pyi" => "#5C9FE0",
        "php" => "#9A82E8",
        "java" | "kt" | "kts" => "#E5784F",
        "html" | "htm" | "vue" | "svelte" => "#E8694A",
        "css" | "scss" | "sass" | "less" => "#5A8FE8",
        "json" | "jsonc" => "#D6A84A",
        "yaml" | "yml" => "#C58AD6",
        "toml" | "ini" | "env" => "#A6B562",
        "md" | "markdown" | "txt" | "rst" => "#8EA3B8",
        "sql" => "#D68AC2",
        "sh" | "bash" | "zsh" | "fish" => "#79C080",
        "http" | "rest" => "#4FC1A6",
        "lock" => "#8A94A6",
        _ => "#8A94A6",
    }
}

/// Interface text size that the stylesheet's sizes are written for.
const BASE_UI_FONT_PX: f64 = 13.0;
pub(crate) const UI_FONT_SIZE_MIN: f32 = 8.0;
pub(crate) const UI_FONT_SIZE_MAX: f32 = 32.0;
/// Interface scale range: text, icons and spacing of menus, panels, tabs and dialogs.
pub(crate) const UI_SCALE_MIN: f64 = 0.8;
pub(crate) const UI_SCALE_MAX: f64 = 2.0;

/// Loads a stylesheet from [`theme_css`] and picks the light/dark GTK variant that matches the
/// theme's `appearance` (for dialogs we don't style).
pub(crate) fn load_theme_css(provider: &gtk::CssProvider, appearance: ThemeAppearance, css: &str) {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(appearance != ThemeAppearance::Light);
    }
    let _ = provider.load_from_data(css.as_bytes());
}

/// The theme stylesheet in the interface font from `settings`. Every text size in it scales
/// with `ui_font_size`; the editor and the terminal canvases have their own fonts.
pub(crate) fn theme_css(theme: &Theme, settings: &Settings) -> String {
    let css = build_css(theme, &css_font_family(&settings.ui_font));
    let scale = ui_scale(settings);
    let font = f64::from(ui_font_size(settings)) / BASE_UI_FONT_PX * scale;
    scale_lengths(&css, scale, font)
}

/// `ui_scale` within the range the Settings dialog offers; 1 if it is no number.
pub(crate) fn ui_scale(settings: &Settings) -> f64 {
    let scale = f64::from(settings.ui_scale);
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
    } else {
        1.0
    }
}

/// `ui_font_size` within the range the Settings dialog offers; the default if it is no size.
pub(crate) fn ui_font_size(settings: &Settings) -> f32 {
    let size = settings.ui_font_size;
    if size.is_finite() && size > 0.0 {
        size.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
    } else {
        BASE_UI_FONT_PX as f32
    }
}

/// A family list from `settings.toml` (`Inter, Ubuntu, Sans`) as a CSS `font-family` value.
/// Names are quoted, so a typed name cannot break the stylesheet, which GTK would then drop
/// as a whole; `sans-serif` comes last for characters the listed fonts lack.
fn css_font_family(list: &str) -> String {
    const GENERIC: [&str; 5] = ["sans-serif", "serif", "monospace", "cursive", "fantasy"];
    let mut families: Vec<String> = list
        .split(',')
        .map(|name| name.trim().replace(char::is_control, ""))
        .filter(|name| !name.is_empty())
        .map(|name| {
            let lower = name.to_ascii_lowercase();
            if GENERIC.contains(&lower.as_str()) {
                lower
            } else {
                format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect();
    if !families.iter().any(|f| f == "sans-serif") {
        families.push("sans-serif".into());
    }
    families.join(", ")
}

/// Multiplies the pixel lengths of `css`: font sizes by `font` (to 1/100 px), other lengths
/// (padding, margins, minimum sizes, borders) by `length`, rounded to whole pixels and at least
/// 1 px when they were not 0.
fn scale_lengths(css: &str, length: f64, font: f64) -> String {
    let mut out = String::with_capacity(css.len());
    let (mut from, mut copied) = (0, 0);
    while let Some(found) = css[from..].find("px") {
        let px = from + found;
        from = px + 2;
        let start = css[..px]
            .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
            .len();
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if css[..start].ends_with(word) || css[px + 2..].starts_with(word) {
            continue;
        }
        let Ok(value) = css[start..px].parse::<f64>() else {
            continue;
        };
        let declaration = css[..start].rfind([';', '{']).map_or(0, |i| i + 1);
        let property = css[declaration..start]
            .split(':')
            .next()
            .unwrap_or("")
            .trim();
        let scaled = if property == "font-size" {
            (value * font * 100.0).round() / 100.0
        } else if length == 1.0 || value == 0.0 || property == "font-family" {
            // A font may be named like `Pixel 8px`.
            continue;
        } else {
            (value * length).round().max(1.0)
        };
        out.push_str(&css[copied..start]);
        out.push_str(&scaled.to_string());
        copied = px;
    }
    out.push_str(&css[copied..]);
    out
}

fn build_css(theme: &Theme, ui_family: &str) -> String {
    let u = &theme.ui;
    let fg = Rgb::hex(&u.text_primary);
    let panel = Rgb::hex(&u.panel_bg);
    let editor = Rgb::hex(&u.editor_bg);
    let light = theme.appearance == ThemeAppearance::Light;

    // Derived surfaces: hover/pressed states are blends of the panel and the text color so they
    // work for every palette (dark, light and high-contrast) without per-theme tuning.
    let hover = panel.mix(fg, if light { 0.06 } else { 0.08 }).to_hex();
    let pressed = panel.mix(fg, if light { 0.11 } else { 0.14 }).to_hex();
    let raised = if light {
        editor.to_hex()
    } else {
        panel.mix(fg, 0.04).to_hex()
    };
    let popover_bg = if light {
        editor.to_hex()
    } else {
        panel.mix(fg, 0.03).to_hex()
    };
    let shadow = if light {
        "rgba(20, 30, 50, 0.18)"
    } else {
        "rgba(0, 0, 0, 0.55)"
    };
    let on_accent = on_color(&u.accent);
    let banner_bg = Rgb::hex(&u.panel_bg)
        .mix(Rgb::hex(&u.warning), 0.16)
        .to_hex();
    let mono = theme_mono_family();

    format!(
        r#"
@define-color glc_window {window_bg};
@define-color glc_panel {panel_bg};
@define-color glc_editor {editor_bg};
@define-color glc_border {border};
@define-color glc_fg {fg_hex};
@define-color glc_muted {muted};
@define-color glc_accent {accent};
@define-color glc_selection {selection};
@define-color glc_hover {hover};
@define-color glc_pressed {pressed};
@define-color glc_raised {raised};
@define-color glc_error {error};
@define-color glc_warning {warning};
@define-color glc_success {success};
@define-color glc_info {info};

/* ---------- global reset of stock-theme gradients, shadows and outlines ---------- */
* {{
    background-image: none;
    box-shadow: none;
    text-shadow: none;
    -gtk-icon-shadow: none;
    outline-color: alpha(@glc_accent, 0.6);
    outline-width: 1px;
    outline-offset: -2px;
}}
window, dialog, .background {{
    background-color: @glc_window;
    color: @glc_fg;
    font-family: {ui_family};
    font-size: 13px;
}}
label {{ color: inherit; }}
label:disabled {{ color: alpha(@glc_muted, 0.6); }}
label selection {{ background-color: @glc_selection; color: @glc_fg; }}
.monospace, .glc-mono {{ font-family: {mono}; font-size: 12.5px; }}
.glc-muted {{ color: @glc_muted; }}
.glc-small {{ font-size: 11.5px; }}
.glc-bold {{ font-weight: 600; }}
.glc-section-title {{
    color: @glc_muted;
    font-size: 11px;
    font-weight: 700;
}}

/* ---------- header bar (main toolbar lives in the title bar) ---------- */
headerbar, headerbar:backdrop, .titlebar {{
    background-color: @glc_window;
    border: none;
    border-bottom: 1px solid @glc_border;
    border-radius: 0;
    min-height: 40px;
    padding: 0 6px;
    color: @glc_fg;
}}
headerbar .title {{ font-weight: 600; }}
headerbar button.titlebutton {{
    padding: 4px;
    min-width: 24px;
    min-height: 24px;
    border-radius: 6px;
    color: @glc_muted;
}}
headerbar button.titlebutton:hover {{ background-color: @glc_hover; color: @glc_fg; }}
headerbar separator {{ background-color: transparent; }}

/* ---------- buttons ---------- */
button {{
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    color: @glc_fg;
    padding: 3px 8px;
    min-height: 22px;
    min-width: 16px;
    transition: background-color 120ms ease-out;
}}
button:hover {{ background-color: @glc_hover; }}
button:active, button:checked {{ background-color: @glc_pressed; }}
button:disabled {{ color: alpha(@glc_muted, 0.55); background-color: transparent; }}
button:disabled image {{ opacity: 0.35; }}
button:focus {{ outline-style: none; }}
button.glc-outline {{ border-color: @glc_border; background-color: @glc_raised; }}
button.glc-outline:hover {{ background-color: @glc_hover; }}
button.glc-accent {{
    background-color: @glc_accent;
    border-color: @glc_accent;
    color: {on_accent};
    font-weight: 600;
}}
button.glc-accent label {{ color: {on_accent}; }}
button.glc-accent:hover {{ background-color: shade(@glc_accent, 1.08); }}
button.glc-accent:active {{ background-color: shade(@glc_accent, 0.92); }}
button.glc-icon {{ padding: 4px; min-width: 18px; min-height: 18px; }}
button.glc-icon.glc-active {{ background-color: alpha(@glc_accent, 0.2); }}
button.glc-run:hover {{ background-color: alpha(@glc_success, 0.16); }}
button.glc-tiny {{ padding: 1px; min-width: 14px; min-height: 14px; border-radius: 4px; }}

/* toolbar "search everywhere" pseudo field */
button.glc-search-field {{
    background-color: @glc_raised;
    border: 1px solid @glc_border;
    border-radius: 7px;
    padding: 2px 10px;
    min-width: 360px;
    color: @glc_muted;
}}
button.glc-search-field:hover {{ border-color: alpha(@glc_accent, 0.6); background-color: @glc_raised; }}
.glc-kbd {{
    color: @glc_muted;
    font-size: 11px;
    border: 1px solid @glc_border;
    border-radius: 4px;
    padding: 0 5px;
}}

/* project / branch widgets in the header */
button.glc-header-widget {{ padding: 3px 8px; font-weight: 600; }}
.glc-logo {{
    background-color: @glc_accent;
    color: {on_accent};
    border-radius: 6px;
    font-size: 10px;
    font-weight: 800;
    padding: 2px 4px;
}}

/* ---------- entries & text views ---------- */
entry {{
    background-color: @glc_editor;
    color: @glc_fg;
    border: 1px solid @glc_border;
    border-radius: 6px;
    padding: 4px 8px;
    min-height: 24px;
    caret-color: @glc_accent;
}}
entry:focus {{ border-color: @glc_accent; box-shadow: 0 0 0 2px alpha(@glc_accent, 0.22); }}
entry:disabled {{ color: alpha(@glc_muted, 0.6); }}
entry selection {{ background-color: @glc_selection; color: @glc_fg; }}
entry image {{ color: @glc_muted; }}
textview, textview text {{ background-color: @glc_editor; color: @glc_fg; }}
textview text selection {{ background-color: @glc_selection; color: @glc_fg; }}
.glc-panel textview, .glc-panel textview text {{ background-color: @glc_panel; }}

/* ---------- combo boxes (run configuration selector, tree mode) ---------- */
combobox button, combobox button.combo {{
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 2px 6px;
    min-height: 22px;
}}
combobox button:hover {{ background-color: @glc_hover; }}
combobox arrow {{ color: @glc_muted; min-width: 12px; min-height: 12px; }}
combobox arrow:disabled {{ color: alpha(@glc_muted, 0.4); }}
combobox cellview {{ color: @glc_fg; }}
.glc-run-combo button {{ font-weight: 600; }}

/* ---------- menus, popovers, tooltips ---------- */
/* Menus keep zero horizontal padding: GTK offsets submenus by the menu's side padding, and
   Wayland compositors (mutter) dismiss a submenu that ends up detached from its parent menu.
   The inset look comes from item margins instead. */
menu, .menu, .context-menu {{
    background-color: {popover_bg};
    border: 1px solid @glc_border;
    border-radius: 8px;
    padding: 4px 0;
    color: @glc_fg;
}}
menu menuitem, .menu menuitem {{ padding: 5px 10px; margin: 0 4px; border-radius: 5px; color: @glc_fg; }}
menu menuitem:hover, .menu menuitem:hover {{ background-color: @glc_selection; }}
menu menuitem label {{ color: inherit; }}
menu menuitem:disabled label {{ color: alpha(@glc_fg, 0.38); }}
menu menuitem:disabled image {{ opacity: 0.4; }}
menu menuitem arrow {{ color: @glc_muted; min-width: 14px; min-height: 14px; margin-left: 10px; }}
menu menuitem:hover arrow {{ color: @glc_fg; }}
menu separator {{ background-color: @glc_border; min-height: 1px; margin: 4px 8px; }}
menu .glc-accel {{ color: @glc_muted; margin-left: 28px; font-size: 12px; }}
menu menuitem:hover .glc-accel {{ color: alpha(@glc_fg, 0.7); }}
.glc-context-menu {{ min-width: 250px; }}

/* ---------- check boxes ---------- */
check {{
    min-width: 14px;
    min-height: 14px;
    border: 1px solid alpha(@glc_fg, 0.35);
    border-radius: 4px;
    background-color: @glc_editor;
    color: transparent;
    margin-right: 8px;
}}
check:hover {{ border-color: @glc_accent; }}
check:checked {{ background-color: @glc_accent; border-color: @glc_accent; color: {on_accent}; }}

/* ---------- dialogs (confirmations) ---------- */
messagedialog .titlebar, messagedialog headerbar {{ border-bottom: none; }}
messagedialog .dialog-action-area button, dialog .dialog-action-area button {{
    padding: 4px 14px;
    border: 1px solid @glc_border;
    background-color: @glc_raised;
}}
messagedialog {{ border: 1px solid @glc_border; }}
messagedialog .dialog-vbox {{ padding: 8px 10px 0 10px; }}
button.suggested-action, messagedialog .dialog-action-area button.suggested-action, dialog .dialog-action-area button.suggested-action {{
    background-color: @glc_accent; border-color: @glc_accent; color: {on_accent};
}}
button.suggested-action label {{ color: {on_accent}; font-weight: 600; }}
button.destructive-action, messagedialog .dialog-action-area button.destructive-action, dialog .dialog-action-area button.destructive-action {{
    background-color: @glc_error; border-color: @glc_error; color: #ffffff;
}}
button.destructive-action label {{ color: #ffffff; font-weight: 600; }}
button.suggested-action:hover, button.destructive-action:hover {{ opacity: 0.92; }}
popover, popover.background {{
    background-color: {popover_bg};
    border: 1px solid @glc_border;
    border-radius: 10px;
    padding: 6px;
    box-shadow: 0 8px 24px {shadow};
    color: @glc_fg;
}}
popover list, popover row {{ background-color: transparent; }}
popover row {{ border-radius: 6px; }}
tooltip, tooltip.background {{
    background-color: {popover_bg};
    border: 1px solid @glc_border;
    border-radius: 6px;
    color: @glc_fg;
}}
tooltip * {{ background-color: transparent; color: @glc_fg; }}

/* ---------- scrollbars ---------- */
scrollbar, scrollbar.overlay-indicator {{
    background-color: transparent;
    border: none;
}}
scrollbar slider {{
    background-color: alpha(@glc_fg, 0.22);
    border: 3px solid transparent;
    border-radius: 10px;
    min-width: 6px;
    min-height: 6px;
    background-clip: padding-box;
}}
scrollbar slider:hover {{ background-color: alpha(@glc_fg, 0.36); }}
scrollbar slider:active {{ background-color: alpha(@glc_fg, 0.5); }}
scrollbar.overlay-indicator:not(.dragging):not(.hovering) slider {{
    min-width: 4px; min-height: 4px; border-width: 2px; background-color: alpha(@glc_fg, 0.28);
}}
scrollbar button {{ min-width: 0; min-height: 0; padding: 0; border: none; }}
scrolledwindow, viewport {{ background-color: transparent; border: none; }}
scrolledwindow undershoot, scrolledwindow overshoot {{ background-color: transparent; }}

/* ---------- paned splitters: 1px hairline image inside the stock 8px grab padding ---------- */
paned > separator {{
    background-color: transparent;
    background-image: image(@glc_border);
    background-size: 1px 1px;
    min-width: 1px;
    min-height: 1px;
}}
paned > separator:hover {{ background-image: image(@glc_accent); }}

/* ---------- lists & trees ---------- */
list, listbox {{ background-color: transparent; color: @glc_fg; }}
row {{ background-color: transparent; border: none; outline-style: none; }}
row:hover {{ background-color: @glc_hover; }}
row:selected, row:selected:hover {{ background-color: @glc_selection; color: @glc_fg; }}
row:selected label {{ color: @glc_fg; }}
row:selected .glc-muted {{ color: @glc_muted; }}
treeview.view {{
    background-color: @glc_panel;
    color: @glc_fg;
    border: none;
}}
treeview.view:hover {{ background-color: @glc_hover; }}
treeview.view:selected, treeview.view:selected:focus {{ background-color: @glc_selection; color: @glc_fg; }}
treeview.view:drop(active) {{
    border: 1px solid @glc_accent;
    border-radius: 4px;
    box-shadow: inset 0 0 0 1px alpha(@glc_accent, 0.35);
}}
treeview.view.expander {{ color: @glc_muted; }}
treeview.view.expander:hover {{ color: @glc_fg; }}
treeview.view header button {{
    background-color: @glc_panel;
    border: none;
    border-right: 1px solid @glc_border;
    border-bottom: 1px solid @glc_border;
    border-radius: 0;
    color: @glc_muted;
    font-weight: 600;
    padding: 3px 8px;
}}
treeview.view.glc-grid {{ border-color: alpha(@glc_border, 0.8); }}

/* ---------- workbench chrome ---------- */
.glc-stripe {{
    background-color: @glc_window;
    border-right: 1px solid @glc_border;
}}
.glc-stripe.glc-stripe-right {{ border-right: none; border-left: 1px solid @glc_border; }}
.glc-stripe button {{ padding: 6px; border-radius: 7px; color: @glc_muted; }}
.glc-stripe button.glc-active {{ background-color: alpha(@glc_accent, 0.2); }}
.glc-stripe separator {{ background-color: @glc_border; min-height: 1px; margin: 4px 6px; }}

.glc-panel {{ background-color: @glc_panel; }}
.glc-panel-header {{ background-color: @glc_panel; }}
.glc-panel-title {{ font-weight: 600; }}

.glc-tabstrip {{ background-color: @glc_panel; border-bottom: 1px solid @glc_border; }}
.glc-tab {{
    background-color: transparent;
    border-top: 2px solid transparent;
    border-bottom: 2px solid transparent;
    color: @glc_muted;
}}
.glc-tab:hover {{ background-color: @glc_hover; }}
.glc-tab.glc-active {{
    background-color: @glc_editor;
    border-bottom-color: @glc_accent;
    color: @glc_fg;
}}
.glc-tab.glc-tab-pinned {{
    background-color: alpha(@glc_accent, 0.06);
}}
.glc-tab.glc-tab-pinned.glc-active {{
    background-color: @glc_editor;
}}
.glc-tab label {{ color: inherit; }}
.glc-tab .glc-dirty {{ color: @glc_accent; font-size: 10px; }}
.glc-tab-group-chip {{
    border-radius: 6px;
    margin: 5px 4px 5px 8px;
    color: @glc_fg;
}}
.glc-tab-group-chip-compact {{
    margin: 2px 3px 2px 6px;
}}
.glc-tab-group-chip:hover {{ opacity: 0.92; }}
.glc-tab-dragging {{ opacity: 0.45; }}
.glc-tab-drop-before {{ box-shadow: inset 2px 0 0 0 @glc_accent; }}
.glc-tab-drop-after {{ box-shadow: inset -2px 0 0 0 @glc_accent; }}
.glc-breadcrumbs {{
    background-color: @glc_editor;
    border-top: 2px solid transparent;
    border-bottom: 1px solid alpha(@glc_border, 0.55);
    min-height: 28px;
}}
.glc-breadcrumbs.glc-split-focused {{ border-top-color: @glc_accent; }}
.glc-breadcrumbs label {{ color: @glc_muted; font-size: 12px; }}
.glc-breadcrumbs label.glc-crumb-last {{ color: @glc_fg; }}
.glc-editor {{ background-color: @glc_editor; color: @glc_fg; }}

.glc-bottom-header {{ background-color: @glc_panel; border-top: 1px solid @glc_border; }}
.glc-bottom-tab {{ color: @glc_muted; padding: 2px 10px; }}
.glc-bottom-tab label {{ color: inherit; }}
.glc-bottom-tab.glc-active {{ color: @glc_fg; background-color: @glc_pressed; }}
.glc-term-bar {{
    background-color: @glc_panel;
    border-top: 1px solid @glc_border;
    border-bottom: 1px solid @glc_border;
    padding: 2px 6px;
}}
.glc-term-tab {{
    background-color: transparent;
    border-radius: 5px;
    border-top: 2px solid transparent;
    border-bottom: 2px solid transparent;
    color: @glc_muted;
}}
.glc-term-tab:hover {{ background-color: @glc_hover; color: @glc_fg; }}
.glc-term-tab.glc-active {{
    background-color: @glc_raised;
    border-bottom-color: @glc_accent;
    color: @glc_fg;
}}
.glc-term-tab.glc-tab-pinned {{
    background-color: alpha(@glc_accent, 0.08);
}}
.glc-term-tab.glc-tab-pinned.glc-active {{
    background-color: @glc_raised;
}}
.glc-term-tab label {{ color: inherit; font-size: 12px; }}
.glc-term-tab .glc-term-exited {{ color: @glc_warning; font-size: 10px; }}
.glc-count {{
    background-color: alpha(@glc_fg, 0.12);
    border-radius: 8px;
    padding: 0 6px;
    font-size: 10.5px;
    font-weight: 700;
}}
.glc-count.glc-error {{ background-color: alpha(@glc_error, 0.25); color: @glc_error; }}

.glc-status {{
    background-color: @glc_window;
    border-top: 1px solid @glc_border;
    color: @glc_muted;
    font-size: 12px;
}}
.glc-status label {{ color: @glc_muted; }}
.glc-status button {{ padding: 0 7px; min-height: 20px; border-radius: 4px; }}
.glc-status button label {{ color: @glc_muted; }}
.glc-status button:hover label {{ color: @glc_fg; }}

.glc-banner {{
    background-color: {banner_bg};
    border-bottom: 1px solid alpha(@glc_warning, 0.45);
}}
.glc-banner label {{ color: @glc_fg; }}

/* pills / badges */
.glc-pill {{
    border-radius: 9px;
    padding: 0 7px;
    font-size: 10.5px;
    font-weight: 700;
    background-color: alpha(@glc_fg, 0.1);
    color: @glc_fg;
}}
.glc-pill.glc-success {{ background-color: alpha(@glc_success, 0.2); color: @glc_success; }}
.glc-pill.glc-info {{ background-color: alpha(@glc_info, 0.2); color: @glc_info; }}
.glc-pill.glc-warning {{ background-color: alpha(@glc_warning, 0.22); color: @glc_warning; }}
.glc-pill.glc-error {{ background-color: alpha(@glc_error, 0.2); color: @glc_error; }}
.glc-pill.glc-accent {{ background-color: alpha(@glc_accent, 0.2); color: @glc_accent; }}
button.glc-pill-btn {{ padding: 0 8px; }}
button.glc-pill-btn label {{ color: @glc_warning; font-weight: 600; }}

/* empty states */
.glc-empty {{ color: @glc_muted; }}

/* ---------- Search Everywhere popup ---------- */
.glc-popup {{
    background-color: {popover_bg};
    border: 1px solid @glc_border;
    border-radius: 12px;
    box-shadow: 0 16px 40px {shadow};
}}
.glc-popup entry, .glc-popup entry:focus {{
    background-color: transparent;
    border: none;
    box-shadow: none;
    font-size: 15px;
    padding: 6px 4px;
}}
.glc-popup-header {{ border-bottom: 1px solid @glc_border; }}
.glc-popup-footer {{ border-top: 1px solid @glc_border; }}
.glc-popup row {{ border-radius: 6px; margin: 0 6px; }}
.glc-scope {{ color: @glc_muted; padding: 1px 9px; border-radius: 6px; }}
.glc-scope label {{ color: inherit; }}
.glc-scope.glc-active {{ background-color: alpha(@glc_accent, 0.18); color: @glc_accent; }}

/* name prompt (New File / Rename) */
.glc-prompt-title {{ font-weight: 700; }}
.glc-popup entry.glc-prompt-entry, .glc-popup entry.glc-prompt-entry:focus {{
    background-color: @glc_editor;
    border: 1px solid @glc_accent;
    border-radius: 6px;
    padding: 5px 8px;
    font-size: 13.5px;
}}
.glc-prompt-error, .glc-error-text {{ color: @glc_error; }}
.glc-prompt-error {{ font-size: 12px; }}

/* rename / move refactoring preview */
.glc-refactor-title {{ font-weight: 700; font-size: 15px; }}
.glc-refactor-scroll {{ border: 1px solid @glc_border; border-radius: 6px; background-color: @glc_editor; }}
treeview.view.glc-refactor-tree {{ background-color: @glc_editor; font-family: {mono}; font-size: 12.5px; }}
treeview.view.glc-refactor-tree:hover {{ background-color: transparent; }}
.glc-refactor-notes {{ padding: 8px 10px; border-radius: 6px; background-color: alpha(@glc_warning, 0.1); }}

/* Find in Files */
.glc-popup entry.glc-find-mask, .glc-popup entry.glc-find-mask:focus {{
    background-color: @glc_editor;
    border: 1px solid @glc_border;
    border-radius: 6px;
    padding: 1px 6px;
    min-height: 22px;
    font-size: 12px;
}}
.glc-popup entry.glc-find-mask:focus {{ border-color: @glc_accent; }}
button.glc-find-toggle {{
    padding: 0 6px;
    min-width: 22px;
    min-height: 22px;
    border-radius: 5px;
    font-family: {mono};
    font-size: 12px;
    color: @glc_muted;
}}
button.glc-find-toggle label {{ color: inherit; }}
button.glc-find-toggle:checked {{ background-color: alpha(@glc_accent, 0.2); color: @glc_accent; border-color: alpha(@glc_accent, 0.5); }}
.glc-find-line {{ font-family: {mono}; font-size: 12.5px; }}

/* ---------- welcome screen ---------- */
.glc-welcome-side {{ background-color: @glc_panel; border-right: 1px solid @glc_border; }}
.glc-welcome-side button {{ padding: 6px 10px; }}
.glc-welcome-side button.glc-active {{ background-color: alpha(@glc_accent, 0.18); }}
.glc-welcome-title {{ font-size: 20px; font-weight: 700; }}
.glc-avatar {{ border-radius: 8px; font-weight: 800; font-size: 13px; }}

/* ---------- Code Sense, In-File Find, Bookmarks & Refactoring ---------- */
.glc-editor-find {{
    background-color: @glc_panel;
    border-bottom: 1px solid @glc_border;
    padding: 4px 10px;
}}
.glc-editor-find entry {{
    background-color: @glc_editor;
    border: 1px solid @glc_border;
    border-radius: 5px;
    padding: 2px 7px;
    min-height: 24px;
    font-size: 12.5px;
    font-family: {mono};
}}
.glc-editor-find entry:focus {{ border-color: @glc_accent; }}

popover.glc-cs-pop {{
    background-color: {popover_bg};
    border: 1px solid @glc_border;
    border-radius: 8px;
    padding: 0;
    box-shadow: 0 10px 28px {shadow};
}}
.glc-cs-list row {{ padding: 2px 8px; border-radius: 4px; margin: 1px 4px; }}
.glc-cs-badge {{
    font-family: {mono};
    font-size: 11px;
    font-weight: 800;
    min-width: 20px;
    border-radius: 4px;
    padding: 0 4px;
}}
.glc-cs-doc {{
    background-color: @glc_panel;
    border-left: 1px solid @glc_border;
    padding: 8px 10px;
}}
.glc-param-pop label {{ font-family: {mono}; font-size: 12.5px; }}
.glc-hover-sig {{
    font-family: {mono};
    font-size: 12.5px;
    background-color: @glc_editor;
    border: 1px solid @glc_border;
    border-radius: 5px;
    padding: 6px 8px;
}}
.glc-refactor-conflicts {{
    padding: 8px 10px;
    border-radius: 6px;
    background-color: alpha(@glc_error, 0.12);
    border: 1px solid alpha(@glc_error, 0.35);
}}
.glc-mnemonic-btn {{
    min-width: 34px;
    min-height: 30px;
    padding: 2px 4px;
    border-radius: 6px;
    border: 1px solid @glc_border;
    font-family: {mono};
    font-weight: 700;
}}
.glc-mnemonic-btn.glc-mnemonic-used {{
    background-color: alpha(@glc_warning, 0.22);
    border-color: @glc_warning;
    color: @glc_warning;
}}
.glc-mnemonic-btn.glc-mnemonic-used label {{ color: inherit; }}
.glc-quick-num {{
    font-family: {mono};
    font-size: 11px;
    font-weight: 700;
    color: @glc_muted;
    min-width: 18px;
}}
.glc-split-header {{
    background-color: @glc_editor;
    border-bottom: 1px solid alpha(@glc_border, 0.55);
    border-top: 2px solid transparent;
    padding: 0 8px;
    min-height: 28px;
}}
.glc-split-header.glc-split-focused {{
    border-top-color: @glc_accent;
}}
.glc-split-header combobox button, .glc-split-header combobox button.combo {{
    padding: 0 4px;
    min-height: 20px;
    font-size: 12px;
}}
.glc-keymap-custom {{
    background-color: alpha(@glc_accent, 0.22);
    border-color: alpha(@glc_accent, 0.7);
    color: @glc_accent;
    font-weight: 700;
}}
.glc-keymap-capture {{
    background-color: @glc_editor;
    border: 2px solid @glc_accent;
    border-radius: 8px;
    padding: 14px 16px;
    font-family: {mono};
    font-size: 14px;
    font-weight: 700;
}}

/* ---------- Git Tool Window, Graph, Diff & Branch Switcher ---------- */
.glc-git-bar {{
    background-color: @glc_panel;
}}
entry.glc-git-filter {{
    min-height: 22px;
    padding: 1px 7px;
    font-size: 12px;
}}
.glc-diff-hunk-hdr {{
    background-color: alpha(@glc_info, 0.12);
    border-top: 1px solid @glc_border;
    border-bottom: 1px solid @glc_border;
    padding: 3px 10px;
}}
.glc-git-merge-card {{
    background-color: alpha(@glc_accent, 0.12);
    border: 1px solid alpha(@glc_accent, 0.35);
    border-radius: 6px;
    padding: 5px 8px;
}}
popover.glc-git-branch-pop {{
    padding: 6px;
}}
popover.glc-git-branch-pop button {{
    padding: 4px 8px;
    min-height: 22px;
    border-radius: 5px;
}}
popover.glc-gutter-diff-pop {{
    padding: 6px 8px;
}}
popover.glc-gutter-diff-pop button.glc-icon {{
    padding: 4px;
    min-width: 24px;
    min-height: 24px;
}}

/* ---------- Project Loading Splash & Status Bar Load/Memory Metrics ---------- */
window.glc-splash {{
    background-color: @glc_panel;
    border: 1px solid @glc_border;
    border-radius: 12px;
}}
.glc-splash-accent {{
    background-color: @glc_accent;
    min-height: 3px;
}}
.glc-splash-title {{
    font-size: 16px;
    font-weight: 700;
}}
.glc-splash-project {{
    font-size: 13.5px;
    font-weight: 600;
}}
progressbar trough {{
    background-color: alpha(@glc_fg, 0.12);
    border-radius: 4px;
    min-height: 6px;
    border: none;
}}
progressbar progress {{
    background-color: @glc_accent;
    border-radius: 4px;
    min-height: 6px;
    border: none;
}}
button.glc-load-badge {{
    background-color: alpha(@glc_accent, 0.16);
    border: 1px solid alpha(@glc_accent, 0.35);
    border-radius: 9px;
    padding: 0 8px;
    min-height: 18px;
}}
button.glc-load-badge label {{
    color: @glc_accent;
    font-weight: 600;
    font-size: 11.5px;
}}
button.glc-load-badge:hover {{
    background-color: alpha(@glc_accent, 0.24);
}}
button.glc-mem-btn {{
    padding: 0 7px;
    min-height: 20px;
    border-radius: 4px;
}}
button.glc-mem-btn label {{
    font-family: {mono};
    font-size: 11.5px;
}}

/* ---------- Run/Build Configurations Dialog ---------- */
.glc-rc-preview {{
    background-color: @glc_editor;
    border: 1px solid @glc_border;
    border-radius: 6px;
    padding: 6px 10px;
    font-family: {mono};
    font-size: 12px;
    color: @glc_fg;
}}
.glc-rc-sidebar {{
    background-color: @glc_panel;
    border-right: 1px solid @glc_border;
}}
.glc-rc-toolbar {{
    border-bottom: 1px solid @glc_border;
    padding: 4px 6px;
}}
.glc-run-header {{
    background-color: @glc_panel;
    border-bottom: 1px solid @glc_border;
    padding: 3px 8px;
}}
button.glc-stop:hover {{
    background-color: alpha(@glc_error, 0.18);
}}

/* ---------- Database Tool Window (DataGrip style) ---------- */
.glc-db-toolbar {{
    background-color: @glc_panel;
    border-bottom: 1px solid @glc_border;
    padding: 3px 6px;
}}
.glc-db-tabbar {{
    background-color: @glc_panel;
    border-bottom: 1px solid @glc_border;
    padding: 2px 6px;
}}
.glc-db-tab {{
    background-color: transparent;
    border-radius: 5px;
    border-bottom: 2px solid transparent;
    color: @glc_muted;
    padding: 2px 8px;
}}
.glc-db-tab:hover {{
    background-color: @glc_hover;
    color: @glc_fg;
}}
.glc-db-tab.glc-active {{
    background-color: @glc_raised;
    border-bottom-color: @glc_accent;
    color: @glc_fg;
}}
.glc-db-tab label {{ color: inherit; font-size: 12px; }}
.glc-db-sql-frame {{
    border: 1px solid @glc_border;
    border-radius: 6px;
    background-color: @glc_editor;
}}
.glc-db-test-ok {{
    background-color: alpha(@glc_success, 0.14);
    border: 1px solid alpha(@glc_success, 0.4);
    border-radius: 6px;
    padding: 6px 10px;
    color: @glc_success;
}}
.glc-db-test-err {{
    background-color: alpha(@glc_error, 0.14);
    border: 1px solid alpha(@glc_error, 0.4);
    border-radius: 6px;
    padding: 6px 10px;
    color: @glc_error;
}}
entry.glc-db-filter {{
    min-height: 22px;
    padding: 1px 7px;
    font-size: 12px;
}}

/* ---------- Plugins Manager Dialog ---------- */
.glc-plugin-list-frame {{
    background-color: @glc_panel;
    border: 1px solid @glc_border;
    border-radius: 6px;
}}
.glc-plugin-detail-frame {{
    background-color: @glc_editor;
    border: 1px solid @glc_border;
    border-radius: 6px;
}}
.glc-plugin-row {{
    padding: 6px 8px;
}}
.glc-plugin-disabled label {{
    opacity: 0.55;
}}
.glc-plugin-detail-title {{
    font-size: 17px;
    font-weight: 700;
}}
.glc-plugin-card {{
    background-color: @glc_panel;
    border: 1px solid alpha(@glc_border, 0.85);
    border-radius: 6px;
    padding: 8px 10px;
}}
.glc-plugin-banner-ok {{
    background-color: alpha(@glc_success, 0.14);
    border: 1px solid alpha(@glc_success, 0.45);
    border-radius: 6px;
    padding: 6px 10px;
    color: @glc_success;
}}
.glc-plugin-banner-ok label {{ color: @glc_fg; }}
.glc-plugin-banner-err {{
    background-color: alpha(@glc_error, 0.14);
    border: 1px solid alpha(@glc_error, 0.45);
    border-radius: 6px;
    padding: 6px 10px;
    color: @glc_error;
}}
.glc-plugin-banner-err label {{ color: @glc_fg; }}
button.glc-danger {{
    border: 1px solid alpha(@glc_error, 0.55);
    color: @glc_error;
}}
button.glc-danger label {{ color: @glc_error; }}
button.glc-danger:hover {{
    background-color: alpha(@glc_error, 0.16);
}}

/* ---------- Markdown Studio (WYSIWYG / Live Split / Preview) ---------- */
.glc-md-toolbar {{
    background-color: @glc_panel;
    border-bottom: 1px solid @glc_border;
    padding: 3px 8px;
}}
.glc-md-mode-group {{
    background-color: @glc_window;
    border: 1px solid @glc_border;
    border-radius: 6px;
    padding: 1px;
}}
.glc-md-mode-btn {{
    padding: 2px 9px;
    min-height: 22px;
    border-radius: 5px;
    color: @glc_muted;
    font-size: 12px;
    font-weight: 600;
}}
.glc-md-mode-btn label {{ color: inherit; }}
.glc-md-mode-btn:hover {{
    background-color: @glc_hover;
    color: @glc_fg;
}}
.glc-md-mode-btn.glc-active {{
    background-color: alpha(@glc_accent, 0.22);
    color: @glc_accent;
}}
.glc-md-fmt-btn {{
    padding: 1px 6px;
    min-width: 24px;
    min-height: 22px;
    border-radius: 4px;
    color: @glc_muted;
    font-size: 12px;
    font-weight: 600;
}}
.glc-md-fmt-btn label {{ color: inherit; }}
.glc-md-fmt-btn:hover {{
    background-color: @glc_hover;
    color: @glc_fg;
}}
.glc-md-fmt-btn.glc-active {{
    background-color: alpha(@glc_accent, 0.22);
    color: @glc_accent;
}}
.glc-md-preview-scroll {{
    background-color: @glc_editor;
}}
.glc-md-preview-body {{
    background-color: @glc_editor;
    color: @glc_fg;
}}
textview.glc-md-wysiwyg, textview.glc-md-wysiwyg text {{
    background-color: @glc_editor;
    color: @glc_fg;
    font-size: 14px;
}}
.glc-md-h-sep {{
    background-color: alpha(@glc_border, 0.7);
    min-height: 1px;
    margin-top: 3px;
    margin-bottom: 4px;
}}
.glc-md-code-card {{
    background-color: @glc_panel;
    border: 1px solid @glc_border;
    border-radius: 7px;
}}
.glc-md-code-hdr {{
    background-color: @glc_window;
    border-bottom: 1px solid alpha(@glc_border, 0.7);
    border-top-left-radius: 6px;
    border-top-right-radius: 6px;
    padding: 3px 10px;
}}
.glc-md-code-body {{
    font-family: {mono};
    font-size: 12.5px;
    padding: 10px 12px;
}}
.glc-md-quote {{
    background-color: alpha(@glc_fg, 0.03);
    border-left: 3px solid @glc_accent;
    border-radius: 0 5px 5px 0;
    padding: 6px 12px;
}}
.glc-chat-scroll {{ background-color: @glc_editor; }}
.glc-team-column {{
    background-color: alpha(@glc_fg, 0.03);
    border-radius: 8px;
    padding: 6px;
}}
.glc-team-card {{
    background-color: @glc_window;
    border: 1px solid @glc_border;
    border-radius: 7px;
    padding: 7px 9px;
    transition: background-color 800ms ease-out, border-color 800ms ease-out;
}}
.glc-team-card-running {{ border-color: @glc_accent; }}
.glc-team-card-moved {{
    background-color: alpha(@glc_accent, 0.18);
    border-color: @glc_accent;
}}
.glc-team-activity {{ color: @glc_accent; font-size: 12px; }}
.glc-team-feed row {{ padding: 1px 0; }}
.glc-chat-user {{
    background-color: alpha(@glc_accent, 0.10);
    border-left: 3px solid @glc_accent;
    border-radius: 6px;
    padding: 6px 10px;
}}
.glc-chat-error {{
    color: @glc_error;
    background-color: alpha(@glc_error, 0.10);
    border-radius: 6px;
    padding: 6px 10px;
}}
.glc-chat-tool-status {{ color: @glc_muted; min-width: 12px; }}
.glc-chat-tool-status.glc-chat-tool-failed {{ color: @glc_error; }}
.glc-chat-tool-output {{ color: @glc_muted; }}
.glc-md-alert-note {{
    background-color: alpha(@glc_info, 0.10);
    border-left: 3px solid @glc_info;
    border-radius: 0 6px 6px 0;
    padding: 8px 12px;
}}
.glc-md-alert-tip {{
    background-color: alpha(@glc_success, 0.10);
    border-left: 3px solid @glc_success;
    border-radius: 0 6px 6px 0;
    padding: 8px 12px;
}}
.glc-md-alert-important {{
    background-color: alpha(@glc_accent, 0.12);
    border-left: 3px solid @glc_accent;
    border-radius: 0 6px 6px 0;
    padding: 8px 12px;
}}
.glc-md-alert-warning {{
    background-color: alpha(@glc_warning, 0.12);
    border-left: 3px solid @glc_warning;
    border-radius: 0 6px 6px 0;
    padding: 8px 12px;
}}
.glc-md-alert-caution {{
    background-color: alpha(@glc_error, 0.12);
    border-left: 3px solid @glc_error;
    border-radius: 0 6px 6px 0;
    padding: 8px 12px;
}}
.glc-md-table-frame {{
    border: 1px solid @glc_border;
    border-radius: 6px;
    background-color: @glc_panel;
}}
.glc-md-th {{
    background-color: @glc_window;
    border-bottom: 1px solid @glc_border;
    border-right: 1px solid alpha(@glc_border, 0.6);
    padding: 6px 10px;
    font-weight: 700;
}}
.glc-md-td {{
    background-color: @glc_editor;
    border-bottom: 1px solid alpha(@glc_border, 0.45);
    border-right: 1px solid alpha(@glc_border, 0.45);
    padding: 5px 10px;
}}
.glc-md-td-alt {{
    background-color: alpha(@glc_fg, 0.025);
    border-bottom: 1px solid alpha(@glc_border, 0.45);
    border-right: 1px solid alpha(@glc_border, 0.45);
    padding: 5px 10px;
}}
.glc-md-img-badge {{
    background-color: @glc_panel;
    border: 1px dashed @glc_border;
    border-radius: 6px;
    padding: 8px 12px;
}}

/* ---------- Docker Desktop, AI Agents & GitLab/Asana Panels ---------- */
.glc-subbar {{
    background-color: @glc_panel;
    border-bottom: 1px solid @glc_border;
    padding: 4px 8px;
}}
.glc-tab-seg {{
    background-color: transparent;
    border-radius: 5px;
    border-bottom: 2px solid transparent;
    padding: 2px 9px;
    min-height: 22px;
    color: @glc_muted;
    font-size: 12px;
    font-weight: 600;
}}
.glc-tab-seg label {{ color: inherit; }}
.glc-tab-seg:hover {{ background-color: @glc_hover; color: @glc_fg; }}
.glc-tab-seg.glc-active {{
    background-color: alpha(@glc_accent, 0.16);
    border-bottom-color: @glc_accent;
    color: @glc_fg;
}}
button.glc-btn-sm {{
    padding: 2px 9px;
    min-height: 22px;
    border-radius: 5px;
    border: 1px solid @glc_border;
    background-color: @glc_raised;
    font-size: 12px;
}}
button.glc-btn-sm:hover {{ background-color: @glc_hover; }}
button.glc-primary {{
    padding: 2px 10px;
    min-height: 22px;
    border-radius: 5px;
    border: 1px solid @glc_accent;
    background-color: @glc_accent;
    color: {on_accent};
    font-size: 12px;
    font-weight: 600;
}}
button.glc-primary label {{ color: {on_accent}; }}
button.glc-primary:hover {{ opacity: 0.92; }}
.glc-card {{
    background-color: @glc_window;
    border: 1px solid @glc_border;
    border-radius: 7px;
    padding: 8px 10px;
}}
.glc-bold {{ font-weight: 600; }}
.glc-dim {{ color: @glc_muted; font-size: 12px; }}
.glc-stat-value {{
    font-family: {mono};
    font-size: 14px;
    font-weight: 700;
    color: @glc_fg;
}}
textview.glc-log, textview.glc-log text {{
    font-family: {mono};
    font-size: 12px;
    background-color: @glc_editor;
    color: @glc_fg;
}}
.glc-dot-ok {{ color: @glc_success; font-size: 11px; }}
.glc-dot-muted {{ color: @glc_muted; font-size: 11px; }}
.glc-pill-ok {{ background-color: alpha(@glc_success, 0.2); color: @glc_success; }}
.glc-pill-err {{ background-color: alpha(@glc_error, 0.2); color: @glc_error; }}
.glc-pill-warn {{ background-color: alpha(@glc_warning, 0.22); color: @glc_warning; }}
.glc-pill-muted {{ background-color: alpha(@glc_fg, 0.08); color: @glc_muted; }}

/* ---------- Asana Kanban Board ---------- */
.glc-board-col {{
    background-color: @glc_panel;
    border: 1px solid @glc_border;
    border-radius: 8px;
    padding: 4px 2px;
}}
.glc-board-col-drop {{
    border: 2px solid @glc_accent;
    background-color: alpha(@glc_accent, 0.08);
}}
.glc-board-col-hdr {{
    padding: 4px 8px 6px 8px;
    border-bottom: 1px solid alpha(@glc_border, 0.7);
}}
.glc-board-card {{
    background-color: @glc_editor;
    border: 1px solid @glc_border;
    border-radius: 7px;
    padding: 8px 9px;
}}
.glc-board-card:hover {{
    border-color: alpha(@glc_accent, 0.65);
}}
.glc-board-card-selected {{
    border-color: @glc_accent;
    box-shadow: 0 0 0 1px alpha(@glc_accent, 0.35);
}}
.glc-board-card-drop {{
    border-top: 3px solid @glc_accent;
}}

/* ---------- ER Diagram Viewer ---------- */
.glc-er-toolbar {{
    background-color: @glc_panel;
}}
.glc-er-statusbar {{
    background-color: @glc_panel;
}}
button.glc-outline.glc-active {{
    border-color: alpha(@glc_accent, 0.75);
    background-color: alpha(@glc_accent, 0.18);
}}
scale.glc-zoom-scale {{
    padding: 4px 6px;
    min-height: 22px;
}}
scale.glc-zoom-scale trough {{
    background-color: alpha(@glc_fg, 0.16);
    border-radius: 3px;
    min-height: 4px;
}}
scale.glc-zoom-scale highlight {{
    background-color: @glc_accent;
    border-radius: 3px;
    min-height: 4px;
}}
scale.glc-zoom-scale slider {{
    background-color: @glc_fg;
    border: 1px solid @glc_accent;
    border-radius: 99px;
    min-width: 12px;
    min-height: 12px;
    margin: -4px 0;
    box-shadow: none;
    background-image: none;
}}
scale.glc-zoom-scale slider:hover {{
    background-color: @glc_accent;
}}
"#,
        window_bg = u.window_bg,
        panel_bg = u.panel_bg,
        editor_bg = u.editor_bg,
        border = u.border,
        fg_hex = u.text_primary,
        muted = u.text_muted,
        accent = u.accent,
        selection = u.selection_bg,
        error = u.error,
        warning = u.warning,
        success = u.success,
        info = u.info,
    )
}

/// Monospace family list used for text views (terminal output, SQL, run logs).
pub(crate) fn theme_mono_family() -> &'static str {
    r#""JetBrains Mono", "Fira Code", "Cascadia Code", "Ubuntu Mono", "DejaVu Sans Mono", monospace"#
}

/// Adds a CSS class to any widget.
pub(crate) fn add_class(widget: &impl IsA<gtk::Widget>, class: &str) {
    widget.style_context().add_class(class);
}

/// Toggles a CSS class on any widget.
pub(crate) fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    let ctx = widget.style_context();
    if on {
        ctx.add_class(class);
    } else {
        ctx.remove_class(class);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_core::themes::find_theme;

    #[test]
    fn interface_font_and_size_come_from_settings() {
        let theme = find_theme("obsidian-slate");
        let mut s = Settings::default();
        let css = theme_css(&theme, &s);
        assert!(
            css.contains(
                "font-family: \"Inter\", \"Ubuntu\", \"Sans\", sans-serif;\n    font-size: 13px;"
            ),
            "{css}"
        );
        assert!(css.contains(".glc-small { font-size: 11.5px; }"));

        s.ui_font = "Fira Sans".into();
        s.ui_font_size = 19.5;
        let css = theme_css(&theme, &s);
        assert!(css.contains("font-family: \"Fira Sans\", sans-serif;\n    font-size: 19.5px;"));
        assert!(css.contains(".glc-small { font-size: 17.25px; }"));
        assert!(!css.contains("font-size: 13px;"));

        for (configured, used) in [(100.0, UI_FONT_SIZE_MAX), (2.0, UI_FONT_SIZE_MIN)] {
            s.ui_font_size = configured;
            assert_eq!(ui_font_size(&s), used);
        }
        for invalid in [0.0, -3.0, f32::NAN, f32::INFINITY] {
            s.ui_font_size = invalid;
            assert_eq!(ui_font_size(&s), 13.0);
        }
    }

    #[test]
    fn family_lists_are_quoted_for_css() {
        assert_eq!(css_font_family(""), "sans-serif");
        assert_eq!(
            css_font_family(" Noto Sans ,, SERIF, sans-serif"),
            "\"Noto Sans\", serif, sans-serif"
        );
        // A typed name cannot end the string or the rule.
        assert_eq!(
            css_font_family("My \"Font\"}\n; x\\"),
            r#""My \"Font\"}; x\\", sans-serif"#
        );
    }

    #[test]
    fn scales_pixel_lengths_and_font_sizes() {
        assert_eq!(
            scale_lengths("a { font-size: 13px; } b { font-size:11.5px }", 1.0, 2.0),
            "a { font-size: 26px; } b { font-size:23px }"
        );
        // At scale 1 other lengths stay as they are; em sizes and names never change.
        let other = "a { font-size: 1.2em; min-height: 13px; padding: 0 0.5px; } .x2px { }";
        assert_eq!(scale_lengths(other, 1.0, 2.0), other);
        // Font names keep their numbers, and other characters may come before `px`.
        let fonts = "a { font-family: \"Pixel 8px\", \"Шрифт12px\"; }";
        assert_eq!(scale_lengths(fonts, 2.0, 2.0), fonts);
        assert_eq!(
            scale_lengths(
                "a { padding: 4px 6px; border: 1px solid; margin: -3px 0px; box-shadow: 0 0 0 2px x; }",
                1.25,
                1.0
            ),
            "a { padding: 5px 8px; border: 1px solid; margin: -4px 0px; box-shadow: 0 0 0 3px x; }"
        );
    }
}
