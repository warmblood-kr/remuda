//! A single authenticated SSH connection to the remote workspace helper.

use crate::{
    input::InputTransport,
    peer::PeerLink,
    ssh_wire::{
        WorkspacePeerInfo, WorkspacePeerOp, WorkspacePeerRequest, WorkspacePeerSessionOp,
        MAX_FRAME_BYTES, MAX_WORKSPACE_RESPONSE_BYTES, WORKSPACE_COMMAND, WORKSPACE_HELLO,
        WORKSPACE_IDENTITY_REQUEST, WORKSPACE_KEYMAP_REQUEST,
    },
};
use remuda_core::protocol::{Request, Response, INVALID_REMOTE_REQUEST};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Debug)]
enum QueueRefusal {
    Busy,
    Expired,
}

impl std::fmt::Display for QueueRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Busy => "SSH workspace busy",
            Self::Expired => "SSH request expired in queue",
        })
    }
}

impl std::error::Error for QueueRefusal {}

pub fn is_queue_refusal(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.is::<QueueRefusal>())
}

struct Job {
    request: Vec<u8>,
    cancelled: Option<Arc<AtomicBool>>,
    queued_until: Instant,
    started: mpsc::SyncSender<()>,
    reply: mpsc::SyncSender<io::Result<Response>>,
}

struct Connection {
    child: Arc<Mutex<Child>>,
    jobs: mpsc::SyncSender<Job>,
}

impl Connection {
    fn abort(&self) {
        let _ = self.child.lock().unwrap().kill();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.abort();
    }
}

// This is the entire unknown-command diagnostic emitted by Remuda versions
// before _browser-workspace. The underscore makes it an anonymous command.
const LEGACY_DIAGNOSTIC: &[u8] = b"remuda: no command or mod with that name.\nNext: if this is a mod, install it with remuda mod install OWNER/REPO; installed mods: remuda mod list.\n";
const DIAGNOSTIC_LIMIT: u64 = 8192;
const WORKSPACE_TIMEOUT: Duration = Duration::from_secs(8);

pub const AUTHENTICATED_SSH_OPTIONS: &[&str] = &[
    "-S",
    "none",
    "-o",
    "SendEnv=-*",
    "-o",
    "PermitLocalCommand=no",
    "-o",
    "StrictHostKeyChecking=yes",
    "-o",
    "BatchMode=yes",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootstrapFailure {
    LegacyHelperMissing,
    SshClientUnavailable,
    SshConnection,
    InvalidHandshake,
    DaemonUnavailable,
    TimedOut,
}

impl BootstrapFailure {
    fn exchange(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::TimedOut => Self::TimedOut,
            io::ErrorKind::InvalidData => Self::InvalidHandshake,
            _ => Self::DaemonUnavailable,
        }
    }
}

impl std::fmt::Display for BootstrapFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::LegacyHelperMissing => "The installed Remuda predates the workspace helper.",
            Self::SshClientUnavailable => "Could not start the local SSH client.",
            Self::SshConnection => {
                "SSH could not connect. Check credentials, host key, and network."
            }
            Self::InvalidHandshake => {
                "The remote command did not provide a valid Remuda workspace handshake."
            }
            Self::DaemonUnavailable => "The remote Remuda workspace could not reach its daemon.",
            Self::TimedOut => "The remote Remuda workspace did not respond in time.",
        })
    }
}

#[derive(Clone)]
pub struct SshWorkspace {
    connection: Arc<Connection>,
    destination: Arc<str>,
    source_node: Option<Arc<str>>,
    peer_control: bool,
    node_operations: bool,
}

impl SshWorkspace {
    pub fn connect(destination: &str) -> Result<Self, BootstrapFailure> {
        if !valid_ssh_destination(destination) {
            return Err(BootstrapFailure::SshConnection);
        }
        let mut command = Command::new("ssh");
        command
            .args(AUTHENTICATED_SSH_OPTIONS)
            .args([
                "-T",
                "-a",
                "-x",
                "-o",
                "ClearAllForwardings=yes",
                "--",
                destination,
                WORKSPACE_COMMAND,
            ])
            .env_remove("REMUDA_BROWSER_CLIENT");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        Self::connect_command(destination, command)
    }

    fn connect_command(destination: &str, mut command: Command) -> Result<Self, BootstrapFailure> {
        use BootstrapFailure::SshClientUnavailable;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| SshClientUnavailable)?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let stderr = child.stderr.take().expect("piped stderr");
        let child = Arc::new(Mutex::new(child));
        let (jobs, incoming) = mpsc::sync_channel::<Job>(3);
        let connection = Arc::new(Connection {
            child: child.clone(),
            jobs,
        });
        let (diagnostics, received) = mpsc::sync_channel(1);
        let (greeting, received_greeting) = mpsc::sync_channel(1);
        let deadline = Instant::now() + WORKSPACE_TIMEOUT;
        let diagnostics_worker = std::thread::Builder::new()
            .name("ssh-diagnostics".into())
            .spawn(move || {
                let _ = diagnostics.send(read_ssh_diagnostics(stderr));
            });
        if diagnostics_worker.is_err() {
            stop_child(&child);
            return Err(SshClientUnavailable);
        }
        let process = child.clone();
        let request_worker = std::thread::Builder::new()
            .name("ssh-workspace".into())
            .spawn(move || {
                let opened = read_workspace_greeting(&mut stdout, &process, received, deadline);
                let ready = opened.is_ok();
                if greeting.send(opened).is_ok() && ready {
                    serve_jobs(incoming, |request| {
                        exchange(&mut stdin, &mut stdout, request)
                    });
                }
                stop_child(&process);
            });
        if request_worker.is_err() {
            stop_child(&child);
            return Err(SshClientUnavailable);
        }
        received_greeting
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => BootstrapFailure::TimedOut,
                mpsc::RecvTimeoutError::Disconnected => SshClientUnavailable,
            })??;

        let mut workspace = Self {
            connection,
            destination: destination.into(),
            source_node: None,
            peer_control: false,
            node_operations: false,
        };
        workspace.probe_daemon()?;
        Ok(workspace)
    }

    fn probe_daemon(&mut self) -> Result<(), BootstrapFailure> {
        match self
            .request(&Request::List)
            .map_err(BootstrapFailure::exchange)?
        {
            Response::Sessions(_) => {}
            Response::Error(_) => return Err(BootstrapFailure::DaemonUnavailable),
            _ => return Err(BootstrapFailure::InvalidHandshake),
        }
        if let Response::Value(node) = self
            .dispatch_frame(WORKSPACE_IDENTITY_REQUEST.to_vec(), None)
            .map_err(BootstrapFailure::exchange)?
        {
            self.source_node = Some(node.into());
            self.peer_control = matches!(
                self.request_workspace_peer(WorkspacePeerOp::ControlSupport)
                    .map_err(BootstrapFailure::exchange)?,
                Response::Ok
            );
        }
        self.node_operations = matches!(
            self.request_workspace_peer(WorkspacePeerOp::NodeOperationsSupport)
                .map_err(BootstrapFailure::exchange)?,
            Response::Ok
        );
        Ok(())
    }

    pub fn request_keymap(&self, timeout: Duration) -> io::Result<Response> {
        let deadline = Instant::now() + timeout;
        let mut remaining = timeout;
        loop {
            let reply = self.dispatch_frame_with_timeout(
                WORKSPACE_KEYMAP_REQUEST.to_vec(),
                None,
                remaining,
            );
            // Directory and document workers can fill the queue before the
            // TUI reads its bindings. Refusal guarantees no exchange started.
            match reply {
                Err(error) if is_queue_refusal(&error) => {
                    let pause = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(Duration::from_millis(20).min(pause));
                    remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(error);
                    }
                }
                result => return result,
            }
        }
    }

    /// End an owned client session even if its polling workers have clones.
    pub fn disconnect(&self) {
        stop_child(&self.connection.child);
    }

    pub fn supports_peer_control(&self) -> bool {
        self.peer_control
    }

    pub fn supports_node_operations(&self) -> bool {
        self.node_operations
    }

    pub fn destination(&self) -> &str {
        &self.destination
    }

    pub fn source_node(&self) -> Option<&str> {
        self.source_node.as_deref()
    }

    pub fn peers(&self) -> Result<Vec<WorkspacePeerInfo>, String> {
        self.peers_with_timeout(WORKSPACE_TIMEOUT)
    }

    pub fn peers_with_timeout(&self, timeout: Duration) -> Result<Vec<WorkspacePeerInfo>, String> {
        let request = WorkspacePeerRequest::WorkspacePeer(WorkspacePeerOp::Directory);
        let frame = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
        match self.dispatch_frame_with_timeout(frame, None, timeout) {
            Ok(Response::Value(directory)) => {
                serde_json::from_str(&directory).map_err(|error| error.to_string())
            }
            // The v1 helper predates the additive peer envelope. Its local
            // workspace remains usable after it declines this capability.
            Ok(Response::Error(reason)) if reason == "invalid workspace request" => Ok(Vec::new()),
            Ok(Response::Error(reason)) => Err(reason),
            Ok(_) => Err("unexpected SSH peer directory reply".into()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn input_transport(
        self,
        peer: Option<String>,
        cancelled: Arc<AtomicBool>,
    ) -> io::Result<SshInput> {
        if peer.is_some() && !self.peer_control {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "SSH peer control unsupported",
            ));
        }
        Ok(SshInput {
            workspace: self,
            peer,
            cancelled,
        })
    }

    pub fn request_peer(
        &self,
        peer: &str,
        operation: WorkspacePeerSessionOp,
    ) -> io::Result<Response> {
        self.request_workspace_peer(WorkspacePeerOp::Session {
            peer: peer.to_owned(),
            operation,
        })
    }

    /// Capture through the gateway or through its admitted peer route.
    pub fn capture_session(
        &self,
        peer: Option<&str>,
        name: &str,
        instance_id: &str,
        scrollback: usize,
    ) -> io::Result<Response> {
        match peer {
            Some(peer) => self.request_peer(
                peer,
                WorkspacePeerSessionOp::Capture {
                    name: name.to_owned(),
                    instance_id: instance_id.to_owned(),
                    scrollback,
                },
            ),
            None => self.request(&Request::CaptureStyled {
                name: name.to_owned(),
                scrollback,
            }),
        }
    }

    /// Resize only the requested instance through a route that permits control.
    pub fn resize_session(
        &self,
        peer: Option<&str>,
        name: &str,
        instance_id: &str,
        size: remuda_core::session::agent::Size,
    ) -> io::Result<Response> {
        let name = name.to_owned();
        let instance_id = instance_id.to_owned();
        match peer {
            Some(peer) if self.supports_peer_control() => self.request_peer(
                peer,
                WorkspacePeerSessionOp::Resize {
                    name,
                    instance_id,
                    size,
                },
            ),
            Some(_) => Ok(Response::RemoteControlDisabled),
            None => self.request(&Request::ResizeSession {
                name,
                instance_id,
                size,
            }),
        }
    }

    fn request_workspace_peer(&self, operation: WorkspacePeerOp) -> io::Result<Response> {
        let request = WorkspacePeerRequest::WorkspacePeer(operation);
        self.dispatch_frame(serde_json::to_vec(&request)?, None)
    }

    pub fn request(&self, request: &Request) -> io::Result<Response> {
        self.dispatch(request, None)
    }

    fn dispatch(
        &self,
        request: &Request,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> io::Result<Response> {
        self.dispatch_frame(serde_json::to_vec(request)?, cancelled)
    }

    fn dispatch_frame(
        &self,
        request: Vec<u8>,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> io::Result<Response> {
        self.dispatch_frame_with_timeout(request, cancelled, WORKSPACE_TIMEOUT)
    }

    fn dispatch_frame_with_timeout(
        &self,
        request: Vec<u8>,
        cancelled: Option<Arc<AtomicBool>>,
        timeout: Duration,
    ) -> io::Result<Response> {
        dispatch_job(&self.connection.jobs, request, cancelled, timeout, || {
            self.connection.abort()
        })
    }
}

/// Adapt the gateway to the same cached read, exact-instance capture and
/// ordered-input port as an admitted cluster node.
impl PeerLink for SshWorkspace {
    fn send(&self, request: &Request, timeout: Duration) -> io::Result<Response> {
        let guarded_line = guarded_ssh_line(request);
        let request = guarded_line.as_ref().unwrap_or(request);
        let frames = serde_json::to_vec(request)?;
        let result = self.dispatch_frame_with_timeout(frames, None, timeout);
        if matches!(request, Request::Close { .. }) {
            return Ok(ssh_close_reply(result));
        }
        if !matches!(
            request,
            Request::Input { .. } | Request::RemoteInputLine { .. }
        ) {
            return result;
        }
        Ok(ssh_input_reply(request, result))
    }
}

/// An SSH write missing its definitive reply must never be replayed by an
/// input queue. Busy and rate-limit responses prove the write did not start.
pub fn ssh_input_reply(request: &Request, result: io::Result<Response>) -> Response {
    match result {
        Ok(response) if response.input_receipt().is_some() => response,
        // These exact front refusals preceded any dispatch. Use the existing
        // unsupported reply the common composer recognizes.
        Ok(Response::Error(reason))
            if matches!(request, Request::RemoteInputLine { .. })
                && reason == "request is not available to the workspace" =>
        {
            Response::error(INVALID_REMOTE_REQUEST)
        }
        Err(error) if is_queue_refusal(&error) => Response::Busy,
        // Any other answer could have been lost after the write reached the
        // remote daemon. Never let the common line queue replay it.
        _ => Response::Uncertain,
    }
}

pub fn ssh_close_reply(result: io::Result<Response>) -> Response {
    match result {
        Ok(reply) => reply,
        Err(error) if is_queue_refusal(&error) => Response::Busy,
        Err(_) => Response::Uncertain,
    }
}

/// Both SSH terminal paths preserve the batch identity but use the guarded
/// remote line variant expected by the helper.
pub fn guarded_ssh_line(request: &Request) -> Option<Request> {
    let Request::InputLine {
        name,
        instance_id,
        client_id,
        seq,
        bytes,
    } = request
    else {
        return None;
    };
    Some(Request::RemoteInputLine {
        name: name.clone(),
        instance_id: instance_id.clone(),
        client_id: client_id.clone(),
        seq: *seq,
        bytes: bytes.clone(),
    })
}

fn stop_child(child: &Mutex<Child>) {
    let mut child = child.lock().unwrap();
    let _ = child.kill();
    let _ = child.wait();
}

fn read_ssh_diagnostics(mut stderr: impl Read) -> io::Result<Vec<u8>> {
    let mut captured = Vec::new();
    (&mut stderr)
        .take(DIAGNOSTIC_LIMIT + 1)
        .read_to_end(&mut captured)?;
    // Drain the pipe after the cap so a large remote diagnostic does not stall SSH.
    io::copy(&mut stderr, &mut io::sink())?;
    Ok(captured)
}

fn read_workspace_greeting(
    stdout: &mut impl BufRead,
    child: &Mutex<Child>,
    diagnostics: mpsc::Receiver<io::Result<Vec<u8>>>,
    deadline: Instant,
) -> Result<(), BootstrapFailure> {
    let mut hello = Vec::new();
    stdout
        .take((WORKSPACE_HELLO.len() + 1) as u64)
        .read_until(b'\n', &mut hello)
        .map_err(|_| BootstrapFailure::SshConnection)?;
    if hello == WORKSPACE_HELLO {
        return Ok(());
    }
    if !hello.is_empty() {
        return Err(BootstrapFailure::InvalidHandshake);
    }
    // Empty stdout alone cannot distinguish old Remuda from a connection or
    // authentication failure. Observe the process's normal exit separately.
    let status = loop {
        if let Some(status) = child
            .lock()
            .unwrap()
            .try_wait()
            .map_err(|_| BootstrapFailure::SshConnection)?
        {
            break status;
        }
        if Instant::now() >= deadline {
            return Err(BootstrapFailure::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if status.code() == Some(255) {
        return Err(BootstrapFailure::SshConnection);
    }
    if status.code() == Some(1)
        && diagnostics
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok_and(|result| result.is_ok_and(|stderr| stderr == LEGACY_DIAGNOSTIC))
    {
        return Err(BootstrapFailure::LegacyHelperMissing);
    }
    Err(BootstrapFailure::InvalidHandshake)
}

fn dispatch_job(
    jobs: &mpsc::SyncSender<Job>,
    request: Vec<u8>,
    cancelled: Option<Arc<AtomicBool>>,
    timeout: Duration,
    abort: impl FnOnce(),
) -> io::Result<Response> {
    // Both handoffs rendezvous with the caller. A worker cannot start after
    // the caller abandons a queued job, or start the next exchange while a
    // timed-out caller is still aborting this one.
    let (started, start) = mpsc::sync_channel(0);
    let (reply, result) = mpsc::sync_channel(0);
    let queued_until = Instant::now() + timeout;
    jobs.try_send(Job {
        request,
        cancelled,
        queued_until,
        started,
        reply,
    })
    .map_err(|error| match error {
        mpsc::TrySendError::Full(_) => {
            io::Error::new(io::ErrorKind::WouldBlock, QueueRefusal::Busy)
        }
        mpsc::TrySendError::Disconnected(_) => {
            io::Error::new(io::ErrorKind::BrokenPipe, "SSH workspace unavailable")
        }
    })?;
    match start.recv_timeout(queued_until.saturating_duration_since(Instant::now())) {
        Ok(()) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                QueueRefusal::Expired,
            ));
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "SSH workspace ended before request",
            ));
        }
    }
    match result.recv_timeout(timeout) {
        Ok(value) => value,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // Delivery is unknown after an active timeout. Close the stream
            // before dropping the reply receiver and never replay the request.
            abort();
            drop(result);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "SSH workspace did not answer",
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "SSH workspace ended during request",
        )),
    }
}

fn serve_jobs(incoming: mpsc::Receiver<Job>, mut run: impl FnMut(&[u8]) -> io::Result<Response>) {
    for job in incoming {
        if job.started.send(()).is_err() {
            continue;
        }
        let refusal = if Instant::now() >= job.queued_until {
            Some(io::Error::new(
                io::ErrorKind::TimedOut,
                QueueRefusal::Expired,
            ))
        } else if job
            .cancelled
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            Some(io::Error::other("SSH input detached"))
        } else {
            None
        };
        if let Some(error) = refusal {
            if job.reply.send(Err(error)).is_err() {
                break;
            }
            continue;
        }
        let result = run(&job.request);
        let failed = result.is_err();
        if job.reply.send(result).is_err() || failed {
            break;
        }
    }
}

pub struct SshInput {
    workspace: SshWorkspace,
    peer: Option<String>,
    cancelled: Arc<AtomicBool>,
}

impl InputTransport for SshInput {
    fn send(&mut self, request: &Request) -> io::Result<Response> {
        let cancelled = Some(self.cancelled.clone());
        let Some(peer) = &self.peer else {
            return self.workspace.dispatch(request, cancelled);
        };
        let operation = match request {
            Request::InstanceMouseState { name, instance_id } => {
                WorkspacePeerSessionOp::MouseState {
                    name: name.clone(),
                    instance_id: instance_id.clone(),
                }
            }
            Request::Input {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
            }
            | Request::RemoteInputLine {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
            } => WorkspacePeerSessionOp::Input {
                name: name.clone(),
                instance_id: instance_id.clone(),
                client_id: client_id.clone(),
                seq: *seq,
                bytes: bytes.clone(),
                line: matches!(request, Request::RemoteInputLine { .. }),
            },
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "not an SSH input request",
                ))
            }
        };
        let request = WorkspacePeerRequest::WorkspacePeer(WorkspacePeerOp::Session {
            peer: peer.clone(),
            operation,
        });
        self.workspace
            .dispatch_frame(serde_json::to_vec(&request)?, cancelled)
    }
}

fn frame(input: &mut impl BufRead, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > limit || bytes.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid SSH workspace frame",
        ));
    }
    Ok(bytes)
}

fn exchange(
    output: &mut impl Write,
    input: &mut impl BufRead,
    json: &[u8],
) -> io::Result<Response> {
    if json.len() > MAX_FRAME_BYTES {
        return Err(io::Error::other("SSH workspace request too large"));
    }
    output.write_all(json)?;
    output.write_all(b"\n")?;
    output.flush()?;
    serde_json::from_slice(&frame(input, MAX_WORKSPACE_RESPONSE_BYTES + 1)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid SSH workspace reply"))
}

/// Arguments shared by Browser's native and terminal SSH clients.
pub fn ssh_arguments(destination: &str) -> [&str; 8] {
    [
        "-a",
        "-x",
        "-o",
        "ClearAllForwardings=yes",
        "-t",
        "--",
        destination,
        "remuda",
    ]
}

pub fn valid_ssh_destination(destination: &str) -> bool {
    fn name(value: &str) -> bool {
        value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    }
    let host = match destination.split_once('@') {
        Some((user, host)) if name(user) => host,
        Some(_) => return false,
        None => destination,
    };
    name(host) || host.parse::<std::net::Ipv6Addr>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn bootstrap_distinguishes_missing_helper_from_other_ssh_failures() {
        const OLD_CLI: &str = "printf '%s\n'             'remuda: no command or mod with that name.'             'Next: if this is a mod, install it with remuda mod install OWNER/REPO; installed mods: remuda mod list.' >&2; exit 1";
        let failure = |script: &str| {
            let mut ssh = Command::new("/bin/sh");
            ssh.args(["-c", script]);
            SshWorkspace::connect_command("fixture", ssh)
                .err()
                .expect("probe failed")
        };
        let legacy = failure(OLD_CLI);
        let denied = failure("printf 'Permission denied (publickey).\n' >&2; exit 255");
        let malformed = failure("printf 'remuda-browser-workspace-v2\n'; exit 1");
        assert_eq!(legacy, BootstrapFailure::LegacyHelperMissing);
        assert_eq!(denied, BootstrapFailure::SshConnection);
        assert_eq!(malformed, BootstrapFailure::InvalidHandshake);
        assert_eq!(failure("exit 1"), BootstrapFailure::InvalidHandshake);
        assert_eq!(
            failure("printf 'remuda: command not found\n' >&2; exit 127"),
            BootstrapFailure::InvalidHandshake
        );
        assert_eq!(
            failure("printf 'remuda-browser-workspace-v1\n'; IFS= read -r request; printf '{\"Error\":\"daemon unavailable\"}\n'"),
            BootstrapFailure::DaemonUnavailable
        );

        // A server can speak the v1 workspace protocol without any of the
        // newer optional capability messages.
        let mut v1_ssh = Command::new("/bin/sh");
        v1_ssh.args([
            "-c",
            r#"
            printf 'remuda-browser-workspace-v1\n'
            while IFS= read -r request; do
                case "$request" in
                    '"List"') printf '{"Sessions":[]}\n' ;;
                    *) printf '{"Error":"invalid workspace request"}\n' ;;
                esac
            done
        "#,
        ]);
        let v1 = SshWorkspace::connect_command("fixture", v1_ssh).unwrap();
        assert!(!v1.node_operations);
        assert!(!v1.peer_control);
        assert_eq!(
            v1.request_keymap(Duration::from_secs(1)).unwrap(),
            Response::error("invalid workspace request"),
        );
    }

    #[cfg(unix)]
    #[test]
    fn ssh_line_losing_its_reply_is_uncertain() {
        let mut ssh = Command::new("/bin/sh");
        ssh.args([
            "-c",
            r#"
            printf 'remuda-browser-workspace-v1\n'
            while IFS= read -r request; do
                case "$request" in
                    '"List"') printf '{"Sessions":[]}\n' ;;
                    '{"RemoteInputLine":'* ) exit 0 ;;
                    *) printf '{"Error":"invalid workspace request"}\n' ;;
                esac
            done
        "#,
        ]);
        let workspace = SshWorkspace::connect_command("fixture", ssh).unwrap();
        let request = Request::InputLine {
            name: "example".into(),
            instance_id: "pinned".into(),
            client_id: "0123456789abcdef0123456789abcdef".into(),
            seq: 1,
            bytes: b"one line\r".to_vec(),
        };
        assert_eq!(
            workspace.send(&request, Duration::from_secs(2)).unwrap(),
            Response::Uncertain
        );
    }

    #[test]
    fn expired_queued_write_leaves_the_active_exchange_alive() {
        let (jobs, incoming) = mpsc::sync_channel(3);
        let (entered, active) = mpsc::sync_channel(0);
        let (release, wait) = mpsc::sync_channel(1);
        let (observed, wire) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            serve_jobs(incoming, |bytes| {
                observed.send(bytes.to_vec()).unwrap();
                if bytes == b"active" {
                    entered.send(()).unwrap();
                }
                if matches!(bytes, b"active" | b"stalled") {
                    wait.recv().unwrap();
                }
                Ok(Response::Ok)
            });
        });

        let earlier = jobs.clone();
        let active_call = std::thread::spawn(move || {
            dispatch_job(
                &earlier,
                b"active".to_vec(),
                None,
                Duration::from_secs(2),
                || panic!("the active request should finish within its service budget"),
            )
        });
        active.recv_timeout(Duration::from_secs(2)).unwrap();
        let aborted = std::cell::Cell::new(false);
        let expired = dispatch_job(
            &jobs,
            b"expired-write".to_vec(),
            None,
            Duration::from_millis(20),
            || aborted.set(true),
        );
        release.send(()).unwrap();
        let expired = expired.unwrap_err();
        assert_eq!(expired.kind(), io::ErrorKind::TimedOut);
        assert!(is_queue_refusal(&expired));
        assert!(
            !aborted.get(),
            "a queued write timeout aborted the active exchange"
        );
        assert_eq!(active_call.join().unwrap().unwrap(), Response::Ok);
        assert_eq!(
            dispatch_job(
                &jobs,
                b"next".to_vec(),
                None,
                Duration::from_secs(2),
                || { panic!("the next request should succeed") }
            )
            .unwrap(),
            Response::Ok
        );
        let stalled = dispatch_job(
            &jobs,
            b"stalled".to_vec(),
            None,
            Duration::from_millis(250),
            || {
                aborted.set(true);
                release.send(()).unwrap();
            },
        );
        let stalled = stalled.unwrap_err();
        assert_eq!(stalled.kind(), io::ErrorKind::TimedOut);
        assert!(!is_queue_refusal(&stalled));
        assert!(aborted.get(), "an active timeout must abort the stream");
        drop(jobs);
        worker.join().unwrap();
        assert_eq!(
            wire.into_iter().collect::<Vec<_>>(),
            vec![b"active".to_vec(), b"next".to_vec(), b"stalled".to_vec()]
        );
    }

    #[test]
    fn reply_frames_require_newline_and_respect_bound() {
        assert_eq!(frame(&mut &b"abc\nrest"[..], 4).unwrap(), b"abc\n");
        assert!(frame(&mut &b"abc"[..], 4).is_err());
        assert!(frame(&mut &b"abcd\n"[..], 4).is_err());
    }
}
