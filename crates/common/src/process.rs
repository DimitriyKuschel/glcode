//! Child process trees.
//!
//! Run configurations, `npm run dev`, `sudo -E prog` and similar wrappers start grandchildren.
//! Killing only the direct child leaves those running (keeping ports and output pipes open),
//! so GLCode starts such commands in their own process group and stops the whole group.

use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// Makes `cmd` the leader of a new process group, so [`terminate_tree`] reaches every
/// process it starts. No-op on non-Unix platforms.
pub fn spawn_in_new_group(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

/// Stops `child` and its process group: `SIGTERM` first, `SIGKILL` after `grace` if anything
/// is still alive. Reaps the direct child (no zombie). Returns its exit code when known.
pub fn terminate_tree(child: &mut Child, grace: Duration) -> Option<i32> {
    if let Ok(Some(status)) = child.try_wait() {
        signal_group(child.id(), Signal::Kill);
        return status.code();
    }
    signal_group(child.id(), Signal::Term);
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            // The leader exited; make sure no member of its group survives.
            signal_group(child.id(), Signal::Kill);
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    signal_group(child.id(), Signal::Kill);
    let _ = child.kill();
    child.wait().ok().and_then(|s| s.code())
}

enum Signal {
    Term,
    Kill,
}

#[cfg(unix)]
fn signal_group(pid: u32, sig: Signal) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pid <= 1 {
        return;
    }
    let signo = match sig {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: plain syscall with a negative pid = "every process in group `pid`". The group
    // was created by `spawn_in_new_group`, so it only contains processes we started.
    unsafe {
        libc::kill(-pid, signo);
    }
}

#[cfg(not(unix))]
fn signal_group(_pid: u32, _sig: Signal) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn terminates_grandchildren_too() {
        // The shell starts a background grandchild that would outlive a plain `kill()`.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped());
        let mut child = spawn_in_new_group(&mut cmd).spawn().unwrap();
        let mut line = String::new();
        use std::io::BufRead;
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let grandchild: i32 = line.trim().parse().unwrap();
        terminate_tree(&mut child, Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: signal 0 only checks whether the process exists.
        let alive = unsafe { libc::kill(grandchild, 0) } == 0;
        assert!(!alive, "grandchild {grandchild} survived");
    }
}
