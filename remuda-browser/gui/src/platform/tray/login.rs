//! Per-user tray registration. Always target the stable CLI, which resolves the
//! selected Browser slot on each invocation.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(super) use macos::{set, status};
#[cfg(windows)]
pub(super) use windows::{set, status};
