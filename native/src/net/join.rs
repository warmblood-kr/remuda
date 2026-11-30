//! Send the one-shot encrypted Join frame to a pinned issuer.

use crate::cluster::join_line::JoinLine;
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::net::TcpStream;
use std::time::Duration;

pub(super) const CLIENT_CONNECT: &[u8] = b"remuda-client-connect-v1";
pub(super) const CLIENT_SESSIONS: &[u8] = b"remuda-client-sessions-v1";

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct ClientSession {
    pub name: String,
    pub alive: bool,
    #[serde(default)]
    pub instance_id: Option<String>,
}

pub(super) const CLIENT_TERMINAL_SCREEN: &[u8] = b"remuda-client-terminal-screen-v1\n";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientTerminalTarget {
    pub node: String,
    pub name: String,
    pub instance_id: String,
}

pub fn client_terminal_screen(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    target: &ClientTerminalTarget,
) -> io::Result<remuda_core::protocol::Response> {
    let mut payload = CLIENT_TERMINAL_SCREEN.to_vec();
    serde_json::to_writer(&mut payload, target).map_err(io::Error::other)?;
    let reply = exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

pub(super) const CLIENT_DRIVE: &[u8] = b"remuda-client-drive-v1\n";

pub fn client_drive(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    operation: &super::browser::Operation,
) -> io::Result<super::browser::Reply> {
    let mut payload = CLIENT_DRIVE.to_vec();
    serde_json::to_writer(&mut payload, operation).map_err(io::Error::other)?;
    let reply = exchange(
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
) -> Result<Vec<u8>, super::browser::DriveReadError> {
    super::browser::drive::read_file_using(uri, |operation| {
        client_drive(
            address,
            issuer_public,
            initiator_private,
            timestamp_seconds,
            operation,
        )
        .map_err(|_| super::cluster_client::ClientError::BadResponse)
    })
}

pub(super) const CLIENT_SESSION_FILE: &[u8] = b"remuda-client-session-file-v1\n";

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
    let reply = exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

pub(super) const CLIENT_TERMINAL_INPUT: &[u8] = b"remuda-client-terminal-input-v1\n";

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
    let reply = exchange(
        address,
        issuer_public,
        initiator_private,
        timestamp_seconds,
        &payload,
    )?;
    serde_json::from_slice(&reply).map_err(io::Error::other)
}

pub(super) const CLIENT_CLUSTER_SESSIONS: &[u8] = b"remuda-client-cluster-sessions-v1";

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct ClientNodeSessions {
    pub label: String,
    pub issuer: bool,
    #[serde(default)]
    pub fingerprint: String,
    pub sessions: Option<Vec<ClientSession>>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ClientClusterSessionsReply {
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
    let reply = exchange(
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
pub(super) enum ClientSessionsReply {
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
    let reply = exchange(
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

const MAX_JOIN_RESPONSE_BYTES: usize = 64 * 1024;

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
    crate::cluster::replication::bootstrap_from_join_issuer(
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
    let key = snow::Builder::new(params)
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
    let response = exchange(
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
    let reply = exchange(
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

fn exchange(
    address: SocketAddr,
    issuer_public: &[u8; 32],
    initiator_private: &[u8],
    timestamp_seconds: i64,
    payload: &[u8],
) -> io::Result<Vec<u8>> {
    let sealed =
        super::frame::seal_request(initiator_private, issuer_public, timestamp_seconds, payload)?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(10))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    write!(
        stream,
        "POST /cluster HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        address,
        sealed.message.len()
    )?;
    stream.write_all(&sealed.message)?;
    let response = read_join_response(&mut stream)?;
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
        let explanation = match status {
            400 => "The server could not read the pairing request. Check the saved endpoint and issuer.",
            403 => "The server refused access. Check that this endpoint is the paired issuer and the pairing is active.",
            409 => "The server rejected the request timestamp. Check automatic date and time.",
            429 | 503 => "The server is busy. Try again shortly.",
            _ => "The saved endpoint did not accept the cluster request.",
        };
        let kind = if matches!(status, 429 | 503) {
            io::ErrorKind::WouldBlock
        } else if status == 403 {
            io::ErrorKind::PermissionDenied
        } else {
            io::ErrorKind::InvalidData
        };
        return Err(io::Error::new(
            kind,
            format!("{explanation} (HTTP {status})"),
        ));
    }
    super::frame::open_response(sealed, &response[split + 4..])
}

fn check_join_response(opened: &[u8]) -> io::Result<()> {
    let join_response: JoinResponse =
        serde_json::from_slice(opened).map_err(|_| invalid_join_response())?;
    if join_response.retry && !join_response.joined {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "join issuer is busy; retry",
        ));
    }
    if !join_response.joined {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "join was refused",
        ));
    }
    if join_response.retry {
        return Err(invalid_join_response());
    }
    Ok(())
}

fn invalid_join_response() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid join response")
}

fn read_join_response(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut response = Vec::new();
    reader
        .by_ref()
        .take((MAX_JOIN_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut response)?;
    if response.len() > MAX_JOIN_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "join response exceeds its size limit",
        ));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn join_response_read_is_bounded_to_64_kibibytes() {
        let response = vec![b'x'; MAX_JOIN_RESPONSE_BYTES];
        assert_eq!(
            read_join_response(Cursor::new(&response)).unwrap(),
            response
        );
        assert!(read_join_response(Cursor::new(vec![b'x'; MAX_JOIN_RESPONSE_BYTES + 1])).is_err());
    }

    #[test]
    fn busy_join_response_is_retryable() {
        let error = check_join_response(br#"{"joined":false,"retry":true}"#).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(error.to_string(), "join issuer is busy; retry");
    }
}
