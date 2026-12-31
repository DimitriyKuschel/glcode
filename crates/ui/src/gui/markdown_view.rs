//! Built-in Markdown Studio (`glcode.lang.markdown`):
//! - **WYSIWYG** visual rich-text Markdown editor with live formatting toolbar, Typora-style
//!   inline shortcuts (`# `, `- `, `[] `, `> `, `---`, ```` ``` ````), clickable task checkboxes,
//!   active typing styles, undo/redo, and clean bidirectional Markdown sync.
//! - **Live Split** side-by-side editor (Markdown source code + live rendered preview) with
//!   draggable divider, proportional scroll sync, and swap-sides toggle.
//! - **Preview** publication-grade rendered Markdown view with syntax-highlighted code blocks,
//!   Copy button, GFM tables, interactive task checkboxes, GitHub alerts, local image rendering,
//!   and clickable workspace file/URL links.
//! - **Code** pure Markdown source code editor with formatting toolbar.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use glcode_core::l10n::Localizer;
use glcode_core::themes::Theme;
use glcode_editor::highlight::lex_line;
use glcode_editor::{
    inlines_to_plain_text, markdown_stats, parse_markdown, EditorLanguage, LineLexState,
    MarkdownViewMode, MdBlock, MdFormatAction, MdInline, MdListItem, QuoteKind, TableAlign,
    TokenKind,
};
use glib::translate::IntoGlib;
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::{add_class, set_class};
use super::App;
use crate::icons::IconId;

const URL_TAG_PREFIX: &str = "md-url:";
const IMG_TAG_PREFIX: &str = "md-img:";
const LANG_TAG_PREFIX: &str = "md-lang:";
const ALIGN_TAG_PREFIX: &str = "md-align:";
const INDENT_TAG_PREFIX: &str = "md-indent:";

const STYLE_BOLD: u8 = 1 << 0;
const STYLE_ITALIC: u8 = 1 << 1;
const STYLE_STRIKE: u8 = 1 << 2;
const STYLE_CODE: u8 = 1 << 3;

const HR_VISUAL: &str = "────────────────────────────────────────";

/// Complete UI state and controller for GLCode's built-in Markdown Studio.
pub(crate) struct MarkdownView {
    pub root: gtk::Box,
    toolbar: gtk::Box,
    fmt_box: gtk::Box,
    live_controls: gtk::Box,

    btn_wysiwyg: gtk::Button,
    btn_live: gtk::Button,
    btn_preview: gtk::Button,
    btn_source: gtk::Button,

    btn_h1: gtk::Button,
    btn_h2: gtk::Button,
    btn_h3: gtk::Button,
    btn_para: gtk::Button,
    btn_bold: gtk::Button,
    btn_italic: gtk::Button,
    btn_strike: gtk::Button,
    btn_code: gtk::Button,
    btn_bullet: gtk::Button,
    btn_numbered: gtk::Button,
    btn_task: gtk::Button,
    btn_quote: gtk::Button,
    btn_codeblock: gtk::Button,
    btn_table: gtk::Button,
    btn_link: gtk::Button,
    btn_image: gtk::Button,
    btn_hr: gtk::Button,

    btn_swap: gtk::Button,
    btn_sync_scroll: gtk::ToggleButton,
    stats_lbl: gtk::Label,

    live_paned: gtk::Paned,
    code_host: gtk::Box,
    rich_host: gtk::Box,
    rich_stack: gtk::Stack,

    pub preview_scroll: gtk::ScrolledWindow,
    preview_content: gtk::Box,

    wysiwyg_view: gtk::TextView,
    wysiwyg_buf: gtk::TextBuffer,

    // Sync & caching state
    syncing_wysiwyg: Cell<bool>,
    wysiwyg_dirty_pending: Cell<bool>,
    /// `false` when the loaded document does not survive a parse -> serialize round trip; the
    /// visual editor is then read-only so it can never rewrite (and lose) such content.
    wysiwyg_lossless: Cell<bool>,
    wysiwyg_sync_gen: Cell<u64>,
    preview_gen: Cell<u64>,
    paned_initialized: Cell<bool>,
    swapped: Cell<bool>,
    pending_inline_style: Cell<u8>,
    last_rel_path: RefCell<String>,
    last_preview_sig: RefCell<(String, u64, String, String)>,
    last_wysiwyg_sig: RefCell<(String, u64)>,
    last_theme_id: RefCell<String>,
    undo_stack: RefCell<Vec<(String, i32)>>,
    redo_stack: RefCell<Vec<(String, i32)>>,
}

impl MarkdownView {
    /// Wraps `editor_root` cleanly inside the Markdown Studio layout container.
    pub fn new(editor_root: &gtk::Box, theme: &Theme, l10n: &Localizer) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // ------------------------------------------------------------------
        // Top Markdown mode & formatting toolbar
        // ------------------------------------------------------------------
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&toolbar, "glc-md-toolbar");
        toolbar.set_no_show_all(true);

        let mode_group = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        add_class(&mode_group, "glc-md-mode-group");
        let mk_mode_btn = |text: &str| {
            let b = gtk::Button::with_label(text);
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            add_class(&b, "glc-md-mode-btn");
            b
        };
        let btn_wysiwyg = mk_mode_btn(&l10n.t("md-mode-wysiwyg"));
        let btn_live = mk_mode_btn(&l10n.t("md-mode-live"));
        let btn_preview = mk_mode_btn(&l10n.t("md-mode-preview"));
        let btn_source = mk_mode_btn(&l10n.t("md-mode-source"));
        mode_group.pack_start(&btn_wysiwyg, false, false, 0);
        mode_group.pack_start(&btn_live, false, false, 0);
        mode_group.pack_start(&btn_preview, false, false, 0);
        mode_group.pack_start(&btn_source, false, false, 0);
        toolbar.pack_start(&mode_group, false, false, 0);

        let fmt_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        fmt_box.pack_start(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            4,
        );
        let mk_fmt = |markup: &str| {
            let b = gtk::Button::new();
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            add_class(&b, "glc-md-fmt-btn");
            let l = gtk::Label::new(None);
            l.set_markup(markup);
            b.add(&l);
            b
        };
        let btn_h1 = mk_fmt("<b>H1</b>");
        let btn_h2 = mk_fmt("<b>H2</b>");
        let btn_h3 = mk_fmt("<b>H3</b>");
        let btn_para = mk_fmt("P");
        let btn_bold = mk_fmt("<b>B</b>");
        let btn_italic = mk_fmt("<i>I</i>");
        let btn_strike = mk_fmt("<s>S</s>");
        let btn_code = mk_fmt("<tt>&lt;/&gt;</tt>");
        let btn_bullet = mk_fmt("•");
        let btn_numbered = mk_fmt("1.");
        let btn_task = mk_fmt("☑");
        let btn_quote = mk_fmt("”");
        let btn_codeblock = mk_fmt("<tt>{ }</tt>");
        let btn_table = mk_fmt("⊞");
        let btn_link = mk_fmt("🔗");
        let btn_image = mk_fmt("🖼");
        let btn_hr = mk_fmt("—");

        for w in [&btn_h1, &btn_h2, &btn_h3, &btn_para] {
            fmt_box.pack_start(w, false, false, 0);
        }
        fmt_box.pack_start(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            3,
        );
        for w in [&btn_bold, &btn_italic, &btn_strike, &btn_code] {
            fmt_box.pack_start(w, false, false, 0);
        }
        fmt_box.pack_start(
            &gtk::Separator::new(gtk::Orientation::Vertical),
            false,
            false,
            3,
        );
        for w in [
            &btn_bullet,
            &btn_numbered,
            &btn_task,
            &btn_quote,
            &btn_codeblock,
            &btn_table,
            &btn_link,
            &btn_image,
            &btn_hr,
        ] {
            fmt_box.pack_start(w, false, false, 0);
        }
        toolbar.pack_start(&fmt_box, false, false, 0);

        let stats_lbl = gtk::Label::new(None);
        add_class(&stats_lbl, "glc-muted");
        add_class(&stats_lbl, "glc-small");
        toolbar.pack_end(&stats_lbl, false, false, 4);

        let live_controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let btn_swap = mk_fmt("⇄");
        let btn_sync_scroll = gtk::ToggleButton::with_label(&l10n.t("md-sync-scroll"));
        btn_sync_scroll.set_active(true);
        btn_sync_scroll.set_can_focus(false);
        add_class(&btn_sync_scroll, "glc-find-toggle");
        live_controls.pack_start(&btn_swap, false, false, 0);
        live_controls.pack_start(&btn_sync_scroll, false, false, 0);
        toolbar.pack_end(&live_controls, false, false, 4);

        // ------------------------------------------------------------------
        // Main split paned: code_host (wraps GLCode editor) + rich_host (Preview / WYSIWYG)
        // ------------------------------------------------------------------
        let live_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        live_paned.set_vexpand(true);
        live_paned.set_wide_handle(true);

        let code_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        code_host.pack_start(editor_root, true, true, 0);

        let rich_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        rich_host.set_no_show_all(true);
        let rich_stack = gtk::Stack::new();
        rich_stack.set_transition_type(gtk::StackTransitionType::None);

        // Preview pane
        let preview_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        preview_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        preview_scroll.set_vexpand(true);
        add_class(&preview_scroll, "glc-md-preview-scroll");

        let preview_outer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        add_class(&preview_outer, "glc-md-preview-body");
        let preview_content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        preview_content.set_margin_start(32);
        preview_content.set_margin_end(32);
        preview_content.set_margin_top(22);
        preview_content.set_margin_bottom(48);
        preview_content.set_hexpand(true);
        preview_outer.pack_start(&preview_content, true, true, 0);
        preview_scroll.add(&preview_outer);

        // WYSIWYG rich-text editor pane
        let wysiwyg_buf = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
        ensure_wysiwyg_tags(&wysiwyg_buf, theme);

        let wysiwyg_view = gtk::TextView::with_buffer(&wysiwyg_buf);
        wysiwyg_view.set_wrap_mode(gtk::WrapMode::WordChar);
        wysiwyg_view.set_left_margin(32);
        wysiwyg_view.set_right_margin(32);
        wysiwyg_view.set_top_margin(22);
        wysiwyg_view.set_bottom_margin(64);
        wysiwyg_view.set_pixels_below_lines(4);
        wysiwyg_view.set_pixels_inside_wrap(3);
        add_class(&wysiwyg_view, "glc-md-wysiwyg");

        let wysiwyg_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        wysiwyg_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        wysiwyg_scroll.set_vexpand(true);
        add_class(&wysiwyg_scroll, "glc-md-preview-scroll");
        wysiwyg_scroll.add(&wysiwyg_view);

        rich_stack.add_named(&preview_scroll, "preview");
        rich_stack.add_named(&wysiwyg_scroll, "wysiwyg");
        rich_host.pack_start(&rich_stack, true, true, 0);

        live_paned.pack1(&code_host, true, false);
        live_paned.pack2(&rich_host, true, false);

        root.pack_start(&toolbar, false, false, 0);
        root.pack_start(&live_paned, true, true, 0);

        Self {
            root,
            toolbar,
            fmt_box,
            live_controls,
            btn_wysiwyg,
            btn_live,
            btn_preview,
            btn_source,
            btn_h1,
            btn_h2,
            btn_h3,
            btn_para,
            btn_bold,
            btn_italic,
            btn_strike,
            btn_code,
            btn_bullet,
            btn_numbered,
            btn_task,
            btn_quote,
            btn_codeblock,
            btn_table,
            btn_link,
            btn_image,
            btn_hr,
            btn_swap,
            btn_sync_scroll,
            stats_lbl,
            live_paned,
            code_host,
            rich_host,
            rich_stack,
            preview_scroll,
            preview_content,
            wysiwyg_view,
            wysiwyg_buf,
            syncing_wysiwyg: Cell::new(false),
            wysiwyg_dirty_pending: Cell::new(false),
            wysiwyg_lossless: Cell::new(true),
            wysiwyg_sync_gen: Cell::new(0),
            preview_gen: Cell::new(0),
            paned_initialized: Cell::new(false),
            swapped: Cell::new(false),
            pending_inline_style: Cell::new(0),
            last_rel_path: RefCell::new(String::new()),
            last_preview_sig: RefCell::new((String::new(), 0, String::new(), String::new())),
            last_wysiwyg_sig: RefCell::new((String::new(), 0)),
            last_theme_id: RefCell::new(theme.id.clone()),
            undo_stack: RefCell::new(Vec::new()),
            redo_stack: RefCell::new(Vec::new()),
        }
    }

    /// Connects all toolbar buttons, WYSIWYG live sync, auto-shortcuts, and scroll sync.
    pub fn wire(app: &Rc<App>) {
        let mv = &app.markdown;

        // Mode switcher buttons
        for (btn, mode) in [
            (&mv.btn_wysiwyg, MarkdownViewMode::Wysiwyg),
            (&mv.btn_live, MarkdownViewMode::LiveSplit),
            (&mv.btn_preview, MarkdownViewMode::Preview),
            (&mv.btn_source, MarkdownViewMode::Source),
        ] {
            let app = Rc::clone(app);
            btn.connect_clicked(move |_| {
                app.set_markdown_mode(mode);
            });
        }

        // Swap sides in Live Split mode
        {
            let app = Rc::clone(app);
            mv.btn_swap.connect_clicked(move |_| {
                app.markdown.toggle_swap_sides();
            });
        }

        // Formatting buttons (route cleanly to WYSIWYG or Source code editor)
        let fmt_buttons: &[(&gtk::Button, MdFormatAction)] = &[
            (&mv.btn_h1, MdFormatAction::Heading(1)),
            (&mv.btn_h2, MdFormatAction::Heading(2)),
            (&mv.btn_h3, MdFormatAction::Heading(3)),
            (&mv.btn_para, MdFormatAction::Paragraph),
            (&mv.btn_bold, MdFormatAction::Bold),
            (&mv.btn_italic, MdFormatAction::Italic),
            (&mv.btn_strike, MdFormatAction::Strikethrough),
            (&mv.btn_code, MdFormatAction::InlineCode),
            (&mv.btn_bullet, MdFormatAction::BulletList),
            (&mv.btn_numbered, MdFormatAction::NumberedList),
            (&mv.btn_task, MdFormatAction::TaskList),
            (&mv.btn_quote, MdFormatAction::Blockquote),
            (&mv.btn_codeblock, MdFormatAction::CodeBlock),
            (&mv.btn_table, MdFormatAction::Table),
            (&mv.btn_link, MdFormatAction::Link),
            (&mv.btn_image, MdFormatAction::Image),
            (&mv.btn_hr, MdFormatAction::HorizontalRule),
        ];
        for &(btn, action) in fmt_buttons {
            let app = Rc::clone(app);
            btn.connect_clicked(move |_| {
                app.markdown.apply_format_action(&app, action);
            });
        }

        // Scroll sync from Code Editor -> Live Preview
        {
            let app_c = Rc::clone(app);
            app.editor.adj.connect_value_changed(move |adj| {
                let mv = &app_c.markdown;
                if !mv.btn_sync_scroll.is_active() {
                    return;
                }
                let is_live = {
                    let wb = app_c.state.borrow();
                    wb.active_markdown_studio_enabled()
                        && wb.markdown_view_mode == MarkdownViewMode::LiveSplit
                };
                if !is_live {
                    return;
                }
                let max_src = (adj.upper() - adj.page_size()).max(1.0);
                let frac = (adj.value() / max_src).clamp(0.0, 1.0);
                let padj = mv.preview_scroll.vadjustment();
                let max_dst = (padj.upper() - padj.page_size()).max(0.0);
                padj.set_value(frac * max_dst);
            });
        }

        // WYSIWYG text change -> debounced clean Markdown sync to OpenTab.doc
        {
            let app = Rc::clone(app);
            mv.wysiwyg_buf.connect_changed(move |_| {
                let mv = &app.markdown;
                if mv.syncing_wysiwyg.get() {
                    return;
                }
                mv.wysiwyg_dirty_pending.set(true);
                let gen = mv.wysiwyg_sync_gen.get().wrapping_add(1);
                mv.wysiwyg_sync_gen.set(gen);
                let app_c = Rc::clone(&app);
                glib::timeout_add_local_once(Duration::from_millis(45), move || {
                    if app_c.markdown.wysiwyg_sync_gen.get() == gen {
                        app_c.markdown.flush_wysiwyg_to_doc(&app_c);
                    }
                });
            });
        }

        // WYSIWYG pending typing styles applied to newly inserted plain text
        {
            let app = Rc::clone(app);
            mv.wysiwyg_buf.connect_insert_text(move |buf, iter, text| {
                let mv = &app.markdown;
                if mv.syncing_wysiwyg.get() || text.is_empty() {
                    return;
                }
                // Apply pending inline typing tags after insertion completes
                let style = mv.pending_inline_style.get();
                if style != 0 && !text.contains('\n') {
                    let start_off = iter.offset();
                    let char_len = text.chars().count() as i32;
                    let buf_c = buf.clone();
                    let app_c = Rc::clone(&app);
                    glib::idle_add_local_once(move || {
                        if app_c.markdown.syncing_wysiwyg.get() {
                            return;
                        }
                        let a = buf_c.iter_at_offset(start_off);
                        let b = buf_c.iter_at_offset(start_off + char_len);
                        if (style & STYLE_BOLD) != 0 {
                            buf_c.apply_tag_by_name("bold", &a, &b);
                        }
                        if (style & STYLE_ITALIC) != 0 {
                            buf_c.apply_tag_by_name("italic", &a, &b);
                        }
                        if (style & STYLE_STRIKE) != 0 {
                            buf_c.apply_tag_by_name("strike", &a, &b);
                        }
                        if (style & STYLE_CODE) != 0 {
                            buf_c.apply_tag_by_name("code", &a, &b);
                        }
                    });
                }
            });
        }

        // WYSIWYG cursor move -> update active formatting toolbar highlights
        {
            let app = Rc::clone(app);
            mv.wysiwyg_buf.connect_mark_set(move |_, iter, mark| {
                if mark.name().as_deref() == Some("insert") {
                    app.markdown.update_format_button_states(iter);
                }
            });
        }

        // WYSIWYG smart Enter / Backspace / Space Markdown auto-triggers
        {
            let app = Rc::clone(app);
            mv.wysiwyg_view
                .connect_key_press_event(move |_, ev| app.markdown.on_wysiwyg_key_press(&app, ev));
        }

        // WYSIWYG direct click on `☐` / `☑` task checkboxes (and Ctrl+Click on links!)
        {
            let app = Rc::clone(app);
            mv.wysiwyg_view.connect_button_release_event(move |tv, ev| {
                if ev.button() != 1 {
                    return glib::Propagation::Proceed;
                }
                let (wx, wy) = ev.position();
                let (bx, by) =
                    tv.window_to_buffer_coords(gtk::TextWindowType::Widget, wx as i32, wy as i32);
                let Some(iter) = tv.iter_at_location(bx, by) else {
                    return glib::Propagation::Proceed;
                };
                // 1. Click on ☐ or ☑ toggles task checkbox directly!
                if let Some(ch) = iter.char() {
                    if ch == '☐' || ch == '☑' {
                        let app_c = Rc::clone(&app);
                        let off = iter.offset();
                        glib::idle_add_local_once(move || {
                            app_c.markdown.toggle_wysiwyg_checkbox_at(&app_c, off);
                        });
                        return glib::Propagation::Stop;
                    }
                }
                // 2. Ctrl+Click on a styled link opens the link / workspace file!
                if ev.state().contains(gdk::ModifierType::CONTROL_MASK) {
                    for tag in iter.tags() {
                        if let Some(name) = tag.name() {
                            if let Some(url) = name.as_str().strip_prefix(URL_TAG_PREFIX) {
                                let url_owned = url.to_string();
                                let app_c = Rc::clone(&app);
                                glib::idle_add_local_once(move || {
                                    open_markdown_link(&app_c, &url_owned);
                                });
                                return glib::Propagation::Stop;
                            }
                        }
                    }
                }
                glib::Propagation::Proceed
            });
        }
    }

    pub fn wysiwyg_has_focus(&self) -> bool {
        self.wysiwyg_view.is_visible() && self.wysiwyg_view.has_focus()
    }

    /// Handles formatting & undo/redo shortcuts when the WYSIWYG rich-text editor has focus.
    pub fn handle_wysiwyg_key(&self, app: &Rc<App>, ev: &gdk::EventKey) -> glib::Propagation {
        use gdk::keys::constants as key;
        let mods = ev.state();
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let alt = mods.contains(gdk::ModifierType::MOD1_MASK);
        if !ctrl || alt {
            return glib::Propagation::Proceed;
        }
        let sc = super::keymap_dialog::event_to_shortcut_string(ev);
        match sc.as_deref() {
            Some("Ctrl+B") => {
                self.apply_format_action(app, MdFormatAction::Bold);
                glib::Propagation::Stop
            }
            Some("Ctrl+I") => {
                self.apply_format_action(app, MdFormatAction::Italic);
                glib::Propagation::Stop
            }
            Some("Ctrl+Shift+X") => {
                self.apply_format_action(app, MdFormatAction::Strikethrough);
                glib::Propagation::Stop
            }
            Some("Ctrl+E") | Some("Ctrl+`") => {
                self.apply_format_action(app, MdFormatAction::InlineCode);
                glib::Propagation::Stop
            }
            Some("Ctrl+K") => {
                self.apply_format_action(app, MdFormatAction::Link);
                glib::Propagation::Stop
            }
            Some("Ctrl+1") => {
                self.apply_format_action(app, MdFormatAction::Heading(1));
                glib::Propagation::Stop
            }
            Some("Ctrl+2") => {
                self.apply_format_action(app, MdFormatAction::Heading(2));
                glib::Propagation::Stop
            }
            Some("Ctrl+3") => {
                self.apply_format_action(app, MdFormatAction::Heading(3));
                glib::Propagation::Stop
            }
            Some("Ctrl+4") => {
                self.apply_format_action(app, MdFormatAction::Heading(4));
                glib::Propagation::Stop
            }
            Some("Ctrl+0") => {
                self.apply_format_action(app, MdFormatAction::Paragraph);
                glib::Propagation::Stop
            }
            Some("Ctrl+Z") => {
                self.wysiwyg_undo(app);
                glib::Propagation::Stop
            }
            Some("Ctrl+Shift+Z") | Some("Ctrl+Y") => {
                self.wysiwyg_redo(app);
                glib::Propagation::Stop
            }
            _ => {
                let _ = (key::Return, shift);
                glib::Propagation::Proceed
            }
        }
    }

    /// Updates localized button labels and tooltips when UI language changes.
    pub fn apply_labels(&self, app: &Rc<App>) {
        let l10n = app.state.borrow().l10n.clone();
        self.btn_wysiwyg.set_label(&l10n.t("md-mode-wysiwyg"));
        self.btn_live.set_label(&l10n.t("md-mode-live"));
        self.btn_preview.set_label(&l10n.t("md-mode-preview"));
        self.btn_source.set_label(&l10n.t("md-mode-source"));

        self.btn_wysiwyg
            .set_tooltip_text(Some(&l10n.t("md-mode-wysiwyg-tip")));
        self.btn_live
            .set_tooltip_text(Some(&l10n.t("md-mode-live-tip")));
        self.btn_preview
            .set_tooltip_text(Some(&l10n.t("md-mode-preview-tip")));
        self.btn_source
            .set_tooltip_text(Some(&l10n.t("md-mode-source-tip")));

        self.btn_h1
            .set_tooltip_text(Some(&format!("{} 1 (Ctrl+1)", l10n.t("md-fmt-heading"))));
        self.btn_h2
            .set_tooltip_text(Some(&format!("{} 2 (Ctrl+2)", l10n.t("md-fmt-heading"))));
        self.btn_h3
            .set_tooltip_text(Some(&format!("{} 3 (Ctrl+3)", l10n.t("md-fmt-heading"))));
        self.btn_para
            .set_tooltip_text(Some(&format!("{} (Ctrl+0)", l10n.t("md-fmt-paragraph"))));
        self.btn_bold.set_tooltip_text(Some(&l10n.t("md-fmt-bold")));
        self.btn_italic
            .set_tooltip_text(Some(&l10n.t("md-fmt-italic")));
        self.btn_strike
            .set_tooltip_text(Some(&l10n.t("md-fmt-strike")));
        self.btn_code.set_tooltip_text(Some(&l10n.t("md-fmt-code")));
        self.btn_bullet
            .set_tooltip_text(Some(&l10n.t("md-fmt-bullet")));
        self.btn_numbered
            .set_tooltip_text(Some(&l10n.t("md-fmt-numbered")));
        self.btn_task.set_tooltip_text(Some(&l10n.t("md-fmt-task")));
        self.btn_quote
            .set_tooltip_text(Some(&l10n.t("md-fmt-quote")));
        self.btn_codeblock
            .set_tooltip_text(Some(&l10n.t("md-fmt-codeblock")));
        self.btn_table
            .set_tooltip_text(Some(&l10n.t("md-fmt-table")));
        self.btn_link.set_tooltip_text(Some(&l10n.t("md-fmt-link")));
        self.btn_image
            .set_tooltip_text(Some(&l10n.t("md-fmt-image")));
        self.btn_hr.set_tooltip_text(Some(&l10n.t("md-fmt-hr")));
        self.btn_swap
            .set_tooltip_text(Some(&l10n.t("md-swap-sides")));
        self.btn_sync_scroll.set_label(&l10n.t("md-sync-scroll"));
        self.btn_sync_scroll
            .set_tooltip_text(Some(&l10n.t("md-sync-scroll")));
    }

    /// Synchronously flushes any pending WYSIWYG rich-text edits back to `OpenTab.doc`.
    /// Call before Save, tab switching, or mode switching!
    pub fn flush_wysiwyg_to_doc(&self, app: &Rc<App>) {
        if !self.wysiwyg_dirty_pending.get() {
            return;
        }
        self.wysiwyg_dirty_pending.set(false);
        let is_wysiwyg_md = {
            let wb = app.state.borrow();
            wb.active_markdown_studio_enabled()
                && wb.markdown_view_mode == MarkdownViewMode::Wysiwyg
        };
        if !is_wysiwyg_md || !self.wysiwyg_lossless.get() {
            return;
        }
        let serialized = serialize_wysiwyg_to_markdown(&self.wysiwyg_buf);
        let (changed, rel_path, new_hash) = {
            let mut wb = app.state.borrow_mut();
            let changed = wb.replace_active_markdown_text("WYSIWYG Edit", serialized.clone());
            let rel = wb
                .active_tab()
                .map(|t| t.rel_path.clone())
                .unwrap_or_default();
            let hash = hash_text(&serialized);
            (changed, rel, hash)
        };
        *self.last_wysiwyg_sig.borrow_mut() = (rel_path, new_hash);
        if changed {
            self.update_stats_label(app, &serialized);
            app.refresh_tabs();
            app.refresh_status();
            app.schedule_structure_refresh();
            app.schedule_auto_save();
        }
    }

    /// Synchronizes visibility, mode styling, preview rendering, and WYSIWYG buffer
    /// with the active tab and `glcode.lang.markdown` plugin state.
    pub fn sync_view(&self, app: &Rc<App>) {
        let (studio_active, mode, rel_path, content, theme_id, locale_code) = {
            let wb = app.state.borrow();
            let active = wb.active_markdown_studio_enabled();
            let mode = wb.markdown_view_mode;
            let (rel, txt) = match wb.active_tab() {
                Some(t) if active => (t.rel_path.clone(), t.doc.buffer.to_string()),
                Some(t) => (t.rel_path.clone(), String::new()),
                None => (String::new(), String::new()),
            };
            (
                active,
                mode,
                rel,
                txt,
                wb.theme.id.clone(),
                wb.l10n.locale().code().to_string(),
            )
        };

        // Update WYSIWYG tag colors if the IDE theme changed
        if *self.last_theme_id.borrow() != theme_id {
            *self.last_theme_id.borrow_mut() = theme_id.clone();
            let theme = app.state.borrow().theme.clone();
            ensure_wysiwyg_tags(&self.wysiwyg_buf, &theme);
        }

        // Flush pending edits if switching away from a previous markdown tab
        if *self.last_rel_path.borrow() != rel_path {
            self.wysiwyg_dirty_pending.set(false);
            self.undo_stack.borrow_mut().clear();
            self.redo_stack.borrow_mut().clear();
            *self.last_rel_path.borrow_mut() = rel_path.clone();
        }

        if !studio_active {
            self.toolbar.hide();
            self.rich_host.hide();
            self.code_host.show();
            return;
        }

        // Show Markdown Studio toolbar & highlight active mode button
        show_widget_tree(&self.toolbar);
        set_class(
            &self.btn_wysiwyg,
            "glc-active",
            mode == MarkdownViewMode::Wysiwyg,
        );
        set_class(
            &self.btn_live,
            "glc-active",
            mode == MarkdownViewMode::LiveSplit,
        );
        set_class(
            &self.btn_preview,
            "glc-active",
            mode == MarkdownViewMode::Preview,
        );
        set_class(
            &self.btn_source,
            "glc-active",
            mode == MarkdownViewMode::Source,
        );

        self.fmt_box.set_visible(mode != MarkdownViewMode::Preview);
        self.live_controls
            .set_visible(mode == MarkdownViewMode::LiveSplit);
        self.update_stats_label(app, &content);

        let content_hash = hash_text(&content);

        match mode {
            MarkdownViewMode::Source => {
                self.code_host.show();
                self.rich_host.hide();
            }
            MarkdownViewMode::LiveSplit => {
                self.code_host.show();
                show_widget_tree(&self.rich_host);
                self.rich_stack.set_visible_child_name("preview");
                if !self.paned_initialized.get() {
                    let alloc_w = self.live_paned.allocated_width();
                    if alloc_w > 300 {
                        self.live_paned.set_position(alloc_w / 2);
                        self.paned_initialized.set(true);
                    } else {
                        let paned_c = self.live_paned.clone();
                        let app_c = Rc::clone(app);
                        glib::idle_add_local_once(move || {
                            if !app_c.markdown.paned_initialized.get() {
                                let w = paned_c.allocated_width();
                                paned_c.set_position(if w > 300 { w / 2 } else { 520 });
                                app_c.markdown.paned_initialized.set(true);
                            }
                        });
                    }
                }
                self.schedule_preview_render(
                    app,
                    rel_path,
                    content,
                    content_hash,
                    theme_id,
                    locale_code,
                );
            }
            MarkdownViewMode::Preview => {
                self.code_host.hide();
                show_widget_tree(&self.rich_host);
                self.rich_stack.set_visible_child_name("preview");
                self.render_preview_now(
                    app,
                    &rel_path,
                    &content,
                    content_hash,
                    &theme_id,
                    &locale_code,
                );
            }
            MarkdownViewMode::Wysiwyg => {
                self.code_host.hide();
                show_widget_tree(&self.rich_host);
                self.rich_stack.set_visible_child_name("wysiwyg");
                let needs_load =
                    *self.last_wysiwyg_sig.borrow() != (rel_path.clone(), content_hash);
                if needs_load && !self.wysiwyg_dirty_pending.get() {
                    self.load_into_wysiwyg(&rel_path, &content, content_hash);
                    if !self.wysiwyg_lossless.get() {
                        let msg = app.t("md-wysiwyg-lossy");
                        app.state.borrow_mut().status_message = msg;
                        app.refresh_status();
                    }
                }
            }
        }
    }

    pub fn focus_active_editor(&self, mode: MarkdownViewMode) {
        if mode == MarkdownViewMode::Wysiwyg {
            self.wysiwyg_view.grab_focus();
        }
    }

    fn toggle_swap_sides(&self) {
        let next = !self.swapped.get();
        self.swapped.set(next);
        let pos = self.live_paned.position();
        self.live_paned.remove(&self.code_host);
        self.live_paned.remove(&self.rich_host);
        if next {
            self.live_paned.pack1(&self.rich_host, true, false);
            self.live_paned.pack2(&self.code_host, true, false);
        } else {
            self.live_paned.pack1(&self.code_host, true, false);
            self.live_paned.pack2(&self.rich_host, true, false);
        }
        if pos > 80 {
            self.live_paned.set_position(pos);
        }
        self.code_host.show();
        show_widget_tree(&self.rich_host);
    }

    fn update_stats_label(&self, app: &Rc<App>, content: &str) {
        let st = markdown_stats(content);
        let l10n = app.state.borrow().l10n.clone();
        self.stats_lbl.set_text(&l10n.t_args(
            "md-stats",
            &[
                ("words", &st.words.to_string()),
                ("min", &st.reading_minutes.to_string()),
            ],
        ));
    }

    fn schedule_preview_render(
        &self,
        app: &Rc<App>,
        rel_path: String,
        content: String,
        content_hash: u64,
        theme_id: String,
        locale_code: String,
    ) {
        let sig = (
            rel_path.clone(),
            content_hash,
            theme_id.clone(),
            locale_code.clone(),
        );
        if *self.last_preview_sig.borrow() == sig {
            return;
        }
        // Immediate render when switching files/themes/locales; 55ms debounce while typing
        let same_file = self.last_preview_sig.borrow().0 == rel_path
            && self.last_preview_sig.borrow().2 == theme_id
            && self.last_preview_sig.borrow().3 == locale_code;
        if !same_file {
            self.render_preview_now(
                app,
                &rel_path,
                &content,
                content_hash,
                &theme_id,
                &locale_code,
            );
            return;
        }
        let gen = self.preview_gen.get().wrapping_add(1);
        self.preview_gen.set(gen);
        let app_c = Rc::clone(app);
        glib::timeout_add_local_once(Duration::from_millis(55), move || {
            if app_c.markdown.preview_gen.get() == gen {
                app_c.markdown.render_preview_now(
                    &app_c,
                    &rel_path,
                    &content,
                    content_hash,
                    &theme_id,
                    &locale_code,
                );
            }
        });
    }

    fn render_preview_now(
        &self,
        app: &Rc<App>,
        rel_path: &str,
        content: &str,
        content_hash: u64,
        theme_id: &str,
        locale_code: &str,
    ) {
        let sig = (
            rel_path.to_string(),
            content_hash,
            theme_id.to_string(),
            locale_code.to_string(),
        );
        if *self.last_preview_sig.borrow() == sig {
            return;
        }
        *self.last_preview_sig.borrow_mut() = sig;

        let vpos = self.preview_scroll.vadjustment().value();
        for child in self.preview_content.children() {
            self.preview_content.remove(&child);
        }

        let (theme, l10n, workspace_root) = {
            let wb = app.state.borrow();
            (wb.theme.clone(), wb.l10n.clone(), wb.workspace_root.clone())
        };
        let doc_dir = workspace_root
            .join(rel_path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| workspace_root.clone());

        let doc = parse_markdown(content);
        if doc.blocks.is_empty() {
            let empty = gtk::Label::new(Some(&l10n.t("md-empty-preview")));
            add_class(&empty, "glc-muted");
            empty.set_margin_top(48);
            empty.set_line_wrap(true);
            self.preview_content.pack_start(&empty, false, false, 0);
        } else {
            let ctx = PreviewCtx {
                app,
                theme: &theme,
                l10n: &l10n,
                workspace_root: &workspace_root,
                doc_dir: &doc_dir,
                scale: self.preview_content.scale_factor(),
                edits_document: true,
            };
            for block in &doc.blocks {
                let w = build_preview_block(block, &ctx);
                self.preview_content.pack_start(&w, false, false, 0);
            }
        }
        self.preview_content.show_all();

        // Preserve scroll position smoothly after rebuild
        let scroll = self.preview_scroll.clone();
        glib::idle_add_local_once(move || {
            let adj = scroll.vadjustment();
            let max_v = (adj.upper() - adj.page_size()).max(0.0);
            adj.set_value(vpos.min(max_v));
        });
    }

    // ------------------------------------------------------------------
    // WYSIWYG Load / Undo / Redo / Formatting
    // ------------------------------------------------------------------

    fn load_into_wysiwyg(&self, rel_path: &str, content: &str, content_hash: u64) {
        self.syncing_wysiwyg.set(true);
        self.pending_inline_style.set(0);
        let doc = parse_markdown(content);
        load_markdown_into_buffer(&self.wysiwyg_buf, &doc);
        // Every edit re-serializes the whole buffer. If the untouched document already changes
        // on a round trip, editing would silently rewrite front matter, HTML, footnotes, escapes
        // etc., so the visual editor stays read-only for it.
        let lossless =
            markdown_round_trip_eq(content, &serialize_wysiwyg_to_markdown(&self.wysiwyg_buf));
        self.wysiwyg_lossless.set(lossless);
        self.wysiwyg_view.set_editable(lossless);
        self.wysiwyg_view.set_cursor_visible(lossless);
        let start = self.wysiwyg_buf.start_iter();
        self.wysiwyg_buf.place_cursor(&start);
        *self.last_wysiwyg_sig.borrow_mut() = (rel_path.to_string(), content_hash);
        self.syncing_wysiwyg.set(false);
        self.update_format_button_states(&start);
    }

    fn push_wysiwyg_undo_snapshot(&self) {
        let md = serialize_wysiwyg_to_markdown(&self.wysiwyg_buf);
        let cursor_off = insert_iter(&self.wysiwyg_buf).offset();
        let mut stack = self.undo_stack.borrow_mut();
        if stack.last().is_some_and(|(prev, _)| prev == &md) {
            return;
        }
        stack.push((md, cursor_off));
        if stack.len() > 100 {
            stack.remove(0);
        }
        self.redo_stack.borrow_mut().clear();
    }

    fn wysiwyg_undo(&self, app: &Rc<App>) {
        let Some((prev_md, prev_off)) = self.undo_stack.borrow_mut().pop() else {
            return;
        };
        let cur_md = serialize_wysiwyg_to_markdown(&self.wysiwyg_buf);
        let cur_off = insert_iter(&self.wysiwyg_buf).offset();
        self.redo_stack.borrow_mut().push((cur_md, cur_off));
        self.restore_wysiwyg_snapshot(app, &prev_md, prev_off);
    }

    fn wysiwyg_redo(&self, app: &Rc<App>) {
        let Some((next_md, next_off)) = self.redo_stack.borrow_mut().pop() else {
            return;
        };
        let cur_md = serialize_wysiwyg_to_markdown(&self.wysiwyg_buf);
        let cur_off = insert_iter(&self.wysiwyg_buf).offset();
        self.undo_stack.borrow_mut().push((cur_md, cur_off));
        self.restore_wysiwyg_snapshot(app, &next_md, next_off);
    }

    fn restore_wysiwyg_snapshot(&self, app: &Rc<App>, md: &str, cursor_off: i32) {
        self.syncing_wysiwyg.set(true);
        let doc = parse_markdown(md);
        load_markdown_into_buffer(&self.wysiwyg_buf, &doc);
        let max_off = self.wysiwyg_buf.char_count();
        let iter = self
            .wysiwyg_buf
            .iter_at_offset(cursor_off.clamp(0, max_off));
        self.wysiwyg_buf.place_cursor(&iter);
        self.syncing_wysiwyg.set(false);
        self.wysiwyg_dirty_pending.set(true);
        self.flush_wysiwyg_to_doc(app);
        self.update_format_button_states(&iter);
    }

    fn update_format_button_states(&self, iter: &gtk::TextIter) {
        let has = |name: &str| {
            self.wysiwyg_buf
                .tag_table()
                .and_then(|tt| tt.lookup(name))
                .is_some_and(|tag| iter.has_tag(&tag) || iter.ends_tag(Some(&tag)))
        };
        let pend = self.pending_inline_style.get();
        set_class(&self.btn_h1, "glc-active", has("h1"));
        set_class(&self.btn_h2, "glc-active", has("h2"));
        set_class(&self.btn_h3, "glc-active", has("h3"));
        set_class(
            &self.btn_bold,
            "glc-active",
            has("bold") || (pend & STYLE_BOLD) != 0,
        );
        set_class(
            &self.btn_italic,
            "glc-active",
            has("italic") || (pend & STYLE_ITALIC) != 0,
        );
        set_class(
            &self.btn_strike,
            "glc-active",
            has("strike") || (pend & STYLE_STRIKE) != 0,
        );
        set_class(
            &self.btn_code,
            "glc-active",
            has("code") || (pend & STYLE_CODE) != 0,
        );
        set_class(&self.btn_bullet, "glc-active", has("list-bullet"));
        set_class(&self.btn_numbered, "glc-active", has("list-ordered"));
        set_class(&self.btn_task, "glc-active", has("list-task"));
        set_class(&self.btn_quote, "glc-active", has("blockquote"));
        set_class(&self.btn_codeblock, "glc-active", has("codeblock"));
    }

    fn toggle_wysiwyg_checkbox_at(&self, app: &Rc<App>, offset: i32) {
        self.push_wysiwyg_undo_snapshot();
        let mut a = self.wysiwyg_buf.iter_at_offset(offset);
        let mut b = self.wysiwyg_buf.iter_at_offset(offset + 1);
        let next = match a.char() {
            Some('☐') => "☑",
            Some('☑') => "☐",
            _ => return,
        };
        self.syncing_wysiwyg.set(true);
        let tags = a.tags();
        self.wysiwyg_buf.delete(&mut a, &mut b);
        self.wysiwyg_buf.insert(&mut a, next);
        let s = self.wysiwyg_buf.iter_at_offset(offset);
        let e = self.wysiwyg_buf.iter_at_offset(offset + 1);
        for t in tags {
            self.wysiwyg_buf.apply_tag(&t, &s, &e);
        }
        self.syncing_wysiwyg.set(false);
        self.wysiwyg_dirty_pending.set(true);
        self.flush_wysiwyg_to_doc(app);
    }

    /// Applies a formatting button in whichever editor mode is currently active (WYSIWYG or Code/Live).
    fn apply_format_action(&self, app: &Rc<App>, action: MdFormatAction) {
        let mode = app.state.borrow().markdown_view_mode;
        match mode {
            MarkdownViewMode::Source | MarkdownViewMode::LiveSplit => {
                if app.state.borrow_mut().apply_active_markdown_format(action) {
                    app.after_edit();
                    app.editor.canvas.grab_focus();
                }
            }
            MarkdownViewMode::Wysiwyg => {
                self.apply_wysiwyg_format(app, action);
                self.wysiwyg_view.grab_focus();
            }
            MarkdownViewMode::Preview => {}
        }
    }

    fn apply_wysiwyg_format(&self, app: &Rc<App>, action: MdFormatAction) {
        self.push_wysiwyg_undo_snapshot();
        let buf = &self.wysiwyg_buf;

        match action {
            MdFormatAction::Bold => self.toggle_inline_tag(app, "bold", STYLE_BOLD),
            MdFormatAction::Italic => self.toggle_inline_tag(app, "italic", STYLE_ITALIC),
            MdFormatAction::Strikethrough => self.toggle_inline_tag(app, "strike", STYLE_STRIKE),
            MdFormatAction::InlineCode => self.toggle_inline_tag(app, "code", STYLE_CODE),
            MdFormatAction::Heading(lvl) => {
                let tag_name = format!("h{}", lvl.clamp(1, 6));
                self.toggle_line_block_tag(app, &tag_name);
            }
            MdFormatAction::Paragraph => {
                self.clear_current_line_block_tags(app);
            }
            MdFormatAction::BulletList => {
                self.toggle_line_list_prefix(app, "list-bullet", "• ");
            }
            MdFormatAction::NumberedList => {
                self.toggle_line_list_prefix(app, "list-ordered", "1. ");
            }
            MdFormatAction::TaskList => {
                self.toggle_line_list_prefix(app, "list-task", "☐ ");
            }
            MdFormatAction::Blockquote => {
                self.toggle_line_block_tag(app, "blockquote");
            }
            MdFormatAction::CodeBlock => {
                let (sel_a, sel_b) = buf.selection_bounds().unwrap_or_else(|| {
                    let it = insert_iter(buf);
                    (it, it)
                });
                let code_text = if sel_a.offset() != sel_b.offset() {
                    buf.text(&sel_a, &sel_b, false)
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                } else {
                    "code".to_string()
                };
                self.syncing_wysiwyg.set(true);
                let mut a = sel_a;
                let mut b = sel_b;
                buf.delete(&mut a, &mut b);
                if a.line_offset() > 0 {
                    buf.insert(&mut a, "\n");
                }
                let hdr_start = a.offset();
                buf.insert(&mut a, "▸ code\n");
                let hdr_end = a.offset() - 1;
                buf.apply_tag_by_name(
                    "codeblock-lang",
                    &buf.iter_at_offset(hdr_start),
                    &buf.iter_at_offset(hdr_end),
                );
                let code_start = a.offset();
                buf.insert(&mut a, &code_text);
                let code_end = a.offset();
                buf.apply_tag_by_name(
                    "codeblock",
                    &buf.iter_at_offset(code_start),
                    &buf.iter_at_offset(code_end),
                );
                buf.insert(&mut a, "\n");
                buf.select_range(
                    &buf.iter_at_offset(code_start),
                    &buf.iter_at_offset(code_end),
                );
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
            }
            MdFormatAction::Table => {
                let mut cur = insert_iter(buf);
                self.syncing_wysiwyg.set(true);
                if cur.line_offset() > 0 {
                    buf.insert(&mut cur, "\n");
                }
                let h_start = cur.offset();
                buf.insert(&mut cur, "| Column 1 | Column 2 | Column 3 |\n");
                let h_end = cur.offset() - 1;
                buf.apply_tag_by_name(
                    "table-header",
                    &buf.iter_at_offset(h_start),
                    &buf.iter_at_offset(h_end),
                );
                let r_start = cur.offset();
                buf.insert(&mut cur, "| Cell 1   | Cell 2   | Cell 3   |\n");
                let r_end = cur.offset() - 1;
                buf.apply_tag_by_name(
                    "table-row",
                    &buf.iter_at_offset(r_start),
                    &buf.iter_at_offset(r_end),
                );
                buf.select_range(
                    &buf.iter_at_offset(h_start + 2),
                    &buf.iter_at_offset(h_start + 10),
                );
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
            }
            MdFormatAction::HorizontalRule => {
                let mut cur = insert_iter(buf);
                self.syncing_wysiwyg.set(true);
                if cur.line_offset() > 0 {
                    buf.insert(&mut cur, "\n");
                }
                let hr_s = cur.offset();
                buf.insert(&mut cur, &format!("{HR_VISUAL}\n\n"));
                let hr_e = hr_s + HR_VISUAL.chars().count() as i32;
                buf.apply_tag_by_name("hr", &buf.iter_at_offset(hr_s), &buf.iter_at_offset(hr_e));
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
            }
            MdFormatAction::Link => {
                let initial_text = buf
                    .selection_bounds()
                    .and_then(|(a, b)| buf.text(&a, &b, false).map(|s| s.to_string()))
                    .unwrap_or_default();
                let l10n = app.state.borrow().l10n.clone();
                if let Some((text, url)) = prompt_two_fields(
                    &app.window,
                    &l10n,
                    "md-link-title",
                    "md-link-text",
                    &initial_text,
                    "md-link-url",
                    "https://",
                ) {
                    let display = if text.trim().is_empty() {
                        url.clone()
                    } else {
                        text
                    };
                    self.syncing_wysiwyg.set(true);
                    let mut cur = if let Some((mut a, mut b)) = buf.selection_bounds() {
                        buf.delete(&mut a, &mut b);
                        a
                    } else {
                        insert_iter(buf)
                    };
                    let s_off = cur.offset();
                    buf.insert(&mut cur, &display);
                    let e_off = cur.offset();
                    let s = buf.iter_at_offset(s_off);
                    let e = buf.iter_at_offset(e_off);
                    buf.apply_tag_by_name("link", &s, &e);
                    let url_tag = get_or_create_meta_tag(buf, &format!("{URL_TAG_PREFIX}{url}"));
                    buf.apply_tag(&url_tag, &s, &e);
                    self.syncing_wysiwyg.set(false);
                    self.wysiwyg_dirty_pending.set(true);
                    self.flush_wysiwyg_to_doc(app);
                }
            }
            MdFormatAction::Image => {
                let initial_alt = buf
                    .selection_bounds()
                    .and_then(|(a, b)| buf.text(&a, &b, false).map(|s| s.to_string()))
                    .unwrap_or_default();
                let l10n = app.state.borrow().l10n.clone();
                if let Some((alt, url)) = prompt_two_fields(
                    &app.window,
                    &l10n,
                    "md-image-title",
                    "md-image-alt",
                    &initial_alt,
                    "md-image-url",
                    "image.png",
                ) {
                    let display = format!("🖼 {}", if alt.trim().is_empty() { &url } else { &alt });
                    self.syncing_wysiwyg.set(true);
                    let mut cur = if let Some((mut a, mut b)) = buf.selection_bounds() {
                        buf.delete(&mut a, &mut b);
                        a
                    } else {
                        insert_iter(buf)
                    };
                    let s_off = cur.offset();
                    buf.insert(&mut cur, &display);
                    let e_off = cur.offset();
                    let s = buf.iter_at_offset(s_off);
                    let e = buf.iter_at_offset(e_off);
                    buf.apply_tag_by_name("image", &s, &e);
                    let img_tag = get_or_create_meta_tag(buf, &format!("{IMG_TAG_PREFIX}{url}"));
                    buf.apply_tag(&img_tag, &s, &e);
                    self.syncing_wysiwyg.set(false);
                    self.wysiwyg_dirty_pending.set(true);
                    self.flush_wysiwyg_to_doc(app);
                }
            }
        }
        let cur = insert_iter(buf);
        self.update_format_button_states(&cur);
    }

    fn toggle_inline_tag(&self, app: &Rc<App>, tag_name: &str, style_bit: u8) {
        let buf = &self.wysiwyg_buf;
        if let Some((a, b)) = buf.selection_bounds() {
            if a.offset() != b.offset() {
                let Some(tag) = buf.tag_table().and_then(|tt| tt.lookup(tag_name)) else {
                    return;
                };
                self.syncing_wysiwyg.set(true);
                if a.has_tag(&tag) {
                    buf.remove_tag(&tag, &a, &b);
                } else {
                    buf.apply_tag(&tag, &a, &b);
                }
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
                return;
            }
        }
        // Empty selection -> toggle active pending typing style bit!
        let next = self.pending_inline_style.get() ^ style_bit;
        self.pending_inline_style.set(next);
    }

    fn toggle_line_block_tag(&self, app: &Rc<App>, tag_name: &str) {
        let buf = &self.wysiwyg_buf;
        let (ls, le) = current_line_range(buf);
        let already = buf
            .tag_table()
            .and_then(|tt| tt.lookup(tag_name))
            .is_some_and(|t| ls.has_tag(&t));
        self.syncing_wysiwyg.set(true);
        remove_all_block_tags(buf, &ls, &le);
        if !already {
            buf.apply_tag_by_name(tag_name, &ls, &le);
        }
        self.syncing_wysiwyg.set(false);
        self.wysiwyg_dirty_pending.set(true);
        self.flush_wysiwyg_to_doc(app);
    }

    fn clear_current_line_block_tags(&self, app: &Rc<App>) {
        let buf = &self.wysiwyg_buf;
        let (ls, le) = current_line_range(buf);
        let line_text = buf
            .text(&ls, &le, false)
            .map(|s| s.to_string())
            .unwrap_or_default();
        self.syncing_wysiwyg.set(true);
        remove_all_block_tags(buf, &ls, &le);
        if let Some(prefix_chars) = visual_list_prefix_len(&line_text) {
            let mut a = ls;
            let mut b = buf.iter_at_offset(ls.offset() + prefix_chars as i32);
            buf.delete(&mut a, &mut b);
        }
        self.syncing_wysiwyg.set(false);
        self.wysiwyg_dirty_pending.set(true);
        self.flush_wysiwyg_to_doc(app);
    }

    fn toggle_line_list_prefix(&self, app: &Rc<App>, list_tag: &str, prefix: &str) {
        let buf = &self.wysiwyg_buf;
        let (ls, le) = current_line_range(buf);
        let already = buf
            .tag_table()
            .and_then(|tt| tt.lookup(list_tag))
            .is_some_and(|t| ls.has_tag(&t));
        let line_text = buf
            .text(&ls, &le, false)
            .map(|s| s.to_string())
            .unwrap_or_default();
        let line_num = ls.line();

        self.syncing_wysiwyg.set(true);
        remove_all_block_tags(buf, &ls, &le);
        if let Some(p_len) = visual_list_prefix_len(&line_text) {
            let mut a = buf.iter_at_line(line_num);
            let mut b = buf.iter_at_offset(a.offset() + p_len as i32);
            buf.delete(&mut a, &mut b);
        }
        if !already {
            let mut ins = buf.iter_at_line(line_num);
            buf.insert(&mut ins, prefix);
            let (nls, nle) = line_range_at(buf, line_num);
            buf.apply_tag_by_name(list_tag, &nls, &nle);
        }
        self.syncing_wysiwyg.set(false);
        self.wysiwyg_dirty_pending.set(true);
        self.flush_wysiwyg_to_doc(app);
    }

    /// Handles Typora-style live Markdown triggers (Space, Enter, Backspace) in WYSIWYG.
    fn on_wysiwyg_key_press(&self, app: &Rc<App>, ev: &gdk::EventKey) -> glib::Propagation {
        use gdk::keys::constants as key;
        let kv = ev.keyval();
        let mods = ev.state();
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = mods.contains(gdk::ModifierType::MOD1_MASK);
        if ctrl || alt {
            return glib::Propagation::Proceed;
        }

        let buf = &self.wysiwyg_buf;
        let cur = insert_iter(buf);
        let line_num = cur.line();
        let (ls, le) = line_range_at(buf, line_num);
        let before_cursor = buf
            .text(&ls, &cur, false)
            .map(|s| s.to_string())
            .unwrap_or_default();
        let full_line = buf
            .text(&ls, &le, false)
            .map(|s| s.to_string())
            .unwrap_or_default();

        // 1. Space triggers live block conversions (`# `, `## `, `- `, `[] `, `1. `, `> `)
        if kv == key::space {
            let has_codeblock = has_tag_at(buf, &ls, "codeblock");
            if !has_codeblock {
                let trigger = match before_cursor.as_str() {
                    "#" => Some(("h1", "")),
                    "##" => Some(("h2", "")),
                    "###" => Some(("h3", "")),
                    "####" => Some(("h4", "")),
                    "#####" => Some(("h5", "")),
                    "######" => Some(("h6", "")),
                    "-" | "*" => Some(("list-bullet", "• ")),
                    "[]" | "[ ]" | "- []" | "- [ ]" => Some(("list-task", "☐ ")),
                    "[x]" | "- [x]" => Some(("list-task", "☑ ")),
                    "1." => Some(("list-ordered", "1. ")),
                    ">" => Some(("blockquote", "")),
                    _ => None,
                };
                if let Some((tag_name, replacement)) = trigger {
                    self.push_wysiwyg_undo_snapshot();
                    self.syncing_wysiwyg.set(true);
                    let mut a = ls;
                    let mut b = cur;
                    buf.delete(&mut a, &mut b);
                    if !replacement.is_empty() {
                        buf.insert(&mut a, replacement);
                    }
                    let (nls, nle) = line_range_at(buf, line_num);
                    remove_all_block_tags(buf, &nls, &nle);
                    buf.apply_tag_by_name(tag_name, &nls, &nle);
                    self.syncing_wysiwyg.set(false);
                    self.wysiwyg_dirty_pending.set(true);
                    self.flush_wysiwyg_to_doc(app);
                    self.update_format_button_states(&insert_iter(buf));
                    return glib::Propagation::Stop;
                }
            }
        }

        // 2. Enter: convert `---` / ```lang, exit heading to normal paragraph, continue/exit lists!
        if kv == key::Return || kv == key::KP_Enter {
            let trimmed = full_line.trim();
            // `---` + Enter -> visual HR
            if (trimmed == "---" || trimmed == "***") && !has_tag_at(buf, &ls, "codeblock") {
                self.push_wysiwyg_undo_snapshot();
                self.syncing_wysiwyg.set(true);
                let mut a = ls;
                let mut b = le;
                buf.delete(&mut a, &mut b);
                let hr_s = a.offset();
                buf.insert(&mut a, &format!("{HR_VISUAL}\n"));
                let hr_e = hr_s + HR_VISUAL.chars().count() as i32;
                buf.apply_tag_by_name("hr", &buf.iter_at_offset(hr_s), &buf.iter_at_offset(hr_e));
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
                return glib::Propagation::Stop;
            }
            // ```lang + Enter -> visual code block
            if let Some(rest) = trimmed.strip_prefix("```") {
                if !has_tag_at(buf, &ls, "codeblock") {
                    let lang = rest.trim().to_string();
                    self.push_wysiwyg_undo_snapshot();
                    self.syncing_wysiwyg.set(true);
                    let mut a = ls;
                    let mut b = le;
                    buf.delete(&mut a, &mut b);
                    let hdr_txt = if lang.is_empty() {
                        "▸ code".to_string()
                    } else {
                        format!("▸ {lang}")
                    };
                    let hs = a.offset();
                    buf.insert(&mut a, &format!("{hdr_txt}\n "));
                    let he = hs + hdr_txt.chars().count() as i32;
                    buf.apply_tag_by_name(
                        "codeblock-lang",
                        &buf.iter_at_offset(hs),
                        &buf.iter_at_offset(he),
                    );
                    if !lang.is_empty() {
                        let lt = get_or_create_meta_tag(buf, &format!("{LANG_TAG_PREFIX}{lang}"));
                        buf.apply_tag(&lt, &buf.iter_at_offset(hs), &buf.iter_at_offset(he));
                    }
                    let cs = he + 1;
                    let ce = cs + 1;
                    buf.apply_tag_by_name(
                        "codeblock",
                        &buf.iter_at_offset(cs),
                        &buf.iter_at_offset(ce),
                    );
                    buf.select_range(&buf.iter_at_offset(cs), &buf.iter_at_offset(ce));
                    self.syncing_wysiwyg.set(false);
                    self.wysiwyg_dirty_pending.set(true);
                    self.flush_wysiwyg_to_doc(app);
                    return glib::Propagation::Stop;
                }
            }
            // Heading: Enter starts a clean normal paragraph below
            if has_any_heading_tag(buf, &ls) {
                self.push_wysiwyg_undo_snapshot();
                self.syncing_wysiwyg.set(true);
                let mut ins = cur;
                buf.insert(&mut ins, "\n");
                let (nls, nle) = line_range_at(buf, line_num + 1);
                remove_all_block_tags(buf, &nls, &nle);
                self.pending_inline_style.set(0);
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
                return glib::Propagation::Stop;
            }
            // Code block: Enter on blank line exits block; otherwise stays inside code block
            if has_tag_at(buf, &ls, "codeblock") {
                self.push_wysiwyg_undo_snapshot();
                self.syncing_wysiwyg.set(true);
                if trimmed.is_empty() {
                    let mut a = ls;
                    let mut b = le;
                    buf.delete(&mut a, &mut b);
                    let (nls, nle) = line_range_at(buf, line_num);
                    remove_all_block_tags(buf, &nls, &nle);
                } else {
                    let pos = cur.offset();
                    let mut ins = cur;
                    buf.insert(&mut ins, "\n");
                    buf.apply_tag_by_name(
                        "codeblock",
                        &buf.iter_at_offset(pos),
                        &buf.iter_at_offset(pos + 1),
                    );
                }
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
                return glib::Propagation::Stop;
            }
            // Lists: continue next bullet/number/checkbox or exit on empty item
            let is_bullet = has_tag_at(buf, &ls, "list-bullet");
            let is_task = has_tag_at(buf, &ls, "list-task");
            let is_ordered = has_tag_at(buf, &ls, "list-ordered");
            if is_bullet || is_task || is_ordered {
                self.push_wysiwyg_undo_snapshot();
                let p_len = visual_list_prefix_len(&full_line).unwrap_or(0);
                let body_empty = full_line
                    .chars()
                    .skip(p_len)
                    .collect::<String>()
                    .trim()
                    .is_empty();
                self.syncing_wysiwyg.set(true);
                if body_empty {
                    let mut a = ls;
                    let mut b = le;
                    buf.delete(&mut a, &mut b);
                    let (nls, nle) = line_range_at(buf, line_num);
                    remove_all_block_tags(buf, &nls, &nle);
                } else {
                    let next_prefix = if is_task {
                        "☐ ".to_string()
                    } else if is_ordered {
                        let cur_n = full_line
                            .split('.')
                            .next()
                            .and_then(|s| s.trim().parse::<usize>().ok())
                            .unwrap_or(1);
                        format!("{}. ", cur_n + 1)
                    } else {
                        "• ".to_string()
                    };
                    let tag_name = if is_task {
                        "list-task"
                    } else if is_ordered {
                        "list-ordered"
                    } else {
                        "list-bullet"
                    };
                    let mut ins = cur;
                    buf.insert(&mut ins, &format!("\n{next_prefix}"));
                    let (nls, nle) = line_range_at(buf, line_num + 1);
                    remove_all_block_tags(buf, &nls, &nle);
                    buf.apply_tag_by_name(tag_name, &nls, &nle);
                }
                self.syncing_wysiwyg.set(false);
                self.wysiwyg_dirty_pending.set(true);
                self.flush_wysiwyg_to_doc(app);
                return glib::Propagation::Stop;
            }
        }

        // 3. Backspace at start of Heading/Quote/List converts cleanly to normal paragraph
        if kv == key::BackSpace && buf.selection_bounds().is_none() {
            if cur.line_offset() == 0
                && (has_any_heading_tag(buf, &ls) || has_tag_at(buf, &ls, "blockquote"))
            {
                self.clear_current_line_block_tags(app);
                return glib::Propagation::Stop;
            }
            if let Some(p_len) = visual_list_prefix_len(&full_line) {
                if cur.line_offset() as usize <= p_len
                    && (has_tag_at(buf, &ls, "list-bullet")
                        || has_tag_at(buf, &ls, "list-task")
                        || has_tag_at(buf, &ls, "list-ordered"))
                {
                    self.clear_current_line_block_tags(app);
                    return glib::Propagation::Stop;
                }
            }
        }

        // Snapshot before regular typing burst for clean Undo
        if !matches!(
            kv,
            key::Left
                | key::Right
                | key::Up
                | key::Down
                | key::Home
                | key::End
                | key::Page_Up
                | key::Page_Down
        ) && (self.undo_stack.borrow().is_empty()
            || matches!(kv, key::space | key::Return | key::BackSpace | key::Delete))
        {
            self.push_wysiwyg_undo_snapshot();
        }

        glib::Propagation::Proceed
    }
}

// ========================================================================================
// WYSIWYG TextTag Setup & Bidirectional Markdown <-> TextBuffer Engine
// ========================================================================================

fn ensure_wysiwyg_tags(buf: &gtk::TextBuffer, theme: &Theme) {
    let mono = super::style::theme_mono_family();
    let u = &theme.ui;
    let s = &theme.syntax;

    let upsert = |name: &str| -> gtk::TextTag {
        if let Some(existing) = buf.tag_table().and_then(|tt| tt.lookup(name)) {
            existing
        } else {
            let tag = gtk::TextTag::new(Some(name));
            if let Some(tt) = buf.tag_table() {
                tt.add(&tag);
            }
            tag
        }
    };

    for (name, scale, above, below) in [
        ("h1", 1.85, 16, 8),
        ("h2", 1.50, 14, 6),
        ("h3", 1.25, 10, 4),
        ("h4", 1.12, 8, 3),
        ("h5", 1.05, 6, 2),
        ("h6", 1.0, 4, 2),
    ] {
        let t = upsert(name);
        t.set_scale(scale);
        t.set_weight(pango::Weight::Bold.into_glib());
        t.set_pixels_above_lines(above);
        t.set_pixels_below_lines(below);
        t.set_foreground(Some(&u.text_primary));
    }

    let bold = upsert("bold");
    bold.set_weight(pango::Weight::Bold.into_glib());

    let italic = upsert("italic");
    italic.set_style(pango::Style::Italic);

    let strike = upsert("strike");
    strike.set_strikethrough(true);
    strike.set_foreground(Some(&u.text_muted));

    let code = upsert("code");
    code.set_family(Some(mono));
    code.set_foreground(Some(&s.string));
    code.set_background(Some(&u.panel_bg));
    code.set_scale(0.94);

    let link = upsert("link");
    link.set_foreground(Some(&u.accent));
    link.set_underline(pango::Underline::Single);

    let image = upsert("image");
    image.set_foreground(Some(&u.info));
    image.set_background(Some(&u.panel_bg));

    let bq = upsert("blockquote");
    bq.set_style(pango::Style::Italic);
    bq.set_foreground(Some(&u.text_muted));
    bq.set_left_margin(24);
    bq.set_paragraph_background(Some(&u.panel_bg));

    for (name, fg) in [
        ("alert-note", &u.info),
        ("alert-tip", &u.success),
        ("alert-important", &u.accent),
        ("alert-warning", &u.warning),
        ("alert-caution", &u.error),
    ] {
        let t = upsert(name);
        t.set_foreground(Some(fg));
        t.set_left_margin(24);
        t.set_paragraph_background(Some(&u.panel_bg));
    }

    let lb = upsert("list-bullet");
    lb.set_left_margin(20);
    lb.set_indent(-14);

    let lo = upsert("list-ordered");
    lo.set_left_margin(24);
    lo.set_indent(-18);

    let lt = upsert("list-task");
    lt.set_left_margin(22);
    lt.set_indent(-16);

    let cb = upsert("codeblock");
    cb.set_family(Some(mono));
    cb.set_scale(0.93);
    cb.set_foreground(Some(&u.text_primary));
    cb.set_paragraph_background(Some(&u.panel_bg));
    cb.set_left_margin(16);
    cb.set_right_margin(16);

    let cbl = upsert("codeblock-lang");
    cbl.set_family(Some(mono));
    cbl.set_scale(0.84);
    cbl.set_weight(pango::Weight::Bold.into_glib());
    cbl.set_foreground(Some(&u.accent));
    cbl.set_paragraph_background(Some(&u.window_bg));
    cbl.set_left_margin(16);
    cbl.set_right_margin(16);

    let th = upsert("table-header");
    th.set_family(Some(mono));
    th.set_weight(pango::Weight::Bold.into_glib());
    th.set_scale(0.92);
    th.set_paragraph_background(Some(&u.window_bg));

    let tr = upsert("table-row");
    tr.set_family(Some(mono));
    tr.set_scale(0.92);
    tr.set_paragraph_background(Some(&u.panel_bg));

    let hr = upsert("hr");
    hr.set_foreground(Some(&u.border));
    hr.set_justification(gtk::Justification::Center);
}

fn get_or_create_meta_tag(buf: &gtk::TextBuffer, name: &str) -> gtk::TextTag {
    if let Some(t) = buf.tag_table().and_then(|tt| tt.lookup(name)) {
        return t;
    }
    let tag = gtk::TextTag::new(Some(name));
    if let Some(tt) = buf.tag_table() {
        tt.add(&tag);
    }
    tag
}

fn load_markdown_into_buffer(buf: &gtk::TextBuffer, doc: &glcode_editor::MdDocument) {
    buf.set_text("");
    for (idx, block) in doc.blocks.iter().enumerate() {
        if idx > 0 {
            let mut end = buf.end_iter();
            buf.insert(&mut end, "\n\n");
        }
        insert_block_into_buffer(buf, block, None);
    }
}

fn insert_block_into_buffer(buf: &gtk::TextBuffer, block: &MdBlock, quote_tag: Option<&str>) {
    match block {
        MdBlock::Heading { level, inlines, .. } => {
            let start = buf.end_iter().offset();
            insert_inlines_into_buffer(buf, inlines, &[]);
            let end = buf.end_iter().offset();
            let tag = format!("h{}", (*level).clamp(1, 6));
            buf.apply_tag_by_name(&tag, &buf.iter_at_offset(start), &buf.iter_at_offset(end));
            if let Some(qt) = quote_tag {
                buf.apply_tag_by_name(qt, &buf.iter_at_offset(start), &buf.iter_at_offset(end));
            }
        }
        MdBlock::Paragraph { inlines, .. } => {
            let start = buf.end_iter().offset();
            insert_inlines_into_buffer(buf, inlines, &[]);
            let end = buf.end_iter().offset();
            if let Some(qt) = quote_tag {
                buf.apply_tag_by_name(qt, &buf.iter_at_offset(start), &buf.iter_at_offset(end));
            }
        }
        MdBlock::Blockquote { kind, blocks, .. } => {
            let qtag = match kind {
                QuoteKind::Normal => "blockquote",
                QuoteKind::Note => "alert-note",
                QuoteKind::Tip => "alert-tip",
                QuoteKind::Important => "alert-important",
                QuoteKind::Warning => "alert-warning",
                QuoteKind::Caution => "alert-caution",
            };
            for (bi, inner) in blocks.iter().enumerate() {
                if bi > 0 {
                    let mut end = buf.end_iter();
                    buf.insert(&mut end, "\n");
                }
                insert_block_into_buffer(buf, inner, Some(qtag));
            }
        }
        MdBlock::List { ordered, items, .. } => {
            for (ii, item) in items.iter().enumerate() {
                if ii > 0 {
                    let mut end = buf.end_iter();
                    buf.insert(&mut end, "\n");
                }
                let start = buf.end_iter().offset();
                let (tag_name, prefix) = wysiwyg_list_item_prefix(*ordered, ii, item);
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, &prefix);
                insert_inlines_into_buffer(buf, &item.inlines, &[]);
                let end = buf.end_iter().offset();
                let s = buf.iter_at_offset(start);
                let e = buf.iter_at_offset(end);
                buf.apply_tag_by_name(tag_name, &s, &e);
                if item.indent > 0 {
                    let itag =
                        get_or_create_meta_tag(buf, &format!("{INDENT_TAG_PREFIX}{}", item.indent));
                    itag.set_left_margin(20 + (item.indent as i32) * 18);
                    buf.apply_tag(&itag, &s, &e);
                }
                if let Some(qt) = quote_tag {
                    buf.apply_tag_by_name(qt, &s, &e);
                }
            }
        }
        MdBlock::CodeBlock { lang, code, .. } => {
            let hs = buf.end_iter().offset();
            let hdr = if lang.is_empty() {
                "▸ code".to_string()
            } else {
                format!("▸ {lang}")
            };
            let mut end_it = buf.end_iter();
            buf.insert(&mut end_it, &hdr);
            let he = buf.end_iter().offset();
            buf.apply_tag_by_name(
                "codeblock-lang",
                &buf.iter_at_offset(hs),
                &buf.iter_at_offset(he),
            );
            if !lang.is_empty() {
                let lt = get_or_create_meta_tag(buf, &format!("{LANG_TAG_PREFIX}{lang}"));
                buf.apply_tag(&lt, &buf.iter_at_offset(hs), &buf.iter_at_offset(he));
            }
            let mut end_it = buf.end_iter();
            buf.insert(&mut end_it, "\n");
            let cs = buf.end_iter().offset();
            let mut end_it = buf.end_iter();
            buf.insert(&mut end_it, code);
            let ce = buf.end_iter().offset();
            buf.apply_tag_by_name(
                "codeblock",
                &buf.iter_at_offset(cs),
                &buf.iter_at_offset(ce),
            );
        }
        MdBlock::Table {
            headers,
            alignments,
            rows,
            ..
        } => {
            let hs = buf.end_iter().offset();
            let header_line = format!(
                "| {} |",
                headers
                    .iter()
                    .map(|c| inlines_to_markdown(c))
                    .collect::<Vec<_>>()
                    .join(" | ")
            );
            let mut end_it = buf.end_iter();
            buf.insert(&mut end_it, &header_line);
            let he = buf.end_iter().offset();
            buf.apply_tag_by_name(
                "table-header",
                &buf.iter_at_offset(hs),
                &buf.iter_at_offset(he),
            );
            let align_sig = alignments
                .iter()
                .map(|a| match a {
                    TableAlign::Left => "l",
                    TableAlign::Center => "c",
                    TableAlign::Right => "r",
                })
                .collect::<Vec<_>>()
                .join(",");
            let atag = get_or_create_meta_tag(buf, &format!("{ALIGN_TAG_PREFIX}{align_sig}"));
            buf.apply_tag(&atag, &buf.iter_at_offset(hs), &buf.iter_at_offset(he));

            for row in rows {
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, "\n");
                let rs = buf.end_iter().offset();
                let line = format!(
                    "| {} |",
                    row.iter()
                        .map(|c| inlines_to_markdown(c))
                        .collect::<Vec<_>>()
                        .join(" | ")
                );
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, &line);
                let re = buf.end_iter().offset();
                buf.apply_tag_by_name(
                    "table-row",
                    &buf.iter_at_offset(rs),
                    &buf.iter_at_offset(re),
                );
            }
        }
        MdBlock::ThematicBreak { .. } => {
            let s = buf.end_iter().offset();
            let mut end_it = buf.end_iter();
            buf.insert(&mut end_it, HR_VISUAL);
            let e = buf.end_iter().offset();
            buf.apply_tag_by_name("hr", &buf.iter_at_offset(s), &buf.iter_at_offset(e));
        }
    }
}

fn insert_inlines_into_buffer(buf: &gtk::TextBuffer, inlines: &[MdInline], active_tags: &[&str]) {
    for span in inlines {
        match span {
            MdInline::Text(text) => {
                let s = buf.end_iter().offset();
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, text);
                let e = buf.end_iter().offset();
                for tag_name in active_tags {
                    buf.apply_tag_by_name(tag_name, &buf.iter_at_offset(s), &buf.iter_at_offset(e));
                }
            }
            MdInline::Bold(children) => {
                let mut next = active_tags.to_vec();
                next.push("bold");
                insert_inlines_into_buffer(buf, children, &next);
            }
            MdInline::Italic(children) => {
                let mut next = active_tags.to_vec();
                next.push("italic");
                insert_inlines_into_buffer(buf, children, &next);
            }
            MdInline::BoldItalic(children) => {
                let mut next = active_tags.to_vec();
                next.push("bold");
                next.push("italic");
                insert_inlines_into_buffer(buf, children, &next);
            }
            MdInline::Strikethrough(children) => {
                let mut next = active_tags.to_vec();
                next.push("strike");
                insert_inlines_into_buffer(buf, children, &next);
            }
            MdInline::Code(code) => {
                let s = buf.end_iter().offset();
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, code);
                let e = buf.end_iter().offset();
                buf.apply_tag_by_name("code", &buf.iter_at_offset(s), &buf.iter_at_offset(e));
                for tag_name in active_tags {
                    buf.apply_tag_by_name(tag_name, &buf.iter_at_offset(s), &buf.iter_at_offset(e));
                }
            }
            MdInline::Link { label, url } => {
                let s = buf.end_iter().offset();
                let mut next = active_tags.to_vec();
                next.push("link");
                insert_inlines_into_buffer(buf, label, &next);
                let e = buf.end_iter().offset();
                let url_tag = get_or_create_meta_tag(buf, &format!("{URL_TAG_PREFIX}{url}"));
                buf.apply_tag(&url_tag, &buf.iter_at_offset(s), &buf.iter_at_offset(e));
            }
            MdInline::Image { alt, url } => {
                let s = buf.end_iter().offset();
                let display = format!("🖼 {}", if alt.is_empty() { url } else { alt });
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, &display);
                let e = buf.end_iter().offset();
                buf.apply_tag_by_name("image", &buf.iter_at_offset(s), &buf.iter_at_offset(e));
                let img_tag = get_or_create_meta_tag(buf, &format!("{IMG_TAG_PREFIX}{url}"));
                buf.apply_tag(&img_tag, &buf.iter_at_offset(s), &buf.iter_at_offset(e));
            }
            MdInline::HardBreak => {
                let mut end_it = buf.end_iter();
                buf.insert(&mut end_it, "\n");
            }
        }
    }
}

fn inlines_to_markdown(inlines: &[MdInline]) -> String {
    let mut out = String::new();
    for sp in inlines {
        match sp {
            MdInline::Text(t) => out.push_str(t),
            MdInline::Bold(c) => out.push_str(&format!("**{}**", inlines_to_markdown(c))),
            MdInline::Italic(c) => out.push_str(&format!("*{}*", inlines_to_markdown(c))),
            MdInline::BoldItalic(c) => out.push_str(&format!("***{}***", inlines_to_markdown(c))),
            MdInline::Strikethrough(c) => out.push_str(&format!("~~{}~~", inlines_to_markdown(c))),
            MdInline::Code(c) => out.push_str(&format!("`{c}`")),
            MdInline::Link { label, url } => {
                out.push_str(&format!("[{}]({url})", inlines_to_markdown(label)))
            }
            MdInline::Image { alt, url } => out.push_str(&format!("![{alt}]({url})")),
            MdInline::HardBreak => out.push_str("  \n"),
        }
    }
    out
}

/// Serializes the styled WYSIWYG `gtk::TextBuffer` back into clean, idiomatic Markdown source.
/// Compares original Markdown with its WYSIWYG round trip, ignoring only differences the
/// serializer legitimately normalizes: line endings and trailing whitespace at the end.
fn markdown_round_trip_eq(original: &str, round_trip: &str) -> bool {
    let norm = |s: &str| s.replace("\r\n", "\n").trim_end().to_string();
    norm(original) == norm(round_trip)
}

fn serialize_wysiwyg_to_markdown(buf: &gtk::TextBuffer) -> String {
    let line_count = buf.line_count();
    let mut out_lines: Vec<String> = Vec::with_capacity(line_count as usize);
    let mut in_codeblock = false;
    let mut active_alert: Option<&'static str> = None;

    for line_idx in 0..line_count {
        let (ls, le) = line_range_at(buf, line_idx);
        let raw_line = buf
            .text(&ls, &le, false)
            .map(|s| s.to_string())
            .unwrap_or_default();

        // 1. Code block header line (`▸ rust`)
        if has_tag_at(buf, &ls, "codeblock-lang") {
            if in_codeblock {
                out_lines.push("```".to_string());
            }
            active_alert = None;
            let lang = find_meta_tag_value(&ls, LANG_TAG_PREFIX).unwrap_or_else(|| {
                let stripped = raw_line.trim().trim_start_matches('▸').trim();
                if stripped == "code" {
                    String::new()
                } else {
                    stripped.to_string()
                }
            });
            out_lines.push(format!("```{lang}"));
            in_codeblock = true;
            continue;
        }

        // 2. Code block body line
        if has_tag_at(buf, &ls, "codeblock") {
            if !in_codeblock {
                out_lines.push("```".to_string());
                in_codeblock = true;
            }
            out_lines.push(raw_line);
            continue;
        } else if in_codeblock {
            out_lines.push("```".to_string());
            in_codeblock = false;
        }

        // 3. Horizontal rule
        if has_tag_at(buf, &ls, "hr") || raw_line.trim() == HR_VISUAL {
            active_alert = None;
            out_lines.push("---".to_string());
            continue;
        }

        // 4. Table header & rows
        if has_tag_at(buf, &ls, "table-header") {
            active_alert = None;
            let trimmed = raw_line.trim();
            out_lines.push(trimmed.to_string());
            let cols = trimmed.trim_matches('|').split('|').count().max(1);
            let aligns = find_meta_tag_value(&ls, ALIGN_TAG_PREFIX)
                .map(|v| {
                    v.split(',')
                        .map(|tok| match tok {
                            "c" => ":---:",
                            "r" => "---:",
                            _ => "---",
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let delim_cells: Vec<&str> = (0..cols)
                .map(|c| aligns.get(c).copied().unwrap_or("---"))
                .collect();
            out_lines.push(format!("| {} |", delim_cells.join(" | ")));
            continue;
        }
        if has_tag_at(buf, &ls, "table-row") {
            active_alert = None;
            out_lines.push(raw_line.trim().to_string());
            continue;
        }

        // Empty line
        if raw_line.trim().is_empty() {
            active_alert = None;
            out_lines.push(String::new());
            continue;
        }

        // Alert / Blockquote prefix
        let alert_marker = if has_tag_at(buf, &ls, "alert-note") {
            Some("[!NOTE]")
        } else if has_tag_at(buf, &ls, "alert-tip") {
            Some("[!TIP]")
        } else if has_tag_at(buf, &ls, "alert-important") {
            Some("[!IMPORTANT]")
        } else if has_tag_at(buf, &ls, "alert-warning") {
            Some("[!WARNING]")
        } else if has_tag_at(buf, &ls, "alert-caution") {
            Some("[!CAUTION]")
        } else {
            None
        };
        if let Some(am) = alert_marker {
            if active_alert != Some(am) {
                out_lines.push(format!("> {am}"));
                active_alert = Some(am);
            }
        } else {
            active_alert = None;
        }
        let quote_prefix = if alert_marker.is_some() || has_tag_at(buf, &ls, "blockquote") {
            "> "
        } else {
            ""
        };

        // Heading level
        let heading_lvl = heading_level_at(buf, &ls);
        if let Some(lvl) = heading_lvl {
            let body = serialize_inline_range(buf, &ls, &le);
            out_lines.push(format!("{quote_prefix}{} {body}", "#".repeat(lvl as usize)));
            continue;
        }

        // List prefixes (task / bullet / ordered)
        let indent_n = find_meta_tag_value(&ls, INDENT_TAG_PREFIX)
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let indent_str = "  ".repeat(indent_n);

        if has_tag_at(buf, &ls, "list-task")
            || raw_line.starts_with("☐ ")
            || raw_line.starts_with("☑ ")
        {
            let checked = raw_line.starts_with('☑');
            let skip_chars = if raw_line.starts_with("☐ ") || raw_line.starts_with("☑ ") {
                2
            } else if raw_line.starts_with('☐') || raw_line.starts_with('☑') {
                1
            } else {
                0
            };
            let body_start = buf.iter_at_offset(ls.offset() + skip_chars);
            let body = serialize_inline_range(buf, &body_start, &le);
            let mark = if checked { "[x]" } else { "[ ]" };
            out_lines.push(format!("{quote_prefix}{indent_str}- {mark} {body}"));
            continue;
        }
        if has_tag_at(buf, &ls, "list-bullet") || raw_line.starts_with("• ") {
            let skip_chars = if raw_line.starts_with("• ") { 2 } else { 0 };
            let body_start = buf.iter_at_offset(ls.offset() + skip_chars);
            let body = serialize_inline_range(buf, &body_start, &le);
            out_lines.push(format!("{quote_prefix}{indent_str}- {body}"));
            continue;
        }
        if has_tag_at(buf, &ls, "list-ordered") {
            let p_len = visual_list_prefix_len(&raw_line).unwrap_or(0);
            let num_prefix: String = raw_line.chars().take(p_len).collect();
            let ord = if num_prefix.is_empty() {
                "1. ".to_string()
            } else {
                num_prefix
            };
            let body_start = buf.iter_at_offset(ls.offset() + p_len as i32);
            let body = serialize_inline_range(buf, &body_start, &le);
            out_lines.push(format!("{quote_prefix}{indent_str}{ord}{body}"));
            continue;
        }

        let body = serialize_inline_range(buf, &ls, &le);
        out_lines.push(format!("{quote_prefix}{body}"));
    }

    if in_codeblock {
        out_lines.push("```".to_string());
    }

    let mut result = out_lines.join("\n");
    if !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

#[derive(Clone, PartialEq, Eq)]
struct InlineStyleState {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    url: Option<String>,
    img: Option<String>,
}

fn inline_style_at(iter: &gtk::TextIter) -> InlineStyleState {
    let mut st = InlineStyleState {
        bold: false,
        italic: false,
        strike: false,
        code: false,
        url: None,
        img: None,
    };
    for tag in iter.tags() {
        let Some(name) = tag.name() else { continue };
        match name.as_str() {
            "bold" => st.bold = true,
            "italic" => st.italic = true,
            "strike" => st.strike = true,
            "code" => st.code = true,
            other => {
                if let Some(u) = other.strip_prefix(URL_TAG_PREFIX) {
                    st.url = Some(u.to_string());
                } else if let Some(im) = other.strip_prefix(IMG_TAG_PREFIX) {
                    st.img = Some(im.to_string());
                }
            }
        }
    }
    st
}

fn serialize_inline_range(
    buf: &gtk::TextBuffer,
    start: &gtk::TextIter,
    end: &gtk::TextIter,
) -> String {
    if start.offset() >= end.offset() {
        return String::new();
    }
    let mut out = String::new();
    let mut cur = *start;
    let mut run_text = String::new();
    let mut run_style = inline_style_at(&cur);

    let flush = |text: &mut String, st: &InlineStyleState, out: &mut String| {
        if text.is_empty() {
            return;
        }
        let s = std::mem::take(text);
        if let Some(ref img_url) = st.img {
            let alt = s.trim_start_matches("🖼 ").trim_start_matches('🖼').trim();
            out.push_str(&format!("![{alt}]({img_url})"));
            return;
        }
        let mut inner = if st.code {
            format!("`{s}`")
        } else {
            let mut body = s;
            if st.bold && st.italic {
                body = format!("***{body}***");
            } else if st.bold {
                body = format!("**{body}**");
            } else if st.italic {
                body = format!("*{body}*");
            }
            if st.strike {
                body = format!("~~{body}~~");
            }
            body
        };
        if let Some(ref url) = st.url {
            inner = format!("[{inner}]({url})");
        }
        out.push_str(&inner);
    };

    while cur.offset() < end.offset() {
        let st = inline_style_at(&cur);
        if st != run_style {
            flush(&mut run_text, &run_style, &mut out);
            run_style = st;
        }
        if let Some(ch) = cur.char() {
            run_text.push(ch);
        }
        if !cur.forward_char() {
            break;
        }
    }
    flush(&mut run_text, &run_style, &mut out);
    let _ = buf;
    out
}

// ========================================================================================
// Publication-Grade Rendered Markdown Preview Builder
// ========================================================================================

struct PreviewCtx<'a> {
    app: &'a Rc<App>,
    theme: &'a Theme,
    l10n: &'a Localizer,
    workspace_root: &'a Path,
    doc_dir: &'a Path,
    scale: i32,
    /// Task checkboxes edit the active document: only in its own preview.
    edits_document: bool,
}

/// `text` rendered like the Markdown preview, for chat messages (read-only: task checkboxes
/// do not edit anything); relative image paths resolve against `base`.
pub(crate) fn markdown_widget(app: &Rc<App>, text: &str, base: &Path) -> gtk::Box {
    let (theme, l10n) = {
        let wb = app.state.borrow();
        (wb.theme.clone(), wb.l10n.clone())
    };
    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let ctx = PreviewCtx {
        app,
        theme: &theme,
        l10n: &l10n,
        workspace_root: base,
        doc_dir: base,
        scale: root.scale_factor(),
        edits_document: false,
    };
    for block in &parse_markdown(&keep_line_breaks(text)).blocks {
        root.pack_start(&build_preview_block(block, &ctx), false, false, 0);
    }
    root
}

/// Agents write line by line and expect the breaks to stay, as chat views keep them; Markdown
/// would join the lines of a paragraph. Every line outside code fences and tables ends with a
/// hard break (two trailing spaces).
fn keep_line_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut in_fence = false;
    for line in text.lines() {
        let t = line.trim_start();
        let fence = t.starts_with("```") || t.starts_with("~~~");
        if fence {
            in_fence = !in_fence;
        }
        out.push_str(line);
        if !fence && !in_fence && !t.is_empty() && !t.starts_with('|') {
            out.push_str("  ");
        }
        out.push('\n');
    }
    out
}

fn build_preview_block(block: &MdBlock, ctx: &PreviewCtx<'_>) -> gtk::Widget {
    match block {
        MdBlock::Heading { level, inlines, .. } => {
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
            vbox.set_margin_top(match level {
                1 => 10,
                2 => 8,
                3 => 6,
                _ => 4,
            });
            let pct = match level {
                1 => "190%",
                2 => "150%",
                3 => "124%",
                4 => "110%",
                5 => "100%",
                _ => "92%",
            };
            let inner = inlines_to_pango(inlines, ctx.theme);
            let plain = inlines_to_plain_text(inlines);
            let lbl = make_markup_label(
                &format!("<span size=\"{pct}\" weight=\"bold\">{inner}</span>"),
                &plain,
                ctx.app,
            );
            vbox.pack_start(&lbl, false, false, 0);
            if *level <= 2 {
                let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                add_class(&sep, "glc-md-h-sep");
                vbox.pack_start(&sep, false, false, 2);
            }
            vbox.upcast()
        }
        MdBlock::Paragraph { inlines, .. } => {
            // If paragraph is solely a single image, render the image card directly!
            if inlines.len() == 1 {
                if let MdInline::Image { alt, url } = &inlines[0] {
                    return build_image_widget(alt, url, ctx);
                }
            }
            let markup = inlines_to_pango(inlines, ctx.theme);
            let plain = inlines_to_plain_text(inlines);
            let lbl = make_markup_label(&markup, &plain, ctx.app);
            lbl.upcast()
        }
        MdBlock::CodeBlock { lang, code, .. } => {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
            add_class(&card, "glc-md-code-card");

            // Header bar with language badge + Copy button
            let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            add_class(&hdr, "glc-md-code-hdr");
            let lang_lbl = gtk::Label::new(Some(if lang.is_empty() { "TEXT" } else { lang }));
            add_class(&lang_lbl, "glc-muted");
            add_class(&lang_lbl, "glc-mono");
            add_class(&lang_lbl, "glc-small");
            hdr.pack_start(&lang_lbl, false, false, 0);

            let copy_lbl = ctx.l10n.t("md-copy-code");
            let copied_lbl = ctx.l10n.t("md-copied-code");
            let copy_btn = gtk::Button::with_label(&copy_lbl);
            copy_btn.set_relief(gtk::ReliefStyle::None);
            add_class(&copy_btn, "glc-small");
            {
                let code_owned = code.clone();
                copy_btn.connect_clicked(move |btn| {
                    let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                    cb.set_text(&code_owned);
                    btn.set_label(&copied_lbl);
                    let btn_c = btn.clone();
                    let orig = copy_lbl.clone();
                    glib::timeout_add_local_once(Duration::from_millis(1400), move || {
                        btn_c.set_label(&orig);
                    });
                });
            }
            hdr.pack_end(&copy_btn, false, false, 0);
            card.pack_start(&hdr, false, false, 0);

            // Syntax-highlighted code body inside horizontal scroll
            let highlighted = highlight_code_to_pango(code, lang, ctx.theme);
            let code_lbl = gtk::Label::new(None);
            if pango::parse_markup(&highlighted, '\0').is_ok() {
                code_lbl.set_markup(&highlighted);
            } else {
                code_lbl.set_text(code);
            }
            code_lbl.set_halign(gtk::Align::Start);
            code_lbl.set_xalign(0.0);
            code_lbl.set_selectable(true);
            add_class(&code_lbl, "glc-md-code-body");

            let hscroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
            hscroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
            hscroll.set_propagate_natural_height(true);
            hscroll.add(&code_lbl);
            card.pack_start(&hscroll, false, false, 0);
            card.upcast()
        }
        MdBlock::Blockquote { kind, blocks, .. } => {
            let box_w = gtk::Box::new(gtk::Orientation::Vertical, 6);
            let (cls, alert_header) = match kind {
                QuoteKind::Normal => ("glc-md-quote", None),
                QuoteKind::Note => (
                    "glc-md-alert-note",
                    Some((
                        IconId::AlertTriangle,
                        &ctx.theme.ui.info,
                        ctx.l10n.t("md-alert-note"),
                    )),
                ),
                QuoteKind::Tip => (
                    "glc-md-alert-tip",
                    Some((
                        IconId::Lightbulb,
                        &ctx.theme.ui.success,
                        ctx.l10n.t("md-alert-tip"),
                    )),
                ),
                QuoteKind::Important => (
                    "glc-md-alert-important",
                    Some((
                        IconId::Sparkles,
                        &ctx.theme.ui.accent,
                        ctx.l10n.t("md-alert-important"),
                    )),
                ),
                QuoteKind::Warning => (
                    "glc-md-alert-warning",
                    Some((
                        IconId::AlertTriangle,
                        &ctx.theme.ui.warning,
                        ctx.l10n.t("md-alert-warning"),
                    )),
                ),
                QuoteKind::Caution => (
                    "glc-md-alert-caution",
                    Some((
                        IconId::Shield,
                        &ctx.theme.ui.error,
                        ctx.l10n.t("md-alert-caution"),
                    )),
                ),
            };
            add_class(&box_w, cls);
            if let Some((ico, color, title)) = alert_header {
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                h.pack_start(&icon_image(ico, color, 14, ctx.scale), false, false, 0);
                let l = gtk::Label::new(None);
                l.set_markup(&format!(
                    "<span foreground=\"{color}\" weight=\"bold\">{}</span>",
                    glib::markup_escape_text(&title)
                ));
                l.set_halign(gtk::Align::Start);
                h.pack_start(&l, false, false, 0);
                box_w.pack_start(&h, false, false, 0);
            }
            for inner in blocks {
                box_w.pack_start(&build_preview_block(inner, ctx), false, false, 0);
            }
            box_w.upcast()
        }
        MdBlock::List { ordered, items, .. } => {
            let list_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            for (idx, item) in items.iter().enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.set_margin_start((item.indent as i32) * 20 + 4);
                let markup = inlines_to_pango(&item.inlines, ctx.theme);
                let plain = inlines_to_plain_text(&item.inlines);

                if let Some(checked) = item.checked {
                    let chk = gtk::CheckButton::new();
                    chk.set_active(checked);
                    chk.set_valign(gtk::Align::Start);
                    chk.set_sensitive(ctx.edits_document);
                    let app_c = Rc::clone(ctx.app);
                    let src_line = item.source_line;
                    let edits_document = ctx.edits_document;
                    chk.connect_toggled(move |_| {
                        if !edits_document {
                            return;
                        }
                        let app_inner = Rc::clone(&app_c);
                        glib::idle_add_local_once(move || {
                            if app_inner
                                .state
                                .borrow_mut()
                                .toggle_active_markdown_task(src_line)
                            {
                                app_inner.after_edit();
                            }
                        });
                    });
                    row.pack_start(&chk, false, false, 0);
                    let display = if checked {
                        format!(
                            "<span strikethrough=\"true\" foreground=\"{}\">{markup}</span>",
                            ctx.theme.ui.text_muted
                        )
                    } else {
                        markup
                    };
                    let lbl = make_markup_label(&display, &plain, ctx.app);
                    row.pack_start(&lbl, true, true, 0);
                } else {
                    let bullet_str = preview_list_item_marker(*ordered, idx, item);
                    let marker = gtk::Label::new(Some(&bullet_str));
                    add_class(&marker, "glc-muted");
                    marker.set_valign(gtk::Align::Start);
                    marker.set_width_chars(bullet_str.chars().count().max(2) as i32);
                    marker.set_xalign(1.0);
                    row.pack_start(&marker, false, false, 0);
                    let lbl = make_markup_label(&markup, &plain, ctx.app);
                    row.pack_start(&lbl, true, true, 0);
                }
                list_box.pack_start(&row, false, false, 0);
            }
            list_box.upcast()
        }
        MdBlock::Table {
            headers,
            alignments,
            rows,
            ..
        } => {
            let grid = gtk::Grid::new();
            grid.set_row_spacing(0);
            grid.set_column_spacing(0);
            for (c, cell) in headers.iter().enumerate() {
                let align = alignments.get(c).copied().unwrap_or(TableAlign::Left);
                let cell_box = make_table_cell(cell, align, "glc-md-th", ctx);
                grid.attach(&cell_box, c as i32, 0, 1, 1);
            }
            for (r, row) in rows.iter().enumerate() {
                let cls = if r % 2 == 1 {
                    "glc-md-td-alt"
                } else {
                    "glc-md-td"
                };
                for (c, cell) in row.iter().enumerate() {
                    let align = alignments.get(c).copied().unwrap_or(TableAlign::Left);
                    let cell_box = make_table_cell(cell, align, cls, ctx);
                    grid.attach(&cell_box, c as i32, (r + 1) as i32, 1, 1);
                }
            }
            // Do NOT wrap a GtkGrid of wrapping GtkLabels inside a horizontal ScrolledWindow
            // with PolicyType::Never vertically: GTK3 computes height-for-width at minimum
            // (~1-char) column width, reserving hundreds of pixels of empty space below the table.
            let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
            frame.set_halign(gtk::Align::Start);
            add_class(&frame, "glc-md-table-frame");
            frame.pack_start(&grid, false, false, 0);
            frame.upcast()
        }
        MdBlock::ThematicBreak { .. } => {
            let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
            sep.set_margin_top(6);
            sep.set_margin_bottom(6);
            sep.upcast()
        }
    }
}

fn make_table_cell(
    inlines: &[MdInline],
    align: TableAlign,
    css_class: &str,
    ctx: &PreviewCtx<'_>,
) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    add_class(&b, css_class);
    let markup = inlines_to_pango(inlines, ctx.theme);
    let plain = inlines_to_plain_text(inlines);
    let lbl = make_markup_label(&markup, &plain, ctx.app);
    // Keep short values/headers on one crisp line while letting long descriptions wrap cleanly.
    if plain.chars().count() <= 18 {
        lbl.set_line_wrap(false);
    }
    lbl.set_halign(gtk::Align::Fill);
    lbl.set_xalign(match align {
        TableAlign::Left => 0.0,
        TableAlign::Center => 0.5,
        TableAlign::Right => 1.0,
    });
    b.pack_start(&lbl, true, true, 0);
    b
}

fn build_image_widget(alt: &str, url: &str, ctx: &PreviewCtx<'_>) -> gtk::Widget {
    // Load local workspace images directly (offline-safe, zero network requests)
    if !url.starts_with("http://") && !url.starts_with("https://") {
        let candidate = {
            let p = PathBuf::from(url);
            if p.is_absolute() {
                p
            } else {
                let rel_doc = ctx.doc_dir.join(&p);
                if rel_doc.is_file() {
                    rel_doc
                } else {
                    ctx.workspace_root.join(&p)
                }
            }
        };
        if candidate.is_file() {
            if let Ok(pb) = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(&candidate, 740, 460, true)
            {
                let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
                let img = gtk::Image::from_pixbuf(Some(&pb));
                img.set_halign(gtk::Align::Start);
                vbox.pack_start(&img, false, false, 0);
                if !alt.trim().is_empty() {
                    let cap = gtk::Label::new(Some(alt));
                    add_class(&cap, "glc-muted");
                    add_class(&cap, "glc-small");
                    cap.set_halign(gtk::Align::Start);
                    vbox.pack_start(&cap, false, false, 0);
                }
                return vbox.upcast();
            }
        }
    }

    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    add_class(&badge, "glc-md-img-badge");
    badge.pack_start(
        &icon_image(IconId::Eye, &ctx.theme.ui.info, 15, ctx.scale),
        false,
        false,
        0,
    );
    let label_txt = if alt.trim().is_empty() {
        url.to_string()
    } else {
        format!("{alt}  ({url})")
    };
    let l = gtk::Label::new(Some(&label_txt));
    add_class(&l, "glc-muted");
    add_class(&l, "glc-small");
    l.set_halign(gtk::Align::Start);
    l.set_ellipsize(pango::EllipsizeMode::End);
    badge.pack_start(&l, true, true, 0);
    badge.upcast()
}

fn make_markup_label(markup: &str, fallback_plain: &str, app: &Rc<App>) -> gtk::Label {
    let lbl = gtk::Label::new(None);
    if validate_gtk_label_markup(markup).is_ok() {
        lbl.set_markup(markup);
    } else {
        lbl.set_text(fallback_plain);
    }
    lbl.set_halign(gtk::Align::Start);
    lbl.set_xalign(0.0);
    lbl.set_line_wrap(true);
    lbl.set_line_wrap_mode(pango::WrapMode::WordChar);
    lbl.set_selectable(true);
    let app_c = Rc::clone(app);
    lbl.connect_activate_link(move |_, uri| {
        open_markdown_link(&app_c, uri);
        glib::Propagation::Stop
    });
    lbl
}

/// Validates GTK3 `GtkLabel` markup (`<a href="...">` + standard Pango markup).
/// Returns the extracted plain text on success.
fn validate_gtk_label_markup(markup: &str) -> Result<String, String> {
    let mut normalized = String::with_capacity(markup.len());
    let mut rest = markup;
    let mut link_depth = 0usize;
    while let Some(lt) = rest.find('<') {
        normalized.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        if let Some(after_open) = after_lt.strip_prefix("<a ") {
            if link_depth > 0 {
                return Err("nested <a> tag is not allowed in GtkLabel markup".to_string());
            }
            let Some(gt) = after_open.find('>') else {
                return Err("unterminated <a ...> tag".to_string());
            };
            let attrs = after_open[..gt].trim();
            if !attrs.starts_with("href=\"") || !attrs.ends_with('"') || attrs.len() < 7 {
                return Err(format!("invalid <a> attributes: {attrs}"));
            }
            link_depth += 1;
            normalized.push_str("<span>");
            rest = &after_open[gt + 1..];
        } else if let Some(after_close) = after_lt.strip_prefix("</a>") {
            if link_depth == 0 {
                return Err("unexpected closing </a> tag".to_string());
            }
            link_depth -= 1;
            normalized.push_str("</span>");
            rest = after_close;
        } else {
            normalized.push('<');
            rest = &after_lt[1..];
        }
    }
    normalized.push_str(rest);
    if link_depth != 0 {
        return Err("unclosed <a> tag".to_string());
    }
    pango::parse_markup(&normalized, '\0')
        .map(|(_, text, _)| text.to_string())
        .map_err(|e| e.to_string())
}

fn open_markdown_link(app: &Rc<App>, uri: &str) {
    let clean = uri.trim();
    if clean.is_empty() || clean.starts_with('#') {
        return;
    }
    if clean.starts_with("http://") || clean.starts_with("https://") {
        let _ = std::process::Command::new("xdg-open").arg(clean).spawn();
        app.state.borrow_mut().status_message = format!("Opened link: {clean}");
        app.refresh_status();
        return;
    }
    // Resolve relative workspace file and open it directly in GLCode!
    let rel_target = {
        let wb = app.state.borrow();
        let active_dir = wb
            .active_tab()
            .and_then(|t| Path::new(&t.rel_path).parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let path_only = clean.split('#').next().unwrap_or(clean);
        let cand_a = wb.workspace_root.join(&active_dir).join(path_only);
        let cand_b = wb.workspace_root.join(path_only);
        let found = if cand_a.is_file() {
            Some(cand_a)
        } else if cand_b.is_file() {
            Some(cand_b)
        } else {
            None
        };
        found.and_then(|abs| {
            std::fs::canonicalize(&abs)
                .ok()
                .and_then(|c| {
                    c.strip_prefix(&wb.workspace_root)
                        .ok()
                        .map(Path::to_path_buf)
                })
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
    };
    if let Some(rel) = rel_target {
        app.open_file(&rel, Some(1));
    }
}

fn preview_list_item_marker(list_ordered: bool, idx: usize, item: &MdListItem) -> String {
    if let Some(n) = item.number {
        format!("{n}.")
    } else if list_ordered && item.indent == 0 {
        format!("{}.", idx + 1)
    } else {
        match item.indent % 3 {
            0 => "•".to_string(),
            1 => "◦".to_string(),
            _ => "▪".to_string(),
        }
    }
}

fn wysiwyg_list_item_prefix(
    list_ordered: bool,
    idx: usize,
    item: &MdListItem,
) -> (&'static str, String) {
    if let Some(checked) = item.checked {
        (
            "list-task",
            if checked {
                "☑ ".to_string()
            } else {
                "☐ ".to_string()
            },
        )
    } else if let Some(n) = item.number {
        ("list-ordered", format!("{n}. "))
    } else if list_ordered && item.indent == 0 {
        ("list-ordered", format!("{}. ", idx + 1))
    } else {
        ("list-bullet", "• ".to_string())
    }
}

fn inlines_to_pango(inlines: &[MdInline], theme: &Theme) -> String {
    inlines_to_pango_inner(inlines, theme, false)
}

fn inlines_to_pango_inner(inlines: &[MdInline], theme: &Theme, inside_link: bool) -> String {
    let mut out = String::new();
    for sp in inlines {
        match sp {
            MdInline::Text(t) => out.push_str(&glib::markup_escape_text(t)),
            MdInline::Bold(c) => out.push_str(&format!(
                "<b>{}</b>",
                inlines_to_pango_inner(c, theme, inside_link)
            )),
            MdInline::Italic(c) => out.push_str(&format!(
                "<i>{}</i>",
                inlines_to_pango_inner(c, theme, inside_link)
            )),
            MdInline::BoldItalic(c) => out.push_str(&format!(
                "<b><i>{}</i></b>",
                inlines_to_pango_inner(c, theme, inside_link)
            )),
            MdInline::Strikethrough(c) => out.push_str(&format!(
                "<s>{}</s>",
                inlines_to_pango_inner(c, theme, inside_link)
            )),
            MdInline::Code(code) => {
                // Pango forbids attributes on `<tt>`; use `<span font_family="monospace" ...>` instead.
                out.push_str(&format!(
                    "<span font_family=\"monospace\" background=\"{}\" foreground=\"{}\"> {} </span>",
                    theme.ui.panel_bg,
                    theme.syntax.string,
                    glib::markup_escape_text(code)
                ));
            }
            MdInline::Link { label, url } => {
                let inner = inlines_to_pango_inner(label, theme, true);
                if inside_link {
                    // Pango does not allow nested `<a>` tags inside an outer `<a>`.
                    out.push_str(&inner);
                } else {
                    out.push_str(&format!(
                        "<a href=\"{}\"><span foreground=\"{}\">{inner}</span></a>",
                        glib::markup_escape_text(url),
                        theme.ui.accent
                    ));
                }
            }
            MdInline::Image { alt, url } => {
                let text = if alt.is_empty() { url } else { alt };
                out.push_str(&format!(
                    "<span foreground=\"{}\">[🖼 {}]</span>",
                    theme.ui.info,
                    glib::markup_escape_text(text)
                ));
            }
            MdInline::HardBreak => out.push('\n'),
        }
    }
    out
}

fn highlight_code_to_pango(code: &str, lang_hint: &str, theme: &Theme) -> String {
    let lang = EditorLanguage::from_name(lang_hint);
    let mut lex_state = LineLexState::Normal;
    let mut out_lines = Vec::new();
    for line in code.lines() {
        let (spans, next_state) = lex_line(line, lang, lex_state);
        lex_state = next_state;
        let mut cur = 0usize;
        let mut buf = String::new();
        for sp in spans {
            let s = sp.start.min(line.len());
            let e = sp.end.min(line.len());
            if s > cur && line.is_char_boundary(cur) && line.is_char_boundary(s) {
                buf.push_str(&glib::markup_escape_text(&line[cur..s]));
            }
            if e > s && line.is_char_boundary(s) && line.is_char_boundary(e) {
                let color = token_color(sp.kind, theme);
                buf.push_str(&format!(
                    "<span foreground=\"{color}\">{}</span>",
                    glib::markup_escape_text(&line[s..e])
                ));
                cur = e;
            }
        }
        if cur < line.len() && line.is_char_boundary(cur) {
            buf.push_str(&glib::markup_escape_text(&line[cur..]));
        }
        out_lines.push(buf);
    }
    out_lines.join("\n")
}

fn token_color(kind: TokenKind, theme: &Theme) -> &str {
    let s = &theme.syntax;
    match kind {
        TokenKind::Keyword => &s.keyword,
        TokenKind::Type => &s.type_name,
        TokenKind::Function => &s.function,
        TokenKind::String => &s.string,
        TokenKind::Number => &s.number,
        TokenKind::Comment => &s.comment,
        TokenKind::Attribute => &s.attribute,
        TokenKind::Variable => &s.variable,
        TokenKind::Constant => &s.constant,
        TokenKind::Tag => &s.tag,
        TokenKind::Property => &s.property,
        TokenKind::Operator => &s.operator,
        TokenKind::Punctuation => &theme.ui.text_muted,
        TokenKind::Plain => &theme.ui.text_primary,
    }
}

fn insert_iter(buf: &gtk::TextBuffer) -> gtk::TextIter {
    buf.get_insert()
        .map(|m| buf.iter_at_mark(&m))
        .unwrap_or_else(|| buf.end_iter())
}

// ========================================================================================
// Helpers & Small Link/Image Prompt Dialog (using safe hide() + destroy())
// ========================================================================================

fn show_widget_tree(w: &impl IsA<gtk::Widget>) {
    w.set_no_show_all(false);
    w.show_all();
    w.set_no_show_all(true);
}

fn hash_text(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn line_range_at(buf: &gtk::TextBuffer, line: i32) -> (gtk::TextIter, gtk::TextIter) {
    let start = buf.iter_at_line(line);
    let mut end = start;
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    (start, end)
}

fn current_line_range(buf: &gtk::TextBuffer) -> (gtk::TextIter, gtk::TextIter) {
    let cur = insert_iter(buf);
    line_range_at(buf, cur.line())
}

fn has_tag_at(buf: &gtk::TextBuffer, iter: &gtk::TextIter, name: &str) -> bool {
    buf.tag_table()
        .and_then(|tt| tt.lookup(name))
        .is_some_and(|tag| iter.has_tag(&tag))
}

fn heading_level_at(buf: &gtk::TextBuffer, iter: &gtk::TextIter) -> Option<u8> {
    for lvl in 1u8..=6 {
        if has_tag_at(buf, iter, &format!("h{lvl}")) {
            return Some(lvl);
        }
    }
    None
}

fn has_any_heading_tag(buf: &gtk::TextBuffer, iter: &gtk::TextIter) -> bool {
    heading_level_at(buf, iter).is_some()
}

fn find_meta_tag_value(iter: &gtk::TextIter, prefix: &str) -> Option<String> {
    for tag in iter.tags() {
        if let Some(name) = tag.name() {
            if let Some(val) = name.as_str().strip_prefix(prefix) {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn remove_all_block_tags(buf: &gtk::TextBuffer, start: &gtk::TextIter, end: &gtk::TextIter) {
    for name in [
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "blockquote",
        "alert-note",
        "alert-tip",
        "alert-important",
        "alert-warning",
        "alert-caution",
        "list-bullet",
        "list-ordered",
        "list-task",
        "codeblock",
        "codeblock-lang",
        "table-header",
        "table-row",
        "hr",
    ] {
        buf.remove_tag_by_name(name, start, end);
    }
}

fn visual_list_prefix_len(line: &str) -> Option<usize> {
    if line.starts_with("• ") || line.starts_with("☐ ") || line.starts_with("☑ ") {
        return Some(2);
    }
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && line[digits..].starts_with(". ") {
        return Some(digits + 2);
    }
    None
}

fn prompt_two_fields(
    parent: &gtk::Window,
    l10n: &Localizer,
    title_key: &str,
    label1_key: &str,
    init1: &str,
    label2_key: &str,
    init2: &str,
) -> Option<(String, String)> {
    let dlg = gtk::Dialog::with_buttons(
        Some(&l10n.t(title_key)),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&l10n.t("ui-cancel"), gtk::ResponseType::Cancel),
            (&l10n.t("ui-ok"), gtk::ResponseType::Accept),
        ],
    );
    dlg.set_default_size(440, -1);
    dlg.set_default_response(gtk::ResponseType::Accept);

    let area = dlg.content_area();
    area.set_spacing(6);
    area.set_margin_start(14);
    area.set_margin_end(14);
    area.set_margin_top(10);
    area.set_margin_bottom(10);

    let l1 = gtk::Label::new(Some(&l10n.t(label1_key)));
    l1.set_halign(gtk::Align::Start);
    let e1 = gtk::Entry::new();
    e1.set_text(init1);
    e1.set_activates_default(true);

    let l2 = gtk::Label::new(Some(&l10n.t(label2_key)));
    l2.set_halign(gtk::Align::Start);
    let e2 = gtk::Entry::new();
    e2.set_text(init2);
    e2.set_activates_default(true);

    area.pack_start(&l1, false, false, 0);
    area.pack_start(&e1, false, false, 0);
    area.pack_start(&l2, false, false, 0);
    area.pack_start(&e2, false, false, 0);
    dlg.show_all();
    if init1.is_empty() {
        e1.grab_focus();
    } else {
        e2.grab_focus();
    }

    let resp = dlg.run();
    let v1 = e1.text().to_string();
    let v2 = e2.text().trim().to_string();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    if resp == gtk::ResponseType::Accept && !v2.is_empty() {
        Some((v1, v2))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_text_keeps_line_breaks_outside_code_and_tables() {
        let text = "one\ntwo\n\n```\ncode\n```\n| a | b |\n";
        assert_eq!(
            keep_line_breaks(text),
            "one  \ntwo  \n\n```\ncode\n```\n| a | b |\n"
        );
    }
    use glcode_core::themes::builtin_themes;

    fn assert_all_blocks_valid_pango(md: &str, theme: &Theme) {
        fn check_block(block: &MdBlock, theme: &Theme) {
            match block {
                MdBlock::Heading { inlines, .. } => {
                    let inner = inlines_to_pango(inlines, theme);
                    let full = format!("<span size=\"150%\" weight=\"bold\">{inner}</span>");
                    let text = validate_gtk_label_markup(&full)
                        .unwrap_or_else(|e| panic!("invalid heading markup: {e}\n{full}"));
                    assert!(!text.is_empty());
                }
                MdBlock::Paragraph { inlines, .. } => {
                    let markup = inlines_to_pango(inlines, theme);
                    let text = validate_gtk_label_markup(&markup)
                        .unwrap_or_else(|e| panic!("invalid paragraph markup: {e}\n{markup}"));
                    assert!(!text.is_empty());
                }
                MdBlock::CodeBlock { lang, code, .. } => {
                    let markup = highlight_code_to_pango(code, lang, theme);
                    pango::parse_markup(&markup, '\0').unwrap_or_else(|e| {
                        panic!("invalid codeblock Pango markup: {e}\n{markup}")
                    });
                }
                MdBlock::Blockquote { blocks, .. } => {
                    for b in blocks {
                        check_block(b, theme);
                    }
                }
                MdBlock::List { items, .. } => {
                    for item in items {
                        let markup = inlines_to_pango(&item.inlines, theme);
                        let text = validate_gtk_label_markup(&markup)
                            .unwrap_or_else(|e| panic!("invalid list item markup: {e}\n{markup}"));
                        assert!(
                            !text.trim().is_empty(),
                            "list item rendered empty: {markup}"
                        );
                    }
                }
                MdBlock::Table { headers, rows, .. } => {
                    for cell in headers {
                        let markup = inlines_to_pango(cell, theme);
                        validate_gtk_label_markup(&markup)
                            .unwrap_or_else(|e| panic!("invalid th markup: {e}\n{markup}"));
                    }
                    for row in rows {
                        for cell in row {
                            let markup = inlines_to_pango(cell, theme);
                            validate_gtk_label_markup(&markup)
                                .unwrap_or_else(|e| panic!("invalid td markup: {e}\n{markup}"));
                        }
                    }
                }
                MdBlock::ThematicBreak { .. } => {}
            }
        }

        let doc = parse_markdown(md);
        assert!(!doc.blocks.is_empty());
        for b in &doc.blocks {
            check_block(b, theme);
        }
    }

    #[test]
    fn inline_code_nested_links_and_agents_md_produce_valid_pango_markup() {
        let theme = &builtin_themes()[0];

        // Regression test: inline code with `<` and `{}` + nested bare URL inside link label
        let sample = "- `crates/core` (`glcode-core`) — `< 1 s` and `locales/{en,ru}.ftl`\n\
                      - See [https://example.com](https://example.com) and [`Cargo.toml`](Cargo.toml)\n";
        assert_all_blocks_valid_pango(sample, theme);

        // Validate real workspace docs including AGENTS.md and README.md
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for rel in [
            "AGENTS.md",
            "README.md",
            "MAINTAINERS.md",
            "docs/PLATFORM_SUPPORT.md",
            "docs/PLUGIN_DEVELOPMENT.md",
        ] {
            let content = std::fs::read_to_string(workspace_root.join(rel))
                .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
            assert_all_blocks_valid_pango(&content, theme);
        }
    }

    #[test]
    fn mixed_ordered_and_nested_bullet_lists_use_correct_markers() {
        let md = "\
1. **First**
2. **Second:**
   - Nested bullet A with `code`
   - Nested bullet B
3. **Third**
4. **Fourth:**
   - Nested bullet C
5. **Fifth** with `crates/core`
";
        let doc = parse_markdown(md);
        let MdBlock::List { ordered, items, .. } = &doc.blocks[0] else {
            panic!("expected list block");
        };
        assert!(*ordered);

        let preview_markers: Vec<String> = items
            .iter()
            .enumerate()
            .map(|(idx, item)| preview_list_item_marker(*ordered, idx, item))
            .collect();
        assert_eq!(
            preview_markers,
            vec!["1.", "2.", "◦", "◦", "3.", "4.", "◦", "5."]
        );

        let wysiwyg_tags: Vec<(&str, String)> = items
            .iter()
            .enumerate()
            .map(|(idx, item)| wysiwyg_list_item_prefix(*ordered, idx, item))
            .collect();
        assert_eq!(wysiwyg_tags[0], ("list-ordered", "1. ".to_string()));
        assert_eq!(wysiwyg_tags[2], ("list-bullet", "• ".to_string()));
        assert_eq!(wysiwyg_tags[4], ("list-ordered", "3. ".to_string()));
        assert_eq!(wysiwyg_tags[6], ("list-bullet", "• ".to_string()));
        assert_eq!(wysiwyg_tags[7], ("list-ordered", "5. ".to_string()));
    }
}
