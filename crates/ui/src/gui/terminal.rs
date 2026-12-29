//! Embedded multi-tab terminal view: manages multiple live PTY sessions with a compact
//! tab bar (+ new tab, shell profile picker, close/middle-click/context menu), renders the
//! active `TerminalGrid` (ANSI/TrueColor, bold, italic, underline, inverse, cursor visibility)
//! with Pango, forwards full xterm-256color keyboard (F1–F12, DECCKM arrows, Ctrl/Alt combos,
//! layout-independent Ctrl shortcuts) and mouse events (SGR/X10/urxvt click, release, drag,
//! wheel) directly to TUI apps like `htop`, `vim`, `mc`, and `tmux`.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use glcode_core::themes::{Theme, ThemeAppearance};
use glcode_terminal::{
    detect_shell_profiles, AnsiColor, GridPoint, KeyModifiers, MouseButton, MouseEventKind,
    MouseTrackingMode, PtySession, SelectionMode, ShellProfile, TerminalKey, TerminalSelection,
};
use gtk::prelude::*;

use super::assets::{icon_image, set_icon};
use super::project_dnd;
use super::scroll;
use super::style::{add_class, set_class, Rgb};
use super::tab_groups;
use super::App;
use crate::icons::IconId;
use crate::tabs::{
    assign_tab_to_group, compute_tab_drop_index, default_group_color, move_tab_with_groups,
    normalize_tab_order, remove_tab_from_group, TabGroup, TabMeta,
};

const TERM_TAB_DND: &str = "application/x-glcode-term-tab";

thread_local! {
    static ACTIVE_TERM_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

pub(crate) fn cleanup_menus() {
    tab_groups::clear_active_menu(&ACTIVE_TERM_MENU);
}

fn popup_retained_term_menu(app: &App, menu: gtk::Menu, ev: &gdk::EventButton) {
    tab_groups::popup_menu_at_pointer(menu, &app.terminal.root, ev, &ACTIVE_TERM_MENU);
}

struct TerminalTabState {
    id: u64,
    title: String,
    custom_title: Option<String>,
    pinned: bool,
    group_id: Option<String>,
    cwd: PathBuf,
    profile: Option<ShellProfile>,
    session: Option<PtySession>,
    scroll_offset: usize,
    scroll_accum: f64,
    wheel_accum: f64,
    exited: bool,
    pressed_button: Option<MouseButton>,
    last_mouse_cell: Option<(usize, usize)>,
    selection: Option<TerminalSelection>,
    selection_pending: Option<(GridPoint, SelectionMode, bool)>,
    selecting: bool,
    selection_press_px: (f64, f64),
    selection_pointer_px: (f64, f64),
}

impl TerminalTabState {
    fn display_title(&self) -> &str {
        self.custom_title.as_deref().unwrap_or(&self.title)
    }
}

impl TabMeta for TerminalTabState {
    fn is_pinned(&self) -> bool {
        self.pinned
    }

    fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
    }

    fn group_id(&self) -> Option<&str> {
        self.group_id.as_deref()
    }

    fn set_group_id(&mut self, group_id: Option<String>) {
        self.group_id = group_id;
    }
}

pub(crate) struct TerminalView {
    pub root: gtk::Box,
    pub canvas: gtk::DrawingArea,
    tab_scroll: gtk::ScrolledWindow,
    tab_strip: gtk::Box,
    new_tab_btn: gtk::Button,
    new_tab_icon: gtk::Image,
    shell_menu_btn: gtk::MenuButton,
    shell_menu_icon: gtk::Image,
    shell_menu_box: gtk::Box,
    tabs: RefCell<Vec<TerminalTabState>>,
    groups: RefCell<Vec<TabGroup>>,
    next_group_seq: Cell<u64>,
    active_id: Cell<u64>,
    next_id: Cell<u64>,
    font: RefCell<pango::FontDescription>,
    /// Lines of scrollback each session keeps (`terminal.scrollback_lines`).
    scrollback: Cell<usize>,
    cell: Cell<(f64, f64)>,
    /// Whether every character of the font advances one cell (`i` as wide as `M`).
    monospace: Cell<bool>,
    tabs_signature: RefCell<String>,
    pointer_cursor: Cell<&'static str>,
}

const PAD_X: f64 = 10.0;
const PAD_Y: f64 = 6.0;

impl TerminalView {
    pub fn new(
        cwd: &Path,
        font_family: &str,
        font_size_px: f32,
        scrollback: usize,
        default_label: &str,
    ) -> Self {
        // ---- Terminal tab bar ----
        let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let tab_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        tab_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        tab_scroll.add(&tab_strip);
        tab_scroll.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
        {
            let sw = tab_scroll.clone();
            tab_scroll.connect_scroll_event(move |_, ev| {
                let (dx, dy) = scroll::notches(ev, (60.0, 60.0));
                let dy = if dx.abs() > dy.abs() { dx } else { dy };
                let adj = sw.hadjustment();
                adj.set_value(
                    (adj.value() + dy * 60.0)
                        .clamp(adj.lower(), (adj.upper() - adj.page_size()).max(0.0)),
                );
                glib::Propagation::Stop
            });
        }

        let new_tab_btn = gtk::Button::new();
        let new_tab_icon = gtk::Image::new();
        new_tab_btn.add(&new_tab_icon);
        add_class(&new_tab_btn, "glc-icon");
        new_tab_btn.set_relief(gtk::ReliefStyle::None);
        new_tab_btn.set_can_focus(false);
        new_tab_btn.set_valign(gtk::Align::Center);

        let shell_menu_btn = gtk::MenuButton::new();
        let shell_menu_icon = gtk::Image::new();
        shell_menu_btn.add(&shell_menu_icon);
        add_class(&shell_menu_btn, "glc-icon");
        shell_menu_btn.set_relief(gtk::ReliefStyle::None);
        shell_menu_btn.set_can_focus(false);
        shell_menu_btn.set_valign(gtk::Align::Center);
        let shell_pop = gtk::Popover::new(Some(&shell_menu_btn));
        let shell_menu_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        shell_menu_box.set_size_request(180, -1);
        shell_menu_box.show();
        shell_pop.add(&shell_menu_box);
        shell_menu_btn.set_popover(Some(&shell_pop));

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        add_class(&bar, "glc-term-bar");
        bar.pack_start(&new_tab_btn, false, false, 0);
        bar.pack_start(&shell_menu_btn, false, false, 0);
        bar.pack_start(&tab_scroll, true, true, 2);

        // ---- Active PTY canvas ----
        let canvas = gtk::DrawingArea::new();
        canvas.set_can_focus(true);
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        add_class(&canvas, "glc-terminal");
        canvas.add_events(
            gdk::EventMask::KEY_PRESS_MASK
                | gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK
                | gdk::EventMask::FOCUS_CHANGE_MASK,
        );

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.pack_start(&bar, false, false, 0);
        root.pack_start(&canvas, true, true, 0);

        let view = Self {
            root,
            canvas,
            tab_scroll,
            tab_strip,
            new_tab_btn,
            new_tab_icon,
            shell_menu_btn,
            shell_menu_icon,
            shell_menu_box,
            tabs: RefCell::new(Vec::new()),
            groups: RefCell::new(Vec::new()),
            next_group_seq: Cell::new(1),
            active_id: Cell::new(0),
            next_id: Cell::new(1),
            font: RefCell::new(terminal_font(font_family, font_size_px)),
            scrollback: Cell::new(scrollback),
            cell: Cell::new((7.5, 17.0)),
            monospace: Cell::new(true),
            tabs_signature: RefCell::new(String::new()),
            pointer_cursor: Cell::new(""),
        };
        view.measure();
        view.open_tab_internal(cwd, None, default_label);
        view
    }

    pub fn has_focus(&self) -> bool {
        self.canvas.has_focus()
    }

    /// Switches all terminal tabs to another font; the next draw resizes the active session to
    /// the new cell size, and another tab is resized when it is opened.
    pub fn set_font(&self, family: &str, size_px: f32) {
        *self.font.borrow_mut() = terminal_font(family, size_px);
        self.measure();
        self.canvas.queue_draw();
    }

    /// Keeps `lines` of scrollback in every terminal tab, open and new.
    pub fn set_scrollback(&self, lines: usize) {
        if self.scrollback.replace(lines) == lines {
            return;
        }
        for tab in self.tabs.borrow_mut().iter_mut() {
            if let Some(sess) = tab.session.as_mut() {
                sess.grid_mut().set_max_scrollback(lines);
                tab.scroll_offset = tab.scroll_offset.min(sess.grid().scrollback_len());
            }
        }
        self.canvas.queue_draw();
    }

    fn spawn_session(
        &self,
        profile: &ShellProfile,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Option<PtySession> {
        let mut session = PtySession::spawn(profile, cwd, cols, rows).ok()?;
        session.grid_mut().set_max_scrollback(self.scrollback.get());
        Some(session)
    }

    pub fn focus(&self) {
        self.canvas.grab_focus();
    }

    fn measure(&self) {
        let layout = pango::Layout::new(&self.canvas.pango_context());
        layout.set_font_description(Some(&self.font.borrow()));
        layout.set_text("MMMMMMMMMMMMMMMMMMMM");
        let (w, h) = layout.size();
        let cw = (w as f64 / pango::SCALE as f64 / 20.0).max(4.0);
        let ch = (h as f64 / pango::SCALE as f64 + 2.0).round();
        self.cell.set((cw, ch));
        layout.set_text("iiiiiiiiiiiiiiiiiiii");
        self.monospace
            .set((layout.size().0 - w).abs() < pango::SCALE);
    }

    fn grid_size_for_alloc(&self) -> Option<(u16, u16)> {
        let alloc = self.canvas.allocation();
        if alloc.width() < 40 || alloc.height() < 20 {
            return None;
        }
        let (cw, ch) = self.cell.get();
        let cols = ((alloc.width() as f64 - PAD_X * 2.0) / cw)
            .floor()
            .max(10.0) as u16;
        let rows = ((alloc.height() as f64 - PAD_Y * 2.0) / ch)
            .floor()
            .max(3.0) as u16;
        Some((cols, rows))
    }

    fn cell_at(&self, px: f64, py: f64) -> (usize, usize) {
        let (cw, ch) = self.cell.get();
        let (cols, rows) = self
            .with_active_tab(|t| {
                t.session
                    .as_ref()
                    .map(|s| (s.grid().cols(), s.grid().rows()))
                    .unwrap_or((80, 24))
            })
            .unwrap_or((80, 24));
        let col = ((px - PAD_X) / cw)
            .floor()
            .clamp(0.0, cols.saturating_sub(1) as f64) as usize;
        let row = ((py - PAD_Y) / ch)
            .floor()
            .clamp(0.0, rows.saturating_sub(1) as f64) as usize;
        (col, row)
    }

    /// Maps canvas pixel coordinates `(px, py)` to a stable `(GridPoint, is_alt_screen)`
    /// honoring the active tab's scrollback offset.
    fn grid_point_at(&self, px: f64, py: f64) -> Option<(GridPoint, bool)> {
        let (cw, ch) = self.cell.get();
        self.with_active_tab(|tab| {
            let sess = tab.session.as_ref()?;
            let grid = sess.grid();
            let cols = grid.cols().max(1);
            let rows = grid.rows().max(1);
            let col = ((px - PAD_X) / cw).floor().clamp(0.0, (cols - 1) as f64) as usize;
            let vis_row = ((py - PAD_Y) / ch).floor().clamp(0.0, (rows - 1) as f64) as usize;
            let is_alt = grid.is_alt_screen();
            let eff_offset = if is_alt {
                0
            } else {
                tab.scroll_offset.min(grid.scrollback_len())
            };
            let top = grid.viewport_top_line(eff_offset);
            Some((
                GridPoint {
                    line: top.saturating_add(vis_row as u64),
                    col,
                },
                is_alt,
            ))
        })
        .flatten()
    }

    fn set_pointer_cursor(&self, name: &'static str) {
        if self.pointer_cursor.get() == name {
            return;
        }
        self.pointer_cursor.set(name);
        if let Some(win) = self.canvas.window() {
            let cur = gdk::Cursor::from_name(&win.display(), name);
            win.set_cursor(cur.as_ref());
        }
    }

    /// Returns the currently selected text in the active tab, if any.
    fn selected_text(&self) -> Option<String> {
        self.with_active_tab(|tab| {
            let sel = tab.selection?;
            let sess = tab.session.as_ref()?;
            let txt = sess.grid().extract_selection(&sel);
            if txt.is_empty() {
                None
            } else {
                Some(txt)
            }
        })
        .flatten()
    }

    fn has_selection(&self) -> bool {
        self.selected_text().is_some()
    }

    /// Copies the active terminal selection into `CLIPBOARD` (and `PRIMARY`), optionally
    /// clearing the selection afterwards (used by smart `Ctrl+C`).
    fn copy_selection(&self, app: &Rc<App>, clear_after: bool) -> bool {
        let Some(txt) = self.selected_text() else {
            return false;
        };
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&txt);
        gtk::Clipboard::get(&gdk::SELECTION_PRIMARY).set_text(&txt);
        if clear_after {
            self.with_active_tab_mut(|tab| {
                tab.selection = None;
                tab.selection_pending = None;
                tab.selecting = false;
            });
            self.canvas.queue_draw();
        }
        app.state.borrow_mut().status_message = app.t("ui-terminal-copied");
        app.refresh_status();
        true
    }

    /// Syncs the active selection to the Linux X11/Wayland `PRIMARY` buffer (middle-click paste).
    fn sync_primary_selection(&self) {
        if let Some(txt) = self.selected_text() {
            gtk::Clipboard::get(&gdk::SELECTION_PRIMARY).set_text(&txt);
        }
    }

    fn clear_selection(&self) {
        let had = self
            .with_active_tab_mut(|tab| {
                let changed = tab.selection.is_some() || tab.selection_pending.is_some();
                tab.selection = None;
                tab.selection_pending = None;
                tab.selecting = false;
                changed
            })
            .unwrap_or(false);
        if had {
            self.canvas.queue_draw();
        }
    }

    fn select_all(&self) {
        let changed = self
            .with_active_tab_mut(|tab| {
                let sel = tab
                    .session
                    .as_ref()
                    .and_then(|s| s.grid().select_all_selection());
                tab.selection = sel;
                tab.selection_pending = None;
                tab.selecting = false;
                sel.is_some()
            })
            .unwrap_or(false);
        if changed {
            self.sync_primary_selection();
            self.canvas.queue_draw();
        }
    }

    fn unique_title(tabs: &[TerminalTabState], base: &str) -> String {
        if !tabs
            .iter()
            .any(|t| t.display_title() == base || t.title == base)
        {
            return base.to_string();
        }
        let mut n = 2usize;
        loop {
            let candidate = format!("{base} ({n})");
            if !tabs
                .iter()
                .any(|t| t.display_title() == candidate || t.title == candidate)
            {
                return candidate;
            }
            n += 1;
        }
    }

    fn normalize_tabs(&self) {
        let mut tabs = self.tabs.borrow_mut();
        let mut groups = self.groups.borrow_mut();
        normalize_tab_order(&mut tabs, &mut groups, &mut []);
    }

    fn open_tab_internal(
        &self,
        cwd: &Path,
        profile: Option<ShellProfile>,
        base_title: &str,
    ) -> u64 {
        let (cols, rows) = self.grid_size_for_alloc().unwrap_or((120, 28));
        let chosen = profile.or_else(|| detect_shell_profiles().into_iter().next());
        let session = chosen
            .as_ref()
            .and_then(|prof| self.spawn_session(prof, cwd, cols, rows));
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        {
            let mut tabs = self.tabs.borrow_mut();
            let title = Self::unique_title(&tabs, base_title);
            tabs.push(TerminalTabState {
                id,
                title,
                custom_title: None,
                pinned: false,
                group_id: None,
                cwd: cwd.to_path_buf(),
                profile: chosen,
                session,
                scroll_offset: 0,
                scroll_accum: 0.0,
                wheel_accum: 0.0,
                exited: false,
                pressed_button: None,
                last_mouse_cell: None,
                selection: None,
                selection_pending: None,
                selecting: false,
                selection_press_px: (0.0, 0.0),
                selection_pointer_px: (0.0, 0.0),
            });
        }
        self.active_id.set(id);
        self.tabs_signature.borrow_mut().clear();
        self.canvas.queue_draw();
        id
    }

    /// Opens a new terminal tab in `cwd` using the default (or selected) shell and refreshes UI.
    pub fn open_tab(
        self_app: &Rc<App>,
        cwd: &Path,
        profile: Option<ShellProfile>,
        title: Option<&str>,
    ) {
        let label = match title {
            Some(t) => t.to_string(),
            None => match &profile {
                Some(p) => p.name.clone(),
                None => self_app.t("ui-terminal-local"),
            },
        };
        self_app.terminal.open_tab_internal(cwd, profile, &label);
        refresh_tabs(self_app);
        self_app.terminal.focus();
    }

    /// Opens a new terminal tab directly in `dir` (used by Project View "Open In → Terminal").
    pub fn open_tab_in(&self, app: &Rc<App>, dir: &Path) {
        let label = dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| app.t("ui-terminal-local"));
        self.open_tab_internal(dir, None, &label);
        refresh_tabs(app);
        self.focus();
    }

    /// Opens a live PTY terminal tab executing an arbitrary interactive program (e.g.
    /// `docker exec -it`, `docker logs -f`, `claude`, `codex`, `agy`), switches to the
    /// Terminal bottom tool window, and returns the new tab ID.
    pub fn open_command_tab(
        self_app: &Rc<App>,
        cwd: &Path,
        program: &str,
        args: Vec<String>,
        env: std::collections::BTreeMap<String, String>,
        title: &str,
    ) -> u64 {
        let profile = ShellProfile {
            id: format!("cmd-{program}"),
            name: title.to_string(),
            kind: glcode_terminal::ShellKind::Sh,
            program: program.to_string(),
            args,
            env,
        };
        let id = self_app
            .terminal
            .open_tab_internal(cwd, Some(profile), title);
        refresh_tabs(self_app);
        self_app.show_bottom(super::BottomTool::Terminal, true);
        self_app.terminal.focus();
        id
    }

    /// Activates an existing terminal tab by ID and focuses the Terminal panel.
    pub fn focus_tab_by_id(&self, app: &Rc<App>, id: u64) -> bool {
        let exists = self.tabs.borrow().iter().any(|t| t.id == id);
        if !exists {
            return false;
        }
        self.activate_tab(app, id);
        app.show_bottom(super::BottomTool::Terminal, true);
        self.focus();
        true
    }

    /// Writes bytes directly to the PTY stdin of a specific terminal tab (used by AI Agents
    /// quick-context actions to send files/selections/problems into a live agent session).
    pub fn write_to_tab(&self, id: u64, data: &[u8]) -> bool {
        let mut tabs = self.tabs.borrow_mut();
        if let Some(tab) = tabs.iter_mut().find(|t| t.id == id) {
            if let Some(ref mut sess) = tab.session {
                return sess.write_input(data).is_ok();
            }
        }
        false
    }

    /// Resets all tabs for a newly opened workspace project.
    pub fn reset_for_workspace(&self, app: &Rc<App>, cwd: &Path) {
        {
            let mut tabs = self.tabs.borrow_mut();
            for tab in tabs.iter_mut() {
                if let Some(ref mut sess) = tab.session {
                    let _ = sess.kill();
                }
            }
            tabs.clear();
        }
        self.groups.borrow_mut().clear();
        self.next_group_seq.set(1);
        let local = app.t("ui-terminal-local");
        self.open_tab_internal(cwd, None, &local);
        refresh_tabs(app);
    }

    fn activate_tab(&self, app: &Rc<App>, id: u64) {
        let group_to_expand = {
            let tabs = self.tabs.borrow();
            let Some(tab) = tabs.iter().find(|t| t.id == id) else {
                return;
            };
            tab.group_id.clone()
        };
        if let Some(gid) = group_to_expand {
            if let Some(g) = self.groups.borrow_mut().iter_mut().find(|g| g.id == gid) {
                g.collapsed = false;
            }
        }
        self.active_id.set(id);
        if let Some((cols, rows)) = self.grid_size_for_alloc() {
            self.with_active_tab_mut(|t| {
                if let Some(ref mut sess) = t.session {
                    let g = sess.grid();
                    if g.cols() != cols as usize || g.rows() != rows as usize {
                        let _ = sess.resize(cols, rows);
                    }
                }
            });
        }
        refresh_tabs(app);
        self.canvas.queue_draw();
        self.focus();
    }

    pub(crate) fn move_tab(
        &self,
        app: &Rc<App>,
        from_id: u64,
        target_id: Option<u64>,
        after: bool,
    ) {
        if target_id == Some(from_id) {
            return;
        }
        let moved = {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            let len = tabs.len();
            if len == 0 {
                false
            } else if let Some(from_idx) = tabs.iter().position(|t| t.id == from_id) {
                let (to_idx, adopt) =
                    match target_id.and_then(|tid| tabs.iter().position(|t| t.id == tid)) {
                        Some(target_idx) => (
                            compute_tab_drop_index(from_idx, target_idx, after, len),
                            Some(tabs[target_idx].group_id.clone()),
                        ),
                        None => (len - 1, Some(None)),
                    };
                move_tab_with_groups(&mut tabs, &mut groups, from_idx, to_idx, adopt, &mut [])
            } else {
                false
            }
        };
        if moved {
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn rename_tab_prompt(&self, app: &Rc<App>, id: u64) {
        let Some(current) = self
            .tabs
            .borrow()
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.display_title().to_string())
        else {
            return;
        };
        let (l10n, title, hint) = {
            let wb = app.state.borrow();
            (
                wb.l10n.clone(),
                wb.l10n.t("ui-terminal-rename"),
                wb.l10n.t("ui-terminal-rename-hint"),
            )
        };
        if let Some(raw) =
            tab_groups::prompt_text_dialog(&app.window, &l10n, &title, &hint, &current, true)
        {
            let cleaned = raw.trim();
            if let Some(tab) = self.tabs.borrow_mut().iter_mut().find(|t| t.id == id) {
                tab.custom_title = (!cleaned.is_empty()).then(|| cleaned.to_string());
            }
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn toggle_pin_tab(&self, app: &Rc<App>, id: u64) {
        let changed = {
            let mut tabs = self.tabs.borrow_mut();
            if let Some(tab) = tabs.iter_mut().find(|t| t.id == id) {
                tab.pinned = !tab.pinned;
                true
            } else {
                false
            }
        };
        if changed {
            self.normalize_tabs();
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn prompt_new_group(&self, app: &Rc<App>, id: u64) {
        let (l10n, title, color_default) = {
            let wb = app.state.borrow();
            (
                wb.l10n.clone(),
                wb.l10n.t("tab-group-title"),
                default_group_color(self.groups.borrow().len()).to_string(),
            )
        };
        if let Some((name, color)) =
            tab_groups::prompt_group_dialog(&app.window, &l10n, &title, "", &color_default)
        {
            let seq = self.next_group_seq.get();
            self.next_group_seq.set(seq + 1);
            let gid = format!("tg{seq}");
            let final_name = if name.trim().is_empty() {
                format!("Group {seq}")
            } else {
                name.trim().to_string()
            };
            {
                let mut tabs = self.tabs.borrow_mut();
                let mut groups = self.groups.borrow_mut();
                if let Some(idx) = tabs.iter().position(|t| t.id == id) {
                    groups.push(TabGroup {
                        id: gid.clone(),
                        name: final_name,
                        color,
                        collapsed: false,
                    });
                    assign_tab_to_group(&mut tabs, &mut groups, idx, &gid, &mut []);
                }
            }
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn assign_to_group(&self, app: &Rc<App>, id: u64, gid: &str) {
        let ok = {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            tabs.iter()
                .position(|t| t.id == id)
                .is_some_and(|idx| assign_tab_to_group(&mut tabs, &mut groups, idx, gid, &mut []))
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn remove_from_group(&self, app: &Rc<App>, id: u64) {
        let ok = {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            tabs.iter()
                .position(|t| t.id == id)
                .is_some_and(|idx| remove_tab_from_group(&mut tabs, &mut groups, idx, &mut []))
        };
        if ok {
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn rename_group_prompt(&self, app: &Rc<App>, gid: &str) {
        let Some(current) = self
            .groups
            .borrow()
            .iter()
            .find(|g| g.id == gid)
            .map(|g| g.name.clone())
        else {
            return;
        };
        let (l10n, title, hint) = {
            let wb = app.state.borrow();
            (
                wb.l10n.clone(),
                wb.l10n.t("tab-group-rename"),
                wb.l10n.t("tab-group-name-hint"),
            )
        };
        if let Some(new_name) =
            tab_groups::prompt_text_dialog(&app.window, &l10n, &title, &hint, &current, false)
        {
            if let Some(g) = self.groups.borrow_mut().iter_mut().find(|g| g.id == gid) {
                g.name = new_name;
            }
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn recolor_group(&self, app: &Rc<App>, gid: &str, color: &str) {
        let changed = {
            let mut groups = self.groups.borrow_mut();
            if let Some(g) = groups.iter_mut().find(|g| g.id == gid) {
                g.color = color.to_string();
                true
            } else {
                false
            }
        };
        if changed {
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn toggle_group_collapsed(&self, app: &Rc<App>, gid: &str) {
        let changed = {
            let mut groups = self.groups.borrow_mut();
            if let Some(g) = groups.iter_mut().find(|g| g.id == gid) {
                g.collapsed = !g.collapsed;
                true
            } else {
                false
            }
        };
        if changed {
            self.tabs_signature.borrow_mut().clear();
            refresh_tabs(app);
        }
    }

    fn ungroup(&self, app: &Rc<App>, gid: &str) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            for tab in tabs.iter_mut() {
                if tab.group_id.as_deref() == Some(gid) {
                    tab.group_id = None;
                }
            }
            groups.retain(|g| g.id != gid);
            normalize_tab_order(&mut tabs, &mut groups, &mut []);
        }
        self.tabs_signature.borrow_mut().clear();
        refresh_tabs(app);
    }

    fn close_group(&self, app: &Rc<App>, gid: &str) {
        let need_fresh = {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            for tab in tabs.iter_mut() {
                if tab.group_id.as_deref() == Some(gid) {
                    if let Some(ref mut sess) = tab.session {
                        let _ = sess.kill();
                    }
                }
            }
            tabs.retain(|t| t.group_id.as_deref() != Some(gid));
            groups.retain(|g| g.id != gid);
            normalize_tab_order(&mut tabs, &mut groups, &mut []);
            if tabs.is_empty() {
                true
            } else {
                if !tabs.iter().any(|t| t.id == self.active_id.get()) {
                    self.active_id.set(tabs[0].id);
                }
                false
            }
        };
        self.finish_after_tab_removal(app, need_fresh);
    }

    fn close_unpinned_tabs(&self, app: &Rc<App>) {
        let need_fresh = {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            for tab in tabs.iter_mut() {
                if !tab.pinned {
                    if let Some(ref mut sess) = tab.session {
                        let _ = sess.kill();
                    }
                }
            }
            tabs.retain(|t| t.pinned);
            normalize_tab_order(&mut tabs, &mut groups, &mut []);
            if tabs.is_empty() {
                true
            } else {
                if !tabs.iter().any(|t| t.id == self.active_id.get()) {
                    self.active_id.set(tabs[0].id);
                }
                false
            }
        };
        self.finish_after_tab_removal(app, need_fresh);
    }

    fn finish_after_tab_removal(&self, app: &Rc<App>, need_fresh: bool) {
        if need_fresh {
            let root = app.state.borrow().workspace_root.clone();
            let local = app.t("ui-terminal-local");
            self.open_tab_internal(&root, None, &local);
        } else if let Some((cols, rows)) = self.grid_size_for_alloc() {
            self.with_active_tab_mut(|t| {
                if let Some(ref mut sess) = t.session {
                    let g = sess.grid();
                    if g.cols() != cols as usize || g.rows() != rows as usize {
                        let _ = sess.resize(cols, rows);
                    }
                }
            });
        }
        self.tabs_signature.borrow_mut().clear();
        refresh_tabs(app);
        self.canvas.queue_draw();
        self.focus();
    }

    fn cycle_tab(&self, app: &Rc<App>, delta: i32) -> bool {
        let next_id = {
            let tabs = self.tabs.borrow();
            if tabs.len() <= 1 {
                return false;
            }
            let cur = tabs
                .iter()
                .position(|t| t.id == self.active_id.get())
                .unwrap_or(0) as i32;
            let next = (cur + delta).rem_euclid(tabs.len() as i32) as usize;
            tabs[next].id
        };
        self.activate_tab(app, next_id);
        true
    }

    fn close_tab(&self, app: &Rc<App>, id: u64) {
        let need_fresh = {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            let Some(pos) = tabs.iter().position(|t| t.id == id) else {
                return;
            };
            let mut removed = tabs.remove(pos);
            if let Some(ref mut sess) = removed.session {
                let _ = sess.kill();
            }
            normalize_tab_order(&mut tabs, &mut groups, &mut []);
            if tabs.is_empty() {
                true
            } else {
                if self.active_id.get() == id {
                    let next_idx = pos.min(tabs.len() - 1);
                    self.active_id.set(tabs[next_idx].id);
                }
                false
            }
        };
        self.finish_after_tab_removal(app, need_fresh);
    }

    fn close_other_tabs(&self, app: &Rc<App>, keep_id: u64) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let mut groups = self.groups.borrow_mut();
            for tab in tabs.iter_mut() {
                if tab.id != keep_id && !tab.pinned {
                    if let Some(ref mut sess) = tab.session {
                        let _ = sess.kill();
                    }
                }
            }
            tabs.retain(|t| t.id == keep_id || t.pinned);
            normalize_tab_order(&mut tabs, &mut groups, &mut []);
        }
        self.active_id.set(keep_id);
        self.tabs_signature.borrow_mut().clear();
        refresh_tabs(app);
        self.canvas.queue_draw();
        self.focus();
    }

    fn restart_tab(&self, app: &Rc<App>, id: u64) {
        let (cols, rows) = self.grid_size_for_alloc().unwrap_or((120, 28));
        {
            let mut tabs = self.tabs.borrow_mut();
            if let Some(tab) = tabs.iter_mut().find(|t| t.id == id) {
                if let Some(ref mut sess) = tab.session {
                    let _ = sess.kill();
                }
                let prof = tab
                    .profile
                    .clone()
                    .or_else(|| detect_shell_profiles().into_iter().next());
                tab.session = prof
                    .as_ref()
                    .and_then(|p| self.spawn_session(p, &tab.cwd, cols, rows));
                tab.profile = prof;
                tab.exited = false;
                tab.scroll_offset = 0;
                tab.scroll_accum = 0.0;
                tab.wheel_accum = 0.0;
                tab.pressed_button = None;
                tab.last_mouse_cell = None;
                tab.selection = None;
                tab.selection_pending = None;
                tab.selecting = false;
            }
        }
        self.tabs_signature.borrow_mut().clear();
        refresh_tabs(app);
        self.canvas.queue_draw();
        self.focus();
    }

    fn clear_active(&self) {
        self.with_active_tab_mut(|tab| {
            if let Some(ref mut sess) = tab.session {
                let _ = sess.write_input(b"\x0c");
                tab.scroll_offset = 0;
                tab.selection = None;
                tab.selection_pending = None;
                tab.selecting = false;
            }
        });
        self.canvas.queue_draw();
    }

    fn with_active_tab<R>(&self, f: impl FnOnce(&TerminalTabState) -> R) -> Option<R> {
        let tabs = self.tabs.borrow();
        let active = self.active_id.get();
        let tab = tabs
            .iter()
            .find(|t| t.id == active)
            .or_else(|| tabs.first())?;
        Some(f(tab))
    }

    fn with_active_tab_mut<R>(&self, f: impl FnOnce(&mut TerminalTabState) -> R) -> Option<R> {
        let mut tabs = self.tabs.borrow_mut();
        let active = self.active_id.get();
        let idx = tabs
            .iter()
            .position(|t| t.id == active)
            .or_else(|| (!tabs.is_empty()).then_some(0))?;
        Some(f(&mut tabs[idx]))
    }

    pub(crate) fn write(&self, bytes: &[u8]) {
        self.with_active_tab_mut(|tab| {
            if let Some(ref mut sess) = tab.session {
                let _ = sess.write_input(bytes);
            }
            tab.scroll_offset = 0;
        });
    }

    fn paste_text(&self, text: &str) {
        let encoded = self.with_active_tab(|tab| {
            tab.session
                .as_ref()
                .map(|s| s.grid().encode_paste(text))
                .unwrap_or_else(|| text.as_bytes().to_vec())
        });
        if let Some(bytes) = encoded {
            self.write(&bytes);
        }
    }

    /// Re-tints terminal bar icons and refreshes tabs when theme or scale changes.
    pub fn apply_icons(&self, app: &Rc<App>) {
        let scale = app.window.scale_factor();
        let muted = app.state.borrow().theme.ui.text_muted.clone();
        set_icon(&self.new_tab_icon, IconId::Plus, &muted, 14, scale);
        set_icon(
            &self.shell_menu_icon,
            IconId::ChevronDown,
            &muted,
            12,
            scale,
        );
        self.tabs_signature.borrow_mut().clear();
        refresh_tabs(app);
    }

    /// Updates localized tooltips, shell profile menu, and default tab label.
    pub fn apply_labels(&self, app: &Rc<App>) {
        let new_tip = app.tip_with_shortcut("ui-terminal-new-tab", "glcode.newTerminalTab");
        let shell_tip = app.t("ui-terminal-shell-menu");
        self.new_tab_btn.set_tooltip_text(Some(&new_tip));
        self.shell_menu_btn.set_tooltip_text(Some(&shell_tip));
        rebuild_shell_menu(app);
        self.tabs_signature.borrow_mut().clear();
        refresh_tabs(app);
    }

    fn draw(&self, theme: &Theme, cr: &cairo::Context, restart_hint: &str, unavailable: &str) {
        let ui = &theme.ui;
        let bg = Rgb::hex(&ui.panel_bg);
        let fg = Rgb::hex(&ui.text_primary);
        bg.set(cr);
        let _ = cr.paint();
        let sc = self.canvas.style_context();
        let (cw, ch) = self.cell.get();

        // Keep active PTY sized to the widget allocation.
        if let Some((cols, rows)) = self.grid_size_for_alloc() {
            self.with_active_tab_mut(|tab| {
                if let Some(ref mut sess) = tab.session {
                    let g = sess.grid();
                    if g.cols() != cols as usize || g.rows() != rows as usize {
                        let _ = sess.resize(cols, rows);
                    }
                }
            });
        }

        let tabs = self.tabs.borrow();
        let active = self.active_id.get();
        let Some(tab) = tabs
            .iter()
            .find(|t| t.id == active)
            .or_else(|| tabs.first())
        else {
            let layout = self.plain_layout(unavailable, Rgb::hex(&ui.text_muted));
            gtk::render_layout(&sc, cr, PAD_X, PAD_Y, &layout);
            return;
        };
        let Some(sess) = tab.session.as_ref() else {
            let layout = self.plain_layout(unavailable, Rgb::hex(&ui.text_muted));
            gtk::render_layout(&sc, cr, PAD_X, PAD_Y, &layout);
            return;
        };
        let grid = sess.grid();
        let palette = ansi_palette(theme);
        let is_alt = grid.is_alt_screen();
        let eff_offset = if is_alt {
            0
        } else {
            tab.scroll_offset.min(grid.scrollback_len())
        };
        let top_line = grid.viewport_top_line(eff_offset);
        let sel_bg = Rgb::hex(&ui.selection_bg);
        let active_sel = tab.selection.filter(|s| s.alt_screen == is_alt);

        for row in 0..grid.rows() {
            let y = PAD_Y + row as f64 * ch;
            let stable_line = top_line.saturating_add(row as u64);
            let sel_range = active_sel.and_then(|s| grid.selection_col_range(&s, stable_line));
            let Some(row_cells) = grid.viewport_row_cells(eff_offset, row) else {
                continue;
            };
            // The row is drawn as text runs. A wide character (CJK, emoji) gets a run of its
            // own at its column: fallback fonts do not advance exactly two cells, and the text
            // after it must stay on the grid the program laid it out on.
            let mut runs: Vec<TextRun> = Vec::new();
            let mut run = TextRun::at(0);
            let mut blocks: Vec<(usize, char, Rgb)> = Vec::new();
            for col in 0..grid.cols() {
                let cell = row_cells.get(col);
                let ch_val = cell.map(|c| c.ch).unwrap_or(' ');
                let st = cell.map(|c| c.style).unwrap_or_default();
                let spacer = cell.is_some_and(|c| c.spacer);
                let wide = cell.is_some_and(|c| c.is_wide());
                if wide || spacer {
                    // A wide character starts a run of its own; the run after it starts after
                    // its spacer.
                    let next = if spacer { col + 1 } else { col };
                    let done = std::mem::replace(&mut run, TextRun::at(next));
                    if !done.cells.is_empty() {
                        runs.push(done);
                    }
                }
                let (mut cfg, mut cbg) = (st.fg, st.bg);
                if st.inverse {
                    std::mem::swap(&mut cfg, &mut cbg);
                }
                let fg_rgb = resolve(cfg, &palette, if st.inverse { bg } else { fg }, st.bold);
                let text_rgb = if st.dim { fg_rgb.mix(bg, 0.4) } else { fg_rgb };
                let bg_rgb = match cbg {
                    AnsiColor::Default if st.inverse => Some(fg),
                    AnsiColor::Default => None,
                    other => Some(resolve(other, &palette, bg, false)),
                };
                let x = PAD_X + col as f64 * cw;
                let is_selected = sel_range.is_some_and(|(c0, c1)| col >= c0 && col <= c1);
                if let Some(cb) = bg_rgb {
                    cb.set(cr);
                    cr.rectangle(x, y, cw + 0.5, ch);
                    let _ = cr.fill();
                }
                if is_selected {
                    if bg_rgb.is_some() {
                        sel_bg.set_alpha(cr, 0.78);
                    } else {
                        sel_bg.set(cr);
                    }
                    cr.rectangle(x, y, cw + 0.5, ch);
                    let _ = cr.fill();
                }
                if spacer {
                    continue;
                }
                let block = block_element(ch_val).is_some();
                if block {
                    blocks.push((col, ch_val, text_rgb));
                }
                let look = TextLook {
                    color: (text_rgb != fg).then_some(text_rgb),
                    bold: st.bold,
                    italic: st.italic,
                    underline: st.underline,
                };
                let shown = if ch_val == '\0' || block { ' ' } else { ch_val };
                run.cells.push((shown, look));
            }
            if !run.cells.is_empty() {
                runs.push(run);
            }
            // Over the backgrounds of the whole row, which reach into the next cell.
            for (col, c, color) in blocks {
                let (left, right) = (PAD_X + col as f64 * cw, PAD_X + (col + 1) as f64 * cw);
                draw_block_element(cr, c, color, (left, y, right, y + ch));
            }
            let font = self.font.borrow();
            let monospace = self.monospace.get();
            for run in runs {
                if run.cells.iter().all(is_blank) {
                    continue;
                }
                let x = PAD_X + run.col as f64 * cw;
                if run.cells.len() == 1 {
                    let layout = self.text_layout(&run.cells, fg, &font);
                    gtk::render_layout(&sc, cr, x, y + 1.0, &layout);
                    continue;
                }
                // A character the terminal font lacks comes from a fallback font that does not
                // advance one cell, and in a proportional font hardly any character does. Drawn
                // in one layout, the text after such a glyph would leave its cells and a
                // selection would not cover what it shows. Pango gives a fallback glyph a run
                // of its own, so runs that fill their cells are drawn as they are and the
                // others character by character, each in its own cell.
                let parts = if monospace {
                    let layout = self.text_layout(&run.cells, fg, &font);
                    let parts = grid_parts(&layout, &run.cells, cw);
                    // Each run may be off by less than the tolerance; together they must not be.
                    let width = layout.size().0 as f64 / pango::SCALE as f64;
                    let whole = (width - run.cells.len() as f64 * cw).abs() < 0.5;
                    if whole && parts.iter().all(|(_, fits)| *fits) {
                        gtk::render_layout(&sc, cr, x, y + 1.0, &layout);
                        continue;
                    }
                    parts
                } else {
                    vec![(0..run.cells.len(), false)]
                };
                for (part, fits) in parts {
                    let cells = &run.cells[part.clone()];
                    let part_x = x + part.start as f64 * cw;
                    if fits {
                        if !cells.iter().all(is_blank) {
                            let layout = self.text_layout(cells, fg, &font);
                            gtk::render_layout(&sc, cr, part_x, y + 1.0, &layout);
                        }
                        continue;
                    }
                    for (i, cell) in cells.iter().enumerate() {
                        if !is_blank(cell) {
                            let layout = self.text_layout(std::slice::from_ref(cell), fg, &font);
                            gtk::render_layout(&sc, cr, part_x + i as f64 * cw, y + 1.0, &layout);
                        }
                    }
                }
            }
        }

        if eff_offset > 0 {
            let badge = self.plain_layout(&format!("↑ {eff_offset}"), Rgb::hex(&ui.accent));
            let (bw, _) = badge.pixel_size();
            let w = self.canvas.allocated_width() as f64;
            gtk::render_layout(&sc, cr, w - bw as f64 - PAD_X, PAD_Y, &badge);
        }

        // Cursor (respect DECTCEM `?25l` hidden cursor used by htop/vim/etc.)
        if eff_offset == 0 && grid.cursor_visible() && !tab.exited {
            let accent = Rgb::hex(&ui.accent);
            let (row, col, width) = grid.cursor_cells();
            let cx = PAD_X + col as f64 * cw;
            let cy = PAD_Y + row as f64 * ch;
            let w = width as f64 * cw;
            if self.canvas.has_focus() {
                accent.set_alpha(cr, 0.75);
                cr.rectangle(cx, cy, w, ch);
                let _ = cr.fill();
            } else {
                accent.set_alpha(cr, 0.8);
                cr.set_line_width(1.0);
                cr.rectangle(cx + 0.5, cy + 0.5, w - 1.0, ch - 1.0);
                let _ = cr.stroke();
            }
        }

        if tab.exited {
            let hint = self.plain_layout(restart_hint, Rgb::hex(&ui.warning));
            let h = self.canvas.allocated_height() as f64;
            gtk::render_layout(&sc, cr, PAD_X, h - ch - PAD_Y, &hint);
        }
    }

    fn plain_layout(&self, text: &str, color: Rgb) -> pango::Layout {
        let layout = self.canvas.create_pango_layout(Some(text));
        layout.set_font_description(Some(&self.font.borrow()));
        let attrs = pango::AttrList::new();
        let (r, g, b) = color.to_pango();
        attrs.insert(pango::AttrColor::new_foreground(r, g, b));
        layout.set_attributes(Some(&attrs));
        layout
    }

    /// A layout of `cells` in the terminal font: `fg` unless a cell has a colour of its own.
    fn text_layout(
        &self,
        cells: &[(char, TextLook)],
        fg: Rgb,
        font: &pango::FontDescription,
    ) -> pango::Layout {
        let mut text = String::with_capacity(cells.len());
        let attrs = pango::AttrList::new();
        let (r, g, b) = fg.to_pango();
        attrs.insert(pango::AttrColor::new_foreground(r, g, b));
        for &(c, look) in cells {
            let start = text.len() as u32;
            text.push(c);
            let end = text.len() as u32;
            let add = |mut attr: pango::Attribute| {
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            };
            if let Some(color) = look.color {
                let (r, g, b) = color.to_pango();
                add(pango::AttrColor::new_foreground(r, g, b).upcast());
            }
            if look.bold {
                add(pango::AttrInt::new_weight(pango::Weight::Bold).upcast());
            }
            if look.italic {
                add(pango::AttrInt::new_style(pango::Style::Italic).upcast());
            }
            if look.underline {
                add(pango::AttrInt::new_underline(pango::Underline::Single).upcast());
            }
        }
        let layout = self.canvas.create_pango_layout(Some(&text));
        layout.set_font_description(Some(font));
        layout.set_attributes(Some(&attrs));
        layout
    }
}

/// How a cell's character is drawn where it differs from plain text.
#[derive(Clone, Copy)]
struct TextLook {
    /// `None` for the default foreground.
    color: Option<Rgb>,
    bold: bool,
    italic: bool,
    underline: bool,
}

/// Characters of consecutive cells drawn together, starting at column `col`. Spacers of wide
/// characters are left out, so the `i`-th character sits in column `col + i`.
struct TextRun {
    col: usize,
    cells: Vec<(char, TextLook)>,
}

/// A cell that draws nothing: a space without an underline.
fn is_blank(&(c, look): &(char, TextLook)) -> bool {
    c == ' ' && !look.underline
}

impl TextRun {
    fn at(col: usize) -> Self {
        Self {
            col,
            cells: Vec::new(),
        }
    }
}

/// Splits the cells of `layout` by its runs (Pango starts one where the font or the look
/// changes): the cells of each run and whether the run advances exactly its cells.
fn grid_parts(
    layout: &pango::Layout,
    cells: &[(char, TextLook)],
    cw: f64,
) -> Vec<(std::ops::Range<usize>, bool)> {
    let starts: Vec<usize> = cells
        .iter()
        .scan(0, |byte, (c, _)| {
            let start = *byte;
            *byte += c.len_utf8();
            Some(start)
        })
        .collect();
    let cell_at = |byte: i32| starts.partition_point(|&s| s < byte as usize);
    let mut parts = Vec::new();
    let mut iter = layout.iter();
    loop {
        if let Some(run) = iter.run_readonly() {
            let item = run.item();
            let part = cell_at(item.offset())..cell_at(item.offset() + item.length());
            let width = iter.run_extents().1.width() as f64 / pango::SCALE as f64;
            let fits = (width - part.len() as f64 * cw).abs() < 0.5;
            parts.push((part, fits));
        }
        if !iter.next_run() {
            break;
        }
    }
    parts
}

/// The rectangles of a block element (U+2580–U+259F) in eighths of its cell, `[x0, y0, x1, y1]`
/// from the top left, and the opacity to fill them with (below 1 for the shades `░▒▓`).
#[rustfmt::skip]
fn block_element(c: char) -> Option<(&'static [[u8; 4]], f64)> {
    const UPPER: [u8; 4] = [0, 0, 8, 4];
    const LOWER: [u8; 4] = [0, 4, 8, 8];
    const UL: [u8; 4] = [0, 0, 4, 4];
    const UR: [u8; 4] = [4, 0, 8, 4];
    const LL: [u8; 4] = [0, 4, 4, 8];
    const LR: [u8; 4] = [4, 4, 8, 8];
    const FULL: [u8; 4] = [0, 0, 8, 8];
    let rects: &'static [[u8; 4]] = match c {
        '▀' => &[UPPER],
        '▁' => &[[0, 7, 8, 8]],
        '▂' => &[[0, 6, 8, 8]],
        '▃' => &[[0, 5, 8, 8]],
        '▄' => &[LOWER],
        '▅' => &[[0, 3, 8, 8]],
        '▆' => &[[0, 2, 8, 8]],
        '▇' => &[[0, 1, 8, 8]],
        '█' => &[FULL],
        '▉' => &[[0, 0, 7, 8]],
        '▊' => &[[0, 0, 6, 8]],
        '▋' => &[[0, 0, 5, 8]],
        '▌' => &[[0, 0, 4, 8]],
        '▍' => &[[0, 0, 3, 8]],
        '▎' => &[[0, 0, 2, 8]],
        '▏' => &[[0, 0, 1, 8]],
        '▐' => &[[4, 0, 8, 8]],
        '░' => return Some((&[FULL], 0.25)),
        '▒' => return Some((&[FULL], 0.5)),
        '▓' => return Some((&[FULL], 0.75)),
        '▔' => &[[0, 0, 8, 1]],
        '▕' => &[[7, 0, 8, 8]],
        '▖' => &[LL],
        '▗' => &[LR],
        '▘' => &[UL],
        '▙' => &[LOWER, UL],
        '▚' => &[UL, LR],
        '▛' => &[UPPER, LL],
        '▜' => &[UPPER, LR],
        '▝' => &[UR],
        '▞' => &[UR, LL],
        '▟' => &[LOWER, UR],
        _ => return None,
    };
    Some((rects, 1.0))
}

/// Fills a block element's shape in its cell `(left, top, right, bottom)`. The font's glyphs
/// leave gaps between rows (the cell is taller than the text) and may come from a fallback font
/// that does not advance one cell, which breaks up QR codes and bars drawn with `█▀▄`.
fn draw_block_element(cr: &cairo::Context, c: char, color: Rgb, cell: (f64, f64, f64, f64)) {
    let Some((rects, alpha)) = block_element(c) else {
        return;
    };
    // Edges on whole pixels, so neighbouring cells meet without seams.
    let (left, top, right, bottom) = (
        cell.0.round(),
        cell.1.round(),
        cell.2.round(),
        cell.3.round(),
    );
    let at = |from: f64, to: f64, eighths: u8| from + ((to - from) * eighths as f64 / 8.0).round();
    color.set_alpha(cr, alpha);
    for &[x0, y0, x1, y1] in rects {
        let (rx, ry) = (at(left, right, x0), at(top, bottom, y0));
        cr.rectangle(rx, ry, at(left, right, x1) - rx, at(top, bottom, y1) - ry);
    }
    let _ = cr.fill();
}

fn rebuild_shell_menu(app: &Rc<App>) {
    let box_w = &app.terminal.shell_menu_box;
    for child in box_w.children() {
        box_w.remove(&child);
    }
    let scale = app.window.scale_factor();
    let muted = app.state.borrow().theme.ui.text_muted.clone();
    let profiles = detect_shell_profiles();
    for prof in profiles {
        let btn = gtk::Button::new();
        btn.set_relief(gtk::ReliefStyle::None);
        btn.set_can_focus(false);
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        h.pack_start(
            &icon_image(IconId::Terminal, &muted, 13, scale),
            false,
            false,
            0,
        );
        let lbl = gtk::Label::new(Some(&prof.name));
        lbl.set_halign(gtk::Align::Start);
        h.pack_start(&lbl, true, true, 0);
        let prog = gtk::Label::new(Some(&prof.program));
        add_class(&prog, "glc-muted");
        add_class(&prog, "glc-small");
        h.pack_end(&prog, false, false, 0);
        btn.add(&h);
        {
            let app = Rc::clone(app);
            let prof = prof.clone();
            btn.connect_clicked(move |_| {
                if let Some(pop) = app.terminal.shell_menu_btn.popover() {
                    pop.popdown();
                }
                let root = app.state.borrow().workspace_root.clone();
                let name = prof.name.clone();
                TerminalView::open_tab(&app, &root, Some(prof.clone()), Some(&name));
            });
        }
        box_w.pack_start(&btn, false, false, 0);
    }
    box_w.show_all();
}

fn refresh_tabs(app: &Rc<App>) {
    let tv = &app.terminal;
    let active_id = tv.active_id.get();
    let (theme_id, accent_hex, muted_hex, locale_code, close_tip, unpin_tip, exited_badge) = {
        let wb = app.state.borrow();
        (
            wb.theme.id.clone(),
            wb.theme.ui.accent.clone(),
            wb.theme.ui.text_muted.clone(),
            wb.l10n.locale().code(),
            format!("{}  (Ctrl+Shift+W)", wb.l10n.t("ui-terminal-close-tab")),
            wb.l10n.t("tab-unpin"),
            wb.l10n.t("ui-terminal-exited-badge"),
        )
    };

    struct TabSnapshot {
        id: u64,
        title: String,
        pinned: bool,
        group_id: Option<String>,
        cwd: String,
        osc_title: Option<String>,
        shell_name: Option<String>,
        exited: bool,
    }

    let snaps: Vec<TabSnapshot> = {
        let tabs = tv.tabs.borrow();
        tabs.iter()
            .map(|t| TabSnapshot {
                id: t.id,
                title: t.display_title().to_string(),
                pinned: t.pinned,
                group_id: t.group_id.clone(),
                cwd: t.cwd.display().to_string(),
                osc_title: t
                    .session
                    .as_ref()
                    .and_then(|s| s.grid().title().map(str::to_string)),
                shell_name: t.profile.as_ref().map(|p| p.name.clone()),
                exited: t.exited,
            })
            .collect()
    };
    let groups: Vec<TabGroup> = tv.groups.borrow().clone();

    let groups_sig = groups
        .iter()
        .map(|g| format!("{}:{}:{}:{}", g.id, g.name, g.color, g.collapsed))
        .collect::<Vec<_>>()
        .join(",");
    let sig = format!(
        "{active_id}|{theme_id}|{locale_code}|{groups_sig}|{}",
        snaps
            .iter()
            .map(|s| format!(
                "{}:{}:{}:{}:{}:{}",
                s.id,
                s.title,
                s.pinned,
                s.group_id.as_deref().unwrap_or(""),
                s.exited,
                s.osc_title.as_deref().unwrap_or("")
            ))
            .collect::<Vec<_>>()
            .join(";")
    );
    if *tv.tabs_signature.borrow() == sig {
        return;
    }
    *tv.tabs_signature.borrow_mut() = sig;

    let strip = &tv.tab_strip;
    for child in strip.children() {
        strip.remove(&child);
    }

    let scale = app.window.scale_factor();
    let tab_targets = [gtk::TargetEntry::new(
        TERM_TAB_DND,
        gtk::TargetFlags::SAME_APP,
        0,
    )];
    let mut active_widget: Option<gtk::EventBox> = None;
    let mut prev_group_id: Option<&str> = None;

    for snap in &snaps {
        let cur_gid = snap.group_id.as_deref();
        if cur_gid != prev_group_id {
            if let Some(gid) = cur_gid {
                if let Some(group) = groups.iter().find(|g| g.id == gid) {
                    let member_count = snaps
                        .iter()
                        .filter(|s| s.group_id.as_deref() == Some(gid))
                        .count();
                    let app_toggle = Rc::clone(app);
                    let gid_toggle = gid.to_string();
                    let app_ctx = Rc::clone(app);
                    let gid_ctx = gid.to_string();
                    let chip = tab_groups::build_group_chip(
                        group,
                        member_count,
                        true,
                        scale,
                        move || {
                            app_toggle
                                .terminal
                                .toggle_group_collapsed(&app_toggle, &gid_toggle)
                        },
                        move |ev| show_tab_group_context_menu(&app_ctx, &gid_ctx, ev),
                    );
                    chip.drag_dest_set(
                        gtk::DestDefaults::empty(),
                        &tab_targets,
                        gdk::DragAction::MOVE,
                    );
                    chip.connect_drag_motion(move |w, ctx, _, _, time| {
                        add_class(w, "glc-tab-drop-after");
                        ctx.drag_status(gdk::DragAction::MOVE, time);
                        true
                    });
                    chip.connect_drag_leave(move |w, _, _| {
                        w.style_context().remove_class("glc-tab-drop-after");
                    });
                    chip.connect_drag_drop(move |w, ctx, _, _, time| {
                        w.style_context().remove_class("glc-tab-drop-after");
                        w.drag_get_data(ctx, &gdk::Atom::intern(TERM_TAB_DND), time);
                        true
                    });
                    {
                        let app = Rc::clone(app);
                        let gid_drop = gid.to_string();
                        chip.connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                            w.stop_signal_emission_by_name("drag-data-received");
                            w.style_context().remove_class("glc-tab-drop-after");
                            let from_id = std::str::from_utf8(&data.data())
                                .ok()
                                .and_then(|s| s.parse::<u64>().ok());
                            ctx.drag_finish(from_id.is_some(), false, time);
                            if let Some(from_id) = from_id {
                                let app = Rc::clone(&app);
                                let gid_drop = gid_drop.clone();
                                glib::idle_add_local_once(move || {
                                    app.terminal.assign_to_group(&app, from_id, &gid_drop);
                                });
                            }
                        });
                    }
                    strip.pack_start(&chip, false, false, 0);
                }
            }
            prev_group_id = cur_gid;
        }

        let group_opt = cur_gid.and_then(|gid| groups.iter().find(|g| g.id == gid));
        if group_opt.is_some_and(|g| g.collapsed) {
            continue;
        }

        let is_active = snap.id == active_id;
        let ev = gtk::EventBox::new();
        ev.add_events(gdk::EventMask::BUTTON_PRESS_MASK | gdk::EventMask::BUTTON_RELEASE_MASK);
        add_class(&ev, "glc-term-tab");
        if is_active {
            add_class(&ev, "glc-active");
        }
        if snap.pinned {
            add_class(&ev, "glc-tab-pinned");
        }
        if let Some(group) = group_opt {
            add_class(&ev, "glc-tab-grouped");
            tab_groups::style_grouped_tab(&ev, &group.color);
        }

        let mut tip_parts = vec![snap.cwd.clone()];
        if let Some(ref sh) = snap.shell_name {
            tip_parts.push(sh.clone());
        }
        if let Some(ref ot) = snap.osc_title {
            if !ot.is_empty() {
                tip_parts.push(ot.clone());
            }
        }
        if snap.exited {
            tip_parts.push(format!("({exited_badge})"));
        }
        ev.set_tooltip_text(Some(&tip_parts.join(" · ")));

        let h = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        h.set_margin_start(8);
        h.set_margin_end(4);
        h.set_margin_top(2);
        h.set_margin_bottom(2);

        let icon_color = if is_active { &accent_hex } else { &muted_hex };
        h.pack_start(
            &icon_image(IconId::Terminal, icon_color, 13, scale),
            false,
            false,
            0,
        );

        let lbl = gtk::Label::new(Some(&snap.title));
        h.pack_start(&lbl, false, false, 0);

        if snap.exited {
            let dot = gtk::Label::new(Some("●"));
            add_class(&dot, "glc-term-exited");
            h.pack_start(&dot, false, false, 0);
        }

        let tab_id = snap.id;
        let is_pinned = snap.pinned;

        let action_btn = gtk::Button::new();
        add_class(&action_btn, "glc-tiny");
        action_btn.set_relief(gtk::ReliefStyle::None);
        action_btn.set_can_focus(false);
        action_btn.set_valign(gtk::Align::Center);
        if is_pinned {
            action_btn.add(&icon_image(IconId::Pin, &accent_hex, 11, scale));
            action_btn.set_tooltip_text(Some(&unpin_tip));
            let app = Rc::clone(app);
            action_btn.connect_clicked(move |_| {
                let app = Rc::clone(&app);
                glib::idle_add_local_once(move || app.terminal.toggle_pin_tab(&app, tab_id));
            });
        } else {
            action_btn.add(&icon_image(IconId::Close, &muted_hex, 11, scale));
            action_btn.set_tooltip_text(Some(&close_tip));
            let app = Rc::clone(app);
            action_btn.connect_clicked(move |_| {
                let app = Rc::clone(&app);
                glib::idle_add_local_once(move || app.terminal.close_tab(&app, tab_id));
            });
        }
        h.pack_start(&action_btn, false, false, 0);

        ev.add(&h);

        let was_dragged = Rc::new(Cell::new(false));
        let drop_after = Rc::new(Cell::new(false));
        ev.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &tab_targets,
            gdk::DragAction::MOVE,
        );
        ev.drag_dest_set(
            gtk::DestDefaults::empty(),
            &tab_targets,
            gdk::DragAction::MOVE,
        );
        {
            let app = Rc::clone(app);
            let was_dragged = Rc::clone(&was_dragged);
            ev.connect_button_press_event(move |_, e| match e.button() {
                1 => {
                    if e.event_type() == gdk::EventType::DoubleButtonPress {
                        was_dragged.set(true);
                        let app = Rc::clone(&app);
                        glib::idle_add_local_once(move || {
                            app.terminal.rename_tab_prompt(&app, tab_id);
                        });
                        return glib::Propagation::Stop;
                    }
                    was_dragged.set(false);
                    glib::Propagation::Proceed
                }
                2 => {
                    if e.event_type() == gdk::EventType::ButtonPress && !is_pinned {
                        let app = Rc::clone(&app);
                        glib::idle_add_local_once(move || app.terminal.close_tab(&app, tab_id));
                    }
                    glib::Propagation::Stop
                }
                3 => {
                    if e.event_type() == gdk::EventType::ButtonPress {
                        show_tab_context_menu(&app, tab_id, e);
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
        }
        {
            let app = Rc::clone(app);
            let was_dragged = Rc::clone(&was_dragged);
            ev.connect_button_release_event(move |w, e| {
                if e.button() == 1 && !was_dragged.get() {
                    let (x, y) = e.position();
                    let a = w.allocation();
                    if x >= 0.0 && y >= 0.0 && x <= a.width() as f64 && y <= a.height() as f64 {
                        app.terminal.activate_tab(&app, tab_id);
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
        }
        {
            let app = Rc::clone(app);
            let was_dragged = Rc::clone(&was_dragged);
            let drag_label = snap.title.clone();
            let drag_tint = icon_color.to_string();
            ev.connect_drag_begin(move |w, ctx| {
                was_dragged.set(true);
                add_class(w, "glc-tab-dragging");
                if let Some(icon) =
                    project_dnd::tab_drag_icon(&app, IconId::Terminal, &drag_tint, &drag_label)
                {
                    ctx.drag_set_icon_surface(&icon);
                }
            });
        }
        ev.connect_drag_end(move |w, _| {
            w.style_context().remove_class("glc-tab-dragging");
        });
        ev.connect_drag_data_get(move |_, _, data, _, _| {
            let payload = tab_id.to_string();
            data.set(&gdk::Atom::intern(TERM_TAB_DND), 8, payload.as_bytes());
        });
        {
            let drop_after = Rc::clone(&drop_after);
            ev.connect_drag_motion(move |w, ctx, x, _, time| {
                let after = x >= w.allocated_width() / 2;
                drop_after.set(after);
                set_class(w, "glc-tab-drop-before", !after);
                set_class(w, "glc-tab-drop-after", after);
                ctx.drag_status(gdk::DragAction::MOVE, time);
                true
            });
        }
        ev.connect_drag_leave(move |w, _, _| {
            w.style_context().remove_class("glc-tab-drop-before");
            w.style_context().remove_class("glc-tab-drop-after");
        });
        ev.connect_drag_drop(move |w, ctx, _, _, time| {
            w.style_context().remove_class("glc-tab-drop-before");
            w.style_context().remove_class("glc-tab-drop-after");
            w.drag_get_data(ctx, &gdk::Atom::intern(TERM_TAB_DND), time);
            true
        });
        {
            let app = Rc::clone(app);
            let drop_after = Rc::clone(&drop_after);
            ev.connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                w.stop_signal_emission_by_name("drag-data-received");
                w.style_context().remove_class("glc-tab-drop-before");
                w.style_context().remove_class("glc-tab-drop-after");
                let from_id = std::str::from_utf8(&data.data())
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok());
                let ok = from_id.is_some();
                ctx.drag_finish(ok, false, time);
                if let Some(from_id) = from_id {
                    let after = drop_after.get();
                    let app = Rc::clone(&app);
                    glib::idle_add_local_once(move || {
                        app.terminal.move_tab(&app, from_id, Some(tab_id), after);
                    });
                }
            });
        }

        strip.pack_start(&ev, false, false, 0);
        if is_active {
            active_widget = Some(ev);
        }
    }

    strip.show_all();
    if let Some(w) = active_widget {
        let sw = tv.tab_scroll.clone();
        glib::idle_add_local_once(move || {
            let a = w.allocation();
            sw.hadjustment()
                .clamp_page(a.x() as f64, (a.x() + a.width()) as f64);
        });
    }
}

fn term_menu_item(label: &str, shortcut: &str) -> gtk::MenuItem {
    let item = gtk::MenuItem::new();
    let h = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    let lbl = gtk::Label::new(Some(label));
    lbl.set_halign(gtk::Align::Start);
    h.pack_start(&lbl, true, true, 0);
    if !shortcut.is_empty() {
        let sc = gtk::Label::new(Some(shortcut));
        add_class(&sc, "glc-muted");
        add_class(&sc, "glc-small");
        sc.set_halign(gtk::Align::End);
        h.pack_end(&sc, false, false, 0);
    }
    item.add(&h);
    item
}

fn show_tab_context_menu(app: &Rc<App>, tab_id: u64, ev: &gdk::EventButton) {
    let (tab_count, is_pinned, current_gid, groups) = {
        let tabs = app.terminal.tabs.borrow();
        let Some(tab) = tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        (
            tabs.len(),
            tab.pinned,
            tab.group_id.clone(),
            app.terminal.groups.borrow().clone(),
        )
    };
    let scale = app.window.scale_factor();
    let menu = tab_groups::new_context_menu();
    let new_sc = app.shortcut_for("glcode.newTerminalTab");

    let item_new = term_menu_item(&app.t("ui-terminal-new-tab"), &new_sc);
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_new, move || {
            let root = app.state.borrow().workspace_root.clone();
            TerminalView::open_tab(&app, &root, None, None);
        });
    }
    menu.append(&item_new);

    let item_rename = term_menu_item(&app.t("ui-terminal-rename"), "");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_rename, move || {
            app.terminal.rename_tab_prompt(&app, tab_id);
        });
    }
    menu.append(&item_rename);

    let pin_label = if is_pinned {
        app.t("tab-unpin")
    } else {
        app.t("tab-pin")
    };
    let item_pin = term_menu_item(&pin_label, "");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_pin, move || {
            app.terminal.toggle_pin_tab(&app, tab_id);
        });
    }
    menu.append(&item_pin);

    // Add to Group ▸ submenu (Wayland-safe: attached menu, no DrawingArea children, deferred activate)
    let group_sub = tab_groups::new_context_menu();
    let item_new_grp = term_menu_item(&app.t("tab-new-group"), "");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_new_grp, move || {
            app.terminal.prompt_new_group(&app, tab_id);
        });
    }
    group_sub.append(&item_new_grp);
    if !groups.is_empty() {
        group_sub.append(&gtk::SeparatorMenuItem::new());
        for g in &groups {
            let item = gtk::MenuItem::new();
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            h.pack_start(
                &tab_groups::color_dot_image(&g.color, 9, scale),
                false,
                false,
                0,
            );
            let lbl = gtk::Label::new(Some(&g.name));
            lbl.set_halign(gtk::Align::Start);
            h.pack_start(&lbl, true, true, 0);
            if current_gid.as_deref() == Some(g.id.as_str()) {
                let chk = gtk::Label::new(Some("✓"));
                add_class(&chk, "glc-bold");
                h.pack_end(&chk, false, false, 0);
            }
            item.add(&h);
            let app = Rc::clone(app);
            let gid = g.id.clone();
            tab_groups::on_menu_activate(&item, move || {
                app.terminal.assign_to_group(&app, tab_id, &gid);
            });
            group_sub.append(&item);
        }
    }
    let item_add_grp = term_menu_item(&app.t("tab-add-to-group"), "");
    item_add_grp.set_submenu(Some(&group_sub));
    menu.append(&item_add_grp);

    if current_gid.is_some() {
        let item_rm_grp = term_menu_item(&app.t("tab-remove-from-group"), "");
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_rm_grp, move || {
            app.terminal.remove_from_group(&app, tab_id);
        });
        menu.append(&item_rm_grp);
    }

    let item_restart = term_menu_item(&app.t("ui-terminal-restart"), "");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_restart, move || {
            app.terminal.restart_tab(&app, tab_id);
        });
    }
    menu.append(&item_restart);

    menu.append(&gtk::SeparatorMenuItem::new());

    let item_close = term_menu_item(&app.t("ui-terminal-close-tab"), "Ctrl+Shift+W");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_close, move || {
            app.terminal.close_tab(&app, tab_id);
        });
    }
    menu.append(&item_close);

    if tab_count > 1 {
        let item_others = term_menu_item(&app.t("ui-terminal-close-others"), "");
        {
            let app = Rc::clone(app);
            tab_groups::on_menu_activate(&item_others, move || {
                app.terminal.close_other_tabs(&app, tab_id);
            });
        }
        menu.append(&item_others);
    }

    let item_unpinned = term_menu_item(&app.t("tab-close-unpinned"), "");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_unpinned, move || {
            app.terminal.close_unpinned_tabs(&app);
        });
    }
    menu.append(&item_unpinned);

    popup_retained_term_menu(app, menu, ev);
}

fn show_tab_group_context_menu(app: &Rc<App>, gid: &str, ev: &gdk::EventButton) {
    let Some((collapsed, color)) = app
        .terminal
        .groups
        .borrow()
        .iter()
        .find(|g| g.id == gid)
        .map(|g| (g.collapsed, g.color.clone()))
    else {
        return;
    };
    let l10n = app.state.borrow().l10n.clone();
    let scale = app.window.scale_factor();
    let menu = tab_groups::new_context_menu();

    let toggle_lbl = if collapsed {
        l10n.t("tab-group-expand")
    } else {
        l10n.t("tab-group-collapse")
    };
    let item_toggle = term_menu_item(&toggle_lbl, "");
    {
        let app = Rc::clone(app);
        let gid = gid.to_string();
        tab_groups::on_menu_activate(&item_toggle, move || {
            app.terminal.toggle_group_collapsed(&app, &gid);
        });
    }
    menu.append(&item_toggle);

    let item_rename = term_menu_item(&l10n.t("tab-group-rename"), "");
    {
        let app = Rc::clone(app);
        let gid = gid.to_string();
        tab_groups::on_menu_activate(&item_rename, move || {
            app.terminal.rename_group_prompt(&app, &gid);
        });
    }
    menu.append(&item_rename);

    let color_item = term_menu_item(&l10n.t("tab-group-color"), "");
    {
        let app = Rc::clone(app);
        let gid = gid.to_string();
        let sub = tab_groups::build_color_submenu(&l10n, &color, scale, move |hex| {
            app.terminal.recolor_group(&app, &gid, &hex);
        });
        color_item.set_submenu(Some(&sub));
    }
    menu.append(&color_item);

    menu.append(&gtk::SeparatorMenuItem::new());

    let item_ungroup = term_menu_item(&l10n.t("tab-group-ungroup"), "");
    {
        let app = Rc::clone(app);
        let gid = gid.to_string();
        tab_groups::on_menu_activate(&item_ungroup, move || {
            app.terminal.ungroup(&app, &gid);
        });
    }
    menu.append(&item_ungroup);

    let item_close = term_menu_item(&l10n.t("tab-group-close"), "");
    {
        let app = Rc::clone(app);
        let gid = gid.to_string();
        tab_groups::on_menu_activate(&item_close, move || {
            app.terminal.close_group(&app, &gid);
        });
    }
    menu.append(&item_close);

    popup_retained_term_menu(app, menu, ev);
}

fn show_canvas_context_menu(app: &Rc<App>, ev: &gdk::EventButton) {
    let menu = tab_groups::new_context_menu();
    let new_sc = app.shortcut_for("glcode.newTerminalTab");
    let has_sel = app.terminal.has_selection();

    let item_copy = term_menu_item(&app.t("ui-terminal-copy"), "Ctrl+Shift+C");
    item_copy.set_sensitive(has_sel);
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_copy, move || {
            app.terminal.copy_selection(&app, false);
            app.terminal.focus();
        });
    }
    menu.append(&item_copy);

    let item_paste = term_menu_item(&app.t("ui-terminal-paste"), "Ctrl+Shift+V");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_paste, move || {
            let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
            if let Some(txt) = clipboard.wait_for_text() {
                app.terminal.clear_selection();
                app.terminal.paste_text(&txt);
            }
            app.terminal.focus();
        });
    }
    menu.append(&item_paste);

    let item_select_all = term_menu_item(&app.t("ui-terminal-select-all"), "Ctrl+Shift+A");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_select_all, move || {
            app.terminal.select_all();
            app.terminal.focus();
        });
    }
    menu.append(&item_select_all);

    menu.append(&gtk::SeparatorMenuItem::new());

    let item_new = term_menu_item(&app.t("ui-terminal-new-tab"), &new_sc);
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_new, move || {
            let root = app.state.borrow().workspace_root.clone();
            TerminalView::open_tab(&app, &root, None, None);
        });
    }
    menu.append(&item_new);

    let item_clear = term_menu_item(&app.t("ui-terminal-clear"), "Ctrl+L");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_clear, move || {
            app.terminal.clear_active();
            app.terminal.focus();
        });
    }
    menu.append(&item_clear);

    let item_restart = term_menu_item(&app.t("ui-terminal-restart"), "");
    {
        let app = Rc::clone(app);
        tab_groups::on_menu_activate(&item_restart, move || {
            let id = app.terminal.active_id.get();
            app.terminal.restart_tab(&app, id);
        });
    }
    menu.append(&item_restart);

    popup_retained_term_menu(app, menu, ev);
}

fn resolve(color: AnsiColor, palette: &[Rgb; 16], default: Rgb, bold: bool) -> Rgb {
    match color {
        AnsiColor::Default => default,
        AnsiColor::Indexed(i) if i < 8 && bold => palette[i as usize + 8],
        AnsiColor::Indexed(i) if i < 16 => palette[i as usize],
        AnsiColor::Indexed(i) if i < 232 => {
            let n = i - 16;
            let level = |v: u8| {
                if v == 0 {
                    0.0
                } else {
                    (55.0 + v as f64 * 40.0) / 255.0
                }
            };
            Rgb(level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        AnsiColor::Indexed(i) => {
            let v = (8.0 + (i - 232) as f64 * 10.0) / 255.0;
            Rgb(v, v, v)
        }
        AnsiColor::Rgb(r, g, b) => Rgb(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0),
    }
}

/// Theme-derived 16-color ANSI palette.
fn ansi_palette(theme: &Theme) -> [Rgb; 16] {
    let ui = &theme.ui;
    let sx = &theme.syntax;
    let light = theme.appearance == ThemeAppearance::Light;
    let black = if light {
        Rgb::hex("#3B4252")
    } else {
        Rgb::hex("#4A5263")
    };
    let white = if light {
        Rgb::hex("#5E6675")
    } else {
        Rgb::hex(&ui.text_primary)
    };
    let base = [
        black,
        Rgb::hex(&ui.error),
        Rgb::hex(&ui.success),
        Rgb::hex(&ui.warning),
        Rgb::hex(&sx.function),
        Rgb::hex(&sx.keyword),
        Rgb::hex(&sx.type_name),
        white,
    ];
    let mut out = [Rgb(0.0, 0.0, 0.0); 16];
    for (i, c) in base.iter().enumerate() {
        out[i] = *c;
        out[i + 8] = if light {
            c.mix(Rgb(0.0, 0.0, 0.0), 0.15)
        } else {
            c.mix(Rgb(1.0, 1.0, 1.0), 0.18)
        };
    }
    out
}

fn terminal_font(family: &str, size_px: f32) -> pango::FontDescription {
    let mut desc = pango::FontDescription::new();
    desc.set_family(&format!(
        "{family}, JetBrains Mono, DejaVu Sans Mono, monospace"
    ));
    desc.set_absolute_size(size_px as f64 * pango::SCALE as f64);
    desc
}

fn gdk_mods(state: gdk::ModifierType) -> KeyModifiers {
    KeyModifiers {
        shift: state.contains(gdk::ModifierType::SHIFT_MASK),
        alt: state.contains(gdk::ModifierType::MOD1_MASK),
        ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
    }
}

fn gdk_mouse_button(button: u32) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Right),
        _ => None,
    }
}

/// Resolves the group-0 (Latin) keyval for a physical key so `Ctrl+C`, `Ctrl+Shift+T`, etc.
/// keep working even when a non-Latin keyboard layout (e.g. Russian) is active.
fn latin_keyval_for_event(ev: &gdk::EventKey) -> gdk::keys::Key {
    let kv = ev.keyval();
    if kv.to_unicode().is_some_and(|c| c.is_ascii()) {
        return kv;
    }
    if let Some(display) = gdk::Display::default() {
        if let Some(keymap) = gdk::Keymap::for_display(&display) {
            if let Some((mapped, _, _, _)) = keymap.translate_keyboard_state(
                ev.hardware_keycode() as u32,
                gdk::ModifierType::empty(),
                0,
            ) {
                return mapped.into();
            }
        }
    }
    kv
}

fn event_to_terminal_key(ev: &gdk::EventKey, mods: &mut KeyModifiers) -> Option<TerminalKey> {
    use gdk::keys::constants as key;
    let kv = ev.keyval();
    let special = match kv {
        key::Return | key::KP_Enter => Some(TerminalKey::Enter),
        key::BackSpace => Some(TerminalKey::Backspace),
        key::Tab | key::KP_Tab => Some(TerminalKey::Tab),
        key::ISO_Left_Tab => {
            mods.shift = true;
            Some(TerminalKey::Tab)
        }
        key::Escape => Some(TerminalKey::Escape),
        key::Up | key::KP_Up => Some(TerminalKey::Up),
        key::Down | key::KP_Down => Some(TerminalKey::Down),
        key::Right | key::KP_Right => Some(TerminalKey::Right),
        key::Left | key::KP_Left => Some(TerminalKey::Left),
        key::Home | key::KP_Home => Some(TerminalKey::Home),
        key::End | key::KP_End => Some(TerminalKey::End),
        key::Insert | key::KP_Insert => Some(TerminalKey::Insert),
        key::Delete | key::KP_Delete => Some(TerminalKey::Delete),
        key::Page_Up | key::KP_Page_Up => Some(TerminalKey::PageUp),
        key::Page_Down | key::KP_Page_Down => Some(TerminalKey::PageDown),
        key::F1 | key::KP_F1 => Some(TerminalKey::F(1)),
        key::F2 | key::KP_F2 => Some(TerminalKey::F(2)),
        key::F3 | key::KP_F3 => Some(TerminalKey::F(3)),
        key::F4 | key::KP_F4 => Some(TerminalKey::F(4)),
        key::F5 => Some(TerminalKey::F(5)),
        key::F6 => Some(TerminalKey::F(6)),
        key::F7 => Some(TerminalKey::F(7)),
        key::F8 => Some(TerminalKey::F(8)),
        key::F9 => Some(TerminalKey::F(9)),
        key::F10 => Some(TerminalKey::F(10)),
        key::F11 => Some(TerminalKey::F(11)),
        key::F12 => Some(TerminalKey::F(12)),
        key::KP_Space => Some(TerminalKey::Char(' ')),
        key::KP_0 => Some(TerminalKey::Char('0')),
        key::KP_1 => Some(TerminalKey::Char('1')),
        key::KP_2 => Some(TerminalKey::Char('2')),
        key::KP_3 => Some(TerminalKey::Char('3')),
        key::KP_4 => Some(TerminalKey::Char('4')),
        key::KP_5 => Some(TerminalKey::Char('5')),
        key::KP_6 => Some(TerminalKey::Char('6')),
        key::KP_7 => Some(TerminalKey::Char('7')),
        key::KP_8 => Some(TerminalKey::Char('8')),
        key::KP_9 => Some(TerminalKey::Char('9')),
        key::KP_Add => Some(TerminalKey::Char('+')),
        key::KP_Subtract => Some(TerminalKey::Char('-')),
        key::KP_Multiply => Some(TerminalKey::Char('*')),
        key::KP_Divide => Some(TerminalKey::Char('/')),
        key::KP_Decimal => Some(TerminalKey::Char('.')),
        key::KP_Equal => Some(TerminalKey::Char('=')),
        _ => None,
    };
    if special.is_some() {
        return special;
    }

    // For Ctrl+<key> (and Ctrl+Alt+<key>), fall back to group-0 Latin keyval so Russian/non-Latin
    // layouts still produce ^C, ^D, ^L, ^Z, etc. Plain text input keeps the active Unicode char.
    let eff_kv = if mods.ctrl {
        latin_keyval_for_event(ev)
    } else {
        kv
    };
    eff_kv.to_unicode().map(TerminalKey::Char)
}

pub(crate) fn connect(app: &Rc<App>) {
    let view = &app.terminal;

    // Dropping a dragged terminal tab onto empty space in the tab strip appends it to the end.
    let term_targets = [gtk::TargetEntry::new(
        TERM_TAB_DND,
        gtk::TargetFlags::SAME_APP,
        0,
    )];
    view.tab_scroll.drag_dest_set(
        gtk::DestDefaults::empty(),
        &term_targets,
        gdk::DragAction::MOVE,
    );
    view.tab_scroll
        .connect_drag_motion(move |_, ctx, _, _, time| {
            ctx.drag_status(gdk::DragAction::MOVE, time);
            true
        });
    view.tab_scroll
        .connect_drag_drop(move |w, ctx, _, _, time| {
            w.drag_get_data(ctx, &gdk::Atom::intern(TERM_TAB_DND), time);
            true
        });
    {
        let app = Rc::clone(app);
        view.tab_scroll
            .connect_drag_data_received(move |w, ctx, _, _, data, _, time| {
                w.stop_signal_emission_by_name("drag-data-received");
                let from_id = std::str::from_utf8(&data.data())
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok());
                ctx.drag_finish(from_id.is_some(), false, time);
                if let Some(from_id) = from_id {
                    let app = Rc::clone(&app);
                    glib::idle_add_local_once(move || {
                        app.terminal.move_tab(&app, from_id, None, true);
                    });
                }
            });
    }

    {
        let app = Rc::clone(app);
        view.new_tab_btn.connect_clicked(move |_| {
            let root = app.state.borrow().workspace_root.clone();
            TerminalView::open_tab(&app, &root, None, None);
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_draw(move |_, cr| {
            let wb = app.state.borrow();
            app.terminal.draw(
                &wb.theme,
                cr,
                &wb.l10n.t("ui-terminal-exited"),
                &wb.l10n.t("ui-terminal-unavailable"),
            );
            glib::Propagation::Stop
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_button_press_event(move |w, ev| {
            w.grab_focus();
            let t = &app.terminal;
            let Some(btn) = gdk_mouse_button(ev.button()) else {
                return glib::Propagation::Stop;
            };
            let (px, py) = ev.position();
            let (col, row) = t.cell_at(px, py);
            let mods = gdk_mods(ev.state());
            if mods.shift {
                // Prevent Shift+Click / Shift+Drag from triggering Double-Shift Search Everywhere.
                app.state.borrow_mut().double_shift.on_other_key();
            }

            let tracking = t
                .with_active_tab(|tab| {
                    tab.session
                        .as_ref()
                        .map(|s| s.grid().mouse_tracking())
                        .unwrap_or(MouseTrackingMode::Off)
                })
                .unwrap_or(MouseTrackingMode::Off);

            let right_click_on_selection = btn == MouseButton::Right
                && t.grid_point_at(px, py).is_some_and(|(pt, _)| {
                    t.with_active_tab(|tab| {
                        let sel = tab.selection?;
                        let grid = tab.session.as_ref()?.grid();
                        grid.selection_col_range(&sel, pt.line)
                            .is_some_and(|(c0, c1)| pt.col >= c0 && pt.col <= c1)
                            .then_some(())
                    })
                    .flatten()
                    .is_some()
                });

            // Shift bypasses TUI mouse reporting (standard xterm/JetBrains/Alacritty behavior) so
            // text can ALWAYS be selected and copied even inside tmux/vim/htop/CLI agents.
            let local_mode =
                tracking == MouseTrackingMode::Off || mods.shift || right_click_on_selection;

            if !local_mode {
                // Only forward actual single button presses (GTK emits synthetic Double/Triple
                // events in addition to the real press events).
                if ev.event_type() != gdk::EventType::ButtonPress {
                    return glib::Propagation::Stop;
                }
                let encoded = t.with_active_tab_mut(|tab| {
                    tab.selection = None;
                    tab.selection_pending = None;
                    tab.selecting = false;
                    tab.pressed_button = Some(btn);
                    tab.last_mouse_cell = Some((col, row));
                    tab.session.as_ref().and_then(|s| {
                        s.grid()
                            .encode_mouse_event(MouseEventKind::Press, btn, col, row, mods)
                    })
                });
                if let Some(Some(bytes)) = encoded {
                    t.write(&bytes);
                }
                t.canvas.queue_draw();
                return glib::Propagation::Stop;
            }

            match btn {
                MouseButton::Left => {
                    let Some((pt, is_alt)) = t.grid_point_at(px, py) else {
                        t.canvas.queue_draw();
                        return glib::Propagation::Stop;
                    };
                    let mut sync_primary = false;
                    match ev.event_type() {
                        gdk::EventType::ButtonPress => {
                            t.with_active_tab_mut(|tab| {
                                tab.selection_pointer_px = (px, py);
                                tab.selection_press_px = (px, py);
                                // When TUI tracking is off, Shift+Click extends an active selection;
                                // when TUI tracking is on, Shift acts as the bypass to start a fresh selection.
                                if tracking == MouseTrackingMode::Off && mods.shift {
                                    if let Some(ref mut sel) = tab.selection {
                                        if sel.alt_screen == is_alt {
                                            sel.head = pt;
                                            tab.selecting = true;
                                            tab.selection_pending = None;
                                            sync_primary = true;
                                            return;
                                        }
                                    }
                                }
                                let mode = if mods.alt {
                                    SelectionMode::Block
                                } else {
                                    SelectionMode::Char
                                };
                                tab.selection = None;
                                tab.selection_pending = Some((pt, mode, is_alt));
                                tab.selecting = true;
                            });
                        }
                        gdk::EventType::DoubleButtonPress => {
                            t.with_active_tab_mut(|tab| {
                                tab.selection = Some(TerminalSelection {
                                    anchor: pt,
                                    head: pt,
                                    mode: SelectionMode::Word,
                                    alt_screen: is_alt,
                                });
                                tab.selection_pending = None;
                                tab.selecting = true;
                                tab.selection_pointer_px = (px, py);
                            });
                            sync_primary = true;
                        }
                        gdk::EventType::TripleButtonPress => {
                            t.with_active_tab_mut(|tab| {
                                tab.selection = Some(TerminalSelection {
                                    anchor: pt,
                                    head: pt,
                                    mode: SelectionMode::Line,
                                    alt_screen: is_alt,
                                });
                                tab.selection_pending = None;
                                tab.selecting = true;
                                tab.selection_pointer_px = (px, py);
                            });
                            sync_primary = true;
                        }
                        _ => {}
                    }
                    if sync_primary {
                        t.sync_primary_selection();
                    }
                    t.canvas.queue_draw();
                }
                MouseButton::Middle if ev.event_type() == gdk::EventType::ButtonPress => {
                    let primary = gtk::Clipboard::get(&gdk::SELECTION_PRIMARY);
                    if let Some(txt) = primary.wait_for_text() {
                        t.clear_selection();
                        t.paste_text(&txt);
                    }
                }
                MouseButton::Right if ev.event_type() == gdk::EventType::ButtonPress => {
                    show_canvas_context_menu(&app, ev);
                }
                _ => {}
            }
            glib::Propagation::Stop
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_button_release_event(move |_, ev| {
            let t = &app.terminal;
            let Some(btn) = gdk_mouse_button(ev.button()) else {
                return glib::Propagation::Stop;
            };
            let (px, py) = ev.position();
            let (col, row) = t.cell_at(px, py);
            let mods = gdk_mods(ev.state());

            if btn == MouseButton::Left {
                let was_selecting = t
                    .with_active_tab_mut(|tab| {
                        let s = tab.selecting;
                        tab.selecting = false;
                        tab.selection_pending = None;
                        s
                    })
                    .unwrap_or(false);
                if was_selecting {
                    t.sync_primary_selection();
                    t.canvas.queue_draw();
                    return glib::Propagation::Stop;
                }
            }

            let encoded = t.with_active_tab_mut(|tab| {
                tab.pressed_button = None;
                tab.session.as_ref().and_then(|s| {
                    if s.grid().mouse_tracking() != MouseTrackingMode::Off && !mods.shift {
                        s.grid()
                            .encode_mouse_event(MouseEventKind::Release, btn, col, row, mods)
                    } else {
                        None
                    }
                })
            });
            if let Some(Some(bytes)) = encoded {
                t.write(&bytes);
            }
            glib::Propagation::Stop
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_motion_notify_event(move |_, ev| {
            let t = &app.terminal;
            let (px, py) = ev.position();
            let (col, row) = t.cell_at(px, py);
            let mods = gdk_mods(ev.state());

            let (tracking, is_selecting) = t
                .with_active_tab(|tab| {
                    let tr = tab
                        .session
                        .as_ref()
                        .map(|s| s.grid().mouse_tracking())
                        .unwrap_or(MouseTrackingMode::Off);
                    (tr, tab.selecting)
                })
                .unwrap_or((MouseTrackingMode::Off, false));

            if tracking == MouseTrackingMode::Off || mods.shift || is_selecting {
                t.set_pointer_cursor("text");
            } else {
                t.set_pointer_cursor("default");
            }

            if is_selecting {
                if let Some((pt, _)) = t.grid_point_at(px, py) {
                    let changed = t
                        .with_active_tab_mut(|tab| {
                            tab.selection_pointer_px = (px, py);
                            if let Some(ref mut sel) = tab.selection {
                                if sel.head != pt {
                                    sel.head = pt;
                                    return true;
                                }
                                return false;
                            }
                            if let Some((anchor, mode, pending_alt)) = tab.selection_pending {
                                let (sx, sy) = tab.selection_press_px;
                                if pt != anchor || (px - sx).hypot(py - sy) >= 3.0 {
                                    tab.selection = Some(TerminalSelection {
                                        anchor,
                                        head: pt,
                                        mode,
                                        alt_screen: pending_alt,
                                    });
                                    tab.selection_pending = None;
                                    return true;
                                }
                            }
                            false
                        })
                        .unwrap_or(false);
                    if changed {
                        t.canvas.queue_draw();
                    }
                }
                return glib::Propagation::Proceed;
            }

            let encoded = t.with_active_tab_mut(|tab| {
                let wants_motion = match tracking {
                    MouseTrackingMode::ButtonEvent => tab.pressed_button.is_some(),
                    MouseTrackingMode::AnyEvent => true,
                    _ => false,
                };
                if !wants_motion || tab.last_mouse_cell == Some((col, row)) {
                    return None;
                }
                tab.last_mouse_cell = Some((col, row));
                let btn = tab.pressed_button.unwrap_or(MouseButton::None);
                tab.session.as_ref().and_then(|s| {
                    s.grid()
                        .encode_mouse_event(MouseEventKind::Move, btn, col, row, mods)
                })
            });
            if let Some(Some(bytes)) = encoded {
                t.write(&bytes);
            }
            glib::Propagation::Proceed
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_focus_in_event(move |_, _| {
            let send = app
                .terminal
                .with_active_tab(|tab| {
                    tab.session
                        .as_ref()
                        .is_some_and(|s| s.grid().focus_reporting())
                })
                .unwrap_or(false);
            if send {
                app.terminal.write(b"\x1b[I");
            }
            app.terminal.canvas.queue_draw();
            glib::Propagation::Proceed
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_focus_out_event(move |_, _| {
            let send = app
                .terminal
                .with_active_tab(|tab| {
                    tab.session
                        .as_ref()
                        .is_some_and(|s| s.grid().focus_reporting())
                })
                .unwrap_or(false);
            if send {
                app.terminal.write(b"\x1b[O");
            }
            app.terminal.canvas.queue_draw();
            glib::Propagation::Proceed
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_scroll_event(move |_, ev| {
            let t = &app.terminal;
            let (_, cell_h) = t.cell.get();
            let (_, dy) = scroll::notches(ev, (1.0, cell_h * 3.0));
            let (px, py) = ev.position();
            let (col, row) = t.cell_at(px, py);
            let mods = gdk_mods(ev.state());
            if mods.ctrl {
                app.zoom_font_by_wheel(dy);
                return glib::Propagation::Stop;
            }

            let (tracking, alt_screen) = t
                .with_active_tab(|tab| {
                    tab.session
                        .as_ref()
                        .map(|s| (s.grid().mouse_tracking(), s.grid().is_alt_screen()))
                        .unwrap_or((MouseTrackingMode::Off, false))
                })
                .unwrap_or((MouseTrackingMode::Off, false));

            if tracking != MouseTrackingMode::Off && !mods.shift {
                let to_send = t.with_active_tab_mut(|tab| {
                    tab.wheel_accum += dy;
                    let steps = tab.wheel_accum.trunc() as i32;
                    tab.wheel_accum -= steps as f64;
                    let count = steps.unsigned_abs().min(5);
                    let btn = if steps < 0 {
                        MouseButton::WheelUp
                    } else {
                        MouseButton::WheelDown
                    };
                    let mut out = Vec::new();
                    if let Some(ref sess) = tab.session {
                        for _ in 0..count {
                            if let Some(b) = sess.grid().encode_mouse_event(
                                MouseEventKind::Wheel,
                                btn,
                                col,
                                row,
                                mods,
                            ) {
                                out.extend_from_slice(&b);
                            }
                        }
                    }
                    out
                });
                if let Some(bytes) = to_send {
                    if !bytes.is_empty() {
                        t.write(&bytes);
                    }
                }
                return glib::Propagation::Stop;
            }

            if alt_screen {
                // Alternate screen without mouse reporting (e.g. `less`, `man`): send Up/Down arrows.
                let to_send = t.with_active_tab_mut(|tab| {
                    tab.wheel_accum += dy * 3.0;
                    let steps = tab.wheel_accum.trunc() as i32;
                    tab.wheel_accum -= steps as f64;
                    let count = steps.unsigned_abs().min(6);
                    let key = if steps < 0 {
                        TerminalKey::Up
                    } else {
                        TerminalKey::Down
                    };
                    let mut out = Vec::new();
                    if let Some(ref sess) = tab.session {
                        for _ in 0..count {
                            if let Some(b) = sess.grid().encode_key(key, KeyModifiers::default()) {
                                out.extend_from_slice(&b);
                            }
                        }
                    }
                    out
                });
                if let Some(bytes) = to_send {
                    if !bytes.is_empty() {
                        t.write(&bytes);
                    }
                }
                return glib::Propagation::Stop;
            }

            let redrew = t
                .with_active_tab_mut(|tab| {
                    let acc = tab.scroll_accum - dy * 3.0;
                    let whole = acc.trunc();
                    tab.scroll_accum = acc - whole;
                    let max = tab
                        .session
                        .as_ref()
                        .map(|s| s.grid().scrollback_len())
                        .unwrap_or(0);
                    let next = (tab.scroll_offset as f64 + whole).clamp(0.0, max as f64) as usize;
                    if next != tab.scroll_offset {
                        tab.scroll_offset = next;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if redrew {
                t.canvas.queue_draw();
            }
            glib::Propagation::Stop
        });
    }

    {
        let app = Rc::clone(app);
        view.canvas.connect_key_press_event(move |_, ev| {
            use gdk::keys::constants as key;
            let t = &app.terminal;
            let mut mods = gdk_mods(ev.state());
            let kv = ev.keyval();
            let latin_lower = latin_keyval_for_event(ev).to_lower();

            // Multi-tab terminal shortcuts (work regardless of RU/EN keyboard layout).
            if mods.ctrl && mods.shift && !mods.alt && latin_lower == key::t {
                let root = app.state.borrow().workspace_root.clone();
                TerminalView::open_tab(&app, &root, None, None);
                return glib::Propagation::Stop;
            }
            if mods.ctrl && mods.shift && !mods.alt && latin_lower == key::w {
                let id = t.active_id.get();
                t.close_tab(&app, id);
                return glib::Propagation::Stop;
            }
            if mods.ctrl && !mods.shift && !mods.alt && (kv == key::Page_Up || kv == key::Page_Down)
            {
                let delta = if kv == key::Page_Up { -1 } else { 1 };
                if t.cycle_tab(&app, delta) {
                    return glib::Propagation::Stop;
                }
            }

            // Copy & Select All work even if the shell process already exited so error output
            // can always be selected and copied.
            if (mods.ctrl && mods.shift && !mods.alt && latin_lower == key::c)
                || (mods.ctrl
                    && !mods.shift
                    && !mods.alt
                    && (kv == key::Insert || kv == key::KP_Insert))
            {
                t.copy_selection(&app, false);
                return glib::Propagation::Stop;
            }
            if mods.ctrl && mods.shift && !mods.alt && latin_lower == key::a {
                t.select_all();
                return glib::Propagation::Stop;
            }
            // Smart Ctrl+C (JetBrains / VS Code convention): if text is selected, copy and clear
            // selection; otherwise pass SIGINT (\x03) through to the shell.
            if mods.ctrl && !mods.shift && !mods.alt && latin_lower == key::c && t.has_selection() {
                t.copy_selection(&app, true);
                return glib::Propagation::Stop;
            }
            // Shift+PageUp / Shift+PageDown / Shift+Home / Shift+End scrollback navigation.
            if !mods.ctrl && mods.shift && !mods.alt {
                let is_scroll_key = matches!(
                    kv,
                    key::Page_Up
                        | key::KP_Page_Up
                        | key::Page_Down
                        | key::KP_Page_Down
                        | key::Home
                        | key::KP_Home
                        | key::End
                        | key::KP_End
                );
                if is_scroll_key {
                    let handled = t
                        .with_active_tab_mut(|tab| {
                            let Some(ref sess) = tab.session else {
                                return false;
                            };
                            let grid = sess.grid();
                            if grid.is_alt_screen() {
                                return false;
                            }
                            let max = grid.scrollback_len();
                            let page = grid.rows().saturating_sub(1).max(1);
                            let next = match kv {
                                key::Page_Up | key::KP_Page_Up => {
                                    tab.scroll_offset.saturating_add(page).min(max)
                                }
                                key::Page_Down | key::KP_Page_Down => {
                                    tab.scroll_offset.saturating_sub(page)
                                }
                                key::Home | key::KP_Home => max,
                                key::End | key::KP_End => 0,
                                _ => tab.scroll_offset,
                            };
                            tab.scroll_offset = next;
                            true
                        })
                        .unwrap_or(false);
                    if handled {
                        t.canvas.queue_draw();
                        return glib::Propagation::Stop;
                    }
                }
            }

            let is_dead = t
                .with_active_tab(|tab| tab.exited || tab.session.is_none())
                .unwrap_or(true);
            if is_dead {
                if kv == key::Return || kv == key::KP_Enter {
                    let id = t.active_id.get();
                    t.restart_tab(&app, id);
                }
                return glib::Propagation::Stop;
            }

            if (mods.ctrl && mods.shift && !mods.alt && latin_lower == key::v)
                || (!mods.ctrl
                    && mods.shift
                    && !mods.alt
                    && (kv == key::Insert || kv == key::KP_Insert))
            {
                let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
                if let Some(text) = clipboard.wait_for_text() {
                    t.clear_selection();
                    t.paste_text(&text);
                }
                return glib::Propagation::Stop;
            }
            if matches!(
                kv,
                key::Shift_L
                    | key::Shift_R
                    | key::Control_L
                    | key::Control_R
                    | key::Alt_L
                    | key::Alt_R
                    | key::Super_L
                    | key::Super_R
                    | key::Meta_L
                    | key::Meta_R
                    | key::ISO_Level3_Shift
                    | key::Caps_Lock
                    | key::Num_Lock
            ) {
                return glib::Propagation::Proceed;
            }

            let Some(tkey) = event_to_terminal_key(ev, &mut mods) else {
                return glib::Propagation::Proceed;
            };
            let encoded = t
                .with_active_tab(|tab| {
                    tab.session
                        .as_ref()
                        .and_then(|s| s.grid().encode_key(tkey, mods))
                })
                .flatten();
            match encoded {
                Some(bytes) => {
                    t.clear_selection();
                    t.write(&bytes);
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        });
    }

    // PTY polling across ALL open terminal tabs so background commands never block on full pipes,
    // plus smooth edge auto-scrolling when drag-selecting past the top/bottom of the canvas.
    {
        let app = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let t = &app.terminal;
            let active_id = t.active_id.get();
            let mut active_dirty = false;
            let mut meta_changed = false;
            let canvas_h = t.canvas.allocated_height() as f64;
            let (cw, ch) = t.cell.get();
            {
                let mut tabs = t.tabs.borrow_mut();
                for tab in tabs.iter_mut() {
                    let Some(ref mut sess) = tab.session else {
                        continue;
                    };
                    let prev_title = sess.grid().title().map(str::to_string);
                    let prev_pushed = sess.grid().total_scrollback_pushed();
                    let prev_alt = sess.grid().is_alt_screen();
                    let mut tab_dirty = false;
                    if let Ok(n) = sess.read_available() {
                        if n > 0 {
                            tab_dirty = true;
                            let grid = sess.grid();
                            if grid.is_alt_screen() != prev_alt {
                                tab.selection = None;
                                tab.selection_pending = None;
                                tab.selecting = false;
                                tab.scroll_offset = 0;
                            } else if tab.scroll_offset > 0 && !grid.is_alt_screen() {
                                // Keep scrolled-up viewport pinned to the same lines while live
                                // output arrives so text doesn't jump out from under the mouse.
                                let delta =
                                    grid.total_scrollback_pushed().saturating_sub(prev_pushed)
                                        as usize;
                                if delta > 0 {
                                    tab.scroll_offset =
                                        (tab.scroll_offset + delta).min(grid.scrollback_len());
                                }
                            }
                        }
                    }
                    if tab.id == active_id && tab.selecting && !sess.grid().is_alt_screen() {
                        let (px, py) = tab.selection_pointer_px;
                        let max_scroll = sess.grid().scrollback_len();
                        let step = if py < PAD_Y {
                            let over = ((PAD_Y - py) / ch.max(1.0)).ceil() as usize;
                            let delta = over.clamp(1, 4);
                            let next = tab.scroll_offset.saturating_add(delta).min(max_scroll);
                            (next != tab.scroll_offset).then_some(next)
                        } else if py > canvas_h - PAD_Y {
                            let over = ((py - (canvas_h - PAD_Y)) / ch.max(1.0)).ceil() as usize;
                            let delta = over.clamp(1, 4);
                            let next = tab.scroll_offset.saturating_sub(delta);
                            (next != tab.scroll_offset).then_some(next)
                        } else {
                            None
                        };
                        if let Some(next_off) = step {
                            tab.scroll_offset = next_off;
                            let grid = sess.grid();
                            let cols = grid.cols().max(1);
                            let rows = grid.rows().max(1);
                            let col =
                                ((px - PAD_X) / cw).floor().clamp(0.0, (cols - 1) as f64) as usize;
                            let vis_row = if py < PAD_Y { 0 } else { rows - 1 };
                            let top = grid.viewport_top_line(next_off);
                            let pt = GridPoint {
                                line: top.saturating_add(vis_row as u64),
                                col,
                            };
                            if let Some(ref mut sel) = tab.selection {
                                sel.head = pt;
                            } else if let Some((anchor, mode, pending_alt)) =
                                tab.selection_pending.take()
                            {
                                tab.selection = Some(TerminalSelection {
                                    anchor,
                                    head: pt,
                                    mode,
                                    alt_screen: pending_alt,
                                });
                            }
                            tab_dirty = true;
                        }
                    }
                    if !tab.exited && matches!(sess.try_wait(), Ok(Some(_))) {
                        tab.exited = true;
                        tab_dirty = true;
                        meta_changed = true;
                    }
                    if prev_title.as_deref() != sess.grid().title() {
                        meta_changed = true;
                    }
                    if tab.id == active_id && tab_dirty {
                        active_dirty = true;
                    }
                }
            }
            if meta_changed {
                refresh_tabs(&app);
            }
            if active_dirty {
                t.canvas.queue_draw();
            }
            glib::ControlFlow::Continue
        });
    }
}

#[cfg(test)]
mod tests {
    use super::block_element;

    #[test]
    fn block_elements_fill_their_part_of_the_cell() {
        for c in '\u{2580}'..='\u{259F}' {
            let (rects, alpha) = block_element(c).unwrap_or_else(|| panic!("{c} has no shape"));
            assert!(alpha > 0.0 && alpha <= 1.0);
            for &[x0, y0, x1, y1] in rects {
                assert!(x0 < x1 && x1 <= 8 && y0 < y1 && y1 <= 8, "{c}: {:?}", rects);
            }
        }
        assert_eq!(block_element('█'), Some((&[[0, 0, 8, 8]][..], 1.0)));
        assert_eq!(block_element('▀'), Some((&[[0, 0, 8, 4]][..], 1.0)));
        assert_eq!(block_element('▄'), Some((&[[0, 4, 8, 8]][..], 1.0)));
        assert_eq!(block_element('▒').map(|(_, a)| a), Some(0.5));
        assert_eq!(block_element('A'), None);
        assert_eq!(block_element('─'), None);
    }
}
