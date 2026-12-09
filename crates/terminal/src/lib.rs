//! Embedded PTY terminal emulator for GLCode.
//!
//! Provides a clean-room VT100/ANSI/xterm screen grid with scrollback search,
//! alternate screen buffer, and OSC 133 shell integration; clickable file:line
//! and URL link detection; shell/container/SSH profile & venv/nvm activation;
//! and a real PTY session manager (Unix PTY or Windows ConPTY) with tabs and split panes.

pub mod ansi;
pub mod links;
pub mod profiles;
pub mod pty;

use thiserror::Error;

pub use ansi::{
    encode_terminal_key, AnsiColor, Cell, CellStyle, CommandRecord, GridPoint, KeyModifiers,
    MouseButton, MouseEncoding, MouseEventKind, MouseTrackingMode, Osc133Event, SearchMatch,
    SelectionMode, TerminalGrid, TerminalKey, TerminalSelection,
};
pub use links::{detect_links, detect_links_with_spans, DetectedLink, TerminalLink};
pub use profiles::{
    detect_env_activation, detect_shell_profiles, EnvActivation, ShellKind, ShellProfile,
};
pub use pty::{
    PaneId, PaneLayout, PtySession, SplitDirection, TabId, TerminalManager, TerminalTab,
};

/// Errors produced by PTY creation, terminal I/O, or session management.
#[derive(Debug, Error)]
pub enum TerminalError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("PTY syscall error: {0}")]
    Pty(String),

    #[error("terminal tab {0} not found")]
    TabNotFound(TabId),

    #[error("terminal pane {0} not found")]
    PaneNotFound(PaneId),
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
