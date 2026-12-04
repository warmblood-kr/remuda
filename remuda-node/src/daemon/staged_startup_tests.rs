//! Bounded startup publication regressions; no hooks exist in ordinary builds.

use super::*;
use crate::daemon::socket_publication::startup::{Boundary, Controls, Failure, Pause};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Not temp_dir(): macOS's long $TMPDIR would overflow the sun_path budget.
        let path = PathBuf::from("/tmp").join(format!(
            "r660-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
    fn public(&self) -> PathBuf {
        self.0.join("public")
    }
    fn entries(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_none_or(|e| e != "lock"))
            .collect()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use super::publication::{bind_staged, Imported, StagedError as SeamError};
type StartupResult = Result<Imported, SeamError>;

fn staged_startup_listener(path: &Path, controls: &Controls) -> StartupResult {
    bind_staged(path, controls)
}

struct Harness {
    deadline: Instant,
    reached: Receiver<PathBuf>,
    release: Option<Sender<()>>,
    completion: Receiver<StartupResult>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Harness {
    fn start(path: PathBuf, boundary: Boundary, failure: Option<Failure>) -> Self {
        let deadline = Instant::now() + Duration::from_secs(10);
        let (reached_tx, reached) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (completed, completion) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let controls = Controls {
                pause: Some(Pause {
                    boundary,
                    reached: reached_tx,
                    release: release_rx,
                    deadline,
                }),
                failure,
                ..Controls::default()
            };
            let result = SocketLock::acquire(&path, None)
                .map_err(SeamError::from)
                .and_then(|_lock| staged_startup_listener(&path, &controls));
            let _ = completed.send(result);
        });
        Self {
            deadline,
            reached,
            release: Some(release),
            completion,
            worker: Some(worker),
        }
    }
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    fn reached(&self) -> PathBuf {
        self.reached.recv_timeout(self.remaining()).unwrap()
    }
    fn finish(&mut self) -> StartupResult {
        self.release.take().unwrap().send(()).unwrap();
        let result = self.completion.recv_timeout(self.remaining()).unwrap();
        self.worker.take().unwrap().join().unwrap();
        result
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if self.worker.is_some() && self.completion.recv_timeout(self.remaining()).is_ok() {
            let _ = self.worker.take().unwrap().join();
        }
    }
}

fn socket_fd(listener: &Listener) -> i32 {
    let Listener::UdSocket(socket) = listener;
    socket.as_fd().as_raw_fd()
}

fn assert_private_window(boundary: Boundary) {
    let scratch = Scratch::new();
    let public = scratch.public();
    assert_private_window_at(&scratch, public, boundary);
}

/// Private windows, final mode, renamed-route reply and CLOEXEC/blocking
/// contracts for a public path inside `scratch`.
fn assert_private_window_at(scratch: &Scratch, public: PathBuf, boundary: Boundary) {
    let mut harness = Harness::start(public.clone(), boundary, None);
    let staged = harness.reached();
    assert!(
        ipc::connect(&public).is_err(),
        "public endpoint accepts before publication"
    );
    assert_ne!(staged, public);
    let Imported {
        listener, owner, ..
    } = harness.finish().unwrap();
    assert!(owner.owns_path());
    assert_eq!(
        std::fs::symlink_metadata(&public).unwrap().mode() & 0o777,
        0o600
    );
    assert_eq!(
        scratch.entries().len(),
        1,
        "only the public leaf remains: {:?}",
        scratch.entries()
    );
    assert!(public.exists());
    let deadline = harness.deadline;
    let server = std::thread::spawn(move || {
        let Listener::UdSocket(ref socket) = listener;
        let mut poll = libc::pollfd {
            fd: socket.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            unsafe {
                libc::poll(
                    &mut poll,
                    1,
                    remaining.as_millis().min(i32::MAX as u128) as i32,
                )
            } > 0
        );
        // Accept is nonblocking; BSD-derived kernels let the accepted stream
        // inherit that, so the daemon's accept loop normalizes it to blocking
        // for request streams (daemon.rs `stream.set_nonblocking(false)`).
        assert_ne!(
            unsafe { libc::fcntl(socket_fd(&listener), libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
        let stream = listener.accept().unwrap();
        stream.set_nonblocking(false).unwrap();
        let Stream::UdSocket(ref socket) = stream;
        let raw = socket.as_fd().as_raw_fd();
        assert_ne!(
            unsafe { libc::fcntl(raw, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert_eq!(
            unsafe { libc::fcntl(raw, libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = libc::timeval {
            tv_sec: remaining.as_secs() as _,
            tv_usec: remaining.subsec_micros() as _,
        };
        for option in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
            assert_eq!(
                unsafe {
                    libc::setsockopt(
                        raw,
                        libc::SOL_SOCKET,
                        option,
                        (&timeout as *const libc::timeval).cast(),
                        std::mem::size_of_val(&timeout) as _,
                    )
                },
                0
            );
        }
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        assert!(matches!(
            read_request(&stream, &mut reader).unwrap(),
            Some(Request::Version)
        ));
        reply(
            &stream,
            &Response::Value(crate::distribution::BUILD_VERSION.into()),
        )
        .unwrap();
    });
    let response = crate::connection::local::request_with_timeout(
        &public,
        &Request::Version,
        harness.remaining(),
    )
    .unwrap();
    assert!(matches!(response, Response::Value(_)));
    server.join().unwrap();
    drop(owner);
    assert!(!public.exists());
}

#[test]
fn staged_startup_bound_window_is_private_and_renamed_route_replies() {
    assert_private_window(Boundary::Bound);
}
#[test]
fn staged_startup_listening_window_is_private_and_renamed_route_replies() {
    assert_private_window(Boundary::Listening);
}

#[test]
fn staged_startup_persistent_capture_failure_preserves_unknown_residue() {
    let scratch = Scratch::new();
    let mut harness = Harness::start(
        scratch.public(),
        Boundary::Bound,
        Some(Failure::CapturePersistent),
    );
    let staged = harness.reached();
    assert!(harness.finish().is_err());
    assert!(!scratch.public().exists());
    assert!(std::fs::symlink_metadata(staged)
        .unwrap()
        .file_type()
        .is_socket());
}

#[test]
fn staged_startup_capture_recovers_once() {
    let scratch = Scratch::new();
    let mut harness = Harness::start(
        scratch.public(),
        Boundary::Bound,
        Some(Failure::CaptureOnce),
    );
    harness.reached();
    let resources = harness.finish().unwrap();
    assert!(resources.owner.owns_path());
    drop(resources);
    assert!(scratch.entries().is_empty());
}

#[test]
fn staged_startup_rename_error_cleans_only_staging() {
    let scratch = Scratch::new();
    let mut harness = Harness::start(scratch.public(), Boundary::Listening, Some(Failure::Rename));
    harness.reached();
    assert!(harness.finish().is_err());
    assert!(scratch.entries().is_empty());
}

#[test]
fn staged_startup_later_failure_uses_terminal_published_cleanup() {
    let scratch = Scratch::new();
    let mut harness = Harness::start(
        scratch.public(),
        Boundary::Listening,
        Some(Failure::AfterPublish),
    );
    harness.reached();
    assert!(harness.finish().is_err());
    assert!(scratch.entries().is_empty());
}

fn replacement_preserved(kind: &str, staged_source: bool) {
    let scratch = Scratch::new();
    let mut harness = Harness::start(scratch.public(), Boundary::Listening, None);
    let leaf = harness.reached();
    let replacement = if staged_source {
        leaf
    } else {
        scratch.public()
    };
    let original = replacement.with_file_name("original");
    if staged_source {
        std::fs::rename(&replacement, &original).unwrap();
    }
    let socket = match kind {
        "socket" => Some(std::os::unix::net::UnixListener::bind(&replacement).unwrap()),
        "file" => {
            std::fs::write(&replacement, b"sentinel").unwrap();
            None
        }
        "symlink" => {
            std::os::unix::fs::symlink("missing-target", &replacement).unwrap();
            None
        }
        _ => unreachable!(),
    };
    let before = std::fs::symlink_metadata(&replacement).unwrap();
    assert!(harness.finish().is_err());
    let after = std::fs::symlink_metadata(&replacement).unwrap();
    assert_eq!(
        (before.dev(), before.ino(), before.mode()),
        (after.dev(), after.ino(), after.mode())
    );
    match kind {
        "file" => assert_eq!(std::fs::read(&replacement).unwrap(), b"sentinel"),
        "symlink" => assert_eq!(
            std::fs::read_link(&replacement).unwrap(),
            Path::new("missing-target")
        ),
        _ => {}
    }
    if staged_source {
        assert!(!scratch.public().exists());
    }
    drop(socket);
}

#[test]
fn staged_startup_preserves_replacement_socket() {
    replacement_preserved("socket", true);
}
#[test]
fn staged_startup_preserves_replacement_file() {
    replacement_preserved("file", true);
}
#[test]
fn staged_startup_preserves_replacement_symlink() {
    replacement_preserved("symlink", true);
}
#[test]
fn staged_startup_preserves_occupied_socket() {
    replacement_preserved("socket", false);
}
#[test]
fn staged_startup_preserves_occupied_file() {
    replacement_preserved("file", false);
}
#[test]
fn staged_startup_preserves_occupied_symlink() {
    replacement_preserved("symlink", false);
}

#[test]
fn staged_startup_over_budget_path_mutates_nothing() {
    use crate::connection::ipc::UNIX_SOCKET_PATH_LIMIT;
    let scratch = Scratch::new();
    // Public path sits exactly at the limit; the staging path (extra stage
    // component) cannot fit, so preflight must refuse before any mutation.
    let dir_len = UNIX_SOCKET_PATH_LIMIT - scratch.0.as_os_str().len() - "/".len() - "/p".len();
    let dir = scratch.0.join("d".repeat(dir_len));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let public = dir.join("p");
    assert_eq!(public.as_os_str().len(), UNIX_SOCKET_PATH_LIMIT);
    assert!(staged_startup_listener(&public, &Controls::default()).is_err());
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
}

fn open_with(
    scratch: &Scratch,
    failure: Failure,
) -> Result<
    crate::daemon::socket_publication::startup::Opened,
    crate::daemon::socket_publication::startup::OpenError,
> {
    let controls = Controls {
        failure: Some(failure),
        ..Controls::default()
    };
    crate::daemon::socket_publication::startup::open(&scratch.public(), &controls)
}

#[test]
fn staged_startup_failure_before_leaf_removes_only_the_empty_directory() {
    for failure in [Failure::StageOpen, Failure::Bind] {
        let scratch = Scratch::new();
        let error = open_with(&scratch, failure).err().unwrap();
        assert!(error.residue.is_empty(), "{failure:?}: {:?}", error.residue);
        assert!(scratch.entries().is_empty(), "{failure:?}");
    }
}

#[test]
fn staged_startup_clone_failure_removes_receipted_leaf_and_directory() {
    let scratch = Scratch::new();
    let error = open_with(&scratch, Failure::Clone).err().unwrap();
    assert!(error.residue.is_empty(), "{:?}", error.residue);
    assert!(scratch.entries().is_empty());
}

#[test]
fn staged_startup_persistent_capture_failure_reports_residue() {
    let scratch = Scratch::new();
    let error = open_with(&scratch, Failure::CapturePersistent)
        .err()
        .unwrap();
    assert!(error
        .residue
        .iter()
        .any(|r| r.contains("unreceipted socket")));
    assert!(error.residue.iter().any(|r| r.contains("not empty")));
    assert_eq!(scratch.entries().len(), 1);
}

#[test]
fn staged_startup_unlink_failure_after_publish_is_reported() {
    let scratch = Scratch::new();
    let error = open_with(&scratch, Failure::AfterPublishUnlink)
        .err()
        .unwrap();
    assert!(error
        .residue
        .iter()
        .any(|r| r.contains(scratch.public().to_str().unwrap())));
    assert!(std::fs::symlink_metadata(scratch.public())
        .unwrap()
        .file_type()
        .is_socket());
    assert_eq!(scratch.entries(), vec![scratch.public()]);
}

#[test]
fn staged_startup_post_commit_rmdir_failure_keeps_generation_active() {
    let scratch = Scratch::new();
    let opened = open_with(&scratch, Failure::PostCommitRmdir).ok().unwrap();
    assert!(opened
        .residue
        .iter()
        .any(|r| r.contains("staging directory")));
    assert!(ipc::connect(&scratch.public()).is_ok());
    assert_eq!(scratch.entries().len(), 2);
}

#[test]
fn staged_startup_import_failure_cleans_published_socket() {
    let scratch = Scratch::new();
    let controls = Controls {
        failure: Some(Failure::Import),
        ..Controls::default()
    };
    assert!(staged_startup_listener(&scratch.public(), &controls).is_err());
    assert!(scratch.entries().is_empty());
}

#[test]
fn staged_startup_unsupported_and_cross_device_preserve_occupied_destination() {
    for failure in [Failure::RenameUnsupported, Failure::RenameCrossDevice] {
        let scratch = Scratch::new();
        std::fs::write(scratch.public(), b"sentinel").unwrap();
        let error = open_with(&scratch, failure).err().unwrap();
        assert!(error.residue.is_empty(), "{failure:?}: {:?}", error.residue);
        assert_eq!(std::fs::read(scratch.public()).unwrap(), b"sentinel");
        assert_eq!(scratch.entries(), vec![scratch.public()], "{failure:?}");
    }
}

#[test]
fn staged_startup_finalizes_owner_mode_without_touching_umask() {
    for mode in [0o000, 0o500, 0o600] {
        let scratch = Scratch::new();
        let controls = Controls {
            directory_mode: Some(mode),
            ..Controls::default()
        };
        let opened = crate::daemon::socket_publication::startup::open(&scratch.public(), &controls)
            .map_err(|e| e.error)
            .unwrap_or_else(|e| panic!("mode {mode:o}: {e}"));
        assert!(opened.residue.is_empty(), "{:?}", opened.residue);
        assert_eq!(scratch.entries(), vec![scratch.public()]);
    }
}

#[test]
fn staged_startup_rejects_bad_leaf_before_any_mutation() {
    let scratch = Scratch::new();
    let nul = scratch.0.join("a\0b");
    let long = scratch.0.join("x".repeat(300));
    for public in [nul, long] {
        assert!(staged_startup_listener(&public, &Controls::default()).is_err());
        assert!(scratch.entries().is_empty());
    }
}

/// Staging path is `<dir>/.r660-<8hex>-<16hex>/s` = dir + 1 + 31 + 2 bytes.
fn exact_budget_dir(scratch: &Scratch, glyph: &str, slack: usize) -> PathBuf {
    use crate::connection::ipc::UNIX_SOCKET_PATH_LIMIT;
    let fixed =
        scratch.0.as_os_str().len() + "/".len() + "/.r660-00000000-0000000000000000/s".len();
    let room = UNIX_SOCKET_PATH_LIMIT + slack - fixed;
    let dir = scratch.0.join(format!(
        "{}{}",
        glyph.repeat(room / glyph.len()),
        "d".repeat(room % glyph.len())
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    dir
}

#[test]
fn staged_startup_exact_byte_budget_replies_and_one_over_is_refused() {
    for glyph in ["d", "é"] {
        let scratch = Scratch::new();
        // Nest the exact-budget directory so `scratch.entries()` sees only it.
        let dir = exact_budget_dir(&scratch, glyph, 0);
        let public = dir.join("p");
        let inner = Scratch(dir.clone());
        assert_private_window_at(&inner, public, Boundary::Listening);
        std::mem::forget(inner); // the outer scratch removes the tree
        let scratch_over = Scratch::new();
        let over = exact_budget_dir(&scratch_over, glyph, 1);
        let refused =
            crate::daemon::socket_publication::startup::open(&over.join("p"), &Controls::default());
        assert!(refused.is_err(), "{glyph}");
        assert!(std::fs::read_dir(&over).unwrap().next().is_none());
    }
}

#[test]
fn staged_startup_bound_checkpoint_failure_recovers_the_leaf() {
    let scratch = Scratch::new();
    let (reached, _seen) = mpsc::channel();
    let (_release_tx, release) = mpsc::channel::<()>();
    drop(_release_tx); // recv fails at once: a channel failure at the boundary
    let controls = Controls {
        pause: Some(Pause {
            boundary: Boundary::Bound,
            reached,
            release,
            deadline: Instant::now() + Duration::from_secs(5),
        }),
        ..Controls::default()
    };
    let error = crate::daemon::socket_publication::startup::open(&scratch.public(), &controls)
        .err()
        .unwrap();
    assert!(error.residue.is_empty(), "{:?}", error.residue);
    assert!(scratch.entries().is_empty());
}

#[test]
fn staged_startup_seam_keeps_failure_residue() {
    let scratch = Scratch::new();
    let controls = Controls {
        failure: Some(Failure::AfterPublishUnlink),
        ..Controls::default()
    };
    let error = staged_startup_listener(&scratch.public(), &controls)
        .err()
        .unwrap();
    assert!(error.residue.iter().any(|r| r.contains("published")));
}

#[test]
fn staged_startup_seam_keeps_post_commit_residue_with_listener() {
    let scratch = Scratch::new();
    let controls = Controls {
        failure: Some(Failure::PostCommitRmdir),
        ..Controls::default()
    };
    let imported = staged_startup_listener(&scratch.public(), &controls)
        .ok()
        .unwrap();
    assert!(imported
        .residue
        .iter()
        .any(|r| r.contains("staging directory")));
    assert!(imported.owner.owns_path());
}

#[test]
fn staged_startup_import_cleanup_failure_is_reported_not_swallowed() {
    let scratch = Scratch::new();
    let controls = Controls {
        failure: Some(Failure::ImportCleanup),
        ..Controls::default()
    };
    let error = staged_startup_listener(&scratch.public(), &controls)
        .err()
        .unwrap();
    assert!(error.error.to_string().contains("import"));
    assert!(error
        .residue
        .iter()
        .any(|r| r.contains(scratch.public().to_str().unwrap()) && r.contains("unlink")));
    // Reported residue must really be left behind, not silently cleaned.
    assert!(std::fs::symlink_metadata(scratch.public()).is_ok());
}

// --- #731: production abort is bound to the published node's parent fd ---

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// Restores the directory mode so `Scratch` can clean up.
struct Mode<'a>(&'a Path);
impl Drop for Mode<'_> {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
    }
}

fn published_in(scratch: &Scratch) -> crate::daemon::socket_publication::startup::Published {
    let opened =
        crate::daemon::socket_publication::startup::open(&scratch.public(), &Controls::default())
            .unwrap();
    let _listener = opened.listener; // dropped: the node stays on disk
    opened.published
}

fn deny(scratch: &Scratch, mode: u32) -> Mode<'_> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(mode)).unwrap();
    Mode(&scratch.0)
}

#[test]
fn staged_abort_reports_real_unlink_error_in_read_only_parent() {
    if is_root() {
        return;
    }
    let scratch = Scratch::new();
    let published = published_in(&scratch);
    let _restore = deny(&scratch, 0o500);
    let mut residue = Vec::new();
    published.abort(&scratch.public(), &mut residue);
    assert_eq!(residue.len(), 1, "{residue:?}");
    assert!(residue[0].contains("published socket"), "{residue:?}");
    assert!(std::fs::symlink_metadata(scratch.public()).is_ok());
}

#[test]
fn staged_abort_reports_non_notfound_metadata_error() {
    if is_root() {
        return;
    }
    let scratch = Scratch::new();
    let published = published_in(&scratch);
    let _restore = deny(&scratch, 0o400); // no search bit: lookup fails EACCES
    let mut residue = Vec::new();
    published.abort(&scratch.public(), &mut residue);
    assert_eq!(residue.len(), 1, "{residue:?}");
    assert!(residue[0].contains("published socket"), "{residue:?}");
}

#[test]
fn staged_abort_is_silent_when_node_already_gone() {
    let scratch = Scratch::new();
    let published = published_in(&scratch);
    std::fs::remove_file(scratch.public()).unwrap();
    let mut residue = Vec::new();
    published.abort(&scratch.public(), &mut residue);
    assert!(residue.is_empty(), "{residue:?}");
}

/// The legacy path-based abort (stat + remove_file), kept as a control.
fn path_based_abort(path: &Path, opened: (u64, u64), residue: &mut Vec<String>) {
    match std::fs::symlink_metadata(path) {
        Ok(m) if (m.dev(), m.ino()) == opened => {
            if let Err(error) = std::fs::remove_file(path) {
                residue.push(format!("published socket {}: {error}", path.display()));
            }
        }
        Ok(_) => residue.push(format!("published socket {}: changed", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => residue.push(format!("published socket {}: {error}", path.display())),
    }
}

/// Swap the parent directory for a lookalike holding a decoy, then abort.
/// A correct abort removes the real node and leaves the decoy alone.
fn abort_after_parent_swap(
    abort: impl FnOnce(
        &Scratch,
        crate::daemon::socket_publication::startup::Published,
        &mut Vec<String>,
    ),
) {
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch::new();
    let moved = scratch.0.with_extension("moved");
    let _cleanup = Cleanup(moved.clone());
    let published = published_in(&scratch);
    std::fs::rename(&scratch.0, &moved).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch.0)
        .unwrap();
    std::fs::write(scratch.public(), b"decoy").unwrap();
    let mut residue = Vec::new();
    abort(&scratch, published, &mut residue);
    assert!(
        std::fs::read(scratch.public()).is_ok_and(|d| d == b"decoy"),
        "decoy was touched"
    );
    assert!(
        std::fs::symlink_metadata(moved.join("public")).is_err(),
        "real published node was left behind: {residue:?}"
    );
}

#[test]
fn staged_abort_follows_the_parent_fd_not_the_path() {
    abort_after_parent_swap(|scratch, published, residue| {
        published.abort(&scratch.public(), residue);
    });
}

#[test]
#[should_panic(expected = "real published node was left behind")]
fn control_path_based_abort_misses_the_node_after_parent_swap() {
    abort_after_parent_swap(|scratch, _published, residue| {
        // Even handed the real dev/ino, a path lookup lands in the swapped dir.
        let real =
            std::fs::symlink_metadata(scratch.0.with_extension("moved").join("public")).unwrap();
        path_based_abort(&scratch.public(), (real.dev(), real.ino()), residue);
    });
}

/// Clients that connect during the private listening window queue on the
/// backlog and are served after publication; the public name stays absent
/// until then, so nobody sees a half-published endpoint.
#[test]
fn staged_startup_queued_clients_are_served_after_publish() {
    const QUEUED: usize = 3;
    let scratch = Scratch::new();
    let public = scratch.public();
    let mut harness = Harness::start(public.clone(), Boundary::Listening, None);
    let staged = harness.reached();
    let deadline = harness.deadline;
    // connect() returns once the kernel queued the connection, so these are
    // in the backlog before publication with no timing assumption; each request
    // is written now and waits for its reply.
    let queued: Vec<_> = (0..QUEUED)
        .map(|_| {
            let stream = ipc::connect(&staged).unwrap();
            let line = serde_json::to_string(&Request::Version).unwrap() + "\n";
            (&stream).write_all(line.as_bytes()).unwrap();
            stream
        })
        .collect();
    assert!(ipc::connect(&public).is_err(), "public name visible early");
    let Imported {
        listener, owner, ..
    } = harness.finish().unwrap();
    assert!(owner.owns_path());
    let server = std::thread::spawn(move || {
        for _ in 0..=QUEUED {
            let mut poll = libc::pollfd {
                fd: socket_fd(&listener),
                events: libc::POLLIN,
                revents: 0,
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(unsafe { libc::poll(&mut poll, 1, remaining.as_millis() as i32) } > 0);
            let stream = listener.accept().unwrap();
            stream.set_nonblocking(false).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert!(matches!(
                read_request(&stream, &mut reader).unwrap(),
                Some(Request::Version)
            ));
            reply(
                &stream,
                &Response::Value(crate::distribution::BUILD_VERSION.into()),
            )
            .unwrap();
        }
    });
    // One more client through the published name, behind the queued ones.
    let remaining = deadline.saturating_duration_since(Instant::now());
    assert!(matches!(
        crate::connection::local::request_with_timeout(&public, &Request::Version, remaining),
        Ok(Response::Value(_))
    ));
    for stream in queued {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut BufReader::new(&stream), &mut line).unwrap();
        assert!(matches!(
            serde_json::from_str::<Response>(&line),
            Ok(Response::Value(_))
        ));
    }
    server.join().unwrap();
    drop(owner);
    assert!(!public.exists());
}

/// Clears the thread-local refresh fault even when an assertion panics.
struct Armed;
impl Armed {
    fn new(fault: crate::daemon::socket_publication::owner::Fault) -> Self {
        crate::daemon::socket_publication::owner::FAULT.with(|f| f.set(Some(fault)));
        Self
    }
}
impl Drop for Armed {
    fn drop(&mut self) {
        crate::daemon::socket_publication::owner::FAULT.with(|f| f.set(None));
    }
}

/// A daemon whose socket node vanished, then a SIGUSR1 rebind with `fault`.
/// Returns the scratch, public path, old fd, new fd and the owner.
fn sigusr1_rebind(
    fault: Option<crate::daemon::socket_publication::owner::Fault>,
) -> (Scratch, PathBuf, i32, i32, Arc<SocketOwnership>) {
    let scratch = Scratch::new();
    let public = scratch.public();
    let Imported {
        mut listener,
        owner,
        ..
    } = staged_startup_listener(&public, &Controls::default()).unwrap();
    std::fs::remove_file(&public).unwrap();
    assert!(!owner.owns_path());
    let before = unix_listener_fd(&listener);
    let _armed = fault.map(Armed::new);
    rebind_after_sigusr1(&mut listener, &public, None, &owner);
    let after = unix_listener_fd(&listener);
    std::mem::forget(listener); // the fds are only compared, never reused
    (scratch, public, before, after, owner)
}

#[test]
fn sigusr1_refresh_failure_keeps_old_listener_and_removes_the_candidate() {
    let (_scratch, public, before, after, owner) = sigusr1_rebind(Some(
        crate::daemon::socket_publication::owner::Fault::Install,
    ));
    assert_eq!(before, after, "the previous listener keeps serving");
    assert!(!public.exists(), "candidate node removed by its receipt");
    owner.cleanup();
    assert!(!public.exists(), "shutdown leaves no node");
}

#[test]
fn sigusr1_unreceiptable_candidate_is_dropped_and_reported_not_adopted() {
    let (_scratch, public, before, after, owner) = sigusr1_rebind(Some(
        crate::daemon::socket_publication::owner::Fault::Capture,
    ));
    assert_eq!(before, after);
    // Not provably ours, so it stays and the owner reports it instead.
    let _armed = Armed::new(crate::daemon::socket_publication::owner::Fault::Capture);
    let error = owner.refresh().unwrap_err().to_string();
    assert!(error.contains("left in place"), "{error}");
    assert!(public.exists());
    assert!(!owner.owns_path(), "never adopted without a receipt");
}

#[test]
fn sigusr1_rebind_without_fault_installs_and_shutdown_removes_it() {
    let (_scratch, public, before, after, owner) = sigusr1_rebind(None);
    assert_ne!(before, after, "the replacement listener is installed");
    assert!(owner.owns_path());
    owner.cleanup();
    assert!(!public.exists());
}
