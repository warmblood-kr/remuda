//! Bounded, revision-aware file chunks used by Drive and session file readers.

use super::store::sha256_hex;
use base64::{engine::general_purpose::STANDARD, Engine};
use remuda_core::drive::validate_sha256;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::Duration,
};

pub(crate) const DOCUMENT_READ_TIMEOUT: Duration = Duration::from_secs(180);
pub(crate) const CHUNK_BYTES: usize = 32 * 1024;
pub use remuda_client::drive_chunk::{DriveChunk, DriveReadError, OPEN_DOCUMENT_MAX_BYTES};

pub(crate) fn read_regular_chunk(
    file: &mut File,
    offset: u64,
    revision: Option<&str>,
) -> Result<DriveChunk, DriveReadError> {
    const MAX_SOURCE_BYTES: usize = 1024 * 1024;
    if offset != 0 && revision.is_none() {
        return Err(DriveReadError::Unavailable);
    }
    file.rewind().map_err(|_| DriveReadError::Unavailable)?;
    let mut bytes = Vec::new();
    file.take((MAX_SOURCE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| DriveReadError::Unavailable)?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(DriveReadError::Unavailable);
    }
    let current = sha256_hex(&bytes);
    if revision.is_some_and(|expected| expected != current) {
        return Err(DriveReadError::Changed);
    }
    let size = bytes.len() as u64;
    if offset != 0 && offset >= size {
        return Err(DriveReadError::Unavailable);
    }
    let end = (offset + CHUNK_BYTES as u64).min(size);
    Ok(DriveChunk {
        revision: current,
        offset,
        size,
        data_b64: STANDARD.encode(&bytes[offset as usize..end as usize]),
    })
}

pub(crate) fn read_workdir_chunk(
    file: &mut File,
    offset: u64,
    revision: Option<&str>,
) -> Result<DriveChunk, DriveReadError> {
    let unavailable = DriveReadError::Unavailable;
    let size = file.metadata().map_err(|_| unavailable)?.len();
    if size > OPEN_DOCUMENT_MAX_BYTES {
        return Err(DriveReadError::TooLarge);
    }
    if size <= 1024 * 1024 {
        return read_regular_chunk(file, offset, revision);
    }
    if offset >= size || (offset != 0 && revision.is_none()) {
        return Err(unavailable);
    }
    let revision = if let Some(revision) = revision {
        validate_sha256(revision).map_err(|_| unavailable)?;
        revision.to_owned()
    } else {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        let n = io::copy(&mut file.take(size + 1), &mut hasher).map_err(|_| unavailable)?;
        if n != size {
            return Err(DriveReadError::Changed);
        }
        format!("{:x}", hasher.finalize())
    };
    // Later requests reopen through the confined workdir. The recipient
    // validates the original SHA-256 after assembling the ranges.
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| unavailable)?;
    let mut bytes = vec![0; (size - offset).min(CHUNK_BYTES as u64) as usize];
    file.read_exact(&mut bytes)
        .map_err(|_| DriveReadError::Changed)?;
    Ok(DriveChunk {
        revision,
        offset,
        size,
        data_b64: STANDARD.encode(bytes),
    })
}
