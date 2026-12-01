use crate::net::browser::{
    read_cluster_session_file_limit, read_session_file_using_limit, read_workspace_document_using,
    DocumentRequest, DriveReadError, Operation, Outcome, Reply,
};
use crate::net::workspace_documents::{self, DocumentSource};
use remuda_core::protocol::{Request, WorkspaceDocumentOp};
use std::io;
use std::path::{Path, PathBuf};

pub(super) const MAX_TEXT_BYTES: u64 = 1024 * 1024;

#[derive(Clone)]
pub(super) struct TerminalDocuments {
    socket: PathBuf,
    peer: Option<String>,
}

impl TerminalDocuments {
    pub(super) fn new(socket: &Path) -> Self {
        Self {
            socket: socket.to_path_buf(),
            peer: None,
        }
    }

    fn workspace(&self, operation: WorkspaceDocumentOp) -> io::Result<Reply> {
        let request = match &self.peer {
            Some(peer) => Request::WorkspacePeerDocument {
                peer: peer.clone(),
                operation,
            },
            None => Request::WorkspaceDocument(operation),
        };
        workspace_documents::decode_reply(workspace_documents::daemon_request(
            &self.socket,
            &request,
        )?)
    }

    fn read_file(&self, request: &DocumentRequest) -> Result<Vec<u8>, DriveReadError> {
        let Some(origin) = &request.origin else {
            return Err(DriveReadError::Denied);
        };
        if let Some(peer) = &self.peer {
            if peer != &origin.node {
                return Err(DriveReadError::Denied);
            }
            return read_cluster_session_file_limit(
                peer,
                &origin.session,
                &origin.instance_id,
                &request.uri,
                MAX_TEXT_BYTES,
            );
        }
        if origin.node != "local"
            && !crate::cluster::nodes()
                .ok()
                .flatten()
                .is_some_and(|(identity, _)| identity.node_fp == origin.node)
        {
            return Err(DriveReadError::Denied);
        }
        read_session_file_using_limit(
            &origin.session,
            &origin.instance_id,
            &request.uri,
            MAX_TEXT_BYTES,
            |request| workspace_documents::daemon_request(&self.socket, &request),
        )
    }
}

impl DocumentSource for TerminalDocuments {
    type Document = (DocumentRequest, String);

    fn send(&self, operation: &Operation) -> io::Result<Reply> {
        self.workspace(workspace_documents::workspace_operation(operation)?)
    }

    fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome> {
        let bytes = if request.uri.starts_with("file://") {
            self.read_file(&request)
        } else {
            read_workspace_document_using(&request.uri, MAX_TEXT_BYTES, |operation| {
                self.workspace(operation)
            })
        }
        .map_err(|error| match error {
            DriveReadError::TooLarge => Outcome::TooLarge,
            _ => Outcome::ReadFailed,
        })?;
        let text = String::from_utf8(bytes).map_err(|_| Outcome::ReadFailed)?;
        if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        {
            return Err(Outcome::ReadFailed);
        }
        Ok((request, text))
    }

    fn discover(&self) -> io::Result<Vec<String>> {
        match self.workspace(WorkspaceDocumentOp::Peers)? {
            Reply::WorkspacePeers(peers) => Ok(peers),
            _ => Err(io::Error::other("workspace document peers unavailable")),
        }
    }

    fn peer(&self, fingerprint: String) -> Option<Self> {
        Some(Self {
            socket: self.socket.clone(),
            peer: Some(fingerprint),
        })
    }
}
