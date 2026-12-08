//! Drive read bounds and revisioned response frames.

use base64::{engine::general_purpose::STANDARD, Engine};
use remuda_core::drive::{validate_sha256, MAX_BLOB_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, time::Duration};

pub const CHUNK_BYTES: usize = 32 * 1024;
pub const DOCUMENT_READ_TIMEOUT: Duration = Duration::from_secs(180);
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

/// Assemble one pinned, bounded Drive object independent of its transport.
#[derive(Default)]
pub struct Transfer {
    descriptor: Option<(String, u64)>,
    bytes: Vec<u8>,
}

impl Transfer {
    pub fn offset(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub fn revision(&self) -> Option<&str> {
        self.descriptor
            .as_ref()
            .map(|(revision, _)| revision.as_str())
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub fn accept(&mut self, chunk: DriveChunk) -> Result<bool, DriveReadError> {
        let invalid = DriveReadError::InvalidResponse;
        if chunk.offset != self.bytes.len() as u64
            || chunk.size > MAX_BLOB_BYTES
            || chunk.offset > chunk.size
            || chunk.data_b64.len() > CHUNK_BYTES.div_ceil(3) * 4
            || validate_sha256(&chunk.revision).is_err()
        {
            return Err(invalid);
        }
        let (revision, size) = self
            .descriptor
            .get_or_insert((chunk.revision.clone(), chunk.size));
        if *revision != chunk.revision || *size != chunk.size {
            return Err(DriveReadError::Changed);
        }
        let bytes = STANDARD.decode(chunk.data_b64).map_err(|_| invalid)?;
        if bytes.len() as u64 != (chunk.size - chunk.offset).min(CHUNK_BYTES as u64) {
            return Err(invalid);
        }
        self.bytes.extend(bytes);
        if self.bytes.len() as u64 != *size {
            return Ok(false);
        }
        if format!("{:x}", Sha256::digest(&self.bytes)) != *revision {
            return Err(invalid);
        }
        Ok(true)
    }
}

#[cfg(test)]
#[test]
fn transfer_pins_revision_and_rejects_wrong_content_digest() {
    let content = vec![b'x'; CHUNK_BYTES + 1];
    let revision = format!("{:x}", Sha256::digest(&content));
    let first = DriveChunk {
        revision: revision.clone(),
        offset: 0,
        size: content.len() as u64,
        data_b64: STANDARD.encode(&content[..CHUNK_BYTES]),
    };
    let last = DriveChunk {
        offset: CHUNK_BYTES as u64,
        data_b64: STANDARD.encode(&content[CHUNK_BYTES..]),
        ..first.clone()
    };

    let mut transfer = Transfer::default();
    assert!(!transfer.accept(first.clone()).unwrap());
    assert_eq!(transfer.revision(), Some(revision.as_str()));
    assert_eq!(transfer.offset(), CHUNK_BYTES as u64);
    assert!(transfer.accept(last.clone()).unwrap());
    assert_eq!(transfer.into_bytes(), content);

    let mut transfer = Transfer::default();
    assert!(!transfer.accept(first).unwrap());
    let wrong = DriveChunk {
        data_b64: STANDARD.encode(b"z"),
        ..last
    };
    assert_eq!(transfer.accept(wrong), Err(DriveReadError::InvalidResponse));
}
