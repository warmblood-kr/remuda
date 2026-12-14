//! The installed CLI and daemon executables share a directory.

use std::io;
use std::path::{Path, PathBuf};

const CLI: &str = if cfg!(windows) {
    "remuda.exe"
} else {
    "remuda"
};
const DAEMON: &str = if cfg!(windows) {
    "remuda-daemon.exe"
} else {
    "remuda-daemon"
};

/// Resolve the dedicated daemon beside the installed CLI. An absent companion
/// is distinct from a broken installation, so callers can handle legacy builds.
pub fn companion(cli: &Path) -> io::Result<Option<PathBuf>> {
    let path = cli.with_file_name(DAEMON);
    match std::fs::symlink_metadata(&path) {
        Ok(_) if std::fs::metadata(&path)?.is_file() => Ok(Some(path)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("daemon executable is not a file: {}", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn companion_or_legacy(cli: PathBuf) -> io::Result<PathBuf> {
    Ok(companion(&cli)?.unwrap_or(cli))
}

pub fn explicit_start_required(cli: &Path) -> bool {
    cli.with_file_name(".remuda-cli-only").is_file()
}

pub(super) fn cli_sibling(daemon: &Path) -> PathBuf {
    daemon.with_file_name(CLI)
}

/// Hidden agent commands are implemented by the CLI, including when their
/// caller is the dedicated daemon. Legacy processes already are the CLI.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn agent_cli(executable: PathBuf) -> PathBuf {
    if executable.file_name().is_some_and(|name| name == DAEMON) {
        cli_sibling(&executable)
    } else {
        executable
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn agent_commands_use_the_cli_in_a_split_install() {
    let directory = Path::new("/remuda/bin");
    assert_eq!(agent_cli(directory.join(DAEMON)), directory.join(CLI));
    assert_eq!(agent_cli(directory.join(CLI)), directory.join(CLI));
}
