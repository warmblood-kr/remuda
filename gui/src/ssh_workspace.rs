//! The GUI catalog and preview presentation for a shared SSH workspace.

use remuda_core::protocol::{Request, Response};
use remuda_native::{
    remote_front::{WorkspacePeerInfo, WorkspacePeerSessionOp},
    session_preview::CaptureFailure,
};
use std::{
    io,
    ops::Deref,
    sync::{atomic::AtomicBool, Arc},
};

pub(crate) use remuda_native::ssh_workspace::{BootstrapFailure, AUTHENTICATED_SSH_OPTIONS};
use remuda_native::ssh_workspace::{SshInput, SshWorkspace as Workspace};

#[derive(Clone)]
pub(crate) struct SshWorkspace(Workspace);

impl Deref for SshWorkspace {
    type Target = Workspace;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl SshWorkspace {
    pub(crate) fn connect(destination: &str) -> Result<Self, BootstrapFailure> {
        Workspace::connect(destination).map(Self)
    }

    pub(crate) fn input_transport(
        self,
        peer: Option<String>,
        cancelled: Arc<AtomicBool>,
    ) -> io::Result<SshInput> {
        self.0.input_transport(peer, cancelled)
    }

    pub(crate) fn sessions(&self) -> Result<Vec<crate::Session>, String> {
        Self::session_rows(self.request(&Request::List), || {
            self.request(&Request::RenderedSessionList {
                width: crate::SESSION_VIEW_WIDTH,
            })
        })
    }

    pub(crate) fn peer_sessions(&self, peer: &str) -> Result<Vec<crate::Session>, String> {
        Self::session_rows(
            self.request_peer(peer, WorkspacePeerSessionOp::List),
            || {
                self.request_peer(
                    peer,
                    WorkspacePeerSessionOp::RenderedList {
                        width: crate::SESSION_VIEW_WIDTH,
                    },
                )
            },
        )
    }

    fn session_rows(
        list: io::Result<Response>,
        view: impl FnOnce() -> io::Result<Response>,
    ) -> Result<Vec<crate::Session>, String> {
        let rows = match list {
            Ok(Response::Sessions(rows)) => rows,
            _ => return Err("SSH workspace session list unavailable".into()),
        };
        let view = match view() {
            Ok(Response::RenderedSessionList(view)) => Some(view),
            _ => None,
        };
        Ok(crate::session_rows(rows, view))
    }

    pub(crate) fn preview(
        &self,
        selection: &crate::Selection,
        resize: Option<remuda_core::agent::Size>,
        scrollback: usize,
    ) -> Result<crate::Screen, CaptureFailure> {
        use remuda_native::session_preview::{
            capture, decode_capture, CaptureIdentity, PreviewOutput,
        };
        let scrollback = scrollback.min(10_000);
        let expected = Some(selection.instance.as_str());
        let resize_refused = resize.is_some_and(|size| !self.resize(selection, size));
        let frame = match &selection.peer {
            Some(peer) => {
                let response = self.request_peer(
                    peer,
                    WorkspacePeerSessionOp::Capture {
                        name: selection.name.clone(),
                        instance_id: selection.instance.clone(),
                        scrollback,
                    },
                );
                decode_capture(
                    response,
                    expected,
                    CaptureIdentity::Exact,
                    PreviewOutput::Compact,
                    true,
                )
            }
            None => capture(
                self,
                &selection.name,
                expected,
                scrollback,
                CaptureIdentity::Exact,
                PreviewOutput::Compact,
            ),
        };
        let mut screen = frame
            .map_err(|error| error.failure)
            .and_then(crate::preview::styled)?;
        screen.resize_refused = resize_refused;
        Ok(screen)
    }

    fn resize(&self, selection: &crate::Selection, size: remuda_core::agent::Size) -> bool {
        let name = selection.name.clone();
        let instance_id = selection.instance.clone();
        let response = match &selection.peer {
            Some(peer) if self.supports_peer_control() => self.request_peer(
                peer,
                WorkspacePeerSessionOp::Resize {
                    name,
                    instance_id,
                    size,
                },
            ),
            Some(_) => return false,
            None => self.request(&Request::ResizeSession {
                name,
                instance_id,
                size,
            }),
        };
        matches!(response, Ok(Response::Ok))
    }

    pub(super) fn node_operations_request(
        &self,
        target: crate::workspace_node_ops::NodeTarget,
        operation: crate::workspace_node_ops::NodeOperation,
    ) -> io::Result<Response> {
        use crate::workspace_node_ops::{NodeOperation, NodeTarget};
        match target {
            NodeTarget::Primary => self.request(&operation.request()),
            NodeTarget::Peer(fingerprint) => self.request_peer(
                &fingerprint,
                match operation {
                    NodeOperation::Status => WorkspacePeerSessionOp::NodeStatus,
                    NodeOperation::ForceClose { name, instance_id } => {
                        WorkspacePeerSessionOp::ForceClose {
                            name,
                            instance_id,
                            confirm: true,
                        }
                    }
                },
            ),
        }
    }
}

impl crate::SessionCatalogSource for SshWorkspace {
    fn sessions(&self) -> Result<Vec<crate::Session>, String> {
        SshWorkspace::sessions(self)
    }

    fn peers(&self) -> Result<Vec<WorkspacePeerInfo>, String> {
        self.0.peers()
    }

    fn peer_sessions(&self, peer: &str) -> Result<Vec<crate::Session>, String> {
        SshWorkspace::peer_sessions(self, peer)
    }
}

impl remuda_native::tui::SessionPort for SshWorkspace {
    type Keys = remuda_native::client::Hold;

    fn request(&self, request: &Request) -> io::Result<Response> {
        self.0.request(request)
    }

    fn hold(&self, _: &str) -> io::Result<Self::Keys> {
        Err(io::Error::other("SSH workspace uses instance-bound input"))
    }

    fn probe(&self) -> io::Result<()> {
        match self.request(&Request::List)? {
            Response::Sessions(_) => Ok(()),
            _ => Err(io::Error::other("SSH workspace session list unavailable")),
        }
    }

    fn probe_verdict(&self, _: &io::Error) -> (bool, bool) {
        (true, false)
    }

    fn label(&self) -> String {
        self.destination().to_string()
    }

    fn remote_node(&self) -> Option<String> {
        Some(self.destination().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated OpenSSH fixture with a pinned host key and one running session"]
    fn isolated_ssh_workspace_reads_previews_and_sends_instance_bound_input() {
        use remuda_native::strict_input::{InputResult, StrictInput};
        let destination = std::env::var("REMUDA_SSH_WORKSPACE_FIXTURE").unwrap();
        let workspace = SshWorkspace::connect(&destination).unwrap();
        let rows = workspace.sessions().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.alive);
        let mut selection = crate::Selection {
            peer: None,
            name: row.name.clone(),
            instance: "obsolete-instance".into(),
        };
        assert!(workspace.preview(&selection, None, 0).is_err());
        selection.instance = row.instance_id.clone().unwrap();
        let size = remuda_core::agent::Size::for_viewport(93, 35);
        let screen = workspace.preview(&selection, Some(size), 0).unwrap();
        assert!(!screen.resize_refused);
        let transport = workspace
            .clone()
            .input_transport(None, Arc::new(AtomicBool::new(true)))
            .unwrap();
        let mut detached = StrictInput::new(
            transport,
            selection.name.clone(),
            selection.instance.clone(),
        )
        .unwrap();
        assert_eq!(detached.send(b"x"), InputResult::NotAcknowledged);
        let transport = workspace
            .input_transport(None, Arc::new(AtomicBool::new(false)))
            .unwrap();
        let mut input = StrictInput::new(transport, selection.name, selection.instance).unwrap();
        assert_eq!(input.send(b"x"), InputResult::Applied);
    }
}
