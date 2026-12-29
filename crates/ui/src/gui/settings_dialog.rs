//! Settings dialog for text in the interface, the editor and the terminal: font, size, line
//! height, indentation, the editor's right margin, actions on save and the terminal's
//! scrollback. A change applies to the window, the open editors and terminals at
//! once and is saved to the user's `settings.toml`. An option that the project's
//! `.glcode/settings.toml` sets is shown read-only, with a note: the project's value wins over
//! the user's.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use glcode_core::settings::{EditorSettings, IndentSettings, Settings, TerminalSettings};
use glcode_editor::EditorLanguage;
use gtk::prelude::*;

use super::editor::{
    editor_families, editor_font, font_attrs, letter_spacing as letter_spacing_px, measure_font,
    set_tab_stops, LETTER_SPACING_MAX, LETTER_SPACING_MIN,
};
use super::style::{
    add_class, ui_font_size, ui_scale, Rgb, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN, UI_SCALE_MAX,
    UI_SCALE_MIN,
};
use super::App;
use crate::workbench::{zoomed_font_size, FONT_SIZE_MAX, FONT_SIZE_MIN};

/// How long the interface font must stay unchanged before the window is restyled with it.
const RESTYLE_DELAY: Duration = Duration::from_millis(400);

/// Room the dialog needs beside its rows: title bar, margins, Reset to Defaults and Close.
const DIALOG_CHROME_HEIGHT: i32 = 200;

/// The least height the rows get, however small the screen.
const ROWS_MIN_HEIGHT: i32 = 240;

/// The most scrollback lines the dialog offers per terminal: a 200-column line takes a few KB.
const SCROLLBACK_LINES_MAX: usize = 100_000;

/// The widest right margin the dialog offers, in columns.
const RIGHT_MARGIN_MAX: usize = 400;

/// The id of "All languages" in the Indentation list; no language has it.
const ALL_LANGUAGES: &str = "*";

const PREVIEW_TEXT: &str = "func greet(name string) string {
\tif name == \"\" {
\t\treturn \"Hello, world\" // 0O lI1 => != <= {} 漢字
\t}
\treturn \"Hello, \" + name
}";

/// Opens the Settings dialog (gear menu → Settings…, `Ctrl+Alt+S`).
pub(crate) fn show_settings_dialog(app: &Rc<App>) {
    let (s, project_keys) = {
        let wb = app.state.borrow();
        (wb.settings.clone(), wb.project_setting_keys())
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(&app.t("settings-title")),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(&app.t("ui-close"), gtk::ResponseType::Close)],
    );
    dialog.set_default_size(620, -1);
    add_class(&dialog, "glc-popup");
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(14);
    content.set_margin_end(14);
    content.set_margin_top(10);
    content.set_margin_bottom(8);

    let mut form = Form {
        grid: gtk::Grid::new(),
        rows: 0,
        project_keys,
        note: app.t("settings-project-value"),
        note_hint: app.t("settings-project-value-hint"),
    };
    form.grid.set_row_spacing(6);
    form.grid.set_column_spacing(12);

    let ctx = dialog.pango_context();
    let mono_fonts = font_families(&ctx, true);
    let all_fonts = font_families(&ctx, false);

    // Interface
    form.section(&app.t("settings-interface"));
    let ui_family = font_combo(&all_fonts, &s.ui_font);
    form.row("ui_font", &app.t("settings-font"), &ui_family);
    let ui_size = spin(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX, 0.5, 1, ui_font_size(&s));
    form.row("ui_font_size", &app.t("settings-size"), &ui_size);
    // In percent: 80 to 200.
    let ui_scale_percent = spin(
        (UI_SCALE_MIN * 100.0) as f32,
        (UI_SCALE_MAX * 100.0) as f32,
        5.0,
        0,
        (ui_scale(&s) * 100.0).round() as f32,
    );
    ui_scale_percent.set_tooltip_text(Some(&app.t("settings-ui-scale-hint")));
    form.row("ui_scale", &app.t("settings-ui-scale"), &ui_scale_percent);

    // Editor font
    form.section(&app.t("settings-editor-font"));
    let editor_family = font_combo(&mono_fonts, &s.editor.font_family);
    form.row(
        "editor.font_family",
        &app.t("settings-font"),
        &editor_family,
    );
    let all_fonts_check = gtk::CheckButton::with_label(&app.t("settings-all-fonts"));
    form.row("", "", &all_fonts_check);
    // Any installed font: those with CJK or symbols are rarely monospace.
    let fallback_family = font_combo(&all_fonts, &s.editor.fallback_font);
    fallback_family.set_tooltip_text(Some(&app.t("settings-fallback-font-hint")));
    form.row(
        "editor.fallback_font",
        &app.t("settings-fallback-font"),
        &fallback_family,
    );
    let editor_size = spin(
        FONT_SIZE_MIN,
        FONT_SIZE_MAX,
        0.5,
        1,
        zoomed_font_size(s.editor.font_size, EditorSettings::default().font_size, 0.0),
    );
    form.row("editor.font_size", &app.t("settings-size"), &editor_size);
    let line_height = spin(1.0, 3.0, 0.05, 2, s.editor.line_height);
    form.row(
        "editor.line_height",
        &app.t("settings-line-height"),
        &line_height,
    );
    let letter_spacing = spin(
        LETTER_SPACING_MIN,
        LETTER_SPACING_MAX,
        0.1,
        1,
        letter_spacing_px(&s.editor),
    );
    form.row(
        "editor.letter_spacing",
        &app.t("settings-letter-spacing"),
        &letter_spacing,
    );
    let ligatures = gtk::CheckButton::with_label(&app.t("settings-ligatures"));
    ligatures.set_active(s.editor.font_ligatures);
    ligatures.set_tooltip_text(Some(&app.t("settings-ligatures-hint")));
    form.row("editor.font_ligatures", "", &ligatures);
    let preview = gtk::DrawingArea::new();
    preview.set_size_request(-1, 150);
    let preview_frame = gtk::Frame::new(None);
    preview_frame.add(&preview);
    form.grid.attach(&preview_frame, 0, form.rows, 3, 1);
    form.rows += 1;

    // Terminal font
    form.section(&app.t("settings-terminal-font"));
    let terminal_family = font_combo(&mono_fonts, &s.terminal.font_family);
    form.row(
        "terminal.font_family",
        &app.t("settings-font"),
        &terminal_family,
    );
    let terminal_size = spin(
        FONT_SIZE_MIN,
        FONT_SIZE_MAX,
        0.5,
        1,
        zoomed_font_size(
            s.terminal.font_size,
            TerminalSettings::default().font_size,
            0.0,
        ),
    );
    form.row(
        "terminal.font_size",
        &app.t("settings-size"),
        &terminal_size,
    );
    let editor_font_check = gtk::CheckButton::with_label(&app.t("settings-terminal-editor-font"));
    editor_font_check.set_active(s.terminal.use_editor_font);
    form.row("terminal.use_editor_font", "", &editor_font_check);
    // The terminal's own font and size, unless the project sets them: off while it uses the
    // editor's.
    let own_font: Vec<gtk::Widget> = [
        (terminal_family.clone().upcast(), "terminal.font_family"),
        (terminal_size.clone().upcast(), "terminal.font_size"),
    ]
    .into_iter()
    .filter(|(_, key)| !form.project_keys.contains(*key))
    .map(|(widget, _)| widget)
    .collect();
    let show_own_font = move |editor_font: bool| {
        for widget in &own_font {
            widget.set_sensitive(!editor_font);
        }
    };
    show_own_font(s.terminal.use_editor_font);
    let scrollback = spin(
        0.0,
        SCROLLBACK_LINES_MAX as f32,
        1000.0,
        0,
        s.terminal.scrollback_lines.min(SCROLLBACK_LINES_MAX) as f32,
    );
    form.row(
        "terminal.scrollback_lines",
        &app.t("settings-scrollback"),
        &scrollback,
    );

    // Indentation: for all languages, or for one with its own.
    form.section(&app.t("settings-indentation"));
    let language_options: Vec<(&str, String)> =
        std::iter::once((ALL_LANGUAGES, app.t("settings-all-languages")))
            .chain(
                EditorLanguage::ALL
                    .iter()
                    .map(|l| (l.id(), l.name().to_string())),
            )
            .collect();
    let indent_language = choice(&language_options, ALL_LANGUAGES);
    form.row("", &app.t("settings-indent-language"), &indent_language);
    let own_indent = gtk::CheckButton::with_label(&app.t("settings-own-indent"));
    own_indent.set_tooltip_text(Some(&app.t("settings-own-indent-hint")));
    form.row("", "", &own_indent);
    // The rows take no key: which options the project sets depends on the language, and
    // `sync_indent` shows the note for them.
    let tab_size = spin(1.0, 16.0, 1.0, 0, s.editor.tab_size as f32);
    form.row("", &app.t("settings-tab-size"), &tab_size);
    let insert_spaces = gtk::CheckButton::with_label(&app.t("settings-insert-spaces"));
    insert_spaces.set_active(s.editor.insert_spaces);
    form.row("", "", &insert_spaces);
    let indent_note = gtk::Label::new(Some(&form.note));
    add_class(&indent_note, "glc-muted");
    indent_note.set_tooltip_text(Some(&form.note_hint));
    indent_note.set_halign(gtk::Align::Start);
    indent_note.set_no_show_all(true);
    // Without a caption, so that the row takes no room while the note is hidden.
    form.grid.attach(&indent_note, 1, form.rows, 2, 1);
    form.rows += 1;

    // Display
    form.section(&app.t("settings-display"));
    let right_margin = spin(
        0.0,
        RIGHT_MARGIN_MAX as f32,
        1.0,
        0,
        s.editor.right_margin.min(RIGHT_MARGIN_MAX) as f32,
    );
    right_margin.set_tooltip_text(Some(&app.t("settings-right-margin-hint")));
    form.row(
        "editor.right_margin",
        &app.t("settings-right-margin"),
        &right_margin,
    );
    let show_whitespace = choice(
        &[
            ("none", app.t("settings-whitespace-none")),
            ("trailing", app.t("settings-whitespace-trailing")),
            ("all", app.t("settings-whitespace-all")),
        ],
        &s.editor.show_whitespace,
    );
    form.row(
        "editor.show_whitespace",
        &app.t("settings-show-whitespace"),
        &show_whitespace,
    );
    let caret_shape = choice(
        &[
            ("bar", app.t("settings-caret-bar")),
            ("block", app.t("settings-caret-block")),
            ("underline", app.t("settings-caret-underline")),
        ],
        &s.editor.caret_shape,
    );
    form.row(
        "editor.caret_shape",
        &app.t("settings-caret-shape"),
        &caret_shape,
    );
    let display_checks = [
        (
            "editor.word_wrap",
            app.t("settings-soft-wrap"),
            Some(app.t("settings-soft-wrap-hint")),
            s.editor.word_wrap,
        ),
        (
            "editor.caret_blink",
            app.t("settings-caret-blink"),
            None,
            s.editor.caret_blink,
        ),
        (
            "editor.indent_guides",
            app.t("settings-indent-guides"),
            None,
            s.editor.indent_guides,
        ),
        (
            "editor.sticky_scroll",
            app.t("settings-sticky-scroll"),
            Some(app.t("settings-sticky-scroll-hint")),
            s.editor.sticky_scroll,
        ),
        (
            "editor.inlay_hints",
            app.t("settings-inlay-hints"),
            Some(app.t("settings-inlay-hints-hint")),
            s.editor.inlay_hints,
        ),
        (
            "editor.minimap",
            app.t("ui-minimap"),
            Some(app.t("ui-minimap-hint")),
            s.editor.minimap,
        ),
    ]
    .map(|(key, label, hint, active)| {
        let check = gtk::CheckButton::with_label(&label);
        check.set_active(active);
        check.set_tooltip_text(hint.as_deref());
        form.row(key, "", &check);
        check
    });
    let [soft_wrap, caret_blink, indent_guides, sticky_scroll, inlay_hints, minimap] =
        display_checks;

    // On save
    form.section(&app.t("settings-on-save"));
    let reformat_on_save = gtk::CheckButton::with_label(&app.t("settings-reformat-on-save"));
    reformat_on_save.set_active(s.editor.reformat_on_save);
    reformat_on_save.set_tooltip_text(Some(&app.t("settings-reformat-on-save-hint")));
    form.row("editor.reformat_on_save", "", &reformat_on_save);
    let trim_whitespace = gtk::CheckButton::with_label(&app.t("settings-trim-whitespace"));
    trim_whitespace.set_active(s.editor.trim_trailing_whitespace);
    trim_whitespace.set_tooltip_text(Some(&app.t("settings-trim-whitespace-hint")));
    form.row("editor.trim_trailing_whitespace", "", &trim_whitespace);
    let final_newline = gtk::CheckButton::with_label(&app.t("settings-final-newline"));
    final_newline.set_active(s.editor.insert_final_newline);
    final_newline.set_tooltip_text(Some(&app.t("settings-final-newline-hint")));
    form.row("editor.insert_final_newline", "", &final_newline);

    // The rows scroll when they would make the dialog taller than the screen; Reset to
    // Defaults and Close stay below them.
    let rows = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    rows.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    rows.set_propagate_natural_height(true);
    rows.set_max_content_height(max_rows_height(app));
    rows.add(&form.grid);
    // Tab into a row out of view scrolls it in.
    form.grid.set_focus_vadjustment(&rows.vadjustment());
    content.pack_start(&rows, true, true, 0);
    for combo in [
        &ui_family,
        &editor_family,
        &fallback_family,
        &terminal_family,
        &indent_language,
        &show_whitespace,
        &caret_shape,
    ] {
        wheel_scrolls_rows(combo);
    }
    for spin in [
        &ui_size,
        &ui_scale_percent,
        &editor_size,
        &line_height,
        &letter_spacing,
        &terminal_size,
        &scrollback,
        &tab_size,
        &right_margin,
    ] {
        wheel_scrolls_rows(spin);
    }
    let reset = gtk::Button::with_label(&app.t("settings-reset"));
    add_class(&reset, "glc-outline");
    reset.set_halign(gtk::Align::Start);
    reset.set_margin_top(6);
    content.pack_start(&reset, false, false, 0);

    {
        let app = Rc::clone(app);
        let size = editor_size.clone();
        preview.connect_draw(move |w, cr| {
            draw_preview(&app, w, cr, size.value());
            glib::Propagation::Stop
        });
    }

    let writer = Writer {
        app: Rc::clone(app),
        preview: preview.clone(),
        restyle_gen: Rc::new(Cell::new(0)),
        rescale_pending: Rc::new(Cell::new(false)),
    };
    {
        let ed = writer.clone();
        on_font_change(&ui_family, move |family| {
            ed.change(|s| &mut s.ui_font, family);
            ed.restyle_soon();
        });
    }
    {
        let ed = writer.clone();
        ui_size.connect_value_changed(move |sb| {
            ed.change(|s| &mut s.ui_font_size, sb.value() as f32);
            ed.restyle_soon();
        });
    }
    {
        let ed = writer.clone();
        ui_scale_percent.connect_value_changed(move |sb| {
            ed.change(|s| &mut s.ui_scale, (sb.value() / 100.0) as f32);
            ed.rescale_soon();
        });
    }
    {
        let ed = writer.clone();
        on_font_change(&editor_family, move |family| {
            ed.change(|s| &mut s.editor.font_family, family)
        });
    }
    {
        // Unlike the other font lists, an empty entry is a value here: no fallback font.
        let ed = writer.clone();
        fallback_family.connect_changed(move |combo| {
            let family = combo_entry(combo)
                .map(|e| e.text().trim().to_string())
                .unwrap_or_default();
            ed.change(|s| &mut s.editor.fallback_font, family);
        });
    }
    {
        let ed = writer.clone();
        on_font_change(&terminal_family, move |family| {
            ed.change(|s| &mut s.terminal.font_family, family)
        });
    }
    {
        let ed = writer.clone();
        editor_size.connect_value_changed(move |sb| {
            ed.end_zoom();
            ed.change(|s| &mut s.editor.font_size, sb.value() as f32)
        });
    }
    {
        let ed = writer.clone();
        line_height.connect_value_changed(move |sb| {
            ed.change(|s| &mut s.editor.line_height, sb.value() as f32)
        });
    }
    {
        let ed = writer.clone();
        letter_spacing.connect_value_changed(move |sb| {
            ed.change(|s| &mut s.editor.letter_spacing, sb.value() as f32)
        });
    }
    save_on_toggle(&ligatures, &writer, |s| &mut s.editor.font_ligatures);
    {
        let ed = writer.clone();
        editor_font_check.connect_toggled(move |chk| {
            ed.change(|s| &mut s.terminal.use_editor_font, chk.is_active());
            show_own_font(chk.is_active());
        });
    }
    {
        let ed = writer.clone();
        terminal_size.connect_value_changed(move |sb| {
            ed.end_zoom();
            ed.change(|s| &mut s.terminal.font_size, sb.value() as f32)
        });
    }
    {
        let ed = writer.clone();
        scrollback.connect_value_changed(move |sb| {
            ed.change(|s| &mut s.terminal.scrollback_lines, sb.value() as usize)
        });
    }
    // Shows the selected language's indentation; its controls are greyed out while it has none
    // of its own, and options set by the project stay read-only.
    let indent_syncing = Rc::new(Cell::new(false));
    let sync_indent = {
        let (app, syncing) = (Rc::clone(app), Rc::clone(&indent_syncing));
        let project_keys = form.project_keys.clone();
        let (language, own, size, spaces, note) = (
            indent_language.clone(),
            own_indent.clone(),
            tab_size.clone(),
            insert_spaces.clone(),
            indent_note.clone(),
        );
        Rc::new(move || {
            let id = language.active_id().unwrap_or_else(|| ALL_LANGUAGES.into());
            let ((size_now, spaces_now), has_own) = {
                let wb = app.state.borrow();
                let es = &wb.settings.editor;
                (es.indent_for(&id), es.languages.contains_key(id.as_str()))
            };
            let all = id == ALL_LANGUAGES;
            let key = |option: &str| {
                if all {
                    format!("editor.{option}")
                } else {
                    format!("editor.languages.{id}.{option}")
                }
            };
            let locked = |option: &str| project_keys.contains(&key(option));
            let editable = all || has_own;
            syncing.set(true);
            size.set_value(size_now as f64);
            spaces.set_active(spaces_now);
            own.set_active(!all && has_own);
            own.set_sensitive(!all && !locked("tab_size") && !locked("insert_spaces"));
            size.set_sensitive(editable && !locked("tab_size"));
            spaces.set_sensitive(editable && !locked("insert_spaces"));
            note.set_visible(locked("tab_size") || locked("insert_spaces"));
            syncing.set(false);
        })
    };
    {
        let sync = Rc::clone(&sync_indent);
        indent_language.connect_changed(move |_| sync());
    }
    {
        let (ed, syncing, sync) = (
            writer.clone(),
            Rc::clone(&indent_syncing),
            Rc::clone(&sync_indent),
        );
        let (app, language) = (Rc::clone(app), indent_language.clone());
        own_indent.connect_toggled(move |chk| {
            let Some(id) = language.active_id().filter(|id| id != ALL_LANGUAGES) else {
                return;
            };
            if syncing.get() {
                return;
            }
            let id = id.to_string();
            if chk.is_active() {
                // It starts from the indentation the language has now, as the dialog shows it.
                let (tab_size, insert_spaces) = app.state.borrow().settings.editor.indent_for(&id);
                let own = IndentSettings {
                    tab_size: Some(tab_size),
                    insert_spaces: Some(insert_spaces),
                };
                ed.edit(|s| {
                    s.editor.languages.insert(id.clone(), own.clone());
                });
            } else {
                ed.edit(|s| {
                    s.editor.languages.remove(&id);
                });
            }
            sync();
        });
    }
    {
        let (ed, syncing) = (writer.clone(), Rc::clone(&indent_syncing));
        let language = indent_language.clone();
        tab_size.connect_value_changed(move |sb| {
            if syncing.get() {
                return;
            }
            let size = sb.value() as usize;
            match language.active_id().filter(|id| id != ALL_LANGUAGES) {
                None => ed.change(|s| &mut s.editor.tab_size, size),
                Some(id) => ed.edit(|s| {
                    s.editor
                        .languages
                        .entry(id.to_string())
                        .or_default()
                        .tab_size = Some(size)
                }),
            }
        });
    }
    {
        let ed = writer.clone();
        right_margin.connect_value_changed(move |sb| {
            ed.change(|s| &mut s.editor.right_margin, sb.value() as usize)
        });
    }
    {
        let (ed, syncing) = (writer.clone(), Rc::clone(&indent_syncing));
        let language = indent_language.clone();
        insert_spaces.connect_toggled(move |chk| {
            if syncing.get() {
                return;
            }
            let spaces = chk.is_active();
            match language.active_id().filter(|id| id != ALL_LANGUAGES) {
                None => ed.change(|s| &mut s.editor.insert_spaces, spaces),
                Some(id) => ed.edit(|s| {
                    s.editor
                        .languages
                        .entry(id.to_string())
                        .or_default()
                        .insert_spaces = Some(spaces)
                }),
            }
        });
    }
    sync_indent();
    {
        let ed = writer.clone();
        show_whitespace.connect_changed(move |combo| {
            if let Some(id) = combo.active_id() {
                ed.change(|s| &mut s.editor.show_whitespace, id.to_string());
            }
        });
    }
    {
        let ed = writer.clone();
        caret_shape.connect_changed(move |combo| {
            if let Some(id) = combo.active_id() {
                ed.change(|s| &mut s.editor.caret_shape, id.to_string());
            }
        });
    }
    save_on_toggle(&soft_wrap, &writer, |s| &mut s.editor.word_wrap);
    save_on_toggle(&caret_blink, &writer, |s| &mut s.editor.caret_blink);
    save_on_toggle(&indent_guides, &writer, |s| &mut s.editor.indent_guides);
    save_on_toggle(&sticky_scroll, &writer, |s| &mut s.editor.sticky_scroll);
    {
        let (ed, app) = (writer.clone(), Rc::clone(app));
        inlay_hints.connect_toggled(move |chk| {
            ed.change(|s| &mut s.editor.inlay_hints, chk.is_active());
            if chk.is_active() {
                // Files opened while the option was off have none yet.
                app.state.borrow().request_inlay_hints();
            }
        });
    }
    {
        let (ed, app) = (writer.clone(), Rc::clone(app));
        minimap.connect_toggled(move |chk| {
            ed.change(|s| &mut s.editor.minimap, chk.is_active());
            // The gear menu and the header button show it too.
            app.sync_minimap_ui(chk.is_active());
        });
    }
    {
        let ed = writer.clone();
        reformat_on_save.connect_toggled(move |chk| {
            ed.change(|s| &mut s.editor.reformat_on_save, chk.is_active())
        });
    }
    {
        let ed = writer.clone();
        trim_whitespace.connect_toggled(move |chk| {
            ed.change(|s| &mut s.editor.trim_trailing_whitespace, chk.is_active())
        });
    }
    {
        let ed = writer.clone();
        final_newline.connect_toggled(move |chk| {
            ed.change(|s| &mut s.editor.insert_final_newline, chk.is_active())
        });
    }
    {
        let combos = [editor_family.clone(), terminal_family.clone()];
        all_fonts_check.connect_toggled(move |chk| {
            let fonts = if chk.is_active() {
                &all_fonts
            } else {
                &mono_fonts
            };
            for combo in &combos {
                // Refilling the list leaves the typed or chosen family in the entry as it is.
                combo.remove_all();
                for family in fonts {
                    combo.append_text(family);
                }
            }
        });
    }
    let (reset_project_keys, reset_sync_indent) = (form.project_keys.clone(), sync_indent);
    reset.connect_clicked(move |_| {
        writer.end_zoom();
        // Each control saves its own default; options set by the project stay read-only.
        let (d, e, t) = (
            Settings::default(),
            EditorSettings::default(),
            TerminalSettings::default(),
        );
        // First, so that the terminal's font and size below are editable again, and the tab
        // size and spaces are the ones for all languages.
        if editor_font_check.is_sensitive() {
            editor_font_check.set_active(t.use_editor_font);
        }
        indent_language.set_active_id(Some(ALL_LANGUAGES));
        let set_family = |combo: &gtk::ComboBoxText, family: &str| {
            if let Some(entry) = combo_entry(combo).filter(|_| combo.is_sensitive()) {
                entry.set_text(family);
            }
        };
        set_family(&ui_family, &d.ui_font);
        set_family(&editor_family, &e.font_family);
        set_family(&fallback_family, &e.fallback_font);
        set_family(&terminal_family, &t.font_family);
        for (spin, value) in [
            (&ui_size, d.ui_font_size),
            (&ui_scale_percent, d.ui_scale * 100.0),
            (&editor_size, e.font_size),
            (&line_height, e.line_height),
            (&letter_spacing, e.letter_spacing),
            (&terminal_size, t.font_size),
            (&scrollback, t.scrollback_lines as f32),
            (&tab_size, e.tab_size as f32),
            (&right_margin, e.right_margin as f32),
        ] {
            if spin.is_sensitive() {
                spin.set_value(decimal(value));
            }
        }
        for (check, value) in [
            (&insert_spaces, e.insert_spaces),
            (&reformat_on_save, e.reformat_on_save),
            (&trim_whitespace, e.trim_trailing_whitespace),
            (&final_newline, e.insert_final_newline),
            (&ligatures, e.font_ligatures),
            (&soft_wrap, e.word_wrap),
            (&caret_blink, e.caret_blink),
            (&indent_guides, e.indent_guides),
            (&sticky_scroll, e.sticky_scroll),
            (&inlay_hints, e.inlay_hints),
            (&minimap, e.minimap),
        ] {
            if check.is_sensitive() {
                check.set_active(value);
            }
        }
        // A value the list does not know shows the default already, so selecting it changes
        // nothing: write the default too.
        if show_whitespace.is_sensitive() {
            show_whitespace.set_active_id(Some(&e.show_whitespace));
            writer.change(|s| &mut s.editor.show_whitespace, e.show_whitespace.clone());
        }
        if caret_shape.is_sensitive() {
            caret_shape.set_active_id(Some(&e.caret_shape));
            writer.change(|s| &mut s.editor.caret_shape, e.caret_shape.clone());
        }
        // Languages lose their own indentation, except the options the project sets.
        writer.edit(|s| {
            s.editor.languages.retain(|id, own| {
                let user = |option: &str| {
                    !reset_project_keys.contains(&format!("editor.languages.{id}.{option}"))
                };
                if user("tab_size") {
                    own.tab_size = None;
                }
                if user("insert_spaces") {
                    own.insert_spaces = None;
                }
                own.tab_size.is_some() || own.insert_spaces.is_some()
            })
        });
        reset_sync_indent();
    });

    dialog.show_all();
    let _ = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
}

/// Saves the changes the dialog's controls make and shows them in the editors and terminals.
#[derive(Clone)]
struct Writer {
    app: Rc<App>,
    preview: gtk::DrawingArea,
    /// Bumped by every interface font or scale change; only the last one restyles the window.
    restyle_gen: Rc<Cell<u64>>,
    /// A scale change is waiting for the restyle: the icons and panels follow it too.
    rescale_pending: Rc<Cell<bool>>,
}

impl Writer {
    /// Restyles the window with the interface font once it has stopped changing for
    /// [`RESTYLE_DELAY`]. A restyle reloads the whole stylesheet, which takes tens of ms, and a
    /// larger font moves this dialog's controls: restyling on every click of "+" would move the
    /// button away from the pointer while it is being clicked.
    fn restyle_soon(&self) {
        let gen = self.restyle_gen.get().wrapping_add(1);
        self.restyle_gen.set(gen);
        let (app, restyle_gen) = (Rc::clone(&self.app), Rc::clone(&self.restyle_gen));
        let rescale = Rc::clone(&self.rescale_pending);
        glib::timeout_add_local_once(RESTYLE_DELAY, move || {
            if restyle_gen.get() != gen {
                return;
            }
            if rescale.take() {
                app.apply_ui_scale();
            } else {
                app.apply_css();
            }
        });
    }

    /// [`Self::restyle_soon`] for a scale change, which also redraws the icons and panels.
    fn rescale_soon(&self) {
        self.rescale_pending.set(true);
        self.restyle_soon();
    }

    /// A font size set in the dialog is the size to see, so the Ctrl+wheel zoom ends.
    fn end_zoom(&self) {
        {
            let mut wb = self.app.state.borrow_mut();
            if std::mem::take(&mut wb.font_zoom) == 0.0 {
                return;
            }
            // "Font size: …" from the zoom no longer holds.
            wb.status_message.clear();
        }
        self.app.apply_text_settings();
        self.app.refresh_status();
    }

    /// Sets the option that `field` points to, unless it already has `value`.
    fn change<T: Clone + PartialEq>(&self, field: fn(&mut Settings) -> &mut T, value: T) {
        if *field(&mut self.app.state.borrow_mut().settings) == value {
            return;
        }
        self.edit(|s| *field(s) = value.clone());
    }

    /// Applies `edit` to the settings and saves it, for a change no single field names.
    fn edit(&self, edit: impl Fn(&mut Settings)) {
        let result = self.app.state.borrow_mut().edit_user_settings(edit);
        if let Err(err) = result {
            let mut wb = self.app.state.borrow_mut();
            wb.status_message = wb
                .l10n
                .t_args("settings-save-failed", &[("error", &err.to_string())]);
        }
        self.app.apply_text_settings();
        self.app.refresh_status();
        self.preview.queue_draw();
    }
}

/// The dialog's rows: a label, a control and, for an option the project sets, a note.
struct Form {
    grid: gtk::Grid,
    rows: i32,
    project_keys: BTreeSet<String>,
    note: String,
    note_hint: String,
}

impl Form {
    fn section(&mut self, title: &str) {
        let label = gtk::Label::new(Some(&title.to_uppercase()));
        add_class(&label, "glc-section-title");
        label.set_halign(gtk::Align::Start);
        if self.rows > 0 {
            label.set_margin_top(10);
        }
        self.grid.attach(&label, 0, self.rows, 3, 1);
        self.rows += 1;
    }

    /// Adds `control` for the option `key` (dotted, as in `settings.toml`).
    fn row(&mut self, key: &str, label: &str, control: &impl IsA<gtk::Widget>) {
        let caption = gtk::Label::new(Some(label));
        caption.set_halign(gtk::Align::Start);
        self.grid.attach(&caption, 0, self.rows, 1, 1);
        if self.project_keys.contains(key) {
            control.set_sensitive(false);
            self.grid.attach(control, 1, self.rows, 1, 1);
            let note = gtk::Label::new(Some(&self.note));
            add_class(&note, "glc-muted");
            note.set_tooltip_text(Some(&self.note_hint));
            self.grid.attach(&note, 2, self.rows, 1, 1);
        } else {
            self.grid.attach(control, 1, self.rows, 2, 1);
        }
        self.rows += 1;
    }
}

/// Installed font families, sorted by name; only monospace ones when `monospace` is set.
fn font_families(ctx: &pango::Context, monospace: bool) -> Vec<String> {
    let mut names: Vec<String> = ctx
        .list_families()
        .iter()
        .filter(|f| !monospace || f.is_monospace())
        .map(|f| f.name().to_string())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

/// A font family list whose entry also takes a list typed by hand, such as `Fira Code, monospace`.
fn font_combo(families: &[String], current: &str) -> gtk::ComboBoxText {
    let combo = gtk::ComboBoxText::with_entry();
    combo.set_hexpand(true);
    for family in families {
        combo.append_text(family);
    }
    if let Some(entry) = combo_entry(&combo) {
        entry.set_text(current);
    }
    combo
}

/// The most height the rows may take: the work area of the main window's monitor less
/// [`DIALOG_CHROME_HEIGHT`]; -1 (no limit) when there is no monitor.
fn max_rows_height(app: &App) -> i32 {
    let display = app.window.display();
    let monitor = app
        .window
        .window()
        .and_then(|w| display.monitor_at_window(&w))
        .or_else(|| display.monitor(0));
    monitor.map_or(-1, |m| {
        (m.workarea().height() - DIALOG_CHROME_HEIGHT).max(ROWS_MIN_HEIGHT)
    })
}

/// The mouse wheel over a size field or a font list scrolls the rows: GTK would change the
/// value under the pointer, and the dialog saves every change at once. A size field being
/// edited (with the keyboard focus) keeps the wheel; a font list never has the focus itself,
/// its entry has.
fn wheel_scrolls_rows(control: &impl IsA<gtk::Widget>) {
    control.connect_scroll_event(|w, _| {
        if !w.has_focus() {
            // Skip the control's own handler; the event goes on to the scrolled window.
            w.stop_signal_emission_by_name("scroll-event");
        }
        glib::Propagation::Proceed
    });
}

fn combo_entry(combo: &gtk::ComboBoxText) -> Option<gtk::Entry> {
    combo.child()?.downcast().ok()
}

/// Calls `apply` with the family chosen from the list or typed; an empty entry changes nothing.
fn on_font_change(combo: &gtk::ComboBoxText, apply: impl Fn(String) + 'static) {
    combo.connect_changed(move |combo| {
        let family = combo_entry(combo)
            .map(|e| e.text().trim().to_string())
            .unwrap_or_default();
        if !family.is_empty() {
            apply(family);
        }
    });
}

/// Saves the option `field` points to whenever `check` is toggled.
fn save_on_toggle(
    check: &gtk::CheckButton,
    writer: &Writer,
    field: fn(&mut Settings) -> &mut bool,
) {
    let ed = writer.clone();
    check.connect_toggled(move |chk| ed.change(field, chk.is_active()));
}

/// A list of choices shown by their labels and saved by their ids, such as `trailing`. A value
/// it does not know shows the first choice, the default that the editor falls back to.
fn choice(options: &[(&str, String)], current: &str) -> gtk::ComboBoxText {
    let combo = gtk::ComboBoxText::new();
    for (id, label) in options {
        combo.append(Some(id), label);
    }
    if !combo.set_active_id(Some(current)) {
        combo.set_active(Some(0));
    }
    combo.set_halign(gtk::Align::Start);
    combo
}

/// `value` as the decimal that `settings.toml` holds: `1.45`, not `1.4500000476837158`. A spin
/// button started from the latter steps (with the wheel) to `1.4000000476837158`, saved as
/// `1.4000001`.
fn decimal(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

fn spin(min: f32, max: f32, step: f64, digits: u32, value: f32) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(min as f64, max as f64, step);
    spin.set_digits(digits);
    spin.set_value(decimal(value));
    spin.set_halign(gtk::Align::Start);
    spin
}

/// Sample code in the editor's font, line height, letter spacing, ligatures, tab size and
/// colors, at the dialog's size
/// (without the Ctrl+wheel zoom).
fn draw_preview(app: &App, area: &gtk::DrawingArea, cr: &cairo::Context, size_px: f64) {
    let wb = app.state.borrow();
    let es = &wb.settings.editor;
    Rgb::hex(&wb.theme.ui.editor_bg).set(cr);
    let _ = cr.paint();
    let ctx = area.pango_context();
    let desc = editor_font(&editor_families(&ctx, es), size_px);
    let m = measure_font(&ctx, &desc, es);
    let sc = area.style_context();
    let (r, g, b) = Rgb::hex(&wb.theme.ui.text_primary).to_pango();
    let attrs = font_attrs(es);
    attrs.insert(pango::AttrColor::new_foreground(r, g, b));
    for (i, line) in PREVIEW_TEXT.lines().enumerate() {
        let layout = pango::Layout::new(&ctx);
        layout.set_font_description(Some(&desc));
        layout.set_attributes(Some(&attrs));
        set_tab_stops(&layout, m.char_w, es.tab_size);
        layout.set_text(line);
        gtk::render_layout(
            &sc,
            cr,
            12.0,
            8.0 + i as f64 * m.line_h + m.text_dy,
            &layout,
        );
    }
}
