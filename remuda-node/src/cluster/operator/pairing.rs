//! A paired client's authenticated workspace. Enrollment and secure key
//! storage are provided by the host. All adapters share one live gateway lease.

use crate::cluster::membership::invitation::{JoinLine, OperatorJoinLine};
use crate::cluster::membership::join::{
    self, ClientNodeSessions, ClientTerminalInput, ClientTerminalTarget, OperatorGateway,
};
use crate::cluster::operator::browser::{self, Operation};
use crate::cluster::remote::ClientError;
use crate::document::delivery::wire::Reply;
use crate::session::input::InputTransport;
use remuda_core::protocol::{
    BrowserDocumentOrigin, NodeMetrics, Request, Response, WorkspaceDocumentOp,
};
use remuda_core::WallClock;
use std::io;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};
use zeroize::Zeroizing;

pub enum PairedInvitation {
    Client(JoinLine),
    Operator(OperatorJoinLine),
}

impl PairedInvitation {
    pub fn decode(line: &str) -> io::Result<Self> {
        if line.starts_with("remuda-operator-join-v1 ") {
            OperatorJoinLine::decode(line).map(Self::Operator)
        } else {
            JoinLine::decode_client(line).map(Self::Client)
        }
    }

    pub fn issuer(&self) -> &JoinLine {
        match self {
            Self::Client(invite) => invite,
            Self::Operator(invite) => &invite.invitation,
        }
    }

    pub fn encode(&self) -> io::Result<String> {
        match self {
            Self::Client(invite) => invite.encode_client(),
            Self::Operator(invite) => invite.encode(),
        }
    }

    /// A camera can hand this link to the installed Browser without putting the
    /// invitation on the clipboard or in a web request.
    pub fn browser_link(&self) -> io::Result<Zeroizing<String>> {
        let invitation = Zeroizing::new(self.encode()?);
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("invite", &invitation)
            .finish();
        Ok(Zeroizing::new(format!("remuda-browser://pair?{query}")))
    }

    pub fn decode_browser_link(link: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Browser invitation link",
            )
        };
        if link.len() > 1024 {
            return Err(invalid());
        }
        let query = link
            .strip_prefix("remuda-browser://pair?")
            .or_else(|| link.strip_prefix("remuda-ipad://pair?"))
            .filter(|query| !query.contains(['#', '\r', '\n']))
            .ok_or_else(invalid)?;
        let mut pairs = url::form_urlencoded::parse(query.as_bytes());
        let (name, invitation) = pairs.next().ok_or_else(invalid)?;
        if name != "invite" || pairs.next().is_some() {
            return Err(invalid());
        }
        Self::decode(&invitation)
    }

    /// Use the issuer fingerprint confirmed by the enrolling host.
    pub fn redeem(
        &self,
        confirmed_fingerprint: &str,
        key: &[u8],
        clock: &dyn WallClock,
    ) -> io::Result<Option<OperatorGateway>> {
        let now = timestamp(clock)?;
        match self {
            Self::Client(line) => {
                join::pair_client(line, confirmed_fingerprint, key, now).map(|()| None)
            }
            Self::Operator(line) => join::pair_operator(line, confirmed_fingerprint, key, now),
        }
    }
}

pub use remuda_client_core::pairing::PairedProfile;

#[derive(Clone)]
pub struct PairedConnection(Arc<Connection>);

type KeyLoader = dyn Fn() -> io::Result<Zeroizing<Vec<u8>>> + Send + Sync;

struct Connection {
    profile: PairedProfile,
    client_key: Box<KeyLoader>,
    clock: Arc<dyn WallClock>,
    route: RwLock<RouteState>,
}

#[derive(Clone)]
struct RouteState {
    primary: String,
    primary_label: Option<String>,
    standby: Option<OperatorGateway>,
}

struct Exchange<'a> {
    address: SocketAddr,
    issuer_key: &'a [u8; 32],
    client_key: &'a [u8],
    now: i64,
    route: RouteState,
}

impl PairedConnection {
    pub fn new(
        mut profile: PairedProfile,
        clock: Arc<dyn WallClock>,
        client_key: impl Fn() -> io::Result<Zeroizing<Vec<u8>>> + Send + Sync + 'static,
    ) -> Self {
        let route = RouteState {
            primary: profile.issuer.clone(),
            primary_label: None,
            standby: profile.standby.take(),
        };
        Self(Arc::new(Connection {
            profile,
            client_key: Box::new(client_key),
            clock,
            route: RwLock::new(route),
        }))
    }

    fn route(&self) -> RouteState {
        self.0
            .route
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn exchange<T>(&self, request: impl FnOnce(Exchange<'_>) -> io::Result<T>) -> io::Result<T> {
        self.with_client_key(|key| request(self.exchange_context(key)?))
    }

    fn with_client_key<T>(&self, request: impl FnOnce(&[u8]) -> io::Result<T>) -> io::Result<T> {
        let key = (self.0.client_key)()?;
        request(&key)
    }

    fn exchange_context<'a>(&'a self, key: &'a [u8]) -> io::Result<Exchange<'a>> {
        Ok(Exchange {
            address: self.0.profile.address,
            issuer_key: &self.0.profile.issuer_key,
            client_key: key,
            now: timestamp(self.0.clock.as_ref())?,
            route: self.route(),
        })
    }

    pub fn primary_label(&self) -> Option<String> {
        self.route().primary_label
    }

    /// The mailbox home for profiles enrolled directly with their mailbox node.
    pub fn inbox_home(&self) -> &str {
        &self.0.profile.issuer
    }

    pub(crate) fn inbox_routes(&self) -> io::Result<Response> {
        self.exchange(|exchange| {
            join::operator_inbox_routes(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                exchange.route.standby.as_ref(),
            )
        })
    }

    pub(crate) fn workspace_inbox(
        &self,
        operation: &remuda_core::workspace::cluster_inbox::WorkspaceInboxOp,
    ) -> io::Result<Response> {
        let answer = self.exchange(|exchange| {
            join::workspace_inbox(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                operation,
                exchange.route.standby.as_ref(),
            )
        });
        // Old listeners do not recognize this route. Require an authenticated
        // legacy routes response before treating a refusal as a version mismatch.
        if matches!(&answer, Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
            && self.has_legacy_inbox()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "workspace Inbox v1 unavailable",
            ));
        }
        answer
    }

    fn has_legacy_inbox(&self) -> bool {
        let Ok(Response::Value(value)) = self.inbox_routes() else {
            return false;
        };
        let Ok(routes) = serde_json::from_str::<serde_json::Value>(&value) else {
            return false;
        };
        routes.get("workspace_v1").is_none()
            && serde_json::from_value::<remuda_core::workspace::inbox::InboxRoutes>(routes).is_ok()
    }

    /// Create one opaque ID per logical Inbox submission. Reuse it after an
    /// uncertain outcome and keep the original request fields.
    pub fn new_inbox_request_id() -> io::Result<String> {
        remuda_client_core::inbox::new_request_id()
    }

    /// Access the mailbox through an admitted gateway. Reuse the request ID when retrying a write.
    /// Each request hop must fit one Noise frame. An oversized request returns `InvalidInput`.
    /// Responses use the shared cluster client's chunked-response path.
    pub fn inbox_request(
        &self,
        home: &str,
        operation: &remuda_core::workspace::inbox::InboxOp,
        request_id: Option<&str>,
    ) -> io::Result<Response> {
        let request = super::inbox::InboxRequest {
            home,
            operation: operation.clone(),
            request_id,
        };
        self.exchange(|exchange| {
            join::operator_inbox_request(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                &request,
                exchange.route.standby.as_ref(),
            )
        })
    }

    /// Apply only the authenticated catalog's issuer row. Return whether the
    /// primary changed, so a view can invalidate its prior local selection.
    pub fn observe_primary(&self, node: &ClientNodeSessions) -> bool {
        if !node.issuer {
            return false;
        }
        let mut route = self
            .0
            .route
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let changed = route.primary != node.fingerprint;
        route.primary.clone_from(&node.fingerprint);
        route.primary_label = Some(node.label.clone());
        changed
    }

    pub fn bind(
        &self,
        peer: Option<&str>,
        name: &str,
        instance: &str,
    ) -> Option<BoundPairedSession> {
        let primary = self.route().primary;
        let node = peer.unwrap_or(&primary);
        if node.is_empty() {
            return None;
        }
        Some(BoundPairedSession {
            connection: self.clone(),
            target: ClientTerminalTarget {
                node: node.to_owned(),
                name: name.to_owned(),
                instance_id: instance.to_owned(),
            },
            cancelled: Default::default(),
        })
    }

    pub fn bind_document(&self, origin: &BrowserDocumentOrigin) -> Option<BoundPairedSession> {
        self.bind(Some(&origin.node), &origin.session, &origin.instance_id)
    }

    /// Sample the selected catalog node. A standby relays the same fingerprint.
    pub fn node_status(&self, node: Option<&str>) -> io::Result<Option<NodeMetrics>> {
        self.exchange(|exchange| {
            let target = node.unwrap_or(&exchange.route.primary);
            join::client_node_status_with_standby(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                target,
                exchange.route.standby.as_ref(),
            )
        })
    }

    pub fn agent_recovery(
        &self,
        node: Option<&str>,
        operation: remuda_core::workspace::agent_recovery::Operation,
    ) -> io::Result<remuda_core::protocol::Response> {
        self.exchange(|exchange| {
            join::client_agent_recovery(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                join::ClientAgentRecovery {
                    node: node.unwrap_or(&exchange.route.primary).to_owned(),
                    operation,
                },
                exchange.route.standby.as_ref(),
            )
        })
    }

    pub fn list(&self) -> io::Result<Vec<ClientNodeSessions>> {
        self.exchange(|exchange| {
            join::client_cluster_sessions_with_standby(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                exchange.route.standby.as_ref(),
            )
        })
    }

    /// Probe in the background. Accept the result only if its caller's refresh
    /// is still current, so a dismissed or stale view cannot install a lease.
    pub fn refresh_catalog(&self) -> PairedCatalogRefresh {
        let rows = self.list();
        let standby = self.discover_standby();
        PairedCatalogRefresh {
            connection: self.clone(),
            rows,
            standby,
        }
    }

    fn discover_standby(&self) -> Option<OperatorGateway> {
        let standby = self.route().standby;
        let expected = self.0.profile.standby_fingerprint.clone().or_else(|| {
            standby
                .as_ref()
                .map(|gateway| crate::cluster::identity::encoding::fingerprint(&gateway.public_key))
        })?;
        let now = self.0.clock.unix_seconds();
        if standby.is_some_and(|gateway| gateway.expires_at > now.saturating_add(90)) {
            return None;
        }
        self.exchange(|exchange| {
            join::operator_standby_status(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                &expected,
            )
        })
        .ok()
        .flatten()
    }

    pub fn is_operator(&self) -> bool {
        self.0.profile.standby_fingerprint.is_some() || self.route().standby.is_some()
    }

    pub fn list_drive(
        &self,
        directory: Option<String>,
        after: Option<String>,
    ) -> io::Result<Reply> {
        let operation = match after {
            Some(after) => Operation::ListMore { directory, after },
            None => Operation::List { directory },
        };
        self.exchange(|exchange| Self::drive_operation(&exchange, &operation))
    }

    pub fn upload_drive(
        &self,
        path: &std::path::Path,
        directory: Option<&str>,
    ) -> Result<String, String> {
        use join::GatewayRoute;
        use remuda_core::drive::Upload;

        let mut destination = None;
        remuda_client_core::drive_upload::upload_file(path, directory, |upload| {
            self.exchange(|exchange| {
                let operation = Operation::Upload(upload);
                // Only Begin can select a gateway. All subsequent chunks and the
                // commit must reach the node holding the staged upload.
                let (address, key) = match destination {
                    Some((address, key)) => (address, key),
                    None if matches!(operation, Operation::Upload(Upload::Begin { .. })) => {
                        let standby = exchange.route.standby.as_ref();
                        let (reply, route) = join::client_drive_routed(
                            exchange.address,
                            exchange.issuer_key,
                            exchange.client_key,
                            exchange.now,
                            &operation,
                            standby,
                        )?;
                        destination = match route {
                            GatewayRoute::Issuer => Some((exchange.address, *exchange.issuer_key)),
                            GatewayRoute::Standby => {
                                standby.map(|standby| (standby.address, standby.public_key))
                            }
                        };
                        return Ok(reply);
                    }
                    None => return Err(io::Error::other("Drive upload was not started")),
                };
                join::client_drive(address, &key, exchange.client_key, exchange.now, &operation)
            })
        })
    }

    pub fn read_drive(&self, uri: &str) -> io::Result<Vec<u8>> {
        self.read_drive_bounded(uri, crate::drive::store::MAX_BLOB_BYTES)
    }

    /// Use the shared revision-pinned reader with a renderer's resource budget.
    pub fn read_drive_bounded(&self, uri: &str, max_bytes: u64) -> io::Result<Vec<u8>> {
        self.read_drive_evidence(uri, max_bytes, None)
    }

    pub fn read_drive_evidence(
        &self,
        uri: &str,
        max_bytes: u64,
        expected: Option<&remuda_client_core::drive_chunk::EvidenceDigest>,
    ) -> io::Result<Vec<u8>> {
        self.read_drive_via(uri, max_bytes, expected, Self::drive_operation)
    }

    fn drive_operation(exchange: &Exchange<'_>, operation: &Operation) -> io::Result<Reply> {
        join::client_drive_with_standby(
            exchange.address,
            exchange.issuer_key,
            exchange.client_key,
            exchange.now,
            operation,
            exchange.route.standby.as_ref(),
        )
    }

    fn read_drive_via(
        &self,
        uri: &str,
        max_bytes: u64,
        expected: Option<&remuda_client_core::drive_chunk::EvidenceDigest>,
        mut send: impl FnMut(&Exchange<'_>, &Operation) -> io::Result<Reply>,
    ) -> io::Result<Vec<u8>> {
        self.with_client_key(|key| {
            browser::drive::read_file_evidence(uri, max_bytes, expected, |operation| {
                // The reader pins the URI and revision. Each operation uses the
                // currently accepted gateway lease, including legacy fallback.
                self.exchange_context(key)
                    .and_then(|exchange| send(&exchange, operation))
                    .map_err(|_| ClientError::BadResponse)
            })
            .map_err(io::Error::other)
        })
    }

    pub fn workspace_events(
        &self,
        source: Option<&str>,
        after: Option<&str>,
    ) -> io::Result<Response> {
        self.exchange(|exchange| {
            join::workspace_events(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                join::WorkspaceEventCursor {
                    source: Some(source.unwrap_or(&exchange.route.primary)),
                    after,
                },
                exchange.route.standby.as_ref(),
            )
        })
    }

    /// Adapt the document subscription protocol to the operator's scoped
    /// route. Only workspace document operations can use this connector.
    pub fn workspace_request(&self, request: &Request) -> io::Result<Response> {
        let (peer, operation) = match request {
            Request::WorkspaceDocument(operation) => (None, operation),
            Request::WorkspacePeerDocument { peer, operation } => (Some(peer.as_str()), operation),
            _ => return Err(io::Error::other("unsupported operator document request")),
        };
        self.exchange(|exchange| {
            let primary = exchange.route.primary.as_str();
            let discovered = peer.is_none() && matches!(operation, WorkspaceDocumentOp::Peers);
            let source = (!discovered).then_some(peer.unwrap_or(primary));
            let response = join::operator_workspace_document(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                source,
                operation,
                exchange.route.standby.as_ref(),
            )?;
            match response {
                Response::Value(value) if matches!(operation, WorkspaceDocumentOp::Peers) => {
                    let Reply::WorkspacePeers(mut peers) = serde_json::from_str(&value)? else {
                        return Ok(Response::Value(value));
                    };
                    peers.retain(|peer| peer != primary);
                    Ok(Response::Value(serde_json::to_string(
                        &Reply::WorkspacePeers(peers),
                    )?))
                }
                response => Ok(response),
            }
        })
    }
}

pub struct PairedCatalogRefresh {
    connection: PairedConnection,
    rows: io::Result<Vec<ClientNodeSessions>>,
    standby: Option<OperatorGateway>,
}

impl PairedCatalogRefresh {
    pub fn accept(self) -> io::Result<Vec<ClientNodeSessions>> {
        if let Some(standby) = self.standby {
            self.connection
                .0
                .route
                .write()
                .unwrap_or_else(|error| error.into_inner())
                .standby = Some(standby);
        }
        self.rows
    }
}

/// Keep the node and instance fixed while using the connection's latest lease.
#[derive(Clone)]
pub struct BoundPairedSession {
    connection: PairedConnection,
    target: ClientTerminalTarget,
    cancelled: Arc<AtomicBool>,
}

impl BoundPairedSession {
    pub fn source_node(&self) -> &str {
        &self.target.node
    }

    pub fn instance_id(&self) -> &str {
        &self.target.instance_id
    }

    pub fn cancellation(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub fn capture(&self, scrollback: usize) -> io::Result<Response> {
        self.connection.exchange(|exchange| {
            join::client_terminal_capture_with_standby(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                &self.target,
                scrollback,
                exchange.route.standby.as_ref(),
            )
            .map(|(reply, _)| reply)
        })
    }

    fn mouse_state(&self) -> io::Result<Response> {
        self.connection.exchange(|exchange| {
            join::client_terminal_mouse_state_with_standby(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                &self.target,
                exchange.route.standby.as_ref(),
            )
        })
    }

    pub fn read_session_file(&self, uri: &str) -> io::Result<Vec<u8>> {
        self.read_session_file_via(uri, |exchange, file| {
            join::client_session_file_with_standby(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                file,
                exchange.route.standby.as_ref(),
            )
        })
    }

    fn read_session_file_via(
        &self,
        uri: &str,
        mut send: impl FnMut(&Exchange<'_>, &join::ClientSessionFile) -> io::Result<Response>,
    ) -> io::Result<Vec<u8>> {
        self.connection.with_client_key(|key| {
            browser::read_session_file_using(
                &self.target.name,
                &self.target.instance_id,
                uri,
                |request| {
                    let Request::ReadSessionFile {
                        name,
                        instance_id,
                        uri,
                        offset,
                        revision,
                    } = request
                    else {
                        return Err(io::Error::other("Unsupported document operation."));
                    };
                    // The file and its revision stay pinned across chunks, but
                    // every request uses the current authenticated gateway lease.
                    let exchange = self.connection.exchange_context(key)?;
                    send(
                        &exchange,
                        &join::ClientSessionFile {
                            node: self.target.node.clone(),
                            name,
                            instance_id,
                            uri,
                            offset,
                            revision,
                        },
                    )
                },
            )
            .map_err(io::Error::other)
        })
    }
}

impl InputTransport for BoundPairedSession {
    fn send(&mut self, request: &Request) -> io::Result<Response> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("Terminal input detached."));
        }
        let (name, instance_id, client_id, seq, bytes, line) = match request {
            Request::InstanceMouseState { name, instance_id } => {
                if name != &self.target.name || instance_id != &self.target.instance_id {
                    return Ok(Response::WrongInstance);
                }
                return self.mouse_state();
            }
            Request::Input {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
            } => (name, instance_id, client_id, seq, bytes, false),
            Request::RemoteInputLine {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
            } => (name, instance_id, client_id, seq, bytes, true),
            _ => return Err(io::Error::other("Unsupported terminal operation.")),
        };
        if name != &self.target.name || instance_id != &self.target.instance_id {
            return Ok(Response::WrongInstance);
        }
        self.connection.exchange(|exchange| {
            join::client_terminal_input_via_ready_gateway(
                exchange.address,
                exchange.issuer_key,
                exchange.client_key,
                exchange.now,
                &ClientTerminalInput {
                    node: self.target.node.clone(),
                    name: name.clone(),
                    instance_id: instance_id.clone(),
                    client_id: client_id.clone(),
                    seq: *seq,
                    bytes: bytes.clone(),
                    line,
                },
                exchange.route.standby.as_ref(),
            )
        })
    }
}

fn timestamp(clock: &dyn WallClock) -> io::Result<i64> {
    i64::try_from(clock.unix_seconds()).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::identity::encoding::encode_base64;
    use crate::drive::store::sha256_hex;

    #[test]
    fn browser_invitation_links_preserve_scope_and_legacy_ipad_links() {
        let issuer_key = [7; 32];
        let issuer = JoinLine {
            issuer_addr: "192.168.1.10:7337".parse().unwrap(),
            issuer_fingerprint: crate::cluster::identity::encoding::fingerprint(&issuer_key),
            issuer_static_pubkey: issuer_key,
            token: Zeroizing::new(encode_base64(&[9; 32])),
        };
        let standby = crate::cluster::identity::encoding::fingerprint(&[8; 32]);
        for invite in [
            PairedInvitation::Client(issuer.clone()),
            PairedInvitation::Operator(OperatorJoinLine {
                invitation: issuer.clone(),
                standby_fingerprint: standby,
            }),
        ] {
            let line = invite.encode().unwrap();
            let link = invite.browser_link().unwrap();
            assert_eq!(
                PairedInvitation::decode_browser_link(&link)
                    .unwrap()
                    .encode()
                    .unwrap(),
                line
            );
            let web_link = link.replacen("remuda-browser", "https", 1);
            assert!(PairedInvitation::decode_browser_link(&web_link).is_err());
            let legacy = link
                .replacen("remuda-browser", "remuda-ipad", 1)
                .replace('+', "%20");
            assert_eq!(
                PairedInvitation::decode_browser_link(&legacy)
                    .unwrap()
                    .encode()
                    .unwrap(),
                line
            );
            assert!(PairedInvitation::decode_browser_link(&format!(
                "{}&invite=other",
                link.as_str()
            ))
            .is_err());
            assert!(
                PairedInvitation::decode_browser_link(&format!("{}#fragment", link.as_str()))
                    .is_err()
            );
        }
    }
    use remuda_core::clock::ManualWallClock;
    use std::sync::atomic::AtomicUsize;

    fn lease(expires_at: u64) -> OperatorGateway {
        OperatorGateway {
            address: "127.0.0.1:7441".parse().unwrap(),
            public_key: [1; 32],
            expires_at,
            terminal_input: true,
            documents: true,
        }
    }

    struct ChunkReadFixture {
        connection: PairedConnection,
        clock: Arc<ManualWallClock>,
        key_loads: Arc<AtomicUsize>,
        old_lease: OperatorGateway,
        new_lease: OperatorGateway,
        body: Vec<u8>,
        revision: String,
        requests: usize,
    }

    impl ChunkReadFixture {
        const CHUNK_SIZE: usize = 32 * 1024;

        fn new() -> Self {
            let mut body = vec![b'a'; Self::CHUNK_SIZE];
            body.push(b'b');
            let revision = sha256_hex(&body);
            let clock = Arc::new(ManualWallClock::new(5));
            let key_loads = Arc::new(AtomicUsize::new(0));
            let old_lease = lease(10);
            let new_lease = OperatorGateway {
                address: "127.0.0.1:7442".parse().unwrap(),
                ..lease(20)
            };
            let connection = PairedConnection::new(
                PairedProfile {
                    address: "127.0.0.1:7440".parse().unwrap(),
                    issuer: "original".into(),
                    issuer_key: [0; 32],
                    standby: Some(old_lease.clone()),
                    standby_fingerprint: None,
                },
                clock.clone(),
                {
                    let key_loads = key_loads.clone();
                    move || {
                        key_loads.fetch_add(1, Ordering::Relaxed);
                        Ok(Zeroizing::new(vec![0; 32]))
                    }
                },
            );
            Self {
                connection,
                clock,
                key_loads,
                old_lease,
                new_lease,
                body,
                revision,
                requests: 0,
            }
        }

        fn chunk(
            &mut self,
            exchange: &Exchange<'_>,
            requested_offset: u64,
            requested_revision: Option<&str>,
        ) -> browser::DriveChunk {
            let expected = [
                (0, 5, &self.old_lease, "original"),
                (Self::CHUNK_SIZE, 11, &self.new_lease, "observed"),
            ];
            let (offset, now, lease, primary) = expected[self.requests];
            let standby = exchange.route.standby.as_ref().unwrap();
            assert_eq!(standby.address, lease.address);
            assert_eq!(standby.expires_at, lease.expires_at);
            assert_eq!(exchange.now, now);
            assert_eq!(exchange.route.primary, primary);
            assert_eq!(requested_offset, offset as u64);
            assert_eq!(
                requested_revision,
                (offset != 0).then_some(self.revision.as_str())
            );
            self.requests += 1;

            if offset == 0 {
                let renewal = PairedCatalogRefresh {
                    connection: self.connection.clone(),
                    rows: Ok(vec![ClientNodeSessions {
                        label: "Observed node".into(),
                        issuer: true,
                        fingerprint: "observed".into(),
                        sessions: None,
                        view: None,
                    }]),
                    standby: Some(self.new_lease.clone()),
                };
                let rows = renewal.accept().unwrap();
                assert!(self.connection.observe_primary(&rows[0]));
                self.clock.set_unix_seconds(11);
            }
            let end = (offset + Self::CHUNK_SIZE).min(self.body.len());
            browser::DriveChunk {
                revision: self.revision.clone(),
                offset: offset as u64,
                size: self.body.len() as u64,
                data_b64: encode_base64(&self.body[offset..end]),
            }
        }

        fn assert_complete(&self, result: Vec<u8>) {
            assert_eq!(result, self.body);
            assert_eq!(self.requests, 2);
            assert_eq!(self.key_loads.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn file_chunks_keep_the_origin_and_revision_when_the_standby_lease_changes() {
        let mut fixture = ChunkReadFixture::new();
        let file = fixture
            .connection
            .bind(None, "agent", "first-instance")
            .unwrap();
        let uri = "file:///fixture/notes.md";
        let result = file
            .read_session_file_via(uri, |exchange, request| {
                assert_eq!(request.node, "original");
                assert_eq!(request.name, "agent");
                assert_eq!(request.instance_id, "first-instance");
                assert_eq!(request.uri, uri);
                let chunk = fixture.chunk(exchange, request.offset, request.revision.as_deref());
                Ok(Response::Value(serde_json::to_string(&chunk)?))
            })
            .unwrap();
        fixture.assert_complete(result);
    }

    #[test]
    fn drive_chunks_keep_the_uri_and_revision_when_the_standby_lease_changes() {
        let mut fixture = ChunkReadFixture::new();
        let uri = "remuda:///shared/notes.md";
        let result = fixture
            .connection
            .clone()
            .read_drive_via(
                uri,
                crate::drive::store::MAX_BLOB_BYTES,
                None,
                |exchange, operation| {
                    let Operation::ReadChunk {
                        uri: requested_uri,
                        offset,
                        revision,
                    } = operation
                    else {
                        panic!("expected a Drive chunk read");
                    };
                    assert_eq!(requested_uri, uri);
                    Ok(Reply::Chunk(fixture.chunk(
                        exchange,
                        *offset,
                        revision.as_deref(),
                    )))
                },
            )
            .unwrap();
        fixture.assert_complete(result);
    }

    #[test]
    fn paired_adapters_see_lease_renewal_without_retargeting_an_existing_session() {
        let catalog = PairedConnection::new(
            PairedProfile {
                address: "127.0.0.1:7440".parse().unwrap(),
                issuer: "original".into(),
                issuer_key: [0; 32],
                standby: Some(lease(100)),
                standby_fingerprint: None,
            },
            Arc::new(ManualWallClock::new(5)),
            || panic!("routing must not load a private key"),
        );
        let terminal = catalog.clone();
        let documents = catalog.clone();
        let pending_input = terminal.bind(None, "agent", "first-instance").unwrap();
        let linked_file = documents.bind(None, "agent", "first-instance").unwrap();

        let issuer = ClientNodeSessions {
            label: "Observed node".into(),
            issuer: true,
            fingerprint: "observed".into(),
            sessions: None,
            view: None,
        };
        let renewal = PairedCatalogRefresh {
            connection: catalog.clone(),
            rows: Ok(vec![issuer]),
            standby: Some(lease(200)),
        };
        assert_eq!(terminal.route().standby.unwrap().expires_at, 100);
        let rows = renewal.accept().unwrap();
        assert!(catalog.observe_primary(&rows[0]));

        for bound in [&pending_input, &linked_file] {
            assert_eq!(bound.target.node, "original");
            assert_eq!(bound.target.instance_id, "first-instance");
            assert_eq!(bound.connection.route().standby.unwrap().expires_at, 200);
        }
        for adapter in [&terminal, &documents] {
            let bound = adapter.bind(None, "agent", "other-instance").unwrap();
            assert_eq!(bound.target.node, "observed");
            assert_eq!(bound.target.instance_id, "other-instance");
            assert_eq!(bound.connection.route().standby.unwrap().expires_at, 200);
            assert_eq!(adapter.primary_label().as_deref(), Some("Observed node"));
        }
    }
}
