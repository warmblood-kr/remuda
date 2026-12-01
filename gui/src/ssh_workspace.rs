//! A single authenticated SSH connection to the remote workspace helper.

use remuda_core::protocol::{Request, Response};
use remuda_native::{
    net::browser::valid_ssh_destination,
    remote_front::{
        WorkspacePeerInfo, WorkspacePeerOp, WorkspacePeerRequest, WorkspacePeerSessionOp,
        MAX_FRAME_BYTES, MAX_WORKSPACE_RESPONSE_BYTES, WORKSPACE_COMMAND, WORKSPACE_HELLO,
        WORKSPACE_IDENTITY_REQUEST,
    },
    session_preview::CaptureFailure,
    strict_input::InputTransport,
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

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

pub(super) const AUTHENTICATED_SSH_OPTIONS: &[&str] = &[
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
pub(crate) enum BootstrapFailure {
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
pub(crate) struct SshWorkspace {
    connection: Arc<Connection>,
    destination: Arc<str>,
    source_node: Option<Arc<str>>,
    peer_control: bool,
    pub(super) node_operations: bool,
}

impl SshWorkspace {
    pub(crate) fn connect(destination: &str) -> Result<Self, BootstrapFailure> {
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
        let deadline = Instant::now() + crate::provider::TIMEOUT;
        let diagnostics_worker = std::thread::Builder::new()
            .name("gui-ssh-diagnostics".into())
            .spawn(move || {
                let _ = diagnostics.send(read_ssh_diagnostics(stderr));
            });
        if diagnostics_worker.is_err() {
            stop_child(&child);
            return Err(SshClientUnavailable);
        }
        let process = child.clone();
        let request_worker = std::thread::Builder::new()
            .name("gui-ssh-workspace".into())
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

    pub(crate) fn destination(&self) -> &str {
        &self.destination
    }

    pub(crate) fn source_node(&self) -> Option<&str> {
        self.source_node.as_deref()
    }

    fn peers(&self) -> Result<Vec<WorkspacePeerInfo>, String> {
        match self.request_workspace_peer(WorkspacePeerOp::Directory) {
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
        use remuda_native::session_preview::{capture, decode_capture, IdentityPolicy};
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
                decode_capture(response, expected, IdentityPolicy::Strict, true)
            }
            None => capture(
                self,
                &selection.name,
                expected,
                scrollback,
                IdentityPolicy::Strict,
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
            Some(peer) if self.peer_control => self.request_peer(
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

    pub(crate) fn input_transport(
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

    fn request_peer(&self, peer: &str, operation: WorkspacePeerSessionOp) -> io::Result<Response> {
        self.request_workspace_peer(WorkspacePeerOp::Session {
            peer: peer.to_owned(),
            operation,
        })
    }

    fn request_workspace_peer(&self, operation: WorkspacePeerOp) -> io::Result<Response> {
        let request = WorkspacePeerRequest::WorkspacePeer(operation);
        self.dispatch_frame(serde_json::to_vec(&request)?, None)
    }

    pub(crate) fn request(&self, request: &Request) -> io::Result<Response> {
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
        dispatch_job(
            &self.connection.jobs,
            request,
            cancelled,
            crate::provider::TIMEOUT,
            || self.connection.abort(),
        )
    }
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
            io::Error::new(io::ErrorKind::WouldBlock, "SSH workspace busy")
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
                "SSH request expired in queue",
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
                "SSH request expired in queue",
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

pub(crate) struct SshInput {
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
        let line = matches!(request, Request::RemoteInputLine { .. });
        let (Request::Input {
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
        }) = request
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an SSH input request",
            ));
        };
        let request = WorkspacePeerRequest::WorkspacePeer(WorkspacePeerOp::Session {
            peer: peer.clone(),
            operation: WorkspacePeerSessionOp::Input {
                name: name.clone(),
                instance_id: instance_id.clone(),
                client_id: client_id.clone(),
                seq: *seq,
                bytes: bytes.clone(),
                line,
            },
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
        assert_eq!(expired.unwrap_err().kind(), io::ErrorKind::TimedOut);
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
        assert_eq!(stalled.unwrap_err().kind(), io::ErrorKind::TimedOut);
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

impl crate::SessionCatalogSource for SshWorkspace {
    fn sessions(&self) -> Result<Vec<crate::Session>, String> {
        SshWorkspace::sessions(self)
    }

    fn peers(&self) -> Result<Vec<WorkspacePeerInfo>, String> {
        SshWorkspace::peers(self)
    }

    fn peer_sessions(&self, peer: &str) -> Result<Vec<crate::Session>, String> {
        SshWorkspace::peer_sessions(self, peer)
    }
}

impl remuda_native::tui::SessionPort for SshWorkspace {
    type Keys = remuda_native::client::Hold;

    fn request(&self, request: &Request) -> io::Result<Response> {
        SshWorkspace::request(self, request)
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
        self.destination.to_string()
    }

    fn remote_node(&self) -> Option<String> {
        Some(self.destination.to_string())
    }
}
