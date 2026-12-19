//! Node-side compatibility exports for the shared installation contract.

pub use remuda_client_core::node_installation::{companion, companion_or_legacy, explicit_start_required};
pub(super) use remuda_client_core::node_installation::cli_sibling;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use remuda_client_core::node_installation::agent_cli;
