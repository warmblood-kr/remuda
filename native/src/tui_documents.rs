use crate::net::browser::{
    read_cluster_session_file_limit, read_session_file_using_limit, read_workspace_document_using,
    DocumentRequest, DriveReadError, Operation, Outcome, Reply,
};
use crate::net::workspace_documents::{self, DocumentSource, Receipt};
use crossterm::event::KeyCode;
use remuda_core::protocol::{Request, WorkspaceDocumentOp};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

pub(crate) const MAX_TEXT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Local,
    Cluster,
}

pub(crate) struct Subscription {
    documents: mpsc::Receiver<(DocumentRequest, String)>,
    receipts: mpsc::Sender<Receipt>,
}

impl Subscription {
    pub(crate) fn new(socket: &Path, scope: Scope) -> Self {
        let (loaded, documents) = mpsc::sync_channel(1);
        let (receipts, results) = mpsc::channel();
        workspace_documents::subscribe(
            TerminalDocuments {
                socket: socket.to_path_buf(),
                peer: None,
                scope,
            },
            loaded,
            results,
        );
        Self {
            documents,
            receipts,
        }
    }

    pub(crate) fn next(&self) -> Option<(DocumentRequest, String)> {
        self.documents.try_recv().ok()
    }

    /// Call only after a renderer has flushed a visible document frame.
    pub(crate) fn presented(&self, request: &mut Option<DocumentRequest>, rows: u16) {
        if let Some(request) = request.take_if(|_| rows > HEADER_ROWS) {
            let _ = self.receipts.send((request, Outcome::Displayed));
        }
    }
}

const HEADER_ROWS: u16 = 2;

pub(crate) fn filename(uri: &str) -> String {
    uri.rsplit('/').next().unwrap_or(uri).to_owned()
}

pub(crate) fn lines(title: &str, body: &str, offset: usize, cols: u16, rows: u16) -> Vec<String> {
    fn clip(text: &str, cols: u16) -> String {
        use unicode_width::UnicodeWidthChar;

        let mut remaining = usize::from(cols);
        crate::text::strip_terminal_controls(text)
            .chars()
            .take_while(|ch| match remaining.checked_sub(ch.width().unwrap_or(0)) {
                Some(width) => {
                    remaining = width;
                    true
                }
                None => false,
            })
            .collect()
    }

    let height = usize::from(rows.saturating_sub(HEADER_ROWS));
    let offset = offset.min(body.lines().count().saturating_sub(height));
    let mut frame = vec![clip(title, cols), String::new()];
    frame.extend(
        body.lines()
            .skip(offset)
            .take(height)
            .map(|line| clip(line, cols)),
    );
    frame.truncate(usize::from(rows));
    frame
}

pub(crate) fn scroll(body: &str, offset: usize, key: KeyCode, rows: u16) -> usize {
    let page = usize::from(rows.saturating_sub(HEADER_ROWS)).max(1);
    let maximum = body.lines().count().saturating_sub(page);
    match key {
        KeyCode::Up => offset.saturating_sub(1),
        KeyCode::Down => offset.saturating_add(1).min(maximum),
        KeyCode::PageUp => offset.saturating_sub(page),
        KeyCode::PageDown => offset.saturating_add(page).min(maximum),
        _ => offset,
    }
}

#[derive(Clone)]
struct TerminalDocuments {
    socket: PathBuf,
    peer: Option<String>,
    scope: Scope,
}

impl TerminalDocuments {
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
        if self.scope == Scope::Local {
            return Ok(Vec::new());
        }
        match self.workspace(WorkspaceDocumentOp::Peers)? {
            Reply::WorkspacePeers(peers) => Ok(peers),
            _ => Err(io::Error::other("workspace document peers unavailable")),
        }
    }

    fn peer(&self, fingerprint: String) -> Option<Self> {
        Some(Self {
            socket: self.socket.clone(),
            peer: Some(fingerprint),
            scope: self.scope,
        })
    }
}
