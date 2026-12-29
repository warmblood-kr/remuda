//! Client-side encoding and decoding of document events and receipts.

use super::{DocumentRequest, Outcome, Receipt};
use crate::{
    drive_chunk::{DriveChunk, DriveReadError, EvidenceDigest, Transfer, DOCUMENT_READ_TIMEOUT},
    drive_listing::DriveListing,
};
use remuda_core::drive::MAX_BLOB_BYTES;
use remuda_core::protocol::{Response, WorkspaceDocumentOp};
use serde::{Deserialize, Serialize};
use std::{io, time::Instant};

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Outcome(Outcome),
    Event(Option<DocumentRequest>),
    Document(String),
    Directory(DriveListing),
    Upload(remuda_core::drive::UploadReply),
    WorkspacePeers(Vec<String>),
    Chunk(DriveChunk),
    DocumentChanged,
    Accepted,
    Denied,
    Invalid,
    ReadFailed,
}

impl Reply {
    pub fn drive_error(self) -> DriveReadError {
        match self {
            Self::Denied => DriveReadError::Denied,
            Self::Outcome(Outcome::TooLarge) => DriveReadError::TooLarge,
            Self::ReadFailed => DriveReadError::Unavailable,
            Self::DocumentChanged => DriveReadError::Changed,
            _ => DriveReadError::InvalidResponse,
        }
    }

    /// Only an event response may deliver a request to the subscription.
    pub fn into_polled_document(self) -> Option<DocumentRequest> {
        match self {
            Self::Event(request) => request,
            _ => None,
        }
    }

    /// A transport reply confirms a receipt only when the listener accepted it.
    pub fn confirm_receipt(self) -> io::Result<()> {
        match self {
            Self::Accepted => Ok(()),
            Self::Denied => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "document receipt refused",
            )),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid document receipt reply",
            )),
        }
    }
}

/// Discover the workspace's document sources through the current connection.
pub fn peers(
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<Vec<String>> {
    match send(WorkspaceDocumentOp::Peers)? {
        Reply::WorkspacePeers(peers) => Ok(peers),
        _ => Err(io::Error::other("workspace document peers unavailable")),
    }
}

pub fn poll(
    instance: &str,
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<Option<DocumentRequest>> {
    poll_excluding(instance, &[], send)
}

pub fn poll_excluding(
    instance: &str,
    known: &[DocumentRequest],
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<Option<DocumentRequest>> {
    send(WorkspaceDocumentOp::Poll {
        instance: instance.to_owned(),
        known: known.iter().map(DocumentRequest::key).collect(),
    })
    .map(Reply::into_polled_document)
}

pub fn finish(
    instance: &str,
    (request, outcome): Receipt,
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<()> {
    send(WorkspaceDocumentOp::Finish {
        instance: instance.to_owned(),
        request,
        outcome,
    })
    .and_then(Reply::confirm_receipt)
}

/// Read an authorized workspace document over the caller's existing connection.
pub fn read_workspace(
    uri: &str,
    max_bytes: u64,
    request: impl FnMut(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> Result<Vec<u8>, DriveReadError> {
    read_workspace_evidence(uri, max_bytes, None, request)
}

pub fn read_workspace_evidence(
    uri: &str,
    max_bytes: u64,
    expected: Option<&EvidenceDigest>,
    mut request: impl FnMut(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> Result<Vec<u8>, DriveReadError> {
    let deadline = Instant::now() + DOCUMENT_READ_TIMEOUT;
    let mut transfer = Transfer::default();
    while Instant::now() < deadline {
        let reply = request(WorkspaceDocumentOp::ReadChunk {
            uri: uri.to_owned(),
            offset: transfer.offset(),
            revision: transfer.revision().map(str::to_owned),
        })
        .map_err(|_| DriveReadError::Transport)?;
        let chunk = match reply {
            Reply::Chunk(chunk) => chunk,
            // A helper predating workspace chunks cannot serve a whole-object fallback.
            Reply::Invalid if transfer.revision().is_none() => {
                return Err(DriveReadError::Transport)
            }
            other => return Err(other.drive_error()),
        };
        if max_bytes < MAX_BLOB_BYTES && chunk.size > max_bytes {
            return Err(DriveReadError::TooLarge);
        }
        if transfer.accept(chunk)? {
            return transfer.take_verified(expected);
        }
    }
    Err(DriveReadError::Transport)
}

pub fn decode_reply(response: Response) -> io::Result<Reply> {
    match response {
        Response::Value(value) => serde_json::from_str(&value).map_err(io::Error::other),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::other("unexpected workspace document response")),
    }
}
