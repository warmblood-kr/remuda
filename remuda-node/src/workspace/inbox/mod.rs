//! Local and paired adapters for the shared workspace inbox.

use crate::{cluster::operator::pairing::PairedConnection, connection};
use remuda_core::{
    protocol::{Request as DaemonRequest, Response},
    workspace::{inbox::InboxOp, schedule::ScheduleOp},
};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub use remuda_client_core::inbox::*;

pub struct NativeInbox(PathBuf);

impl NativeInbox {
    pub fn new(path: &Path) -> Self {
        Self(path.into())
    }

    fn local_request(&self, request: &DaemonRequest) -> io::Result<Response> {
        connection::local::request_with_timeout(&self.0, request, Duration::from_secs(8))
    }
}

impl Inbox for NativeInbox {
    fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
        connection::local::request_with_timeout(
            &self.0,
            &DaemonRequest::LocalWorkspaceInboxV1(op.clone()),
            Duration::from_secs(10),
        )
    }

    fn supports(&self, _: &Selection) -> bool {
        true
    }

    fn supports_direct_reply(&self) -> bool {
        true
    }

    fn supports_thread_roster(&self) -> bool {
        true
    }

    fn supports_attachments(&self) -> bool {
        true
    }

    fn store_attachment(&self, name: &str, bytes: &[u8]) -> Result<String, String> {
        crate::drive::attachment::store(name, bytes)
    }

    fn prepare_attachment(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<AttachmentPublication, String> {
        crate::drive::attachment::prepare(name, bytes)
    }

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        self.local_request(&DaemonRequest::LocalOperatorInbox(command))
    }

    fn routes(&self) -> io::Result<InboxRoutes> {
        decode_routes(self.local_request(&DaemonRequest::LocalOperatorInboxRoutes)?)
    }

    fn mailbox_routes(&self, admitted_peers: &[String]) -> io::Result<InboxRoutes> {
        let mut routes = self.routes()?;
        // Native cluster members can discover an inbox by contacting a
        // catalog peer. The relay enforces both ends' configured grants.
        routes.destinations.extend_from_slice(admitted_peers);
        Ok(routes)
    }

    fn routes_for(&self, selection: &Selection) -> io::Result<InboxRoutes> {
        let Some(destination) = &selection.peer else {
            return self.routes();
        };
        let response = self.local_request(&DaemonRequest::LocalOperatorInboxRoutesFor {
            destination: destination.clone(),
        })?;
        if matches!(&response, Response::Error(reason) if reason.contains(
            "unknown variant `LocalOperatorInboxRoutesFor`"
        )) {
            let routes = self.routes().ok();
            if let Some(routes) = routes.filter(|routes| {
                routes.destinations.contains(destination) || routes.legacy_home != routes.local_home
            }) {
                return Ok(routes);
            }
            return Err(io::Error::other(
                "The local daemon needs an update to find the selected node's operator inbox.",
            ));
        }
        decode_routes(response)
    }

    fn request_at(
        &self,
        target: &str,
        command: InboxOp,
        request_id: Option<&str>,
    ) -> io::Result<Response> {
        self.local_request(&DaemonRequest::LocalOperatorInboxAt {
            destination: target.to_owned(),
            operation: command,
            request_id: request_id.map(str::to_owned),
        })
    }
}

pub struct PairedInbox(pub PairedConnection);

impl PairedInbox {
    /// Scope one logical submission to its existing ID, including an explicit replay.
    pub fn with_request_id<'a>(&'a self, request_id: &'a str) -> impl Inbox + 'a {
        PairedInboxRequest {
            inbox: self,
            request_id,
        }
    }
}

struct PairedInboxRequest<'a> {
    inbox: &'a PairedInbox,
    request_id: &'a str,
}

impl Inbox for PairedInboxRequest<'_> {
    fn supports(&self, selection: &Selection) -> bool {
        self.inbox.supports(selection)
    }

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        self.inbox.remote_node(selection)
    }

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        self.inbox
            .0
            .inbox_request(self.inbox.0.inbox_home(), &command, Some(self.request_id))
    }
}

impl Inbox for PairedInbox {
    fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
        match op {
            WorkspaceInboxOp::Scoped {
                source: None,
                operation,
                request_id,
            } => self.0.workspace_inbox(&WorkspaceInboxOp::Scoped {
                source: Some(self.0.inbox_home().to_owned()),
                operation: operation.clone(),
                request_id: request_id.clone(),
            }),
            _ => self.0.workspace_inbox(op),
        }
    }

    fn supports(&self, selection: &Selection) -> bool {
        selection.peer.is_some()
    }

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        selection
            .peer
            .as_deref()
            .filter(|node| *node != self.0.inbox_home())
    }

    fn default_mailbox<'a>(&'a self, _: &'a InboxRoutes) -> Option<&'a str> {
        Some(self.0.inbox_home())
    }

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        let request_id = match &command {
            InboxOp::ScheduledMail {
                operation: ScheduleOp::Create { creation_id, .. },
            } => Some(creation_id.clone()),
            _ if command.is_write() => Some(PairedConnection::new_inbox_request_id()?),
            _ => None,
        };
        self.0
            .inbox_request(self.0.inbox_home(), &command, request_id.as_deref())
    }

    fn routes(&self) -> io::Result<InboxRoutes> {
        match self.0.inbox_routes() {
            Ok(response) => decode_routes(response),
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && matches!(
                        self.request(InboxOp::Archive {
                            after_seq: None,
                            member_id: None,
                            thread_id: None,
                        }),
                        Ok(Response::Value(_))
                    ) =>
            {
                // Older paired listeners reject the unknown control message
                // before replying. Require a working authenticated legacy inbox.
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "scoped inbox unavailable",
                ))
            }
            Err(error) => Err(error),
        }
    }

    fn request_at(
        &self,
        target: &str,
        command: InboxOp,
        request_id: Option<&str>,
    ) -> io::Result<Response> {
        self.0.inbox_request(target, &command, request_id)
    }
}
