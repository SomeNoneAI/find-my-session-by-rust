use thiserror::Error;

/// Unified error type across fms-core, CLI, and MCP.
#[derive(Debug, Error)]
pub enum FmsError {
    /// User-facing input, lookup, or configuration error (printed cleanly without traceback).
    #[error("{0}")]
    User(String),

    /// Missing decoder (retained for diagnostics classification parity).
    #[error("{0}")]
    DecoderMissing(String),

    /// Corrupt stream, malformed JSON, or unrecognized session header.
    #[error("{0}")]
    Parse(String),

    /// OS-level I/O or read-only database access failure.
    #[error("{0}")]
    Io(String),
}

impl From<std::io::Error> for FmsError {
    fn from(err: std::io::Error) -> Self {
        FmsError::Io(err.to_string())
    }
}

impl From<rusqlite::Error> for FmsError {
    fn from(err: rusqlite::Error) -> Self {
        FmsError::Io(err.to_string())
    }
}

pub type FmsResult<T> = Result<T, FmsError>;
