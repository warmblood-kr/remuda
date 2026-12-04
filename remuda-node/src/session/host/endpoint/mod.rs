//! Local transport, request framing, and client/server endpoints.

pub(super) mod api;
pub(super) mod channel;
#[cfg(unix)]
pub(super) mod remote;
#[cfg(unix)]
pub(super) mod server;
#[cfg(unix)]
pub(super) mod unix;
#[cfg(windows)]
pub(super) mod windows;
pub(super) mod wire;
