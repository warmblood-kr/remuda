//! Adapters for agent-specific commands in the Remuda executable.

#[cfg(unix)]
pub(super) mod claude;
pub(super) mod codex;
pub(super) mod notice;
pub(super) mod opencode;
pub(super) mod permissions;
