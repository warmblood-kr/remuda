//! Remote catalog and control through an authenticated SSH workspace.

use crate::workspace::catalog::remote::{
    poll_with_statuses, selected_snapshot, selected_sync_source, to_screen_snapshot,
    RemoteInputTransport, RemoteList, RemotePoll, RemotePoller, RemoteSessionSnapshot,
    RemoteTarget, RemoteTransport,
};
use remuda_core::protocol::{Request, Response};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Admitted peers reached through an authenticated SSH workspace, using the
/// same catalog and selected snapshot state as Noise-connected peers.
#[derive(Clone)]
pub(crate) struct SshRemoteTransport(pub(crate) super::workspace::SshWorkspace);

impl SshRemoteTransport {
    fn directory(&self) -> io::Result<Vec<RemoteTarget>> {
        Ok(self
            .0
            .peers_with_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?
            .into_iter()
            .filter(|peer| peer.admitted && !peer.fingerprint.is_empty())
            .map(|peer| RemoteTarget {
                name: peer.label,
                registry_key: peer.fingerprint,
                addr_override: None,
            })
            .collect())
    }

    fn selected(
        &self,
        target: &RemoteTarget,
        wire_name: &str,
        instance: &str,
    ) -> io::Result<Response> {
        self.0.request_peer(
            &target.registry_key,
            crate::connection::gateway::WorkspacePeerSessionOp::Capture {
                name: wire_name.to_owned(),
                instance_id: instance.to_owned(),
                scrollback: 0,
            },
        )
    }
}

impl RemoteTransport for SshRemoteTransport {
    fn poll_node(
        &self,
        target: &RemoteTarget,
        selected: Option<&str>,
        previous: &[RemoteSessionSnapshot],
    ) -> io::Result<RemotePoll> {
        let started = Instant::now();
        let sessions = match self.0.request_peer(
            &target.registry_key,
            crate::connection::gateway::WorkspacePeerSessionOp::List,
        )? {
            Response::Sessions(rows) => rows,
            Response::Error(reason) => return Err(io::Error::other(reason)),
            _ => return Err(io::Error::other("invalid SSH peer session list")),
        };
        let mut listing = RemoteList::new(sessions);
        // The typed workspace requires an explicit instance for display.
        // Its catalog still includes the original unbound or unavailable rows.
        listing
            .sessions
            .retain(|s| s.instance_id.as_ref().is_some_and(|id| !id.is_empty()));
        for row in &mut listing.sessions {
            row.alive &= !row.unavailable;
        }
        Ok(poll_with_statuses(
            listing,
            selected,
            previous,
            started,
            |session, prior| {
                let instance = session
                    .instance_id
                    .as_deref()
                    .expect("listed workspace instance");
                let response = self.selected(target, &session.name, instance)?;
                selected_snapshot(
                    session,
                    prior,
                    &Request::CaptureStyled {
                        name: session.name.clone(),
                        scrollback: 0,
                    },
                    response,
                )
            },
        ))
    }

    fn sync_selected(
        &self,
        target: &RemoteTarget,
        selected: &str,
        previous: &[RemoteSessionSnapshot],
    ) -> io::Result<Option<Vec<RemoteSessionSnapshot>>> {
        let Some(prior) = selected_sync_source(previous, selected) else {
            return Ok(None);
        };
        let response = self.selected(target, &prior.wire_name, &prior.instance_id)?;
        let screen = match response {
            Response::StyledScreen {
                rows,
                cursor,
                wrapped,
                scrollback_len,
                scrollback_total,
                instance_id,
                output_version,
            } if instance_id.as_deref() == Some(prior.instance_id.as_str()) => {
                RemoteSessionSnapshot {
                    screen: Some(to_screen_snapshot(remuda_core::protocol::StyledScreen {
                        rows,
                        cursor,
                        wrapped,
                        scrollback_len,
                        scrollback_total,
                        bracketed_paste: prior.bracketed_paste,
                    })?),
                    output_version,
                    last_error: None,
                    ..prior.clone()
                }
            }
            Response::StyledScreen { .. } | Response::WrongInstance => return Ok(None),
            Response::Error(reason) => return Err(io::Error::other(reason)),
            _ => return Err(io::Error::other("invalid SSH peer screen")),
        };
        Ok(Some(
            previous
                .iter()
                .map(|old| {
                    if old == prior {
                        screen.clone()
                    } else {
                        old.clone()
                    }
                })
                .collect(),
        ))
    }

    fn is_queue_deferral(&self, error: &io::Error) -> bool {
        super::workspace::is_queue_refusal(error)
    }
}

impl RemoteInputTransport for SshRemoteTransport {
    fn send_input(&self, node: &str, request: &Request) -> io::Result<Response> {
        use crate::cluster::transport::peer_link::PeerLink as _;
        use crate::connection::gateway::WorkspacePeerSessionOp;
        use crate::session::input::InputTransport as _;
        if !matches!(
            request,
            Request::Input { .. } | Request::InputLine { .. } | Request::ResizeSession { .. }
        ) {
            return Ok(Response::error(
                "operation is unavailable through the SSH cluster workspace",
            ));
        }
        if self.0.source_node() == Some(node) {
            return self.0.send(request, Duration::from_secs(8));
        }
        if !self.0.supports_peer_control() {
            return Ok(Response::RemoteControlDisabled);
        }
        match request {
            Request::Input { .. } | Request::InputLine { .. } => {
                let guarded = super::workspace::guarded_ssh_line(request);
                let mut transport = self.0.clone().input_transport(
                    Some(node.to_owned()),
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                )?;
                let request = guarded.as_ref().unwrap_or(request);
                let reply = transport.send(request);
                Ok(super::workspace::ssh_input_reply(request, reply))
            }
            Request::ResizeSession {
                name,
                instance_id,
                size,
            } => self.0.request_peer(
                node,
                WorkspacePeerSessionOp::Resize {
                    name: name.clone(),
                    instance_id: instance_id.clone(),
                    size: *size,
                },
            ),
            _ => Ok(Response::error(
                "operation is unavailable through the SSH cluster workspace",
            )),
        }
    }

    fn send_close(&self, node: &str, request: &Request) -> io::Result<Response> {
        use crate::connection::gateway::WorkspacePeerSessionOp;
        let Request::Close {
            name,
            instance_id: Some(instance_id),
            confirm: Some(true),
        } = request
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "confirmed Close requires a session instance",
            ));
        };
        let reply = if self.0.source_node() == Some(node) {
            self.0.request(request)
        } else {
            self.0.request_peer(
                node,
                WorkspacePeerSessionOp::Close {
                    name: name.clone(),
                    instance_id: instance_id.clone(),
                    confirm: true,
                },
            )
        };
        Ok(super::workspace::ssh_close_reply(reply))
    }

    fn send_view(&self, node: &str, width: u16) -> io::Result<Response> {
        self.0.request_peer(
            node,
            crate::connection::gateway::WorkspacePeerSessionOp::RenderedList { width },
        )
    }
}

impl RemotePoller {
    pub(crate) fn from_ssh(transport: Arc<SshRemoteTransport>) -> io::Result<Self> {
        let targets = transport.directory()?;
        Ok(Self::new(targets, transport.clone()).with_directory(move || transport.directory()))
    }
}
