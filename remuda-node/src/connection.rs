//! Operator connections to the Remuda workspace.

pub mod gateway;
pub mod ipc;
pub mod local;
pub use remuda_client_core::reply_limit;
pub mod ssh;

#[allow(clippy::disallowed_types)]
pub mod http;
#[cfg(any(test, feature = "http-test-support"))]
#[allow(clippy::disallowed_types)]
pub mod testing;
