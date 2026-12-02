//! Requests to admitted cluster peers.

mod catalog;
mod client;

pub use catalog::{registry_targets, ClusterRemoteInput, ClusterRemoteTransport};
pub use client::{ClientError, ClientTimeouts, ClusterClient};
