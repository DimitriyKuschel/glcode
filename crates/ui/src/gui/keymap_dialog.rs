//! Dedicated Keymap & Shortcuts Settings dialog + canonical GDK key event → shortcut mapper.
//!
//! Allows inspecting every IDE action grouped by category, switching presets (`JetBrains`,
//! `VS Code`, `Vim`, `Emacs`), live searching by name/action/shortcut, capturing custom key
//! combinations with live conflict detection & reassignment, unbinding, and resetting individual
//! actions or all overrides (persisted in `~/.config/glcode/settings.toml`).

use std::cell::RefCell;
use std::rc::Rc;

use glcode_core::keymaps::{canonicalize_shortcut, KeymapPreset};
use gtk::prelude::*;

use super::style::{add_class, set_class};
use super::App;

/// Converts a GDK key press into a canonical shortcut string such as `"Ctrl+Alt+Shift+T"`,
/// `"Ctrl+Shift+\\"`, `"Shift+F6"`, or `"F11"`.
///
/// Uses group-0 unshifted hardware-keycode translation so shortcuts keep working on non-Latin
/// layouts (e.g. Russian) and shifted punctuation (`Ctrl+Shift+\`, `Ctrl+Shift+/`, `Ctrl+Shift+-`)
/// maps deterministically to its unshifted base key.
///
/// Returns `None` for bare typing keys, arrows, Enter/Backspace/Delete/Tab/Escape without
/// Ctrl/Alt, and modifier-only presses so regular editing is never intercepted.
pub(crate) fn event_to_shortcut_string(ev: &gdk::EventKey) -> Option<String> {
    use gdk::keys::constants as key;
    let kv = ev.keyval();
    if matches!(
        kv,
        key::Shift_L
            | key::Shift_R
            | key::Control_L
            | key::Control_R
            | key::Alt_L
            | key::Alt_R
            | key::Meta_L
            | key::Meta_R
            | key::Super_L
            | key::Super_R
            | key::ISO_Level3_Shift
            | key::Caps_Lock
            | key::Num_Lock
    ) {
        return None;
    }

    let mods = ev.state();
    let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
    let alt = mods.contains(gdk::ModifierType::MOD1_MASK);
    let mut shift = mods.contains(gdk::ModifierType::SHIFT_MASK);

    // 1. Function & special keys that stay canonical regardless of group/shift.
    let special_name: Option<(&'static str, bool)> = match kv {
        key::F1 | key::KP_F1 => Some(("F1", true)),
        key::F2 | key::KP_F2 => Some(("F2", true)),
        key::F3 | key::KP_F3 => Some(("F3", true)),
        key::F4 | key::KP_F4 => Some(("F4", true)),
        key::F5 => Some(("F5", true)),
        key::F6 => Some(("F6", true)),
        key::F7 => Some(("F7", true)),
        key::F8 => Some(("F8", true)),
        key::F9 => Some(("F9", true)),
        key::F10 => Some(("F10", true)),
        key::F11 => Some(("F11", true)),
        key::F12 => Some(("F12", true)),
        key::Return | key::KP_Enter => Some(("Enter", shift || ctrl || alt)),
        key::BackSpace => Some(("Backspace", ctrl || alt)),
        key::Delete | key::KP_Delete => Some(("Delete", ctrl || alt)),
        key::Insert | key::KP_Insert => Some(("Insert", ctrl || alt)),
        key::Tab | key::KP_Tab => Some(("Tab", ctrl || alt)),
        key::ISO_Left_Tab => {
            shift = true;
            Some(("Tab", ctrl || alt))
        }
        key::space | key::KP_Space => Some(("Space", ctrl || alt)),
        key::Left | key::KP_Left => Some(("Left", ctrl || alt)),
        key::Right | key::KP_Right => Some(("Right", ctrl || alt)),
        key::Up | key::KP_Up => Some(("Up", ctrl || alt)),
        key::Down | key::KP_Down => Some(("Down", ctrl || alt)),
        key::Home | key::KP_Home => Some(("Home", ctrl || alt)),
        key::End | key::KP_End => Some(("End", ctrl || alt)),
        key::Page_Up | key::KP_Page_Up => Some(("PageUp", ctrl || alt)),
        key::Page_Down | key::KP_Page_Down => Some(("PageDown", ctrl || alt)),
        key::KP_Subtract => Some(("-", ctrl || alt)),
        key::KP_Add => Some(("=", ctrl || alt)),
        key::KP_Divide => Some(("/", ctrl || alt)),
        _ => None,
    };

    if let Some((name, allowed)) = special_name {
        if !allowed {
            return None;
        }
        return Some(canonicalize_shortcut(ctrl, alt, shift, name));
    }

    // 2. Printable / symbol keys only form shortcuts when Ctrl or Alt is held.
    if !ctrl && !alt {
        return None;
    }

    // Translate physical keycode in group 0 with empty modifiers so both shifted symbols
    // (`Ctrl+Shift+\`, `Ctrl+Shift+/`) and non-Latin layouts (Russian) resolve identically.
    let base_kv = gdk::Display::default()
        .and_then(|d| gdk::Keymap::for_display(&d))
        .and_then(|km| {
            km.translate_keyboard_state(ev.hardware_keycode() as u32, gdk::ModifierType::empty(), 0)
        })
        .map(|(mapped, _, _, _)| gdk::keys::Key::from(mapped))
        .unwrap_or(kv);

    let key_str = keyval_to_canonical_name(base_kv).or_else(|| keyval_to_canonical_name(kv))?;
    Some(canonicalize_shortcut(ctrl, alt, shift, &key_str))
}

fn keyval_to_canonical_name(kv: gdk::keys::Key) -> Option<String> {
    use gdk::keys::constants as key;
    let fixed = match kv {
        key::backslash | key::bar => Some("\\"),
        key::slash | key::question => Some("/"),
        key::minus | key::underscore => Some("-"),
        key::equal | key::plus => Some("="),
        key::grave | key::asciitilde => Some("`"),
        key::bracketleft | key::braceleft => Some("["),
        key::bracketright | key::braceright => Some("]"),
        key::semicolon | key::colon => Some(";"),
        key::apostrophe | key::quotedbl => Some("'"),
        key::comma | key::less => Some(","),
        key::period | key::greater => Some("."),
        _ => None,
    };
    if let Some(s) = fixed {
        return Some(s.to_string());
    }
    let ch = kv.to_lower().to_unicode()?;
    if ch.is_ascii_alphabetic() {
        return Some(ch.to_ascii_uppercase().to_string());
    }
    if ch.is_ascii_digit() {
        return Some(ch.to_string());
    }
    // Fallback mapping for standard Russian ЙЦУКЕН layout if group-0 itself is non-Latin.
    let ru_latin = match ch {
        'й' => Some("Q"),
        'ц' => Some("W"),
        'у' => Some("E"),
        'к' => Some("R"),
        'е' => Some("T"),
        'н' => Some("Y"),
        'г' => Some("U"),
        'ш' => Some("I"),
        'щ' => Some("O"),
        'з' => Some("P"),
        'х' => Some("["),
        'ъ' | 'ї' => Some("]"),
        'ф' => Some("A"),
        'ы' | 'і' => Some("S"),
        'в' => Some("D"),
        'а' => Some("F"),
        'п' => Some("G"),
        'р' => Some("H"),
        'о' => Some("J"),
        'л' => Some("K"),
        'д' => Some("L"),
        'ж' => Some(";"),
        'э' | 'є' => Some("'"),
        'я' => Some("Z"),
        'ч' => Some("X"),
        'с' => Some("C"),
        'м' => Some("V"),
        'и' => Some("B"),
        'т' => Some("N"),
        'ь' => Some("M"),
        'б' => Some(","),
        'ю' => Some("."),
        'ё' => Some("`"),
        _ => None,
    };
    ru_latin.map(str::to_string)
}

/// Opens the dedicated Keymap & Keyboard Shortcuts settings dialog.
pub(crate) fn show_keymap_dialog(app: &Rc<App>) {
    let title = app.t("ui-keymap-title");
    let dialog = gtk::Dialog::with_buttons(
        Some(&title),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(&app.t("ui-close"), gtk::ResponseType::Close)],
    );
    dialog.set_default_size(800, 600);
    add_class(&dialog, "glc-popup");

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(14);
    content.set_margin_end(14);
    content.set_margin_top(10);
    content.set_margin_bottom(8);

    // Top controls: Preset selector + Reset All
    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let preset_lbl = gtk::Label::new(Some(&app.t("ui-keymap-preset")));
    add_class(&preset_lbl, "glc-section-title");
    top_row.pack_start(&preset_lbl, false, false, 0);

    let presets: &[(KeymapPreset, &str)] = &[
        (KeymapPreset::JetBrains, "JetBrains"),
        (KeymapPreset::VsCode, "VS Code"),
        (KeymapPreset::Vim, "Vim"),
        (KeymapPreset::Emacs, "Emacs"),
    ];
    let preset_btns: Rc<Vec<(KeymapPreset, gtk::Button)>> = Rc::new(
        presets
            .iter()
            .map(|&(p, name)| {
                let b = gtk::Button::with_label(name);
                add_class(&b, "glc-outline");
                top_row.pack_start(&b, false, false, 0);
                (p, b)
            })
            .collect(),
    );

    let reset_all_btn = gtk::Button::with_label(&app.t("ui-keymap-reset-all"));
    add_class(&reset_all_btn, "glc-outline");
    top_row.pack_end(&reset_all_btn, false, false, 0);
    content.pack_start(&top_row, false, false, 0);

    // Search bar
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(&app.t("ui-keymap-search")));
    content.pack_start(&search, false, false, 0);

    // Scrollable categorized action list
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(false);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.add(&list);
    content.pack_start(&scroll, true, true, 0);

    // Populate helper
    type RefreshSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let refresh_fn: RefreshSlot = Rc::new(RefCell::new(None));
    {
        let app = Rc::clone(app);
        let dialog_ref = dialog.clone();
        let list = list.clone();
        let search = search.clone();
        let preset_btns = Rc::clone(&preset_btns);
        let reset_all_btn = reset_all_btn.clone();
        let refresh_holder = Rc::clone(&refresh_fn);

        let rebuild: Rc<dyn Fn()> = Rc::new(move || {
            for child in list.children() {
                list.remove(&child);
            }
            let query = search.text().to_string().trim().to_ascii_lowercase();
            let (preset, has_overrides, bindings, change_lbl, reset_lbl, unbound_lbl, custom_flags) = {
                let wb = app.state.borrow();
                let preset = wb.keymap.preset;
                let has_ov = !wb.settings.keymap_overrides.is_empty();
                let bindings = wb.keymap.bindings.clone();
                let custom: Vec<bool> = bindings
                    .iter()
                    .map(|b| wb.keymap.is_customized(&b.action_id))
                    .collect();
                (
                    preset,
                    has_ov,
                    bindings,
                    wb.l10n.t("ui-keymap-change"),
                    wb.l10n.t("ui-keymap-reset"),
                    wb.l10n.t("ui-keymap-unbound"),
                    custom,
                )
            };

            for (p, btn) in preset_btns.iter() {
                let active = *p == preset
                    || (preset == KeymapPreset::Default && *p == KeymapPreset::JetBrains);
                set_class(btn, "glc-accent", active);
            }
            reset_all_btn.set_sensitive(has_overrides);

            let mut last_category = String::new();
            for (b, is_custom) in bindings.iter().zip(custom_flags) {
                if !query.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        b.category, b.description, b.action_id, b.shortcut
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&query) {
                        continue;
                    }
                }

                if b.category != last_category {
                    last_category = b.category.clone();
                    let cat_row = gtk::ListBoxRow::new();
                    cat_row.set_selectable(false);
                    cat_row.set_activatable(false);
                    let lbl = gtk::Label::new(Some(&b.category.to_uppercase()));
                    add_class(&lbl, "glc-section-title");
                    lbl.set_halign(gtk::Align::Start);
                    lbl.set_margin_start(8);
                    lbl.set_margin_top(10);
                    lbl.set_margin_bottom(3);
                    cat_row.add(&lbl);
                    list.add(&cat_row);
                }

                let h = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                h.set_margin_start(10);
                h.set_margin_end(8);
                h.set_margin_top(4);
                h.set_margin_bottom(4);

                let text_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
                let desc = gtk::Label::new(Some(&b.description));
                desc.set_halign(gtk::Align::Start);
                if is_custom {
                    add_class(&desc, "glc-bold");
                }
                let aid_lbl = gtk::Label::new(Some(&b.action_id));
                add_class(&aid_lbl, "glc-muted");
                add_class(&aid_lbl, "glc-small");
                aid_lbl.set_halign(gtk::Align::Start);
                text_col.pack_start(&desc, false, false, 0);
                text_col.pack_start(&aid_lbl, false, false, 0);
                h.pack_start(&text_col, true, true, 0);

                let sc_text = if b.shortcut.is_empty() {
                    unbound_lbl.as_str()
                } else {
                    b.shortcut.as_str()
                };
                let sc_lbl = gtk::Label::new(Some(sc_text));
                add_class(&sc_lbl, "glc-kbd");
                if is_custom {
                    add_class(&sc_lbl, "glc-keymap-custom");
                }
                sc_lbl.set_valign(gtk::Align::Center);
                h.pack_start(&sc_lbl, false, false, 0);

                let change_btn = gtk::Button::with_label(&change_lbl);
                add_class(&change_btn, "glc-outline");
                change_btn.set_valign(gtk::Align::Center);
                {
                    let app = Rc::clone(&app);
                    let parent = dialog_ref.clone();
                    let aid = b.action_id.clone();
                    let desc_s = b.description.clone();
                    let rh = Rc::clone(&refresh_holder);
                    change_btn.connect_clicked(move |_| {
                        if show_capture_dialog(&app, &parent, &aid, &desc_s) {
                            app.apply_labels();
                            app.refresh_editor_chrome();
                            if let Some(cb) = rh.borrow().as_ref() {
                                cb();
                            }
                        }
                    });
                }
                h.pack_start(&change_btn, false, false, 0);

                let reset_btn = gtk::Button::with_label(&reset_lbl);
                add_class(&reset_btn, "glc-outline");
                reset_btn.set_valign(gtk::Align::Center);
                reset_btn.set_sensitive(is_custom);
                {
                    let app = Rc::clone(&app);
                    let aid = b.action_id.clone();
                    let rh = Rc::clone(&refresh_holder);
                    reset_btn.connect_clicked(move |_| {
                        app.state.borrow_mut().reset_keymap_override(&aid);
                        app.apply_labels();
                        app.refresh_editor_chrome();
                        if let Some(cb) = rh.borrow().as_ref() {
                            cb();
                        }
                    });
                }
                h.pack_start(&reset_btn, false, false, 0);

                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&format!("{}|{}", b.action_id, b.description));
                row.add(&h);
                list.add(&row);
            }
            list.show_all();
        });
        *refresh_fn.borrow_mut() = Some(rebuild);
    }

    // Wire preset switches
    for (p, btn) in preset_btns.iter() {
        let app = Rc::clone(app);
        let preset = *p;
        let rh = Rc::clone(&refresh_fn);
        btn.connect_clicked(move |_| {
            app.state.borrow_mut().switch_keymap_preset(preset);
            app.apply_labels();
            app.refresh_editor_chrome();
            if let Some(cb) = rh.borrow().as_ref() {
                cb();
            }
        });
    }

    // Wire Reset All
    {
        let app = Rc::clone(app);
        let rh = Rc::clone(&refresh_fn);
        reset_all_btn.connect_clicked(move |_| {
            app.state.borrow_mut().reset_all_keymap_overrides();
            app.apply_labels();
            app.refresh_editor_chrome();
            if let Some(cb) = rh.borrow().as_ref() {
                cb();
            }
        });
    }

    // Wire search filter
    {
        let rh = Rc::clone(&refresh_fn);
        search.connect_search_changed(move |_| {
            if let Some(cb) = rh.borrow().as_ref() {
                cb();
            }
        });
    }

    // Double-clicking a row opens the shortcut capture dialog
    {
        let app = Rc::clone(app);
        let parent = dialog.clone();
        let rh = Rc::clone(&refresh_fn);
        list.connect_row_activated(move |_, row| {
            let name = row.widget_name().to_string();
            if let Some((aid, desc)) = name.split_once('|') {
                if show_capture_dialog(&app, &parent, aid, desc) {
                    app.apply_labels();
                    app.refresh_editor_chrome();
                    if let Some(cb) = rh.borrow().as_ref() {
                        cb();
                    }
                }
            }
        });
    }

    if let Some(cb) = refresh_fn.borrow().as_ref() {
        cb();
    }

    dialog.show_all();
    search.grab_focus();
    let _ = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    // The refresh closure and its slot reference each other: break the cycle.
    refresh_fn.borrow_mut().take();
    app.refresh_status();
}

/// Modal shortcut capture dialog for a single action. Returns `true` if the binding changed.
fn show_capture_dialog(
    app: &Rc<App>,
    parent: &gtk::Dialog,
    action_id: &str,
    description: &str,
) -> bool {
    const RESP_REMOVE: i32 = 10;
    const RESP_RESET: i32 = 11;

    let dlg = gtk::Dialog::new();
    dlg.set_title(&app.t("ui-keymap-change"));
    dlg.set_transient_for(Some(parent));
    dlg.set_modal(true);
    dlg.set_destroy_with_parent(true);
    dlg.set_default_size(460, 210);
    add_class(&dlg, "glc-popup");

    let remove_btn = dlg.add_button(
        &app.t("ui-keymap-remove"),
        gtk::ResponseType::Other(RESP_REMOVE as u16),
    );
    let reset_btn = dlg.add_button(
        &app.t("ui-keymap-reset"),
        gtk::ResponseType::Other(RESP_RESET as u16),
    );
    let _cancel_btn = dlg.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    let assign_btn = dlg.add_button(&app.t("ui-keymap-assign"), gtk::ResponseType::Accept);
    add_class(&assign_btn, "suggested-action");
    assign_btn.set_sensitive(false);
    let _ = (&remove_btn, &reset_btn);

    let area = dlg.content_area();
    area.set_spacing(10);
    area.set_margin_start(16);
    area.set_margin_end(16);
    area.set_margin_top(14);
    area.set_margin_bottom(10);

    let title_lbl = gtk::Label::new(Some(description));
    add_class(&title_lbl, "glc-bold");
    title_lbl.set_halign(gtk::Align::Start);
    area.pack_start(&title_lbl, false, false, 0);

    let current_sc = app.shortcut_for(action_id);
    let capture_lbl = gtk::Label::new(Some(&if current_sc.is_empty() {
        app.t("ui-keymap-press-hint")
    } else {
        format!("{}  ({})", app.t("ui-keymap-press-hint"), current_sc)
    }));
    add_class(&capture_lbl, "glc-keymap-capture");
    capture_lbl.set_halign(gtk::Align::Fill);
    capture_lbl.set_hexpand(true);
    area.pack_start(&capture_lbl, false, false, 0);

    let conflict_lbl = gtk::Label::new(None);
    add_class(&conflict_lbl, "glc-warning");
    add_class(&conflict_lbl, "glc-small");
    conflict_lbl.set_halign(gtk::Align::Start);
    conflict_lbl.set_line_wrap(true);
    conflict_lbl.set_no_show_all(true);
    area.pack_start(&conflict_lbl, false, false, 0);

    let captured: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    {
        let app = Rc::clone(app);
        let action_id = action_id.to_string();
        let capture_lbl = capture_lbl.clone();
        let conflict_lbl = conflict_lbl.clone();
        let assign_btn = assign_btn.clone();
        let captured = Rc::clone(&captured);
        let assign_txt = app.t("ui-keymap-assign");
        let reassign_txt = app.t("ui-keymap-reassign");

        dlg.connect_key_press_event(move |d, ev| {
            use gdk::keys::constants as key;
            if ev.keyval() == key::Escape {
                d.response(gtk::ResponseType::Cancel);
                return glib::Propagation::Stop;
            }
            if let Some(sc) = event_to_shortcut_string(ev) {
                capture_lbl.set_text(&sc);
                *captured.borrow_mut() = Some(sc.clone());

                let (conflict_names, msg) = {
                    let wb = app.state.borrow();
                    let names: Vec<String> = wb
                        .keymap
                        .actions_for_shortcut(&sc)
                        .into_iter()
                        .filter(|b| b.action_id != action_id)
                        .map(|b| b.description.clone())
                        .collect();
                    let msg = if names.is_empty() {
                        String::new()
                    } else {
                        wb.l10n
                            .t_args("ui-keymap-conflict", &[("actions", &names.join(", "))])
                    };
                    (names, msg)
                };

                if conflict_names.is_empty() {
                    conflict_lbl.hide();
                    if let Ok(b) = assign_btn.clone().downcast::<gtk::Button>() {
                        b.set_label(&assign_txt);
                    }
                } else {
                    conflict_lbl.set_text(&msg);
                    conflict_lbl.show();
                    if let Ok(b) = assign_btn.clone().downcast::<gtk::Button>() {
                        b.set_label(&reassign_txt);
                    }
                }
                assign_btn.set_sensitive(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Stop
        });
    }

    dlg.show_all();
    let resp = dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }

    match resp {
        gtk::ResponseType::Accept => {
            if let Some(sc) = captured.borrow().clone() {
                app.state
                    .borrow_mut()
                    .set_keymap_override(action_id, &sc, true);
                return true;
            }
            false
        }
        gtk::ResponseType::Other(x) if x == RESP_REMOVE as u16 => {
            app.state
                .borrow_mut()
                .set_keymap_override(action_id, "", false);
            true
        }
        gtk::ResponseType::Other(x) if x == RESP_RESET as u16 => {
            app.state.borrow_mut().reset_keymap_override(action_id);
            true
        }
        _ => false,
    }
}
