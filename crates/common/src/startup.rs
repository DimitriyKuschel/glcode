//! Process-wide startup timeline.
//!
//! Every stage of opening a project calls [`mark`]; with `GLCODE_TRACE_STARTUP` set, each mark
//! prints the milliseconds since the process started (since [`init`], called first thing in
//! `main`). [`elapsed_ms`] is always available, so a probe (`glcode gui --startup-probe`) and
//! the benchmark can check the full path, from process start to first frame, against the
//! startup budget.

use std::sync::OnceLock;
use std::time::Instant;

static PROCESS_START: OnceLock<Instant> = OnceLock::new();
static TRACE: OnceLock<bool> = OnceLock::new();

/// Records the process start. Call it as early as possible; later calls are no-ops.
pub fn init() {
    let _ = PROCESS_START.get_or_init(Instant::now);
}

/// Milliseconds since [`init`] (or since the first call into this module).
pub fn elapsed_ms() -> f64 {
    PROCESS_START
        .get_or_init(Instant::now)
        .elapsed()
        .as_secs_f64()
        * 1000.0
}

/// Whether `GLCODE_TRACE_STARTUP` is set.
pub fn tracing() -> bool {
    *TRACE.get_or_init(|| std::env::var_os("GLCODE_TRACE_STARTUP").is_some())
}

/// Prints one stage of the startup timeline (only when tracing).
pub fn mark(stage: &str) {
    if tracing() {
        eprintln!("[startup] {:>8.1} ms  {stage}", elapsed_ms());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn elapsed_is_monotonic() {
        super::init();
        let a = super::elapsed_ms();
        let b = super::elapsed_ms();
        assert!(b >= a && a >= 0.0);
    }
}
