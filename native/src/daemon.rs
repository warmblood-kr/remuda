//! The daemon: it owns the sessions, and it outlives every client.
//!
//! 정수님, 2026-09-10: *"일종의 tmux 같은 pty manager, which support daemon
//! mode. with session list so that user can select a session to attach."*
//!
//! That "outlives" is the whole reason a daemon exists rather than a library
//! call. A session is where an agent gets logged in by a human and then works
//! for hours; if it died when the viewer's terminal closed, attaching could
//! never be the credential path it has to be.
//!
//! One connection carries one request. After an accepted `Attach` the same
//! connection stops speaking the protocol and becomes a raw byte pipe, in both
//! directions, until either end hangs up.

use crate::image::Image;
use crate::ipc::{self, Listener, Stream, TryClone};
use crate::process_ancestry;
use crate::pty::PtyAgent;
#[cfg(unix)]
use interprocess::local_socket::traits::Listener as _;
#[cfg(windows)]
use interprocess::local_socket::traits::ListenerExt;
#[cfg(unix)]
use interprocess::local_socket::traits::Stream as LocalStream;
#[cfg(unix)]
use interprocess::local_socket::ListenerNonblockingMode;
use remuda_core::agent::Result as AgentResult;
pub use remuda_core::protocol::ListenerStatus;
use remuda_core::protocol::{
    collapse_runs, sanitize_secret_prompt_text, ListenerOp, Request, Response, StyledScreen,
};
use remuda_core::{Clock, Registry, Session, Size};
use std::collections::HashMap;
#[cfg(windows)]
use std::io::BufRead;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::SystemClock;
use portable_pty::CommandBuilder;

/// Each protocol connection carries one request; cap all simultaneous long
/// polls so they cannot consume an unbounded number of daemon worker threads.
pub(crate) const MAX_CONCURRENT_SYNCS: usize = 16;
static ACTIVE_SYNCS: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_NEW_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static LIFECYCLE_CHANGE: Mutex<()> = Mutex::new(());
static SHUTTING_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct NewRequestInFlight;

impl NewRequestInFlight {
    fn start() -> Option<Self> {
        ACTIVE_NEW_REQUESTS.fetch_add(1, Ordering::SeqCst);
        let in_flight = Self;
        (!SHUTTING_DOWN.load(Ordering::SeqCst)).then_some(in_flight)
    }
}

impl Drop for NewRequestInFlight {
    fn drop(&mut self) {
        ACTIVE_NEW_REQUESTS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn wait_for_new_requests() -> usize {
    const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
    let deadline = std::time::Instant::now() + DRAIN_TIMEOUT;
    while ACTIVE_NEW_REQUESTS.load(Ordering::SeqCst) != 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let still_in_flight = ACTIVE_NEW_REQUESTS.load(Ordering::SeqCst);
    if still_in_flight != 0 {
        eprintln!(
            "remuda: continuing shutdown with {still_in_flight} New request(s) still in flight"
        );
    }
    still_in_flight
}

/// Longest a caller found in no session waits for in-flight `new` requests:
/// a host-backed start may wait this long for its host to publish.
#[cfg(not(windows))]
const STARTING_SESSIONS_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Wait, bounded, until no `new` request is in flight; `true` when one was.
#[cfg(not(windows))]
fn wait_for_starting_sessions() -> bool {
    if ACTIVE_NEW_REQUESTS.load(Ordering::SeqCst) == 0 {
        return false;
    }
    let deadline = std::time::Instant::now() + STARTING_SESSIONS_WAIT;
    while ACTIVE_NEW_REQUESTS.load(Ordering::SeqCst) != 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

struct SyncPermit;

impl SyncPermit {
    fn acquire() -> Option<Self> {
        ACTIVE_SYNCS
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |active| {
                (active < MAX_CONCURRENT_SYNCS).then_some(active + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

fn acquire_sync_permit() -> Result<SyncPermit, Response> {
    SyncPermit::acquire().ok_or(Response::SyncAtCapacity)
}

impl Drop for SyncPermit {
    fn drop(&mut self) {
        ACTIVE_SYNCS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Where a node's socket lives. Prefer `$XDG_RUNTIME_DIR`; Android falls back
/// to its process temp directory, while other Unix systems keep their old path.
pub fn socket_path(server: &str) -> PathBuf {
    socket_path_in(&runtime_dir(), server)
}

/// Runtime root used by the client and daemon entry points.
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("REMUDA_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_runtime_dir)
}

/// The same derivation with the runtime directory supplied — what the daemon
/// tests use, so they exercise the shipped naming instead of a hand-built path
/// that only resembles it.
pub fn socket_path_in(base: &Path, server: &str) -> PathBuf {
    #[cfg(unix)]
    {
        base.join("remuda").join(format!("{server}.sock"))
    }
    // A named pipe has no directory to live in, so the runtime directory folds
    // into the pipe's NAME. That is what keeps `REMUDA_RUNTIME_DIR` isolating
    // one daemon from another on Windows the way a directory does on unix.
    #[cfg(windows)]
    {
        PathBuf::from(format!(
            r"\\.\pipe\remuda-{:016x}-{server}",
            fingerprint(base.as_os_str())
        ))
    }
}

fn default_runtime_dir() -> PathBuf {
    let xdg_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    let temp_dir = std::env::temp_dir();
    #[cfg(unix)]
    {
        let who = std::env::var("USER").unwrap_or_else(|_| "nobody".into());
        runtime_base_for(
            cfg!(target_os = "android"),
            xdg_runtime_dir.as_deref(),
            &temp_dir,
            &who,
        )
    }
    #[cfg(windows)]
    {
        let who = std::env::var("USERNAME").unwrap_or_else(|_| "nobody".into());
        runtime_base_for(false, xdg_runtime_dir.as_deref(), &temp_dir, &who)
    }
}

fn runtime_base_for(
    is_android: bool,
    xdg_runtime_dir: Option<&std::ffi::OsStr>,
    temp_dir: &Path,
    user: &str,
) -> PathBuf {
    if let Some(path) = xdg_runtime_dir {
        return PathBuf::from(path);
    }
    if is_android {
        return temp_dir.to_path_buf();
    }
    #[cfg(unix)]
    {
        PathBuf::from(format!("/tmp/remuda-{user}"))
    }
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"\\remuda\{user}"))
    }
}

/// FNV-1a over the runtime directory, so an arbitrarily long path still yields
/// a pipe name inside the 256-character limit. Only used on Windows.
#[cfg(windows)]
fn fingerprint(text: &std::ffi::OsStr) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The shell a bare `new` starts. `$SHELL` first on every host: a person's
/// shell is their own choice, and nothing here improves on it.
pub fn default_shell() -> String {
    shell_or_default(std::env::var("SHELL").ok())
}

/// `powershell.exe` and not `pwsh.exe`: 5.1 is in-box on every supported
/// Windows and 7 is a separate install, so `pwsh` risks prefilling the prompt
/// with a binary that is not on the machine — worse than the `cmd.exe` it replaces.
fn shell_or_default(configured: Option<String>) -> String {
    configured.unwrap_or_else(|| {
        if cfg!(windows) {
            "powershell.exe"
        } else {
            "sh"
        }
        .to_string()
    })
}

/// Whether a session that ended keeps its entry. Off by default: 정수님,
/// 2026-09-10, asked that a session go away by itself when its program exits.
/// Read in the DAEMON's environment, so changing it takes a `remuda stop`.
pub(crate) fn keep_exited() -> bool {
    std::env::var("REMUDA_KEEP_EXITED").is_ok_and(|v| v == "1")
}

/// Where a user's own auto-loaded config lives (XDG `$XDG_CONFIG_HOME`,
/// else the platform's config directory).
fn user_config_path() -> Option<PathBuf> {
    crate::storage::user_file_path_for(
        crate::storage::Kind::Config,
        "init.lua",
        cfg!(windows),
        &|name| std::env::var_os(name),
    )
}

/// Evaluate the user's config `init.lua`, once, at daemon boot.
/// Absence is silent; a broken file is reported but never poisons the
/// image the way an `Err` in `Image::spawn`'s `ready` chain would (steps/035).
fn load_user_config(image: &Image) {
    let result = match user_config_path() {
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(source) => image
                .eval(&source, Some(&path.display().to_string()))
                .map(|_| ())
                .map_err(|error| format!("error loading {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        },
        None => Ok(()),
    };
    if let Err(error) = &result {
        eprintln!("remuda: {error}");
    }
    image.finish_user_config(result);
}

/// Serve until the listener dies. Caution: connect before unlinking — an
/// unconditional unlink displaces a *live* peer, which then keeps running
/// unreachable and holds its pty children forever.
pub fn serve(path: &Path) -> std::io::Result<()> {
    serve_inner(path, None)
}

/// Serve a CLI-derived path, protecting Remuda's own runtime directory while
/// validating any user-selected socket parent without changing its mode.
pub fn serve_with_runtime(path: &Path, runtime: &Path) -> std::io::Result<()> {
    serve_inner(path, Some(runtime))
}

/// What a reload candidate takes over from the daemon it replaces (#713):
/// the listening socket, backlog included, and the held socket lock.
#[cfg(unix)]
pub struct Handed {
    pub listener: std::os::fd::OwnedFd,
    pub lock: std::os::fd::OwnedFd,
    /// Called once this daemon is about to accept, its hosts claimed.
    pub serving: Box<dyn FnOnce() + Send>,
}

/// Serve on a handed listener: no bind, no lock wait, and the published
/// socket node is adopted as it is.
#[cfg(unix)]
pub fn serve_handed(path: &Path, handed: Handed) -> std::io::Result<()> {
    serve_from(path, None, Some(handed))
}

/// The held socket lock's fd; a reload hands it over (#713).
#[cfg(unix)]
static SOCKET_LOCK_FD: std::sync::OnceLock<std::os::fd::RawFd> = std::sync::OnceLock::new();

/// The socket this daemon serves, for a reload candidate to find its hosts.
static DAEMON_SOCKET: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// How the endpoint was published; `Request::SocketPublication` reports it.
static SOCKET_PUBLICATION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The `SocketPublication` answer, also read by `remuda.daemon.socket_publication()`.
pub(crate) fn socket_publication() -> String {
    SOCKET_PUBLICATION
        .get()
        .cloned()
        .unwrap_or_else(|| "legacy: not recorded".into())
}

/// The pid of the daemon this one took over from in a reload; unset when
/// it started fresh. `remuda.daemon.reloaded_from()` reads it.
pub(crate) static RELOADED_FROM: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Set once per daemon from `<socket>.daemon-id`; see `daemon_instance_id`.
static DAEMON_INSTANCE_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The `REMUDA_DAEMON_ID` this daemon bakes into sessions: the per-socket id
/// that a restart keeps, or the process ID where none is stored (Windows).
fn daemon_instance_id() -> String {
    DAEMON_INSTANCE_ID
        .get()
        .cloned()
        .unwrap_or_else(|| std::process::id().to_string())
}

fn serve_inner(path: &Path, runtime: Option<&Path>) -> std::io::Result<()> {
    #[cfg(unix)]
    return serve_from(path, runtime, None);
    #[cfg(windows)]
    serve_from(path, runtime)
}

fn serve_from(
    path: &Path,
    runtime: Option<&Path>,
    #[cfg(unix)] handed: Option<Handed>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    let (handed, serving) = match handed {
        Some(Handed {
            listener,
            lock,
            serving,
        }) => (Some((listener, lock)), Some(serving)),
        None => (None, None),
    };
    #[cfg(unix)]
    let (_socket_lock, signals, listener, socket_owner) = open_endpoint(path, runtime, handed)?;
    #[cfg(windows)]
    let (_socket_lock, listener, socket_owner) = open_endpoint(path, runtime)?;
    pause_startup_for_tests();
    encrypt_plaintext_credentials_at_startup();
    // Only the daemon serving this socket writes the VFS index (#778). A
    // reload candidate claims it just before it serves; see `claim_vfs`.
    if let Err(error) = crate::cluster::vfs::start_writer(path) {
        eprintln!("remuda daemon: vfs writer token: {error}");
    }
    #[cfg(unix)]
    let candidate = serving.is_some();
    #[cfg(windows)]
    let candidate = false;
    if !candidate {
        claim_vfs();
    }
    let anti_entropy = Arc::new(AntiEntropyTask::start()?);
    let listener_task = Arc::new(DaemonListenerControl::new(ListenerTask::start(path)));

    let registry = Arc::new(Registry::new());
    // The image starts with the daemon and lives exactly as long (step 007).
    // It is started *after* the bind, so the `remuda` table it binds points at
    // a socket that is already accepting — the interpreter's first call cannot
    // race the listener it will talk to.
    let counters = Arc::new(crate::tick::Counters::default());
    let image = Image::spawn(path, Arc::clone(&registry), Arc::clone(&counters));
    // Hosts that outlived an earlier daemon come back as checked handles
    // (#713). It reads only this daemon's own private inventory.
    #[cfg(unix)]
    match image.session_hosts().discover(&registry) {
        Ok(names) if !names.is_empty() => {
            eprintln!(
                "remuda daemon: restored session host registrations: {}",
                names.join(", ")
            );
            for name in &names {
                if let Some(handle) = registry.hosted(name) {
                    watch_hosted_output(&image, &handle);
                }
            }
        }
        Ok(_) => {}
        Err(error) => eprintln!("remuda daemon: session host discovery failed: {error}"),
    }
    // Its own thread, not a synchronous call here — measured, not foreseen:
    // an inline call deadlocks the moment a real `init.lua` does what
    // butler's actually does, calling `remuda.new` (or `send`/`close`/...).
    // Every one of those bindings is `ask()` in script.rs, a real IPC round
    // trip back to THIS daemon's own socket — answered only by the
    // `listener.incoming()` loop below. Calling `load_user_config` inline,
    // before that loop starts, blocks this very thread on a reply that only
    // this same (now-blocked) thread could ever produce. Off on its own
    // thread instead, the load can lag an instant behind the daemon's first
    // accepted connection (a `remuda ls` run in that instant would race it —
    // never poisoned, just possibly early), but it can never wedge startup.
    // Never inside `Image::spawn`'s own `ready` chain either: `tools.lua`
    // (image.rs) is compiled-in and safe to let poison `ready` forever on
    // failure, but this file is user-authored, on the reading machine, not
    // this repo's — a typo here must degrade to "no butler session", never
    // brick every future eval this daemon ever answers.
    {
        let image = image.clone();
        std::thread::spawn(move || load_user_config(&image));
    }
    spawn_ticker(image.clone(), Arc::clone(&counters), Arc::clone(&registry));
    #[cfg(unix)]
    {
        if let Some(serving) = serving {
            claim_vfs();
            serving();
        }
        serve_unix(
            listener,
            (path, runtime),
            signals,
            registry,
            image,
            counters,
            (socket_owner, anti_entropy, Arc::clone(&listener_task)),
        );
    }
    #[cfg(windows)]
    {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let accepted = std::time::SystemTime::now();
            let registry = Arc::clone(&registry);
            let image = image.clone();
            let counters = Arc::clone(&counters);
            let socket_owner = Arc::clone(&socket_owner);
            let anti_entropy = anti_entropy.clone();
            let listener_task = Arc::clone(&listener_task);
            std::thread::spawn(move || {
                let _ = handle(
                    stream,
                    &registry,
                    &image,
                    &counters,
                    socket_owner,
                    anti_entropy,
                    listener_task,
                    accepted,
                );
            });
        }
        listener_task
            .task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .stop_and_join();
        anti_entropy.stop_and_join();
        socket_owner.cleanup();
        Ok(())
    }
}

/// Lock, refuse a live peer, load the daemon id, catch signals, bind (or
/// adopt a handed listener): everything before the daemon starts work.
#[cfg(unix)]
fn open_endpoint(
    path: &Path,
    runtime: Option<&Path>,
    handed: Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)>,
) -> std::io::Result<(
    SocketLock,
    std::os::unix::net::UnixStream,
    Listener,
    Arc<SocketOwnership>,
)> {
    let (lock, handed) = match handed {
        Some((listener, lock)) => (SocketLock::adopt(path, lock)?, Some(listener)),
        None => (SocketLock::acquire(path, runtime)?, None),
    };
    {
        use std::os::fd::AsRawFd;
        let _ = SOCKET_LOCK_FD.set(lock._file.as_raw_fd());
    }
    let _ = DAEMON_SOCKET.set(path.to_path_buf());
    // A handed listener answers this connect itself: it is ours already.
    if handed.is_none() {
        refuse_if_listening(path)?;
    }
    // Under the socket lock: a replacement daemon reads what this one wrote.
    let instance_id_path = lock.state_root.as_ref().map_or_else(
        || instance_id::path_for(path),
        |root| root.join("daemon-id"),
    );
    match instance_id::load_or_create(&instance_id_path) {
        Ok(id) => {
            let _ = DAEMON_INSTANCE_ID.set(id);
        }
        Err(error) if lock.state_root.is_some() => return Err(error),
        Err(error) => eprintln!(
            "remuda daemon: no stable daemon id ({error}); sessions get the process ID instead"
        ),
    }
    // Before the bind: once a client can see the socket, a signal must find
    // the handler, not the default action. Signals queue in the pair until
    // `serve_unix` polls this together with the listener.
    let signals = catch_signals()?;
    let (listener, owner, publication) = match handed {
        Some(fd) => adopt_listener(path, fd)?,
        None => {
            let (listener, owner, mode) = publication::bind_endpoint(path)?;
            (listener, owner, mode.describe())
        }
    };
    let _ = SOCKET_PUBLICATION.set(publication);
    Ok((lock, signals, listener, owner))
}

#[cfg(windows)]
fn open_endpoint(
    path: &Path,
    runtime: Option<&Path>,
) -> std::io::Result<(SocketLock, Listener, Arc<SocketOwnership>)> {
    let lock = SocketLock::acquire(path, runtime)?;
    let _ = DAEMON_SOCKET.set(path.to_path_buf());
    refuse_if_listening(path)?;
    let listener: Listener = ipc::listen(path)?;
    let owner = Arc::new(SocketOwnership::capture(path)?);
    Ok((lock, listener, owner))
}

fn refuse_if_listening(path: &Path) -> std::io::Result<()> {
    if ipc::connect(path).is_ok() {
        return Err(std::io::Error::other(format!(
            "a daemon is already listening at {} — pick a different name (remuda -s <name>) \
             or stop it first",
            path.display()
        )));
    }
    Ok(())
}

/// One-time migration (#746): seal credentials an older remuda left in
/// plaintext. The report goes to the daemon log. A failure only warns, since
/// reads still accept the plaintext and the next start retries.
fn encrypt_plaintext_credentials_at_startup() {
    match crate::cluster::encrypt_plaintext_credentials() {
        Ok(migrated) => {
            for credential in &migrated {
                eprintln!(
                    "remuda: {}",
                    crate::cluster::describe_migrated_credential(credential)
                );
            }
        }
        Err(error) => eprintln!(
            "remuda: warning: could not encrypt plaintext credentials at rest (will retry at next start): {error}"
        ),
    }
}

struct AntiEntropyTask {
    stop: std::sync::mpsc::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl AntiEntropyTask {
    fn start() -> std::io::Result<Self> {
        let interval = anti_entropy_interval();
        Self::start_with(
            interval,
            crate::cluster::replication::startup_sync,
            crate::cluster::replication::anti_entropy_sync,
        )
    }

    fn start_with(
        interval: Duration,
        initial_sync: impl FnOnce() + Send + 'static,
        periodic_sync: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (stop, stopped) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("remuda-cluster-anti-entropy".into())
            .spawn(move || {
                initial_sync();
                while matches!(
                    stopped.recv_timeout(interval),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    periodic_sync();
                }
            })?;
        Ok(Self {
            stop,
            thread: Mutex::new(Some(thread)),
        })
    }

    fn stop_and_join(&self) {
        let _ = self.stop.send(());
        if let Some(thread) = self
            .thread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = thread.join();
        }
    }

    #[cfg(test)]
    fn is_joined(&self) -> bool {
        self.thread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_none()
    }
}

impl Drop for AntiEntropyTask {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// Debug builds only: holds startup between bind and the slow listener startup,
/// so a test can act while the socket is already connectable (#660).
fn pause_startup_for_tests() {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("REMUDA_TEST_STARTUP_PAUSE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_millis(milliseconds));
    }
}

fn anti_entropy_interval() -> Duration {
    if let Some(milliseconds) = std::env::var("REMUDA_TEST_CLUSTER_SYNC_INTERVAL_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value >= 10)
    {
        return Duration::from_millis(milliseconds);
    }
    Duration::from_secs(60 + u64::from(std::process::id() % 11))
}

const LISTENER_HOST_LOCK_RETRY_INTERVAL: Duration = Duration::from_secs(30);

type BrowserServiceSlot = Arc<Mutex<Option<Arc<crate::net::browser::Service>>>>;

pub struct ListenerTask {
    daemon_path: PathBuf,
    status: Arc<Mutex<ListenerStatus>>,
    browser: BrowserServiceSlot,
    stop: std::sync::mpsc::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ListenerTask {
    pub fn start(daemon_path: &Path) -> Self {
        Self::start_with_retry_interval(daemon_path, LISTENER_HOST_LOCK_RETRY_INTERVAL)
    }

    fn start_with_retry_interval(daemon_path: &Path, retry_interval: Duration) -> Self {
        Self::start_with_retry_interval_and_detector(
            daemon_path,
            retry_interval,
            Arc::new(crate::net::advertise_addr::auto_advertise_addr),
        )
    }

    #[cfg(all(test, not(windows)))]
    fn start_with_detector(daemon_path: &Path, detector: AutoAddressDetector) -> Self {
        Self::start_with_retry_interval_and_detector(
            daemon_path,
            LISTENER_HOST_LOCK_RETRY_INTERVAL,
            detector,
        )
    }

    fn start_with_retry_interval_and_detector(
        daemon_path: &Path,
        retry_interval: Duration,
        detector: AutoAddressDetector,
    ) -> Self {
        let status = Arc::new(Mutex::new(ListenerStatus::Off));
        let browser = BrowserServiceSlot::default();
        let browser_for_thread = browser.clone();
        let (stop, stopped) = std::sync::mpsc::channel();
        let (ready, startup) = std::sync::mpsc::channel();
        let status_for_thread = Arc::clone(&status);
        let daemon_path = daemon_path.to_path_buf();
        let thread_path = daemon_path.clone();
        let ready_on_error = ready.clone();
        let thread = std::thread::Builder::new()
            .name("remuda-cluster-listener".into())
            .spawn(move || {
                let result = start_listener(
                    &thread_path,
                    &status_for_thread,
                    stopped,
                    retry_interval,
                    detector,
                    &ready,
                    &browser_for_thread,
                );
                if let Err(reason) = result {
                    set_listener_status(&status_for_thread, ListenerStatus::Failed(reason));
                    let _ = ready_on_error.send(());
                }
            });
        let thread = match thread {
            Ok(thread) => Some(thread),
            Err(error) => {
                set_listener_status(
                    &status,
                    ListenerStatus::Failed(format!("spawn cluster listener task: {error}")),
                );
                None
            }
        };
        let started = thread.is_some();
        let task = Self {
            daemon_path,
            status,
            browser,
            stop,
            thread: Mutex::new(thread),
        };
        if started {
            match startup.recv_timeout(Duration::from_secs(30)) {
                Ok(()) => {}
                Err(error) => set_listener_status(
                    &task.status,
                    ListenerStatus::Failed(format!("listener startup did not finish: {error}")),
                ),
            }
        }
        task
    }

    pub fn status(&self) -> ListenerStatus {
        listener_status(&self.status)
    }

    fn restart(&mut self) -> ListenerStatus {
        let daemon_path = self.daemon_path.clone();
        self.stop_and_join();
        set_listener_status(&self.status, ListenerStatus::Off);
        *self = Self::start(&daemon_path);
        self.status()
    }

    fn stop_and_join(&self) {
        let _ = self.stop.send(());
        if let Some(thread) = self
            .thread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = thread.join();
        }
    }
}

impl Drop for ListenerTask {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn auto_listener_addresses(
    detect: impl FnOnce() -> Result<std::net::SocketAddr, crate::net::advertise_addr::NoLanAddr>,
) -> Result<(std::net::SocketAddr, std::net::SocketAddr), crate::net::advertise_addr::NoLanAddr> {
    let advertise_addr = detect()?;
    Ok((advertise_addr, advertise_addr))
}

type AutoAddressDetector = Arc<
    dyn Fn() -> Result<std::net::SocketAddr, crate::net::advertise_addr::NoLanAddr> + Send + Sync,
>;

fn auto_listener_ip_changed(
    current: std::net::IpAddr,
    detect: impl FnOnce() -> Result<std::net::SocketAddr, crate::net::advertise_addr::NoLanAddr>,
) -> bool {
    match detect() {
        Ok(address) => address.ip() != current,
        Err(_) => false,
    }
}

fn resolve_listener_bind(
    bind: crate::cluster::listener_config::ListenerBind,
    detector: &AutoAddressDetector,
) -> Result<(std::net::SocketAddr, bool), String> {
    match bind {
        crate::cluster::listener_config::ListenerBind::Auto => {
            auto_listener_addresses(|| detector())
                .map(|(address, _)| (address, true))
                .map_err(|error| error.to_string())
        }
        crate::cluster::listener_config::ListenerBind::Explicit(address) => Ok((address, false)),
    }
}

struct DaemonListenerControl {
    task: Mutex<ListenerTask>,
    workspace_documents: Mutex<crate::net::browser_delivery::Delivery>,
}

impl DaemonListenerControl {
    fn new(task: ListenerTask) -> Self {
        Self {
            task: Mutex::new(task),
            workspace_documents: Mutex::default(),
        }
    }

    fn status(&self) -> ListenerStatus {
        self.task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .status()
    }

    fn browser_service(&self) -> Option<Arc<crate::net::browser::Service>> {
        self.task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .browser
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn reload(&self) -> ListenerStatus {
        self.task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .restart()
    }

    /// Stop it and release its host lock, for a reload handover.
    #[cfg(unix)]
    fn stop(&self) {
        self.task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .stop_and_join();
    }
}

/// Read the listener's current daemon-owned status word.
pub fn listener_status(status: &Arc<Mutex<ListenerStatus>>) -> ListenerStatus {
    status
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn set_listener_status(status: &Arc<Mutex<ListenerStatus>>, value: ListenerStatus) {
    *status.lock().unwrap_or_else(|error| error.into_inner()) = value;
}

fn wait_for_auto_listener_retry(
    status: &Arc<Mutex<ListenerStatus>>,
    stopped: &Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    ready: &std::sync::mpsc::Sender<()>,
    reason: String,
) -> bool {
    set_listener_status(status, ListenerStatus::WaitingForLan(reason));
    let _ = ready.send(());
    matches!(
        stopped
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .recv_timeout(crate::net::listener::OBSERVE_INTERVAL),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    )
}

fn serve_bound_listener(
    listener: crate::net::listener::Listener,
    host_lock: std::fs::File,
    auto: bool,
    status: &Arc<Mutex<ListenerStatus>>,
    stopped: &Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    ready: &std::sync::mpsc::Sender<()>,
    detector: &AutoAddressDetector,
) -> Result<bool, String> {
    let address = listener
        .local_addr()
        .map_err(|error| format!("read cluster listener address: {error}"))?;
    set_listener_status(
        status,
        ListenerStatus::On {
            addr: address,
            auto,
            advertise_addr: Some(address),
            listen_addrs: vec![address],
        },
    );
    // Expose the address first so a concurrent CLI refresh can detect rebinds.
    let publish_pending = std::sync::atomic::AtomicBool::new(false);
    if !address.ip().is_unspecified() {
        if let Err(error) = crate::cluster::endpoint::publish_bound(address) {
            eprintln!("remuda: could not publish cluster listener endpoint: {error}");
            publish_pending.store(true, Ordering::Release);
        }
    }
    let _ = ready.send(());

    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let serve_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        let watcher_flag = Arc::clone(&stop_flag);
        let watcher_done = Arc::clone(&serve_done);
        let watcher_stopped = Arc::clone(stopped);
        let watcher = std::thread::Builder::new()
            .name("remuda-cluster-listener-stop-watcher".into())
            .spawn_scoped(scope, move || loop {
                let result = watcher_stopped
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .recv_timeout(Duration::from_millis(25));
                match result {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        watcher_flag.store(true, Ordering::Release);
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        if watcher_done.load(Ordering::Acquire) =>
                    {
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            })
            .map_err(|error| format!("spawn cluster listener stop watcher: {error}"))?;
        let result = listener.serve_until_rechecking(&stop_flag, || {
            if auto && auto_listener_ip_changed(address.ip(), || detector()) {
                return true;
            }
            if publish_pending.load(Ordering::Acquire)
                && crate::cluster::endpoint::publish_bound(address).is_ok()
            {
                publish_pending.store(false, Ordering::Release);
            }
            false
        });
        serve_done.store(true, Ordering::Release);
        let _ = watcher.join();
        drop(host_lock);
        result.map_err(|error| format!("serve cluster listener: {error}"))
    })
}

fn start_listener(
    daemon_path: &Path,
    status: &Arc<Mutex<ListenerStatus>>,
    stopped: std::sync::mpsc::Receiver<()>,
    retry_interval: Duration,
    detector: AutoAddressDetector,
    ready: &std::sync::mpsc::Sender<()>,
    browser: &BrowserServiceSlot,
) -> Result<(), String> {
    let stopped = Arc::new(Mutex::new(stopped));
    let security = crate::net::listener::ListenerSecurityResources::new();
    loop {
        let config = match crate::cluster::listener_config::read() {
            Ok(Some(config)) if config.enabled => config,
            Ok(_) => {
                let _ = ready.send(());
                return Ok(());
            }
            Err(error) => return Err(format!("read listener config: {error}")),
        };
        let auto_bind = matches!(
            &config.bind,
            crate::cluster::listener_config::ListenerBind::Auto
        );
        let (address, auto) = match resolve_listener_bind(config.bind, &detector) {
            Ok(resolved) => resolved,
            Err(reason) if auto_bind => {
                if !wait_for_auto_listener_retry(status, &stopped, ready, reason) {
                    return Ok(());
                }
                continue;
            }
            Err(reason) => return Err(reason),
        };
        let allow_public = !auto && config.allow_public;
        crate::net::listener::validate_bind_address(address, allow_public)
            .map_err(|error| format!("validate cluster listener bind: {error}"))?;
        let host_lock = match crate::cluster::try_acquire_listener_host_lock() {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                set_listener_status(
                    status,
                    ListenerStatus::Failed("hosted by another daemon".into()),
                );
                let _ = ready.send(());
                let result = stopped
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .recv_timeout(retry_interval);
                match result {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                }
            }
            Err(error) => return Err(format!("lock cluster listener: {error}")),
        };
        let listener = crate::net::listener::bind_with_security(
            crate::net::listener::ListenerConfig {
                bind_addr: address,
                allow_unspecified: allow_public,
            },
            daemon_path,
            &security,
        )
        .map_err(|error| format!("bind cluster listener: {error}"))?;
        *browser.lock().unwrap_or_else(|error| error.into_inner()) = listener.browser_service();
        let result = serve_bound_listener(
            listener, host_lock, auto, status, &stopped, ready, &detector,
        );
        *browser.lock().unwrap_or_else(|error| error.into_inner()) = None;
        if result? {
            continue;
        }
        return Ok(());
    }
}

#[cfg(unix)]
mod accept;
mod hosted_attach;
#[cfg(unix)]
mod instance_id;
#[cfg(unix)]
mod publication;

#[cfg(all(test, unix))]
#[path = "daemon/staged_startup_tests.rs"]
mod staged_startup_tests;

/// Serialize stale-socket removal and bind for one daemon name. Unlinking the
/// lock would let contenders lock different inodes while a daemon owns it.
struct SocketLock {
    #[cfg(unix)]
    _file: std::fs::File,
    #[cfg(unix)]
    state_root: Option<PathBuf>,
}

#[cfg(unix)]
fn socket_lock_path(socket: &Path) -> PathBuf {
    let mut name = socket.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn check_split_lock_alias(alias: &Path, target: &Path) -> std::io::Result<()> {
    if std::fs::read_link(alias).as_deref().ok() != Some(target) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "separate daemon state requires a fresh daemon namespace or its original state directory",
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn prepare_split_lock_alias(root: &Path, alias: &Path, target: &Path) -> std::io::Result<()> {
    crate::session_host::hosted::Hosting::prepare_split_state(root)?;
    // Reserve one lock path even when legacy and split-state starts race.
    match std::os::unix::fs::symlink(target, alias) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_split_lock_alias(alias, target)
}

#[cfg(unix)]
fn open_socket_lock(path: &Path, split: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut options = std::fs::OpenOptions::new();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| {
            if cfg!(any(target_os = "macos", target_os = "linux"))
                && !split
                && error.raw_os_error() == Some(libc::ELOOP)
            {
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "daemon lock location requires its original state directory",
                )
            } else {
                error
            }
        })?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("daemon lock is not a regular file"));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(unix)]
const SOCKET_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
#[cfg(unix)]
const SOCKET_LOCK_NOTICE_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

impl SocketLock {
    fn acquire(socket: &Path, runtime: Option<&Path>) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;

            prepare_socket_path(socket, runtime).map_err(|error| {
                std::io::Error::new(
                    error.kind(),
                    format!("prepare socket path {}: {error}", socket.display()),
                )
            })?;
            let alias = socket_lock_path(socket);
            let hosting = crate::session_host::hosted::Hosting::for_socket(socket);
            #[cfg(target_os = "macos")]
            hosting.restore_relocated_storage()?;
            let state_root = hosting.split_state_root()?;
            let lock_path = state_root
                .as_ref()
                .map_or_else(|| alias.clone(), |root| root.join("daemon.lock"));
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Some(root) = state_root.as_ref() {
                prepare_split_lock_alias(root, &alias, &lock_path)?;
            }
            let file = open_socket_lock(&lock_path, state_root.is_some())?;
            let started = std::time::Instant::now();
            let deadline = started + SOCKET_LOCK_WAIT;
            let mut announced = false;
            loop {
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        socket_lock_timeout_message(&lock_path, socket_lock_holder(&lock_path)),
                    ));
                }
                let result =
                    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if result == 0 {
                    write_lock_pid(&file, std::process::id())?;
                    break;
                }
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::WouldBlock {
                    if ipc::connect(socket).is_ok() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::AddrInUse,
                            "Remuda daemon is already listening",
                        ));
                    }
                    let holder = socket_lock_holder(&lock_path);
                    let elapsed = started.elapsed();
                    if !announced && elapsed >= SOCKET_LOCK_NOTICE_AFTER {
                        eprintln!(
                            "remuda: waiting for the socket lock held by another remuda daemon (pid {})",
                            holder.map_or_else(|| "unknown".to_string(), |pid| pid.to_string())
                        );
                        announced = true;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                } else if error.kind() == std::io::ErrorKind::Interrupted {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                } else {
                    return Err(error);
                }
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Some(root) = state_root.as_ref() {
                hosting.pin_split_state(root)?;
            }
            #[cfg(target_os = "macos")]
            if let Err(error) = hosting.relocate_legacy_storage() {
                eprintln!("remuda daemon: host storage migration skipped: {error}");
            }
            Ok(Self {
                _file: file,
                state_root,
            })
        }
        #[cfg(windows)]
        {
            let _ = socket;
            let _ = runtime;
            Ok(Self {})
        }
    }

    /// The lock a replaced daemon handed over: already held, since a passed
    /// fd shares its `flock`. It now names this process.
    #[cfg(unix)]
    fn adopt(socket: &Path, lock: std::os::fd::OwnedFd) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::from(lock);
        let state_root =
            crate::session_host::hosted::Hosting::for_socket(socket).split_state_root()?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(root) = state_root.as_ref() {
            use std::os::unix::fs::MetadataExt;
            let target = root.join("daemon.lock");
            check_split_lock_alias(&socket_lock_path(socket), &target)?;
            let expected = std::fs::symlink_metadata(target)?;
            let held = file.metadata()?;
            if !expected.is_file() || (expected.dev(), expected.ino()) != (held.dev(), held.ino()) {
                return Err(std::io::Error::other(
                    "reload lock does not match the protected daemon lock",
                ));
            }
        }
        Self::name_this_process(file.as_raw_fd())?;
        #[cfg(target_os = "macos")]
        if let Err(error) =
            crate::session_host::hosted::Hosting::for_socket(socket).relocate_legacy_storage()
        {
            eprintln!("remuda daemon: host storage migration skipped: {error}");
        }
        Ok(Self {
            _file: file,
            state_root,
        })
    }

    /// Write this process's pid into the held lock file `fd`.
    #[cfg(unix)]
    fn name_this_process(fd: std::os::fd::RawFd) -> std::io::Result<()> {
        use std::os::fd::FromRawFd;
        // SAFETY: `fd` is the lock this daemon holds; ManuallyDrop keeps it open.
        let file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) });
        write_lock_pid(&file, std::process::id())
    }
}

/// Name `pid` in the lock file. Readers never see it empty or mixed: the
/// file is always `LOCK_PID_WIDTH` bytes, the pid padded with newlines, so
/// one write replaces the whole of it and its length never changes.
#[cfg(unix)]
fn write_lock_pid(file: &std::fs::File, pid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    let mut text = format!("{pid}\n").into_bytes();
    text.resize(LOCK_PID_WIDTH, b'\n');
    file.write_all_at(&text, 0)?;
    if file.metadata()?.len() != LOCK_PID_WIDTH as u64 {
        file.set_len(LOCK_PID_WIDTH as u64)?;
    }
    Ok(())
}

/// Room for any `u32` pid and its newline.
#[cfg(unix)]
const LOCK_PID_WIDTH: usize = 16;

#[cfg(unix)]
pub fn prepare_socket_path(socket: &Path, runtime: Option<&Path>) -> std::io::Result<()> {
    let socket = normalize_socket_path(socket)?;
    let parent = socket.parent().unwrap_or_else(|| Path::new("."));
    let Some(runtime) = runtime else {
        std::fs::create_dir_all(parent)?;
        return validate_socket_directory(parent, unsafe { libc::geteuid() }, false);
    };

    let runtime = normalize_socket_path(runtime)?;
    let managed = runtime.join("remuda");
    if parent == managed || parent.starts_with(&managed) {
        prepare_runtime_base(&runtime)?;
        prepare_managed_socket_directory(&managed)?;
        if parent != managed {
            // Nested -s paths live below our private runtime directory, but
            // their own mode remains user controlled.
            std::fs::create_dir_all(parent)?;
            validate_socket_directory(parent, unsafe { libc::geteuid() }, false)?;
        }
    } else {
        // Absolute and escaping -s paths are user-owned locations. Never
        // tighten them; inspect before the client creates the startup log.
        std::fs::create_dir_all(parent)?;
        validate_socket_directory(parent, unsafe { libc::geteuid() }, false)?;
    }
    Ok(())
}

#[cfg(unix)]
fn prepare_runtime_base(path: &Path) -> std::io::Result<()> {
    let path = normalize_socket_path(path)?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    create_private_directory_if_absent(&path)?;
    validate_socket_directory(&path, unsafe { libc::geteuid() }, false)
}

#[cfg(unix)]
fn prepare_managed_socket_directory(path: &Path) -> std::io::Result<()> {
    let path = normalize_socket_path(path)?;
    create_private_directory_if_absent(&path)?;
    validate_socket_directory(&path, unsafe { libc::geteuid() }, true)
}

/// Remove path spellings that can hide the directory actually opened by the
/// kernel. Parent traversal is rejected so validation cannot be bypassed by
/// comparing a path before resolving `..`.
#[cfg(unix)]
fn normalize_socket_path(path: &Path) -> std::io::Result<PathBuf> {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("socket path {} contains '..'; refusing", path.display()),
                ));
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    Ok(normalized)
}

#[cfg(unix)]
fn create_private_directory_if_absent(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(path) {
        Ok(()) => {
            // Umask can only remove permissions. Make the owner mode exact
            // before any contents are created; the new leaf is not traversable
            // by other users during this brief adjustment.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn validate_socket_directory(
    path: &Path,
    expected_uid: libc::uid_t,
    tighten: bool,
) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let path = normalize_socket_path(path)?;

    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("socket directory {} is a symlink; refusing", path.display()),
        ));
    }

    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    let directory = options.open(&path)?;
    let metadata = directory.metadata()?;
    if !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("socket parent {} is not a directory", path.display()),
        ));
    }
    if metadata.uid() != expected_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "socket directory {} is owned by uid {}, expected {}; choose a private REMUDA_RUNTIME_DIR",
                path.display(),
                metadata.uid(),
                expected_uid
            ),
        ));
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "socket directory {} is group- or world-writable (mode {mode:04o}); remove those write permissions before starting remuda",
                path.display()
            ),
        ));
    }
    if tighten && mode != 0o700 {
        // Tighten through the opened directory handle; this also removes any
        // special permission bits and avoids following a replacement symlink.
        directory
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .map_err(|error| {
                std::io::Error::new(
                    error.kind(),
                    format!("tighten socket directory {}: {error}", path.display()),
                )
            })?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn prepare_socket_path(_socket: &Path, _runtime: Option<&Path>) -> std::io::Result<()> {
    Ok(())
}

/// Give a daemon about to be spawned a console of its own, with no window.
/// Left on the caller's console it is ended when that window is closed, and
/// every session with it. A console it keeps, so its children open no windows.
#[cfg(windows)]
pub fn own_console(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
}

#[cfg(unix)]
fn socket_lock_holder(lock_path: &Path) -> Option<u32> {
    std::fs::read_to_string(lock_path).ok()?.trim().parse().ok()
}

#[cfg(unix)]
fn socket_lock_timeout_message(lock_path: &Path, holder: Option<u32>) -> String {
    match holder {
        Some(pid) => format!(
            "timed out waiting for the socket lock held by remuda daemon pid {pid}; \
             if it is stopped, run `kill -CONT {pid}` to resume it; if it is stuck, \
             verify it is this daemon, run `kill {pid}`, then retry"
        ),
        None => format!(
            "timed out waiting for the socket lock (holder pid unavailable; inspect {})",
            lock_path.display()
        ),
    }
}

/// The socket node this daemon actually bound. Cleanup is conditional so a
/// replacement endpoint installed at the same pathname belongs to its creator.
struct SocketOwnership {
    #[cfg(unix)]
    owner: crate::staged_socket::owner::Owner,
    #[cfg(windows)]
    path: PathBuf,
}

impl SocketOwnership {
    fn capture(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                owner: crate::staged_socket::owner::Owner::capture(path)?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                path: path.to_path_buf(),
            })
        }
    }

    fn cleanup(&self) {
        #[cfg(windows)]
        let _ = &self.path;
        #[cfg(unix)]
        if let Err(error) = self.owner.terminate() {
            eprintln!("remuda daemon: could not remove socket: {error}");
        }
    }

    #[cfg(unix)]
    fn from_owner(owner: crate::staged_socket::owner::Owner) -> Self {
        Self { owner }
    }

    #[cfg(unix)]
    fn refresh(&self) -> std::io::Result<()> {
        self.owner.refresh()
    }

    #[cfg(unix)]
    fn owns_path(&self) -> bool {
        self.owner.owns_path()
    }
}

impl Drop for SocketOwnership {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// A fixed period, not configurable yet. Fires every period whether or not
/// anything is registered — an unconditional wakeup rate paid by every
/// daemon, not just a latency ceiling for schedules; see steps/031.
const TICK_PERIOD: std::time::Duration = std::time::Duration::from_secs(1);

/// The one path every reap site (the ticker, `Request::List`, `ls()`) must
/// go through: `Registry::reap()` hands its answer to whoever calls first, so
/// notifying anywhere else would race it and silently drop the event.
pub(crate) fn reap_and_notify(registry: &Registry, image: &Image) -> Vec<String> {
    let dead = registry.reap_with_exit_info();
    for (name, id, instance_id, reason, exit_info) in &dead {
        notify_exited(image, name, id, instance_id, reason, exit_info.as_ref());
    }
    // A host-backed session's child exits inside its host (#713): stop the
    // host and retire its entry as a close would, then announce it the same way.
    let hosted = registry.reap_hosted_with_exit_info();
    for (name, id, instance_id, reason, exit_info) in &hosted {
        #[cfg(unix)]
        image.session_hosts().retire_closed(name, instance_id);
        notify_exited(image, name, id, instance_id, reason, exit_info.as_ref());
    }
    let mut dead = dead;
    dead.extend(hosted);
    dead.into_iter().map(|(name, _, _, _, _)| name).collect()
}

fn close(registry: &Registry, image: &Image, name: &str) -> Option<AgentResult<()>> {
    let Some(session) = registry.get(name) else {
        return close_hosted(registry, image, name, None);
    };
    let closed = registry.close(name)?;
    if let Ok(true) = closed {
        // If the reaper removed it first, close returns false and the reaper
        // owns the single notification using the marker's `closed` reason.
        notify_exited(
            image,
            name,
            session.id(),
            session.instance_id(),
            "closed",
            session.exit_info().as_ref(),
        );
    }
    Some(closed.map(drop))
}

#[cfg(target_os = "macos")]
fn force_close_hosted(
    registry: &Registry,
    image: &Image,
    name: &str,
    instance: &str,
) -> Result<(), String> {
    image.session_hosts().force_close(name, instance)?;
    if let Some(handle) = registry.remove_hosted_instance(name, instance) {
        let identity = handle.identity();
        notify_exited(image, name, &identity.id, instance, "closed", None);
    }
    Ok(())
}

/// A host-backed session (#713): close its child, then stop the host and
/// retire its inventory entry in the background.
fn close_hosted(
    registry: &Registry,
    image: &Image,
    name: &str,
    instance_id: Option<&str>,
) -> Option<AgentResult<()>> {
    let handle = registry.hosted(name)?;
    let closed = match instance_id {
        Some(instance_id) => registry.close_instance(name, instance_id)?,
        None => registry.close(name)?,
    };
    if let Ok(true) = closed {
        let identity = handle.identity();
        #[cfg(unix)]
        image
            .session_hosts()
            .retire_closed(name, &identity.instance);
        notify_exited(
            image,
            name,
            &identity.id,
            &identity.instance,
            "closed",
            None,
        );
    }
    Some(closed.map(drop))
}

/// `close` stops tracking a session itself, so the reaper never sees it die:
/// whichever of the two removes the entry fires the one `session_exited`.
fn notify_exited(
    image: &Image,
    name: &str,
    id: &str,
    instance_id: &str,
    reason: &str,
    exit_info: Option<&remuda_core::agent::ExitInfo>,
) {
    image.wait_session_output_monitor(id);
    let mut fields = vec![format!("reason={}", crate::mcp::lua_string(reason))];
    if let Some(exit_info) = exit_info {
        if let Some(exit_code) = exit_info.exit_code {
            fields.push(format!("exit_code={exit_code}"));
        }
        if reason != "closed" {
            if let Some(signal) = exit_info.signal {
                fields.push(format!("signal={signal}"));
            }
            if let Some(signal_name) = &exit_info.signal_name {
                fields.push(format!(
                    "signal_name={}",
                    crate::mcp::lua_string(signal_name)
                ));
            }
        }
    }
    fields.push(format!(
        "instance_id={}",
        crate::mcp::lua_string(instance_id)
    ));
    let details = format!("{{{}}}", fields.join(", "));
    let _ = image.submit(
        &format!(
            "remuda.emit('session_exited', {}, {})",
            crate::mcp::lua_string(name),
            details,
        ),
        None,
    );
}

/// Wake the image once a period to run due schedules in separate bounded jobs, and
/// reap dead sessions, firing `session_exited` for each. Its own thread, so a
/// wedged schedule stalls only the tick, never the listener loop.
fn spawn_ticker(image: Image, counters: Arc<crate::tick::Counters>, registry: Arc<Registry>) {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let for_submit = Arc::clone(&clock);
    std::thread::spawn(move || {
        let ticker = crate::tick::Ticker::new(
            move || {
                let now = for_submit.now().as_secs_f64();
                if !keep_exited() {
                    reap_and_notify(&registry, &image);
                }
                image.submit_due_schedules(now)
            },
            clock,
            TICK_PERIOD,
            counters,
        );
        ticker.run_forever();
    });
}

/// The daemon is the one place that sees every round trip, including a
/// same-process loopback a script's own Eval makes back to itself.
fn record_request(counters: &crate::tick::Counters, request: &Request) {
    match request {
        Request::List => counters.counter("request_list").record_hit(),
        Request::Eval { .. } => counters.counter("request_eval").record_hit(),
        Request::CaptureStyled { .. } => counters.counter("request_capture_styled").record_hit(),
        Request::Sync { .. } => counters.counter("request_sync").record_hit(),
        _ => {}
    }
}

#[cfg(unix)]
fn serve_unix(
    mut listener: Listener,
    socket: (&Path, Option<&Path>),
    mut signals: std::os::unix::net::UnixStream,
    registry: Arc<Registry>,
    image: Image,
    counters: Arc<crate::tick::Counters>,
    lifecycle: (
        Arc<SocketOwnership>,
        Arc<AntiEntropyTask>,
        Arc<DaemonListenerControl>,
    ),
) -> ! {
    use std::io::Read as _;
    use std::os::fd::AsRawFd;

    let (socket_owner, anti_entropy, listener_task) = lifecycle;
    let detached = unsafe { libc::getsid(0) == libc::getpid() };
    let mut signal_bytes = [0u8; 1];
    let gate = accept_gate();
    'poll_loop: loop {
        let mut watched = poll_set(unix_listener_fd(&listener), signals.as_raw_fd(), gate);
        let ready = unsafe { libc::poll(watched.as_mut_ptr(), watched.len() as _, -1) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                eprintln!("remuda daemon: poll failed: {error}");
            }
            continue;
        }

        if watched[1].revents & libc::POLLIN != 0 {
            match signals.read(&mut signal_bytes) {
                Ok(0) => continue,
                Ok(count) => {
                    for byte in &signal_bytes[..count] {
                        let signal = libc::c_int::from(*byte);
                        if signal == libc::SIGUSR1 {
                            rebind_after_sigusr1(&mut listener, socket.0, socket.1, &socket_owner);
                            continue 'poll_loop;
                        }
                        let name = match signal {
                            libc::SIGTERM => "SIGTERM",
                            libc::SIGINT => "SIGINT",
                            _ if detached => {
                                let _ = writeln!(
                                    std::io::stderr(),
                                    "remuda daemon: SIGHUP ignored — use `remuda stop` to stop it"
                                );
                                continue;
                            }
                            _ => "SIGHUP",
                        };
                        let _ = writeln!(std::io::stderr(), "remuda daemon: {name}, shutting down");
                        #[cfg(unix)]
                        finish_closed_hosts(&image);
                        reap_processes_before_exit(&image);
                        anti_entropy.stop_and_join();
                        socket_owner.cleanup();
                        std::process::exit(0);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    eprintln!("remuda daemon: signal socket read failed: {error}");
                    continue;
                }
            }
        }

        if watched[0].revents & libc::POLLIN != 0 {
            match listener.accept() {
                Ok(stream) => {
                    let accepted = std::time::SystemTime::now();
                    if let Err(error) = stream.set_nonblocking(false) {
                        eprintln!("remuda daemon: could not restore blocking client mode: {error}");
                        continue;
                    }
                    let registry = Arc::clone(&registry);
                    let image = image.clone();
                    let counters = Arc::clone(&counters);
                    let socket_owner = Arc::clone(&socket_owner);
                    let anti_entropy = Arc::clone(&anti_entropy);
                    let listener_task = Arc::clone(&listener_task);
                    let answering = accept::Answering::begin();
                    std::thread::spawn(move || {
                        let _ = handle(
                            stream,
                            &registry,
                            &image,
                            &counters,
                            socket_owner,
                            anti_entropy,
                            listener_task,
                            accepted,
                        );
                        drop(answering);
                    });
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted
                            | std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::ConnectionAborted
                    ) => {}
                Err(error) => eprintln!("remuda daemon: accept failed: {error}"),
            }
        }
    }
}

#[cfg(unix)]
fn prepare_unix_listener(mut listener: Listener, path: &Path) -> std::io::Result<Listener> {
    use std::os::unix::fs::PermissionsExt;

    listener.do_not_reclaim_name_on_drop();
    listener.set_nonblocking(ListenerNonblockingMode::Accept)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// A reload candidate's endpoint: the handed listener, and the socket node
/// the replaced daemon published, which this daemon now owns.
#[cfg(unix)]
fn adopt_listener(
    path: &Path,
    fd: std::os::fd::OwnedFd,
) -> std::io::Result<(Listener, Arc<SocketOwnership>, String)> {
    let listener = Listener::UdSocket(interprocess::os::unix::uds_local_socket::Listener::from(fd));
    listener.set_nonblocking(ListenerNonblockingMode::Accept)?;
    let owner = Arc::new(SocketOwnership::capture(path)?);
    Ok((listener, owner, "handed over by reload".into()))
}

/// The accept loop's fds: the listener (left out while paused for a reload,
/// so clients wait queued), the signal pair and the pause control's wake.
#[cfg(unix)]
fn poll_set(
    listener: std::os::fd::RawFd,
    signals: std::os::fd::RawFd,
    gate: Option<&accept::AcceptGate>,
) -> [libc::pollfd; 3] {
    let listening = gate.is_none_or(|gate| gate.turn(listener));
    let watch = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    [
        watch(if listening { listener } else { -1 }),
        watch(signals),
        watch(gate.map_or(-1, accept::AcceptGate::wake_fd)),
    ]
}

/// The accept loop's pause control, for a reload; `None` if it could not be
/// made, and then a reload is refused.
#[cfg(unix)]
fn accept_gate() -> Option<&'static accept::AcceptGate> {
    static GATE: std::sync::OnceLock<Option<accept::AcceptGate>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| accept::AcceptGate::new().ok()).as_ref()
}

#[cfg(unix)]
fn unix_listener_fd(listener: &Listener) -> std::os::fd::RawFd {
    use std::os::fd::AsRawFd;
    match listener {
        interprocess::local_socket::Listener::UdSocket(listener) => listener.inner().as_raw_fd(),
    }
}

#[cfg(unix)]
fn rebind_after_sigusr1(
    listener: &mut Listener,
    path: &Path,
    runtime: Option<&Path>,
    socket_owner: &SocketOwnership,
) {
    if socket_owner.owns_path() {
        return;
    }
    if let Err(error) = prepare_socket_path(path, runtime) {
        eprintln!(
            "remuda daemon: could not validate socket directory {} before rebind: {error}",
            path.display()
        );
        return;
    }
    match ipc::listen(path) {
        Ok(replacement) => match prepare_unix_listener(replacement, path) {
            // Any refresh failure drops the rebound listener (the owner has
            // removed its node, or named it as residue); the old one stays.
            Ok(replacement) => match socket_owner.refresh() {
                Ok(()) => *listener = replacement,
                Err(error) => eprintln!(
                    "remuda daemon: rebound socket dropped, previous listener kept: {error}"
                ),
            },
            Err(error) => eprintln!("remuda daemon: could not prepare rebound socket: {error}"),
        },
        Err(error) => eprintln!("remuda daemon: could not rebind socket: {error}"),
    }
}

/// The handler writes signal numbers to a socketpair polled with the listener.
/// Catching signals preserves default dispositions in pty children.
#[cfg(unix)]
fn catch_signals() -> std::io::Result<std::os::unix::net::UnixStream> {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn on_signal(signal: libc::c_int) {
        let byte = signal as u8;
        // SAFETY: write(2) is async-signal-safe; the fd outlives the process.
        unsafe {
            libc::write(
                WRITE_FD.load(Ordering::Relaxed),
                (&raw const byte).cast(),
                1,
            )
        };
    }
    let (reader, writer) = std::os::unix::net::UnixStream::pair()?;
    WRITE_FD.store(writer.as_raw_fd(), Ordering::Relaxed);
    std::mem::forget(writer);
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGUSR1] {
        // SAFETY: installs a handler that only calls write(2).
        unsafe {
            libc::signal(
                signal,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            )
        };
    }
    Ok(reader)
}

/// `Request::Reload`. A check starts a candidate, reports and stops it. A
/// reload hands this daemon's endpoint to the candidate; `true` means it
/// took over, and this daemon exits once the answer is sent.
fn reload(
    image: &Image,
    registry: &Registry,
    listener_task: &DaemonListenerControl,
    binary: &str,
    check: bool,
) -> (Response, bool) {
    #[cfg(unix)]
    {
        let hosted: Vec<String> = registry
            .hosted_handles()
            .iter()
            .map(|handle| handle.identity().name.clone())
            .collect();
        let legacy: Vec<String> = registry
            .list()
            .into_iter()
            .filter(|session| session.alive && !hosted.contains(&session.name))
            .map(|session| session.name)
            .collect();
        let Some(socket) = DAEMON_SOCKET.get() else {
            return (
                Response::error("reload: this daemon does not know its socket"),
                false,
            );
        };
        let deadlines = crate::reload::Deadlines::default();
        let busy = mods_busy(image);
        let mut candidate = match crate::reload::start(
            socket,
            Path::new(binary),
            image.session_hosts(),
            &legacy,
            deadlines,
        ) {
            Ok(candidate) => candidate,
            Err(error) => {
                return (
                    Response::error(format!("reload check failed: {error}")),
                    false,
                )
            }
        };
        candidate.block(busy);
        if check || !candidate.report().blockers.is_empty() {
            let report = candidate.abort();
            return (Response::Value(report.lines().join("\n")), false);
        }
        let mut lines = candidate.report().lines();
        match cut_over(image, listener_task, candidate, deadlines.serving) {
            Ok(build) => {
                lines[0] = format!("reloaded: {build} now serves this socket");
                eprintln!("remuda daemon: reloaded into {build}; this daemon exits");
                (Response::Value(lines.join("\n")), true)
            }
            Err(error) => (
                Response::error(format!(
                    "reload failed and was rolled back; this daemon still serves: {error}"
                )),
                false,
            ),
        }
    }
    #[cfg(windows)]
    {
        let _ = (image, registry, listener_task, binary, check);
        (
            Response::error("reload is not supported on Windows yet: sessions there have no host"),
            false,
        )
    }
}

/// Why mods say a reload must wait: each mod's `daemon_reload_ready`.
/// A Lua image that cannot answer in time blocks too, saying so.
#[cfg(unix)]
fn mods_busy(image: &Image) -> Vec<String> {
    const ASK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
    let asked = image.submit(
        "return remuda._daemon_reload_check()",
        Some("@remuda/reload-check"),
    );
    match asked.map(|answer| answer.recv_timeout(ASK_DEADLINE)) {
        Ok(Ok(Ok(lines))) => lines.lines().map(str::to_string).collect(),
        // No image, so no mod to ask.
        Ok(Ok(Err(error))) if error.starts_with("image failed to start") => Vec::new(),
        Ok(Ok(Err(error))) => vec![format!("mods: the busy check failed: {error}")],
        Ok(Err(_)) => vec![format!(
            "mods: the Lua image did not answer the busy check within {} s",
            ASK_DEADLINE.as_secs()
        )],
        Err(error) => vec![format!("mods: {error}")],
    }
}

/// How long a reload waits for admitted host work before the handover.
/// Work left then is resolved by the next daemon, as after a stop.
#[cfg(unix)]
const RELOAD_DRAIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Drain, stop the cluster listener, pause accepting, then hand over. On
/// any failure this daemon takes everything back and keeps serving.
#[cfg(unix)]
fn cut_over(
    image: &Image,
    listener_task: &DaemonListenerControl,
    candidate: crate::reload::Candidate,
    serving: std::time::Duration,
) -> Result<String, String> {
    let (Some(gate), Some(&lock)) = (accept_gate(), SOCKET_LOCK_FD.get()) else {
        candidate.abort();
        return Err("this daemon cannot pause accepting".into());
    };
    let build = candidate.report().candidate.clone();
    let hosting = image.session_hosts();
    let drained = hosting.drain(RELOAD_DRAIN_DEADLINE);
    if drained.left > 0 {
        eprintln!(
            "remuda daemon: reload: {} host-backed act(s) still running; the next daemon resolves them",
            drained.left
        );
    }
    listener_task.stop();
    let listener = match gate.pause(std::time::Duration::from_secs(5)) {
        Ok(listener) => listener,
        Err(error) => {
            candidate.abort();
            roll_back(image, listener_task, gate, lock);
            return Err(error.to_string());
        }
    };
    candidate
        .take(listener, lock, serving)
        .inspect_err(|_| roll_back(image, listener_task, gate, lock))?;
    Ok(build)
}

/// Make this daemon the VFS index writer; a failure is logged, not fatal.
fn claim_vfs() {
    if let Err(error) = crate::cluster::vfs::claim_writer() {
        eprintln!("remuda daemon: vfs: could not claim the index: {error}");
    }
}

/// Take back what a failed handover gave away: the hosts (a newer epoch
/// fences the candidate), host work, the lock's pid, accepting, the cluster
/// listener.
#[cfg(unix)]
fn roll_back(
    image: &Image,
    listener_task: &DaemonListenerControl,
    gate: &accept::AcceptGate,
    lock: std::os::fd::RawFd,
) {
    let hosting = image.session_hosts();
    match hosting.reclaim() {
        Ok(announced) => {
            for (name, answer) in announced {
                use crate::session_host::Announced;
                if !matches!(answer, Announced::Fenced | Announced::Unfenced) {
                    eprintln!("remuda daemon: reload rollback: host {name}: {answer:?}");
                }
            }
        }
        Err(error) => eprintln!("remuda daemon: reload rollback: reclaim failed: {error}"),
    }
    hosting.reopen();
    claim_vfs();
    if let Err(error) = SocketLock::name_this_process(lock) {
        eprintln!("remuda daemon: reload rollback: socket lock: {error}");
    }
    gate.resume();
    let _ = listener_task.reload();
}

/// Longest act (30 s plus its pauses) a clean shutdown waits for.
#[cfg(unix)]
const HOST_DRAIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(35);

/// How long `stop` waits for host-backed sessions it closes to stop.
#[cfg(unix)]
const HOST_CLOSE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// `stop` ends host-backed sessions as it ends in-process ones, unless the
/// caller keeps them; `reload` is the way to carry them to a new daemon.
#[cfg(unix)]
fn close_session_hosts(image: &Image) -> Result<(), String> {
    match image.session_hosts().close_all(HOST_CLOSE_DEADLINE) {
        Ok(left) if left.is_empty() => Ok(()),
        Ok(left) => Err(format!("unresolved session hosts: {}", left.join(", "))),
        Err(error) => Err(format!("could not verify session host inventory: {error}")),
    }
}

/// How long a signal shutdown waits for hosts of sessions already closed.
#[cfg(unix)]
const HOST_RETIRE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// A signal ends the daemon, not its host-backed sessions. But a session a
/// `close` already ended still has its host waiting for the daemon's Stop;
/// let that teardown finish, or the host outlives the close (#713).
#[cfg(unix)]
fn finish_closed_hosts(image: &Image) {
    let left = image.session_hosts().finish_retiring(HOST_RETIRE_DEADLINE);
    if left > 0 {
        eprintln!("remuda daemon: exiting with {left} closed host(s) still stopping; the next daemon finishes them");
    }
}

/// Refuse new host-backed work and let admitted work finish (#758). Hosts are
/// never stopped; what is still running at the deadline stays recoverable.
#[cfg(unix)]
fn drain_session_hosts(image: &Image) {
    let drained = image.session_hosts().drain(HOST_DRAIN_DEADLINE);
    if drained.left > 0 {
        eprintln!(
            "remuda daemon: exiting with {} host-backed act(s) still running; the next daemon recovers them",
            drained.left
        );
    }
}

/// Best-effort group-wide reap before a clean `Request::Shutdown` exits —
/// covers a grandchild PDEATHSIG alone can't reach (see child_guard.rs).
/// Only THIS death mode runs any code at all; SIGTERM/SIGKILL run none.
fn reap_processes_before_exit(image: &Image) {
    reap_before_exit(image, false);
}

/// The same teardown, `reloaded` after a reload handed the socket over.
/// Host-backed sessions are never touched: they belong to the new daemon.
fn reap_before_exit(image: &Image, reloaded: bool) {
    image.finish_pending_replies(reloaded);
    let _ = image.eval(
        "for _, id in ipairs(remuda.processes()) do remuda._process_killpg(id) end",
        Some("@remuda/shutdown-reap"),
    );
    image.stop_modules_bounded();
}

fn capture_styled(
    stream: &Stream,
    registry: &Registry,
    name: &str,
    scrollback: usize,
) -> std::io::Result<()> {
    match registry.screen_snapshot_version_at(name, scrollback) {
        None => reply(stream, &Response::error(format!("no such session: {name}"))),
        Some(Err(e)) => reply(stream, &Response::error(e)),
        Some(Ok(versioned)) => {
            // Runs on the wire, not cells — see steps/022 for the 44x+
            // measured on a real screen. Cells, counters and cursor all come
            // from one parser snapshot, so new output cannot skew the anchor.
            let rows = versioned
                .snapshot
                .cells
                .iter()
                .map(|row| collapse_runs(row))
                .collect();
            reply(
                stream,
                &Response::StyledScreen {
                    rows,
                    instance_id: versioned.instance_id,
                    output_version: versioned.output_version,
                    wrapped: versioned.snapshot.wrapped,
                    scrollback_len: versioned.snapshot.scrollback_len,
                    scrollback_total: versioned.snapshot.scrollback_total,
                    cursor: versioned.snapshot.cursor,
                },
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(
    stream: Stream,
    registry: &Registry,
    image: &Image,
    counters: &crate::tick::Counters,
    socket_owner: Arc<SocketOwnership>,
    anti_entropy: Arc<AntiEntropyTask>,
    listener_task: Arc<DaemonListenerControl>,
    accepted: std::time::SystemTime,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let Some(request) = read_request(&stream, &mut reader)? else {
        return Ok(());
    };

    record_request(counters, &request);
    handle_request(
        stream,
        reader,
        registry,
        image,
        socket_owner,
        anti_entropy,
        listener_task,
        request,
        accepted,
    )
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn handle_request(
    stream: Stream,
    reader: BufReader<Stream>,
    registry: &Registry,
    image: &Image,
    socket_owner: Arc<SocketOwnership>,
    anti_entropy: Arc<AntiEntropyTask>,
    listener_task: Arc<DaemonListenerControl>,
    request: Request,
    accepted: std::time::SystemTime,
) -> std::io::Result<()> {
    match request {
        Request::NodeStatus => {
            #[cfg(unix)]
            let hosts = Arc::clone(image.session_hosts());
            #[cfg(unix)]
            let host_storage = move || hosts.temporary_storage();
            #[cfg(not(unix))]
            let host_storage = || (None, None);
            reply(
                &stream,
                &Response::NodeStatus(crate::node_status::metrics(host_storage)),
            )
        }
        Request::ForceClose { confirm: false, .. } => reply(
            &stream,
            &Response::error("force close requires confirmation"),
        ),
        Request::ForceClose {
            name,
            instance_id,
            confirm: true,
        } => {
            #[cfg(target_os = "macos")]
            let result = force_close_hosted(registry, image, &name, &instance_id);
            #[cfg(not(target_os = "macos"))]
            let result = {
                let _ = (name, instance_id);
                Err("force close is available on macOS only")
            };
            reply(
                &stream,
                &result.map_or_else(Response::error, |()| Response::Ok),
            )
        }
        Request::HostStoragePaths => {
            #[cfg(unix)]
            let (inventory, sockets, inventory_error) = {
                let hosts = image.session_hosts();
                let (inventory, error) = match hosts.inventory_path() {
                    Ok(path) => (Some(path.display().to_string()), None),
                    Err(error) => (None, Some(error.to_string())),
                };
                (
                    inventory,
                    Some(hosts.socket_root().display().to_string()),
                    error,
                )
            };
            #[cfg(not(unix))]
            let (inventory, sockets, inventory_error) = (None, None, None);
            reply(
                &stream,
                &Response::HostStoragePaths {
                    inventory,
                    sockets,
                    inventory_error,
                },
            )
        }
        Request::List => {
            // A session's child runs before `new` registers it, and a
            // host-backed one (#713) only once its host published, so a
            // listing from inside a session still starting would miss it.
            // Resolving the caller lets in-flight starts finish first.
            #[cfg(not(windows))]
            if ACTIVE_NEW_REQUESTS.load(Ordering::SeqCst) != 0 {
                let _ = caller_context(&stream, registry, accepted);
            }
            if !keep_exited() {
                reap_and_notify(registry, image);
            }
            reply(&stream, &Response::Sessions(registry.list()))
        }

        Request::RenderedSessionList { width } => {
            if !(1..=512).contains(&width) {
                return reply(&stream, &Response::error("invalid session view width"));
            }
            let sessions = registry.list();
            if sessions.len() > 256 {
                return reply(&stream, &Response::error("too many sessions"));
            }
            match image.render_session_view(sessions, width) {
                Ok(json) => match serde_json::from_str(&json) {
                    Ok(view) => reply(&stream, &Response::RenderedSessionList(view)),
                    Err(_) => reply(&stream, &Response::error("invalid session view")),
                },
                Err(error) => reply(&stream, &Response::error(error)),
            }
        }
        Request::Version => reply(&stream, &Response::Value(crate::dist::BUILD_VERSION.into())),
        Request::RemoteInputSupport => reply(&stream, &Response::Ok),
        Request::SocketPublication => reply(&stream, &Response::Value(socket_publication())),
        Request::SessionHostBuilds => reply(
            &stream,
            &Response::SessionHostBuilds(registry.hosted_builds()),
        ),
        Request::SessionHostReservations => {
            #[cfg(unix)]
            let response = match image.session_hosts().reserved_names() {
                Ok(names) => Response::Value(serde_json::to_string(&names)?),
                Err(error) => Response::error(error.to_string()),
            };
            #[cfg(windows)]
            let response = Response::Value("[]".into());
            reply(&stream, &response)
        }
        Request::Reload { binary, check } => {
            let Ok(_lifecycle) = LIFECYCLE_CHANGE.try_lock() else {
                let reason = if SHUTTING_DOWN.load(Ordering::SeqCst) {
                    "daemon shutdown is in progress"
                } else {
                    "another reload is already in progress"
                };
                return reply(&stream, &Response::error(reason));
            };
            let (response, replaced) = reload(image, registry, &listener_task, &binary, check);
            reply(&stream, &response)?;
            if replaced {
                // Requests accepted before the pause still get their answers.
                #[cfg(unix)]
                {
                    let left = accept::Answering::wait_for_others(1, RELOAD_DRAIN_DEADLINE);
                    if left > 0 {
                        eprintln!(
                            "remuda daemon: reload: {left} request(s) still waiting; they are told to ask the new daemon"
                        );
                    }
                }
                // What a clean stop ends: deferred replies still waiting, the
                // processes Lua started, and the modules (stop hooks run).
                reap_before_exit(image, true);
                // The candidate owns the socket now: never unlink it here.
                anti_entropy.stop_and_join();
                std::process::exit(0);
            }
            Ok(())
        }

        Request::ClusterRegistrySync { .. }
        | Request::ClusterRegistryUpdate { .. }
        | Request::ClusterOperatorGrant { .. }
        | Request::ClusterVfsIndexSync { .. }
        | Request::ClusterVfsChanges { .. }
        | Request::ClusterVfsIndexUpdate { .. }
        | Request::ClusterVfsBlobStat { .. }
        | Request::ClusterVfsBlobGet { .. }
        | Request::ClusterVfsTake { .. }
        | Request::ClusterLeave => refuse_cluster_registry(&stream),

        Request::ClusterListener(ListenerOp::Status) => reply(
            &stream,
            &Response::ClusterListenerStatus(listener_task.status()),
        ),
        Request::ClusterListener(ListenerOp::Reload) => reply(
            &stream,
            &Response::ClusterListenerStatus(listener_task.reload()),
        ),

        request @ Request::Shutdown { .. } => {
            handle_shutdown(stream, registry, image, socket_owner, anti_entropy, request)
        }

        Request::New {
            name,
            command,
            size,
            cwd,
            env,
        } => handle_new(
            stream,
            registry,
            image,
            NewSessionRequest {
                name,
                command,
                size,
                cwd,
                env,
                return_instance_id: false,
                remote_input_disabled: false,
            },
        ),

        Request::NewWithInstance {
            name,
            command,
            size,
            cwd,
            env,
            remote_input_disabled,
        } => handle_new(
            stream,
            registry,
            image,
            NewSessionRequest {
                name,
                command,
                size,
                cwd,
                env,
                return_instance_id: true,
                remote_input_disabled,
            },
        ),

        Request::SendLine { name, text } => {
            respond(&stream, &name, registry.send_line(&name, &text), |()| {
                Response::Ok
            })
        }

        Request::ClearInput { name, key } => respond(
            &stream,
            &name,
            registry.clear_input(&name, &key),
            |cleared| Response::ClearInput { cleared },
        ),

        Request::InputLine {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
        } => input_line(
            &stream,
            registry,
            &name,
            remuda_core::input::InputBatch {
                instance_id: &instance_id,
                client_id: match remuda_core::input::validate_batch(&client_id, seq, &bytes) {
                    Ok(id) => id,
                    Err(error) => return reply(&stream, &Response::error(error)),
                },
                seq,
                bytes: &bytes,
            },
        ),

        Request::Input {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
        } => input(
            &stream,
            registry,
            &name,
            &instance_id,
            &client_id,
            seq,
            &bytes,
        ),

        Request::RemoteInputLine {
            name,
            instance_id,
            client_id,
            seq,
            bytes,
        } => remote_input(
            &stream,
            registry,
            Request::RemoteInput {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
                line: true,
            },
        ),

        request @ Request::RemoteInput { .. } => remote_input(&stream, registry, request),

        Request::SetRemoteInputOptOut {
            name,
            instance_id,
            opted_out,
        } => match registry.set_remote_input_opt_out_result(&name, &instance_id, opted_out) {
            None => reply(
                &stream,
                &Response::error(format!("no such session: {name}")),
            ),
            Some(Ok(())) => reply(&stream, &Response::Ok),
            Some(Err(remuda_core::session_operations::Error::PolicyIndeterminate)) => {
                reply(&stream, &Response::Uncertain)
            }
            Some(Err(error)) => reply(
                &stream,
                &Response::error(format!("remote input policy update failed: {error}")),
            ),
        },

        Request::SetSessionTeam {
            name,
            instance_id,
            team,
        } => match registry.set_session_team(&name, &instance_id, team) {
            None => reply(
                &stream,
                &Response::error(format!("no such session: {name}")),
            ),
            Some(Ok(())) => reply(&stream, &Response::Ok),
            Some(Err(reason)) => reply(&stream, &Response::error(reason)),
        },

        Request::Send { name, bytes } => {
            respond(&stream, &name, registry.send(&name, &bytes), |()| {
                Response::Ok
            })
        }

        Request::Feed { name, steps } => {
            respond(&stream, &name, registry.feed(&name, &steps), |()| {
                Response::Ok
            })
        }

        Request::ResizeSession {
            name,
            instance_id,
            size,
        } => respond(
            &stream,
            &name,
            registry.resize_instance(&name, &instance_id, size),
            |resized| {
                if resized {
                    Response::Ok
                } else {
                    Response::WrongInstance
                }
            },
        ),

        Request::RefreshSession { name, instance_id } => respond(
            &stream,
            &name,
            registry.refresh_instance(&name, &instance_id),
            |refreshed| {
                if refreshed {
                    Response::Ok
                } else {
                    Response::WrongInstance
                }
            },
        ),

        Request::Resize { name, size } => {
            respond(&stream, &name, registry.resize(&name, size), |()| {
                Response::Ok
            })
        }

        Request::Capture { name } => respond(
            &stream,
            &name,
            registry.screen_text(&name),
            Response::Screen,
        ),

        Request::CaptureStyled { name, scrollback } => {
            capture_styled(&stream, registry, &name, scrollback)
        }

        Request::ReadSessionFile {
            name,
            instance_id,
            uri,
            offset,
            revision,
        } => {
            let response = match registry.launch_workdir(&name, &instance_id) {
                Some(root) => crate::net::browser::read_session_file_chunk(
                    &name,
                    &root,
                    &uri,
                    offset,
                    revision.as_deref(),
                ),
                None => Response::error("session file access denied"),
            };
            reply(&stream, &response)
        }
        Request::WorkspacePeerDocument { peer, operation } => {
            let timeout = if matches!(
                operation,
                remuda_core::protocol::WorkspaceDocumentOp::Poll { .. }
            ) {
                std::time::Duration::from_millis(750)
            } else {
                std::time::Duration::from_secs(2)
            };
            let remote = match operation {
                remuda_core::protocol::WorkspaceDocumentOp::ReadSessionChunk {
                    name,
                    instance_id,
                    uri,
                    offset,
                    revision,
                } => Request::ReadSessionFile {
                    name,
                    instance_id,
                    uri,
                    offset,
                    revision,
                },
                operation => Request::WorkspaceDocument(operation),
            };
            let result = crate::node_status::request_peer(&peer, &remote, timeout)
                .unwrap_or_else(|error| Response::error(error.to_string()));
            reply(&stream, &result)
        }
        Request::WorkspaceDocument(operation) => {
            use remuda_core::protocol::WorkspaceDocumentOp;
            if matches!(&operation,
                WorkspaceDocumentOp::Poll { instance } | WorkspaceDocumentOp::Finish { instance, .. }
                    if instance.starts_with(OPERATOR_SUBSCRIBER_PREFIX)
            ) {
                return reply(
                    &stream,
                    &workspace_document_reply(crate::net::browser::Reply::Denied),
                );
            }
            reply(&stream, &workspace_document(&listener_task, operation))
        }
        Request::WorkspaceOperatorDocument {
            operator_key,
            operation,
        } => reply(
            &stream,
            &workspace_operator_document(&listener_task, &operator_key, operation),
        ),
        Request::BrowserPublishDocument { id, uri } => {
            let caller = caller_context(&stream, registry, accepted);
            let response = publish_browser_document(&listener_task, registry, caller, id, uri);
            reply(&stream, &response)
        }

        Request::Sync {
            name,
            instance_id,
            since,
            timeout_ms,
        } => handle_sync(&stream, registry, &name, instance_id, since, timeout_ms),

        Request::MouseState { name } => mouse_state(&stream, registry, &name, None),
        Request::InstanceMouseState { name, instance_id } => {
            mouse_state(&stream, registry, &name, Some(&instance_id))
        }

        Request::Attach { name } => attach(stream, reader, registry, &name, false),
        Request::AttachTracked { name } => attach(stream, reader, registry, &name, true),
        Request::AttachStatus { name, generation } => {
            attach_status(&stream, registry, &name, generation)
        }

        Request::Close {
            name,
            instance_id,
            confirm,
        } => handle_close(&stream, registry, image, &name, instance_id, confirm),

        Request::ListDir { path: dir } => reply(&stream, &list_dir(&dir)),
        Request::Mkdir { path: dir } => reply(&stream, &mkdir(&dir)),
        Request::RemoveDirAll { path: dir } => reply(&stream, &remove_dir_all(&dir)),

        Request::LocalButlerMail { source, envelope } => {
            let response = crate::cluster_lua::receive_butler_mail(image, &source, &envelope);
            reply(&stream, &response)
        }
        Request::ClusterButlerMail { .. } => reply(
            &stream,
            &Response::error("Butler mail requires the authenticated cluster listener"),
        ),
        Request::Eval { code, name } => {
            let caller = caller_context(&stream, registry, accepted);
            handle_eval(stream, reader, image, &code, name.as_deref(), caller)
        }

        Request::Vfs { args, input_base64 } => reply(
            &stream,
            &crate::vfs_cli::serve_request(&args, input_base64.as_deref()),
        ),

        Request::Db { args } => reply(&stream, &crate::db_cli::serve_request(&args)),

        Request::SecretAnswer { .. } => reply(
            &stream,
            &Response::error("secret answer has no outstanding prompt"),
        ),

        Request::LineAnswer { .. } => reply(
            &stream,
            &Response::error("line answer has no outstanding prompt"),
        ),
    }
}

fn handle_close(
    stream: &Stream,
    registry: &Registry,
    image: &Image,
    name: &str,
    instance_id: Option<String>,
    confirm: Option<bool>,
) -> std::io::Result<()> {
    let result = match (instance_id, confirm) {
        (None, None) => close(registry, image, name),
        (Some(instance_id), Some(true)) => close_instance(registry, image, name, &instance_id),
        _ => Some(Err(remuda_core::agent::AgentError::Io(
            "confirmed close requires an instance id and confirmation".into(),
        ))),
    };
    respond(stream, name, result, |()| Response::Ok)
}

fn close_instance(
    registry: &Registry,
    image: &Image,
    name: &str,
    instance_id: &str,
) -> Option<AgentResult<()>> {
    let Some(session) = registry.get(name) else {
        return close_hosted(registry, image, name, Some(instance_id));
    };
    let closed = registry.close_instance(name, instance_id)?;
    if let Ok(true) = closed {
        // Closing the process can leave its PTY output monitor draining the
        // final bytes. Keep the output-before-exit ordering, but don't make
        // the close RPC wait for that monitor (notably, ConPTY can take
        // longer to report EOF after Ctrl+\\ detach).
        let image = image.clone();
        let name = name.to_owned();
        let id = session.id().to_owned();
        let instance_id = session.instance_id().to_owned();
        let exit_info = session.exit_info();
        std::thread::spawn(move || {
            notify_exited(
                &image,
                &name,
                &id,
                &instance_id,
                "closed",
                exit_info.as_ref(),
            );
        });
    }
    Some(closed.map(drop))
}

fn handle_eval(
    stream: Stream,
    reader: BufReader<Stream>,
    image: &Image,
    code: &str,
    name: Option<&str>,
    caller: crate::image::CallerContext,
) -> std::io::Result<()> {
    match image.eval_request(code, name, caller) {
        Ok(value) => match image.pending_replies().pending_id(&value) {
            Some(id) => deferred_reply(stream, reader, image, id),
            None if value.len() > crate::reply_limit::MAX_REPLY_BYTES => reply(
                &stream,
                &Response::error(format!(
                    "synchronous reply exceeds the {} MiB output limit ({} bytes)",
                    crate::reply_limit::MAX_REPLY_BYTES / (1024 * 1024),
                    value.len()
                )),
            ),
            None => reply(&stream, &Response::Value(value)),
        },
        // Lua's own message, which already carries the line and a traceback —
        // the same treatment `remuda run` gives a script file.
        Err(error) => {
            if name == Some("=remuda mod command") {
                eprintln!(
                    "remuda daemon: mod command failed: {}",
                    escaped_mod_command_error(&error)
                );
            }
            reply(&stream, &Response::error(error))
        }
    }
}

const MAX_LOGGED_MOD_COMMAND_ERROR: usize = 4096;

fn escaped_mod_command_error(error: &str) -> String {
    let mut escaped = format!("{error:?}");
    if escaped.len() > MAX_LOGGED_MOD_COMMAND_ERROR {
        let mut end = MAX_LOGGED_MOD_COMMAND_ERROR - 3;
        while !escaped.is_char_boundary(end) {
            end -= 1;
        }
        escaped.truncate(end);
        escaped.push_str("...");
    }
    escaped
}

fn publish_browser_document(
    listener: &DaemonListenerControl,
    registry: &Registry,
    caller: crate::image::CallerContext,
    id: String,
    uri: String,
) -> Response {
    let (crate::image::CallerKind::Session, Some(session), Some(instance_id)) =
        (caller.kind, caller.session, caller.instance_id)
    else {
        return Response::error("Browser publication requires a live session caller");
    };
    if registry
        .validate_live_instance(&session, &instance_id)
        .is_err()
    {
        return Response::error("Browser publication requires a live session caller");
    }
    if uri.starts_with("file://") {
        let Some(root) = registry.launch_workdir(&session, &instance_id) else {
            return Response::error("session file access denied");
        };
        if let Err(error) = crate::net::browser::check_workdir_file(&session, &root, &uri) {
            return Response::error(error);
        }
    }
    if !crate::net::browser::valid_id(&id) {
        return Response::error("invalid document request ID");
    }
    if !matches!(
        crate::terminal_link::Target::parse(&uri),
        Some(crate::terminal_link::Target::File(_) | crate::terminal_link::Target::Drive(_))
    ) {
        return Response::error("invalid document URI");
    }
    // A configured legacy route owns its publication end to end. Mixing
    // routes between status polls could display the same intent twice.
    if let Some(service) = listener.browser_service() {
        return match service.publish_from_session(id, uri, session, instance_id) {
            Ok((origin, outcome)) => Response::BrowserDocumentPublished { origin, outcome },
            Err(reason) => Response::error(reason),
        };
    }
    let origin = remuda_core::protocol::BrowserDocumentOrigin {
        node: crate::cluster::nodes()
            .ok()
            .flatten()
            .map_or_else(|| "local".into(), |(node, _)| node.node_fp),
        session: session.clone(),
        instance_id: instance_id.clone(),
    };
    let request = crate::net::browser::DocumentRequest {
        id: id.clone(),
        uri: uri.clone(),
        origin: Some(origin.clone()),
    };
    let outcome = listener
        .workspace_documents
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .publish_workspace(request, std::time::Instant::now());
    Response::BrowserDocumentPublished { origin, outcome }
}

const OPERATOR_SUBSCRIBER_PREFIX: &str = "operator-";

fn operator_subscriber_id(key: &[u8; 32], window: &str) -> Option<String> {
    use std::fmt::Write as _;

    if !crate::net::browser::valid_id(window) {
        return None;
    }
    let mut instance = OPERATOR_SUBSCRIBER_PREFIX.to_owned();
    for byte in key {
        write!(instance, "{byte:02x}").expect("formatting into a String cannot fail");
    }
    instance.push('-');
    instance.push_str(window);
    crate::net::browser::valid_id(&instance).then_some(instance)
}

fn workspace_operator_document(
    listener: &DaemonListenerControl,
    operator_key: &[u8; 32],
    mut operation: remuda_core::protocol::WorkspaceDocumentOp,
) -> Response {
    use crate::net::browser::{self, Operation, Reply};
    use remuda_core::protocol::WorkspaceDocumentOp;

    match operation {
        WorkspaceDocumentOp::Poll { ref mut instance }
        | WorkspaceDocumentOp::Finish {
            ref mut instance, ..
        } => {
            let Some(principal) = operator_subscriber_id(operator_key, instance) else {
                return workspace_document_reply(Reply::Invalid);
            };
            *instance = principal;
            workspace_document(listener, operation)
        }
        WorkspaceDocumentOp::ReadChunk {
            uri,
            offset,
            revision,
        } => workspace_document_reply(browser::paired_drive(Operation::ReadChunk {
            uri,
            offset,
            revision,
        })),
        _ => workspace_document_reply(Reply::Denied),
    }
}

fn workspace_document(
    listener: &DaemonListenerControl,
    operation: remuda_core::protocol::WorkspaceDocumentOp,
) -> Response {
    use crate::net::browser::{valid_id, Reply};
    use remuda_core::protocol::WorkspaceDocumentOp;

    let answer = match operation {
        WorkspaceDocumentOp::Peers => {
            let peers = crate::cluster::nodes().ok().flatten().map_or_else(
                Vec::new,
                |(local, registry)| {
                    registry
                        .authorized_nodes
                        .into_iter()
                        .filter(|peer| {
                            peer.node_fp != local.node_fp
                                && peer.endpoint.is_some()
                                && peer.state == crate::cluster::registry::NodeState::Admitted
                        })
                        .take(16)
                        .map(|peer| peer.node_fp)
                        .collect()
                },
            );
            Reply::WorkspacePeers(peers)
        }
        WorkspaceDocumentOp::List { directory, after } => {
            match crate::net::browser::list_local_drive(directory.as_deref(), after.as_deref()) {
                Ok(listing) => Reply::Directory(listing),
                Err(_) => Reply::ReadFailed,
            }
        }
        WorkspaceDocumentOp::ReadChunk {
            uri,
            offset,
            revision,
        } => crate::net::browser::workspace_document_read(&uri, offset, revision.as_deref()),
        WorkspaceDocumentOp::Poll { instance } if valid_id(&instance) => {
            let mut delivery = listener
                .workspace_documents
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match delivery.poll(&instance, std::time::Instant::now()) {
                Ok(event) => Reply::Event(event),
                Err(outcome) => Reply::Outcome(outcome),
            }
        }
        WorkspaceDocumentOp::Finish {
            instance,
            request,
            outcome,
        } if valid_id(&instance) => {
            let mut delivery = listener
                .workspace_documents
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if delivery.finish(&instance, &request, outcome, std::time::Instant::now()) {
                Reply::Accepted
            } else {
                Reply::Denied
            }
        }
        _ => Reply::Invalid,
    };
    workspace_document_reply(answer)
}

fn workspace_document_reply(answer: crate::net::browser::Reply) -> Response {
    serde_json::to_string(&answer)
        .map_or_else(|error| Response::error(error.to_string()), Response::Value)
}

fn caller_context(
    stream: &Stream,
    registry: &Registry,
    accepted: std::time::SystemTime,
) -> crate::image::CallerContext {
    // Windows: a session's job decides first. It still holds a process whose
    // parent has exited, which the parent walk below cannot see. A session
    // child's own PID stays sound there: the daemon holds that process open.
    #[cfg(windows)]
    {
        let Some((pid, held)) = process_ancestry::current_peer(stream, accepted) else {
            return crate::image::CallerContext::default();
        };
        let origin = process_ancestry::resolve_job_first(
            || registry.session_attribution_owning(pid, Some(held.raw_handle())),
            || {
                process_ancestry::resolve_caller_opened(
                    pid,
                    &held,
                    &registry.live_processes_with_identity(),
                )
            },
        );
        caller_context_from_origin(origin, registry)
    }
    #[cfg(not(windows))]
    {
        let _ = accepted;
        let resolve = || {
            let candidates = registry.live_processes_with_identity();
            caller_context_from_ancestry(
                process_ancestry::peer_pid(stream),
                &candidates,
                std::process::id(),
                process_ancestry::parent_pid,
                registry,
            )
        };
        let caller = resolve();
        // A session's child runs before `new` registers it; a host-backed one
        // (#713) waits for its host to publish first. A caller that early is
        // in no session yet, so let in-flight starts finish and look again.
        if !matches!(caller.kind, crate::image::CallerKind::Session) && wait_for_starting_sessions()
        {
            return resolve();
        }
        caller
    }
}

#[cfg(not(windows))]
fn caller_context_from_ancestry<F>(
    peer_pid: std::io::Result<Option<u32>>,
    candidates: &[remuda_core::registry::LiveSessionProcess],
    daemon_pid: u32,
    parent: F,
    registry: &Registry,
) -> crate::image::CallerContext
where
    F: FnMut(u32) -> std::io::Result<Option<u32>>,
{
    let origin = match peer_pid {
        Ok(Some(pid)) if pid > 1 => {
            process_ancestry::resolve_caller_with(pid, candidates, daemon_pid, parent)
        }
        Ok(Some(_)) | Ok(None) | Err(_) => process_ancestry::CallerOrigin::Unknown,
    };
    caller_context_from_origin(origin, registry)
}

fn caller_context_from_origin(
    origin: process_ancestry::CallerOrigin,
    _registry: &Registry,
) -> crate::image::CallerContext {
    match origin {
        process_ancestry::CallerOrigin::Session(attribution) => crate::image::CallerContext {
            kind: crate::image::CallerKind::Session,
            session: Some(attribution.name),
            instance_id: Some(attribution.instance_id),
        },
        process_ancestry::CallerOrigin::Outside => crate::image::CallerContext {
            kind: crate::image::CallerKind::Outside,
            session: None,
            instance_id: None,
        },
        process_ancestry::CallerOrigin::Unknown => crate::image::CallerContext::default(),
    }
}

#[cfg(test)]
mod caller_context_tests {
    use super::*;
    use remuda_core::agent::{AgentProcess, Cursor, Result as AgentResult};
    use remuda_core::Size;

    struct ProcessAgent {
        pid: u32,
        owns: bool,
    }
    impl AgentProcess for ProcessAgent {
        fn write(&mut self, _: &[u8]) -> AgentResult<()> {
            Ok(())
        }
        fn screen_text(&mut self) -> AgentResult<String> {
            Ok(String::new())
        }
        fn cursor(&mut self) -> AgentResult<remuda_core::agent::Cursor> {
            Ok(Cursor {
                row: 0,
                col: 0,
                visible: true,
            })
        }
        fn is_alive(&mut self) -> bool {
            true
        }
        fn terminate(&mut self) -> AgentResult<()> {
            Ok(())
        }
        fn size(&self) -> Size {
            Size::default()
        }
        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }
        fn owns_process(&self, _: u32, _: Option<usize>) -> std::io::Result<bool> {
            Ok(self.owns)
        }
    }

    fn register(registry: &Registry, pid: u32) -> Arc<Session> {
        registry
            .register(Session::new(
                "work",
                Box::new(ProcessAgent { pid, owns: false }),
                Arc::new(SystemClock::new()),
            ))
            .expect("register session")
    }

    #[test]
    #[cfg(not(windows))]
    fn replacement_between_registry_capture_and_daemon_context_keeps_launch_a() {
        let registry = Registry::new();
        let launch_a = register(&registry, 30);
        let candidates = registry.live_processes_with_identity();
        assert_eq!(
            candidates[0].attribution.instance_id,
            launch_a.instance_id()
        );

        // A same-name launch replaces A after Registry captured its candidate.
        drop(registry.remove("work").expect("remove A"));
        let launch_b = register(&registry, 31);
        assert_ne!(launch_a.instance_id(), launch_b.instance_id());

        let parent = |pid| match pid {
            40 => Ok(Some(30)),
            _ => unreachable!("unexpected ancestry query for {pid}"),
        };
        let context =
            caller_context_from_ancestry(Ok(Some(40)), &candidates, 99, parent, &registry);
        assert!(matches!(context.kind, crate::image::CallerKind::Session));
        assert_eq!(context.session.as_deref(), Some("work"));
        assert_eq!(context.instance_id.as_deref(), Some(launch_a.instance_id()));
        assert_ne!(context.instance_id.as_deref(), Some(launch_b.instance_id()));
    }

    #[test]
    fn windows_ownership_capture_keeps_launch_a_after_same_name_replacement() {
        let registry = Registry::new();
        let launch_a = registry
            .register(Session::new(
                "work",
                Box::new(ProcessAgent {
                    pid: 30,
                    owns: true,
                }),
                Arc::new(SystemClock::new()),
            ))
            .expect("register launch A");
        let captured = registry
            .session_attribution_owning(40, Some(7))
            .unwrap()
            .unwrap();
        assert_eq!(captured.instance_id, launch_a.instance_id());

        drop(registry.remove("work").expect("remove launch A"));
        let launch_b = register(&registry, 31);
        let origin = process_ancestry::resolve_job_first(
            || Ok(Some(captured)),
            || process_ancestry::CallerOrigin::Outside,
        );
        let context = caller_context_from_origin(origin, &registry);
        assert_eq!(context.session.as_deref(), Some("work"));
        assert_eq!(context.instance_id.as_deref(), Some(launch_a.instance_id()));
        assert_ne!(context.instance_id.as_deref(), Some(launch_b.instance_id()));
    }
}

#[allow(clippy::too_many_lines)]
fn deferred_reply(
    stream: Stream,
    reader: BufReader<Stream>,
    image: &Image,
    id: u64,
) -> std::io::Result<()> {
    let reader = std::cell::RefCell::new(reader);
    #[cfg(unix)]
    if let Err(error) = stream.set_nonblocking(true) {
        image.pending_replies().abandon(id);
        return Err(error);
    }
    let pending = image.pending_replies();
    let result = pending.wait(
        id,
        || {
            #[cfg(unix)]
            {
                let mut extra = [0u8; 1];
                match reader.borrow_mut().read(&mut extra) {
                    Ok(0) => true,
                    Ok(_) => false,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => false,
                    Err(_) => true,
                }
            }
            #[cfg(windows)]
            {
                crate::ipc::peer_disconnected(reader.borrow().get_ref()).unwrap_or(true)
            }
        },
        |prompt, timeout| {
            let caller = prompt
                .caller_session
                .as_deref()
                .map(|session| {
                    let name: String = sanitize_secret_prompt_text(session)
                        .chars()
                        .map(|character| {
                            if matches!(character, '[' | ']') {
                                '?'
                            } else {
                                character
                            }
                        })
                        .take(64)
                        .collect();
                    format!("session {name}")
                })
                .unwrap_or_else(|| "outside".to_string());
            let caller_label: String = sanitize_secret_prompt_text(&prompt.label)
                .chars()
                .take(256)
                .collect();
            let label = format!("remuda[{caller}] {caller_label}");
            reply(
                &stream,
                &Response::PromptSecret {
                    id: prompt.id,
                    label,
                    timeout_ms: timeout.as_millis().min(u64::MAX as u128) as u64,
                },
            )
            .map_err(|error| error.to_string())?;
            #[cfg(unix)]
            let answer = read_secret_answer_for(&mut *reader.borrow_mut(), prompt.id, timeout);
            #[cfg(windows)]
            let answer =
                read_secret_answer_pipe(&mut *reader.borrow_mut(), &stream, prompt.id, timeout);
            answer
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::TimedOut {
                        "cancelled".to_string()
                    } else {
                        error.to_string()
                    }
                })
                .and_then(|(secret, refusal)| match refusal {
                    Some(refusal) => Err(refusal.error_code().to_string()),
                    None => Ok(secret),
                })
        },
        |prompt, timeout| {
            let caller = prompt
                .caller_session
                .as_deref()
                .map(|session| {
                    let name: String = sanitize_secret_prompt_text(session)
                        .chars()
                        .map(|character| {
                            if matches!(character, '[' | ']') {
                                '?'
                            } else {
                                character
                            }
                        })
                        .take(64)
                        .collect();
                    format!("session {name}")
                })
                .unwrap_or_else(|| "outside".to_string());
            let caller_label: String = sanitize_secret_prompt_text(&prompt.label)
                .chars()
                .take(256)
                .collect();
            let label = format!("remuda[{caller}] {caller_label}");
            let default = prompt.default.as_deref().map(|default| {
                let mut safe = sanitize_secret_prompt_text(default);
                if safe.len() > remuda_core::protocol::LINE_ANSWER_MAX_BYTES {
                    let mut end = remuda_core::protocol::LINE_ANSWER_MAX_BYTES;
                    while !safe.is_char_boundary(end) {
                        end -= 1;
                    }
                    safe.truncate(end);
                }
                safe
            });
            reply(
                &stream,
                &Response::PromptLine {
                    id: prompt.id,
                    label,
                    preface: prompt.preface.clone(),
                    default,
                    timeout_ms: timeout.as_millis().min(u64::MAX as u128) as u64,
                },
            )
            .map_err(|error| error.to_string())?;
            #[cfg(unix)]
            let answer = read_line_answer_for(&mut *reader.borrow_mut(), prompt.id, timeout);
            #[cfg(windows)]
            let answer =
                read_line_answer_pipe(&mut *reader.borrow_mut(), &stream, prompt.id, timeout);
            answer
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::TimedOut {
                        "cancelled".to_string()
                    } else {
                        error.to_string()
                    }
                })
                .and_then(|(line, refusal)| match refusal {
                    Some(refusal) => Err(refusal.error_code().to_string()),
                    None => Ok(line),
                })
        },
    );
    #[cfg(unix)]
    let _ = stream.set_nonblocking(false);
    match result {
        Ok(result) => {
            let response = match result.completion {
                Ok(crate::pending::Completion::Result(result)) => Some(Response::CommandResult {
                    exit_code: result.exit_code,
                    stdout_base64: crate::cluster::encoding::encode_base64(&result.stdout),
                    stderr_base64: crate::cluster::encoding::encode_base64(&result.stderr),
                }),
                Ok(crate::pending::Completion::Failure(error)) => Some(Response::error(error)),
                Err(error) if error == "client disconnected" => None,
                Err(error) => Some(Response::error(error)),
            };
            let sent = response.map_or(Ok(()), |response| reply(&stream, &response));
            if let Some(ack) = result.shutdown_ack {
                let _ = ack.send(());
            }
            sent
        }
        Err(error) => reply(&stream, &Response::error(error)),
    }
}

#[cfg(windows)]
fn read_secret_answer_pipe(
    reader: &mut BufReader<Stream>,
    stream: &Stream,
    expected_id: u32,
    timeout: Duration,
) -> std::io::Result<(
    Option<remuda_core::protocol::SecretBytes>,
    Option<remuda_core::protocol::SecretAnswerRefusal>,
)> {
    let buffered = zeroize::Zeroizing::new(reader.buffer().to_vec());
    reader.consume(buffered.len());
    let worker_stream = Arc::new(stream.try_clone()?);
    let stop_stream = Arc::clone(&worker_stream);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        if worker_stop.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut input = std::io::Cursor::new(buffered.as_slice()).chain(&*worker_stream);
        let _ = send.send(read_secret_answer_for(&mut input, expected_id, timeout));
    });
    match receive.recv_timeout(timeout) {
        Ok(answer) => {
            worker
                .join()
                .map_err(|_| std::io::Error::other("secret answer reader panicked"))?;
            answer
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            crate::ipc::stop_reader(&stop_stream, &stop, || worker.is_finished());
            let _ = worker.join();
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "secret prompt timed out",
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
            Err(std::io::Error::other(
                "secret answer reader stopped unexpectedly",
            ))
        }
    }
}

fn read_secret_answer_for(
    reader: &mut impl Read,
    expected_id: u32,
    timeout: Duration,
) -> std::io::Result<(
    Option<remuda_core::protocol::SecretBytes>,
    Option<remuda_core::protocol::SecretAnswerRefusal>,
)> {
    read_secret_answer_until(reader, expected_id, std::time::Instant::now() + timeout)
}

fn read_secret_answer_until(
    reader: &mut impl Read,
    expected_id: u32,
    deadline: std::time::Instant,
) -> std::io::Result<(
    Option<remuda_core::protocol::SecretBytes>,
    Option<remuda_core::protocol::SecretAnswerRefusal>,
)> {
    use std::io::ErrorKind;
    let mut frame = zeroize::Zeroizing::new(Vec::with_capacity(
        remuda_core::protocol::SECRET_ANSWER_MAX_FRAME_BYTES + 1,
    ));
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "secret prompt timed out",
            ));
        }
        let mut byte = [0u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "client disconnected",
                ))
            }
            Ok(_) => {
                frame.push(byte[0]);
                if frame.len() > remuda_core::protocol::SECRET_ANSWER_MAX_FRAME_BYTES {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidData,
                        "secret answer frame is oversized",
                    ));
                }
                if byte[0] == b'\n' {
                    let request: Request = serde_json::from_slice(&frame).map_err(|_| {
                        std::io::Error::new(ErrorKind::InvalidData, "invalid secret answer")
                    })?;
                    return match request {
                        Request::SecretAnswer {
                            id,
                            secret,
                            refusal,
                        } if id == expected_id => {
                            if secret.is_some() && refusal.is_some() {
                                Err(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "invalid secret answer",
                                ))
                            } else {
                                Ok((secret, refusal))
                            }
                        }
                        Request::SecretAnswer { .. } => Err(std::io::Error::new(
                            ErrorKind::InvalidData,
                            "secret answer id mismatch",
                        )),
                        _ => Err(std::io::Error::new(
                            ErrorKind::InvalidData,
                            "expected a secret answer",
                        )),
                    };
                }
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(windows)]
fn read_line_answer_pipe(
    reader: &mut BufReader<Stream>,
    stream: &Stream,
    expected_id: u32,
    timeout: Duration,
) -> std::io::Result<(
    Option<String>,
    Option<remuda_core::protocol::SecretAnswerRefusal>,
)> {
    let buffered = reader.buffer().to_vec();
    reader.consume(buffered.len());
    let worker_stream = Arc::new(stream.try_clone()?);
    let stop_stream = Arc::clone(&worker_stream);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        if worker_stop.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut input = std::io::Cursor::new(buffered).chain(&*worker_stream);
        let _ = send.send(read_line_answer_for(&mut input, expected_id, timeout));
    });
    match receive.recv_timeout(timeout) {
        Ok(answer) => {
            worker
                .join()
                .map_err(|_| std::io::Error::other("line answer reader panicked"))?;
            answer
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            crate::ipc::stop_reader(&stop_stream, &stop, || worker.is_finished());
            let _ = worker.join();
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "line prompt timed out",
            ))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
            Err(std::io::Error::other(
                "line answer reader stopped unexpectedly",
            ))
        }
    }
}

fn read_line_answer_for(
    reader: &mut impl Read,
    expected_id: u32,
    timeout: Duration,
) -> std::io::Result<(
    Option<String>,
    Option<remuda_core::protocol::SecretAnswerRefusal>,
)> {
    read_line_answer_until(reader, expected_id, std::time::Instant::now() + timeout)
}

fn read_line_answer_until(
    reader: &mut impl Read,
    expected_id: u32,
    deadline: std::time::Instant,
) -> std::io::Result<(
    Option<String>,
    Option<remuda_core::protocol::SecretAnswerRefusal>,
)> {
    use std::io::ErrorKind;
    let mut frame = Vec::with_capacity(remuda_core::protocol::LINE_ANSWER_MAX_FRAME_BYTES + 1);
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "line prompt timed out",
            ));
        }
        let mut byte = [0u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "client disconnected",
                ))
            }
            Ok(_) => {
                frame.push(byte[0]);
                if frame.len() > remuda_core::protocol::LINE_ANSWER_MAX_FRAME_BYTES {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidData,
                        "line answer frame is oversized",
                    ));
                }
                if byte[0] == b'\n' {
                    let request: Request = serde_json::from_slice(&frame).map_err(|_| {
                        std::io::Error::new(ErrorKind::InvalidData, "invalid line answer")
                    })?;
                    return match request {
                        Request::LineAnswer { id, line, refusal } if id == expected_id => {
                            if line.is_some() && refusal.is_some() {
                                Err(std::io::Error::new(
                                    ErrorKind::InvalidData,
                                    "invalid line answer",
                                ))
                            } else {
                                let line = line.map(|line| sanitize_secret_prompt_text(&line));
                                if line.as_ref().is_some_and(|line| {
                                    line.len() > remuda_core::protocol::LINE_ANSWER_MAX_BYTES
                                }) {
                                    Ok((
                                        None,
                                        Some(remuda_core::protocol::SecretAnswerRefusal::TooLong),
                                    ))
                                } else {
                                    Ok((line, refusal))
                                }
                            }
                        }
                        Request::LineAnswer { .. } => Err(std::io::Error::new(
                            ErrorKind::InvalidData,
                            "line answer id mismatch",
                        )),
                        _ => Err(std::io::Error::new(
                            ErrorKind::InvalidData,
                            "expected a line answer",
                        )),
                    };
                }
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

fn handle_sync(
    stream: &Stream,
    registry: &Registry,
    name: &str,
    expected_instance: Option<String>,
    since: u64,
    timeout_ms: u64,
) -> std::io::Result<()> {
    let Some(session) = registry.get(name) else {
        return match registry.hosted(name) {
            Some(handle) => sync_hosted(
                stream,
                registry,
                &handle,
                expected_instance,
                since,
                timeout_ms,
            ),
            None => reply(stream, &Response::error(format!("no such session: {name}"))),
        };
    };
    if expected_instance
        .as_deref()
        .is_some_and(|expected| expected != session.instance_id())
    {
        return reply(stream, &Response::WrongInstance);
    }
    let _permit = match acquire_sync_permit() {
        Ok(permit) => permit,
        Err(response) => return reply(stream, &response),
    };
    let result = remuda_core::sync::wait(&session, since, timeout_ms);
    if let Some(expected) = expected_instance.as_deref() {
        if registry
            .get(name)
            .is_none_or(|current| current.instance_id() != expected)
        {
            return reply(stream, &Response::WrongInstance);
        }
    }
    let versioned = match result {
        Ok(snapshot) => snapshot,
        Err(error) => return reply(stream, &Response::error(error)),
    };
    let rows = versioned
        .snapshot
        .cells
        .iter()
        .map(|row| collapse_runs(row))
        .collect();
    reply(
        stream,
        &Response::Sync {
            instance_id: session.instance_id().to_owned(),
            output_version: versioned.output_version.unwrap_or(0),
            snapshot: StyledScreen {
                rows,
                bracketed_paste: session.mouse_state().bracketed_paste,
                wrapped: versioned.snapshot.wrapped,
                scrollback_len: versioned.snapshot.scrollback_len,
                scrollback_total: versioned.snapshot.scrollback_total,
                cursor: versioned.snapshot.cursor,
            },
        },
    )
}

/// `Sync` for a host-backed session (#713): the same bounded wait and frame.
/// A handle is bound to one launch, but its name can be closed and launched
/// again mid-wait, so the expected instance is checked again afterwards.
fn sync_hosted(
    stream: &Stream,
    registry: &Registry,
    handle: &remuda_core::session_operations::SessionHandle,
    expected_instance: Option<String>,
    since: u64,
    timeout_ms: u64,
) -> std::io::Result<()> {
    let instance_id = handle.identity().instance.clone();
    if expected_instance
        .as_deref()
        .is_some_and(|expected| expected != instance_id)
    {
        return reply(stream, &Response::WrongInstance);
    }
    let _permit = match acquire_sync_permit() {
        Ok(permit) => permit,
        Err(response) => return reply(stream, &response),
    };
    let timeout = Duration::from_millis(remuda_core::sync::bounded_timeout_ms(timeout_ms));
    let result = handle.wait_after(since, timeout);
    // As in-process: a name closed (and perhaps relaunched) during the wait
    // answers WrongInstance, not the old launch's exit or screen. The host
    // stops with a closing child, which can wake this wait before or after
    // the close stops tracking the handle, so the close itself is asked.
    // A handle reaped after its child exited still answers that exit: an
    // in-process wait wakes at the exit, before any reap.
    if expected_instance.is_some() {
        let name = &handle.identity().name;
        let replaced = match registry.get(name) {
            Some(session) => session.instance_id() != instance_id,
            None => registry
                .hosted(name)
                .is_some_and(|current| current.identity().instance != instance_id),
        };
        if replaced || registry.hosted_closed(&instance_id) {
            return reply(stream, &Response::WrongInstance);
        }
    }
    let versioned = match result {
        Ok(snapshot) => snapshot,
        Err(error) => return reply(stream, &Response::error(error.to_string())),
    };
    let bracketed_paste = handle
        .inspect()
        .is_ok_and(|observation| observation.mouse.bracketed_paste);
    reply(
        stream,
        &Response::Sync {
            instance_id,
            output_version: versioned.output_version.unwrap_or(0),
            snapshot: StyledScreen {
                rows: versioned
                    .snapshot
                    .cells
                    .iter()
                    .map(|row| collapse_runs(row))
                    .collect(),
                bracketed_paste,
                wrapped: versioned.snapshot.wrapped,
                scrollback_len: versioned.snapshot.scrollback_len,
                scrollback_total: versioned.snapshot.scrollback_total,
                cursor: versioned.snapshot.cursor,
            },
        },
    )
}

fn refuse_cluster_registry(stream: &Stream) -> std::io::Result<()> {
    reply(
        stream,
        &Response::error("remote front refuses cluster registry operations"),
    )
}

fn attach_status(
    stream: &Stream,
    registry: &Registry,
    name: &str,
    generation: u64,
) -> std::io::Result<()> {
    let response = match (registry.get(name), registry.hosted(name)) {
        (Some(session), _) => Response::AttachStatus {
            taken_over: session.was_attachment_taken_over(generation),
        },
        // A host reports its newest grant; a read-only view (0) is never
        // displaced, and a live session is the only one that can be.
        (None, Some(handle)) => Response::AttachStatus {
            taken_over: generation > 0
                && handle.inspect().is_ok_and(|observation| {
                    observation.lifecycle == remuda_core::session_operations::Lifecycle::Running
                        && observation
                            .attach_generation
                            .is_some_and(|newest| newest > generation)
                }),
        },
        (None, None) => Response::error(format!("no such session: {name}")),
    };
    reply(stream, &response)
}

fn handle_shutdown(
    stream: Stream,
    registry: &Registry,
    image: &Image,
    socket_owner: Arc<SocketOwnership>,
    anti_entropy: Arc<AntiEntropyTask>,
    request: Request,
) -> std::io::Result<()> {
    let Request::Shutdown {
        requester_daemon_id,
        requester_session_id,
        requester_session_name,
        override_hosted,
        keep_sessions,
    } = request
    else {
        unreachable!("handle_shutdown only accepts Shutdown requests");
    };
    let verdict = if override_hosted {
        // Keep the override ahead of all identity reads, including the registry lookup.
        ShutdownVerdict::Allow
    } else {
        let claims = ShutdownClaims {
            own_daemon_ids: own_daemon_ids(),
            known_session_name: requester_session_id
                .as_deref()
                .and_then(|id| registry.name_for_id(id)),
            requester_daemon_id,
            requester_session_id,
            requester_session_name,
        };
        let classify = || match process_ancestry::peer_pid(&stream) {
            Ok(Some(peer_pid)) => {
                let session_pids = match session_process_ids(registry, image) {
                    Ok(pids) => pids,
                    Err(error) => {
                        eprintln!("remuda: shutdown {error}; refusing unverifiable requester");
                        return ShutdownPeer::Error(error);
                    }
                };
                let ancestry = process_ancestry::is_self_or_descendant(peer_pid, &session_pids);
                if let process_ancestry::Ancestry::Unreadable { pid, ref error } = ancestry {
                    eprintln!(
                            "remuda: shutdown ancestry stopped at unreadable pid {pid} ({error}); refusing unverifiable requester"
                        );
                }
                ShutdownPeer::Ancestry(ancestry)
            }
            Ok(None) => {
                eprintln!(
                    "remuda: shutdown peer process ID unavailable; refusing unverifiable requester"
                );
                ShutdownPeer::Unavailable
            }
            Err(error) => {
                eprintln!("remuda: shutdown peer process ID unavailable ({error}); refusing unverifiable requester");
                ShutdownPeer::Error(error.to_string())
            }
        };
        shutdown_verdict_with_classifier(false, claims, || {
            let peer = classify();
            // A session's child runs before `new` registers it; a host-backed
            // one (#713) waits for its host to publish first. A requester that
            // early is in no session yet, so let in-flight starts finish and
            // look again, as caller attribution does.
            #[cfg(not(windows))]
            if matches!(
                peer,
                ShutdownPeer::Ancestry(process_ancestry::Ancestry::Outside)
            ) && wait_for_starting_sessions()
            {
                return classify();
            }
            peer
        })
    };
    finish_shutdown_verdict(
        verdict,
        |reason| refuse_shutdown(&stream, reason),
        || {
            let Ok(_lifecycle) = LIFECYCLE_CHANGE.try_lock() else {
                return reply(
                    &stream,
                    &Response::error("daemon stop or reload is already in progress"),
                );
            };
            finish_shutdown(&stream, image, &socket_owner, &anti_entropy, keep_sessions);
        },
    )
}

fn finish_shutdown(
    stream: &Stream,
    image: &Image,
    socket_owner: &SocketOwnership,
    anti_entropy: &AntiEntropyTask,
    keep_sessions: bool,
) -> ! {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    image.shutdown_pending_replies();
    let new_requests = wait_for_new_requests();
    let mut failures = Vec::new();
    if new_requests != 0 && !keep_sessions {
        failures.push(format!("{new_requests} session start(s) still in progress"));
    }
    #[cfg(unix)]
    if !keep_sessions {
        if let Err(error) = close_session_hosts(image) {
            failures.push(error);
        }
    }
    reap_processes_before_exit(image);
    anti_entropy.stop_and_join();
    socket_owner.cleanup();
    let response = if failures.is_empty() {
        Response::Ok
    } else {
        Response::error(format!(
            "daemon stopped with incomplete session host cleanup: {}. \
             Restart in the same runtime and retry stop once ownership can be verified. \
             If the reservation persists, verify the host processes are gone before \
             backing up the entire host inventory directory.",
            failures.join("; ")
        ))
    };
    // The stop requester may disconnect while cleanup is in progress.
    let _ = reply(stream, &response);
    #[cfg(unix)]
    drain_session_hosts(image);
    std::process::exit(if failures.is_empty() { 0 } else { 1 });
}

#[derive(Debug, PartialEq, Eq)]
enum ShutdownVerdict {
    Allow,
    Refuse(ShutdownRefusal),
}

#[derive(Debug, PartialEq, Eq)]
enum ShutdownRefusal {
    Hosted(String),
    Unverifiable(String),
}

/// Every `REMUDA_DAEMON_ID` that names this daemon: the stable id, plus the
/// process ID that sessions from before the stable id carry.
fn own_daemon_ids() -> Vec<String> {
    let mut ids = vec![daemon_instance_id(), std::process::id().to_string()];
    ids.dedup();
    ids
}

/// Child process IDs of every live session, legacy and host-backed. A
/// host that cannot report its child makes the ancestry unverifiable.
fn session_process_ids(registry: &Registry, image: &Image) -> Result<Vec<u32>, String> {
    #[cfg(windows)]
    let _ = image;
    let mut pids = registry.live_process_ids();
    let handles = registry.hosted_handles();
    let mut observed = Vec::new();
    for handle in handles {
        let identity = handle.identity();
        let observation = handle.inspect();
        #[cfg(unix)]
        if observation.is_err() {
            if let Some(child) = image.session_hosts().dead_host_child(identity) {
                pids.push(child);
                continue;
            }
        }
        observed.push((identity.name.clone(), observation));
    }
    pids.extend(hosted_child_pids(observed)?);
    Ok(pids)
}

/// Running host children's pids; exited ones identify no caller.
fn hosted_child_pids(
    observations: impl IntoIterator<
        Item = (
            String,
            remuda_core::session_operations::Result<remuda_core::session_operations::Observation>,
        ),
    >,
) -> Result<Vec<u32>, String> {
    use remuda_core::session_operations::Lifecycle;
    let mut pids = Vec::new();
    for (name, observation) in observations {
        match observation {
            Ok(observation) => match (observation.lifecycle, observation.pid) {
                (Lifecycle::Exited(_), _) => {}
                (Lifecycle::Running, Some(pid)) => pids.push(pid),
                (Lifecycle::Running, None) => {
                    return Err(format!(
                        "hosted session {name} reported no child process ID"
                    ))
                }
            },
            Err(error) => {
                return Err(format!(
                    "cannot read hosted session {name} child process ID ({error})"
                ))
            }
        }
    }
    Ok(pids)
}

#[derive(Debug)]
struct ShutdownClaims {
    own_daemon_ids: Vec<String>,
    requester_daemon_id: Option<String>,
    requester_session_id: Option<String>,
    requester_session_name: Option<String>,
    known_session_name: Option<String>,
}

#[derive(Debug)]
enum ShutdownPeer {
    Ancestry(process_ancestry::Ancestry),
    Unavailable,
    Error(String),
}

struct ShutdownInputs {
    override_hosted: bool,
    claims: ShutdownClaims,
    peer: ShutdownPeer,
}

fn claim_refusal(claims: &ShutdownClaims) -> Option<ShutdownRefusal> {
    if claims.known_session_name.is_some()
        || (claims
            .requester_daemon_id
            .as_ref()
            .is_some_and(|id| claims.own_daemon_ids.contains(id))
            && (claims.requester_session_id.is_some() || claims.requester_session_name.is_some()))
    {
        Some(ShutdownRefusal::Hosted(
            claims
                .known_session_name
                .as_deref()
                .or(claims.requester_session_name.as_deref())
                .or(claims.requester_session_id.as_deref())
                .unwrap_or("unknown")
                .to_owned(),
        ))
    } else {
        None
    }
}

fn shutdown_verdict(inputs: ShutdownInputs) -> ShutdownVerdict {
    if inputs.override_hosted {
        return ShutdownVerdict::Allow;
    }
    if let Some(identity) = claim_refusal(&inputs.claims) {
        return ShutdownVerdict::Refuse(identity);
    }
    match inputs.peer {
        ShutdownPeer::Ancestry(process_ancestry::Ancestry::Inside) => {
            ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("session process ancestry".into()))
        }
        ShutdownPeer::Ancestry(process_ancestry::Ancestry::Outside) => ShutdownVerdict::Allow,
        ShutdownPeer::Ancestry(process_ancestry::Ancestry::Unreadable { pid, error }) => {
            ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(format!(
                "cannot verify requester (pid {pid}: {error})"
            )))
        }
        ShutdownPeer::Unavailable => ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(
            "cannot read requester identity (peer process ID unavailable)".into(),
        )),
        ShutdownPeer::Error(error) => ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(
            format!("cannot read requester identity ({error})"),
        )),
    }
}

fn shutdown_verdict_with_classifier(
    override_hosted: bool,
    claims: ShutdownClaims,
    classify_peer: impl FnOnce() -> ShutdownPeer,
) -> ShutdownVerdict {
    if override_hosted {
        return ShutdownVerdict::Allow;
    }
    if let Some(identity) = claim_refusal(&claims) {
        return ShutdownVerdict::Refuse(identity);
    }
    shutdown_verdict(ShutdownInputs {
        override_hosted,
        claims,
        peer: classify_peer(),
    })
}

fn finish_shutdown_verdict(
    verdict: ShutdownVerdict,
    on_refuse: impl FnOnce(&ShutdownRefusal) -> std::io::Result<()>,
    on_allow: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    match verdict {
        ShutdownVerdict::Allow => on_allow(),
        ShutdownVerdict::Refuse(reason) => on_refuse(&reason),
    }
}

fn refuse_hosted_shutdown(stream: &Stream, identity: &str) -> std::io::Result<()> {
    reply(
        stream,
        &Response::error(format!(
            "cannot stop this daemon from one of its own sessions ({identity})"
        )),
    )
}

fn refuse_unverifiable_shutdown(stream: &Stream, details: &str) -> std::io::Result<()> {
    reply(
        stream,
        &Response::error(unverifiable_shutdown_message(details)),
    )
}

fn unverifiable_shutdown_message(details: &str) -> String {
    format!("cannot stop this daemon: {details}")
}

fn refuse_shutdown(stream: &Stream, reason: &ShutdownRefusal) -> std::io::Result<()> {
    match reason {
        ShutdownRefusal::Hosted(identity) => refuse_hosted_shutdown(stream, identity),
        ShutdownRefusal::Unverifiable(details) => refuse_unverifiable_shutdown(stream, details),
    }
}

struct NewSessionRequest {
    name: Option<String>,
    command: Vec<String>,
    size: Size,
    cwd: Option<String>,
    env: Option<HashMap<String, String>>,
    return_instance_id: bool,
    remote_input_disabled: bool,
}

/// Feed a host-backed session's output into the same `session_output` hook
/// an in-process one uses (#713). A host that cannot be watched finishes the
/// monitor at once, so an exit notice never waits for it.
#[cfg(unix)]
fn watch_hosted_output(image: &Image, handle: &remuda_core::session_operations::SessionHandle) {
    let identity = handle.identity();
    let notifier = image.session_output_notifier(&identity.name, &identity.id);
    match handle.wakeup() {
        Ok(Some(output)) => monitor_session_output(output, notifier),
        _ => notifier.finish_monitor(),
    }
}

/// Opt-in (#713): the session lives in a separate host process that
/// survives this daemon.
#[cfg(unix)]
fn handle_new_hosted(
    stream: &Stream,
    registry: &Registry,
    image: &Image,
    request: &crate::session_host::hosted::NewHosted<'_>,
    return_instance_id: bool,
) -> std::io::Result<()> {
    if registry.hosted(request.name).is_some() {
        let reason = image
            .session_hosts()
            .name_reservation(request.name)
            .unwrap_or_else(|| format!("name taken: {}", request.name));
        return reply(stream, &Response::error(reason));
    }
    if registry.get(request.name).is_some() {
        return reply(
            stream,
            &Response::error(format!("name taken: {}", request.name)),
        );
    }
    if let Err(error) = image.session_hosts().spawn(registry, request) {
        return reply(stream, &Response::error(error));
    }
    let Some(handle) = registry.hosted(request.name) else {
        return reply(stream, &Response::error("hosted session vanished"));
    };
    watch_hosted_output(image, &handle);
    let identity = handle.identity();
    let name = identity.name.clone();
    let response = if return_instance_id {
        Response::SessionStarted {
            name,
            instance_id: identity.instance.clone(),
        }
    } else {
        Response::Value(name)
    };
    reply(stream, &response)
}

fn handle_new(
    stream: Stream,
    registry: &Registry,
    image: &Image,
    request: NewSessionRequest,
) -> std::io::Result<()> {
    let Some(_in_flight) = NewRequestInFlight::start() else {
        return reply(&stream, &Response::error("daemon shutdown is in progress"));
    };
    let NewSessionRequest {
        name,
        command,
        size,
        cwd,
        env,
        return_instance_id,
        remote_input_disabled,
    } = request;
    let name = match name {
        Some(given) => given,
        None => registry.unique_name(&remuda_core::registry::slug(
            command
                .first()
                .map_or_else(default_shell, String::clone)
                .as_str(),
        )),
    };
    let mut session_env = env.unwrap_or_default();
    session_env
        .entry("REMUDA_RUNTIME_DIR".into())
        .or_insert_with(|| runtime_dir().to_string_lossy().into_owned());
    let session_id = Session::new_id();
    session_env.insert("REMUDA_DAEMON_ID".into(), daemon_instance_id());
    session_env.insert("REMUDA_SESSION_ID".into(), session_id.clone());
    session_env.insert("REMUDA_SESSION_NAME".into(), name.clone());
    #[cfg(unix)]
    if crate::session_host::hosted::opted_in() {
        return handle_new_hosted(
            &stream,
            registry,
            image,
            &crate::session_host::hosted::NewHosted {
                name: &name,
                session_id: &session_id,
                command: &command,
                size,
                cwd: cwd.as_deref(),
                env: &session_env,
                remote_input_disabled,
            },
            return_instance_id,
        );
    }
    match spawn(
        &name,
        &session_id,
        &command,
        size,
        cwd.as_deref(),
        Some(&session_env),
    ) {
        Err(e) => reply(&stream, &Response::error(e)),
        Ok(session) => {
            let session_id = session.id().to_string();
            let notifier = image.session_output_notifier(&name, &session_id);
            match registry.register_with_remote_input_disabled(session, remote_input_disabled) {
                Ok(session) => {
                    let response = if return_instance_id {
                        Response::SessionStarted {
                            name,
                            instance_id: session.instance_id().to_owned(),
                        }
                    } else {
                        Response::Value(name)
                    };
                    if let Some(output) = session.subscribe_output_wakeup() {
                        monitor_session_output(output, notifier);
                    } else {
                        notifier.flush(session.output_version().unwrap_or(0));
                        notifier.finish_monitor();
                    }
                    reply(&stream, &response)
                }
                Err(_) => {
                    image.discard_session_output_monitor(&session_id, &notifier);
                    reply(&stream, &Response::error(format!("name taken: {name}")))
                }
            }
        }
    }
}

/// Wait for PTY output, then submit one coalesced wake into the Lua image.
/// The deadline starts with the first chunk so continuous output cannot starve
/// a notification by continually restarting a quiet-period timer.
fn monitor_session_output(
    output: remuda_core::agent::OutputWakeup,
    notifier: crate::image::SessionOutputNotifier,
) {
    const COALESCE: std::time::Duration = std::time::Duration::from_millis(50);
    std::thread::spawn(move || {
        // The PTY reader starts with the child, before `handle_new` can
        // register the session and attach this monitor. Catch any output that
        // arrived in that gap; output racing this snapshot will also leave a
        // wake queued on `output`.
        let mut last_notified = output.version_after_wake();
        if last_notified > 0 {
            notifier.notify(last_notified);
        }
        loop {
            if output.recv().is_err() {
                notifier.flush(output.version_after_wake());
                notifier.finish_monitor();
                return;
            }
            let deadline = std::time::Instant::now() + COALESCE;
            let mut disconnected = false;
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match output.recv_timeout(remaining) {
                    Ok(()) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            let version = output.version_after_wake();
            if disconnected {
                notifier.flush(version);
                notifier.finish_monitor();
                return;
            }
            if version > last_notified {
                notifier.notify(version);
                last_notified = version;
            }
        }
    });
}

fn read_request(
    stream: &Stream,
    reader: &mut impl std::io::BufRead,
) -> std::io::Result<Option<Request>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    match serde_json::from_str(&line) {
        Ok(request) => Ok(Some(request)),
        Err(error) => {
            reply(stream, &Response::error(format!("bad request: {error}")))?;
            Ok(None)
        }
    }
}

fn input(
    stream: &Stream,
    registry: &Registry,
    name: &str,
    instance_id: &str,
    client_id: &str,
    seq: u64,
    bytes: &[u8],
) -> std::io::Result<()> {
    let client_id = match remuda_core::input::validate_batch(client_id, seq, bytes) {
        Ok(client_id) => client_id,
        Err(error) => return reply(stream, &Response::error(error)),
    };
    let batch = remuda_core::input::InputBatch {
        instance_id,
        client_id,
        seq,
        bytes,
    };
    let result = registry
        .apply_input_batch(name, batch)
        .or_else(|| registry.apply_hosted_input_batch(name, batch, false, input_clock()));
    reply_input_result(stream, name, result)
}

/// The rate-budget clock for host-backed sequenced input: one monotonic
/// origin per daemon, as an in-process session's own clock would be.
fn input_clock() -> Duration {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(std::time::Instant::now).elapsed()
}

fn input_line(
    stream: &Stream,
    registry: &Registry,
    name: &str,
    batch: remuda_core::input::InputBatch<'_>,
) -> std::io::Result<()> {
    if std::str::from_utf8(batch.bytes).is_err() {
        return reply(stream, &Response::error("input line must be UTF-8"));
    }
    let result = registry
        .apply_input_line_batch(name, batch)
        .or_else(|| registry.apply_hosted_input_batch(name, batch, true, input_clock()));
    reply_input_result(stream, name, result)
}

fn remote_input(stream: &Stream, registry: &Registry, request: Request) -> std::io::Result<()> {
    let Request::RemoteInput {
        name,
        instance_id,
        client_id,
        seq,
        bytes,
        line,
    } = request
    else {
        unreachable!("only RemoteInput reaches remote_input")
    };
    if line && std::str::from_utf8(&bytes).is_err() {
        return reply(stream, &Response::error("input line must be UTF-8"));
    }
    let client_id = match remuda_core::input::validate_batch(&client_id, seq, &bytes) {
        Ok(client_id) => client_id,
        Err(error) => return reply(stream, &Response::error(error)),
    };
    let batch = remuda_core::input::InputBatch {
        instance_id: &instance_id,
        client_id,
        seq,
        bytes: &bytes,
    };
    let result = registry
        .apply_remote_input_batch(&name, batch, line)
        .or_else(|| registry.apply_hosted_remote_input_batch(&name, batch, line, input_clock()));
    reply_input_result(stream, &name, result)
}

fn reply_input_result(
    stream: &Stream,
    name: &str,
    result: Option<Result<remuda_core::input::InputOutcome, remuda_core::input::InputError>>,
) -> std::io::Result<()> {
    match result {
        None => reply(stream, &Response::error(format!("no such session: {name}"))),
        Some(Err(remuda_core::input::InputError::RateLimited)) => {
            reply(stream, &Response::RateLimited)
        }
        Some(Err(remuda_core::input::InputError::Busy)) => reply(stream, &Response::Busy),
        Some(Err(remuda_core::input::InputError::RemoteInputDisabled)) => {
            reply(stream, &Response::RemoteControlDisabled)
        }
        Some(Err(error)) => reply(stream, &Response::error(error.to_string())),
        Some(Ok(remuda_core::input::InputOutcome::Ack { duplicate })) => {
            reply(stream, &Response::Ack { duplicate })
        }
        Some(Ok(remuda_core::input::InputOutcome::Uncertain)) => {
            reply(stream, &Response::Uncertain)
        }
        Some(Ok(remuda_core::input::InputOutcome::WrongInstance)) => {
            reply(stream, &Response::WrongInstance)
        }
        Some(Ok(remuda_core::input::InputOutcome::Exited)) => {
            reply(stream, &Response::error("session exited"))
        }
    }
}

fn mouse_state(
    stream: &Stream,
    registry: &Registry,
    name: &str,
    expected: Option<&str>,
) -> std::io::Result<()> {
    let matches = |actual: &str| expected.is_none_or(|expected| expected == actual);
    let state = if let Some(session) = registry.get(name) {
        if !matches(session.instance_id()) {
            return reply(stream, &Response::WrongInstance);
        }
        Some(Ok(session.mouse_state()))
    } else if let Some(handle) = registry.hosted(name) {
        if !matches(&handle.identity().instance) {
            return reply(stream, &Response::WrongInstance);
        }
        // A host reports its child's mouse modes with every Inspect (#713).
        Some(
            handle
                .inspect()
                .map(|observation| observation.mouse)
                .map_err(remuda_core::session_operations::Error::into_agent),
        )
    } else {
        None
    };
    respond(stream, name, state, Response::MouseState)
}

/// The `None`/`Some(Err)`/`Some(Ok)` shape several `Request` arms share: no
/// such session, a refused or failed op, or an answer built from what it
/// returned.
fn respond<T>(
    stream: &Stream,
    name: &str,
    result: Option<AgentResult<T>>,
    ok: impl FnOnce(T) -> Response,
) -> std::io::Result<()> {
    match result {
        None => reply(stream, &Response::error(format!("no such session: {name}"))),
        Some(Err(remuda_core::AgentError::Busy)) => reply(stream, &Response::Busy),
        Some(Err(remuda_core::AgentError::WriteTimeout { .. })) => {
            reply(stream, &Response::WriteTimeout)
        }
        Some(Err(e)) => reply(stream, &Response::error(e)),
        Some(Ok(v)) => reply(stream, &ok(v)),
    }
}

fn list_dir(path: &str) -> Response {
    match std::fs::read_dir(path) {
        Ok(entries) => {
            let mut names: Vec<String> = entries
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect();
            names.sort();
            Response::Entries(names)
        }
        Err(e) => Response::error(e.to_string()),
    }
}

fn mkdir(path: &str) -> Response {
    match std::fs::create_dir_all(path) {
        Ok(()) => Response::Ok,
        Err(e) => Response::error(e.to_string()),
    }
}

fn remove_dir_all(path: &str) -> Response {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Response::Ok,
        Err(e) => Response::error(e.to_string()),
    }
}

fn spawn(
    name: &str,
    session_id: &str,
    command: &[String],
    size: Size,
    cwd: Option<&str>,
    env: Option<&std::collections::HashMap<String, String>>,
) -> Result<Session, String> {
    let mut argv = command.to_vec();
    if argv.is_empty() {
        argv.push(default_shell());
    }
    let mut builder = CommandBuilder::new(&argv[0]);
    for arg in &argv[1..] {
        builder.arg(arg);
    }
    let launch_workdir = explicit_launch_workdir(cwd);
    match (cwd, &launch_workdir) {
        (Some(_), Some(workdir)) => builder.cwd(workdir),
        (Some(cwd), None) => builder.cwd(cwd),
        (None, _) => {
            if let Ok(cwd) = std::env::current_dir() {
                builder.cwd(cwd);
            }
        }
    }
    // The daemon inherits its whole environment, and it is often auto-started
    // from something with no terminal — so `TERM` reaches the agent unset or
    // `dumb` and its TUI degrades for a reason nobody can see from inside.
    if std::env::var("TERM").map(|t| t == "dumb").unwrap_or(true) {
        builder.env("TERM", "xterm-256color");
    }
    // Same as a host-backed child: the daemon's own switches and
    // service-manager handles are not the session's.
    #[cfg(unix)]
    for key in crate::session_host::hosted::DAEMON_ONLY {
        builder.env_remove(key);
    }
    if let Some(env) = env {
        for (k, v) in env {
            builder.env(k, v);
        }
    }
    #[cfg(windows)]
    refuse_unsafe_batch_arguments(&mut builder, &argv)?;

    let agent = PtyAgent::spawn(builder, size).map_err(crate::session_job::spawn_error_line)?;
    Ok(Session::new_with_id(
        name,
        session_id,
        Box::new(agent),
        Arc::new(SystemClock::new()),
    )
    .with_launch_workdir(launch_workdir))
}

/// An omitted working directory inherits the daemon's directory for launch
/// compatibility and confers no file access.
pub(crate) fn explicit_launch_workdir(cwd: Option<&str>) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(cwd?);
    if !path.is_absolute() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    path.is_dir().then_some(path)
}

/// The file portable-pty will find for `program` (portable-pty 0.9.0,
/// `cmdbuilder.rs:581-607`): in each PATH directory the name as given, then
/// with each PATHEXT extension in place of its own. `None`: the name as given.
#[cfg(windows)]
fn pty_program(builder: &CommandBuilder, program: &str) -> Option<std::path::PathBuf> {
    use std::ffi::OsStr;
    if let Some(path) = builder.get_env("PATH") {
        let extensions = builder.get_env("PATHEXT").unwrap_or(OsStr::new(".EXE"));
        for dir in std::env::split_paths(path) {
            let exact = dir.join(program);
            if exact.exists() {
                return Some(exact);
            }
            for entry in std::env::split_paths(extensions) {
                // An entry portable-pty would panic on is skipped here.
                let candidate = entry
                    .to_str()
                    .and_then(|entry| crate::cmd_arguments::pty_candidate(&exact, entry));
                if candidate
                    .as_ref()
                    .is_some_and(|candidate| candidate.exists())
                {
                    return candidate;
                }
            }
        }
    }
    None
}

/// A `.cmd` or `.bat` program runs under cmd.exe, so its arguments must be text it reads as text.
/// The program is pinned to an absolute path: no relative-PATH ambiguity, but no defence against
/// the file changing (the pty still searches and may try PATHEXT names if it disappears).
#[cfg(windows)]
fn refuse_unsafe_batch_arguments(
    builder: &mut CommandBuilder,
    argv: &[String],
) -> Result<(), String> {
    use crate::cmd_arguments::{batch_arguments_refusal, is_batch_file};
    let program = match pty_program(builder, &argv[0]) {
        // A hit through a relative PATH entry is relative to the daemon's own
        // directory, where `exists` looked. Pinned as it is, the pty would
        // join it onto every PATH directory again and another file could win.
        Some(found) => std::path::absolute(&found)
            .map_err(|error| {
                format!(
                    "the program path could not be made absolute: {error}. \
                     Next: pass the full path of the program."
                )
            })?
            .into_os_string(),
        None => argv[0].clone().into(),
    };
    let shown = program.to_string_lossy().into_owned();
    builder.get_argv_mut()[0] = program;
    if !is_batch_file(&shown) {
        return Ok(());
    }
    let mut words = argv.to_vec();
    words[0] = shown;
    batch_arguments_refusal(&words).map_or(Ok(()), Err)
}

/// Hand this connection over to a human. A later attach displaces this one;
/// the old connection receives a printable notice before it is closed.
fn attach(
    stream: Stream,
    reader: BufReader<Stream>,
    registry: &Registry,
    name: &str,
    tracked: bool,
) -> std::io::Result<()> {
    let Some(session) = registry.get(name) else {
        if let Some(handle) = registry.hosted(name) {
            return hosted_attach::serve(stream, reader, &handle, tracked);
        }
        return reply(
            &stream,
            &Response::error(format!("no such session: {name}")),
        );
    };
    let held = match session.attach() {
        Ok(held) => held,
        Err(error) => return reply(&stream, &Response::error(error.to_string())),
    };
    let acknowledgement = if tracked {
        Response::AttachStarted {
            generation: held.generation(),
        }
    } else {
        Response::Ok
    };
    let mut out = attach_output(&stream, &acknowledgement, &held)?;

    // The socket reader and PTY writer are separate pumps. The bounded handoff
    // preserves buffers under backpressure; ordinary EOF closes the channel so
    // the writer drains those buffers before ending the guard.
    //
    // Measured, not foreseen: without this, detaching left the output pump
    // parked on recv() from an idle shell, the scope never closed, the guard
    // was never dropped, and the session stayed locked to a viewer that had
    // already gone. The core got "a human is attached" forever.
    let done = std::sync::atomic::AtomicBool::new(false);
    let done = &done;
    let reader_eof = std::sync::atomic::AtomicBool::new(false);
    let reader_eof = &reader_eof;
    let input_failed = std::sync::atomic::AtomicBool::new(false);
    let input_failed = &input_failed;
    // Checked before every read of the key pump below, not just its first —
    // a cancel that arrives before a read is pending is a documented no-op
    // on Windows, so the flag (not the cancel alone) is what actually stops
    // the loop. See steps/029.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let stop = &stop;
    let dropped_input = std::sync::atomic::AtomicUsize::new(0);
    let dropped_input = &dropped_input;

    std::thread::scope(|scope| {
        let context = AttachInputContext {
            held: &held,
            done,
            stop,
            reader_eof,
            input_failed,
            dropped_input,
            session_name: name.to_owned(),
        };
        let (key_thread, write_thread) = spawn_attach_input_pumps(scope, reader, context);

        let mut process_gone = false;
        if let Some(rx) = held.subscribe() {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                if held.is_displaced() {
                    break;
                }
                match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(chunk) => {
                        if out.write_all(&chunk).is_err() || out.flush().is_err() {
                            break;
                        }
                    }
                    // Timeout: nothing was printed, which is the normal state of
                    // an idle agent. Loop back and re-check whether we are done.
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        continue;
                    }
                    // The sender is gone: the process exited.
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        process_gone = true;
                        break;
                    }
                }
            }
        }
        if held.is_displaced() {
            // Keep this plain text so older clients display a useful reason
            // before observing the ordinary EOF, even if input ended the pump.
            let _ = out.write_all(b"\r\n[remuda] attached elsewhere, detached\r\n");
            let _ = out.flush();
        }
        if input_failed.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = report_attach_input_failure(&mut out);
        }
        // A failed output write can simply mean the client detached after
        // sending keys. Let the socket reader observe EOF and the PTY pump
        // drain its queue before stopping it. Takeover and process exit still
        // cancel input immediately because there is nowhere safe to deliver it.
        if input_failed.load(std::sync::atomic::Ordering::SeqCst)
            || held.is_displaced()
            || process_gone
            || !held.session().is_alive()
        {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            ipc::stop_reader(&stream, stop, || key_thread.is_finished());
        }
        let _ = write_thread.join();
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        // Unblocks the key thread if the input pump ended without socket EOF.
        ipc::stop_reader(&stream, stop, || key_thread.is_finished());
        let _ = key_thread.join();
    });
    Ok(())
}

struct AttachInputContext<'a, 'session> {
    held: &'a remuda_core::session::Attached<'session>,
    done: &'a std::sync::atomic::AtomicBool,
    stop: &'a std::sync::atomic::AtomicBool,
    reader_eof: &'a std::sync::atomic::AtomicBool,
    input_failed: &'a std::sync::atomic::AtomicBool,
    dropped_input: &'a std::sync::atomic::AtomicUsize,
    session_name: String,
}

fn spawn_attach_input_pumps<'scope, 'env, 'session>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    mut reader: BufReader<Stream>,
    context: AttachInputContext<'env, 'session>,
) -> (
    std::thread::ScopedJoinHandle<'scope, ()>,
    std::thread::ScopedJoinHandle<'scope, ()>,
) {
    let (keys_tx, keys_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(8);
    let key_thread = scope.spawn(move || {
        let mut buf = [0u8; 4096];
        'keys: while !context.stop.load(std::sync::atomic::Ordering::SeqCst)
            && !context.done.load(std::sync::atomic::Ordering::SeqCst)
        {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    context
                        .reader_eof
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    break;
                }
                Ok(n) => {
                    let mut bytes = buf[..n].to_vec();
                    let bytes_len = bytes.len();
                    loop {
                        if context.stop.load(std::sync::atomic::Ordering::SeqCst)
                            || context.done.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            context
                                .dropped_input
                                .fetch_add(bytes_len, std::sync::atomic::Ordering::SeqCst);
                            break 'keys;
                        }
                        match keys_tx.try_send(bytes) {
                            Ok(()) => break,
                            Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                                bytes = returned;
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                                context
                                    .dropped_input
                                    .fetch_add(bytes_len, std::sync::atomic::Ordering::SeqCst);
                                break 'keys;
                            }
                        }
                    }
                }
            }
        }
    });

    let writer_context = context;
    let write_thread = scope.spawn(move || {
        pump_attach_input(keys_rx, writer_context);
    });
    (key_thread, write_thread)
}

/// Start the output side before the input pumps. A failed write must not drop
/// input the client sent before detaching.
fn attach_output(
    stream: &Stream,
    acknowledgement: &Response,
    held: &remuda_core::session::Attached<'_>,
) -> std::io::Result<Stream> {
    // A client can detach immediately after sending input. A failed response
    // write must not discard those bytes before the input pump starts.
    let _ = reply(stream, acknowledgement);

    // Paint what is already on screen before streaming anything new, or the
    // viewer sees a blank terminal until the program next redraws.
    let mut out = stream.try_clone()?;
    if let Ok(painted) = held.screen_bytes() {
        // The initial paint is best-effort for the same reason as the
        // acknowledgement: output failure does not make queued input unsafe.
        let _ = out.write_all(&painted).and_then(|()| out.flush());
    }
    Ok(out)
}

const ATTACH_INPUT_FAILURE_NOTICE: &str =
    "\r\n[remuda] input stopped because the PTY writer failed or stalled; some bytes may have been delivered partially or lost\r\n";

const PASTE_OPEN: &[u8] = b"\x1b[200~";
const PASTE_CLOSE: &[u8] = b"\x1b[201~";
const PASTE_CLEANUP_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Default)]
struct PasteCleanupState {
    open: bool,
    pending: Vec<u8>,
}

impl PasteCleanupState {
    fn observe_attempt(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.pending.push(*byte);
            loop {
                if self.pending.ends_with(PASTE_OPEN) {
                    self.open = true;
                    self.pending.clear();
                    break;
                }
                if self.pending.ends_with(PASTE_CLOSE) {
                    self.open = false;
                    self.pending.clear();
                    break;
                }
                if PASTE_OPEN.starts_with(&self.pending) || PASTE_CLOSE.starts_with(&self.pending) {
                    break;
                }
                self.pending.remove(0);
            }
        }
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

fn attempt_paste_cleanup(
    state: &mut PasteCleanupState,
    mut write: impl FnMut(&[u8], &dyn Fn() -> bool) -> AgentResult<()>,
) -> bool {
    if !state.is_open() {
        return false;
    }
    let deadline = std::time::Instant::now() + PASTE_CLEANUP_TIMEOUT;
    let cancelled = || std::time::Instant::now() >= deadline;
    // The deadline bounds this wait, not an already queued PTY write: a
    // cancelled cleanup can still land late. A cleanup observed as successful
    // follows the ordinary completion path, which clears late-submit state.
    if write(PASTE_CLOSE, &cancelled).is_ok() {
        state.observe_attempt(PASTE_CLOSE);
        true
    } else {
        false
    }
}

fn paste_cleanup_trace(
    session: &str,
    reason: &str,
    bytes_dropped: usize,
    delivered: bool,
) -> String {
    format!(
        "session={session} reason={reason} bytes_dropped={bytes_dropped} {}",
        if delivered {
            "cleanup delivered"
        } else {
            "cleanup not delivered"
        }
    )
}

fn paste_write_started_callback(
    state: Arc<Mutex<PasteCleanupState>>,
    bytes: &[u8],
) -> Arc<dyn Fn() + Send + Sync> {
    let bytes = Arc::new(bytes.to_vec());
    Arc::new(move || {
        state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .observe_attempt(&bytes);
    })
}

fn pump_attach_input<'a, 'session>(
    keys: std::sync::mpsc::Receiver<Vec<u8>>,
    context: AttachInputContext<'a, 'session>,
) {
    let AttachInputContext {
        held,
        done,
        stop,
        reader_eof,
        input_failed,
        dropped_input,
        session_name,
    } = context;
    let paste_state = Arc::new(Mutex::new(PasteCleanupState::default()));
    let mut cleanup_reason = None;
    while let Ok(bytes) = keys.recv() {
        let stopping = || {
            stop.load(std::sync::atomic::Ordering::SeqCst)
                || held.is_displaced()
                || (reader_eof.load(std::sync::atomic::Ordering::SeqCst)
                    && held.is_writer_timed_out())
        };
        let on_start = paste_write_started_callback(Arc::clone(&paste_state), &bytes);
        match forward_attach_input(
            || held.write_raw_while_started(&bytes, &stopping, Arc::clone(&on_start)),
            &stopping,
        ) {
            Ok(()) => {}
            Err(remuda_core::AgentError::Exited) => break,
            Err(remuda_core::AgentError::Attached) if stopping() => {
                if reader_eof.load(std::sync::atomic::Ordering::SeqCst)
                    && held.is_writer_timed_out()
                {
                    cleanup_reason = Some("client EOF during timed-out PTY write");
                }
                break;
            }
            Err(_) => {
                input_failed.store(true, std::sync::atomic::Ordering::SeqCst);
                done.store(true, std::sync::atomic::Ordering::SeqCst);
                cleanup_reason = Some("PTY write failed or timed out");
                break;
            }
        }
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(reason) = cleanup_reason {
        let bytes_dropped = drain_queued_attach_input(&keys, dropped_input);
        let mut state = paste_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.is_open() {
            let delivered = attempt_paste_cleanup(&mut state, |bytes, cancelled| {
                held.write_raw_while(bytes, cancelled)
            });
            eprintln!(
                "{}",
                paste_cleanup_trace(&session_name, reason, bytes_dropped, delivered)
            );
        }
    }
}

fn report_attach_input_failure(output: &mut impl Write) -> std::io::Result<()> {
    output.write_all(ATTACH_INPUT_FAILURE_NOTICE.as_bytes())?;
    output.flush()
}

fn drain_queued_attach_input(
    keys: &std::sync::mpsc::Receiver<Vec<u8>>,
    dropped_input: &std::sync::atomic::AtomicUsize,
) -> usize {
    keys.try_iter()
        .map(|bytes| bytes.len())
        .fold(0usize, usize::saturating_add)
        .saturating_add(dropped_input.load(std::sync::atomic::Ordering::SeqCst))
}

fn forward_attach_input(
    mut write: impl FnMut() -> AgentResult<()>,
    mut stopping: impl FnMut() -> bool,
) -> AgentResult<()> {
    loop {
        if stopping() {
            return Err(remuda_core::agent::AgentError::Attached);
        }
        match write() {
            Err(remuda_core::agent::AgentError::Busy) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

struct LimitedReplyWriter<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}

impl std::io::Write for LimitedReplyWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "serialized daemon reply exceeds the wire limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn reply(mut stream: &Stream, response: &Response) -> std::io::Result<()> {
    let wire_limit = crate::reply_limit::max_reply_wire_bytes();
    let mut line = Vec::with_capacity(1024);
    let serialized = serde_json::to_writer(
        LimitedReplyWriter {
            bytes: &mut line,
            limit: wire_limit - 1,
        },
        response,
    );
    if serialized.is_err() {
        line.clear();
        serde_json::to_writer(
            LimitedReplyWriter {
                bytes: &mut line,
                limit: wire_limit - 1,
            },
            &Response::error("daemon reply exceeds the maximum serialized size"),
        )?;
    }
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()
}

#[cfg(test)]
mod tests {

    #[test]
    fn workspace_operator_subscribers_are_stable_and_device_scoped() {
        let id = super::operator_subscriber_id(&[1; 32], "window-1").unwrap();
        assert_eq!(
            id,
            super::operator_subscriber_id(&[1; 32], "window-1").unwrap()
        );
        assert_ne!(
            id,
            super::operator_subscriber_id(&[2; 32], "window-1").unwrap()
        );
        assert_ne!(
            id,
            super::operator_subscriber_id(&[1; 32], "window-2").unwrap()
        );
        assert!(id.starts_with(super::OPERATOR_SUBSCRIBER_PREFIX));
        assert!(super::operator_subscriber_id(&[1; 32], "").is_none());
        assert!(super::operator_subscriber_id(&[1; 32], "path/window").is_none());
        assert!(super::operator_subscriber_id(&[1; 32], &"x".repeat(55)).is_none());

        use crate::net::browser_delivery::{Delivery, DocumentRequest, Outcome};
        let mut delivery = Delivery::default();
        let now = std::time::Instant::now();
        let request = DocumentRequest {
            id: "open-1".into(),
            uri: "remuda:///shared/test.md".into(),
            origin: None,
        };
        assert_eq!(delivery.poll(&id, now), Ok(None));
        assert_eq!(
            delivery.publish_workspace(request.clone(), now),
            Outcome::Pending
        );
        assert_eq!(delivery.poll(&id, now), Ok(Some(request.clone())));
        let different_device = super::operator_subscriber_id(&[2; 32], "window-1").unwrap();
        assert!(!delivery.finish(&different_device, &request, Outcome::Displayed, now));
        let same_device_after_switch = super::operator_subscriber_id(&[1; 32], "window-1").unwrap();
        assert!(delivery.finish(&same_device_after_switch, &request, Outcome::Displayed, now));
        assert_eq!(delivery.poll(&id, now), Ok(None));
    }

    /// A pid rewritten in the lock file is never seen half written: a
    /// reader always parses one whole pid (#713 reload_faults flake).
    #[cfg(unix)]
    #[test]
    fn a_rewritten_lock_pid_always_reads_whole() {
        let path = std::env::temp_dir().join(format!("remuda-lockpid-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        super::write_lock_pid(&file, 7).unwrap();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let done = done.clone();
            std::thread::spawn(move || {
                for round in 0..20_000u32 {
                    let pid = if round % 2 == 0 { 1_234_567 } else { 7 };
                    super::write_lock_pid(&file, pid).unwrap();
                }
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(
                matches!(text.trim().parse::<u32>(), Ok(7 | 1_234_567)),
                "read {text:?}"
            );
        }
        writer.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    use super::{
        acquire_sync_permit, attempt_paste_cleanup, auto_listener_addresses,
        auto_listener_ip_changed, drain_queued_attach_input, finish_shutdown_verdict,
        forward_attach_input, paste_cleanup_trace, paste_write_started_callback,
        report_attach_input_failure, runtime_base_for, shell_or_default, shutdown_verdict,
        shutdown_verdict_with_classifier, PasteCleanupState, ShutdownClaims, ShutdownInputs,
        ShutdownPeer, ShutdownRefusal, ShutdownVerdict, SyncPermit, ATTACH_INPUT_FAILURE_NOTICE,
        MAX_CONCURRENT_SYNCS,
    };
    #[cfg(not(windows))]
    use super::{AutoAddressDetector, ListenerStatus, ListenerTask};
    use crate::process_ancestry::Ancestry;
    use interprocess::local_socket::traits::Listener as _;
    use remuda_core::agent::{AgentError, Color, StyledCell};
    use remuda_core::protocol::collapse_runs;
    use remuda_core::protocol::Response;
    use std::ffi::OsStr;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::Mutex;
    #[cfg(not(windows))]
    use std::sync::MutexGuard;
    use std::time::Duration;

    static SYNC_PERMIT_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn shutdown_claims(
        requester_daemon_id: Option<&str>,
        requester_session_id: Option<&str>,
        requester_session_name: Option<&str>,
        known_session_name: Option<&str>,
    ) -> ShutdownClaims {
        ShutdownClaims {
            own_daemon_ids: vec!["stable-id".into(), "42".into()],
            requester_daemon_id: requester_daemon_id.map(str::to_owned),
            requester_session_id: requester_session_id.map(str::to_owned),
            requester_session_name: requester_session_name.map(str::to_owned),
            known_session_name: known_session_name.map(str::to_owned),
        }
    }

    fn shutdown_input(
        claims: ShutdownClaims,
        peer: ShutdownPeer,
        override_hosted: bool,
    ) -> ShutdownInputs {
        ShutdownInputs {
            override_hosted,
            claims,
            peer,
        }
    }

    fn read_adapter_response(path: &Path) -> Response {
        use std::io::BufRead as _;
        let stream = crate::ipc::connect(path).expect("connect to shutdown adapter");
        let mut reader = std::io::BufReader::new(stream);
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .expect("read shutdown adapter response");
        serde_json::from_slice(&line).expect("decode shutdown adapter response")
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn shutdown_verdict_preserves_claim_and_peer_precedence() {
        let cases = [
            (
                "known session id without daemon id",
                shutdown_claims(None, Some("sid"), None, Some("known")),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("known".into())),
            ),
            (
                "known session id with foreign daemon identity",
                shutdown_claims(
                    Some("other"),
                    Some("sid"),
                    Some("claimed-name"),
                    Some("known"),
                ),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("known".into())),
            ),
            (
                "matching daemon plus stale session id",
                shutdown_claims(Some("42"), Some("stale"), None, None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("stale".into())),
            ),
            (
                "matching daemon plus present session name",
                shutdown_claims(Some("42"), None, Some("claimed"), None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("claimed".into())),
            ),
            (
                "empty session id still counts as present",
                shutdown_claims(Some("42"), Some(""), None, None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("".into())),
            ),
            (
                "empty session name still counts as present",
                shutdown_claims(Some("42"), None, Some(""), None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("".into())),
            ),
            (
                "session name takes diagnostic priority over id",
                shutdown_claims(Some("42"), Some("session-id"), Some("session-name"), None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("session-name".into())),
            ),
            (
                "daemon id alone",
                shutdown_claims(Some("42"), None, None, None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Allow,
            ),
            (
                "foreign daemon identity",
                shutdown_claims(Some("other"), Some("sid"), None, None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Allow,
            ),
            (
                "no claims and inside ancestry",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Ancestry(Ancestry::Inside),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("session process ancestry".into())),
            ),
            (
                "no claims and outside ancestry",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
                ShutdownVerdict::Allow,
            ),
            (
                "no claims and unreadable ancestry",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Ancestry(Ancestry::Unreadable {
                    pid: 7,
                    error: std::io::Error::other("denied"),
                }),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(
                    "cannot verify requester (pid 7: denied)".into(),
                )),
            ),
            (
                "no claims and unavailable peer id",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Unavailable,
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(
                    "cannot read requester identity (peer process ID unavailable)".into(),
                )),
            ),
            (
                "no claims and peer error",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Error("operation failed".into()),
                false,
                ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(
                    "cannot read requester identity (operation failed)".into(),
                )),
            ),
            (
                "override bypasses claim refusal",
                shutdown_claims(Some("42"), Some("sid"), None, Some("known")),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                true,
                ShutdownVerdict::Allow,
            ),
            (
                "override bypasses daemon claim refusal",
                shutdown_claims(Some("42"), None, Some("claimed"), None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                true,
                ShutdownVerdict::Allow,
            ),
            (
                "override bypasses inside ancestry",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Ancestry(Ancestry::Inside),
                true,
                ShutdownVerdict::Allow,
            ),
            (
                "override bypasses unreadable ancestry",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Ancestry(Ancestry::Unreadable {
                    pid: 7,
                    error: std::io::Error::other("denied"),
                }),
                true,
                ShutdownVerdict::Allow,
            ),
            (
                "override bypasses unavailable peer id",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Unavailable,
                true,
                ShutdownVerdict::Allow,
            ),
            (
                "override bypasses peer error",
                shutdown_claims(None, None, None, None),
                ShutdownPeer::Error("operation failed".into()),
                true,
                ShutdownVerdict::Allow,
            ),
        ];

        for (name, claims, peer, override_hosted, expected) in cases {
            assert_eq!(
                shutdown_verdict(shutdown_input(claims, peer, override_hosted)),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn failed_process_enumeration_refuses_with_the_override_hint() {
        let ancestry =
            crate::process_ancestry::ancestry_from_parent_table(40, &[], |pid| match pid {
                40 => Ok(Some((30, 100))),
                30 => Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "process enumeration denied",
                )),
                _ => unreachable!(),
            });
        let Ancestry::Unreadable { pid, error } = ancestry else {
            panic!("a process enumeration error must remain unreadable");
        };
        assert_eq!(pid, 30);

        let verdict = shutdown_verdict(shutdown_input(
            shutdown_claims(None, None, None, None),
            ShutdownPeer::Ancestry(Ancestry::Unreadable { pid, error }),
            false,
        ));
        let ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(details)) = verdict else {
            panic!("an unreadable process chain must refuse shutdown");
        };
        let message = super::unverifiable_shutdown_message(&details);
        assert!(message.contains("process enumeration denied"), "{message}");
    }

    #[test]
    fn a_session_from_an_earlier_daemon_on_this_socket_is_still_refused() {
        // A hosted agent started before a restart carries the stable id; one
        // from before the stable id carries the process ID. Both are ours.
        for daemon_id in ["stable-id", "42"] {
            let verdict = shutdown_verdict(shutdown_input(
                shutdown_claims(Some(daemon_id), Some("stale"), None, None),
                ShutdownPeer::Ancestry(Ancestry::Outside),
                false,
            ));
            assert_eq!(
                verdict,
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("stale".into())),
                "{daemon_id}"
            );
        }
        let verdict = shutdown_verdict(shutdown_input(
            shutdown_claims(Some("another-socket-id"), Some("stale"), None, None),
            ShutdownPeer::Ancestry(Ancestry::Outside),
            false,
        ));
        assert_eq!(
            verdict,
            ShutdownVerdict::Allow,
            "a foreign daemon id is no claim"
        );
    }

    #[test]
    fn host_children_join_the_ancestry_set_and_an_unreadable_host_fails_closed() {
        use remuda_core::session_operations::{
            Error, Identity, Lifecycle, Observation, ObservationCut, Unavailable,
        };
        let observed = |lifecycle, pid| {
            Ok(Observation {
                identity: Identity {
                    host: Some([1; 16]),
                    id: "id".into(),
                    name: "agent".into(),
                    instance: "instance".into(),
                },
                lifecycle,
                cut: ObservationCut::Host { revision: 1 },
                size: remuda_core::Size::new(80, 24),
                pid,
                output_version: None,
                idle: Duration::ZERO,
                output_idle: Duration::ZERO,
                human_idle: None,
                mouse: remuda_core::agent::MouseState::default(),
                attached: false,
                closing: false,
                program_status: None,
                program_title: None,
                program_status_age_ms: None,
                host_build: Some("test-host".into()),
                attach_generation: None,
            })
        };
        let pids = super::hosted_child_pids([
            (
                "running".to_owned(),
                observed(Lifecycle::Running, Some(700)),
            ),
            (
                "exited".to_owned(),
                observed(Lifecycle::Exited(None), Some(701)),
            ),
        ])
        .unwrap();
        assert_eq!(
            pids,
            vec![700],
            "only running host children identify a caller"
        );
        let error = super::hosted_child_pids([(
            "gone".to_owned(),
            Err(Error::Unavailable(Unavailable::Transport)),
        )])
        .unwrap_err();
        assert!(error.contains("hosted session gone"), "{error}");
        let error =
            super::hosted_child_pids([("pidless".to_owned(), observed(Lifecycle::Running, None))])
                .unwrap_err();
        assert!(error.contains("no child process ID"), "{error}");
        let verdict = shutdown_verdict(shutdown_input(
            shutdown_claims(None, None, None, None),
            ShutdownPeer::Error(error),
            false,
        ));
        assert!(matches!(
            verdict,
            ShutdownVerdict::Refuse(ShutdownRefusal::Unverifiable(_))
        ));
    }

    #[test]
    fn shutdown_handler_seam_skips_identity_reads_and_routes_verdict() {
        let mut classifier_calls = 0;
        let verdict = shutdown_verdict_with_classifier(
            true,
            shutdown_claims(Some("42"), Some("sid"), None, Some("known")),
            || {
                classifier_calls += 1;
                ShutdownPeer::Ancestry(Ancestry::Inside)
            },
        );
        assert_eq!(verdict, ShutdownVerdict::Allow);
        assert_eq!(classifier_calls, 0);

        let claim_refusal = shutdown_verdict_with_classifier(
            false,
            shutdown_claims(Some("42"), Some("sid"), None, Some("known")),
            || panic!("known-session refusal must precede peer reads"),
        );
        assert_eq!(
            claim_refusal,
            ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("known".into()))
        );

        let daemon_claim_refusal = shutdown_verdict_with_classifier(
            false,
            shutdown_claims(Some("42"), Some("stale"), None, None),
            || panic!("daemon-id plus stale session id must precede peer reads"),
        );
        assert_eq!(
            daemon_claim_refusal,
            ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("stale".into()))
        );
    }

    #[test]
    fn shutdown_handler_refuses_unverifiable_peers_without_side_effects() {
        let scratch_dir = std::env::temp_dir().join(format!(
            "r{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&scratch_dir).expect("create shutdown refusal test runtime");
        let socket_path = super::socket_path_in(&scratch_dir, "x");
        let listener = crate::ipc::listen(&socket_path).expect("listen for shutdown refusal test");
        let shutdown_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_calls = Arc::clone(&shutdown_calls);
        let server = std::thread::spawn(move || {
            let peers = [
                ShutdownPeer::Ancestry(Ancestry::Unreadable {
                    pid: 7,
                    error: std::io::Error::other("denied"),
                }),
                ShutdownPeer::Unavailable,
                ShutdownPeer::Error("credential lookup failed".into()),
            ];
            for peer in peers {
                let stream = listener.accept().expect("accept shutdown refusal client");
                let verdict = shutdown_verdict_with_classifier(
                    false,
                    shutdown_claims(None, None, None, None),
                    || peer,
                );
                finish_shutdown_verdict(
                    verdict,
                    |reason| super::refuse_shutdown(&stream, reason),
                    || {
                        server_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        super::reply(&stream, &Response::Ok)
                    },
                )
                .expect("respond to shutdown refusal client");
            }
        });

        let expected = [
            "cannot stop this daemon: cannot verify requester (pid 7: denied)",
            "cannot stop this daemon: cannot read requester identity (peer process ID unavailable)",
            "cannot stop this daemon: cannot read requester identity (credential lookup failed)",
        ];
        for message in expected {
            let response = read_adapter_response(&socket_path);
            assert_eq!(response, Response::error(message));
        }
        server.join().expect("join shutdown refusal server");
        assert_eq!(shutdown_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        #[cfg(unix)]
        let _ = std::fs::remove_file(socket_path);
        let _ = std::fs::remove_dir_all(scratch_dir);
    }

    #[test]
    fn refuse_hosted_shutdown_is_the_response_adapter() {
        let scratch_dir = std::env::temp_dir().join(format!(
            "r{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&scratch_dir).expect("create refusal adapter test runtime");
        let socket_path = super::socket_path_in(&scratch_dir, "x");
        let listener = crate::ipc::listen(&socket_path).expect("listen for refusal adapter test");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept refusal adapter client");
            let mut shutdown_called = false;
            finish_shutdown_verdict(
                ShutdownVerdict::Refuse(ShutdownRefusal::Hosted("session process ancestry".into())),
                |reason| match reason {
                    ShutdownRefusal::Hosted(identity) => {
                        super::refuse_hosted_shutdown(&stream, identity)
                    }
                    ShutdownRefusal::Unverifiable(_) => {
                        panic!("hosted refusal test received an unverifiable refusal")
                    }
                },
                || {
                    shutdown_called = true;
                    Ok(())
                },
            )
            .expect("send refusal through the production adapter");
            assert!(!shutdown_called);
        });
        let response = read_adapter_response(&socket_path);
        assert_eq!(
            response,
            Response::error(
                "cannot stop this daemon from one of its own sessions (session process ancestry)"
            )
        );
        server.join().expect("join refusal adapter server");
        #[cfg(unix)]
        let _ = std::fs::remove_file(socket_path);
        let _ = std::fs::remove_dir_all(scratch_dir);
    }

    #[test]
    fn queued_input_drain_returns_while_the_key_sender_is_still_open() {
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(b"queued".to_vec()).unwrap();
        let dropped = std::sync::atomic::AtomicUsize::new(3);
        let started = std::time::Instant::now();

        assert_eq!(drain_queued_attach_input(&receiver, &dropped), 9);
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(sender.send(b"later".to_vec()).is_ok());
    }

    #[test]
    fn paste_cleanup_ignores_queued_bytes_until_the_write_starts() {
        let state = Arc::new(Mutex::new(PasteCleanupState::default()));
        let on_start = paste_write_started_callback(Arc::clone(&state), b"\x1b[200~paste");
        assert!(!state.lock().unwrap().is_open());
        on_start();
        assert!(state.lock().unwrap().is_open());
    }

    #[test]
    fn paste_cleanup_closes_only_an_unmatched_attempted_opener() {
        let mut state = PasteCleanupState::default();
        state.observe_attempt(b"before\x1b[200~paste");
        let mut sent = Vec::new();
        assert!(attempt_paste_cleanup(&mut state, |bytes, _| {
            sent.extend_from_slice(bytes);
            Ok(())
        }));
        assert_eq!(sent, b"\x1b[201~");

        state.observe_attempt(b"\x1b[200~paste\x1b[201~");
        sent.clear();
        assert!(!attempt_paste_cleanup(&mut state, |bytes, _| {
            sent.extend_from_slice(bytes);
            Ok(())
        }));
        assert!(sent.is_empty());

        let mut empty = PasteCleanupState::default();
        assert!(!attempt_paste_cleanup(&mut empty, |bytes, _| {
            sent.extend_from_slice(bytes);
            Ok(())
        }));
    }

    #[test]
    fn paste_cleanup_tracks_markers_split_across_attempts() {
        let mut state = PasteCleanupState::default();
        state.observe_attempt(b"\x1b[20");
        state.observe_attempt(b"0~body\x1b[201");
        assert!(state.is_open());
        state.observe_attempt(b"~");
        assert!(!state.is_open());
    }

    #[test]
    fn stalled_paste_cleanup_is_bounded_and_traced_as_undelivered() {
        let mut state = PasteCleanupState::default();
        state.observe_attempt(b"\x1b[200~");
        let started = std::time::Instant::now();
        assert!(!attempt_paste_cleanup(&mut state, |_, cancelled| {
            while !cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(AgentError::Attached)
        }));
        assert!(started.elapsed() < Duration::from_millis(250));
        assert_eq!(
            paste_cleanup_trace("alpha", "write timeout", 12, false),
            "session=alpha reason=write timeout bytes_dropped=12 cleanup not delivered"
        );
    }

    #[test]
    fn auto_listener_uses_detected_address_for_bind_and_advertisement() {
        let detected = "192.168.1.20:7441".parse().unwrap();
        let (bind_addr, advertise_addr) =
            auto_listener_addresses(|| Ok(detected)).expect("injected private address");
        assert_eq!(bind_addr, detected);
        assert_eq!(advertise_addr, detected);
    }

    #[test]
    fn auto_listener_recheck_detects_ip_changes_with_an_injected_detector() {
        let current = "192.168.1.20".parse().unwrap();
        let changed = "192.168.1.21:7441".parse().unwrap();
        assert!(auto_listener_ip_changed(current, || Ok(changed)));
        assert!(!auto_listener_ip_changed(current, || Ok(
            "192.168.1.20:7441".parse().unwrap()
        )));
        assert!(!auto_listener_ip_changed(current, || {
            Err(crate::net::advertise_addr::NoLanAddr { candidate: None })
        }));
    }

    #[cfg(not(windows))]
    #[test]
    fn listener_keeps_serving_and_retries_after_endpoint_publication_failure() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("127.0.0.1:0")));
        let mut registry = crate::cluster::load_registry().unwrap();
        registry.authorized_nodes[0].version = u64::MAX;
        crate::cluster::save_registry(&registry).unwrap();
        let task = ListenerTask::start(&environment.socket_path());
        let address = bound_listener_status(&task);
        let _connection = connect_listener(address, Duration::from_secs(5)).unwrap();
        assert_eq!(crate::cluster::load_registry().unwrap(), registry);
        registry.authorized_nodes[0].version = 1;
        crate::cluster::save_registry(&registry).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let current = crate::cluster::load_registry().unwrap();
            if current.authorized_nodes[0].endpoint == Some(address.to_string()) {
                assert_eq!(current.authorized_nodes[0].version, 2);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "publication did not retry"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn auto_listener_retries_until_private_address_is_available() {
        use std::net::{Ipv4Addr, SocketAddr};
        use std::sync::atomic::{AtomicBool, Ordering};

        let environment = ListenerTaskEnvironment::new(Some(auto_listener_config()));
        let available = Arc::new(AtomicBool::new(false));
        let detector_available = Arc::clone(&available);
        let detector: AutoAddressDetector = Arc::new(move || {
            if detector_available.load(Ordering::Acquire) {
                Ok(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))
            } else {
                Err(crate::net::advertise_addr::NoLanAddr { candidate: None })
            }
        });
        let task = ListenerTask::start_with_detector(&environment.socket_path(), detector);

        match task.status() {
            ListenerStatus::WaitingForLan(reason) => {
                assert!(reason.contains("no private LAN address found"), "{reason}");
                assert!(
                    reason.contains("Next: remuda cluster listen --bind IP"),
                    "{reason}"
                );
            }
            status => panic!("Auto listener should wait for a private address: {status:?}"),
        }
        available.store(true, Ordering::Release);

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match task.status() {
                ListenerStatus::On {
                    addr, auto: true, ..
                } if addr.ip() == Ipv4Addr::LOCALHOST => break,
                ListenerStatus::Failed(reason) => {
                    panic!("Auto listener failed while waiting for LAN: {reason}")
                }
                _ if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => panic!("Auto listener did not bind after address appeared: {status:?}"),
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn auto_listener_keeps_running_during_address_loss_then_rebinds() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let environment = ListenerTaskEnvironment::new(Some(auto_listener_config()));
        let phase = Arc::new(AtomicUsize::new(0));
        let detector_phase = Arc::clone(&phase);
        let detector_calls = Arc::new(AtomicUsize::new(0));
        let detector_call_count = Arc::clone(&detector_calls);
        let detector: AutoAddressDetector = Arc::new(move || {
            detector_call_count.fetch_add(1, Ordering::AcqRel);
            match detector_phase.load(Ordering::Acquire) {
                0 => Ok(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)),
                1 => Err(crate::net::advertise_addr::NoLanAddr { candidate: None }),
                _ => Ok(SocketAddr::new(
                    IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                    0,
                )),
            }
        });
        let task = ListenerTask::start_with_detector(&environment.socket_path(), detector);
        let old_address = bound_auto_listener_status(&task);
        assert_eq!(old_address.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

        phase.store(1, Ordering::Release);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while detector_calls.load(Ordering::Acquire) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "detector was not rechecked"
            );
            assert!(
                !matches!(task.status(), ListenerStatus::Failed(_)),
                "listener failed when the detector lost its address: {:?}",
                task.status()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            matches!(
                task.status(),
                ListenerStatus::On { addr, auto: true, .. } if addr == old_address
            ),
            "listener should remain bound while the detector has no address: {:?}",
            task.status()
        );

        phase.store(2, Ordering::Release);
        let recovery_deadline = std::time::Instant::now() + Duration::from_secs(10);
        let new_address = loop {
            match task.status() {
                ListenerStatus::On {
                    addr, auto: true, ..
                } if addr.ip() == IpAddr::V6(std::net::Ipv6Addr::LOCALHOST) => break addr,
                ListenerStatus::Failed(reason) => {
                    panic!("Auto listener failed before the address returned: {reason}")
                }
                _ if std::time::Instant::now() < recovery_deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => panic!("Auto listener did not rebind after recovery: {status:?}"),
            }
        };
        assert_ne!(new_address, old_address);
    }

    #[cfg(not(windows))]
    #[test]
    fn auto_listener_does_not_bind_without_an_eligible_private_address() {
        use std::net::IpAddr;

        let candidates = [
            Some("8.8.8.8".parse::<IpAddr>().unwrap()),
            Some("100.64.0.1".parse().unwrap()),
            None,
        ];
        for candidate in candidates {
            let environment = ListenerTaskEnvironment::new(Some(auto_listener_config()));
            let detector: AutoAddressDetector =
                Arc::new(move || Err(crate::net::advertise_addr::NoLanAddr { candidate }));
            let task = ListenerTask::start_with_detector(&environment.socket_path(), detector);
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                match task.status() {
                    ListenerStatus::WaitingForLan(reason) => {
                        assert!(reason.contains("no private LAN address found"), "{reason}");
                        break;
                    }
                    ListenerStatus::Off if std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    status => {
                        panic!("ineligible candidate unexpectedly bound a listener: {status:?}")
                    }
                }
            }
        }
    }

    // D2 ListenerTask socket tests are skipped on Windows until identity storage #348 lands.
    #[cfg(not(windows))]
    struct ListenerTaskEnvironment {
        _lock: MutexGuard<'static, ()>,
        root: std::path::PathBuf,
        old_home: Option<std::ffi::OsString>,
        old_state: Option<std::ffi::OsString>,
        old_local_app_data: Option<std::ffi::OsString>,
        old_user_profile: Option<std::ffi::OsString>,
    }

    #[cfg(not(windows))]
    impl ListenerTaskEnvironment {
        fn new(config: Option<crate::cluster::listener_config::ListenerConfig>) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let lock = crate::PROCESS_ENV_TEST_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let root = std::env::temp_dir().join(format!(
                "remuda-listener-task-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).expect("create isolated listener task state");
            let home = root.join("home");
            let state = root.join("state");
            std::fs::create_dir(&home).expect("create isolated HOME");
            std::fs::create_dir(&state).expect("create isolated state home");
            let environment = Self {
                _lock: lock,
                root,
                old_home: std::env::var_os("HOME"),
                old_state: std::env::var_os("XDG_STATE_HOME"),
                old_local_app_data: std::env::var_os("LOCALAPPDATA"),
                old_user_profile: std::env::var_os("USERPROFILE"),
            };
            std::env::set_var("HOME", &home);
            std::env::set_var("XDG_STATE_HOME", &state);
            std::env::set_var("LOCALAPPDATA", &state);
            std::env::set_var("USERPROFILE", &home);
            crate::cluster::init().expect("initialize isolated cluster state");
            if let Some(config) = config {
                let cluster_dir = state.join("remuda/cluster");
                crate::cluster::listener_config::write_at(&cluster_dir, &config)
                    .expect("write isolated listener config");
            }
            environment
        }

        fn socket_path(&self) -> std::path::PathBuf {
            self.root.join("runtime/s")
        }
    }

    #[cfg(not(windows))]
    impl Drop for ListenerTaskEnvironment {
        fn drop(&mut self) {
            match self.old_home.take() {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match self.old_state.take() {
                Some(value) => std::env::set_var("XDG_STATE_HOME", value),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
            match self.old_local_app_data.take() {
                Some(value) => std::env::set_var("LOCALAPPDATA", value),
                None => std::env::remove_var("LOCALAPPDATA"),
            }
            match self.old_user_profile.take() {
                Some(value) => std::env::set_var("USERPROFILE", value),
                None => std::env::remove_var("USERPROFILE"),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[cfg(not(windows))]
    fn listener_config(bind: &str) -> crate::cluster::listener_config::ListenerConfig {
        use crate::cluster::listener_config::{ListenerBind, ListenerConfig};
        ListenerConfig {
            enabled: true,
            bind: ListenerBind::Explicit(bind.parse().expect("valid listener test address")),
            allow_public: false,
        }
    }

    #[cfg(not(windows))]
    fn auto_listener_config() -> crate::cluster::listener_config::ListenerConfig {
        use crate::cluster::listener_config::{ListenerBind, ListenerConfig};
        ListenerConfig {
            enabled: true,
            bind: ListenerBind::Auto,
            allow_public: false,
        }
    }

    #[cfg(not(windows))]
    fn bound_listener_status(task: &ListenerTask) -> std::net::SocketAddr {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match task.status() {
                ListenerStatus::On {
                    addr, auto: false, ..
                } => return addr,
                ListenerStatus::Off if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => panic!("expected an explicit listener to be on, got {status:?}"),
            }
        }
    }

    #[cfg(not(windows))]
    fn bound_auto_listener_status(task: &ListenerTask) -> std::net::SocketAddr {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            match task.status() {
                ListenerStatus::On {
                    addr, auto: true, ..
                } => return addr,
                ListenerStatus::Off if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => panic!("expected an auto listener to be on, got {status:?}"),
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn auto_listener_rebinds_when_injected_detected_ip_changes() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::sync::atomic::{AtomicBool, Ordering};

        let environment = ListenerTaskEnvironment::new(Some(auto_listener_config()));
        let changed = Arc::new(AtomicBool::new(false));
        let detector_changed = Arc::clone(&changed);
        let detector: AutoAddressDetector = Arc::new(move || {
            let ip = if detector_changed.load(Ordering::Acquire) {
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            } else {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            };
            Ok(SocketAddr::new(ip, 0))
        });
        let task = ListenerTask::start_with_detector(&environment.socket_path(), detector);
        let old_address = bound_auto_listener_status(&task);
        assert_eq!(old_address.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

        let (identity, before) = crate::cluster::nodes().unwrap().unwrap();
        let own_before = before
            .authorized_nodes
            .iter()
            .find(|entry| entry.node_fp == identity.node_fp)
            .unwrap()
            .clone();
        assert_eq!(own_before.endpoint, Some(old_address.to_string()));

        changed.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let new_address = loop {
            match task.status() {
                ListenerStatus::On {
                    addr, auto: true, ..
                } if addr.ip() == IpAddr::V6(std::net::Ipv6Addr::LOCALHOST) => {
                    break addr;
                }
                ListenerStatus::On { .. } if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => panic!("listener did not rebind to the changed address: {status:?}"),
            }
        };
        assert!(connect_listener(old_address, Duration::from_millis(200)).is_err());
        let _connection = connect_listener(new_address, Duration::from_secs(15))
            .expect("rebound listener accepts TCP");
        let (_, after) = crate::cluster::nodes().unwrap().unwrap();
        let mut expected = own_before;
        expected.endpoint = Some(new_address.to_string());
        expected.version += 1;
        assert_eq!(after.authorized_nodes, vec![expected]);
    }

    #[cfg(not(windows))]
    #[test]
    #[allow(clippy::disallowed_types)]
    fn auto_listener_rebind_keeps_replay_window_for_duplicate_request() {
        use remuda_core::WallClock;
        use std::io::{BufRead, BufReader, Write};
        use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
        use std::sync::atomic::{AtomicBool, Ordering};

        fn send_status(address: SocketAddr, body: &[u8]) -> u16 {
            let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))
                .expect("connect to auto listener");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(
                stream,
                "POST /cluster HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
            let mut status = String::new();
            BufReader::new(stream).read_line(&mut status).unwrap();
            status
                .split_whitespace()
                .nth(1)
                .expect("HTTP status code")
                .parse()
                .unwrap()
        }

        let environment = ListenerTaskEnvironment::new(Some(auto_listener_config()));
        let changed = Arc::new(AtomicBool::new(false));
        let detector_changed = Arc::clone(&changed);
        let detector: AutoAddressDetector = Arc::new(move || {
            let ip = if detector_changed.load(Ordering::Acquire) {
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            } else {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            };
            Ok(SocketAddr::new(ip, 0))
        });
        let task = ListenerTask::start_with_detector(&environment.socket_path(), detector);
        let old_address = bound_auto_listener_status(&task);
        let (identity, _) = crate::cluster::nodes()
            .unwrap()
            .expect("initialized local cluster identity");
        let peer = crate::noise::builder("Noise_IK_25519_ChaChaPoly_SHA256".parse().unwrap())
            .generate_keypair()
            .unwrap();
        let payload = br#"{"join":{"token":"invalid"}}"#;
        let sealed = crate::net::frame::seal_request(
            &peer.private,
            &identity.static_pubkey,
            crate::SystemWallClock::new().unix_seconds() as i64,
            payload,
        )
        .unwrap();
        let first_status = send_status(old_address, &sealed.message);
        assert_ne!(first_status, 409, "first request must not be a replay");

        changed.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let new_address = loop {
            match task.status() {
                ListenerStatus::On {
                    addr, auto: true, ..
                } if addr.ip() == IpAddr::V6(std::net::Ipv6Addr::LOCALHOST) => break addr,
                ListenerStatus::On { .. } if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => panic!("listener did not rebind to changed address: {status:?}"),
            }
        };
        assert_eq!(
            send_status(new_address, &sealed.message),
            409,
            "a request replayed across auto rebind must be refused"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn auto_listener_does_not_rebind_when_injected_detected_ip_is_unchanged() {
        use std::net::{Ipv4Addr, SocketAddr};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let environment = ListenerTaskEnvironment::new(Some(auto_listener_config()));
        let detector_calls = Arc::new(AtomicUsize::new(0));
        let detector_call_count = Arc::clone(&detector_calls);
        let detector: AutoAddressDetector = Arc::new(move || {
            detector_call_count.fetch_add(1, Ordering::AcqRel);
            Ok(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))
        });
        let task = ListenerTask::start_with_detector(&environment.socket_path(), detector);
        let original_address = bound_auto_listener_status(&task);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while detector_calls.load(Ordering::Acquire) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "auto listener did not recheck the injected address"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(250));

        match task.status() {
            ListenerStatus::On {
                addr, auto: true, ..
            } => {
                assert_eq!(
                    addr, original_address,
                    "unchanged IP caused a listener rebind"
                );
            }
            status => panic!("unchanged IP stopped the auto listener: {status:?}"),
        }
        let _connection = connect_listener(original_address, Duration::from_secs(15))
            .expect("unchanged listener accepts TCP");
    }

    #[cfg(not(windows))]
    #[allow(clippy::disallowed_types)]
    fn connect_listener(
        address: std::net::SocketAddr,
        timeout: Duration,
    ) -> std::io::Result<std::net::TcpStream> {
        std::net::TcpStream::connect_timeout(&address, timeout)
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn listener_task_is_off_without_config() {
        let environment = ListenerTaskEnvironment::new(None);
        let task = ListenerTask::start(&environment.socket_path());
        assert_eq!(task.status(), ListenerStatus::Off);
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn listener_task_accepts_loopback_ephemeral_port_and_reports_status() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("127.0.0.1:0")));
        let task = ListenerTask::start(&environment.socket_path());
        let address = bound_listener_status(&task);
        assert_ne!(
            address.port(),
            0,
            "status reports the selected ephemeral port"
        );
        let _connection =
            connect_listener(address, Duration::from_secs(15)).expect("listener accepts TCP");
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    #[allow(clippy::disallowed_types)]
    fn listener_task_drop_closes_its_listener_port() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("127.0.0.1:0")));
        let task = ListenerTask::start(&environment.socket_path());
        let address = bound_listener_status(&task);
        let connection =
            connect_listener(address, Duration::from_secs(15)).expect("listener accepts TCP");
        drop(connection);
        drop(task);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match std::net::TcpStream::connect_timeout(&address, Duration::from_secs(15)) {
                Err(_) => break,
                Ok(connection) => {
                    drop(connection);
                    assert!(
                        std::time::Instant::now() < deadline,
                        "listener stayed open after Drop"
                    );
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn second_daemon_reports_listener_hosted_by_another_daemon() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("127.0.0.1:0")));
        let first = ListenerTask::start(&environment.socket_path());
        let first_address = bound_listener_status(&first);
        let second = ListenerTask::start(&environment.socket_path().with_file_name("s2"));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match second.status() {
                ListenerStatus::Failed(reason) => {
                    assert!(reason.contains("hosted by another daemon"));
                    break;
                }
                ListenerStatus::Off if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                status => {
                    panic!("expected the second listener host to lose the lock, got {status:?}")
                }
            }
        }
        let _connection =
            connect_listener(first_address, Duration::from_secs(15)).expect("listener accepts TCP");
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn listener_task_reports_bind_failure_as_failed_status() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("192.0.2.1:7441")));
        let task = ListenerTask::start(&environment.socket_path());
        match wait_for_listener_terminal_status(&task) {
            ListenerStatus::Failed(reason) => assert!(!reason.is_empty()),
            status => panic!("expected a bind failure status, got {status:?}"),
        }
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn listener_task_refuses_wildcard_without_public_opt_in() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("0.0.0.0:0")));
        let task = ListenerTask::start(&environment.socket_path());
        match wait_for_listener_terminal_status(&task) {
            ListenerStatus::Failed(reason) => assert!(
                reason.contains("wildcard listener bind requires explicit public-bind opt-in"),
                "wildcard bind should explain the required opt-in: {reason}"
            ),
            status => panic!("expected wildcard bind rejection, got {status:?}"),
        }
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn listener_task_refuses_public_specific_bind_without_public_opt_in() {
        for bind in ["8.8.8.8:0", "169.254.1.2:0", "[fe80::1]:0"] {
            let environment = ListenerTaskEnvironment::new(Some(listener_config(bind)));
            let task = ListenerTask::start(&environment.socket_path());
            match wait_for_listener_terminal_status(&task) {
                ListenerStatus::Failed(reason) => assert_eq!(
                    reason,
                    "validate cluster listener bind: non-private listener bind requires explicit allow_public opt-in",
                    "non-private specific bind {bind} should be refused by policy before bind"
                ),
                status => panic!("expected public bind rejection for {bind}, got {status:?}"),
            }
        }
    }

    // Windows test-windows is blocked by identity storage hardening tracked in #348.
    #[cfg(not(windows))]
    #[test]
    fn listener_task_retries_host_lock_after_first_daemon_drops_it() {
        let environment = ListenerTaskEnvironment::new(Some(listener_config("127.0.0.1:0")));
        let first = ListenerTask::start(&environment.socket_path());
        let _first_address = bound_listener_status(&first);
        let second = ListenerTask::start_with_retry_interval(
            &environment.socket_path().with_file_name("s2"),
            Duration::from_millis(25),
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match second.status() {
                ListenerStatus::Failed(reason) if reason.contains("hosted by another daemon") => {
                    break
                }
                ListenerStatus::On { .. } => {
                    panic!("second listener acquired the host lock before the first dropped it")
                }
                ListenerStatus::Off if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                status => panic!("expected a transient hosted status, got {status:?}"),
            }
        }

        drop(first);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match second.status() {
                ListenerStatus::On {
                    addr, auto: false, ..
                } => {
                    assert_ne!(addr.port(), 0);
                    let _connection = connect_listener(addr, Duration::from_secs(15))
                        .expect("listener accepts TCP");
                    break;
                }
                ListenerStatus::Failed(reason)
                    if reason.contains("hosted by another daemon")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                status => panic!("expected listener to recover after lock release, got {status:?}"),
            }
        }
    }

    #[cfg(not(windows))]
    fn wait_for_listener_terminal_status(task: &ListenerTask) -> ListenerStatus {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let status = task.status();
            if !matches!(status, ListenerStatus::Off) {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "listener startup timed out"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn sync_concurrency_is_bounded() {
        let _lock = SYNC_PERMIT_TEST_LOCK.lock().unwrap();
        let mut permits: Vec<_> = (0..MAX_CONCURRENT_SYNCS)
            .map(|_| SyncPermit::acquire().expect("permit within sync capacity"))
            .collect();
        assert!(
            SyncPermit::acquire().is_none(),
            "excess Sync must be refused"
        );
        drop(permits.pop());
        let reusable = SyncPermit::acquire().expect("a released slot must be reusable");
        drop(reusable);
        drop(permits);
    }

    #[test]
    fn daemon_sync_capacity_refusal_is_typed_on_wire() {
        let _lock = SYNC_PERMIT_TEST_LOCK.lock().unwrap();
        let permits: Vec<_> = (0..MAX_CONCURRENT_SYNCS)
            .map(|_| SyncPermit::acquire().expect("fill daemon Sync capacity"))
            .collect();
        let response = match acquire_sync_permit() {
            Ok(_) => panic!("over-cap Sync must be refused"),
            Err(response) => response,
        };
        assert_eq!(response, Response::SyncAtCapacity);
        let mut wire = serde_json::to_vec(&response).expect("serialize protocol response");
        wire.push(b'\n');
        let decoded: Response =
            serde_json::from_slice(&wire[..wire.len() - 1]).expect("decode daemon response frame");
        assert_eq!(decoded, Response::SyncAtCapacity);
        drop(permits);
    }

    #[test]
    fn attach_input_does_not_replay_after_terminal_write_error_and_has_a_human_notice() {
        let mut attempts = 0;
        let result = forward_attach_input(
            || {
                attempts += 1;
                Err(AgentError::Io("injected partial write failure".into()))
            },
            || false,
        );
        assert!(matches!(result, Err(AgentError::Io(_))));
        assert_eq!(
            attempts, 1,
            "a possibly partial write must never be replayed"
        );
        assert!(ATTACH_INPUT_FAILURE_NOTICE.contains("input stopped"));
        assert!(ATTACH_INPUT_FAILURE_NOTICE.contains("may have been delivered"));
        let mut notice = Vec::new();
        report_attach_input_failure(&mut notice).unwrap();
        assert_eq!(notice, ATTACH_INPUT_FAILURE_NOTICE.as_bytes());
    }

    #[test]
    fn attach_input_retries_busy_only_until_the_original_buffer_is_accepted() {
        let mut attempts = 0;
        let result = forward_attach_input(
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(AgentError::Busy)
                } else {
                    Ok(())
                }
            },
            || false,
        );
        assert!(result.is_ok());
        assert_eq!(attempts, 2);
    }

    #[test]
    fn anti_entropy_worker_stops_and_joins_on_shutdown() {
        let syncs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = syncs.clone();
        let task = super::AntiEntropyTask::start_with(
            Duration::from_millis(10),
            || {},
            move || {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(25));
        task.stop_and_join();
        assert!(task.is_joined());
        let count_when_joined = syncs.load(std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(
            syncs.load(std::sync::atomic::Ordering::SeqCst),
            count_when_joined,
            "periodic sync callback ran after shutdown joined its worker"
        );
    }

    #[test]
    fn android_runtime_base_uses_termux_temp_dir_when_xdg_is_unset() {
        assert_eq!(
            runtime_base_for(
                true,
                None,
                Path::new("/data/data/com.termux/files/usr/tmp"),
                "nobody",
            ),
            Path::new("/data/data/com.termux/files/usr/tmp")
        );
    }

    #[test]
    fn android_runtime_base_prefers_xdg_runtime_dir() {
        assert_eq!(
            runtime_base_for(
                true,
                Some(OsStr::new("/run/user/1000")),
                Path::new("/data/data/com.termux/files/usr/tmp"),
                "nobody",
            ),
            Path::new("/run/user/1000")
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_android_runtime_base_keeps_the_per_user_tmp_path() {
        assert_eq!(
            runtime_base_for(false, None, Path::new("/termux/tmp"), "jeongsoo"),
            Path::new("/tmp/remuda-jeongsoo")
        );
    }

    #[cfg(unix)]
    fn socket_test_dir(label: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "remuda-socket-policy-{}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn split_lock_alias_refuses_legacy_file_and_different_state_root() {
        let dir = socket_test_dir("split-lock");
        let alias = dir.join("daemon.sock.lock");
        let target = dir.join("daemon.lock");
        std::fs::write(&alias, "legacy lock").unwrap();
        assert!(super::check_split_lock_alias(&alias, &target).is_err());
        assert_eq!(std::fs::read_to_string(&alias).unwrap(), "legacy lock");
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(dir.join("other.lock"), &alias).unwrap();
        assert!(super::check_split_lock_alias(&alias, &target).is_err());
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        super::check_split_lock_alias(&alias, &target).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn user_socket_parent_is_validated_without_changing_its_mode() {
        use super::prepare_socket_path;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let root = socket_test_dir("custom-parent");
        let runtime = root.join("runtime");
        let custom = root.join("chosen");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::set_permissions(&custom, std::fs::Permissions::from_mode(0o755)).unwrap();
        let before = std::fs::metadata(&custom).unwrap().mode() & 0o7777;

        prepare_socket_path(&custom.join("X.sock"), Some(&runtime)).unwrap();

        assert_eq!(std::fs::metadata(&custom).unwrap().mode() & 0o7777, before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn nested_socket_name_keeps_the_managed_runtime_directory_private() {
        use super::prepare_socket_path;
        use std::os::unix::fs::PermissionsExt;

        let root = socket_test_dir("nested-name");
        let runtime = root.join("runtime");
        let socket = runtime.join("remuda/sub/X.sock");

        prepare_socket_path(&socket, Some(&runtime)).unwrap();

        assert_eq!(
            std::fs::metadata(runtime.join("remuda"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn writable_socket_directory_is_refused() {
        use super::validate_socket_directory;
        use std::os::unix::fs::PermissionsExt;

        let path = socket_test_dir("writable-leaf");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).unwrap();
        let uid = unsafe { libc::geteuid() };

        let error = validate_socket_directory(&path, uid, true).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("group- or world-writable"));
        std::fs::remove_dir_all(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn writable_runtime_base_is_refused_before_managed_directory_creation() {
        use super::prepare_socket_path;
        use std::os::unix::fs::PermissionsExt;

        let root = socket_test_dir("writable-base");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
        let error = prepare_socket_path(&root.join("remuda/s.sock"), Some(&root)).unwrap_err();

        assert!(error.to_string().contains("group- or world-writable"));
        assert!(!root.join("remuda").exists());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn foreign_owned_base_is_refused() {
        use super::validate_socket_directory;

        let path = socket_test_dir("foreign-base");
        let uid = unsafe { libc::geteuid() };

        let error = validate_socket_directory(&path, uid.wrapping_add(1), false).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("owned by uid"));
        std::fs::remove_dir_all(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_socket_directory_has_a_specific_refusal_message() {
        use super::validate_socket_directory;

        let root = socket_test_dir("symlink");
        let target = root.join("target");
        let link = root.join("link");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let uid = unsafe { libc::geteuid() };

        let error = validate_socket_directory(&link, uid, true).unwrap_err();

        assert!(error.to_string().contains("is a symlink; refusing"));
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn non_android_windows_runtime_base_keeps_the_per_user_pipe_prefix() {
        assert_eq!(
            runtime_base_for(false, None, Path::new(r"C:\Temp"), "jeongsoo"),
            Path::new(r"\\remuda\jeongsoo")
        );
    }

    fn cell(text: &str, fg: Color) -> StyledCell {
        StyledCell {
            text: text.to_string(),
            fg,
            ..Default::default()
        }
    }

    /// [MEASURED] A real screen collapses to a fraction of the per-cell wire
    /// size — the fix for the 113x multiplier steps/020 introduced. See
    /// steps/022.
    #[test]
    fn collapsing_to_runs_shrinks_the_wire_size_a_real_screen_produces() {
        // 80x24: one coloured prompt-shaped run of text on row 0, everything
        // else default — the realistic case this fix targets, a handful of
        // style runs per row, not one independent style per cell.
        let mut row0: Vec<StyledCell> = Vec::new();
        for c in "user@host".chars() {
            row0.push(cell(&c.to_string(), Color::Idx(2)));
        }
        row0.push(cell(":", Color::Default));
        for c in "~/project".chars() {
            row0.push(cell(&c.to_string(), Color::Idx(4)));
        }
        while row0.len() < 80 {
            row0.push(cell(" ", Color::Default));
        }
        let mut screen: Vec<Vec<StyledCell>> = vec![row0];
        for _ in 1..24 {
            screen.push(vec![cell(" ", Color::Default); 80]);
        }

        let per_cell_bytes = serde_json::to_string(&screen).unwrap().len();
        let runs: Vec<_> = screen.iter().map(|r| collapse_runs(r)).collect();
        let run_bytes = serde_json::to_string(&runs).unwrap().len();

        assert!(
            run_bytes * 10 < per_cell_bytes,
            "expected at least a 10x reduction, got {per_cell_bytes} -> {run_bytes}"
        );
    }

    #[test]
    fn a_shell_the_person_already_chose_is_never_second_guessed() {
        assert_eq!(
            shell_or_default(Some("/usr/bin/fish".into())),
            "/usr/bin/fish"
        );
    }

    #[test]
    fn secret_answer_reader_rejects_a_wrong_id() {
        let mut frame = br#"{"SecretAnswer":{"id":8,"secret":"c2VjcmV0"}}"#.to_vec();
        frame.push(b'\n');
        let error = super::read_secret_answer_for(
            &mut frame.as_slice(),
            7,
            crate::pending::SECRET_PROMPT_TIMEOUT,
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn secret_answer_reader_preserves_the_refusal_reason() {
        use remuda_core::protocol::{Request, SecretAnswerRefusal};

        let answer = Request::SecretAnswer {
            id: 7,
            secret: None,
            refusal: Some(SecretAnswerRefusal::TooLong),
        };
        let mut frame = serde_json::to_vec(&answer).unwrap();
        frame.push(b'\n');

        assert_eq!(
            super::read_secret_answer_for(
                &mut frame.as_slice(),
                7,
                crate::pending::SECRET_PROMPT_TIMEOUT,
            )
            .unwrap(),
            (None, Some(SecretAnswerRefusal::TooLong))
        );
    }

    #[test]
    fn secret_answer_reader_rejects_an_oversized_frame() {
        let frame = vec![b' '; remuda_core::protocol::SECRET_ANSWER_MAX_FRAME_BYTES + 1];
        let error = super::read_secret_answer_for(
            &mut frame.as_slice(),
            7,
            crate::pending::SECRET_PROMPT_TIMEOUT,
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn secret_answer_reader_reports_eof() {
        let error =
            super::read_secret_answer_for(&mut &b""[..], 7, crate::pending::SECRET_PROMPT_TIMEOUT)
                .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn secret_answer_reader_times_out() {
        let error = super::read_secret_answer_until(&mut &b""[..], 7, std::time::Instant::now())
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[cfg(unix)]
    #[test]
    fn unix_with_no_shell_set_falls_back_to_sh() {
        assert_eq!(shell_or_default(None), "sh");
    }

    /// Runs the prefill rather than asserting its spelling: the failure this
    /// guards is a prompt naming a binary the machine does not have.
    #[cfg(windows)]
    #[test]
    fn the_windows_prefill_is_powershell_and_it_is_really_there() {
        let shell = shell_or_default(None);
        assert_eq!(shell, "powershell.exe");
        // `42` cannot appear in an echo of the question (PRINCIPLES §4).
        let out = std::process::Command::new(&shell)
            .args(["-NoProfile", "-Command", "Write-Output (6*7)"])
            .output()
            .expect("the prefilled shell must be runnable, not merely plausible");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");
    }
}
