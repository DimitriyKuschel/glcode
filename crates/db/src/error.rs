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

    /// A transaction statement run on its own on an engine whose console starts a new
    /// session (CLI process) for every run, where it could not affect the next run.
    #[error(
        "`{0}` was not run: every run in this console uses a new database session, so a \
         transaction does not carry over to the next run, and statements run separately are \
         committed one by one. Run the whole transaction, from BEGIN to COMMIT or ROLLBACK, \
         at once: select it, or use Execute All."
    )]
    LoneTransactionStatement(String),

    /// A Redis transaction command run on its own: every run of the console uses a new
    /// connection, where it could not affect the next run.
    #[error(
        "`{0}` was not run: every run in this console uses a new Redis connection, so it would \
         not affect the next run. Run the whole transaction, from MULTI (or WATCH) to EXEC or \
         DISCARD, at once: select it, or use Execute All."
    )]
    LoneRedisTransactionCommand(String),

    #[error("CLI adapter command failed ({program}): {stderr}")]
    CommandFailed { program: String, stderr: String },
}
