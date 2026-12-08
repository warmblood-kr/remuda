//! Client-side encoding and decoding of document events and receipts.

use super::{DocumentRequest, Outcome, Receipt};
use crate::{drive_chunk::DriveChunk, drive_listing::DriveListing};
use remuda_core::protocol::{Response, WorkspaceDocumentOp};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Outcome(Outcome),
    Event(Option<DocumentRequest>),
    Document(String),
    Directory(DriveListing),
    WorkspacePeers(Vec<String>),
    Chunk(DriveChunk),
    DocumentChanged,
    Accepted,
    Denied,
    Invalid,
    ReadFailed,
}

impl Reply {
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

pub fn decode_reply(response: Response) -> io::Result<Reply> {
    match response {
        Response::Value(value) => serde_json::from_str(&value).map_err(io::Error::other),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::other("unexpected workspace document response")),
    }
}
