//! Session queries and terminal input through a local daemon or a cluster peer.
use crate::connection::local::{self as client, Hold};
use remuda_core::protocol::{Request, Response};
use std::io;
use std::path::Path;

mod remote;
pub use remote::RemotePort;

/// Live keys for the focused session; a local attach is the first kind.
pub trait KeyStream {
    fn keys(&self, bytes: &[u8]) -> io::Result<()>;
    fn check(&self) -> io::Result<()> {
        Ok(())
    }
}

impl KeyStream for Hold {
    fn keys(&self, bytes: &[u8]) -> io::Result<()> {
        Hold::keys(self, bytes)
    }
}

pub trait SessionPort {
    type Keys: KeyStream;

    fn request(&self, request: &Request) -> io::Result<Response>;

    /// Take the session's live key stream; a refusal says why.
    fn hold(&self, name: &str) -> io::Result<Self::Keys>;

    /// Attach to the exact session displayed by the caller.
    fn hold_instance(&self, name: &str, _instance: Option<&str>) -> io::Result<Self::Keys> {
        self.hold(name)
    }

    /// Capture the exact session displayed by the caller.
    fn capture_instance(
        &self,
        name: &str,
        _instance: Option<&str>,
        scrollback: usize,
    ) -> io::Result<Response> {
        self.request(&Request::CaptureStyled {
            name: name.to_owned(),
            scrollback,
        })
    }

    /// Resize the session held by the caller. Remote ports require an instance.
    fn resize_instance(
        &self,
        name: &str,
        _instance: Option<&str>,
        size: remuda_core::session::agent::Size,
    ) -> io::Result<Response> {
        self.request(&Request::Resize {
            name: name.to_owned(),
            size,
        })
    }

    /// Nonblocking peer view; `None` keeps the plain list usable.
    fn session_list_view(
        &self,
        _width: u16,
        _selected: Option<(&str, &str)>,
    ) -> Option<remuda_core::workspace::session_view::SessionView> {
        None
    }

    /// Whether the node answers at all, once a request has failed.
    fn probe(&self) -> io::Result<()>;

    /// For a failed probe: (the node is definitively gone, a busy node refused).
    fn probe_verdict(&self, error: &io::Error) -> (bool, bool);

    /// Where the node lives, as shown when it is gone.
    fn label(&self) -> String;

    /// False when the node's Lua cannot be asked for list and window layout;
    /// the screen then shows plain names and the selected session.
    fn has_lua(&self) -> bool {
        true
    }

    /// True when `r` may restart this node's daemon from here.
    fn restartable(&self) -> bool {
        true
    }

    /// False when `m` lines cannot be sent to this node yet; `m` then says so.
    fn accepts_lines(&self) -> bool {
        true
    }

    /// A request with a bounded wait, for composed lines on this machine.
    fn request_bounded(
        &self,
        request: &Request,
        _timeout: std::time::Duration,
    ) -> io::Result<Response> {
        self.request(request)
    }

    /// The peer this port reaches; `None` for this machine's daemon, whose
    /// composed lines are sent in place rather than through `submit`.
    fn remote_node(&self) -> Option<String> {
        None
    }

    /// Start one composed line in the background; `take_replies` returns its answer.
    fn submit(&self, _request: Request) -> io::Result<()> {
        Err(io::Error::other("this node sends lines in place"))
    }

    fn take_replies(&self) -> Vec<io::Result<Response>> {
        Vec::new()
    }

    /// How long since the node last answered, for nodes whose answers lag.
    fn staleness(&self) -> Option<std::time::Duration> {
        None
    }
}

impl SessionPort for Path {
    type Keys = Hold;

    fn request(&self, request: &Request) -> io::Result<Response> {
        client::request(self, request)
    }

    fn request_bounded(
        &self,
        request: &Request,
        timeout: std::time::Duration,
    ) -> io::Result<Response> {
        client::request_with_timeout(self, request, timeout)
    }

    fn hold(&self, name: &str) -> io::Result<Hold> {
        client::hold(self, name)
    }

    fn probe(&self) -> io::Result<()> {
        crate::connection::ipc::connect(self).map(|_| ())
    }

    fn probe_verdict(&self, error: &io::Error) -> (bool, bool) {
        let definitive = daemon_is_definitively_gone(self, error);
        let busy_refusal = error.kind() == io::ErrorKind::ConnectionRefused
            && self.exists()
            && !socket_lock_is_free(self);
        (definitive, busy_refusal)
    }

    fn label(&self) -> String {
        self.display().to_string()
    }
}

impl SessionPort for std::path::PathBuf {
    type Keys = Hold;

    fn request(&self, request: &Request) -> io::Result<Response> {
        self.as_path().request(request)
    }

    fn request_bounded(
        &self,
        request: &Request,
        timeout: std::time::Duration,
    ) -> io::Result<Response> {
        self.as_path().request_bounded(request, timeout)
    }

    fn hold(&self, name: &str) -> io::Result<Hold> {
        self.as_path().hold(name)
    }

    fn probe(&self) -> io::Result<()> {
        self.as_path().probe()
    }

    fn probe_verdict(&self, error: &io::Error) -> (bool, bool) {
        self.as_path().probe_verdict(error)
    }

    fn label(&self) -> String {
        self.as_path().label()
    }
}

pub(crate) fn daemon_is_definitively_gone(path: &Path, error: &std::io::Error) -> bool {
    #[cfg(not(unix))]
    let _ = path;
    if error.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(unix)]
    {
        if !path.exists() {
            return true;
        }
        if error.kind() == std::io::ErrorKind::ConnectionRefused {
            return socket_lock_is_free(path);
        }
    }
    false
}

pub(crate) fn socket_lock_is_free(socket: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let mut lock_name = socket.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock_path = Path::new(&lock_name);
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        };
        // Probe the exact exclusive lock the daemon holds for its lifetime.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            return false;
        }
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) == 0 }
    }
    #[cfg(windows)]
    {
        let _ = socket;
        false
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn refused_socket_is_definitive_only_when_its_lifetime_lock_is_free() {
        use std::os::fd::AsRawFd;

        let dir = std::env::temp_dir().join(format!("remuda-tui-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("make private lock probe directory");
        let socket = dir.join("s.sock");
        std::fs::write(&socket, b"stale endpoint").expect("make endpoint exist");
        let lock_path = dir.join("s.sock.lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("open lock file");
        let refused = std::io::Error::from_raw_os_error(libc::ECONNREFUSED);

        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert!(
            !daemon_is_definitively_gone(&socket, &refused),
            "a held daemon lock means a refused connection is not proof"
        );
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
        assert!(daemon_is_definitively_gone(&socket, &refused));
        std::fs::remove_dir_all(dir).expect("remove private lock probe directory");
    }
}
