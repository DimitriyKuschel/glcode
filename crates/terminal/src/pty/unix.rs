//! Unix PTY backend (`openpty`, `setsid`/`TIOCSCTTY`, non-blocking I/O, `TIOCSWINSZ` resize).

use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
use nix::libc;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use nix::pty::{openpty, Winsize};
use nix::unistd::{read, write};

use super::{READ_BUDGET_BYTES, READ_BUDGET_TIME};
use crate::ansi::TerminalGrid;
use crate::profiles::ShellProfile;
use crate::TerminalError;

/// A live Unix PTY subprocess paired with its VT100/ANSI `TerminalGrid`.
pub struct PtySession {
    master: OwnedFd,
    child: Child,
    grid: TerminalGrid,
    profile: ShellProfile,
    cwd: PathBuf,
    exited_code: Option<i32>,
    /// Input accepted by [`Self::write_input`] that the PTY could not take yet (`EAGAIN`).
    pending_input: Vec<u8>,
}

impl PtySession {
    /// Spawns `profile` attached to a newly allocated Unix PTY with controlling terminal setup.
    pub fn spawn(
        profile: &ShellProfile,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<Self, TerminalError> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let winsize = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let pty = openpty(Some(&winsize), None)
            .map_err(|e| TerminalError::Pty(format!("openpty failed: {e}")))?;

        // Configure master fd as non-blocking and close-on-exec so the child never holds master open.
        let cur_fl = fcntl(pty.master.as_raw_fd(), FcntlArg::F_GETFL)
            .map_err(|e| TerminalError::Pty(format!("F_GETFL failed: {e}")))?;
        let mut oflags = OFlag::from_bits_truncate(cur_fl);
        oflags.insert(OFlag::O_NONBLOCK);
        fcntl(pty.master.as_raw_fd(), FcntlArg::F_SETFL(oflags))
            .map_err(|e| TerminalError::Pty(format!("F_SETFL O_NONBLOCK failed: {e}")))?;

        // Close-on-exec on both ends right away: other threads (LSP, git, docker workers) spawn
        // processes concurrently and must not inherit them. A leaked slave hides the shell's
        // exit (no EIO); a leaked master keeps the session alive after its tab is closed.
        for fd in [pty.master.as_raw_fd(), pty.slave.as_raw_fd()] {
            let cur_fd = fcntl(fd, FcntlArg::F_GETFD)
                .map_err(|e| TerminalError::Pty(format!("F_GETFD failed: {e}")))?;
            let mut fdflags = FdFlag::from_bits_truncate(cur_fd);
            fdflags.insert(FdFlag::FD_CLOEXEC);
            fcntl(fd, FcntlArg::F_SETFD(fdflags))
                .map_err(|e| TerminalError::Pty(format!("F_SETFD FD_CLOEXEC failed: {e}")))?;
        }

        let slave_stdin: Stdio = pty.slave.try_clone()?.into();
        let slave_stdout: Stdio = pty.slave.try_clone()?.into();
        let slave_stderr: Stdio = pty.slave.try_clone()?.into();

        let mut cmd = Command::new(&profile.program);
        cmd.args(&profile.args)
            .current_dir(cwd)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .envs(&profile.env)
            .stdin(slave_stdin)
            .stdout(slave_stdout)
            .stderr(slave_stderr);

        // SAFETY: `pre_exec` runs after `fork()` and after std has dup2'd the PTY slave onto
        // fds 0/1/2. We invoke only async-signal-safe syscalls (`setsid` and `ioctl(TIOCSCTTY)`).
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let child = cmd.spawn()?;
        // Explicitly drop parent's handle to the slave fd so EOF/EIO is observed cleanly on child exit.
        drop(pty.slave);

        Ok(Self {
            master: pty.master,
            child,
            grid: TerminalGrid::new(cols as usize, rows as usize),
            profile: profile.clone(),
            cwd: cwd.to_path_buf(),
            exited_code: None,
            pending_input: Vec::new(),
        })
    }

    /// Reads available bytes from the non-blocking PTY master into `TerminalGrid`, up to
    /// [`READ_BUDGET_BYTES`] / [`READ_BUDGET_TIME`] per call; call again (e.g. on the next UI
    /// tick) for the rest. Also flushes input queued by [`Self::write_input`].
    ///
    /// Returns total bytes read. Treats `EAGAIN`/`EWOULDBLOCK` and Linux PTY close `EIO` cleanly.
    pub fn read_available(&mut self) -> Result<usize, TerminalError> {
        let mut total = 0usize;
        let mut buf = [0u8; 4096];
        let started = Instant::now();
        self.flush_pending_input()?;

        loop {
            if total >= READ_BUDGET_BYTES || started.elapsed() >= READ_BUDGET_TIME {
                break;
            }
            match read(self.master.as_raw_fd(), &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.grid.feed(&buf[..n]);
                    let responses = self.grid.take_responses();
                    for resp in responses {
                        let _ = self.write_input(&resp);
                    }
                    total += n;
                }
                Err(Errno::EAGAIN) => break,
                Err(Errno::EIO) => {
                    // On Linux, reading from PTY master once all slave fds close yields EIO (EOF).
                    let _ = self.try_wait();
                    break;
                }
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(TerminalError::Pty(format!("PTY read failed: {e}"))),
            }
        }
        Ok(total)
    }

    /// Waits up to `timeout` for PTY readability via `poll(2)`, then drains all available output.
    pub fn read_with_timeout(&mut self, timeout: Duration) -> Result<usize, TerminalError> {
        let ms = timeout.as_millis().min(u16::MAX as u128) as u16;
        let mut fds = [PollFd::new(self.master.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, PollTimeout::from(ms)) {
            Ok(0) => Ok(0),
            Ok(_) => self.read_available(),
            Err(Errno::EINTR) => Ok(0),
            Err(e) => Err(TerminalError::Pty(format!("PTY poll failed: {e}"))),
        }
    }

    /// Sends keyboard or paste bytes to the PTY master.
    ///
    /// The master is non-blocking, so a large paste can hit `EAGAIN` while the terminal's input
    /// queue is full. Whatever cannot be written now is queued and flushed by later
    /// `write_input`/`read_available` calls instead of being dropped. Returns `data.len()`.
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
        let mut written = 0usize;
        let result = loop {
            if written >= self.pending_input.len() {
                break Ok(());
            }
            match write(self.master.as_fd(), &self.pending_input[written..]) {
                Ok(0) => break Ok(()),
                Ok(n) => written += n,
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => break Ok(()),
                Err(e) => break Err(TerminalError::Pty(format!("PTY write failed: {e}"))),
            }
        };
        self.pending_input.drain(..written);
        result
    }

    /// Resizes both the kernel PTY window (`TIOCSWINSZ`, triggering `SIGWINCH`) and the grid.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TerminalError> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let ws = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: Valid open PTY master fd and pointer to initialized `Winsize`.
        let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) };
        if rc == -1 {
            return Err(TerminalError::Io(io::Error::last_os_error()));
        }
        self.grid.resize(cols as usize, rows as usize);
        Ok(())
    }

    /// Checks whether the child process has exited without blocking.
    pub fn try_wait(&mut self) -> Result<Option<i32>, TerminalError> {
        if let Some(code) = self.exited_code {
            return Ok(Some(code));
        }
        if let Some(status) = self.child.try_wait()? {
            let code = status.code().unwrap_or(-1);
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
                self.exited_code = Some(status.code().unwrap_or(-1));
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
