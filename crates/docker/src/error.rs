//! Error types for `glcode-docker`.

use thiserror::Error;

pub type DockerResult<T> = Result<T, DockerError>;

#[derive(Debug, Error)]
pub enum DockerError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("compose YAML parse error at line {line}: {message}")]
    ComposeParse { line: u32, message: String },

    #[error("HTTP protocol error over Docker socket: {0}")]
    HttpProtocol(String),

    #[error("Docker Engine API returned HTTP {status}: {body}")]
    HttpStatus { status: u16, body: String },

    #[error("Docker socket path not configured for runtime {0}")]
    NoSocketPath(String),

    #[error("Unix domain socket transport is unsupported on this platform")]
    UnsupportedPlatform,

    #[error("container CLI command failed ({program}): {stderr}")]
    CommandFailed { program: String, stderr: String },
}
