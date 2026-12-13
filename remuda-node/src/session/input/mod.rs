//! Node adapters for the shared session input controller.

use remuda_core::protocol::{Request, Response};
use std::{io, path::PathBuf, time::Duration};

pub use remuda_client_core::input::*;

pub struct LocalInput(pub PathBuf);
impl InputTransport for LocalInput {
    fn send(&mut self, request: &Request) -> io::Result<Response> {
        crate::connection::local::request_with_timeout(&self.0, request, Duration::from_secs(8))
    }
}

/// Resolve the exact admitted fingerprint on every dispatch and use its pinned key.
pub struct PeerInput {
    fingerprint: String,
}
impl PeerInput {
    pub fn new(fingerprint: String) -> io::Result<Self> {
        if fingerprint.is_empty() {
            return Err(io::Error::other("empty peer fingerprint"));
        }
        Ok(Self { fingerprint })
    }
}
impl InputTransport for PeerInput {
    fn send(&mut self, request: &Request) -> io::Result<Response> {
        use crate::cluster::queries::{resolve_call, ResolvedCall};
        let ResolvedCall::Remote {
            fingerprint,
            address,
            pinned_static_key,
        } = resolve_call(&self.fingerprint, None)?
        else {
            return Err(io::Error::other("peer unavailable"));
        };
        if fingerprint != self.fingerprint {
            return Err(io::Error::other("peer identity changed"));
        }
        let private = crate::cluster::identity::load_static_private_key()?;
        crate::cluster::remote::ClusterClient::system()
            .request(address, &pinned_static_key, &private, request)
            .map_err(io::Error::other)
    }
}
