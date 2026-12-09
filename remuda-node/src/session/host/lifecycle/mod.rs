//! Starting, supervising, and recovering session hosts.

#[cfg(unix)]
pub(super) mod birth;
#[cfg(unix)]
pub(super) mod child;
#[cfg(unix)]
pub(super) mod entry;
#[cfg(target_os = "macos")]
pub(super) mod force_close;
#[cfg(unix)]
pub(super) mod host_build;
#[cfg(unix)]
pub(crate) mod hosted;
#[cfg(unix)]
pub(super) mod owned;
#[cfg(unix)]
pub(super) mod reaper;
#[cfg(unix)]
pub(super) mod recovery;
#[cfg(windows)]
pub(super) mod windows_host;
#[cfg(windows)]
pub mod windows_process;
