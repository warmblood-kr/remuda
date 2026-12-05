//! Executes one request against a peer through an authenticated connection.

use crate::cluster::identity;
use crate::cluster::membership::addressing::{resolve_admitted_peer, ResolvedTarget};
use crate::cluster::membership::nodes;
use crate::cluster::remote::{ClientTimeouts, ClusterClient};
use remuda_core::protocol::{Request, Response};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Error text understood by VFS senders, including older builds.
pub const VFS_RATE_LIMITED: &str = "vfs rate limit exceeded";

/// Responses from a listener that cannot decode a newer request.
pub(crate) const OLD_BUILD_REFUSALS: [&str; 2] =
    ["invalid remote request", "invalid cluster request"];

pub trait PeerLink: Send + Sync + 'static {
    fn send(&self, request: &Request, timeout: Duration) -> io::Result<Response>;
}

pub(crate) struct NoiseLink {
    local_static_private: Zeroizing<Vec<u8>>,
    target: ResolvedTarget,
}

impl NoiseLink {
    fn for_admitted_peer(fingerprint: &str) -> io::Result<Self> {
        let (_, registry) = nodes::load()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cluster is not initialized"))?;
        let target = resolve_admitted_peer(&registry, fingerprint)?;
        Ok(Self::new(identity::load_static_private_key()?, target))
    }

    pub(crate) fn new(local_static_private: Zeroizing<Vec<u8>>, target: ResolvedTarget) -> Self {
        Self {
            local_static_private,
            target,
        }
    }
}

impl PeerLink for NoiseLink {
    fn send(&self, request: &Request, timeout: Duration) -> io::Result<Response> {
        ClusterClient::with_timeouts(
            Arc::new(crate::platform::clock::SystemWallClock::new()),
            ClientTimeouts {
                connect: Duration::from_secs(3),
                read: timeout,
                total: timeout,
            },
        )
        .request(
            self.target.address,
            &self.target.pinned_static_key,
            &self.local_static_private,
            request,
        )
        .map_err(io::Error::other)
    }
}

/// VFS requests and cluster leave share the listener's replication rate budget.
pub(crate) fn request_replication_peer(
    fingerprint: &str,
    request: &Request,
    timeout: Duration,
) -> io::Result<Response> {
    request_replication_peer_until(fingerprint, request, timeout, None)
}

/// Carry a caller's file-wide budget through every retry of this request.
pub(crate) fn request_replication_peer_until(
    fingerprint: &str,
    request: &Request,
    timeout: Duration,
    deadline: Option<Instant>,
) -> io::Result<Response> {
    let link = NoiseLink::for_admitted_peer(fingerprint)?;
    retry_replication(
        |timeout| link.send(request, timeout),
        timeout,
        deadline,
        Instant::now,
        std::thread::sleep,
    )
}

fn retry_replication(
    mut send: impl FnMut(Duration) -> io::Result<Response>,
    timeout: Duration,
    deadline: Option<Instant>,
    now: impl Fn() -> Instant,
    mut sleep: impl FnMut(Duration),
) -> io::Result<Response> {
    let remaining = || match deadline {
        Some(deadline) => deadline
            .checked_duration_since(now())
            .filter(|time| !time.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "VFS read timed out")),
        None => Ok(Duration::MAX),
    };
    for attempt in 0..20 {
        let response = send(timeout.min(remaining()?));
        let remaining = remaining()?;
        let response = response?;
        if matches!(&response, Response::Error(reason) if reason == VFS_RATE_LIMITED) {
            sleep(remaining.min(Duration::from_millis(50 * (attempt + 1))));
        } else {
            return Ok(response);
        }
    }
    Err(io::Error::other("peer kept refusing: rate limited"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn rate_limit_retries_share_the_remaining_read_budget() {
        let started = Instant::now();
        let now = Cell::new(started);
        let mut attempts = Vec::new();
        let mut sleeps = Vec::new();
        let result = retry_replication(
            |timeout| {
                attempts.push(timeout);
                now.set(now.get() + Duration::from_millis(10));
                Ok(Response::error(VFS_RATE_LIMITED))
            },
            Duration::from_secs(10),
            Some(started + Duration::from_millis(90)),
            || now.get(),
            |duration| {
                sleeps.push(duration);
                now.set(now.get() + duration);
            },
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            attempts,
            [Duration::from_millis(90), Duration::from_millis(30)]
        );
        assert_eq!(
            sleeps,
            [Duration::from_millis(50), Duration::from_millis(20)]
        );
    }
}
