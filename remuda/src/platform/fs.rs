//! Local filesystem operations with explicit durability and locking.

pub(crate) mod atomic;
pub mod lock;
#[cfg(unix)]
pub(crate) mod rename;
