//! Windows PTY backend built on ConPTY (`CreatePseudoConsole`) through `portable-pty`.
//!
//! ConPTY pipes are blocking, so a background thread drains the output pipe into a channel;
//! `read_available` then consumes it without blocking the UI thread, matching the Unix backend.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

use super::{READ_BUDGET_BYTES, READ_BUDGET_TIME};
use crate::ansi::TerminalGrid;
use crate::profiles::ShellProfile;
use crate::TerminalError;

/// A live ConPTY subprocess paired with its VT100/ANSI `TerminalGrid`.
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    output: Receiver<Vec<u8>>,
    output_closed: bool,
    child: Box<dyn Child + Send + Sync>,
    grid: TerminalGrid,
    profile: ShellProfile,
    cwd: PathBuf,
    exited_code: Option<i32>,
    pending_input: Vec<u8>,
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

        let mut cmd = CommandBuilder::new(&profile.program);
        cmd.args(&profile.args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in &profile.env {
            cmd.env(k, v);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| pty_err("spawn failed", e))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| pty_err("clone reader failed", e))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| pty_err("take writer failed", e))?;

        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name("glcode-conpty-reader".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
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
            })?;

        Ok(Self {
            master: pair.master,
            writer,
            output: rx,
            output_closed: false,
            child,
            grid: TerminalGrid::new(cols as usize, rows as usize),
            profile: profile.clone(),
            cwd: cwd.to_path_buf(),
            exited_code: None,
            pending_input: Vec::new(),
        })
    }

    fn feed(&mut self, chunk: &[u8]) {
        self.grid.feed(chunk);
        for resp in self.grid.take_responses() {
            let _ = self.write_input(&resp);
        }
    }

    /// Feeds output already received from the pseudo console into the grid, up to
    /// [`READ_BUDGET_BYTES`] / [`READ_BUDGET_TIME`] per call. Returns total bytes read.
    pub fn read_available(&mut self) -> Result<usize, TerminalError> {
        let mut total = 0usize;
        let started = Instant::now();
        self.flush_pending_input()?;
        loop {
            if total >= READ_BUDGET_BYTES || started.elapsed() >= READ_BUDGET_TIME {
                break;
            }
            match self.output.try_recv() {
                Ok(chunk) => {
                    self.feed(&chunk);
                    total += chunk.len();
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.output_closed = true;
                    let _ = self.try_wait();
                    break;
                }
            }
        }
        Ok(total)
    }

    /// Waits up to `timeout` for output, then drains whatever is available.
    pub fn read_with_timeout(&mut self, timeout: Duration) -> Result<usize, TerminalError> {
        if self.output_closed {
            return Ok(0);
        }
        match self.output.recv_timeout(timeout) {
            Ok(chunk) => {
                self.feed(&chunk);
                Ok(chunk.len() + self.read_available()?)
            }
            Err(RecvTimeoutError::Timeout) => Ok(0),
            Err(RecvTimeoutError::Disconnected) => {
                self.output_closed = true;
                let _ = self.try_wait();
                Ok(0)
            }
        }
    }

    /// Sends keyboard or paste bytes to the pseudo console. Returns `data.len()`.
    pub fn write_input(&mut self, data: &[u8]) -> Result<usize, TerminalError> {
        self.pending_input.extend_from_slice(data);
        self.flush_pending_input()?;
        Ok(data.len())
    }

    /// Bytes accepted by [`Self::write_input`] that are still waiting for the PTY.
    pub fn pending_input_len(&self) -> usize {
        self.pending_input.len()
    }

    fn flush_pending_input(&mut self) -> Result<(), TerminalError> {
        if self.pending_input.is_empty() {
            return Ok(());
        }
        let data = std::mem::take(&mut self.pending_input);
        self.writer
            .write_all(&data)
            .and_then(|_| self.writer.flush())
            .map_err(|e| pty_err("PTY write failed", e))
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
    }
}
