//! Session host lifecycle, input operations, terminal state, and local endpoints.
#![allow(dead_code)]

mod endpoint;
mod inventory;
mod lifecycle;
mod operations;
mod terminal;

/// A host's answer to a reclaim, for the daemon's reload rollback.
#[cfg(unix)]
pub(crate) use endpoint::remote::{inline, Announced};
#[cfg(all(test, unix))]
pub(in crate::session) use inventory::model::Index as RecoveryInventory;
#[cfg(unix)]
pub(crate) use lifecycle::hosted;
#[cfg(windows)]
#[doc(hidden)]
pub use lifecycle::windows_process;

/// True when a daemon in this process starts new sessions host-backed.
pub fn hosting() -> bool {
    #[cfg(unix)]
    return lifecycle::hosted::opted_in();
    #[cfg(not(unix))]
    return false;
}

/// Set by the daemon on every host it starts, to the daemon's own build. A
/// host of another build exits with [`BUILD_MISMATCH`] before it reads its
/// bootstrap, so a daemon never adopts a host it did not ship with.
pub const EXPECTED_BUILD: &str = "REMUDA_SESSION_HOST_BUILD";
/// Exit status of a host refused by [`EXPECTED_BUILD`].
pub const BUILD_MISMATCH: i32 = 3;

/// The refusal for a host started by a daemon of another build, if any.
#[doc(hidden)]
pub fn other_build_refusal(expected: Option<&std::ffi::OsStr>) -> Option<String> {
    let expected = expected?;
    (expected != crate::distribution::BUILD_VERSION).then(|| {
        format!(
            "this host is build {}, but the daemon expects {}",
            crate::distribution::BUILD_VERSION,
            expected.to_string_lossy()
        )
    })
}

/// Experimental standalone entry; never used by daemon launch/adoption.
#[doc(hidden)]
pub fn executable(operation: &str, path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if operation == "run" {
            lifecycle::entry::run(path)
        } else if operation == "run-reserved" {
            lifecycle::birth::run(path)
        } else {
            lifecycle::entry::command(path, operation)
        }
    }
    #[cfg(windows)]
    {
        lifecycle::windows_host::execute(operation, path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (operation, path);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "experimental standalone host backend is not implemented for this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    pub(super) fn fixture_name(path: &str) -> &str {
        // module_path! includes the crate name and the test harness omits it.
        path.split_once("::")
            .expect("test fixture path includes the crate name")
            .1
    }
}
