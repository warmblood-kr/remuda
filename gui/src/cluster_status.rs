//! Reachability presentation for a peer catalog observation.

use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Reachability {
    Reachable,
    Connecting,
    Offline,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PeerStatus {
    pub(super) state: Reachability,
    pub(super) last_updated_at: Option<SystemTime>,
}
