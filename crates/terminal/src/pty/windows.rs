//! Windows PTY backend built on ConPTY (`CreatePseudoConsole`) through `portable-pty`.
//!
//! Both ConPTY pipes are blocking, so each gets a worker thread and the UI thread never touches
//! them directly:
//! - a reader thread moves output into a bounded channel; when it is full the reader blocks,
//!   the output pipe fills up and the child is back-pressured, like the Unix kernel buffer;
//! - a writer thread drains input queued by [`PtySession::write_input`], so a large paste into a
//!   busy program cannot freeze the UI.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

use super::{READ_BUDGET_BYTES, READ_BUDGET_TIME};
use crate::ansi::TerminalGrid;
use crate::profiles::ShellProfile;
use crate::TerminalError;

/// Size of one read from the ConPTY output pipe.
const READ_CHUNK_BYTES: usize = 4096;
/// Output chunks buffered between the reader thread and the UI (64 × 4 KiB = 256 KiB, one
/// [`READ_BUDGET_BYTES`] worth).
const OUTPUT_CHANNEL_CHUNKS: usize = 64;

/// A live ConPTY subprocess paired with its VT100/ANSI `TerminalGrid`.
///
/// Field order matters: fields drop in declaration order, and `output` must go before `master`.
/// Dropping the receiver makes a reader blocked on a full channel fail its `send` and exit
/// (closing its pipe handle) before `ClosePseudoConsole` runs, which on Windows 10 and early
/// Windows 11 waits for the output pipe to be released.
pub struct PtySession {
    output: Receiver<Vec<u8>>,
    output_closed: bool,
    input: Sender<Vec<u8>>,
    input_pending: Arc<AtomicUsize>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    grid: TerminalGrid,
    profile: ShellProfile,
    cwd: PathBuf,
    exited_code: Option<i32>,
}

fn pty_err(context: &str, e: impl std::fmt::Display) -> TerminalError {
    TerminalError::Pty(format!("{context}: {e}"))
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    tx: SyncSender<Vec<u8>>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("glcode-conpty-reader".into())
        .spawn(move || {
            let mut buf = [0u8; READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        })
}

fn spawn_writer(
    mut writer: Box<dyn Write + Send>,
    rx: Receiver<Vec<u8>>,
    pending: Arc<AtomicUsize>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("glcode-conpty-writer".into())
        .spawn(move || {
            while let Ok(data) = rx.recv() {
                let ok = writer.write_all(&data).and_then(|_| writer.flush()).is_ok();
                pending.fetch_sub(data.len(), Ordering::AcqRel);
                if !ok {
                    break;
                }
            }
        })
}

impl PtySession {
    /// Spawns `profile` attached to a newly created ConPTY pseudo console.
    pub fn spawn(
        profile: &ShellProfile,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<Self, TerminalError> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let pair = native_pty_system()
            .openpty(size(cols, rows))
            .map_err(|e| pty_err("CreatePseudoConsole failed", e))?;

        // Take both pipe ends before spawning, so no error path below can orphan the child.
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| pty_err("clone reader failed", e))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| pty_err("take writer failed", e))?;

        let mut cmd = CommandBuilder::new(&profile.program);
        cmd.args(&profile.args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in &profile.env {
            cmd.env(k, v);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| pty_err("spawn failed", e))?;
        drop(pair.slave);

        let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(OUTPUT_CHANNEL_CHUNKS);
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let input_pending = Arc::new(AtomicUsize::new(0));
        let threads = spawn_reader(reader, out_tx)
            .and_then(|_| spawn_writer(writer, in_rx, Arc::clone(&input_pending)));
        if let Err(e) = threads {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.into());
        }

        Ok(Self {
            output: out_rx,
            output_closed: false,
            input: in_tx,
            input_pending,
            master: pair.master,
            child,
            grid: TerminalGrid::new(cols as usize, rows as usize),
            profile: profile.clone(),
            cwd: cwd.to_path_buf(),
            exited_code: None,
        })
    }

    fn feed(&mut self, chunk: &[u8]) {
        self.grid.feed(chunk);
        for resp in self.grid.take_responses() {
            let _ = self.write_input(&resp);
        }
    }

    fn mark_output_closed(&mut self) {
        self.output_closed = true;
        let _ = self.try_wait();
    }

    /// Drains received output into the grid until the per-call budget is spent; `already`
    /// counts bytes this call has consumed before.
    fn drain_output(&mut self, already: usize, started: Instant) -> usize {
        let mut total = already;
        while total < READ_BUDGET_BYTES && started.elapsed() < READ_BUDGET_TIME {
            match self.output.try_recv() {
                Ok(chunk) => {
                    self.feed(&chunk);
                    total += chunk.len();
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.mark_output_closed();
                    break;
                }
            }
        }
        total
    }

    /// Feeds output already received from the pseudo console into the grid, up to
    /// [`READ_BUDGET_BYTES`] / [`READ_BUDGET_TIME`] per call. Returns total bytes read.
    pub fn read_available(&mut self) -> Result<usize, TerminalError> {
        Ok(self.drain_output(0, Instant::now()))
    }

    /// Waits up to `timeout` for output, then drains whatever is available within the budget.
    pub fn read_with_timeout(&mut self, timeout: Duration) -> Result<usize, TerminalError> {
        if self.output_closed {
            return Ok(0);
        }
        match self.output.recv_timeout(timeout) {
            Ok(chunk) => {
                let started = Instant::now();
                self.feed(&chunk);
                Ok(self.drain_output(chunk.len(), started))
            }
            Err(RecvTimeoutError::Timeout) => Ok(0),
            Err(RecvTimeoutError::Disconnected) => {
                self.mark_output_closed();
                Ok(0)
            }
        }
    }

    /// Queues keyboard or paste bytes for the pseudo console without blocking; the writer
    /// thread delivers them. Returns `data.len()`.
    pub fn write_input(&mut self, data: &[u8]) -> Result<usize, TerminalError> {
        if data.is_empty() {
            return Ok(0);
        }
        self.input_pending.fetch_add(data.len(), Ordering::AcqRel);
        if self.input.send(data.to_vec()).is_err() {
            self.input_pending.fetch_sub(data.len(), Ordering::AcqRel);
            return Err(TerminalError::Pty(
                "PTY write failed: input pipe closed".into(),
            ));
        }
        Ok(data.len())
    }

    /// Bytes accepted by [`Self::write_input`] that the writer thread has not delivered yet.
    pub fn pending_input_len(&self) -> usize {
        self.input_pending.load(Ordering::Acquire)
    }

    /// Resizes the pseudo console (`ResizePseudoConsole`) and the grid.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        self.master
            .resize(size(cols, rows))
            .map_err(|e| pty_err("ResizePseudoConsole failed", e))?;
        self.grid.resize(cols as usize, rows as usize);
        Ok(())
    }

    /// Checks whether the child process has exited without blocking.
    pub fn try_wait(&mut self) -> Result<Option<i32>, TerminalError> {
        if let Some(code) = self.exited_code {
            return Ok(Some(code));
        }
        if let Some(status) = self.child.try_wait()? {
            let code = status.exit_code() as i32;
            self.exited_code = Some(code);
            return Ok(Some(code));
        }
        Ok(None)
    }

    /// Terminates the child process and reaps it.
    pub fn kill(&mut self) -> Result<(), TerminalError> {
        if self.exited_code.is_none() {
            let _ = self.child.kill();
            if let Ok(status) = self.child.wait() {
                self.exited_code = Some(status.exit_code() as i32);
            }
        }
        Ok(())
    }

    pub fn grid(&self) -> &TerminalGrid {
        &self.grid
    }

    pub fn grid_mut(&mut self) -> &mut TerminalGrid {
        &mut self.grid
    }

    pub fn profile(&self) -> &ShellProfile {
        &self.profile
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if self.exited_code.is_none() {
            if let Ok(None) = self.child.try_wait() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        // The fields then drop in declaration order: `output` before `master` (see the type docs).
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::ShellKind;
    use crate::pty::{SplitDirection, TerminalManager};

    fn cmd_profile(name: &str, args: &[&str]) -> ShellProfile {
        let comspec = std::env::var("ComSpec")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "cmd.exe".to_string());
        ShellProfile::local(
            ShellKind::Sh,
            name,
            comspec,
            args.iter().map(|a| a.to_string()).collect(),
        )
    }

    fn wait_for_text(session: &mut PtySession, needle: &str, secs: u64) -> String {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            let _ = session.read_with_timeout(Duration::from_millis(50));
            if session.grid().visible_text().contains(needle) {
                break;
            }
        }
        session.grid().visible_text()
    }

    #[test]
    fn conpty_runs_command_and_reads_output() {
        let profile = cmd_profile("cmd-echo", &["/C", "echo hello_glcode_conpty"]);
        let cwd = std::env::temp_dir();
        let mut session = PtySession::spawn(&profile, &cwd, 80, 24).expect("spawn conpty");
        let output = wait_for_text(&mut session, "hello_glcode_conpty", 10);
        assert!(
            output.contains("hello_glcode_conpty"),
            "expected ConPTY output to contain 'hello_glcode_conpty', got: {output:?}"
        );
    }

    #[test]
    fn conpty_interactive_write_resize_and_kill() {
        let profile = cmd_profile("cmd-interactive", &["/Q", "/K"]);
        let cwd = std::env::temp_dir();
        let mut session = PtySession::spawn(&profile, &cwd, 80, 24).expect("spawn conpty");

        session
            .write_input(b"echo typed_into_conpty\r\n")
            .expect("queue input");
        let output = wait_for_text(&mut session, "typed_into_conpty", 10);
        assert!(output.contains("typed_into_conpty"), "got: {output:?}");

        session.resize(100, 30).expect("resize");
        assert_eq!(session.grid().cols(), 100);
        assert_eq!(session.grid().rows(), 30);

        session.kill().expect("kill");
        assert!(session.try_wait().expect("try_wait").is_some());
        assert!(session.pending_input_len() == 0 || session.write_input(b"x").is_err());
    }

    #[test]
    fn terminal_manager_split_and_close_on_conpty() {
        let profile = cmd_profile("cmd-manager", &["/Q", "/K"]);
        let cwd = std::env::temp_dir();
        let mut manager = TerminalManager::new();
        let (tab, first) = manager
            .open_tab("main", &profile, &cwd, 80, 24)
            .expect("open tab");
        let second = manager
            .split_pane(tab, first, SplitDirection::Vertical, &profile, &cwd, 40, 24)
            .expect("split pane");
        assert_ne!(first, second);
        assert!(manager.session(second).is_some());

        manager
            .session_mut(second)
            .expect("second pane")
            .resize(50, 20)
            .expect("resize pane");
        assert!(!manager.close_pane(tab, second).expect("close pane"));
        assert!(manager.session(second).is_none());
        manager.close_tab(tab).expect("close tab");
        assert!(manager.tabs().is_empty());
    }
}
