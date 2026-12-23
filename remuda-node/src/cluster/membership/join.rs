//! Enroll with a pinned issuer and route authenticated paired-client operations.

use crate::cluster::membership::invitation::{JoinLine, OperatorJoinLine};
use crate::cluster::transport::enrollment;
use serde::Deserialize;
use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::cluster::remote::{ClientError, ClusterClient};

pub(in crate::cluster) const CLIENT_CONNECT: &[u8] = b"remuda-client-connect-v1";
pub(in crate::cluster) const CLIENT_SESSIONS: &[u8] = b"remuda-client-sessions-v1";
pub(in crate::cluster) const CLIENT_NODE_STATUS: &[u8] = b"remuda-client-node-status-v1\n";
pub(in crate::cluster) const CLIENT_AGENT_RECOVERY: &[u8] = b"remuda-client-agent-recovery-v1\n";

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct ClientAgentRecovery {
    pub node: String,
    pub operation: remuda_core::workspace::agent_recovery::Operation,
}

pub(in crate::cluster) fn client_agent_recovery(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    request: ClientAgentRecovery,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    let mut payload = CLIENT_AGENT_RECOVERY.to_vec();
    serde_json::to_writer(&mut payload, &request)?;
    let exchange = |route: Option<&OperatorGateway>, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        workspace_exchange_with_timeout(
            address,
            key,
            initiator_private,
            now,
            &payload,
            Duration::from_secs(if request.operation.mutates() { 8 } else { 2 }),
        )
    };
    let bytes = if request.operation.mutates() {
        // Treat a missing reply as unconfirmed. Never replay a mutating
        // request against the standby.
        exchange(None, timestamp_seconds)?
    } else {
        read_with_standby(timestamp_seconds, standby, exchange)?.0
    };
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub(in crate::cluster) const NODE_STATUS_DENIED: &str = "node status access denied";

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct ClientNodeStatus {
    pub node: String,
}

pub(in crate::cluster) fn client_node_status_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    node: &str,
    standby: Option<&OperatorGateway>,
) -> io::Result<Option<remuda_core::protocol::NodeMetrics>> {
    use remuda_core::protocol::Response;

    let mut payload = CLIENT_NODE_STATUS.to_vec();
    serde_json::to_writer(
        &mut payload,
        &ClientNodeStatus {
            node: node.to_owned(),
        },
    )?;
    let (reply, _) = read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        workspace_exchange_with_timeout(
            address,
            key,
            initiator_private,
            now,
            &payload,
            Duration::from_secs(2),
        )
    })?;
    match serde_json::from_slice(&reply)? {
        Response::NodeStatus(sample) => Ok(sample),
        Response::Error(reason) if reason == NODE_STATUS_DENIED => {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, reason))
        }
        Response::Error(reason) => Err(io::Error::other(reason)),
        Response::RateLimited => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "node status is busy",
        )),
        _ => Err(io::Error::other("node status unavailable")),
    }
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct ClientSession {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub alive: bool,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mouse_tracking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<remuda_core::session::registry::SessionTeam>,
}

pub(in crate::cluster) const CLIENT_TERMINAL_SCREEN: &[u8] = b"remuda-client-terminal-screen-v1\n";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientTerminalTarget {
    pub node: String,
    pub name: String,
    pub instance_id: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct ClientTerminalCapture {
    pub target: ClientTerminalTarget,
    pub scrollback: usize,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct ClientTerminalMouseState {
    pub mouse_state: ClientTerminalTarget,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(in crate::cluster) enum ClientTerminalRead {
    Capture(ClientTerminalCapture),
    MouseState(ClientTerminalMouseState),
    Sync(ClientTerminalTarget),
}

pub(in crate::cluster) const INVALID_TERMINAL_SELECTION: &str = "invalid terminal selection";

pub fn client_terminal_screen(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    target: &ClientTerminalTarget,
) -> io::Result<remuda_core::protocol::Response> {
    terminal_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        target,
    )
}

fn terminal_exchange(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    request: &impl serde::Serialize,
) -> io::Result<remuda_core::protocol::Response> {
    let mut payload = CLIENT_TERMINAL_SCREEN.to_vec();
    serde_json::to_writer(&mut payload, request).map_err(io::Error::other)?;
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

/// The gateway that answered a workspace request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GatewayRoute {
    Issuer,
    Standby,
}

pub use GatewayRoute as TerminalScreenRoute;

/// Read the same terminal instance through an acknowledged standby after a
/// transport failure. Authentication, protocol, and application failures stay
/// on the original route. This does not confer authority to send input.
pub fn client_terminal_screen_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    target: &ClientTerminalTarget,
    standby: Option<&OperatorGateway>,
) -> io::Result<(remuda_core::protocol::Response, TerminalScreenRoute)> {
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        client_terminal_screen(address, key, initiator_private, now, target)
    })
}

/// Capture the selected viewport over the same read-only route as Sync.
pub fn client_terminal_capture_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    target: &ClientTerminalTarget,
    scrollback: usize,
    standby: Option<&OperatorGateway>,
) -> io::Result<(remuda_core::protocol::Response, TerminalScreenRoute)> {
    use remuda_core::protocol::Response;
    let request = ClientTerminalCapture {
        target: target.clone(),
        scrollback,
    };
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        match terminal_exchange(address, key, initiator_private, now, &request)? {
            Response::Error(reason) if reason == INVALID_TERMINAL_SELECTION => {
                // Older gateways accept only the v1 Sync target. Its latest
                // snapshot can be displayed, but it has no history viewport.
                client_terminal_screen(address, key, initiator_private, now, target).map(|reply| {
                    match reply {
                        Response::Sync {
                            instance_id,
                            output_version,
                            snapshot,
                        } => Response::StyledScreen {
                            rows: snapshot.rows,
                            instance_id: Some(instance_id),
                            output_version: Some(output_version),
                            wrapped: snapshot.wrapped,
                            scrollback_len: 0,
                            scrollback_total: snapshot.scrollback_total,
                            cursor: snapshot.cursor,
                        },
                        other => other,
                    }
                })
            }
            reply => Ok(reply),
        }
    })
}

/// Read mouse mode for the same authenticated terminal selection as a capture.
pub fn client_terminal_mouse_state_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    target: &ClientTerminalTarget,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    let request = ClientTerminalMouseState {
        mouse_state: target.clone(),
    };
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        terminal_exchange(address, key, initiator_private, now, &request)
    })
    .map(|(reply, _)| reply)
}

/// Read cluster sessions and retain the original issuer's identity in the workspace.
pub fn client_cluster_sessions_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    standby: Option<&OperatorGateway>,
) -> io::Result<Vec<ClientNodeSessions>> {
    let (mut nodes, route) = read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        client_cluster_sessions(address, key, initiator_private, now)
    })?;
    if route == TerminalScreenRoute::Standby {
        let issuer = crate::cluster::identity::encoding::fingerprint(issuer_public);
        for node in &mut nodes {
            node.issuer = node.fingerprint == issuer;
        }
    }
    Ok(nodes)
}

fn read_with_standby<T>(
    timestamp_seconds: i64,
    standby: Option<&OperatorGateway>,
    read: impl Fn(Option<&OperatorGateway>, i64) -> io::Result<T>,
) -> io::Result<(T, GatewayRoute)> {
    let started = Instant::now();
    let error = match read(None, timestamp_seconds) {
        Ok(response) => return Ok((response, GatewayRoute::Issuer)),
        Err(error) => error,
    };
    let standby_time = timestamp_seconds
        .saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
    let Some(standby) = standby
        .filter(|standby| u64::try_from(standby_time).is_ok_and(|now| now < standby.expires_at))
    else {
        return Err(error);
    };
    if !is_screen_transport_failure(&error) {
        return Err(error);
    }
    read(Some(standby), standby_time).map(|response| (response, GatewayRoute::Standby))
}

fn is_screen_transport_failure(error: &io::Error) -> bool {
    use io::ErrorKind;

    match error.kind() {
        ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::NotConnected
        | ErrorKind::NetworkDown
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::BrokenPipe
        | ErrorKind::TimedOut => true,
        // Some platforms report a blocking socket timeout as EAGAIN. An HTTP
        // busy response also uses WouldBlock, but has no raw OS error.
        ErrorKind::WouldBlock => error.raw_os_error().is_some(),
        _ => false,
    }
}

/// The home address in the payload remains fixed when retrying via standby.
pub(in crate::cluster) fn operator_inbox_request(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    request: &crate::cluster::operator::inbox::InboxRequest<'_>,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    use crate::cluster::operator::inbox::{encode_request, PairedReply};

    let payload = encode_request(request)?;
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        let reply = workspace_exchange(address, key, initiator_private, now, &payload)?;
        match serde_json::from_slice(&reply).map_err(io::Error::other)? {
            PairedReply::Outcome(response) => Ok(response),
            PairedReply::HomeConnectionLost => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "lost the connection to the configured mailbox home",
            )),
        }
    })
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) fn operator_inbox_routes(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    use crate::cluster::operator::inbox::{PairedReply, CLIENT_ROUTES};
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        let reply = workspace_exchange(address, key, initiator_private, now, CLIENT_ROUTES)?;
        match serde_json::from_slice(&reply).map_err(io::Error::other)? {
            PairedReply::Outcome(response) => Ok(response),
            PairedReply::HomeConnectionLost => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "lost the connection to the mailbox gateway",
            )),
        }
    })
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) fn workspace_inbox(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    operation: &remuda_core::workspace::cluster_inbox::WorkspaceInboxOp,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    use crate::cluster::operator::inbox::{PairedReply, CLIENT_WORKSPACE};
    let mut payload = CLIENT_WORKSPACE.to_vec();
    serde_json::to_writer(&mut payload, operation)?;
    let exchange = |address, key: &[u8; 32], now| {
        let reply = workspace_exchange_with_timeout(
            address,
            key,
            initiator_private,
            now,
            &payload,
            Duration::from_secs(10),
        )?;
        match serde_json::from_slice(&reply).map_err(io::Error::other)? {
            PairedReply::Outcome(response) => Ok(response),
            PairedReply::HomeConnectionLost => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "lost the connection to the mailbox gateway",
            )),
        }
    };
    if operation.is_write() {
        // The gateway may already have committed the request when the holder
        // loses the response. Do not try it on a different gateway.
        return exchange(address, issuer_public, timestamp_seconds);
    }
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        exchange(address, key, now)
    })
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) const CLIENT_WORKSPACE_DOCUMENT: &[u8] =
    b"remuda-operator-workspace-document-v1\n";

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct OperatorDocumentRequest {
    pub source: Option<String>,
    pub operation: remuda_core::protocol::WorkspaceDocumentOp,
}

/// Read or acknowledge a document through the same authenticated device identity
/// when the gateway changes. The source is the publication's node fingerprint.
pub fn operator_workspace_document(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    source: Option<&str>,
    operation: &remuda_core::protocol::WorkspaceDocumentOp,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    use remuda_core::protocol::WorkspaceDocumentOp;
    let mut payload = CLIENT_WORKSPACE_DOCUMENT.to_vec();
    serde_json::to_writer(
        &mut payload,
        &OperatorDocumentRequest {
            source: source.map(str::to_owned),
            operation: operation.clone(),
        },
    )?;
    let timeout = match operation {
        WorkspaceDocumentOp::Poll { .. } | WorkspaceDocumentOp::Finish { .. } => {
            Duration::from_millis(950)
        }
        _ => Duration::from_secs(5),
    };
    read_with_standby(
        timestamp_seconds,
        standby.filter(|route| route.documents),
        |route, now| {
            let (address, key) = route.map_or((address, issuer_public), |gateway| {
                (gateway.address, &gateway.public_key)
            });
            let reply = workspace_exchange_with_timeout(
                address,
                key,
                initiator_private,
                now,
                &payload,
                timeout,
            )?;
            serde_json::from_slice(&reply).map_err(io::Error::other)
        },
    )
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) const CLIENT_WORKSPACE_EVENTS: &[u8] = b"remuda-workspace-events-v1\n";

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct WorkspaceEventCursor<'a> {
    pub source: Option<&'a str>,
    pub after: Option<&'a str>,
}

pub(in crate::cluster) fn workspace_events(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    cursor: WorkspaceEventCursor<'_>,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    let mut payload = CLIENT_WORKSPACE_EVENTS.to_vec();
    serde_json::to_writer(&mut payload, &cursor)?;
    read_with_standby(timestamp_seconds, standby, |route, now| {
        let (address, key) = route.map_or((address, issuer_public), |gateway| {
            (gateway.address, &gateway.public_key)
        });
        let reply = workspace_exchange_with_timeout(
            address,
            key,
            initiator_private,
            now,
            &payload,
            Duration::from_millis(950),
        )?;
        serde_json::from_slice(&reply).map_err(io::Error::other)
    })
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) const CLIENT_DRIVE: &[u8] = b"remuda-client-drive-v1\n";

pub fn client_drive(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    operation: &crate::cluster::operator::browser::Operation,
) -> io::Result<crate::cluster::operator::browser::Reply> {
    let mut payload = CLIENT_DRIVE.to_vec();
    serde_json::to_writer(&mut payload, operation).map_err(io::Error::other)?;
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

pub fn client_read_drive(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    uri: &str,
) -> Result<Vec<u8>, crate::cluster::operator::browser::DriveReadError> {
    crate::cluster::operator::browser::drive::read_file_using(uri, |operation| {
        client_drive(
            address,
            issuer_public,
            initiator_private,
            timestamp_seconds,
            operation,
        )
        .map_err(|_| crate::cluster::remote::ClientError::BadResponse)
    })
}

/// Read Drive through a gateway with terminal input permission.
pub fn client_drive_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    operation: &crate::cluster::operator::browser::Operation,
    standby: Option<&OperatorGateway>,
) -> io::Result<crate::cluster::operator::browser::Reply> {
    client_drive_routed(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        operation,
        standby,
    )
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) fn client_drive_routed(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    operation: &crate::cluster::operator::browser::Operation,
    standby: Option<&OperatorGateway>,
) -> io::Result<(
    crate::cluster::operator::browser::Reply,
    TerminalScreenRoute,
)> {
    read_with_standby(
        timestamp_seconds,
        standby.filter(|route| route.terminal_input),
        |route, now| {
            let (address, key) = route.map_or((address, issuer_public), |gateway| {
                (gateway.address, &gateway.public_key)
            });
            client_drive(address, key, initiator_private, now, operation)
        },
    )
}

pub fn client_read_drive_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    uri: &str,
    standby: Option<&OperatorGateway>,
) -> Result<Vec<u8>, crate::cluster::operator::browser::DriveReadError> {
    crate::cluster::operator::browser::drive::read_file_using(uri, |operation| {
        client_drive_with_standby(
            address,
            issuer_public,
            initiator_private,
            timestamp_seconds,
            operation,
            standby,
        )
        .map_err(|_| crate::cluster::remote::ClientError::BadResponse)
    })
}

pub(in crate::cluster) const CLIENT_SESSION_FILE: &[u8] = b"remuda-client-session-file-v1\n";

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSessionFile {
    pub node: String,
    pub name: String,
    pub instance_id: String,
    pub uri: String,
    pub offset: u64,
    pub revision: Option<String>,
}

pub fn client_session_file(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    file: &ClientSessionFile,
) -> io::Result<remuda_core::protocol::Response> {
    let mut payload = CLIENT_SESSION_FILE.to_vec();
    serde_json::to_writer(&mut payload, file).map_err(io::Error::other)?;
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

pub fn client_session_file_with_standby(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    file: &ClientSessionFile,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    read_with_standby(
        timestamp_seconds,
        standby.filter(|route| route.documents),
        |route, now| {
            let (address, key) = route.map_or((address, issuer_public), |gateway| {
                (gateway.address, &gateway.public_key)
            });
            client_session_file(address, key, initiator_private, now, file)
        },
    )
    .map(|(reply, _)| reply)
}

pub(in crate::cluster) const CLIENT_TERMINAL_INPUT: &[u8] = b"remuda-client-terminal-input-v1\n";

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientTerminalInput {
    pub node: String,
    pub name: String,
    pub instance_id: String,
    pub client_id: String,
    pub seq: u64,
    pub bytes: Vec<u8>,
    #[serde(default)]
    pub line: bool,
}

pub fn client_terminal_input(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    input: &ClientTerminalInput,
) -> io::Result<remuda_core::protocol::Response> {
    let mut payload = CLIENT_TERMINAL_INPUT.to_vec();
    serde_json::to_writer(&mut payload, input).map_err(io::Error::other)?;
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

/// For an operator with a standby, confirm the exact instance with a read
/// before choosing where to send one new input. The write is never retried.
pub fn client_terminal_input_via_ready_gateway(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    input: &ClientTerminalInput,
    standby: Option<&OperatorGateway>,
) -> io::Result<remuda_core::protocol::Response> {
    use remuda_core::protocol::Response;

    let Some(standby) = standby else {
        return client_terminal_input(
            address,
            issuer_public,
            initiator_private,
            timestamp_seconds,
            input,
        );
    };
    let target = ClientTerminalTarget {
        node: input.node.clone(),
        name: input.name.clone(),
        instance_id: input.instance_id.clone(),
    };
    let started = Instant::now();
    let (reply, route) = client_terminal_screen_with_standby(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &target,
        Some(standby),
    )?;
    if !matches!(reply, Response::Sync { .. }) {
        return Ok(reply);
    }
    let now = timestamp_seconds
        .saturating_add(i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX));
    let (address, key) = match route {
        TerminalScreenRoute::Issuer => (address, issuer_public),
        TerminalScreenRoute::Standby
            if standby.terminal_input
                && u64::try_from(now).is_ok_and(|now| now < standby.expires_at) =>
        {
            (standby.address, &standby.public_key)
        }
        TerminalScreenRoute::Standby => {
            return Ok(Response::error("The standby gateway has read access only"));
        }
    };
    client_terminal_input(address, key, initiator_private, now, input)
}

pub const CLIENT_SESSION_VIEW_WIDTH: u16 = 120;

pub(in crate::cluster) const CLIENT_CLUSTER_SESSIONS: &[u8] = b"remuda-client-cluster-sessions-v1";

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct ClientNodeSessions {
    pub label: String,
    pub issuer: bool,
    #[serde(default)]
    pub fingerprint: String,
    pub sessions: Option<Vec<ClientSession>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<remuda_core::workspace::session_view::SessionView>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::cluster) enum ClientClusterSessionsReply {
    Nodes(Vec<ClientNodeSessions>),
    Denied,
    Unavailable,
}

pub fn client_cluster_sessions(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
) -> io::Result<Vec<ClientNodeSessions>> {
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        CLIENT_CLUSTER_SESSIONS,
    )?;
    match serde_json::from_slice(&reply).map_err(io::Error::other)? {
        ClientClusterSessionsReply::Nodes(nodes) => Ok(nodes),
        ClientClusterSessionsReply::Denied => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "This iPad’s client key is not authorized.",
        )),
        ClientClusterSessionsReply::Unavailable => {
            Err(io::Error::other("Could not load cluster sessions."))
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::cluster) enum ClientSessionsReply {
    Sessions(Vec<ClientSession>),
    Denied,
    Unavailable,
}

pub fn client_sessions(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
) -> io::Result<Vec<ClientSession>> {
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        CLIENT_SESSIONS,
    )?;
    match serde_json::from_slice(&reply).map_err(io::Error::other)? {
        ClientSessionsReply::Sessions(sessions) => Ok(sessions),
        ClientSessionsReply::Denied => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "This iPad’s client key is not authorized.",
        )),
        ClientSessionsReply::Unavailable => {
            Err(io::Error::other("The node could not load its sessions."))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinResponse {
    joined: bool,
    #[serde(default)]
    retry: bool,
}

/// Complete a Join exchange after the caller has checked the separate pin.
pub fn join(
    invitation: &JoinLine,
    initiator_private: &[u8],
    timestamp_seconds: i64,
    endpoint: Option<SocketAddr>,
) -> io::Result<()> {
    send_join(
        invitation,
        initiator_private,
        timestamp_seconds,
        endpoint,
        false,
    )?;
    crate::cluster::record_join_success_local(
        &invitation.issuer_static_pubkey,
        invitation.issuer_addr,
        endpoint,
    )?;
    crate::cluster::membership::replication::bootstrap_from_join_issuer(
        invitation.issuer_addr,
        &invitation.issuer_static_pubkey,
        initiator_private,
    )?;
    Ok(())
}

/// Generate an independent Noise client key for secure storage by the app.
pub fn generate_client_key() -> io::Result<zeroize::Zeroizing<Vec<u8>>> {
    let params = "Noise_NN_25519_ChaChaPoly_SHA256"
        .parse()
        .map_err(io::Error::other)?;
    let key = crate::cluster::transport::noise::builder(params)
        .generate_keypair()
        .map_err(io::Error::other)?;
    Ok(zeroize::Zeroizing::new(key.private))
}

/// Redeem a client invite without initializing or synchronizing node membership.
/// The caller retains the client private key for subsequent requests.
pub fn pair_client(
    invitation: &JoinLine,
    confirmed_fingerprint: &str,
    initiator_private: &[u8],
    timestamp_seconds: i64,
) -> io::Result<()> {
    invitation.verify_pin(confirmed_fingerprint)?;
    send_join(invitation, initiator_private, timestamp_seconds, None, true)
}

pub use remuda_client_core::pairing::OperatorGateway;

pub(in crate::cluster) const OPERATOR_STANDBY_STATUS: &[u8] = b"remuda-operator-standby-v1";

/// Recover an acknowledged standby lease using the original pinned issuer and client key.
pub fn operator_standby_status(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    expected_standby: &str,
) -> io::Result<Option<OperatorGateway>> {
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        OPERATOR_STANDBY_STATUS,
    )?;
    let standby: Option<OperatorGateway> = serde_json::from_slice(&reply)?;
    validate_operator_gateway(standby.as_ref(), expected_standby, timestamp_seconds)?;
    Ok(standby)
}

fn validate_operator_gateway(
    standby: Option<&OperatorGateway>,
    expected_standby: &str,
    timestamp_seconds: i64,
) -> io::Result<()> {
    if let Some(standby) = standby {
        crate::cluster::membership::invitation::validate_endpoint(standby.address)?;
        crate::cluster::transport::frame::validate_static_public_key(&standby.public_key)?;
        if crate::cluster::identity::encoding::fingerprint(&standby.public_key) != expected_standby
            || standby.expires_at <= timestamp_seconds.max(0) as u64
        {
            return Err(invalid_join_response());
        }
    }
    Ok(())
}

pub fn pair_operator(
    pairing: &OperatorJoinLine,
    confirmed_fingerprint: &str,
    initiator_private: &[u8],
    timestamp_seconds: i64,
) -> io::Result<Option<OperatorGateway>> {
    let invitation = &pairing.invitation;
    invitation.verify_pin(confirmed_fingerprint)?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "join": {
            "token": invitation.token.as_str(),
            "operator_standby": pairing.standby_fingerprint,
        }
    }))?;
    let reply = enrollment_exchange(
        invitation.issuer_addr,
        &invitation.issuer_static_pubkey,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OperatorJoinResponse {
        joined: bool,
        #[serde(default)]
        retry: bool,
        standby: Option<OperatorGateway>,
    }
    let reply: OperatorJoinResponse = serde_json::from_slice(&reply)?;
    validate_join_status(reply.joined, reply.retry)?;
    validate_operator_gateway(
        reply.standby.as_ref(),
        &pairing.standby_fingerprint,
        timestamp_seconds,
    )?;
    Ok(reply.standby)
}

fn send_join(
    invitation: &JoinLine,
    initiator_private: &[u8],
    timestamp_seconds: i64,
    endpoint: Option<SocketAddr>,
    client: bool,
) -> io::Result<()> {
    let mut payload = serde_json::json!({
        "join": {
            "token": invitation.token.as_str(),
            "endpoint": endpoint.map(|address| address.to_string()),
        }
    });
    if client {
        payload["join"]["client"] = serde_json::Value::Bool(true);
    }
    let payload = serde_json::to_vec(&payload).map_err(io::Error::other)?;
    let response = enrollment_exchange(
        invitation.issuer_addr,
        &invitation.issuer_static_pubkey,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    check_join_response(&response)
}

/// Check that the pinned issuer still accepts the saved client credential.
pub fn connect_client(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
) -> io::Result<()> {
    let reply = workspace_exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        CLIENT_CONNECT,
    )?;
    if reply == CLIENT_CONNECT {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "client connection was refused",
        ))
    }
}

fn workspace_exchange(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    payload: &[u8],
) -> io::Result<Vec<u8>> {
    workspace_exchange_with_timeout(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        payload,
        Duration::from_secs(10),
    )
}

fn workspace_exchange_with_timeout(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    payload: &[u8],
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    ClusterClient::system()
        .with_request_timeout(timeout)
        .request_payload_at(
            address,
            issuer_public,
            initiator_private,
            timestamp_seconds,
            payload,
            false,
        )
        .map_err(workspace_exchange_error)
}

// Invitation redemption keeps the original single-frame handshake with its
// smaller response budget. Paired-client operations use ClusterClient.
fn enrollment_exchange(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    payload: &[u8],
) -> io::Result<Vec<u8>> {
    let timeout = Duration::from_secs(10);
    let sealed = crate::cluster::transport::frame::seal_request(
        initiator_private,
        issuer_public,
        timestamp_seconds,
        payload,
    )?;
    let response = enrollment::exchange(address, &sealed.message, timeout)?;
    let split = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .ok_or_else(invalid_join_response)?;
    let header = std::str::from_utf8(&response[..split]).map_err(io::Error::other)?;
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(invalid_join_response)?;
    if status != 200 {
        return Err(join_http_refusal(status));
    }
    crate::cluster::transport::frame::open_response(sealed, &response[split + 4..])
}

fn workspace_exchange_error(error: ClientError) -> io::Error {
    use io::ErrorKind;

    let kind = match error {
        ClientError::Unreachable => ErrorKind::HostUnreachable,
        ClientError::PeerNotListening => ErrorKind::ConnectionRefused,
        ClientError::PeerClosedConnection => ErrorKind::ConnectionReset,
        ClientError::OsBlockedConnection => ErrorKind::PermissionDenied,
        ClientError::Timeout => ErrorKind::TimedOut,
        ClientError::Refused(status) => return join_http_refusal(status),
        ClientError::BadResponse | ClientError::Crypto => ErrorKind::InvalidData,
        ClientError::PeerTooNew => ErrorKind::Unsupported,
        ClientError::RequestTooLarge => ErrorKind::InvalidInput,
    };
    io::Error::new(kind, error)
}

fn join_http_refusal(status: u16) -> io::Error {
    let (kind, explanation) = match status {
        400 => (io::ErrorKind::InvalidData, "The server could not read the pairing request. Check the saved endpoint and issuer."),
        403 => (io::ErrorKind::PermissionDenied, "The server refused access. Check that this endpoint is the paired issuer and the pairing is active."),
        409 => (io::ErrorKind::InvalidData, "The server rejected the request timestamp. Check automatic date and time."),
        429 | 503 => (io::ErrorKind::WouldBlock, "The server is busy. Try again shortly."),
        _ => (io::ErrorKind::InvalidData, "The saved endpoint did not accept the cluster request."),
    };
    io::Error::new(kind, format!("{explanation} (HTTP {status})"))
}

fn check_join_response(opened: &[u8]) -> io::Result<()> {
    let join_response: JoinResponse =
        serde_json::from_slice(opened).map_err(|_| invalid_join_response())?;
    validate_join_status(join_response.joined, join_response.retry)
}

fn validate_join_status(joined: bool, retry: bool) -> io::Result<()> {
    if retry && !joined {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "join issuer is busy; retry",
        ));
    }
    if !joined {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "join was refused",
        ));
    }
    if retry {
        return Err(invalid_join_response());
    }
    Ok(())
}

fn invalid_join_response() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid join response")
}

#[cfg(test)]
#[allow(clippy::disallowed_types)]
mod tests {
    use super::*;
    use crate::cluster::transport::enrollment::MAX_JOIN_RESPONSE_BYTES;
    use std::io::{Read, Write};

    #[test]
    fn paired_catalog_accepts_a_chunked_reply() {
        use crate::cluster::transport::frame;
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let gateway = crate::cluster::transport::noise::builder(
            "Noise_NN_25519_ChaChaPoly_SHA256".parse().unwrap(),
        )
        .generate_keypair()
        .unwrap();
        let public: [u8; 32] = gateway.public.try_into().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut wire = BufReader::new(stream);
            let mut chunked = false;
            let mut length = None;
            loop {
                let mut line = String::new();
                assert_ne!(wire.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = Some(value.trim().parse().unwrap());
                }
                chunked |= line == "X-Remuda-Chunked: 1\r\n";
            }
            let mut request = vec![0; length.unwrap()];
            wire.read_exact(&mut request).unwrap();
            let opened = frame::open_request(&gateway.private, &request).unwrap();
            assert_eq!(opened.payload, CLIENT_CLUSTER_SESSIONS);
            assert!(chunked, "paired catalog did not advertise chunked replies");
            let nodes = (0..700)
                .map(|index| ClientNodeSessions {
                    label: format!("node-{index}"),
                    issuer: index == 0,
                    fingerprint: format!("{index:064x}"),
                    sessions: Some(Vec::new()),
                    view: None,
                })
                .collect();
            let bytes = serde_json::to_vec(&ClientClusterSessionsReply::Nodes(nodes)).unwrap();
            assert!(bytes.len() > MAX_JOIN_RESPONSE_BYTES);
            let reply = frame::seal_response_chunked(opened, &bytes).unwrap();
            let mut stream = wire.into_inner();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reply.len()
            )
            .unwrap();
            stream.write_all(&reply).unwrap();
        });

        let key = generate_client_key().unwrap();
        let nodes = client_cluster_sessions(address, &public, &key, 1_800_000_000);
        server.join().unwrap();
        let nodes = nodes.unwrap();
        assert_eq!(nodes.len(), 700);
        assert_eq!(nodes.last().unwrap().label, "node-699");
    }

    #[test]
    fn paired_capture_keeps_the_latest_frame_on_a_legacy_gateway() {
        use crate::cluster::transport::frame;
        use remuda_core::{
            protocol::{Response, StyledScreen},
            session::agent::Cursor,
        };
        use std::net::TcpListener;

        let gateway = crate::cluster::transport::noise::builder(
            "Noise_NN_25519_ChaChaPoly_SHA256".parse().unwrap(),
        )
        .generate_keypair()
        .unwrap();
        let public: [u8; 32] = gateway.public.try_into().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let legacy = std::thread::spawn(move || {
            for legacy_shape in [false, true] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut http = Vec::new();
                stream.read_to_end(&mut http).unwrap();
                let body = http
                    .windows(4)
                    .position(|bytes| bytes == b"\r\n\r\n")
                    .unwrap()
                    + 4;
                let opened = frame::open_request(&gateway.private, &http[body..]).unwrap();
                let payload = opened.payload.strip_prefix(CLIENT_TERMINAL_SCREEN).unwrap();
                let target = serde_json::from_slice::<ClientTerminalTarget>(payload);
                assert_eq!(target.is_ok(), legacy_shape);
                let reply = match target {
                    Ok(target) => Response::Sync {
                        instance_id: target.instance_id,
                        output_version: 7,
                        snapshot: StyledScreen {
                            rows: vec![],
                            wrapped: vec![],
                            bracketed_paste: false,
                            scrollback_len: 12,
                            scrollback_total: 12,
                            cursor: Cursor {
                                row: 4,
                                col: 8,
                                visible: true,
                            },
                        },
                    },
                    Err(_) => Response::error(INVALID_TERMINAL_SELECTION),
                };
                let reply =
                    frame::seal_response(opened, &serde_json::to_vec(&reply).unwrap()).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.len()
                )
                .unwrap();
                stream.write_all(&reply).unwrap();
            }
        });

        let key = generate_client_key().unwrap();
        let (reply, route) = client_terminal_capture_with_standby(
            address,
            &public,
            &key,
            1_800_000_000,
            &ClientTerminalTarget {
                node: "session-node".into(),
                name: "proof".into(),
                instance_id: "session-start".into(),
            },
            6,
            None,
        )
        .unwrap();
        legacy.join().unwrap();
        assert_eq!(route, TerminalScreenRoute::Issuer);
        assert!(matches!(
            reply,
            Response::StyledScreen {
                instance_id: Some(instance),
                output_version: Some(7),
                scrollback_len: 0,
                scrollback_total: 12,
                ..
            } if instance == "session-start"
        ));
    }

    #[test]
    fn screen_standby_is_restricted_to_transport_failures() {
        use io::ErrorKind;

        for kind in [
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::TimedOut,
            ErrorKind::NetworkUnreachable,
        ] {
            assert!(is_screen_transport_failure(&io::Error::from(kind)));
        }
        #[cfg(unix)]
        assert!(is_screen_transport_failure(&io::Error::from_raw_os_error(
            libc::EAGAIN,
        )));
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::WouldBlock,
            ErrorKind::InvalidData,
            ErrorKind::UnexpectedEof,
            ErrorKind::Unsupported,
        ] {
            assert!(!is_screen_transport_failure(&io::Error::from(kind)));
        }
    }

    #[test]
    fn busy_join_response_is_retryable() {
        let error = check_join_response(br#"{"joined":false,"retry":true}"#).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(error.to_string(), "join issuer is busy; retry");
    }
}
