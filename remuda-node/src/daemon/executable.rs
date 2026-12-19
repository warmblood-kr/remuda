//! Node-side compatibility exports for the shared installation contract.

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use remuda_client_core::node_installation::agent_cli;
pub(super) use remuda_client_core::node_installation::cli_sibling;
pub use remuda_client_core::node_installation::{
    companion, companion_or_legacy, explicit_start_required,
};
