//! One small error type for the whole program.
//!
//! The kind decides the exit code; the message is written for a human,
//! not for a log file. No external error-handling crate is needed at
//! this size.

use std::fmt;

pub type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug)]
pub enum AppError {
    /// Bad command line. Exit code 2, like most Unix tools.
    Usage(String),
    /// The command needs root. Exit code 77 (EX_NOPERM).
    Permission(String),
    /// Anything else that went wrong at runtime. Exit code 1.
    Runtime(String),
}

impl AppError {
    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    pub fn permission(message: impl Into<String>) -> Self {
        Self::Permission(message.into())
    }

    pub fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::Permission(_) => 77,
            Self::Runtime(_) => 1,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(m) | Self::Permission(m) | Self::Runtime(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for AppError {}
