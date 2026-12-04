//! Executes one request against a peer through an authenticated connection.

use crate::cluster::identity;
use crate::cluster::membership::addressing::{resolve_admitted_peer, ResolvedTarget};
use crate::cluster::membership::nodes;
use crate::cluster::remote::{ClientTimeouts, ClusterClient};
use remuda_core::protocol::{Request, Response};
use std::io;
use std::sync::Arc;
use std::time::Duration;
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
    let link = NoiseLink::for_admitted_peer(fingerprint)?;
    for attempt in 0..20 {
        let response = link.send(request, timeout)?;
        if matches!(&response, Response::Error(reason) if reason == VFS_RATE_LIMITED) {
            std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
        } else {
            return Ok(response);
        }
    }
    Err(io::Error::other("peer kept refusing: rate limited"))
}
