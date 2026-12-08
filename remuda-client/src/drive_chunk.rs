//! Drive read bounds and revisioned response frames.

use serde::{Deserialize, Serialize};
use std::fmt;

pub const OPEN_DOCUMENT_MAX_BYTES: u64 = 50_000_000;

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DriveChunk {
    pub revision: String,
    pub offset: u64,
    pub size: u64,
    pub data_b64: String,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum DriveReadError {
    Denied,
    Unavailable,
    Changed,
    Transport,
    TimedOut,
    InvalidResponse,
    TooLarge,
}

impl fmt::Display for DriveReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Denied => "Document access was denied",
            Self::Unavailable => "Document could not be read",
            Self::Changed => "Document changed while loading",
            Self::Transport => "Could not reach the document service",
            Self::TimedOut => "Document read timed out",
            Self::InvalidResponse => "Document data failed verification",
            Self::TooLarge => "Open Document exceeds the 50 MB limit (50,000,000 bytes)",
        })
    }
}

impl std::error::Error for DriveReadError {}
