//! Client-side discovery and read-only status of a local Node installation.

use std::io;
use std::{path::{Path, PathBuf}, time::Duration};
use remuda_core::protocol::{Request, Response};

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

pub fn cli_sibling(daemon: &Path) -> PathBuf {
    daemon.with_file_name(CLI)
}

/// Hidden agent commands are implemented by the CLI, including when their
/// caller is the dedicated daemon. Legacy processes already are the CLI.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn agent_cli(executable: PathBuf) -> PathBuf {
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

pub enum LocalNode {
    Running(Option<String>),
    Stopped,
    Missing,
    Unknown(String),
}

impl LocalNode {
    pub fn description(&self) -> &str {
        match self {
            Self::Running(Some(build)) => build,
            Self::Running(None) => "Running (version unavailable)",
            Self::Stopped => "Installed, not running",
            Self::Missing => "Not installed",
            Self::Unknown(reason) => reason,
        }
    }
}

pub fn local_node(build: &'static str, socket: &Path, cli: Option<&Path>) -> LocalNode {
    let connection =
        crate::local::request_with_timeout(build, socket, &Request::Version, Duration::from_secs(1));
    match connection {
        Ok(Response::Value(build)) => LocalNode::Running(Some(build)),
        Ok(Response::Error(reason)) if reason == crate::local::EMPTY_REPLY_ERROR => {
            LocalNode::Unknown(reason)
        }
        Ok(_) => LocalNode::Running(None),
        Err(error) if crate::ipc::may_start_daemon(socket, &error) => {
            match cli.map(companion) {
                Some(Ok(Some(_))) => LocalNode::Stopped,
                Some(Ok(None)) if cli.is_some_and(explicit_start_required) => {
                    LocalNode::Missing
                }
                Some(Ok(None)) => LocalNode::Stopped,
                Some(Err(error)) => {
                    LocalNode::Unknown(format!("Cannot check the installation: {error}"))
                }
                None => LocalNode::Unknown("Cannot locate the Remuda CLI".into()),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            LocalNode::Unknown("The local daemon did not respond".into())
        }
        Err(error) => LocalNode::Unknown(format!("Cannot connect to the local daemon: {error}")),
    }
}

#[derive(Clone, Copy)]
pub enum LocalAction {
    Install,
    Start,
}

impl LocalAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "Install and start local daemon",
            Self::Start => "Start local daemon",
        }
    }
}

impl LocalNode {
    pub fn action(&self) -> Option<LocalAction> {
        match self {
            Self::Missing => Some(LocalAction::Install),
            Self::Stopped => Some(LocalAction::Start),
            _ => None,
        }
    }
}

