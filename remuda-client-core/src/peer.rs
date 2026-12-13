//! An authenticated peer request channel.

use remuda_core::protocol::{Request, Response};
use std::{io, time::Duration};

pub trait PeerLink: Send + Sync + 'static {
    fn send(&self, request: &Request, timeout: Duration) -> io::Result<Response>;
}
