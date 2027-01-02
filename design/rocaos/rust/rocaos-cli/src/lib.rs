//! Shared core of the `rocaos` CLI and the `git-remote-rocaos` transport helper.

pub mod archive;
pub mod blame;
pub mod codec;
pub mod diff;
pub mod doctor;
pub mod grep;
pub mod inspect;
pub mod json;
pub mod object;
pub mod pack;
pub mod regex;
pub mod replicate;
pub mod repo;
pub mod sync;

use std::fmt;

use rocaos::RocaosError;

/// A failure with the process exit code it maps to.
#[derive(Debug)]
pub struct Error {
    pub code: u8,
    pub message: String,
}

pub const EXIT_NOT_FOUND: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_CORRUPTION: u8 = 3;
pub const EXIT_CONFLICT: u8 = 4;
pub const EXIT_IO: u8 = 5;
pub const EXIT_CLOSURE: u8 = 6;
pub const EXIT_LOCKED: u8 = 7;

impl Error {
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(EXIT_USAGE, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(EXIT_NOT_FOUND, message)
    }
    pub fn corruption(message: impl Into<String>) -> Self {
        Self::new(EXIT_CORRUPTION, format!("corruption: {}", message.into()))
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::new(EXIT_IO, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<RocaosError> for Error {
    fn from(e: RocaosError) -> Self {
        let code = match e {
            RocaosError::InvalidArgument(_) => EXIT_USAGE,
            RocaosError::NotFound => EXIT_NOT_FOUND,
            RocaosError::Closure(_) => EXIT_CLOSURE,
            RocaosError::CasConflict => EXIT_CONFLICT,
            RocaosError::Io(_) | RocaosError::PostCommit(_) | RocaosError::Poisoned(_) => EXIT_IO,
            RocaosError::Corruption(_) => EXIT_CORRUPTION,
            RocaosError::Locked(_) => EXIT_LOCKED,
        };
        Self::new(code, e.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
