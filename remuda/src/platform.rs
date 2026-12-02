//! Host facilities shared by the application.

pub mod clock;
pub(crate) mod credential;
pub mod fs;
pub mod hostname;
pub mod process;
pub mod sqlite;
pub(crate) mod storage;
pub mod windows;

/// Held by every lib test that swaps process-global env (HOME, XDG_STATE_HOME):
/// one lock, or tests guarded by different ones see each other's directories.
#[cfg(all(test, unix))]
pub(crate) static PROCESS_ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
