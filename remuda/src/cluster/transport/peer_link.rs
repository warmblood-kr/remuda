//! Executes one request against a peer through an authenticated connection.

use crate::cluster::membership::addressing::ResolvedTarget;
use crate::cluster::remote::{ClientTimeouts, ClusterClient};
use remuda_core::protocol::{Request, Response};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

pub trait PeerLink: Send + Sync + 'static {
    fn send(&self, request: &Request, timeout: Duration) -> io::Result<Response>;
}

pub(crate) struct NoiseLink {
    local_static_private: Zeroizing<Vec<u8>>,
    target: ResolvedTarget,
}

impl NoiseLink {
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
