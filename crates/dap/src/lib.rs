//! Unified Debug Adapter Protocol (DAP) client for GLCode.
//!
//! Provides transport-agnostic DAP framing over stdio and TCP (including incoming
//! listener mode for Xdebug 3 and reverse attach), built-in adapter registry,
//! Docker path mapping, breakpoint management, session orchestration, and inline
//! variable extraction.

pub mod adapters;
pub mod breakpoints;
pub mod protocol;
pub mod session;

use thiserror::Error;

pub use adapters::{
    AdapterConfig, AdapterRegistry, DebugAdapterKind, PathMapper, PathMapping, TransportMode,
    XdebugConfig, SWOOLE_XDEBUG_NOTE,
};
pub use breakpoints::{
    Breakpoint, BreakpointId, BreakpointKind, BreakpointManager, SourceBreakpoint,
};
pub use protocol::{
    read_frame, write_frame, DapEvent, DapMessage, DapRequest, DapResponse, DapTcpListener,
    DapTransport,
};
pub use session::{
    extract_inline_debug_values, Capabilities, DapSource, DebugSession, DisassembledInstruction,
    EvaluateResult, InlineDebugValue, MemoryData, OutputEvent, Scope, StackFrame, StoppedEvent,
    ThreadInfo, Variable, VerifiedBreakpoint,
};

/// Errors produced by the DAP client, transport, or protocol layer.
#[derive(Debug, Error)]
pub enum DapError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("malformed DAP frame: {0}")]
    Protocol(String),

    #[error("DAP request '{command}' failed: {message}")]
    RequestFailed { command: String, message: String },

    #[error("unexpected EOF while waiting for {0}")]
    UnexpectedEof(String),

    #[error("adapter configuration error: {0}")]
    Config(String),
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
