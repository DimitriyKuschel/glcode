//! Real PTY sessions (Unix `openpty` in `pty/unix.rs`, Windows ConPTY in `pty/windows.rs`)
//! behind one `PtySession` API, and `TerminalManager` for tabs and split panes.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::profiles::ShellProfile;
use crate::TerminalError;

#[cfg(unix)]
#[path = "pty/unix.rs"]
mod backend;
#[cfg(windows)]
#[path = "pty/windows.rs"]
mod backend;

pub use backend::PtySession;

/// Unique identifier for a terminal pane inside `TerminalManager`.
pub type PaneId = u64;

/// Unique identifier for a terminal tab inside `TerminalManager`.
pub type TabId = u64;

/// Most bytes [`PtySession::read_available`] consumes per call. Output beyond this stays in
/// the kernel buffer (which back-pressures the child) and is read on the next call, so a
/// program like `yes` cannot keep the UI thread inside the read loop forever.
pub const READ_BUDGET_BYTES: usize = 256 * 1024;
/// Time budget for one [`PtySession::read_available`] call.
pub const READ_BUDGET_TIME: Duration = Duration::from_millis(8);

/// Direction when splitting a terminal pane inside a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

/// Binary layout tree representing split panes inside a single terminal tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PaneLayout {
    Leaf(PaneId),
    Split {
        direction: SplitDirection,
        ratio: f32,
        first: Box<PaneLayout>,
        second: Box<PaneLayout>,
    },
}

impl PaneLayout {
    pub fn pane_ids(&self) -> Vec<PaneId> {
        match self {
            Self::Leaf(id) => vec![*id],
            Self::Split { first, second, .. } => {
                let mut ids = first.pane_ids();
                ids.extend(second.pane_ids());
                ids
            }
        }
    }

    fn split_leaf(&mut self, target: PaneId, new_pane: PaneId, direction: SplitDirection) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split {
                    direction,
                    ratio: 0.5,
                    first: Box::new(Self::Leaf(target)),
                    second: Box::new(Self::Leaf(new_pane)),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split_leaf(target, new_pane, direction)
                    || second.split_leaf(target, new_pane, direction)
            }
        }
    }

    /// Removes `target` from the layout tree; returns `None` if the tree becomes empty.
    fn remove_leaf(self, target: PaneId) -> (Option<Self>, bool) {
        match self {
            Self::Leaf(id) if id == target => (None, true),
            Self::Leaf(id) => (Some(Self::Leaf(id)), false),
            Self::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let (new_first, removed_first) = first.remove_leaf(target);
                if removed_first {
                    return match new_first {
                        None => (Some(*second), true),
                        Some(f) => (
                            Some(Self::Split {
                                direction,
                                ratio,
                                first: Box::new(f),
                                second,
                            }),
                            true,
                        ),
                    };
                }
                let (new_second, removed_second) = second.remove_leaf(target);
                if removed_second {
                    return match new_second {
                        None => (new_first, true),
                        Some(s) => (
                            Some(Self::Split {
                                direction,
                                ratio,
                                first: Box::new(new_first.expect("unchanged first")),
                                second: Box::new(s),
                            }),
                            true,
                        ),
                    };
                }
                (
                    Some(Self::Split {
                        direction,
                        ratio,
                        first: Box::new(new_first.expect("unchanged first")),
                        second: Box::new(new_second.expect("unchanged second")),
                    }),
                    false,
                )
            }
        }
    }
}

/// Serializable state of one terminal tab holding one or more split panes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalTab {
    pub id: TabId,
    pub title: String,
    pub active_pane: PaneId,
    pub layout: PaneLayout,
}

/// Manages multiple terminal tabs, split pane layouts, and their underlying live `PtySession`s.
pub struct TerminalManager {
    next_tab_id: TabId,
    next_pane_id: PaneId,
    tabs: BTreeMap<TabId, TerminalTab>,
    sessions: BTreeMap<PaneId, PtySession>,
    active_tab: Option<TabId>,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            next_tab_id: 1,
            next_pane_id: 1,
            tabs: BTreeMap::new(),
            sessions: BTreeMap::new(),
            active_tab: None,
        }
    }

    /// Opens a new terminal tab containing one live PTY pane.
    pub fn open_tab(
        &mut self,
        title: impl Into<String>,
        profile: &ShellProfile,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<(TabId, PaneId), TerminalError> {
        let session = PtySession::spawn(profile, cwd, cols, rows)?;
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        let pane_id = self.next_pane_id;
        self.next_pane_id += 1;

        self.sessions.insert(pane_id, session);
        self.tabs.insert(
            tab_id,
            TerminalTab {
                id: tab_id,
                title: title.into(),
                active_pane: pane_id,
                layout: PaneLayout::Leaf(pane_id),
            },
        );
        self.active_tab = Some(tab_id);
        Ok((tab_id, pane_id))
    }

    /// Splits `target_pane` inside `tab_id` along `direction` and spawns a new PTY pane.
    #[allow(clippy::too_many_arguments)]
    pub fn split_pane(
        &mut self,
        tab_id: TabId,
        target_pane: PaneId,
        direction: SplitDirection,
        profile: &ShellProfile,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<PaneId, TerminalError> {
        let tab = self
            .tabs
            .get(&tab_id)
            .ok_or(TerminalError::TabNotFound(tab_id))?;
        if !tab.layout.pane_ids().contains(&target_pane) {
            return Err(TerminalError::PaneNotFound(target_pane));
        }

        let session = PtySession::spawn(profile, cwd, cols, rows)?;
        let new_pane = self.next_pane_id;
        self.next_pane_id += 1;
        self.sessions.insert(new_pane, session);

        let tab_mut = self.tabs.get_mut(&tab_id).expect("verified tab");
        tab_mut.layout.split_leaf(target_pane, new_pane, direction);
        tab_mut.active_pane = new_pane;
        Ok(new_pane)
    }

    /// Closes a pane inside `tab_id`, collapsing its split or removing the tab if it was the last pane.
    ///
    /// Returns `true` if the entire tab was closed as a result.
    pub fn close_pane(&mut self, tab_id: TabId, pane_id: PaneId) -> Result<bool, TerminalError> {
        let tab = self
            .tabs
            .remove(&tab_id)
            .ok_or(TerminalError::TabNotFound(tab_id))?;
        let (remaining_layout, removed) = tab.layout.remove_leaf(pane_id);
        if !removed {
            // Restore unchanged tab before returning error.
            let restored = TerminalTab {
                layout: remaining_layout.expect("unchanged layout"),
                ..tab
            };
            self.tabs.insert(tab_id, restored);
            return Err(TerminalError::PaneNotFound(pane_id));
        }

        if let Some(mut sess) = self.sessions.remove(&pane_id) {
            let _ = sess.kill();
        }

        match remaining_layout {
            Some(layout) => {
                let active_pane = if tab.active_pane == pane_id {
                    layout.pane_ids()[0]
                } else {
                    tab.active_pane
                };
                self.tabs.insert(
                    tab_id,
                    TerminalTab {
                        id: tab.id,
                        title: tab.title,
                        active_pane,
                        layout,
                    },
                );
                Ok(false)
            }
            None => {
                if self.active_tab == Some(tab_id) {
                    self.active_tab = self.tabs.keys().next().copied();
                }
                Ok(true)
            }
        }
    }

    /// Closes an entire tab and terminates all PTY sessions within it.
    pub fn close_tab(&mut self, tab_id: TabId) -> Result<(), TerminalError> {
        let tab = self
            .tabs
            .remove(&tab_id)
            .ok_or(TerminalError::TabNotFound(tab_id))?;
        for pid in tab.layout.pane_ids() {
            if let Some(mut sess) = self.sessions.remove(&pid) {
                let _ = sess.kill();
            }
        }
        if self.active_tab == Some(tab_id) {
            self.active_tab = self.tabs.keys().next().copied();
        }
        Ok(())
    }

    pub fn tabs(&self) -> Vec<&TerminalTab> {
        self.tabs.values().collect()
    }

    pub fn active_tab(&self) -> Option<TabId> {
        self.active_tab
    }

    pub fn set_active_tab(&mut self, tab_id: TabId) -> bool {
        if self.tabs.contains_key(&tab_id) {
            self.active_tab = Some(tab_id);
            true
        } else {
            false
        }
    }

    pub fn session(&self, pane_id: PaneId) -> Option<&PtySession> {
        self.sessions.get(&pane_id)
    }

    pub fn session_mut(&mut self, pane_id: PaneId) -> Option<&mut PtySession> {
        self.sessions.get_mut(&pane_id)
    }

    /// Non-blocking poll draining available output from every open PTY session.
    pub fn poll_all(&mut self) -> usize {
        let mut total = 0usize;
        for session in self.sessions.values_mut() {
            if let Ok(n) = session.read_available() {
                total += n;
            }
        }
        total
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::profiles::ShellKind;
    use std::time::Instant;

    #[test]
    fn real_pty_runs_shell_command_and_reads_output() {
        let profile = ShellProfile::local(
            ShellKind::Sh,
            "sh-test",
            "/bin/sh",
            vec!["-c".to_string(), "echo hello_glcode_pty".to_string()],
        );
        let cwd = std::env::temp_dir();
        let mut session = PtySession::spawn(&profile, &cwd, 80, 24).expect("spawn pty");

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = session.read_with_timeout(Duration::from_millis(50));
            if session.grid().visible_text().contains("hello_glcode_pty") {
                break;
            }
            if session.try_wait().unwrap().is_some() {
                let _ = session.read_available();
                break;
            }
        }

        let output = session.grid().visible_text();
        assert!(
            output.contains("hello_glcode_pty"),
            "expected PTY output to contain 'hello_glcode_pty', got: {output:?}"
        );
    }

    #[test]
    fn real_pty_interactive_write_resize_and_terminal_manager_splits() {
        let profile = ShellProfile::local(ShellKind::Sh, "sh-interactive", "/bin/sh", Vec::new());
        let cwd = std::env::temp_dir();
        let mut mgr = TerminalManager::new();

        let (tab_id, pane1) = mgr
            .open_tab("Main", &profile, &cwd, 80, 24)
            .expect("open tab");
        let pane2 = mgr
            .split_pane(
                tab_id,
                pane1,
                SplitDirection::Vertical,
                &profile,
                &cwd,
                40,
                24,
            )
            .expect("split pane");

        assert_eq!(mgr.tabs().len(), 1);
        assert_eq!(mgr.tabs()[0].layout.pane_ids(), vec![pane1, pane2]);

        // Resize pane1 and send an echo command over the PTY stdin.
        let s1 = mgr.session_mut(pane1).unwrap();
        s1.resize(100, 30).expect("resize pty");
        assert_eq!((s1.grid().cols(), s1.grid().rows()), (100, 30));
        s1.write_input(b"echo pty_interactive_ok\nexit\n")
            .expect("write input");

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = mgr
                .session_mut(pane1)
                .unwrap()
                .read_with_timeout(Duration::from_millis(50));
            if mgr
                .session(pane1)
                .unwrap()
                .grid()
                .visible_text()
                .contains("pty_interactive_ok")
            {
                break;
            }
        }
        assert!(mgr
            .session(pane1)
            .unwrap()
            .grid()
            .visible_text()
            .contains("pty_interactive_ok"));

        // Closing pane1 collapses split leaving pane2 active; closing pane2 closes the tab.
        assert!(!mgr.close_pane(tab_id, pane1).expect("close pane1"));
        assert_eq!(mgr.tabs()[0].active_pane, pane2);
        assert!(mgr.close_pane(tab_id, pane2).expect("close pane2"));
        assert!(mgr.tabs().is_empty());
    }

    #[test]
    fn real_pty_tui_mouse_and_fkeys_drive_htop_if_installed() {
        use crate::ansi::{
            KeyModifiers, MouseButton, MouseEventKind, MouseTrackingMode, TerminalKey,
        };

        let htop = Path::new("/usr/bin/htop");
        if !htop.exists() {
            return;
        }
        let profile = ShellProfile::local(ShellKind::Sh, "htop-test", "/usr/bin/htop", Vec::new());
        let cwd = std::env::temp_dir();
        let mut session = PtySession::spawn(&profile, &cwd, 80, 24).expect("spawn htop");

        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            let _ = session.read_with_timeout(Duration::from_millis(50));
            if session.grid().mouse_tracking() != MouseTrackingMode::Off
                && session.grid().visible_text().contains("Search")
            {
                break;
            }
        }
        assert_eq!(session.grid().mouse_tracking(), MouseTrackingMode::Normal);
        assert!(session.grid().application_cursor_keys());
        assert!(!session.grid().cursor_visible());

        // Find the bottom bar cell containing "Search" and click it with our mouse encoder!
        let bottom_row = 23usize;
        let bottom_line = session.grid().line_text(bottom_row);
        let search_col = bottom_line
            .find("Search")
            .expect("htop bottom bar should render F3Search");
        let press = session
            .grid()
            .encode_mouse_event(
                MouseEventKind::Press,
                MouseButton::Left,
                search_col,
                bottom_row,
                KeyModifiers::default(),
            )
            .expect("encoded press");
        let release = session
            .grid()
            .encode_mouse_event(
                MouseEventKind::Release,
                MouseButton::Left,
                search_col,
                bottom_row,
                KeyModifiers::default(),
            )
            .expect("encoded release");
        session.write_input(&press).expect("write mouse press");
        session.write_input(&release).expect("write mouse release");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let _ = session.read_with_timeout(Duration::from_millis(50));
            if session.grid().visible_text().contains("Search:") {
                break;
            }
        }
        assert!(
            session.grid().visible_text().contains("Search:"),
            "expected mouse click on F3Search to open Search bar, got:\n{}",
            session.grid().visible_text()
        );

        // Press Esc then F10 hotkey to quit htop cleanly.
        let esc = session
            .grid()
            .encode_key(TerminalKey::Escape, KeyModifiers::default())
            .unwrap();
        let f10 = session
            .grid()
            .encode_key(TerminalKey::F(10), KeyModifiers::default())
            .unwrap();
        session.write_input(&esc).expect("write esc");
        session.write_input(&f10).expect("write f10");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut exited = None;
        while Instant::now() < deadline {
            let _ = session.read_with_timeout(Duration::from_millis(50));
            if let Ok(Some(code)) = session.try_wait() {
                exited = Some(code);
                break;
            }
        }
        assert_eq!(exited, Some(0), "expected F10 hotkey to quit htop cleanly");
    }
}
