//! Clean-room VT100/ANSI/xterm terminal emulator state machine with scrollback
//! ring buffer, alternate screen buffer, text search, and OSC 133 shell integration.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Terminal foreground/background color representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AnsiColor {
    #[default]
    Default,
    /// Standard 0-7, bright 8-15, or xterm 256-color palette index.
    Indexed(u8),
    /// 24-bit truecolor RGB value.
    Rgb(u8, u8, u8),
}

/// Visual styling attributes for a terminal grid cell (SGR state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CellStyle {
    pub fg: AnsiColor,
    pub bg: AnsiColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// A single character cell on the terminal screen.
///
/// A wide character (CJK, most emoji) occupies two cells: its own and a following `spacer`
/// cell that holds no text. Combining marks never get a cell of their own: they are composed
/// into the preceding character where Unicode has a precomposed form, else dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub ch: char,
    pub style: CellStyle,
    /// Second half of the wide character in the previous cell.
    #[serde(default)]
    pub spacer: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            style: CellStyle::default(),
            spacer: false,
        }
    }
}

impl Cell {
    /// True when this cell starts a two-cell character (its spacer follows).
    pub fn is_wide(&self) -> bool {
        !self.spacer && glcode_common::text::char_cell_width(self.ch) == 2
    }
}

/// Shell integration markers defined by the FinalTerm / OSC 133 protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Osc133Event {
    /// `OSC 133 ; A` — prompt rendering started.
    PromptStart,
    /// `OSC 133 ; B` — prompt ended; command input started.
    CommandStart,
    /// `OSC 133 ; C` — command submitted and execution started.
    CommandExecuted,
    /// `OSC 133 ; D [; exit_code]` — command finished with optional exit code.
    CommandFinished { exit_code: Option<i32> },
}

/// Structured command lifecycle tracked via OSC 133 markers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    pub id: u64,
    pub prompt_line: usize,
    pub command_line: Option<usize>,
    pub command_col_start: Option<usize>,
    pub output_start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub command_text: String,
    pub exit_code: Option<i32>,
    pub finished: bool,
}

/// Match returned by `TerminalGrid::search_scrollback`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
    /// 0-based absolute line index across `scrollback` followed by visible rows.
    pub line_index: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub line_text: String,
}

/// Stable character-cell coordinate in a `TerminalGrid`.
/// On the main screen `line` is `total_scrollback_evicted + abs_index` so selections remain
/// anchored even while new output scrolls in; on the alternate screen `line` is `0..rows`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GridPoint {
    pub line: u64,
    pub col: usize,
}

/// Text selection granularity inside the embedded terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SelectionMode {
    /// Character-by-character stream selection (click & drag).
    Char,
    /// Whole-word selection (double-click & drag).
    Word,
    /// Whole-line selection (triple-click & drag).
    Line,
    /// Rectangular column block selection (Alt + drag).
    Block,
}

/// Active mouse or keyboard text selection inside a `TerminalGrid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSelection {
    pub anchor: GridPoint,
    pub head: GridPoint,
    pub mode: SelectionMode,
    pub alt_screen: bool,
}

impl TerminalSelection {
    /// Returns endpoints sorted in reading order `(start, end)`.
    pub fn ordered(&self) -> (GridPoint, GridPoint) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// Active xterm mouse reporting protocol mode (`DECSET ?9/?1000/?1002/?1003`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MouseTrackingMode {
    #[default]
    Off,
    /// `?9h` — X10 compatibility mode (press only, no release/modifiers).
    X10,
    /// `?1000h` — VT200 normal tracking (press, release, wheel).
    Normal,
    /// `?1002h` — Button-event tracking (press, release, wheel, drag while pressed).
    ButtonEvent,
    /// `?1003h` — Any-event tracking (all pointer motion plus press/release/wheel).
    AnyEvent,
}

/// Mouse coordinate encoding format (`DECSET ?1006/?1015`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MouseEncoding {
    /// Legacy X10/VT200 single-byte encoding (`ESC [ M Cb Cx Cy`).
    #[default]
    Default,
    /// `?1006h` — SGR extended coordinates (`ESC [ < Cb ; Cx ; Cy M/m`).
    Sgr,
    /// `?1015h` — urxvt decimal coordinates (`ESC [ Cb ; Cx ; Cy M`).
    Urxvt,
}

/// Mouse button reported to a terminal application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    None,
    WheelUp,
    WheelDown,
}

/// Mouse action reported to a terminal application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseEventKind {
    Press,
    Release,
    Move,
    Wheel,
}

/// Keyboard modifier flags for VT/xterm key and mouse encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl KeyModifiers {
    fn xterm_param(self) -> u8 {
        1 + u8::from(self.shift) + (u8::from(self.alt) << 1) + (u8::from(self.ctrl) << 2)
    }

    fn mouse_bits(self) -> u8 {
        (if self.shift { 4 } else { 0 })
            | (if self.alt { 8 } else { 0 })
            | (if self.ctrl { 16 } else { 0 })
    }
}

/// Logical key pressed in an embedded terminal, independent of GUI toolkit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalKey {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F(u8),
    Char(char),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum ParserState {
    Ground,
    Escape,
    CharsetSelect,
    Csi,
    Osc,
    OscEsc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScreenBackup {
    cells: Vec<Vec<Cell>>,
    #[serde(default)]
    wrapped_rows: Vec<bool>,
    cursor_row: usize,
    cursor_col: usize,
    style: CellStyle,
    scroll_top: usize,
    scroll_bottom: usize,
}

/// Stateful VT100/ANSI/xterm screen buffer with scrollback, alternate screen, and OSC 133 tracking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalGrid {
    cols: usize,
    rows: usize,
    cells: Vec<Vec<Cell>>,
    #[serde(default)]
    wrapped_rows: Vec<bool>,
    cursor_row: usize,
    cursor_col: usize,
    saved_cursor: Option<(usize, usize)>,
    current_style: CellStyle,
    scroll_top: usize,
    scroll_bottom: usize,
    scrollback: VecDeque<Vec<Cell>>,
    #[serde(default)]
    scrollback_wrapped: VecDeque<bool>,
    #[serde(default)]
    total_scrollback_evicted: u64,
    max_scrollback: usize,
    alt_active: bool,
    alt_backup: Option<ScreenBackup>,
    title: Option<String>,
    osc133_events: Vec<Osc133Event>,
    command_history: Vec<CommandRecord>,
    next_command_id: u64,
    mouse_tracking: MouseTrackingMode,
    mouse_encoding: MouseEncoding,
    app_cursor_keys: bool,
    app_keypad: bool,
    cursor_visible: bool,
    auto_wrap: bool,
    focus_reporting: bool,
    bracketed_paste: bool,
    g0_line_drawing: bool,
    charset_g0_pending: bool,
    last_char: Option<char>,
    #[serde(skip)]
    pending_responses: Vec<Vec<u8>>,
    state: ParserState,
    csi_buf: String,
    /// Raw OSC payload bytes (decoded as UTF-8 on dispatch so non-ASCII titles survive).
    osc_buf: Vec<u8>,
    utf8_buf: Vec<u8>,
}

impl TerminalGrid {
    pub const DEFAULT_MAX_SCROLLBACK: usize = 10_000;

    /// Creates a new grid with default scrollback capacity (10,000 lines).
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_scrollback(cols, rows, Self::DEFAULT_MAX_SCROLLBACK)
    }

    /// Creates a new grid with explicit scrollback ring-buffer capacity.
    pub fn with_scrollback(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            cells: vec![vec![Cell::default(); cols]; rows],
            wrapped_rows: vec![false; rows],
            cursor_row: 0,
            cursor_col: 0,
            saved_cursor: None,
            current_style: CellStyle::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            scrollback: VecDeque::new(),
            scrollback_wrapped: VecDeque::new(),
            total_scrollback_evicted: 0,
            max_scrollback,
            alt_active: false,
            alt_backup: None,
            title: None,
            osc133_events: Vec::new(),
            command_history: Vec::new(),
            next_command_id: 1,
            mouse_tracking: MouseTrackingMode::Off,
            mouse_encoding: MouseEncoding::Default,
            app_cursor_keys: false,
            app_keypad: false,
            cursor_visible: true,
            auto_wrap: true,
            focus_reporting: false,
            bracketed_paste: false,
            g0_line_drawing: false,
            charset_g0_pending: false,
            last_char: None,
            pending_responses: Vec::new(),
            state: ParserState::Ground,
            csi_buf: String::new(),
            osc_buf: Vec::new(),
            utf8_buf: Vec::new(),
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Returns `(row, col)` of the cursor (0-based).
    pub fn cursor(&self) -> (usize, usize) {
        (self.cursor_row, self.cursor_col)
    }

    /// Returns `(row, first_col, width)` of the cells the cursor is drawn over: a wide character
    /// is covered whole, and a cursor waiting to wrap stays on the last column.
    pub fn cursor_cells(&self) -> (usize, usize, usize) {
        let row = self.cursor_row;
        let is_spacer = |col: usize| self.cell(row, col).is_some_and(|c| c.spacer);
        let mut col = self.cursor_col.min(self.cols.saturating_sub(1));
        if is_spacer(col) {
            col = col.saturating_sub(1);
        }
        let width = if is_spacer(col + 1) { 2 } else { 1 };
        (row, col, width)
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt_active
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn mouse_tracking(&self) -> MouseTrackingMode {
        self.mouse_tracking
    }

    pub fn mouse_encoding(&self) -> MouseEncoding {
        self.mouse_encoding
    }

    pub fn application_cursor_keys(&self) -> bool {
        self.app_cursor_keys
    }

    pub fn application_keypad(&self) -> bool {
        self.app_keypad
    }

    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    pub fn focus_reporting(&self) -> bool {
        self.focus_reporting
    }

    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    /// Drains any pending terminal query responses (e.g. DSR `CSI 6 n`, DA `CSI c`)
    /// that should be written back to the PTY master.
    pub fn take_responses(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_responses)
    }

    /// Encodes a logical key press into VT/xterm bytes honoring DECCKM (`?1h`).
    pub fn encode_key(&self, key: TerminalKey, mods: KeyModifiers) -> Option<Vec<u8>> {
        encode_terminal_key(key, mods, self.app_cursor_keys)
    }

    /// Encodes a clipboard paste string, wrapping in bracketed paste markers when `?2004h` is set.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        if self.bracketed_paste {
            let mut out = Vec::with_capacity(text.len() + 12);
            out.extend_from_slice(b"\x1b[200~");
            out.extend_from_slice(text.as_bytes());
            out.extend_from_slice(b"\x1b[201~");
            out
        } else {
            text.as_bytes().to_vec()
        }
    }

    /// Encodes a mouse event at 0-based `(col0, row0)` according to active tracking & encoding modes.
    pub fn encode_mouse_event(
        &self,
        kind: MouseEventKind,
        button: MouseButton,
        col0: usize,
        row0: usize,
        mods: KeyModifiers,
    ) -> Option<Vec<u8>> {
        match self.mouse_tracking {
            MouseTrackingMode::Off => return None,
            MouseTrackingMode::X10 => {
                if kind != MouseEventKind::Press {
                    return None;
                }
            }
            MouseTrackingMode::Normal => {
                if kind == MouseEventKind::Move {
                    return None;
                }
            }
            MouseTrackingMode::ButtonEvent => {
                if kind == MouseEventKind::Move && button == MouseButton::None {
                    return None;
                }
            }
            MouseTrackingMode::AnyEvent => {}
        }

        let col = col0.min(self.cols.saturating_sub(1)) + 1;
        let row = row0.min(self.rows.saturating_sub(1)) + 1;

        let base_btn: u8 = match button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::None => 3,
            MouseButton::WheelUp => 64,
            MouseButton::WheelDown => 65,
        };

        let mod_bits = if self.mouse_tracking == MouseTrackingMode::X10 {
            0
        } else {
            mods.mouse_bits()
        };

        let is_release = kind == MouseEventKind::Release;
        let motion_bit = if kind == MouseEventKind::Move { 32 } else { 0 };

        match self.mouse_encoding {
            MouseEncoding::Sgr => {
                let cb = base_btn | motion_bit | mod_bits;
                let suffix = if is_release { 'm' } else { 'M' };
                Some(format!("\x1b[<{cb};{col};{row}{suffix}").into_bytes())
            }
            MouseEncoding::Urxvt => {
                let btn = if is_release { 3 } else { base_btn };
                let cb = (btn | motion_bit | mod_bits) as usize + 32;
                Some(format!("\x1b[{cb};{col};{row}M").into_bytes())
            }
            MouseEncoding::Default => {
                let btn = if is_release { 3 } else { base_btn };
                let cb = (btn | motion_bit | mod_bits).saturating_add(32);
                let cx = (col.min(223) + 32) as u8;
                let cy = (row.min(223) + 32) as u8;
                Some(vec![0x1b, b'[', b'M', cb, cx, cy])
            }
        }
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&Cell> {
        self.cells.get(row).and_then(|r| r.get(col))
    }

    pub fn osc133_events(&self) -> &[Osc133Event] {
        &self.osc133_events
    }

    pub fn command_history(&self) -> &[CommandRecord] {
        &self.command_history
    }

    /// Resizes the visible grid while preserving existing screen content.
    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(1);
        let new_rows = new_rows.max(1);

        for row in &mut self.cells {
            row.resize(new_cols, Cell::default());
            // A wide character whose spacer was cut off would overflow the right edge.
            if let Some(last) = row.last_mut() {
                if last.is_wide() {
                    *last = Cell::default();
                }
            }
        }
        self.wrapped_rows.resize(self.cells.len(), false);
        if new_rows > self.rows {
            for _ in self.rows..new_rows {
                self.cells.push(vec![Cell::default(); new_cols]);
                self.wrapped_rows.push(false);
            }
        } else if new_rows < self.rows {
            while self.cells.len() > new_rows {
                if self.cursor_row >= new_rows && !self.alt_active {
                    let top = self.cells.remove(0);
                    let wrapped = if !self.wrapped_rows.is_empty() {
                        self.wrapped_rows.remove(0)
                    } else {
                        false
                    };
                    self.push_scrollback(top, wrapped);
                    self.cursor_row = self.cursor_row.saturating_sub(1);
                } else {
                    self.cells.pop();
                    self.wrapped_rows.pop();
                }
            }
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
    }

    /// Feeds raw PTY output bytes through the VT100/ANSI/OSC state machine.
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.feed_byte(b);
        }
    }

    fn feed_byte(&mut self, b: u8) {
        match self.state {
            ParserState::Ground => self.handle_ground_byte(b),
            ParserState::Escape => self.handle_escape_byte(b),
            ParserState::CharsetSelect => {
                // Consume charset designator byte (e.g. ESC ( B or ESC ( 0) and return to ground.
                if self.charset_g0_pending {
                    self.g0_line_drawing = b == b'0';
                    self.charset_g0_pending = false;
                }
                self.state = ParserState::Ground;
            }
            ParserState::Csi => self.handle_csi_byte(b),
            ParserState::Osc => self.handle_osc_byte(b),
            ParserState::OscEsc => {
                if b == b'\\' {
                    let payload =
                        String::from_utf8_lossy(&std::mem::take(&mut self.osc_buf)).into_owned();
                    self.state = ParserState::Ground;
                    self.dispatch_osc(&payload);
                } else {
                    // Not ST: abort the OSC and treat this byte as an escape continuation,
                    // which may itself enter CSI/OSC state (so no reset to Ground after it).
                    self.osc_buf.clear();
                    self.state = ParserState::Escape;
                    self.handle_escape_byte(b);
                }
            }
        }
    }

    fn handle_ground_byte(&mut self, b: u8) {
        if !self.utf8_buf.is_empty() {
            if (b & 0b1100_0000) == 0b1000_0000 {
                self.utf8_buf.push(b);
                let expected = utf8_sequence_len(self.utf8_buf[0]);
                if self.utf8_buf.len() >= expected {
                    if let Ok(s) = std::str::from_utf8(&self.utf8_buf) {
                        let chars: Vec<char> = s.chars().collect();
                        self.utf8_buf.clear();
                        for ch in chars {
                            self.put_char(ch);
                        }
                    } else {
                        self.utf8_buf.clear();
                        self.put_char('\u{FFFD}');
                    }
                }
                return;
            } else {
                // Invalid continuation byte: flush replacement and process `b` normally.
                self.utf8_buf.clear();
                self.put_char('\u{FFFD}');
            }
        }

        match b {
            0x1b => {
                self.state = ParserState::Escape;
            }
            b'\r' => {
                self.cursor_col = 0;
            }
            b'\n' | 0x0b | 0x0c => {
                self.line_feed();
            }
            0x08 => {
                self.cursor_col = self.cursor_col.min(self.cols - 1).saturating_sub(1);
            }
            b'\t' => {
                let next_tab = ((self.cursor_col / 8) + 1) * 8;
                self.cursor_col = next_tab.min(self.cols - 1);
            }
            0x07 | 0x00 => {
                // BEL / NUL ignored visually.
            }
            0x20..=0x7e => {
                self.put_char(b as char);
            }
            0xc2..=0xf4 => {
                self.utf8_buf.push(b);
            }
            _ => {
                // Ignore unsupported C0/C1 control bytes.
            }
        }
    }

    fn handle_escape_byte(&mut self, b: u8) {
        match b {
            b'[' => {
                self.csi_buf.clear();
                self.state = ParserState::Csi;
            }
            b']' => {
                self.osc_buf.clear();
                self.state = ParserState::Osc;
            }
            b'(' => {
                self.charset_g0_pending = true;
                self.state = ParserState::CharsetSelect;
            }
            b')' | b'*' | b'+' => {
                self.charset_g0_pending = false;
                self.state = ParserState::CharsetSelect;
            }
            b'=' => {
                self.app_keypad = true;
                self.state = ParserState::Ground;
            }
            b'>' => {
                self.app_keypad = false;
                self.state = ParserState::Ground;
            }
            b'7' => {
                self.saved_cursor = Some((self.cursor_row, self.cursor_col));
                self.state = ParserState::Ground;
            }
            b'8' => {
                if let Some((r, c)) = self.saved_cursor {
                    self.cursor_row = r.min(self.rows - 1);
                    self.cursor_col = c.min(self.cols - 1);
                }
                self.state = ParserState::Ground;
            }
            b'D' => {
                self.line_feed();
                self.state = ParserState::Ground;
            }
            b'M' => {
                self.reverse_index();
                self.state = ParserState::Ground;
            }
            b'E' => {
                self.cursor_col = 0;
                self.line_feed();
                self.state = ParserState::Ground;
            }
            b'c' => {
                // RIS — full terminal reset.
                self.reset_screen();
                self.state = ParserState::Ground;
            }
            _ => {
                self.state = ParserState::Ground;
            }
        }
    }

    fn handle_csi_byte(&mut self, b: u8) {
        match b {
            // ESC aborts the sequence and starts a new one; CAN/SUB cancel it (ECMA-48).
            0x1b => {
                self.csi_buf.clear();
                self.state = ParserState::Escape;
                return;
            }
            0x18 | 0x1a => {
                self.csi_buf.clear();
                self.state = ParserState::Ground;
                return;
            }
            _ => {}
        }
        if (0x40..=0x7e).contains(&b) {
            let params = std::mem::take(&mut self.csi_buf);
            self.state = ParserState::Ground;
            self.dispatch_csi(&params, b as char);
            if matches!(b, b'K' | b'J' | b'P' | b'@' | b'X') {
                // Erasing, inserting or deleting characters can split a wide character.
                self.repair_wide_cells(self.cursor_row);
            }
        } else if self.csi_buf.len() < 256 {
            self.csi_buf.push(b as char);
        }
    }

    fn handle_osc_byte(&mut self, b: u8) {
        match b {
            0x07 => {
                let payload =
                    String::from_utf8_lossy(&std::mem::take(&mut self.osc_buf)).into_owned();
                self.state = ParserState::Ground;
                self.dispatch_osc(&payload);
            }
            0x1b => {
                self.state = ParserState::OscEsc;
            }
            _ => {
                if self.osc_buf.len() < 4096 {
                    self.osc_buf.push(b);
                }
            }
        }
    }

    fn blank_cell(&self) -> Cell {
        Cell {
            ch: ' ',
            style: CellStyle {
                bg: self.current_style.bg,
                ..CellStyle::default()
            },
            spacer: false,
        }
    }

    fn put_char(&mut self, ch: char) {
        let ch = if self.g0_line_drawing {
            dec_line_drawing_char(ch)
        } else {
            ch
        };
        // Cell widths must match the `wcwidth` the program uses for its own layout, or its
        // cursor and line editing land in the wrong column after any CJK text or emoji.
        let width = glcode_common::text::char_cell_width(ch);
        if width == 0 {
            self.put_combining(ch);
            return;
        }
        let width = width.min(self.cols);
        if self.cursor_col + width > self.cols {
            if self.auto_wrap {
                // A wide character that does not fit in the last column wraps whole (xterm).
                if self.cursor_col < self.cols {
                    self.clear_wide_fragments(self.cursor_row, self.cursor_col, 1);
                    let blank = self.blank_cell();
                    self.cells[self.cursor_row][self.cursor_col] = blank;
                }
                if let Some(w) = self.wrapped_rows.get_mut(self.cursor_row) {
                    *w = true;
                }
                self.cursor_col = 0;
                self.line_feed();
            } else {
                self.cursor_col = self.cols - width;
            }
        }
        let style = self.current_style;
        let (row, col) = (self.cursor_row, self.cursor_col);
        self.clear_wide_fragments(row, col, width);
        self.cells[row][col] = Cell {
            ch,
            style,
            spacer: false,
        };
        if width == 2 {
            self.cells[row][col + 1] = Cell {
                ch: ' ',
                style,
                spacer: true,
            };
        }
        self.last_char = Some(ch);
        // May reach `cols`: the cursor stays past the rightmost column until the next
        // printable character wraps.
        self.cursor_col += width;
    }

    /// Before cells `col..col + width` of `row` are overwritten, blanks the other half of any
    /// wide character they cut through.
    fn clear_wide_fragments(&mut self, row: usize, col: usize, width: usize) {
        let blank = self.blank_cell();
        let line = &mut self.cells[row];
        if col > 0 && line.get(col).is_some_and(|c| c.spacer) {
            line[col - 1] = blank.clone();
        }
        if line.get(col + width).is_some_and(|c| c.spacer) {
            line[col + width] = blank;
        }
    }

    /// Blanks half-characters in `row`: spacers without their wide character and wide
    /// characters without their spacer.
    fn repair_wide_cells(&mut self, row: usize) {
        let blank = self.blank_cell();
        let Some(line) = self.cells.get_mut(row) else {
            return;
        };
        for i in 0..line.len() {
            let broken = if line[i].spacer {
                i == 0 || !line[i - 1].is_wide()
            } else {
                line[i].is_wide() && !line.get(i + 1).is_some_and(|c| c.spacer)
            };
            if broken {
                line[i] = blank.clone();
            }
        }
    }

    /// A zero-width character joins the character before the cursor: composed into it where a
    /// precomposed form exists (`и` + U+0306 → `й`, as macOS writes file names), else dropped.
    /// Cells hold a single character; giving the mark a cell of its own would shift the rest
    /// of the line out of step with the program.
    fn put_combining(&mut self, mark: char) {
        let row = self.cursor_row;
        let Some(mut col) = self.cursor_col.min(self.cols).checked_sub(1) else {
            return;
        };
        if col > 0 && self.cells[row][col].spacer {
            col -= 1;
        }
        let cell = &mut self.cells[row][col];
        if let Some(composed) = glcode_common::text::compose(cell.ch, mark) {
            cell.ch = composed;
            self.last_char = Some(composed);
        }
    }

    fn line_feed(&mut self) {
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.cursor_row == self.scroll_top {
            self.scroll_down(1);
        } else {
            self.cursor_row = self.cursor_row.saturating_sub(1);
        }
    }

    /// Keeps at most `max` lines of scrollback from now on, dropping the oldest lines above
    /// that at once. Stable line numbers ([`GridPoint`]s of selections) stay valid.
    pub fn set_max_scrollback(&mut self, max: usize) {
        self.max_scrollback = max;
        let excess = self.scrollback.len().saturating_sub(max);
        self.scrollback.drain(..excess);
        self.scrollback_wrapped
            .drain(..excess.min(self.scrollback_wrapped.len()));
        self.total_scrollback_evicted = self.total_scrollback_evicted.saturating_add(excess as u64);
    }

    fn push_scrollback(&mut self, line: Vec<Cell>, wrapped: bool) {
        if self.alt_active {
            return;
        }
        if self.max_scrollback == 0 {
            // The line leaves the grid at once; stable line numbers still move past it.
            self.total_scrollback_evicted = self.total_scrollback_evicted.saturating_add(1);
            return;
        }
        if self.scrollback.len() >= self.max_scrollback {
            self.scrollback.pop_front();
            self.scrollback_wrapped.pop_front();
            self.total_scrollback_evicted = self.total_scrollback_evicted.saturating_add(1);
        }
        self.scrollback.push_back(line);
        self.scrollback_wrapped.push_back(wrapped);
    }

    fn scroll_up(&mut self, count: usize) {
        let count = count.min(self.scroll_bottom - self.scroll_top + 1);
        let blank = self.blank_cell();
        self.wrapped_rows.resize(self.rows, false);
        for _ in 0..count {
            let removed = self.cells.remove(self.scroll_top);
            let removed_wrapped = self.wrapped_rows.remove(self.scroll_top);
            if self.scroll_top == 0 && !self.alt_active {
                self.push_scrollback(removed, removed_wrapped);
            }
            self.cells
                .insert(self.scroll_bottom, vec![blank.clone(); self.cols]);
            self.wrapped_rows.insert(self.scroll_bottom, false);
        }
    }

    fn scroll_down(&mut self, count: usize) {
        let count = count.min(self.scroll_bottom - self.scroll_top + 1);
        let blank = self.blank_cell();
        self.wrapped_rows.resize(self.rows, false);
        for _ in 0..count {
            self.cells.remove(self.scroll_bottom);
            self.wrapped_rows.remove(self.scroll_bottom);
            self.cells
                .insert(self.scroll_top, vec![blank.clone(); self.cols]);
            self.wrapped_rows.insert(self.scroll_top, false);
        }
    }

    fn reset_screen(&mut self) {
        self.cells = vec![vec![Cell::default(); self.cols]; self.rows];
        self.wrapped_rows = vec![false; self.rows];
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.current_style = CellStyle::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.alt_active = false;
        self.alt_backup = None;
        self.mouse_tracking = MouseTrackingMode::Off;
        self.mouse_encoding = MouseEncoding::Default;
        self.app_cursor_keys = false;
        self.app_keypad = false;
        self.cursor_visible = true;
        self.auto_wrap = true;
        self.focus_reporting = false;
        self.bracketed_paste = false;
        self.g0_line_drawing = false;
        self.charset_g0_pending = false;
        self.last_char = None;
    }

    fn enter_alt_screen(&mut self) {
        if self.alt_active {
            return;
        }
        self.alt_backup = Some(ScreenBackup {
            cells: std::mem::replace(
                &mut self.cells,
                vec![vec![Cell::default(); self.cols]; self.rows],
            ),
            wrapped_rows: std::mem::replace(&mut self.wrapped_rows, vec![false; self.rows]),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
            style: self.current_style,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
        });
        self.alt_active = true;
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
    }

    fn leave_alt_screen(&mut self) {
        if !self.alt_active {
            return;
        }
        self.alt_active = false;
        if let Some(backup) = self.alt_backup.take() {
            // Restore the main screen at the size it was saved with and fit it to the current
            // one like any resize: a taller panel gets a scroll region over all rows, a shorter
            // one moves the top rows to the scrollback instead of dropping the bottom ones,
            // and a wide character cut by a narrower edge is blanked.
            let (cols, rows) = (self.cols, self.rows);
            self.rows = backup.cells.len();
            self.cols = backup.cells.first().map_or(0, Vec::len);
            self.cells = backup.cells;
            self.wrapped_rows = backup.wrapped_rows;
            self.cursor_row = backup.cursor_row;
            self.cursor_col = backup.cursor_col;
            self.current_style = backup.style;
            self.scroll_top = backup.scroll_top;
            self.scroll_bottom = backup.scroll_bottom;
            if (self.cols, self.rows) != (cols, rows) {
                self.resize(cols, rows);
            }
        }
    }

    fn dispatch_csi(&mut self, raw_params: &str, final_ch: char) {
        let private = raw_params.starts_with('?');
        let param_str = raw_params.trim_start_matches(['?', '>', '!']);
        let nums: Vec<usize> = if param_str.is_empty() {
            Vec::new()
        } else {
            param_str
                .split(';')
                // Clamp so `cursor + param` arithmetic below can never overflow:
                // output like `CSI 18446744073709551615 X` must not panic the GUI.
                .map(|p| p.parse::<usize>().unwrap_or(0).min(u16::MAX as usize))
                .collect()
        };

        let p0 = |default: usize| -> usize {
            nums.first().copied().filter(|&v| v > 0).unwrap_or(default)
        };
        let p1 = |default: usize| -> usize {
            nums.get(1).copied().filter(|&v| v > 0).unwrap_or(default)
        };

        if private {
            match final_ch {
                'h' => {
                    for &mode in &nums {
                        match mode {
                            1 => self.app_cursor_keys = true,
                            7 => self.auto_wrap = true,
                            9 => self.mouse_tracking = MouseTrackingMode::X10,
                            25 => self.cursor_visible = true,
                            47 | 1047 | 1049 => self.enter_alt_screen(),
                            1000 => self.mouse_tracking = MouseTrackingMode::Normal,
                            1002 => self.mouse_tracking = MouseTrackingMode::ButtonEvent,
                            1003 => self.mouse_tracking = MouseTrackingMode::AnyEvent,
                            1004 => self.focus_reporting = true,
                            1006 => self.mouse_encoding = MouseEncoding::Sgr,
                            1015 => self.mouse_encoding = MouseEncoding::Urxvt,
                            2004 => self.bracketed_paste = true,
                            _ => {}
                        }
                    }
                }
                'l' => {
                    for &mode in &nums {
                        match mode {
                            1 => self.app_cursor_keys = false,
                            7 => self.auto_wrap = false,
                            9 if self.mouse_tracking == MouseTrackingMode::X10 => {
                                self.mouse_tracking = MouseTrackingMode::Off;
                            }
                            25 => self.cursor_visible = false,
                            47 | 1047 | 1049 => self.leave_alt_screen(),
                            1000 if self.mouse_tracking == MouseTrackingMode::Normal => {
                                self.mouse_tracking = MouseTrackingMode::Off;
                            }
                            1002 if self.mouse_tracking == MouseTrackingMode::ButtonEvent => {
                                self.mouse_tracking = MouseTrackingMode::Off;
                            }
                            1003 if self.mouse_tracking == MouseTrackingMode::AnyEvent => {
                                self.mouse_tracking = MouseTrackingMode::Off;
                            }
                            1004 => self.focus_reporting = false,
                            1006 if self.mouse_encoding == MouseEncoding::Sgr => {
                                self.mouse_encoding = MouseEncoding::Default;
                            }
                            1015 if self.mouse_encoding == MouseEncoding::Urxvt => {
                                self.mouse_encoding = MouseEncoding::Default;
                            }
                            2004 => self.bracketed_paste = false,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        if raw_params.starts_with('>') {
            if final_ch == 'c' {
                // Secondary Device Attributes (DA2): VT220/xterm-compatible.
                self.pending_responses.push(b"\x1b[>0;10;1c".to_vec());
            }
            return;
        }

        match final_ch {
            'A' => {
                self.cursor_row = self.cursor_row.saturating_sub(p0(1));
            }
            'B' => {
                self.cursor_row = (self.cursor_row + p0(1)).min(self.rows - 1);
            }
            'C' => {
                let col = self.cursor_col.min(self.cols - 1);
                self.cursor_col = (col + p0(1)).min(self.cols - 1);
            }
            'D' => {
                let col = self.cursor_col.min(self.cols - 1);
                self.cursor_col = col.saturating_sub(p0(1));
            }
            'E' => {
                self.cursor_row = (self.cursor_row + p0(1)).min(self.rows - 1);
                self.cursor_col = 0;
            }
            'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(p0(1));
                self.cursor_col = 0;
            }
            'G' => {
                self.cursor_col = (p0(1) - 1).min(self.cols - 1);
            }
            'd' => {
                self.cursor_row = (p0(1) - 1).min(self.rows - 1);
            }
            'H' | 'f' => {
                self.cursor_row = (p0(1) - 1).min(self.rows - 1);
                self.cursor_col = (p1(1) - 1).min(self.cols - 1);
            }
            'b' => {
                // REP: repeat the preceding graphic character `n` times.
                if let Some(ch) = self.last_char {
                    let n = p0(1).min(self.cols.saturating_mul(self.rows));
                    for _ in 0..n {
                        self.put_char(ch);
                    }
                }
            }
            'c' if nums.is_empty() || nums[0] == 0 => {
                // Primary Device Attributes (DA1): VT220 with ANSI color.
                self.pending_responses.push(b"\x1b[?62;22c".to_vec());
            }
            'n' => match nums.first().copied().unwrap_or(0) {
                5 => self.pending_responses.push(b"\x1b[0n".to_vec()),
                6 => {
                    let row1 = self.cursor_row + 1;
                    let col1 = self.cursor_col.min(self.cols - 1) + 1;
                    self.pending_responses
                        .push(format!("\x1b[{row1};{col1}R").into_bytes());
                }
                _ => {}
            },
            'J' => {
                let mode = nums.first().copied().unwrap_or(0);
                let col = self.cursor_col.min(self.cols);
                let blank = self.blank_cell();
                self.wrapped_rows.resize(self.rows, false);
                match mode {
                    0 => {
                        self.cells[self.cursor_row][col..].fill(blank.clone());
                        self.wrapped_rows[self.cursor_row] = false;
                        for r in (self.cursor_row + 1)..self.rows {
                            self.cells[r].fill(blank.clone());
                            self.wrapped_rows[r] = false;
                        }
                    }
                    1 => {
                        for r in 0..self.cursor_row {
                            self.cells[r].fill(blank.clone());
                            self.wrapped_rows[r] = false;
                        }
                        let end = (col + 1).min(self.cols);
                        self.cells[self.cursor_row][..end].fill(blank.clone());
                    }
                    2 => {
                        for row in &mut self.cells {
                            row.fill(blank.clone());
                        }
                        self.wrapped_rows.fill(false);
                    }
                    3 => {
                        self.total_scrollback_evicted = self
                            .total_scrollback_evicted
                            .saturating_add(self.scrollback.len() as u64);
                        self.scrollback.clear();
                        self.scrollback_wrapped.clear();
                    }
                    _ => {}
                }
            }
            'K' => {
                let mode = nums.first().copied().unwrap_or(0);
                let col = self.cursor_col.min(self.cols);
                let blank = self.blank_cell();
                self.wrapped_rows.resize(self.rows, false);
                match mode {
                    0 => {
                        self.cells[self.cursor_row][col..].fill(blank.clone());
                        self.wrapped_rows[self.cursor_row] = false;
                    }
                    1 => {
                        let end = (col + 1).min(self.cols);
                        self.cells[self.cursor_row][..end].fill(blank.clone());
                    }
                    2 => {
                        self.cells[self.cursor_row].fill(blank);
                        self.wrapped_rows[self.cursor_row] = false;
                    }
                    _ => {}
                }
            }
            'S' => self.scroll_up(p0(1)),
            'T' => self.scroll_down(p0(1)),
            'L' => {
                // Repeat counts are clamped to the region size: `CSI 999999999999 L` from
                // untrusted output must not spin the UI thread for hours.
                let n = p0(1).min(self.rows);
                let blank = self.blank_cell();
                self.wrapped_rows.resize(self.rows, false);
                for _ in 0..n {
                    if self.cursor_row <= self.scroll_bottom {
                        self.cells.remove(self.scroll_bottom);
                        self.wrapped_rows.remove(self.scroll_bottom);
                        self.cells
                            .insert(self.cursor_row, vec![blank.clone(); self.cols]);
                        self.wrapped_rows.insert(self.cursor_row, false);
                    }
                }
            }
            'M' => {
                let n = p0(1).min(self.rows);
                let blank = self.blank_cell();
                self.wrapped_rows.resize(self.rows, false);
                for _ in 0..n {
                    if self.cursor_row <= self.scroll_bottom {
                        self.cells.remove(self.cursor_row);
                        self.wrapped_rows.remove(self.cursor_row);
                        self.cells
                            .insert(self.scroll_bottom, vec![blank.clone(); self.cols]);
                        self.wrapped_rows.insert(self.scroll_bottom, false);
                    }
                }
            }
            'P' => {
                let n = p0(1).min(self.cols);
                let col = self.cursor_col.min(self.cols - 1);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                for _ in 0..n {
                    if col < row.len() {
                        row.remove(col);
                        row.push(blank.clone());
                    }
                }
            }
            '@' => {
                let n = p0(1).min(self.cols);
                let col = self.cursor_col.min(self.cols - 1);
                let blank = self.blank_cell();
                let row = &mut self.cells[self.cursor_row];
                for _ in 0..n {
                    row.insert(col, blank.clone());
                    row.truncate(self.cols);
                }
            }
            'X' => {
                let n = p0(1);
                let col = self.cursor_col.min(self.cols - 1);
                let end = (col + n).min(self.cols);
                let blank = self.blank_cell();
                self.cells[self.cursor_row][col..end].fill(blank);
            }
            's' => {
                self.saved_cursor = Some((self.cursor_row, self.cursor_col));
            }
            'u' => {
                if let Some((r, c)) = self.saved_cursor {
                    self.cursor_row = r.min(self.rows - 1);
                    self.cursor_col = c.min(self.cols - 1);
                }
            }
            'r' => {
                let top = (p0(1) - 1).min(self.rows - 1);
                let bottom = (p1(self.rows) - 1).min(self.rows - 1);
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                }
                self.cursor_row = 0;
                self.cursor_col = 0;
            }
            'm' => self.apply_sgr(&nums),
            _ => {}
        }
    }

    fn apply_sgr(&mut self, nums: &[usize]) {
        if nums.is_empty() {
            self.current_style = CellStyle::default();
            return;
        }
        let mut i = 0;
        while i < nums.len() {
            match nums[i] {
                0 => self.current_style = CellStyle::default(),
                1 => self.current_style.bold = true,
                2 => self.current_style.dim = true,
                3 => self.current_style.italic = true,
                4 => self.current_style.underline = true,
                7 => self.current_style.inverse = true,
                22 => {
                    self.current_style.bold = false;
                    self.current_style.dim = false;
                }
                23 => self.current_style.italic = false,
                24 => self.current_style.underline = false,
                27 => self.current_style.inverse = false,
                30..=37 => {
                    self.current_style.fg = AnsiColor::Indexed((nums[i] - 30) as u8);
                }
                38 => {
                    if let Some((color, consumed)) = parse_extended_color(&nums[i + 1..]) {
                        self.current_style.fg = color;
                        i += consumed;
                    }
                }
                39 => self.current_style.fg = AnsiColor::Default,
                40..=47 => {
                    self.current_style.bg = AnsiColor::Indexed((nums[i] - 40) as u8);
                }
                48 => {
                    if let Some((color, consumed)) = parse_extended_color(&nums[i + 1..]) {
                        self.current_style.bg = color;
                        i += consumed;
                    }
                }
                49 => self.current_style.bg = AnsiColor::Default,
                90..=97 => {
                    self.current_style.fg = AnsiColor::Indexed((nums[i] - 90 + 8) as u8);
                }
                100..=107 => {
                    self.current_style.bg = AnsiColor::Indexed((nums[i] - 100 + 8) as u8);
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn dispatch_osc(&mut self, payload: &str) {
        let Some((code, rest)) = payload.split_once(';') else {
            return;
        };
        match code {
            "0" | "2" => {
                self.title = Some(rest.to_string());
            }
            "133" => {
                self.handle_osc_133(rest);
            }
            _ => {}
        }
    }

    fn absolute_cursor_line(&self) -> usize {
        self.scrollback.len() + self.cursor_row
    }

    fn handle_osc_133(&mut self, body: &str) {
        let mut parts = body.split(';');
        let Some(kind) = parts.next() else {
            return;
        };
        let abs_line = self.absolute_cursor_line();

        match kind {
            "A" => {
                self.osc133_events.push(Osc133Event::PromptStart);
                let id = self.next_command_id;
                self.next_command_id += 1;
                self.command_history.push(CommandRecord {
                    id,
                    prompt_line: abs_line,
                    command_line: None,
                    command_col_start: None,
                    output_start_line: None,
                    end_line: None,
                    command_text: String::new(),
                    exit_code: None,
                    finished: false,
                });
            }
            "B" => {
                self.osc133_events.push(Osc133Event::CommandStart);
                if let Some(rec) = self.command_history.last_mut().filter(|r| !r.finished) {
                    rec.command_line = Some(abs_line);
                    rec.command_col_start = Some(self.cursor_col);
                } else {
                    let id = self.next_command_id;
                    self.next_command_id += 1;
                    self.command_history.push(CommandRecord {
                        id,
                        prompt_line: abs_line,
                        command_line: Some(abs_line),
                        command_col_start: Some(self.cursor_col),
                        output_start_line: None,
                        end_line: None,
                        command_text: String::new(),
                        exit_code: None,
                        finished: false,
                    });
                }
            }
            "C" => {
                self.osc133_events.push(Osc133Event::CommandExecuted);
                let cmd_meta = self
                    .command_history
                    .last()
                    .filter(|r| !r.finished)
                    .and_then(|r| {
                        r.command_line
                            .map(|l| (l, r.command_col_start.unwrap_or(0)))
                    });
                // `start_col` is a cell column: count cells, not characters, which a wide
                // character in the prompt would make one fewer.
                let captured_cmd = cmd_meta.and_then(|(cmd_line_abs, start_col)| {
                    self.absolute_line_cells(cmd_line_abs).map(|cells| {
                        let cmd = row_to_string(cells.get(start_col..).unwrap_or_default());
                        cmd.trim().to_string()
                    })
                });
                if let Some(rec) = self.command_history.last_mut().filter(|r| !r.finished) {
                    if let Some(cmd) = captured_cmd {
                        rec.command_text = cmd;
                    }
                    rec.output_start_line = Some(abs_line);
                }
            }
            "D" => {
                let exit_code = parts
                    .next()
                    .and_then(|s| s.split(':').next())
                    .and_then(|s| s.parse::<i32>().ok());
                self.osc133_events
                    .push(Osc133Event::CommandFinished { exit_code });
                if let Some(rec) = self.command_history.last_mut().filter(|r| !r.finished) {
                    rec.exit_code = exit_code;
                    rec.end_line = Some(abs_line);
                    rec.finished = true;
                }
            }
            _ => {}
        }
    }

    fn absolute_line_cells(&self, abs_line: usize) -> Option<&[Cell]> {
        if abs_line < self.scrollback.len() {
            self.scrollback.get(abs_line).map(Vec::as_slice)
        } else {
            let vis = abs_line - self.scrollback.len();
            self.cells.get(vis).map(Vec::as_slice)
        }
    }

    /// Returns trimmed text for a visible screen row (0-based).
    pub fn line_text(&self, row: usize) -> String {
        self.cells
            .get(row)
            .map(|r| row_to_string(r))
            .unwrap_or_default()
    }

    /// Returns all visible rows joined by newlines (trailing blank lines trimmed).
    pub fn visible_text(&self) -> String {
        let mut lines: Vec<String> = self.cells.iter().map(|r| row_to_string(r)).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Returns lines currently stored in the scrollback ring buffer.
    pub fn scrollback_lines(&self) -> Vec<String> {
        self.scrollback.iter().map(|r| row_to_string(r)).collect()
    }

    /// Number of lines currently stored in the scrollback ring buffer.
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Total historical lines pushed into scrollback (including evicted ones), useful for
    /// pinning the viewport while scrolled up during live output.
    pub fn total_scrollback_pushed(&self) -> u64 {
        self.total_scrollback_evicted
            .saturating_add(self.scrollback.len() as u64)
    }

    /// Returns the stable line index of visible row 0 given `scroll_offset` lines scrolled up.
    pub fn viewport_top_line(&self, scroll_offset: usize) -> u64 {
        if self.alt_active {
            return 0;
        }
        let clamped_off = scroll_offset.min(self.scrollback.len());
        let begin = self.scrollback.len().saturating_sub(clamped_off);
        self.total_scrollback_evicted.saturating_add(begin as u64)
    }

    /// Returns the cell slice for a stable line index (spanning scrollback and live screen on the
    /// main screen, or `0..rows` on the alternate screen).
    pub fn stable_row_cells(&self, stable_line: u64) -> Option<&[Cell]> {
        if self.alt_active {
            return self.cells.get(stable_line as usize).map(Vec::as_slice);
        }
        if stable_line < self.total_scrollback_evicted {
            return None;
        }
        let abs = (stable_line - self.total_scrollback_evicted) as usize;
        if abs < self.scrollback.len() {
            self.scrollback.get(abs).map(Vec::as_slice)
        } else {
            self.cells
                .get(abs - self.scrollback.len())
                .map(Vec::as_slice)
        }
    }

    /// Returns `true` if `stable_line` soft-wrapped onto the following line.
    pub fn stable_row_wrapped(&self, stable_line: u64) -> bool {
        if self.alt_active {
            return self
                .wrapped_rows
                .get(stable_line as usize)
                .copied()
                .unwrap_or(false);
        }
        if stable_line < self.total_scrollback_evicted {
            return false;
        }
        let abs = (stable_line - self.total_scrollback_evicted) as usize;
        if abs < self.scrollback.len() {
            self.scrollback_wrapped.get(abs).copied().unwrap_or(false)
        } else {
            self.wrapped_rows
                .get(abs - self.scrollback.len())
                .copied()
                .unwrap_or(false)
        }
    }

    /// Returns the cell slice for viewport row `vis_row` (`0..rows`) when scrolled up by
    /// `scroll_offset` lines (preserves full ANSI cell styling in scrollback!).
    pub fn viewport_row_cells(&self, scroll_offset: usize, vis_row: usize) -> Option<&[Cell]> {
        if vis_row >= self.rows {
            return None;
        }
        let top = self.viewport_top_line(scroll_offset);
        self.stable_row_cells(top.saturating_add(vis_row as u64))
    }

    /// Finds inclusive `(start_col, end_col)` of the word/token containing `col` on `stable_line`.
    pub fn word_bounds_at(&self, stable_line: u64, col: usize) -> (usize, usize) {
        let Some(row) = self.stable_row_cells(stable_line) else {
            return (col, col);
        };
        if row.is_empty() {
            return (0, 0);
        }
        let col = col.min(row.len() - 1);
        // A wide character's spacer belongs to the character itself.
        let class_at = |i: usize| {
            let lead = if i > 0 && row[i].spacer { i - 1 } else { i };
            term_char_class(row[lead].ch)
        };
        let target_class = class_at(col);
        let mut start = col;
        while start > 0 && class_at(start - 1) == target_class {
            start -= 1;
        }
        let mut end = col;
        while end + 1 < row.len() && class_at(end + 1) == target_class {
            end += 1;
        }
        (start, end)
    }

    /// Resolves effective inclusive `(start, end)` bounds for `sel` honoring its `SelectionMode`.
    pub fn resolve_selection_bounds(
        &self,
        sel: &TerminalSelection,
    ) -> Option<(GridPoint, GridPoint)> {
        if sel.alt_screen != self.alt_active {
            return None;
        }
        let max_col = self.cols.saturating_sub(1);
        match sel.mode {
            SelectionMode::Char => {
                let (s, e) = sel.ordered();
                Some((
                    GridPoint {
                        line: s.line,
                        col: s.col.min(max_col),
                    },
                    GridPoint {
                        line: e.line,
                        col: e.col.min(max_col),
                    },
                ))
            }
            SelectionMode::Block => {
                let min_line = sel.anchor.line.min(sel.head.line);
                let max_line = sel.anchor.line.max(sel.head.line);
                let min_col = sel.anchor.col.min(sel.head.col).min(max_col);
                let max_col_sel = sel.anchor.col.max(sel.head.col).min(max_col);
                Some((
                    GridPoint {
                        line: min_line,
                        col: min_col,
                    },
                    GridPoint {
                        line: max_line,
                        col: max_col_sel,
                    },
                ))
            }
            SelectionMode::Line => {
                let min_line = sel.anchor.line.min(sel.head.line);
                let max_line = sel.anchor.line.max(sel.head.line);
                Some((
                    GridPoint {
                        line: min_line,
                        col: 0,
                    },
                    GridPoint {
                        line: max_line,
                        col: max_col,
                    },
                ))
            }
            SelectionMode::Word => {
                let (a0, a1) = self.word_bounds_at(sel.anchor.line, sel.anchor.col);
                let (h0, h1) = self.word_bounds_at(sel.head.line, sel.head.col);
                let a_start = GridPoint {
                    line: sel.anchor.line,
                    col: a0,
                };
                let a_end = GridPoint {
                    line: sel.anchor.line,
                    col: a1,
                };
                let h_start = GridPoint {
                    line: sel.head.line,
                    col: h0,
                };
                let h_end = GridPoint {
                    line: sel.head.line,
                    col: h1,
                };
                Some((a_start.min(h_start), a_end.max(h_end)))
            }
        }
    }

    /// Returns the inclusive column range `(start_col, end_col)` selected on `stable_line`, if any.
    pub fn selection_col_range(
        &self,
        sel: &TerminalSelection,
        stable_line: u64,
    ) -> Option<(usize, usize)> {
        let (start, end) = self.resolve_selection_bounds(sel)?;
        if stable_line < start.line || stable_line > end.line {
            return None;
        }
        let max_col = self.cols.saturating_sub(1);
        let range = match sel.mode {
            SelectionMode::Block => (start.col.min(max_col), end.col.min(max_col)),
            SelectionMode::Line => (0, max_col),
            SelectionMode::Char | SelectionMode::Word => {
                let c0 = if stable_line == start.line {
                    start.col
                } else {
                    0
                };
                let c1 = if stable_line == end.line {
                    end.col
                } else {
                    max_col
                };
                (c0.min(max_col), c1.min(max_col))
            }
        };
        Some(match self.stable_row_cells(stable_line) {
            Some(row) => widen_to_whole_chars(row, range),
            None => range,
        })
    }

    /// Extracts the plain text covered by `sel`, preserving soft-wrapped lines cleanly and
    /// trimming trailing cell padding spaces.
    pub fn extract_selection(&self, sel: &TerminalSelection) -> String {
        let Some((start, end)) = self.resolve_selection_bounds(sel) else {
            return String::new();
        };
        let mut out = String::new();
        let mut need_newline = false;
        for line in start.line..=end.line {
            let Some(row) = self.stable_row_cells(line) else {
                continue;
            };
            if need_newline {
                out.push('\n');
            }
            if row.is_empty() {
                need_newline = !self.stable_row_wrapped(line);
                continue;
            }
            let max_c = row.len() - 1;
            let (c0, c1) = match sel.mode {
                SelectionMode::Block => (start.col.min(max_c), end.col.min(max_c)),
                SelectionMode::Line => (0, max_c),
                SelectionMode::Char | SelectionMode::Word => {
                    let s = if line == start.line {
                        start.col.min(max_c)
                    } else {
                        0
                    };
                    let e = if line == end.line {
                        end.col.min(max_c)
                    } else {
                        max_c
                    };
                    (s, e)
                }
            };
            // A row that ends before the selection starts (scrollback from a narrower
            // terminal) has nothing selected: clamping would copy its last character.
            let starts_past_end = match sel.mode {
                SelectionMode::Block => start.col > max_c,
                SelectionMode::Char | SelectionMode::Word => {
                    line == start.line && start.col > max_c
                }
                SelectionMode::Line => false,
            };
            let mut seg = String::with_capacity(c1.saturating_sub(c0) + 1);
            if !starts_past_end {
                let (c0, c1) = widen_to_whole_chars(row, (c0, c1));
                for cell in row[c0..=c1].iter().filter(|c| !c.spacer) {
                    seg.push(if cell.ch == '\0' { ' ' } else { cell.ch });
                }
            }
            let wrapped = sel.mode != SelectionMode::Block
                && line < end.line
                && self.stable_row_wrapped(line);
            if !wrapped {
                let row_trimmed_cols = row
                    .iter()
                    .rposition(|c| c.ch != ' ' && c.ch != '\0')
                    .map(|idx| idx + 1)
                    .unwrap_or(0);
                if sel.mode == SelectionMode::Block || c1 + 1 >= row_trimmed_cols {
                    let trimmed = seg.trim_end_matches(' ').len();
                    seg.truncate(trimmed);
                }
            }
            out.push_str(&seg);
            need_newline = !wrapped;
        }
        out
    }

    /// Builds a `TerminalSelection` covering all non-blank content in the active buffer.
    pub fn select_all_selection(&self) -> Option<TerminalSelection> {
        let (first_line, count) = if self.alt_active {
            (0u64, self.rows as u64)
        } else {
            (
                self.total_scrollback_evicted,
                (self.scrollback.len() + self.rows) as u64,
            )
        };
        if count == 0 {
            return None;
        }
        let last_possible = first_line + count - 1;
        let mut last_non_empty = first_line;
        let mut found = false;
        for line in (first_line..=last_possible).rev() {
            if let Some(row) = self.stable_row_cells(line) {
                if row.iter().any(|c| c.ch != ' ' && c.ch != '\0') {
                    last_non_empty = line;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return None;
        }
        Some(TerminalSelection {
            anchor: GridPoint {
                line: first_line,
                col: 0,
            },
            head: GridPoint {
                line: last_non_empty,
                col: self.cols.saturating_sub(1),
            },
            mode: SelectionMode::Line,
            alt_screen: self.alt_active,
        })
    }

    /// Returns all scrollback lines followed by all visible lines.
    pub fn all_lines(&self) -> Vec<String> {
        let mut all = Vec::with_capacity(self.scrollback.len() + self.rows);
        for row in &self.scrollback {
            all.push(row_to_string(row));
        }
        for row in &self.cells {
            all.push(row_to_string(row));
        }
        all
    }

    /// Case-insensitive substring search across scrollback and visible screen lines.
    pub fn search_scrollback(&self, query: &str) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let needle = query.to_lowercase();
        let mut matches = Vec::new();

        for (line_index, line_text) in self.all_lines().into_iter().enumerate() {
            let lower = line_text.to_lowercase();
            let mut byte_offset = 0usize;
            while let Some(found) = lower[byte_offset..].find(&needle) {
                let start_byte = byte_offset + found;
                let end_byte = start_byte + needle.len();
                // Columns, not characters: wide characters take two cells.
                let col_start = display_cols(&lower[..start_byte]);
                let col_end = col_start + display_cols(&needle);
                matches.push(SearchMatch {
                    line_index,
                    col_start,
                    col_end,
                    line_text: line_text.clone(),
                });
                byte_offset = end_byte;
            }
        }
        matches
    }
}

fn display_cols(s: &str) -> usize {
    s.chars().map(glcode_common::text::char_cell_width).sum()
}

/// Widens the inclusive cell range `(c0, c1)` of `row` to whole characters. A selection that
/// starts on the right half of a wide character (its spacer) or ends on its left half takes
/// the whole character, so the highlight and the copied text agree.
fn widen_to_whole_chars(row: &[Cell], (c0, c1): (usize, usize)) -> (usize, usize) {
    let c0 = if c0 > 0 && row.get(c0).is_some_and(|c| c.spacer) {
        c0 - 1
    } else {
        c0
    };
    let c1 = if row.get(c1).is_some_and(Cell::is_wide) && row.get(c1 + 1).is_some_and(|c| c.spacer)
    {
        c1 + 1
    } else {
        c1
    };
    (c0, c1)
}

fn row_to_string(row: &[Cell]) -> String {
    let mut s: String = row.iter().filter(|c| !c.spacer).map(|c| c.ch).collect();
    let trimmed_len = s.trim_end_matches(' ').len();
    s.truncate(trimmed_len);
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TermCharClass {
    Whitespace,
    Word,
    Punct,
}

fn term_char_class(ch: char) -> TermCharClass {
    if ch == ' ' || ch == '\t' || ch == '\0' {
        TermCharClass::Whitespace
    } else if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '~' | '+') {
        TermCharClass::Word
    } else {
        TermCharClass::Punct
    }
}

fn parse_extended_color(rest: &[usize]) -> Option<(AnsiColor, usize)> {
    match *rest.first()? {
        5 => {
            let idx = *rest.get(1)?;
            Some((AnsiColor::Indexed(idx.min(255) as u8), 2))
        }
        2 => {
            let r = (*rest.get(1)?).min(255) as u8;
            let g = (*rest.get(2)?).min(255) as u8;
            let b = (*rest.get(3)?).min(255) as u8;
            Some((AnsiColor::Rgb(r, g, b), 4))
        }
        _ => None,
    }
}

fn utf8_sequence_len(first: u8) -> usize {
    if (first & 0b1110_0000) == 0b1100_0000 {
        2
    } else if (first & 0b1111_0000) == 0b1110_0000 {
        3
    } else if (first & 0b1111_1000) == 0b1111_0000 {
        4
    } else {
        1
    }
}

fn dec_line_drawing_char(ch: char) -> char {
    match ch {
        '`' => '◆',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        other => other,
    }
}

/// Encodes a logical terminal key press into xterm-256color escape bytes.
pub fn encode_terminal_key(
    key: TerminalKey,
    mods: KeyModifiers,
    app_cursor_keys: bool,
) -> Option<Vec<u8>> {
    let mp = mods.xterm_param();

    let encode_cursor = |letter: char| -> Vec<u8> {
        if mp == 1 {
            if app_cursor_keys {
                format!("\x1bO{letter}").into_bytes()
            } else {
                format!("\x1b[{letter}").into_bytes()
            }
        } else {
            format!("\x1b[1;{mp}{letter}").into_bytes()
        }
    };

    let encode_tilde = |code: u8| -> Vec<u8> {
        if mp == 1 {
            format!("\x1b[{code}~").into_bytes()
        } else {
            format!("\x1b[{code};{mp}~").into_bytes()
        }
    };

    match key {
        TerminalKey::Enter => Some(if mods.alt {
            b"\x1b\r".to_vec()
        } else {
            b"\r".to_vec()
        }),
        TerminalKey::Tab => {
            if mods.shift {
                Some(b"\x1b[Z".to_vec())
            } else if mods.alt {
                Some(b"\x1b\t".to_vec())
            } else {
                Some(b"\t".to_vec())
            }
        }
        TerminalKey::Backspace => {
            let code = if mods.ctrl { 0x08 } else { 0x7f };
            Some(if mods.alt {
                vec![0x1b, code]
            } else {
                vec![code]
            })
        }
        TerminalKey::Escape => Some(if mods.alt {
            b"\x1b\x1b".to_vec()
        } else {
            b"\x1b".to_vec()
        }),
        TerminalKey::Up => Some(encode_cursor('A')),
        TerminalKey::Down => Some(encode_cursor('B')),
        TerminalKey::Right => Some(encode_cursor('C')),
        TerminalKey::Left => Some(encode_cursor('D')),
        TerminalKey::Home => Some(encode_cursor('H')),
        TerminalKey::End => Some(encode_cursor('F')),
        TerminalKey::Insert => Some(encode_tilde(2)),
        TerminalKey::Delete => Some(encode_tilde(3)),
        TerminalKey::PageUp => Some(encode_tilde(5)),
        TerminalKey::PageDown => Some(encode_tilde(6)),
        TerminalKey::F(n) => {
            let ss3 = match n {
                1 => Some('P'),
                2 => Some('Q'),
                3 => Some('R'),
                4 => Some('S'),
                _ => None,
            };
            if let Some(ch) = ss3 {
                return Some(if mp == 1 {
                    format!("\x1bO{ch}").into_bytes()
                } else {
                    format!("\x1b[1;{mp}{ch}").into_bytes()
                });
            }
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => return None,
            };
            Some(encode_tilde(code))
        }
        TerminalKey::Char(ch) => {
            if mods.ctrl {
                let byte = if ch.is_ascii_alphabetic() {
                    (ch.to_ascii_lowercase() as u8) & 0x1f
                } else {
                    match ch {
                        ' ' | '@' | '2' => 0x00,
                        '[' | '3' => 0x1b,
                        '\\' | '4' => 0x1c,
                        ']' | '5' => 0x1d,
                        '^' | '6' => 0x1e,
                        '_' | '/' | '-' | '7' => 0x1f,
                        '8' => 0x7f,
                        _ => return None,
                    }
                };
                return Some(if mods.alt {
                    vec![0x1b, byte]
                } else {
                    vec![byte]
                });
            }
            if ch.is_control() {
                return None;
            }
            let mut buf = [0u8; 4];
            let mut out = Vec::new();
            if mods.alt {
                out.push(0x1b);
            }
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            Some(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_csi_params_do_not_panic() {
        let mut grid = TerminalGrid::with_scrollback(40, 4, 100);
        grid.feed(b"abcdefgh\x1b[5G\x1b[18446744073709551615X");
        assert_eq!(grid.cell(0, 3).unwrap().ch, 'd');
        assert_eq!(grid.cell(0, 4).unwrap().ch, ' ');
        for final_ch in [
            "A", "B", "C", "D", "E", "F", "G", "H", "L", "M", "P", "S", "T", "@", "d",
        ] {
            grid.feed(format!("\x1b[5G\x1b[18446744073709551615{final_ch}").as_bytes());
            grid.feed(
                format!("\x1b[99999999999999999999;18446744073709551615{final_ch}").as_bytes(),
            );
        }
    }

    #[test]
    fn ansi_colors_cursor_erase_alt_screen_and_scrollback_search() {
        let mut grid = TerminalGrid::with_scrollback(40, 4, 100);
        grid.feed(b"\x1b[1;3;4;31;48;2;10;20;30mERR\x1b[0m ok\r\n");
        let cell_e = grid.cell(0, 0).unwrap();
        assert_eq!(cell_e.ch, 'E');
        assert!(cell_e.style.bold);
        assert!(cell_e.style.italic);
        assert!(cell_e.style.underline);
        assert_eq!(cell_e.style.fg, AnsiColor::Indexed(1));
        assert_eq!(cell_e.style.bg, AnsiColor::Rgb(10, 20, 30));

        let cell_o = grid.cell(0, 4).unwrap();
        assert_eq!(cell_o.ch, 'o');
        assert!(!cell_o.style.bold);
        assert_eq!(cell_o.style.fg, AnsiColor::Default);

        // Push enough lines to spill line 0 into scrollback.
        grid.feed(b"line-2\r\nline-3\r\nline-4\r\nline-5 target\r\n");
        assert!(!grid.scrollback_lines().is_empty());
        assert_eq!(grid.scrollback_lines()[0], "ERR ok");

        // Search finds both scrollback and visible buffer matches (case-insensitive).
        let hits = grid.search_scrollback("err");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line_index, 0);
        assert_eq!((hits[0].col_start, hits[0].col_end), (0, 3));

        let hits2 = grid.search_scrollback("TARGET");
        assert_eq!(hits2.len(), 1);
        assert!(hits2[0].line_text.contains("line-5 target"));

        // Alternate screen buffer isolates vim/less-like apps and restores primary screen cleanly.
        let primary_before = grid.visible_text();
        grid.feed(b"\x1b[?1049h\x1b[2J\x1b[1;1HALT SCREEN");
        assert!(grid.is_alt_screen());
        assert_eq!(grid.line_text(0), "ALT SCREEN");
        grid.feed(b"\x1b[?1049l");
        assert!(!grid.is_alt_screen());
        assert_eq!(grid.visible_text(), primary_before);
    }

    #[test]
    fn osc_133_tracks_command_lifecycle_and_exit_codes() {
        let mut grid = TerminalGrid::new(80, 10);
        // Simulate a full shell prompt + command + output + exit code 0, then a failing command (exit 2).
        grid.feed(b"\x1b]133;A\x07user@host$ \x1b]133;B\x07cargo test --workspace\x1b]133;C\x07\r\ntest result: ok\r\n\x1b]133;D;0\x07");
        grid.feed(b"\x1b]133;A\x1b\\user@host$ \x1b]133;B\x1b\\false\x1b]133;C\x1b\\\r\n\x1b]133;D;2\x1b\\");

        assert_eq!(
            grid.osc133_events(),
            &[
                Osc133Event::PromptStart,
                Osc133Event::CommandStart,
                Osc133Event::CommandExecuted,
                Osc133Event::CommandFinished { exit_code: Some(0) },
                Osc133Event::PromptStart,
                Osc133Event::CommandStart,
                Osc133Event::CommandExecuted,
                Osc133Event::CommandFinished { exit_code: Some(2) },
            ]
        );

        let history = grid.command_history();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].command_text, "cargo test --workspace");
        assert_eq!(history[0].exit_code, Some(0));
        assert!(history[0].finished);
        assert_eq!(history[1].command_text, "false");
        assert_eq!(history[1].exit_code, Some(2));
        assert!(history[1].finished);
    }

    #[test]
    fn mouse_modes_decckm_fkeys_bce_and_dsr_work_for_tui_apps() {
        let mut grid = TerminalGrid::new(80, 24);
        assert_eq!(grid.mouse_tracking(), MouseTrackingMode::Off);
        assert!(grid.cursor_visible());
        assert!(!grid.application_cursor_keys());

        // Exact startup sequence emitted by htop 3.4 under TERM=xterm-256color.
        grid.feed(b"\x1b[?1049h\x1b[?1h\x1b=\x1b[?25l\x1b[?1006;1000h");
        assert!(grid.is_alt_screen());
        assert!(grid.application_cursor_keys());
        assert!(grid.application_keypad());
        assert!(!grid.cursor_visible());
        assert_eq!(grid.mouse_tracking(), MouseTrackingMode::Normal);
        assert_eq!(grid.mouse_encoding(), MouseEncoding::Sgr);

        // SGR mouse press/release on bottom bar F3Search (0-based col=19, row=23 -> 1-based 20;24).
        let press = grid
            .encode_mouse_event(
                MouseEventKind::Press,
                MouseButton::Left,
                19,
                23,
                KeyModifiers::default(),
            )
            .unwrap();
        assert_eq!(press, b"\x1b[<0;20;24M");
        let release = grid
            .encode_mouse_event(
                MouseEventKind::Release,
                MouseButton::Left,
                19,
                23,
                KeyModifiers::default(),
            )
            .unwrap();
        assert_eq!(release, b"\x1b[<0;20;24m");
        let wheel_up = grid
            .encode_mouse_event(
                MouseEventKind::Wheel,
                MouseButton::WheelUp,
                10,
                5,
                KeyModifiers::default(),
            )
            .unwrap();
        assert_eq!(wheel_up, b"\x1b[<64;11;6M");
        // Normal mode (?1000) ignores pointer motion.
        assert!(grid
            .encode_mouse_event(
                MouseEventKind::Move,
                MouseButton::Left,
                10,
                5,
                KeyModifiers::default()
            )
            .is_none());

        // ButtonEvent (?1002) reports drag motion with button held, but not hover.
        grid.feed(b"\x1b[?1002h");
        assert_eq!(
            grid.encode_mouse_event(
                MouseEventKind::Move,
                MouseButton::Left,
                10,
                5,
                KeyModifiers::default()
            ),
            Some(b"\x1b[<32;11;6M".to_vec())
        );
        assert!(grid
            .encode_mouse_event(
                MouseEventKind::Move,
                MouseButton::None,
                10,
                5,
                KeyModifiers::default()
            )
            .is_none());

        // Function keys and DECCKM cursor keys match xterm-256color terminfo.
        assert_eq!(
            grid.encode_key(TerminalKey::F(1), KeyModifiers::default()),
            Some(b"\x1bOP".to_vec())
        );
        assert_eq!(
            grid.encode_key(TerminalKey::F(3), KeyModifiers::default()),
            Some(b"\x1bOR".to_vec())
        );
        assert_eq!(
            grid.encode_key(TerminalKey::F(10), KeyModifiers::default()),
            Some(b"\x1b[21~".to_vec())
        );
        assert_eq!(
            grid.encode_key(TerminalKey::Up, KeyModifiers::default()),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            grid.encode_key(TerminalKey::Down, KeyModifiers::default()),
            Some(b"\x1bOB".to_vec())
        );
        assert_eq!(
            grid.encode_key(
                TerminalKey::F(5),
                KeyModifiers {
                    shift: true,
                    alt: false,
                    ctrl: false
                }
            ),
            Some(b"\x1b[15;2~".to_vec())
        );

        // BCE fills erased cells with active background color, and REP repeats preceding glyph.
        grid.feed(b"\x1b[1;1H\x1b[46mA\x1b[3b\x1b[K");
        assert_eq!(grid.line_text(0), "AAAA");
        assert_eq!(grid.cell(0, 10).unwrap().style.bg, AnsiColor::Indexed(6));

        // DSR cursor position query (`CSI 6 n`) produces 1-based response.
        grid.feed(b"\x1b[5;12H\x1b[6n");
        assert_eq!(grid.take_responses(), vec![b"\x1b[5;12R".to_vec()]);

        // Leaving htop restores primary screen, cursor visibility, normal cursor keys & mouse off.
        grid.feed(b"\x1b[?1002l\x1b[?1006l\x1b[?1l\x1b>\x1b[?25h\x1b[?1049l");
        assert!(!grid.is_alt_screen());
        assert!(grid.cursor_visible());
        assert!(!grid.application_cursor_keys());
        assert_eq!(grid.mouse_tracking(), MouseTrackingMode::Off);
        assert_eq!(
            grid.encode_key(TerminalKey::Up, KeyModifiers::default()),
            Some(b"\x1b[A".to_vec())
        );
    }

    #[test]
    fn lowering_the_scrollback_limit_drops_the_oldest_lines() {
        let mut grid = TerminalGrid::with_scrollback(10, 2, 100);
        for i in 0..6 {
            grid.feed(format!("line-{i}\r\n").as_bytes());
        }
        assert_eq!(grid.scrollback_len(), 5);
        let evicted = grid.total_scrollback_pushed() - grid.scrollback_len() as u64;
        grid.set_max_scrollback(2);
        assert_eq!(grid.scrollback_lines(), vec!["line-3", "line-4"]);
        assert_eq!(
            grid.total_scrollback_pushed() - grid.scrollback_len() as u64,
            evicted + 3
        );
        // New lines keep to the new limit.
        grid.feed(b"line-6\r\n");
        assert_eq!(grid.scrollback_lines(), vec!["line-4", "line-5"]);

        // A selection keeps its text while lines leave the grid, also with no scrollback.
        let line = grid.viewport_top_line(0);
        let sel = TerminalSelection {
            anchor: GridPoint { line, col: 0 },
            head: GridPoint { line, col: 5 },
            mode: SelectionMode::Char,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&sel), "line-6");
        grid.set_max_scrollback(0);
        assert_eq!(grid.scrollback_len(), 0);
        assert_eq!(grid.extract_selection(&sel), "line-6");
        grid.feed(b"line-7\r\n");
        assert_eq!(grid.extract_selection(&sel), "");
        let line = grid.viewport_top_line(0);
        let sel = TerminalSelection {
            anchor: GridPoint { line, col: 0 },
            head: GridPoint { line, col: 5 },
            ..sel
        };
        assert_eq!(grid.extract_selection(&sel), "line-7");
        grid.feed(b"line-8\r\n");
        assert_eq!(grid.extract_selection(&sel), "");
    }

    #[test]
    fn selection_modes_soft_wrap_scrollback_stability_and_alt_screen_isolation() {
        let mut grid = TerminalGrid::with_scrollback(20, 4, 4);
        // Line 0: simple text
        // Line 1-2: soft-wrapped 28-char URL across 20-col width
        // Line 3: path + flag + Cyrillic word
        grid.feed(b"hello world foo\r\n");
        grid.feed(b"https://example.com/longpath\r\n");
        grid.feed(b"src/main.rs --flag \xd1\x82\xd0\xb5\xd1\x81\xd1\x82\r\n");
        grid.feed(b"colA  colB  colC");

        // 1. Char selection (forward & reversed) + trailing space preservation vs padding trim
        let char_sel = TerminalSelection {
            anchor: GridPoint { line: 0, col: 6 },
            head: GridPoint { line: 0, col: 10 },
            mode: SelectionMode::Char,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&char_sel), "world");
        let rev_sel = TerminalSelection {
            anchor: GridPoint { line: 0, col: 10 },
            head: GridPoint { line: 0, col: 6 },
            mode: SelectionMode::Char,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&rev_sel), "world");
        // Dragging past end-of-text trims cell padding spaces
        let past_eol = TerminalSelection {
            anchor: GridPoint { line: 0, col: 12 },
            head: GridPoint { line: 0, col: 19 },
            mode: SelectionMode::Char,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&past_eol), "foo");
        // Stopping intentionally on an interior space preserves it
        let with_space = TerminalSelection {
            anchor: GridPoint { line: 0, col: 0 },
            head: GridPoint { line: 0, col: 5 },
            mode: SelectionMode::Char,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&with_space), "hello ");

        // 2. Soft-wrapped line unwraps cleanly without spurious newline
        assert!(grid.stable_row_wrapped(1));
        assert!(!grid.stable_row_wrapped(2));
        let wrapped_sel = TerminalSelection {
            anchor: GridPoint { line: 1, col: 0 },
            head: GridPoint { line: 2, col: 19 },
            mode: SelectionMode::Char,
            alt_screen: false,
        };
        assert_eq!(
            grid.extract_selection(&wrapped_sel),
            "https://example.com/longpath"
        );

        // 3. Word selection: file path, CLI flag, and Cyrillic word
        let path_word = TerminalSelection {
            anchor: GridPoint { line: 3, col: 5 },
            head: GridPoint { line: 3, col: 5 },
            mode: SelectionMode::Word,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&path_word), "src/main.rs");
        let flag_to_cyr = TerminalSelection {
            anchor: GridPoint { line: 3, col: 13 },
            head: GridPoint { line: 3, col: 20 },
            mode: SelectionMode::Word,
            alt_screen: false,
        };
        // Note: "src/main.rs --flag тест" is 23 chars -> wraps on 20-col grid!
        // Let's verify word bounds on line 3 col 13 ("--flag") specifically:
        let flag_word = TerminalSelection {
            anchor: GridPoint { line: 3, col: 13 },
            head: GridPoint { line: 3, col: 13 },
            mode: SelectionMode::Word,
            alt_screen: false,
        };
        assert_eq!(grid.extract_selection(&flag_word), "--flag");
        let _ = flag_to_cyr;

        // 4. Block selection across multiple lines
        let mut bgrid = TerminalGrid::new(20, 4);
        bgrid.feed(b"aa  111  xx\r\nbb  222  yy\r\ncc  333  zz");
        let block = TerminalSelection {
            anchor: GridPoint { line: 0, col: 4 },
            head: GridPoint { line: 2, col: 6 },
            mode: SelectionMode::Block,
            alt_screen: false,
        };
        assert_eq!(bgrid.extract_selection(&block), "111\n222\n333");
        assert_eq!(bgrid.selection_col_range(&block, 1), Some((4, 6)));
        assert_eq!(bgrid.selection_col_range(&block, 3), None);

        // 5. Scrollback styling & stable line anchoring across new output + eviction
        let mut sgrid = TerminalGrid::with_scrollback(20, 3, 3);
        sgrid.feed(b"\x1b[32mline-0\x1b[0m\r\nline-1\r\nline-2\r\nline-3\r\nline-4");
        // scrollback has [line-0, line-1] (len 2), visible has [line-2, line-3, line-4]
        assert_eq!(sgrid.scrollback_len(), 2);
        let top_cells = sgrid.viewport_row_cells(2, 0).unwrap();
        assert_eq!(top_cells[0].ch, 'l');
        assert_eq!(top_cells[0].style.fg, AnsiColor::Indexed(2));

        let anchored = TerminalSelection {
            anchor: GridPoint { line: 2, col: 0 },
            head: GridPoint { line: 2, col: 5 },
            mode: SelectionMode::Line,
            alt_screen: false,
        };
        assert_eq!(sgrid.extract_selection(&anchored), "line-2");
        // Push 2 more lines so line-0 gets evicted (max_scrollback=3); line-2 MUST stay anchored!
        sgrid.feed(b"\r\nline-5\r\nline-6");
        assert_eq!(sgrid.extract_selection(&anchored), "line-2");

        // 6. Select All covers scrollback + visible non-blank lines
        let all_sel = sgrid.select_all_selection().unwrap();
        let all_txt = sgrid.extract_selection(&all_sel);
        assert!(all_txt.contains("line-2") && all_txt.contains("line-6"));

        // 7. Alternate screen isolation
        sgrid.feed(b"\x1b[?1049hALT-SCREEN-DATA");
        assert!(sgrid.is_alt_screen());
        assert_eq!(sgrid.extract_selection(&anchored), "");
        let alt_sel = TerminalSelection {
            anchor: GridPoint { line: 0, col: 0 },
            head: GridPoint { line: 0, col: 14 },
            mode: SelectionMode::Char,
            alt_screen: true,
        };
        assert_eq!(sgrid.extract_selection(&alt_sel), "ALT-SCREEN-DATA");
        sgrid.feed(b"\x1b[?1049l");
        assert!(!sgrid.is_alt_screen());
        assert_eq!(sgrid.extract_selection(&anchored), "line-2");
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn huge_repeat_counts_are_clamped() {
        let mut g = TerminalGrid::new(80, 24);
        g.feed(b"hello\r\n");
        let t = Instant::now();
        for seq in [
            &b"\x1b[999999999999L"[..],
            b"\x1b[4000000000M",
            b"\x1b[4000000000P",
            b"\x1b[4000000000@",
        ] {
            g.feed(seq);
        }
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "took {:?}",
            t.elapsed()
        );
    }

    #[test]
    fn esc_inside_csi_starts_a_new_sequence_and_osc_title_is_utf8() {
        let mut g = TerminalGrid::new(20, 3);
        // `ESC[12` is interrupted by a full `ESC[2J`-style sequence: no stray `[` or digits.
        g.feed(b"\x1b[12\x1b[1;1Hok");
        assert!(g.line_text(0).starts_with("ok"), "{:?}", g.line_text(0));
        g.feed("\x1b]0;Заголовок 😀\x07".as_bytes());
        assert_eq!(g.title(), Some("Заголовок 😀"));
    }
}

#[cfg(test)]
mod wide_char_tests {
    use super::*;

    #[test]
    fn wide_characters_take_two_cells_and_keep_the_cursor_in_step() {
        let mut g = TerminalGrid::new(10, 3);
        g.feed("a中b".as_bytes());
        // `wcwidth` says 1 + 2 + 1: the program's cursor is at column 4.
        assert_eq!(g.cursor(), (0, 4));
        assert_eq!(g.line_text(0), "a中b");
        let row = &g.cells[0];
        assert!(row[1].is_wide() && row[2].spacer && row[3].ch == 'b');
        // Search reports cell columns.
        let m = g.search_scrollback("b");
        assert_eq!((m[0].col_start, m[0].col_end), (3, 4));
    }

    #[test]
    fn combining_marks_compose_instead_of_taking_a_cell() {
        let mut g = TerminalGrid::new(10, 3);
        // NFD "йё" as macOS writes file names, then a mark with no precomposed form.
        g.feed("и\u{306}е\u{308}x\u{301}!".as_bytes());
        assert_eq!(g.line_text(0), "йёx!");
        assert_eq!(g.cursor(), (0, 4));
    }

    #[test]
    fn wide_character_wraps_whole_and_overwrites_never_leave_halves() {
        let mut g = TerminalGrid::new(5, 3);
        g.feed("abcd中".as_bytes());
        // Only one column left on the first row: the wide character moves to the next one.
        assert_eq!(g.line_text(0), "abcd");
        assert_eq!(g.line_text(1), "中");
        assert_eq!(g.cursor(), (1, 2));
        // Overwriting the spacer half blanks the whole character.
        g.feed(b"\x1b[2;2Hx");
        assert_eq!(g.line_text(1), " x");
        // Deleting a character splits nothing.
        g.feed("\x1b[3;1H中文\x1b[3;2H\x1b[P".as_bytes());
        let row = &g.cells[2];
        assert!(row
            .iter()
            .enumerate()
            .all(|(i, c)| !c.spacer || row[i - 1].is_wide()));
        assert!(row
            .iter()
            .enumerate()
            .all(|(i, c)| !c.is_wide() || row[i + 1].spacer));
    }

    #[test]
    fn cursor_covers_both_cells_of_a_wide_character() {
        let mut g = TerminalGrid::new(6, 2);
        g.feed("a中b文".as_bytes());
        // The cursor waits to wrap past the last column, which is the spacer of `文`.
        assert_eq!(g.cursor(), (0, 6));
        assert_eq!(g.cursor_cells(), (0, 4, 2));
        for (col, expected) in [(1, (0, 1)), (2, (1, 2)), (3, (1, 2)), (4, (3, 1))] {
            g.feed(format!("\x1b[1;{col}H").as_bytes());
            assert_eq!(g.cursor_cells(), (0, expected.0, expected.1), "{col}");
        }
        // Waiting to wrap after a narrow character.
        g.feed(b"\x1b[2;1Habcdef");
        assert_eq!(g.cursor_cells(), (1, 5, 1));
    }

    #[test]
    fn selection_copies_wide_text_without_spacers() {
        let mut g = TerminalGrid::new(10, 2);
        g.feed("日本語".as_bytes());
        assert_eq!(g.visible_text(), "日本語");
        assert_eq!(g.word_bounds_at(g.viewport_top_line(0), 3), (0, 5));
    }

    /// A selection end on one half of a wide character takes the whole character, in the
    /// highlight and in the copied text alike (#45).
    #[test]
    fn selection_takes_whole_wide_characters() {
        let mut g = TerminalGrid::new(10, 2);
        g.feed("a日b".as_bytes());
        let line = g.viewport_top_line(0);
        let sel = |from: usize, to: usize, mode: SelectionMode| TerminalSelection {
            anchor: GridPoint { line, col: from },
            head: GridPoint { line, col: to },
            mode,
            alt_screen: false,
        };
        // From the right half of `日`, and to its left half.
        let s = sel(2, 3, SelectionMode::Char);
        assert_eq!(g.selection_col_range(&s, line), Some((1, 3)));
        assert_eq!(g.extract_selection(&s), "日b");
        let s = sel(0, 1, SelectionMode::Char);
        assert_eq!(g.selection_col_range(&s, line), Some((0, 2)));
        assert_eq!(g.extract_selection(&s), "a日");
        // A block selection on the right half.
        let s = sel(2, 2, SelectionMode::Block);
        assert_eq!(g.selection_col_range(&s, line), Some((1, 2)));
        assert_eq!(g.extract_selection(&s), "日");
    }

    /// The command starts at a cell column, after a prompt whose wide characters are two
    /// cells each (#46).
    #[test]
    fn osc133_command_text_follows_a_wide_prompt() {
        let mut g = TerminalGrid::new(40, 4);
        g.feed("\x1b]133;A\x07日本> \x1b]133;B\x07ls -la\x1b]133;C\x07\r\n".as_bytes());
        assert_eq!(g.command_history().last().unwrap().command_text, "ls -la");
    }

    /// Leaving a full-screen program fits the main screen to a size changed meanwhile, like
    /// any resize (#47).
    #[test]
    fn leaving_the_alt_screen_fits_the_main_screen_to_a_resize() {
        // Taller: output uses all rows, not the old scroll region.
        let mut g = TerminalGrid::new(10, 3);
        g.feed(b"\x1b[?1049h");
        g.resize(10, 6);
        g.feed(b"\x1b[?1049l");
        for i in 1..=6 {
            g.feed(format!("{i}\r\n").as_bytes());
        }
        assert_eq!(g.visible_text(), "2\n3\n4\n5\n6");

        // Shorter: the latest rows stay, the top ones go to the scrollback.
        let mut g = TerminalGrid::new(10, 5);
        g.feed(b"1\r\n2\r\n3\r\n4\r\n5");
        g.feed(b"\x1b[?1049h");
        g.resize(10, 3);
        g.feed(b"\x1b[?1049l");
        assert_eq!(g.visible_text(), "3\n4\n5");
        assert_eq!(g.scrollback_len(), 2);

        // Narrower: a wide character cut by the new edge is not left half-drawn.
        let mut g = TerminalGrid::new(4, 2);
        g.feed("ab日".as_bytes());
        g.feed(b"\x1b[?1049h");
        g.resize(3, 2);
        g.feed(b"\x1b[?1049l");
        let row = g.stable_row_cells(g.viewport_top_line(0)).unwrap();
        assert_eq!(row.len(), 3);
        assert!(!row[2].is_wide(), "{row:?}");
    }

    /// A scrollback row from a narrower terminal ends before a selection that starts to its
    /// right: nothing of it is copied (and nothing is highlighted).
    #[test]
    fn selection_right_of_a_short_scrollback_row_copies_nothing_of_it() {
        let mut g = TerminalGrid::new(4, 1);
        g.feed("ab日\r\n".as_bytes());
        g.resize(10, 1);
        let line = g.viewport_top_line(0) - 1;
        assert_eq!(g.stable_row_cells(line).map(<[Cell]>::len), Some(4));
        for mode in [SelectionMode::Block, SelectionMode::Char] {
            let s = TerminalSelection {
                anchor: GridPoint { line, col: 5 },
                head: GridPoint { line, col: 7 },
                mode,
                alt_screen: false,
            };
            assert_eq!(g.extract_selection(&s), "", "{mode:?}");
        }
    }
}
