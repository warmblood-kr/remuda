//! Restricted request front for later remote transports.

use crate::connection::ipc::TryClone as _;
use interprocess::local_socket::traits::ListenerExt as _;
use remuda_core::protocol::Request::{
    LocalOperatorInboxAccess as InboxAccess, LocalOperatorInboxGrant as InboxGrant,
    LocalOperatorInboxRoutes as InboxRoutes, LocalOperatorInboxRoutesFor as InboxRoutesFor,
};
use remuda_core::protocol::{Request, Response};
use remuda_core::session::input::validate_batch;
use std::io::{BufRead, Read, Write};
use std::path::Path;

/// Maximum bytes accepted in one atomic input batch (64 KiB).
pub const MAX_INPUT_BYTES: usize = remuda_core::session::input::MAX_INPUT_BYTES;
/// Maximum bytes accepted in one remote Input batch (12 KiB).
pub use remuda_core::session::input::MAX_REMOTE_INPUT_BATCH_BYTES;
/// Maximum simultaneous local front connections.
pub const MAX_CONNECTIONS: usize = 8;
/// Time allowed to submit a single request frame or complete an ordinary request.
pub const CONNECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const SYNC_TIMEOUT_MARGIN: std::time::Duration = std::time::Duration::from_secs(5);
/// Keep at least half of the daemon's 16 Sync slots available to local callers.
pub(crate) const MAX_REMOTE_SYNCS: usize = 8;
const _: () = assert!(MAX_REMOTE_SYNCS * 2 <= crate::daemon::MAX_CONCURRENT_SYNCS);
static ACTIVE_REMOTE_SYNCS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static SYNC_CAPACITY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct RemoteSyncPermit;

impl RemoteSyncPermit {
    fn acquire() -> Option<Self> {
        ACTIVE_REMOTE_SYNCS
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |active| (active < MAX_REMOTE_SYNCS).then_some(active + 1),
            )
            .ok()
            .map(|_| Self)
    }
}

impl Drop for RemoteSyncPermit {
    fn drop(&mut self) {
        ACTIVE_REMOTE_SYNCS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Decode and authorize exactly one JSON frame. This is the front's trust
/// boundary: callers must send the returned Request to the local daemon, never
/// forward the original bytes.
pub fn decode_frame(frame: &[u8]) -> Result<Request, String> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(format!("remote frame exceeds {MAX_FRAME_BYTES} bytes"));
    }
    let request: Request =
        serde_json::from_slice(frame).map_err(|_| "invalid remote request".to_owned())?;
    authorize(&request)?;
    Ok(request)
}

/// Forward an authorized frame to the existing local daemon and encode its
/// typed response afresh. Request bytes are never copied to the daemon socket.
pub fn forward_frame(path: &std::path::Path, frame: &[u8]) -> Result<Vec<u8>, String> {
    forward_frame_with_timeout(path, frame, std::time::Duration::from_secs(30))
}

/// Forward a frame with an explicit bound on the local daemon response wait.
pub fn forward_frame_with_timeout(
    path: &std::path::Path,
    frame: &[u8],
    timeout: std::time::Duration,
) -> Result<Vec<u8>, String> {
    let request = decode_frame(frame)?;
    let request = peer_input_request(request);
    forward_request_with_timeout(path, &request, timeout)
}

/// Mark peer input as remote at the transport boundary before the daemon sees
/// it. The local front does not call this, and a peer cannot claim the local
/// form itself.
pub(crate) fn peer_input_request(request: Request) -> Request {
    match request {
        Request::Input {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
        } => Request::RemoteInput {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
            line: false,
        },
        Request::RemoteInputLine {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
        } => Request::RemoteInput {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
            line: true,
        },
        Request::InputLine {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
        } => Request::RemoteInput {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
            line: true,
        },
        request => request,
    }
}

pub(crate) fn forward_request_with_timeout(
    path: &Path,
    request: &Request,
    timeout: std::time::Duration,
) -> Result<Vec<u8>, String> {
    let _remote_sync_permit = if matches!(request, Request::Sync { .. }) {
        let Some(permit) = RemoteSyncPermit::acquire() else {
            return serde_json::to_vec(&remuda_core::protocol::Response::SyncAtCapacity)
                .map_err(|error| error.to_string());
        };
        Some(permit)
    } else {
        None
    };
    let response = crate::connection::local::request_with_timeout(path, request, timeout)
        .map_err(|error| error.to_string())?;
    serde_json::to_vec(&response).map_err(|error| error.to_string())
}

pub use remuda_client_core::ssh_wire::{
    WorkspacePeerInfo, WorkspacePeerOp, WorkspacePeerRequest, WorkspacePeerSessionOp,
    MAX_FRAME_BYTES, MAX_WORKSPACE_RESPONSE_BYTES, WORKSPACE_COMMAND, WORKSPACE_HELLO,
    WORKSPACE_IDENTITY_REQUEST, WORKSPACE_KEYMAP_REQUEST,
};

pub fn workspace_peers(
    snapshot: crate::cluster::membership::nodes::ClusterSnapshot,
) -> Vec<WorkspacePeerInfo> {
    use crate::cluster;
    use crate::cluster::membership::registry::NodeState;
    snapshot
        .registry
        .authorized_nodes
        .into_iter()
        .filter(|node| !node.node_fp.is_empty() && node.node_fp != snapshot.identity.node_fp)
        .map(|node| WorkspacePeerInfo {
            label: snapshot
                .aliases
                .get(&node.node_fp)
                .cloned()
                .unwrap_or_else(|| cluster::membership::addressing::node_label(&node.node_fp)),
            fingerprint: node.node_fp,
            admitted: node.state == NodeState::Admitted,
        })
        .collect()
}

fn workspace_peer(operation: WorkspacePeerOp) -> Result<Response, String> {
    let (peer, operation) = match operation {
        WorkspacePeerOp::Directory => {
            let peers: Vec<_> = crate::cluster::membership::nodes::snapshot()
                .map_err(|error| error.to_string())?
                .map(workspace_peers)
                .unwrap_or_default()
                .into_iter()
                .filter(|peer| peer.admitted)
                .collect();
            return serde_json::to_string(&peers)
                .map(Response::Value)
                .map_err(|error| error.to_string());
        }
        WorkspacePeerOp::ControlSupport | WorkspacePeerOp::NodeOperationsSupport => {
            return Ok(Response::Ok);
        }
        WorkspacePeerOp::Session { peer, operation } => (peer, operation),
    };
    let (request, expected) = workspace_peer_request(operation)?;
    authorize(&request)?;
    // Let terminal submission or process exit be verified before the
    // GUI's eight-second SSH service deadline.
    let timeout = match request {
        Request::Close { .. } | Request::ForceClose { .. } | Request::RemoteInputLine { .. } => {
            std::time::Duration::from_secs(7)
        }
        _ => std::time::Duration::from_secs(2),
    };
    let reply = match crate::daemon::status::request_peer(&peer, &request, timeout) {
        Ok(reply) => reply,
        Err(_) if matches!(request, Request::Close { .. }) => Response::Uncertain,
        Err(error) => return Err(error.to_string()),
    };
    match (&reply, expected) {
        (Response::StyledScreen { instance_id, .. }, Some(expected))
            if instance_id.as_deref() != Some(expected.as_str()) =>
        {
            Ok(Response::WrongInstance)
        }
        _ => Ok(reply),
    }
}

fn workspace_peer_request(
    operation: WorkspacePeerSessionOp,
) -> Result<(Request, Option<String>), String> {
    Ok(match operation {
        WorkspacePeerSessionOp::NodeStatus => (Request::NodeStatus, None),
        WorkspacePeerSessionOp::AgentRecovery(operation) => {
            (Request::AgentRecovery(operation), None)
        }
        WorkspacePeerSessionOp::ForceClose {
            name,
            instance_id,
            confirm,
        } => (
            Request::ForceClose {
                name,
                instance_id,
                confirm,
            },
            None,
        ),
        WorkspacePeerSessionOp::Close {
            name,
            instance_id,
            confirm,
        } => (
            Request::Close {
                name,
                instance_id: Some(instance_id),
                confirm: Some(confirm),
            },
            None,
        ),
        WorkspacePeerSessionOp::List => (Request::List, None),
        WorkspacePeerSessionOp::MouseState { name, instance_id } => {
            (Request::InstanceMouseState { name, instance_id }, None)
        }
        WorkspacePeerSessionOp::RenderedList { width } => {
            (Request::RenderedSessionList { width }, None)
        }
        WorkspacePeerSessionOp::Capture {
            name,
            instance_id,
            scrollback,
        } => {
            if instance_id.is_empty() || scrollback > 10_000 {
                return Err("invalid workspace peer capture".into());
            }
            (
                Request::CaptureStyled { name, scrollback },
                Some(instance_id),
            )
        }
        WorkspacePeerSessionOp::Input {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
            line,
        } => {
            if name.is_empty() || instance_id.is_empty() {
                return Err("missing workspace peer session identity".into());
            }
            let request = if line {
                Request::RemoteInputLine {
                    name,
                    instance_id,
                    client_id,
                    seq,
                    bytes,
                }
            } else {
                Request::Input {
                    name,
                    instance_id,
                    client_id,
                    seq,
                    bytes,
                }
            };
            (request, None)
        }
        WorkspacePeerSessionOp::Resize {
            name,
            instance_id,
            size,
        } => {
            if name.is_empty() || instance_id.is_empty() {
                return Err("missing workspace peer session identity".into());
            }
            (
                Request::ResizeSession {
                    name,
                    instance_id,
                    size,
                },
                None,
            )
        }
    })
}

/// Serve the workspace on inherited stdio. The SSH login authorizes access to
/// this account's daemon; this entry point does not listen on any address.
pub fn serve_workspace(daemon_path: &Path) -> std::io::Result<()> {
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let identity = crate::cluster::membership::nodes::load()
        .ok()
        .flatten()
        .map(|(node, _)| node.node_fp);
    serve_workspace_stream(&mut input, &mut output, identity.as_deref(), |request| {
        let close = matches!(request, Request::Close { .. } | Request::ForceClose { .. });
        if close || matches!(request, Request::ResizeSession { .. }) {
            match crate::cluster::configuration::enabled() {
                Ok(true) => (),
                Ok(false) => {
                    return serde_json::to_vec(
                        &remuda_core::protocol::Response::RemoteControlDisabled,
                    )
                    .map_err(|_| "workspace response encode failed")
                }
                Err(_) => return Err("remote control setting unavailable"),
            }
        }
        let timeout = if close {
            std::time::Duration::from_secs(7)
        } else {
            request_timeout(&request)
        };
        let request = peer_input_request(request);
        match forward_request_with_timeout(daemon_path, &request, timeout) {
            Ok(reply) => Ok(reply),
            Err(_) if close => serde_json::to_vec(&Response::Uncertain)
                .map_err(|_| "workspace response encode failed"),
            Err(_) => Err("local daemon request failed"),
        }
    })
}

fn serve_workspace_stream(
    input: &mut impl BufRead,
    output: &mut impl Write,
    identity: Option<&str>,
    mut dispatch: impl FnMut(Request) -> Result<Vec<u8>, &'static str>,
) -> std::io::Result<()> {
    output.write_all(WORKSPACE_HELLO)?;
    output.flush()?;
    let mut frame = Vec::new();
    loop {
        frame.clear();
        (&mut *input)
            .take((MAX_FRAME_BYTES + 1) as u64)
            .read_until(b'\n', &mut frame)?;
        if frame.is_empty() {
            return Ok(());
        }
        if frame.pop() != Some(b'\n') {
            // Stop without interpreting a truncated or oversized request.
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid workspace frame length",
            ));
        }
        let response = if frame == WORKSPACE_IDENTITY_REQUEST {
            let value = match identity {
                Some(identity) => Response::Value(identity.to_owned()),
                None => Response::error("workspace cluster identity unavailable"),
            };
            serde_json::to_vec(&value).map_err(|error| error.to_string())
        } else if frame == WORKSPACE_KEYMAP_REQUEST {
            dispatch(crate::terminal::keybindings::snapshot_request()).map_err(str::to_owned)
        } else if let Ok(WorkspacePeerRequest::WorkspacePeer(operation)) =
            serde_json::from_slice(&frame)
        {
            workspace_peer(operation).and_then(|response| {
                serde_json::to_vec(&response).map_err(|error| error.to_string())
            })
        } else {
            // This endpoint already authenticated the workspace's OS account
            // through SSH. The cluster peer allowlist has a separate boundary.
            let request = serde_json::from_slice::<Request>(&frame)
                .map_err(|_| "invalid workspace request".to_owned());
            request.and_then(|request| match request {
                Request::WorkspaceDocument(_)
                | Request::WorkspacePeerDocument { .. }
                | Request::WorkspaceEvents { .. }
                | Request::WorkspacePeerEvents { .. } => dispatch(request).map_err(str::to_owned),
                Request::NodeStatus
                | Request::AgentRecovery(_)
                | Request::ForceClose { .. }
                | Request::Close { .. }
                | Request::List
                | Request::RenderedSessionList { .. }
                | Request::CaptureStyled {
                    scrollback: 0..=10_000,
                    ..
                }
                | Request::ReadSessionFile { .. }
                | Request::InstanceMouseState { .. }
                | Request::ResizeSession { .. }
                | Request::Input { .. }
                | Request::RemoteInputLine { .. } => {
                    authorize(&request)?;
                    dispatch(request).map_err(str::to_owned)
                }
                _ => Err("request is not available to the workspace".into()),
            })
        };
        let reply = match response {
            Ok(reply) if reply.len() <= MAX_WORKSPACE_RESPONSE_BYTES => reply,
            Ok(_) => serde_json::to_vec(&Response::error("workspace response is too large"))?,
            Err(reason) => serde_json::to_vec(&Response::error(reason))?,
        };
        output.write_all(&reply)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

/// Serve one request per connection on a local socket. This listener is not
/// network facing; a later authenticated transport can call `forward_frame`.
pub fn serve_local(path: &Path, daemon_path: &Path) -> std::io::Result<()> {
    let listener = listen_front(path)?;
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    loop {
        accept_front_connection(&listener, daemon_path, &active)?;
    }
}

fn listen_front(path: &Path) -> std::io::Result<crate::connection::ipc::Listener> {
    let listener = crate::connection::ipc::listen(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

fn accept_front_connection(
    listener: &crate::connection::ipc::Listener,
    daemon_path: &Path,
    active: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> std::io::Result<()> {
    let stream = listener
        .incoming()
        .next()
        .ok_or_else(|| std::io::Error::other("local front listener closed"))??;
    dispatch_connection(stream, daemon_path, active)
}

fn dispatch_connection(
    mut stream: crate::connection::ipc::Stream,
    daemon_path: &Path,
    active: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> std::io::Result<()> {
    let Some(slot) = ConnectionSlot::acquire(active) else {
        let mut response = serde_json::to_vec(&remuda_core::protocol::Response::error(
            "remote front is at connection capacity",
        ))
        .expect("response serializes");
        response.push(b'\n');
        stream.write_all(&response)?;
        return stream.flush();
    };
    let daemon_path = daemon_path.to_path_buf();
    std::thread::spawn(move || {
        let _slot = slot;
        let _ = serve_connection(stream, &daemon_path);
    });
    Ok(())
}

struct ConnectionSlot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl ConnectionSlot {
    fn acquire(active: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Option<Self> {
        active
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |count| (count < MAX_CONNECTIONS).then_some(count + 1),
            )
            .ok()
            .map(|_| Self(std::sync::Arc::clone(active)))
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn serve_connection(
    mut stream: crate::connection::ipc::Stream,
    daemon_path: &Path,
) -> std::io::Result<()> {
    let (read_done, read_timer) = timeout_timer(&stream, CONNECTION_TIMEOUT)?;
    let mut frame = Vec::new();
    let limited = (&mut stream).take((MAX_FRAME_BYTES + 1) as u64);
    let mut reader = std::io::BufReader::new(limited);
    let read_result = reader.read_until(b'\n', &mut frame);
    let _ = read_done.send(());
    let _ = read_timer.join();
    read_result?;
    if frame.last() == Some(&b'\n') {
        frame.pop();
    }
    let request = match decode_frame(&frame) {
        Ok(request) => request,
        Err(reason) => {
            return write_response(
                &mut stream,
                serde_json::to_vec(&remuda_core::protocol::Response::error(reason))
                    .expect("response serializes"),
            );
        }
    };
    let timeout = request_timeout(&request);
    let (done, timer) = timeout_timer(&stream, timeout)?;
    let reply = match forward_request_with_timeout(daemon_path, &request, timeout) {
        Ok(response) => response,
        Err(reason) => serde_json::to_vec(&remuda_core::protocol::Response::error(reason))
            .expect("response serializes"),
    };
    let result = write_response(&mut stream, reply);
    let _ = done.send(());
    let _ = timer.join();
    result
}

fn request_timeout(request: &Request) -> std::time::Duration {
    match request {
        Request::Sync { timeout_ms, .. } => {
            std::time::Duration::from_millis(
                (*timeout_ms).min(remuda_core::session::screen_sync::MAX_TIMEOUT_MS),
            ) + SYNC_TIMEOUT_MARGIN
        }
        Request::InputLine { .. }
        | Request::RemoteInputLine { .. }
        | Request::ForceClose { .. } => std::time::Duration::from_secs(8),
        Request::NodeStatus => std::time::Duration::from_secs(2),
        _ => CONNECTION_TIMEOUT,
    }
}

fn timeout_timer(
    stream: &crate::connection::ipc::Stream,
    timeout: std::time::Duration,
) -> std::io::Result<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>)> {
    let wake_stream = stream.try_clone()?;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let timer = std::thread::spawn(move || {
        if done_rx.recv_timeout(timeout).is_err() {
            crate::connection::ipc::wake(&wake_stream);
        }
    });
    Ok((done_tx, timer))
}

fn write_response(
    stream: &mut crate::connection::ipc::Stream,
    reply: Vec<u8>,
) -> std::io::Result<()> {
    stream.write_all(&reply)?;
    stream.write_all(b"\n")?;
    stream.flush()
}

fn authorize_terminal_input(request: &Request) -> Result<(), String> {
    match request {
        Request::Input {
            client_id,
            seq,
            bytes,
            ..
        }
        | Request::InputLine {
            client_id,
            seq,
            bytes,
            ..
        }
        | Request::RemoteInputLine {
            client_id,
            seq,
            bytes,
            ..
        } => authorize_input(request, client_id, *seq, bytes),
        _ => unreachable!("only terminal input reaches this policy"),
    }
}

fn authorize_input(
    request: &Request,
    client_id: &str,
    seq: u64,
    bytes: &[u8],
) -> Result<(), String> {
    if matches!(
        request,
        Request::InputLine { .. } | Request::RemoteInputLine { .. }
    ) && std::str::from_utf8(bytes).is_err()
    {
        return Err("input line must be UTF-8".into());
    }
    if bytes.len() > MAX_REMOTE_INPUT_BATCH_BYTES {
        return Err(format!(
            "remote Input batch exceeds {MAX_REMOTE_INPUT_BATCH_BYTES} bytes"
        ));
    }
    validate_batch(client_id, seq, bytes).map(|_| ())
}

fn authorize_resize(size: remuda_core::Size) -> Result<(), String> {
    if size.cols() > remuda_core::Size::MAX_RESIZE_COLS
        || size.rows() > remuda_core::Size::MAX_RESIZE_ROWS
    {
        return Err("remote resize exceeds viewport limits".into());
    }
    Ok(())
}

/// Explicit request allowlist; new variants need a policy decision.
/// Threat model: Sync is read-only and bounded; Eval and writes stay refused.
pub fn authorize(request: &Request) -> Result<(), String> {
    match request {
        Request::List
        | Request::NodeStatus
        | Request::RenderedSessionList { width: 1..=512 }
        | Request::RemoteInputSupport
        | Request::CaptureStyled { .. }
        | Request::ReadSessionFile { .. }
        | Request::Sync { .. }
        | Request::WorkspaceEvents { .. } => Ok(()),
        Request::Input { .. } | Request::InputLine { .. } | Request::RemoteInputLine { .. } => {
            authorize_terminal_input(request)
        }
        Request::RenderedSessionList { .. } => Err("invalid rendered list width".into()),
        Request::RemoteInput { .. } => Err(refusal("RemoteInput")),
        Request::SetRemoteInputOptOut { .. } => Err(refusal("SetRemoteInputOptOut")),
        Request::SetSessionTeam { .. } => Err(refusal("SetSessionTeam")),
        Request::New { .. } => Err(refusal("New")),
        Request::BrowserPublishDocument { .. } => Err(refusal("BrowserPublishDocument")),
        Request::NewWithInstance { .. } => Err(refusal("NewWithInstance")),
        Request::SendLine { .. } => Err(refusal("SendLine")),
        Request::ClearInput { .. } => Err(refusal("ClearInput")),
        Request::Send { .. } => Err(refusal("Send")),
        Request::Feed { .. } => Err(refusal("Feed")),
        Request::ResizeSession { size, .. } => authorize_resize(*size),
        Request::Resize { .. } => Err(refusal("Resize")),
        Request::RefreshSession { .. } => Err(refusal("RefreshSession")),
        Request::Capture { .. } => Err(refusal("Capture")),
        Request::MouseState { .. } => Err(refusal("MouseState")),
        Request::InstanceMouseState { name, instance_id }
            if !name.is_empty() && !instance_id.is_empty() =>
        {
            Ok(())
        }
        Request::InstanceMouseState { .. } => Err(refusal("InstanceMouseState")),
        Request::Attach { .. } => Err(refusal("Attach")),
        Request::AttachTracked { .. } => Err(refusal("AttachTracked")),
        Request::AttachStatus { .. } => Err(refusal("AttachStatus")),
        Request::Close {
            name,
            instance_id: Some(instance),
            confirm: Some(true),
        } if !name.is_empty() && !instance.is_empty() => Ok(()),
        Request::Close { .. } => Err(refusal("Close")),
        Request::ListDir { .. } => Err(refusal("ListDir")),
        Request::Mkdir { .. } => Err(refusal("Mkdir")),
        Request::RemoveDirAll { .. } => Err(refusal("RemoveDirAll")),
        Request::Version => Err(refusal("Version")),
        Request::HostStoragePaths => Err(refusal("HostStoragePaths")),
        Request::ReportWorkspaceAttention(_) | Request::WorkspacePeerEvents { .. } => {
            Err(refusal("attention publish or relay"))
        }
        Request::WorkspaceDocument(_) => Err(refusal("WorkspaceDocument")),
        Request::WorkspacePeerDocument { .. } => Err(refusal("WorkspacePeerDocument")),
        Request::WorkspaceOperatorDocument { .. } => Err(refusal("WorkspaceOperatorDocument")),
        Request::ForceClose {
            name,
            instance_id,
            confirm: true,
        } if !name.is_empty() && !instance_id.is_empty() => Ok(()),
        Request::ForceClose { .. } => Err(refusal("ForceClose")),
        Request::SessionHostReservations => Err(refusal("SessionHostReservations")),
        Request::SessionHostBuilds => Err(refusal("SessionHostBuilds")),
        Request::Reload { .. } => Err(refusal("Reload")),
        Request::ReloadQuiescent { .. } => Err(refusal("ReloadQuiescent")),
        Request::ClusterPreparedUpdate(_) => Err(refusal("ClusterPreparedUpdate")),
        Request::SocketPublication => Err(refusal("SocketPublication")),
        Request::ClusterRegistrySync { .. } => Err(refusal("ClusterRegistrySync")),
        Request::ClusterRegistryUpdate { .. } => Err(refusal("ClusterRegistryUpdate")),
        Request::ClusterOperatorGrant { .. } => Err(refusal("ClusterOperatorGrant")),
        Request::ClusterVfsIndexSync { .. } => Err(refusal("ClusterVfsIndexSync")),
        Request::ClusterVfsChanges { .. } => Err(refusal("ClusterVfsChanges")),
        Request::ClusterVfsIndexUpdate { .. } => Err(refusal("ClusterVfsIndexUpdate")),
        Request::ClusterVfsBlobStat { .. } => Err(refusal("ClusterVfsBlobStat")),
        Request::ClusterVfsBlobGet { .. } => Err(refusal("ClusterVfsBlobGet")),
        Request::ClusterVfsTake { .. } => Err(refusal("ClusterVfsTake")),
        Request::ClusterLeave => Err(refusal("ClusterLeave")),
        Request::ClusterListener(_) => Err(refusal("ClusterListener")),
        Request::Shutdown { .. } => Err(refusal("Shutdown")),
        Request::Eval { .. } => Err(refusal("Eval")),
        Request::AgentRecovery(operation) if operation.permitted_shape() => Ok(()),
        Request::AgentRecovery(_) => Err(refusal("AgentRecovery")),
        Request::LocalOperatorInbox(_) => Err(refusal("LocalOperatorInbox")),
        Request::LocalWorkspaceInboxV1(_) => Err(refusal("LocalWorkspaceInboxV1")),
        Request::LocalOperatorInboxAt { .. } => Err(refusal("LocalOperatorInboxAt")),
        Request::LocalButlerInbox { .. } => Err(refusal("LocalButlerInbox")),
        InboxRoutes | InboxRoutesFor { .. } => Err(refusal("LocalOperatorInboxRoutes")),
        InboxGrant { .. } | InboxAccess { .. } => Err(refusal("LocalOperatorInboxGrant")),
        Request::Vfs { .. } => Err(refusal("Vfs")),
        Request::Db { .. } => Err(refusal("Db")),
        Request::SecretAnswer { .. } => Err(refusal("SecretAnswer")),
        Request::ClusterButlerMail { .. } | Request::LocalButlerMail { .. } => {
            Err(refusal("ButlerMail"))
        }
        Request::LineAnswer { .. } => Err(refusal("LineAnswer")),
    }
}

fn refusal(variant: &str) -> String {
    format!("remote front refuses {variant}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::protocol::{Request, Response};

    #[test]
    fn workspace_protocol_dispatches_only_window_operations() {
        let requests = [
            Request::List,
            Request::Eval {
                code: "return true".into(),
                name: None,
            },
            Request::Sync {
                name: "session".into(),
                instance_id: None,
                since: 0,
                timeout_ms: 100,
            },
            Request::LocalOperatorInbox(remuda_core::workspace::inbox::InboxOp::Open {
                message_id: "private-message".into(),
            }),
            Request::RenderedSessionList { width: 80 },
        ];
        let mut input = Vec::new();
        for request in requests {
            serde_json::to_writer(&mut input, &request).unwrap();
            input.push(b'\n');
        }
        let mut seen = Vec::new();
        let mut output = Vec::new();
        serve_workspace_stream(&mut input.as_slice(), &mut output, None, |request| {
            seen.push(request);
            Ok(serde_json::to_vec(&Response::Ok).unwrap())
        })
        .unwrap();
        assert!(matches!(
            &seen[..],
            [Request::List, Request::RenderedSessionList { width: 80 }]
        ));
        let responses: Vec<Response> = output
            .strip_prefix(WORKSPACE_HELLO)
            .unwrap()
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert!(matches!(
            &responses[..],
            [
                Response::Ok,
                Response::Error(_),
                Response::Error(_),
                Response::Error(_),
                Response::Ok
            ]
        ));
    }

    #[test]
    fn workspace_identity_does_not_dispatch_a_daemon_request() {
        let mut input = WORKSPACE_IDENTITY_REQUEST.to_vec();
        input.push(b'\n');
        let mut output = Vec::new();
        serve_workspace_stream(&mut input.as_slice(), &mut output, Some("source"), |_| {
            panic!("identity must not dispatch a daemon operation")
        })
        .unwrap();
        assert!(output.starts_with(WORKSPACE_HELLO));
        assert_eq!(
            serde_json::from_slice::<remuda_core::protocol::Response>(
                &output[WORKSPACE_HELLO.len()..]
            )
            .unwrap(),
            remuda_core::protocol::Response::Value("source".into())
        );
    }

    #[test]
    fn workspace_protocol_fails_closed_on_truncated_or_oversized_request() {
        let too_large = vec![b' '; MAX_FRAME_BYTES + 2];
        for mut input in [&b"\"List\""[..], &too_large] {
            let mut output = Vec::new();
            let error = serve_workspace_stream(&mut input, &mut output, None, |_| {
                panic!("an incomplete frame must never dispatch");
            })
            .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(output, WORKSPACE_HELLO);
        }
    }

    #[allow(dead_code)]
    #[derive(serde::Deserialize)]
    enum OldReceiverRequest {
        Input {
            name: String,
            instance_id: String,
            client_id: String,
            seq: u64,
            bytes: Vec<u8>,
        },
        Resize {
            name: String,
            size: remuda_core::Size,
        },
    }

    fn old_receiver_response(request: &Request) -> Response {
        serde_json::from_slice::<OldReceiverRequest>(&serde_json::to_vec(request).unwrap())
            .map(|_| Response::Ok)
            .unwrap_or_else(|_| Response::error("invalid remote request"))
    }

    #[test]
    fn an_old_receiver_rejects_the_guarded_line_before_any_write() {
        let request = Request::RemoteInputLine {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "0".repeat(32),
            seq: 1,
            bytes: b"x".to_vec(),
        };
        assert_eq!(
            old_receiver_response(&request),
            Response::Error("invalid remote request".into())
        );
        let frame = serde_json::to_vec(&request).expect("encode guarded line");
        assert!(decode_frame(&frame).is_ok(), "the new front allows it");
    }

    #[test]
    fn remote_sync_capacity_refusal_is_typed_on_wire() {
        let _lock = SYNC_CAPACITY_TEST_LOCK.lock().unwrap();
        let permits: Vec<_> = (0..MAX_REMOTE_SYNCS)
            .map(|_| RemoteSyncPermit::acquire().expect("permit within remote sub-cap"))
            .collect();
        let request = Request::Sync {
            name: "dev".into(),
            instance_id: None,
            since: 0,
            timeout_ms: 100,
        };
        let frame = serde_json::to_vec(&request).expect("encode Sync request");
        let wire_response = forward_frame(Path::new("no-daemon-needed-at-cap"), &frame)
            .expect("remote over-cap response frame");
        let response: Response =
            serde_json::from_slice(&wire_response).expect("decode remote response");
        assert_eq!(response, Response::SyncAtCapacity);
        drop(permits);
        assert!(RemoteSyncPermit::acquire().is_some());
    }

    #[test]
    fn sync_front_deadline_is_capped_and_allows_the_server_wait() {
        assert_eq!(
            request_timeout(&Request::Sync {
                name: "dev".into(),
                instance_id: None,
                since: 0,
                timeout_ms: u64::MAX,
            }),
            std::time::Duration::from_secs(25)
        );
        assert_eq!(request_timeout(&Request::List), CONNECTION_TIMEOUT);
    }

    #[test]
    fn legacy_close_requests_deserialize_and_keep_the_old_wire_shape() {
        let old_wire = br#"{"Close":{"name":"dev"}}"#;
        let request: Request = serde_json::from_slice(old_wire).unwrap();
        assert_eq!(
            request,
            Request::Close {
                name: "dev".into(),
                instance_id: None,
                confirm: None,
            }
        );
        assert_eq!(serde_json::to_vec(&request).unwrap(), old_wire);
    }

    #[test]
    fn input_line_roundtrip_validates_text_and_keeps_legacy_input_wire_unchanged() {
        let wire = br#"{"Input":{"name":"dev","instance_id":"instance","client_id":"00000000000000000000000000000000","seq":1,"bytes":[97,13]}}"#;
        let legacy: Request = serde_json::from_slice(wire).unwrap();
        assert_eq!(serde_json::to_vec(&legacy).unwrap(), wire);
        let line = |bytes| Request::InputLine {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "00000000000000000000000000000000".into(),
            seq: 1,
            bytes,
        };
        let request = line(b"hello\r".to_vec());
        let encoded = serde_json::to_vec(&request).unwrap();
        assert_eq!(decode_frame(&encoded).unwrap(), request);
        assert!(authorize(&line(vec![255])).unwrap_err().contains("UTF-8"));
        assert!(authorize(&line(Vec::new())).is_err());
        assert!(authorize(&line(vec![b'a'; MAX_REMOTE_INPUT_BATCH_BYTES + 1])).is_err());
        assert_eq!(request_timeout(&request), std::time::Duration::from_secs(8));
    }

    #[test]
    fn older_receiver_rejects_additive_requests_before_dispatch() {
        let input_line = Request::InputLine {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "00000000000000000000000000000000".into(),
            seq: 1,
            bytes: b"echo hi\r".to_vec(),
        };
        let resize = Request::ResizeSession {
            name: "dev".into(),
            instance_id: "instance".into(),
            size: remuda_core::Size::for_viewport(31, 9),
        };
        assert_eq!(
            old_receiver_response(&input_line),
            Response::error("invalid remote request")
        );
        assert_eq!(
            old_receiver_response(&resize),
            Response::error("invalid remote request")
        );
    }

    #[test]
    fn resize_session_roundtrip_preserves_short_viewport_and_legacy_sizes() {
        let request = Request::ResizeSession {
            name: "dev".into(),
            instance_id: "instance".into(),
            size: remuda_core::Size::for_viewport(31, 9),
        };
        let encoded = serde_json::to_vec(&request).unwrap();
        assert_eq!(decode_frame(&encoded).unwrap(), request);
        assert!(authorize(&Request::Resize {
            name: "dev".into(),
            size: Default::default()
        })
        .is_err());
        let normal: remuda_core::Size = serde_json::from_str(r#"{"cols":80,"rows":24}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&normal).unwrap(),
            r#"{"cols":80,"rows":24}"#
        );
        let legacy: remuda_core::Size = serde_json::from_str(r#"{"cols":1,"rows":1}"#).unwrap();
        assert_eq!((legacy.cols(), legacy.rows()), (80, 24));
    }

    #[test]
    fn permits_only_the_read_and_batched_input_surface() {
        assert!(authorize(&Request::List).is_ok());
        assert!(authorize(&Request::Sync {
            name: "dev".into(),
            instance_id: None,
            since: 4,
            timeout_ms: 30_000,
        })
        .is_ok());
        assert!(authorize(&Request::CaptureStyled {
            name: "dev".into(),
            scrollback: 0
        })
        .is_ok());
        assert!(authorize(&Request::Input {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "00000000000000000000000000000001".into(),
            seq: 1,
            bytes: b"hello\r".to_vec()
        })
        .is_ok());
        assert!(authorize(&Request::Eval {
            code: "return 1".into(),
            name: None
        })
        .is_err());
        assert!(authorize(&Request::LocalOperatorInbox(
            remuda_core::workspace::inbox::InboxOp::Open {
                message_id: "example".into(),
            }
        ))
        .is_err());
        assert!(authorize(&Request::LocalButlerInbox {
            workspace_id: None,
            operation: remuda_core::workspace::inbox::InboxOp::Archive {
                after_seq: None,
                member_id: None,
                thread_id: None,
            },
            request_id: None,
        })
        .is_err());
        assert!(authorize(&Request::LocalButlerInbox {
            workspace_id: Some("example".into()),
            operation: remuda_core::workspace::inbox::InboxOp::ButlerTaskResult {
                thread_id: "example".into(),
                event_id: Some("evt_example".into()),
            },
            request_id: None,
        })
        .is_err());
        assert!(authorize(&Request::LocalOperatorInboxAccess { enabled: false }).is_err());
        assert!(authorize(&Request::LocalOperatorInboxGrant {
            node: "example".into(),
            allow: true,
        })
        .is_err());
        assert!(authorize(&Request::Send {
            name: "dev".into(),
            bytes: vec![0]
        })
        .is_err());
        assert!(authorize(&Request::Feed {
            name: "dev".into(),
            steps: vec![]
        })
        .is_err());
    }

    #[test]
    fn peer_input_is_mapped_to_the_policy_checked_form_at_the_boundary() {
        let plain = peer_input_request(Request::Input {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "0".repeat(32),
            seq: 1,
            bytes: b"a".to_vec(),
        });
        assert_eq!(
            plain,
            Request::RemoteInput {
                name: "dev".into(),
                instance_id: "instance".into(),
                client_id: "0".repeat(32),
                seq: 1,
                bytes: b"a".to_vec(),
                line: false,
            }
        );
        let line = peer_input_request(Request::InputLine {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "0".repeat(32),
            seq: 1,
            bytes: b"a".to_vec(),
        });
        assert!(matches!(line, Request::RemoteInput { line: true, .. }));
        let guarded = peer_input_request(Request::RemoteInputLine {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "0".repeat(32),
            seq: 1,
            bytes: b"a".to_vec(),
        });
        assert!(matches!(guarded, Request::RemoteInput { line: true, .. }));
        let other = peer_input_request(Request::List);
        assert_eq!(other, Request::List);
    }

    #[test]
    fn remote_input_support_is_an_allowlisted_capability_probe() {
        let encoded = serde_json::to_vec(&Request::RemoteInputSupport).unwrap();
        assert_eq!(
            decode_frame(&encoded).unwrap(),
            Request::RemoteInputSupport,
            "a sender must be able to prove the peer enforces the opt-out"
        );
    }

    #[test]
    fn sync_is_allowlisted_but_eval_remains_refused() {
        let sync = Request::Sync {
            name: "dev".into(),
            instance_id: Some("instance".into()),
            since: 7,
            timeout_ms: 30_000,
        };
        assert!(decode_frame(&serde_json::to_vec(&sync).unwrap()).is_ok());

        let eval = Request::Eval {
            code: "return secret".into(),
            name: None,
        };
        assert_eq!(
            decode_frame(&serde_json::to_vec(&eval).unwrap()).unwrap_err(),
            "remote front refuses Eval"
        );
    }

    #[test]
    fn refuses_every_other_request_variant() {
        let dangerous = [
            Request::New {
                name: None,
                command: vec![],
                size: Default::default(),
                cwd: None,
                env: None,
            },
            Request::SendLine {
                name: "dev".into(),
                text: "hello".into(),
            },
            Request::ClearInput {
                name: "dev".into(),
                key: b"\x15".to_vec(),
            },
            Request::Resize {
                name: "dev".into(),
                size: Default::default(),
            },
            Request::Capture { name: "dev".into() },
            Request::MouseState { name: "dev".into() },
            Request::Attach { name: "dev".into() },
            Request::AttachTracked { name: "dev".into() },
            Request::AttachStatus {
                name: "dev".into(),
                generation: 0,
            },
            Request::Close {
                name: "dev".into(),
                instance_id: None,
                confirm: None,
            },
            Request::ListDir { path: "/".into() },
            Request::Mkdir { path: "/".into() },
            Request::RemoveDirAll { path: "/".into() },
            Request::Version,
            Request::HostStoragePaths,
            Request::ForceClose {
                name: "dev".into(),
                instance_id: String::new(),
                confirm: false,
            },
            Request::ClusterRegistrySync {
                digest: None,
                offset: 0,
            },
            Request::WorkspaceOperatorDocument {
                operator_key: [9; 32],
                operation: remuda_core::protocol::WorkspaceDocumentOp::Poll {
                    instance: "window".into(),
                    known: Vec::new(),
                },
            },
            Request::ClusterRegistryUpdate {
                update_json: "private-registry-update".into(),
            },
            Request::ClusterVfsIndexSync {
                digest: None,
                offset: 0,
            },
            Request::ClusterVfsChanges {
                index_id: None,
                since: 0,
                limit: 1,
            },
            Request::ClusterVfsIndexUpdate {
                entries_json: "[]".into(),
            },
            Request::ClusterVfsBlobStat { hashes: vec![] },
            Request::ClusterVfsBlobGet {
                sha256: "0".repeat(64),
                offset: 0,
            },
            Request::ClusterVfsTake { hashes: vec![] },
            Request::ClusterLeave,
            Request::ClusterListener(remuda_core::protocol::ListenerOp::Status),
            Request::Shutdown {
                requester_daemon_id: None,
                requester_session_id: None,
                requester_session_name: None,
                override_hosted: false,
                keep_sessions: false,
            },
        ];
        for request in dangerous {
            let encoded = serde_json::to_vec(&request).unwrap();
            assert!(
                decode_frame(&encoded).is_err(),
                "unexpectedly authorized {request:?}"
            );
        }
    }

    #[test]
    fn malformed_request_errors_do_not_echo_payload_fragments() {
        let error = decode_frame(br#"{"Eval":{"code":"SECRET_PAYLOAD_XYZ""#).unwrap_err();
        assert_eq!(error, "invalid remote request");
        assert!(!error.contains("SECRET_PAYLOAD_XYZ"));
    }

    #[test]
    fn refusal_names_the_variant_without_echoing_its_contents() {
        let error = authorize(&Request::Send {
            name: "private-session-name".into(),
            bytes: b"secret-input-payload".to_vec(),
        })
        .unwrap_err();
        assert_eq!(error, "remote front refuses Send");

        assert_eq!(
            authorize(&Request::ClusterRegistrySync {
                digest: Some("private-digest".into()),
                offset: 12,
            })
            .unwrap_err(),
            "remote front refuses ClusterRegistrySync"
        );
        assert_eq!(
            authorize(&Request::ClusterRegistryUpdate {
                update_json: "private-registry-update".into(),
            })
            .unwrap_err(),
            "remote front refuses ClusterRegistryUpdate"
        );
        assert_eq!(
            authorize(&Request::ClusterListener(
                remuda_core::protocol::ListenerOp::Reload
            ))
            .unwrap_err(),
            "remote front refuses ClusterListener"
        );
    }

    #[test]
    fn rejects_oversize_frames_and_remote_batches() {
        assert!(decode_frame(&vec![b' '; MAX_FRAME_BYTES + 1])
            .unwrap_err()
            .contains("exceeds"));
        let oversized = Request::Input {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "00000000000000000000000000000001".into(),
            seq: 1,
            bytes: vec![0; MAX_INPUT_BYTES + 1],
        };
        assert!(decode_frame(&serde_json::to_vec(&oversized).unwrap())
            .unwrap_err()
            .contains("remote Input batch exceeds"));
        let empty = Request::Input {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "00000000000000000000000000000001".into(),
            seq: 1,
            bytes: Vec::new(),
        };
        assert!(decode_frame(&serde_json::to_vec(&empty).unwrap())
            .unwrap_err()
            .contains("input"));
    }

    #[test]
    fn remote_input_batch_limit_accepts_12288_and_refuses_12289() {
        let request = |length| Request::Input {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "00000000000000000000000000000001".into(),
            seq: 1,
            bytes: vec![u8::MAX; length],
        };
        assert!(
            decode_frame(&serde_json::to_vec(&request(MAX_REMOTE_INPUT_BATCH_BYTES)).unwrap())
                .is_ok()
        );
        assert_eq!(
            decode_frame(&serde_json::to_vec(&request(MAX_REMOTE_INPUT_BATCH_BYTES + 1)).unwrap())
                .unwrap_err(),
            format!("remote Input batch exceeds {MAX_REMOTE_INPUT_BATCH_BYTES} bytes")
        );
    }

    #[test]
    fn input_validation_errors_never_echo_batch_bytes() {
        let request = Request::Input {
            name: "dev".into(),
            instance_id: "instance".into(),
            client_id: "malformed".into(),
            seq: 0,
            bytes: b"secret-input-payload".to_vec(),
        };
        let error = authorize(&request).unwrap_err();
        assert!(!error.contains("secret-input-payload"));
        assert!(error.contains("client_id"));
    }

    #[test]
    fn close_requires_explicit_confirmation_and_instance_without_echoing_fields() {
        let request = Request::Close {
            name: "secret-session-name".into(),
            instance_id: Some("secret-instance-id".into()),
            confirm: None,
        };
        let error = authorize(&request).unwrap_err();
        assert_eq!(error, "remote front refuses Close");
        assert!(!error.contains("secret-session-name"));
        assert!(!error.contains("secret-instance-id"));

        let request = Request::Close {
            name: "dev".into(),
            instance_id: None,
            confirm: Some(true),
        };
        assert_eq!(
            authorize(&request).unwrap_err(),
            "remote front refuses Close"
        );
    }

    #[test]
    fn close_is_allowlisted_only_with_identity_and_confirmation() {
        assert!(authorize(&Request::Close {
            name: "dev".into(),
            instance_id: Some("instance-1".into()),
            confirm: Some(true),
        })
        .is_ok());
        assert_eq!(
            authorize(&Request::Eval {
                code: "return 1".into(),
                name: None
            })
            .unwrap_err(),
            "remote front refuses Eval"
        );
    }

    fn test_socket_path() -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("rf-{}-{stamp}", std::process::id()));
        crate::daemon::socket_path_in(&base, "front")
    }

    fn cleanup_test_socket(_path: &Path) {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(_path);
            if let Some(parent) = _path.parent() {
                let _ = std::fs::remove_dir(parent);
                if let Some(base) = parent.parent() {
                    let _ = std::fs::remove_dir(base);
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_front_socket_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = test_socket_path();
        let listener = listen_front(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        drop(listener);
        cleanup_test_socket(&path);
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn stalled_partial_frame_closes_at_connection_timeout() {
        use std::io::{Read, Write};
        let path = test_socket_path();
        let listener = listen_front(&path).unwrap();
        let socket = path.clone();
        let worker = std::thread::spawn(move || {
            let stream = listener.incoming().next().unwrap().unwrap();
            let _ = serve_connection(stream, Path::new("unused-daemon-socket"));
        });
        let mut client = crate::connection::ipc::connect(&socket).unwrap();
        client.write_all(b"{\"type\":").unwrap();
        let start = std::time::Instant::now();
        let mut byte = [0];
        let result = client.read(&mut byte);
        let elapsed = start.elapsed();
        let _ = worker.join();
        cleanup_test_socket(&socket);
        assert!(
            matches!(result, Err(_) | Ok(0)),
            "stalled connection stayed open"
        );
        assert!(elapsed <= CONNECTION_TIMEOUT + std::time::Duration::from_secs(2));
    }

    #[test]
    fn connection_after_the_limit_is_refused_while_slots_are_occupied() {
        use std::io::{Read, Write};
        let path = test_socket_path();
        let listener = listen_front(&path).unwrap();
        let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_active = std::sync::Arc::clone(&active);
        let socket = path.clone();
        let worker = std::thread::spawn(move || {
            for _ in 0..=MAX_CONNECTIONS {
                accept_front_connection(
                    &listener,
                    Path::new("unused-daemon-socket"),
                    &worker_active,
                )
                .unwrap();
            }
        });
        let mut clients = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let mut client = crate::connection::ipc::connect(&socket).unwrap();
            client.write_all(b"{").unwrap();
            clients.push(client);
        }
        let mut overflow = crate::connection::ipc::connect(&socket).unwrap();
        let _ = worker.join();
        let mut reply = Vec::new();
        overflow.read_to_end(&mut reply).unwrap();
        let response: remuda_core::protocol::Response = serde_json::from_slice(&reply).unwrap();
        assert!(matches!(
            response,
            remuda_core::protocol::Response::Error(_)
        ));
        drop(clients);
        cleanup_test_socket(&socket);
    }
}
