//! Read-only readiness shared by the local workspace entry points.

use crate::{connection, daemon, distribution};
use remuda_core::protocol::{Request, Response};
use std::{io, path::Path, time::Duration};

pub const CLI_ENV: &str = "REMUDA_WORKSPACE_CLI";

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

pub fn local_node(socket: &Path, cli: Option<&Path>) -> LocalNode {
    let connection =
        connection::local::request_with_timeout(socket, &Request::Version, Duration::from_secs(1));
    match connection {
        Ok(Response::Value(build)) => LocalNode::Running(Some(build)),
        Ok(_) => LocalNode::Running(None),
        Err(error) if connection::ipc::may_start_daemon(socket, &error) => {
            match cli.map(daemon::executable::companion) {
                Some(Ok(Some(_))) => LocalNode::Stopped,
                Some(Ok(None)) if cli.is_some_and(daemon::executable::explicit_start_required) => {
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

pub fn desktop_cli() -> Option<std::path::PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let sibling = executable.with_file_name(if cfg!(windows) {
        "remuda.exe"
    } else {
        "remuda"
    });
    [CLI_ENV, distribution::TRAY_CLI_ENV]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(std::path::PathBuf::from)
        .chain(std::iter::once(sibling))
        .find(|path| path.is_absolute() && path.is_file())
}
