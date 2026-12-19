//! Adapters for agent-specific commands in the Remuda executable.

#[cfg(unix)]
mod attention;
#[cfg(unix)]
pub(super) mod claude;
pub(super) mod codex;
mod inline;
pub(super) mod notice;
pub(super) mod opencode;
pub(super) mod permissions;
pub(crate) mod recovery;
