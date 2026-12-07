//! Error types for `glcode-db`.

use thiserror::Error;

pub type DbResult<T> = Result<T, DbError>;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("connection not found: {0}")]
    ConnectionNotFound(String),

    #[error("unsupported engine for operation: {0}")]
    UnsupportedEngine(String),

    #[error("invalid SQL or query error: {0}")]
    InvalidSql(String),

    #[error("table edit error: {0}")]
    EditError(String),

    #[error("CLI adapter command failed ({program}): {stderr}")]
    CommandFailed { program: String, stderr: String },
}
