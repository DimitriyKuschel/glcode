//! Shared GTK3 UI helpers for Tab Groups (chips, color pickers, per-group accent CSS),
//! Wayland-safe context menu helpers, and lightweight modal rename/group dialogs reused by
//! Welcome, Editor tabs, and Terminal tabs.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread::LocalKey;

use glcode_core::l10n::Localizer;
use gtk::prelude::*;

use super::style::{add_class, Rgb};
use crate::tabs::{TabGroup, TAB_GROUP_COLORS};

/// Creates a styled GTK3 context menu / submenu configured for Wayland-safe layout
/// (zero horizontal menu padding via `.glc-context-menu` and disabled toggle gutter).
pub(crate) fn new_context_menu() -> gtk::Menu {
    let menu = gtk::Menu::new();
    add_class(&menu, "glc-context-menu");
    menu.set_reserve_toggle_size(false);
    menu
}

/// Defers a `gtk::MenuItem::activate` callback onto the next main-loop tick so GTK/Wayland
/// finishes tearing down popups and releasing grabs before opening dialogs or rebuilding tabs.
pub(crate) fn on_menu_activate(item: &gtk::MenuItem, f: impl Fn() + 'static) {
    let f = Rc::new(f);
    item.connect_activate(move |_| {
        let f = Rc::clone(&f);
        glib::idle_add_local_once(move || f());
    });
}

/// Detaches and drops any retained menu stored in `active_slot` (call when replacing a menu
/// or closing its parent window — never inside `selection-done`!).
pub(crate) fn clear_active_menu(active_slot: &'static LocalKey<RefCell<Option<gtk::Menu>>>) {
    let prev = active_slot.with(|slot| slot.borrow_mut().take());
    if let Some(prev) = prev {
        prev.popdown();
        if prev.attach_widget().is_some() {
            prev.detach();
        }
    }
}

/// Attaches `menu` to a permanent `attach_to` widget, shows it, pops it up at the pointer,
/// and keeps it alive in `active_slot` until replaced.
///
/// Important for Wayland (`xdg_popup`):
/// - `attach_widget` MUST be set to a live widget in the toplevel window so nested submenus
///   resolve a valid transient parent chain.
/// - The menu MUST NOT be dropped inside `selection-done`, otherwise parent `xdg_popup`s can
///   be destroyed before child submenus finish tearing down (`not_the_topmost_popup`).
pub(crate) fn popup_menu_at_pointer(
    menu: gtk::Menu,
    attach_to: &impl IsA<gtk::Widget>,
    ev: &gdk::EventButton,
    active_slot: &'static LocalKey<RefCell<Option<gtk::Menu>>>,
) {
    clear_active_menu(active_slot);
    menu.set_attach_widget(Some(attach_to));
    menu.show_all();
    menu.popup_at_pointer(Some(ev));
    active_slot.with(|slot| *slot.borrow_mut() = Some(menu));
}

/// Attaches a per-widget CSS snippet at user priority (used for dynamic group colors).
pub(crate) fn apply_widget_css(widget: &impl IsA<gtk::Widget>, css: &str) {
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(css.as_bytes());
    widget
        .style_context()
        .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
}

/// Converts a hex color into `(r, g, b)` bytes (`0..=255`).
fn hex_rgb_u8(hex: &str) -> (u8, u8, u8) {
    let rgb = Rgb::hex(hex);
    (
        (rgb.0.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb.1.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb.2.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Applies dynamic color tinting to a tab group header chip.
pub(crate) fn style_group_chip(chip: &gtk::EventBox, color_hex: &str, collapsed: bool) {
    let (r, g, b) = hex_rgb_u8(color_hex);
    let bg_alpha = if collapsed { 0.28 } else { 0.16 };
    let border_alpha = if collapsed { 0.78 } else { 0.55 };
    let css = format!(
        ".glc-tab-group-chip {{ background-color: rgba({r}, {g}, {b}, {bg_alpha}); \
         border: 1px solid rgba({r}, {g}, {b}, {border_alpha}); }}"
    );
    apply_widget_css(chip, &css);
}

/// Applies a crisp 2px colored top accent bar to a tab belonging to a colored group.
pub(crate) fn style_grouped_tab(tab: &gtk::EventBox, color_hex: &str) {
    let css = format!(".glc-tab-grouped {{ border-top: 2px solid {color_hex}; }}");
    apply_widget_css(tab, &css);
}

/// Renders a crisp HiDPI color dot into a no-window `gtk::Image` (safe inside `GtkMenuItem`s
/// and `GtkButton`s without spawning native child `GdkWindow`s).
pub(crate) fn color_dot_image(color_hex: &str, size: i32, scale: i32) -> gtk::Image {
    let img = gtk::Image::new();
    img.set_valign(gtk::Align::Center);
    set_color_dot_surface(&img, color_hex, size, false, scale);
    img
}

fn set_color_dot_surface(img: &gtk::Image, color_hex: &str, size: i32, ring: bool, scale: i32) {
    let scale = scale.max(1);
    let logical = size.max(6);
    let px = logical * scale;
    let Ok(surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, px, px) else {
        return;
    };
    surface.set_device_scale(scale as f64, scale as f64);
    if let Ok(cr) = cairo::Context::new(&surface) {
        let half = logical as f64 / 2.0;
        let radius = if ring {
            (half - 3.0).max(3.0)
        } else {
            (half * 0.88).max(2.5)
        };
        cr.arc(half, half, radius, 0.0, std::f64::consts::TAU);
        Rgb::hex(color_hex).set(&cr);
        let _ = cr.fill();
        if ring {
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.set_line_width(2.0);
            cr.arc(
                half,
                half,
                (half - 1.2).max(radius + 1.5),
                0.0,
                std::f64::consts::TAU,
            );
            let _ = cr.stroke();
        }
    }
    img.set_from_surface(Some(&surface));
}

/// Builds a clickable + right-clickable colored chip representing a tab group in the tab strip.
pub(crate) fn build_group_chip(
    group: &TabGroup,
    member_count: usize,
    compact: bool,
    scale: i32,
    on_toggle: impl Fn() + 'static,
    on_context: impl Fn(&gdk::EventButton) + 'static,
) -> gtk::EventBox {
    let chip = gtk::EventBox::new();
    chip.add_events(gdk::EventMask::BUTTON_PRESS_MASK);
    add_class(&chip, "glc-tab-group-chip");
    if compact {
        add_class(&chip, "glc-tab-group-chip-compact");
    }
    style_group_chip(&chip, &group.color, group.collapsed);

    let h = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    h.set_margin_start(7);
    h.set_margin_end(7);
    h.set_margin_top(if compact { 1 } else { 3 });
    h.set_margin_bottom(if compact { 1 } else { 3 });

    h.pack_start(&color_dot_image(&group.color, 9, scale), false, false, 0);

    let name_lbl = gtk::Label::new(Some(&group.name));
    add_class(&name_lbl, "glc-bold");
    add_class(&name_lbl, "glc-small");
    h.pack_start(&name_lbl, false, false, 0);

    if group.collapsed {
        let cnt = gtk::Label::new(Some(&format!("{member_count}")));
        add_class(&cnt, "glc-count");
        h.pack_start(&cnt, false, false, 0);
    }

    let arrow = gtk::Label::new(Some(if group.collapsed { "▸" } else { "▾" }));
    add_class(&arrow, "glc-muted");
    add_class(&arrow, "glc-small");
    h.pack_start(&arrow, false, false, 0);

    chip.add(&h);
    chip.set_valign(gtk::Align::Center);
    chip.set_tooltip_text(Some(&format!("{} ({member_count})", group.name)));

    let on_toggle = Rc::new(on_toggle);
    chip.connect_button_press_event(move |_, ev| {
        if ev.event_type() != gdk::EventType::ButtonPress {
            return glib::Propagation::Proceed;
        }
        match ev.button() {
            1 => {
                let cb = Rc::clone(&on_toggle);
                glib::idle_add_local_once(move || cb());
                glib::Propagation::Stop
            }
            3 => {
                on_context(ev);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    chip
}

/// Builds a Wayland-safe color-picker submenu listing all 8 clean-room tab group colors.
pub(crate) fn build_color_submenu(
    l10n: &Localizer,
    current_color: &str,
    scale: i32,
    on_pick: impl Fn(String) + 'static,
) -> gtk::Menu {
    let sub = new_context_menu();
    let on_pick = Rc::new(on_pick);
    for (key, hex) in TAB_GROUP_COLORS {
        let item = gtk::MenuItem::new();
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.pack_start(&color_dot_image(hex, 10, scale), false, false, 0);
        let label_text = l10n.t(&format!("tab-group-color-{key}"));
        let lbl = gtk::Label::new(Some(&label_text));
        lbl.set_halign(gtk::Align::Start);
        h.pack_start(&lbl, true, true, 0);
        if current_color.eq_ignore_ascii_case(hex) {
            let chk = gtk::Label::new(Some("✓"));
            add_class(&chk, "glc-bold");
            h.pack_end(&chk, false, false, 0);
        }
        item.add(&h);
        let cb = Rc::clone(&on_pick);
        let color = hex.to_string();
        on_menu_activate(&item, move || cb(color.clone()));
        sub.append(&item);
    }
    sub
}

fn color_display_name(l10n: &Localizer, hex: &str) -> String {
    TAB_GROUP_COLORS
        .iter()
        .find(|(_, h)| h.eq_ignore_ascii_case(hex))
        .map(|(key, _)| l10n.t(&format!("tab-group-color-{key}")))
        .unwrap_or_default()
}

/// Clean modal dialog prompting for a single line of text (rename project / rename terminal tab / rename group).
pub(crate) fn prompt_text_dialog(
    parent: &gtk::Window,
    l10n: &Localizer,
    title: &str,
    hint: &str,
    initial: &str,
    allow_empty: bool,
) -> Option<String> {
    let dlg = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dlg.set_default_size(420, -1);
    dlg.set_resizable(false);

    let area = dlg.content_area();
    area.set_spacing(8);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    area.set_margin_bottom(8);

    let entry = gtk::Entry::new();
    entry.set_text(initial);
    entry.set_placeholder_text(Some(hint));
    entry.set_activates_default(true);
    area.pack_start(&entry, false, false, 0);

    if !hint.is_empty() {
        let lbl = gtk::Label::new(Some(hint));
        add_class(&lbl, "glc-muted");
        add_class(&lbl, "glc-small");
        lbl.set_halign(gtk::Align::Start);
        area.pack_start(&lbl, false, false, 0);
    }

    dlg.add_button(&l10n.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok_btn = dlg.add_button(&l10n.t("ui-ok"), gtk::ResponseType::Accept);
    add_class(&ok_btn, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);

    if !allow_empty {
        ok_btn.set_sensitive(!initial.trim().is_empty());
        let ok_clone = ok_btn.clone();
        entry.connect_changed(move |e| {
            ok_clone.set_sensitive(!e.text().trim().is_empty());
        });
    }

    dlg.show_all();
    entry.grab_focus();
    entry.select_region(0, -1);

    let resp = dlg.run();
    let result = if resp == gtk::ResponseType::Accept {
        let text = entry.text().trim().to_string();
        if allow_empty || !text.is_empty() {
            Some(text)
        } else {
            None
        }
    } else {
        None
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    result
}

/// Clean modal dialog for creating or editing a Tab Group (name + 8-color swatch picker).
pub(crate) fn prompt_group_dialog(
    parent: &gtk::Window,
    l10n: &Localizer,
    title: &str,
    initial_name: &str,
    initial_color: &str,
) -> Option<(String, String)> {
    let scale = parent.scale_factor().max(1);
    let dlg = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dlg.set_default_size(420, -1);
    dlg.set_resizable(false);

    let area = dlg.content_area();
    area.set_spacing(10);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(12);
    area.set_margin_bottom(8);

    let entry = gtk::Entry::new();
    entry.set_text(initial_name);
    entry.set_placeholder_text(Some(&l10n.t("tab-group-name-hint")));
    entry.set_activates_default(true);
    area.pack_start(&entry, false, false, 0);

    let initial_hex = if initial_color.is_empty() {
        TAB_GROUP_COLORS[0].1.to_string()
    } else {
        initial_color.to_string()
    };

    let color_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let color_lbl = gtk::Label::new(Some(&l10n.t("tab-group-color")));
    add_class(&color_lbl, "glc-section-title");
    color_lbl.set_halign(gtk::Align::Start);
    let chosen_name_lbl = gtk::Label::new(Some(&color_display_name(l10n, &initial_hex)));
    add_class(&chosen_name_lbl, "glc-muted");
    add_class(&chosen_name_lbl, "glc-small");
    color_head.pack_start(&color_lbl, false, false, 0);
    color_head.pack_start(&chosen_name_lbl, false, false, 0);
    area.pack_start(&color_head, false, false, 0);

    let selected_color = Rc::new(RefCell::new(initial_hex.clone()));
    let swatch_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let swatch_imgs: Rc<RefCell<Vec<(String, gtk::Image)>>> = Rc::new(RefCell::new(Vec::new()));

    for (key, hex) in TAB_GROUP_COLORS {
        let btn = gtk::Button::new();
        btn.set_relief(gtk::ReliefStyle::None);
        btn.set_can_focus(false);
        add_class(&btn, "glc-icon");

        let img = gtk::Image::new();
        let is_init = initial_hex.eq_ignore_ascii_case(hex);
        set_color_dot_surface(&img, hex, 24, is_init, scale);
        btn.add(&img);
        swatch_imgs.borrow_mut().push((hex.to_string(), img));

        let sel_click = Rc::clone(&selected_color);
        let imgs_click = Rc::clone(&swatch_imgs);
        let my_hex_click = hex.to_string();
        let my_name = l10n.t(&format!("tab-group-color-{key}"));
        let chosen_lbl = chosen_name_lbl.clone();
        btn.connect_clicked(move |_| {
            *sel_click.borrow_mut() = my_hex_click.clone();
            chosen_lbl.set_text(&my_name);
            for (h, im) in imgs_click.borrow().iter() {
                set_color_dot_surface(im, h, 24, h.eq_ignore_ascii_case(&my_hex_click), scale);
            }
        });
        swatch_row.pack_start(&btn, false, false, 0);
    }
    area.pack_start(&swatch_row, false, false, 0);

    dlg.add_button(&l10n.t("ui-cancel"), gtk::ResponseType::Cancel);
    let ok_btn = dlg.add_button(&l10n.t("ui-ok"), gtk::ResponseType::Accept);
    add_class(&ok_btn, "suggested-action");
    dlg.set_default_response(gtk::ResponseType::Accept);
    ok_btn.set_sensitive(!initial_name.trim().is_empty());
    {
        let ok_clone = ok_btn.clone();
        entry.connect_changed(move |e| {
            ok_clone.set_sensitive(!e.text().trim().is_empty());
        });
    }

    dlg.show_all();
    entry.grab_focus();
    entry.select_region(0, -1);

    let resp = dlg.run();
    let result = if resp == gtk::ResponseType::Accept {
        let name = entry.text().trim().to_string();
        if !name.is_empty() {
            Some((name, selected_color.borrow().clone()))
        } else {
            None
        }
    } else {
        None
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    result
}
