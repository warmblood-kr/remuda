//! Per-user tray registration. Always target the stable CLI, which starts the tray
//! for the desktop components installed at login.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::{set, status};
#[cfg(windows)]
pub use windows::{set, status};
