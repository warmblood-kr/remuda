//! Read-only readiness shared by the local workspace entry points.

use crate::{connection, distribution};
use std::path::Path;

pub const CLI_ENV: &str = "REMUDA_WORKSPACE_CLI";

pub use remuda_client_core::node_installation::{LocalAction, LocalNode};

pub fn local_node(socket: &Path, cli: Option<&Path>) -> LocalNode {
    remuda_client_core::node_installation::local_node(distribution::BUILD_VERSION, socket, cli)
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

/// Apply the user's decision through the regular selected-installation commands.
pub fn setup_local(cli: &Path, server: &str, action: LocalAction) -> Result<(), String> {
    let socket = connection::ipc::socket_path(server);
    match local_node(&socket, Some(cli)) {
        LocalNode::Running(_) => return Ok(()),
        LocalNode::Unknown(reason) => return Err(reason),
        LocalNode::Missing if matches!(action, LocalAction::Start) => {
            return Err("The local daemon is no longer installed.".into());
        }
        LocalNode::Missing => run_daemon_action(cli, server, "install")?,
        LocalNode::Stopped => {}
    }
    run_daemon_action(cli, server, "start")?;
    match local_node(&socket, Some(cli)) {
        LocalNode::Running(Some(_)) => Ok(()),
        node => Err(format!(
            "Could not confirm the running daemon: {}",
            node.description()
        )),
    }
}

fn run_daemon_action(cli: &Path, server: &str, action: &str) -> Result<(), String> {
    let mut command = std::process::Command::new(cli);
    command.args(["-s", server, "daemon", action]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|error| format!("Cannot {action} daemon: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let details = String::from_utf8_lossy(&output.stderr);
    let reason = details
        .lines()
        .last()
        .filter(|line| !line.is_empty())
        .unwrap_or("no diagnostic returned");
    Err(format!("Could not {action} the local daemon: {reason}"))
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct UpdateStatus {
    pub server: String,
    pub installed_daemon: Option<String>,
    pub running_daemon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_butler: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_prepare: Option<crate::distribution::prepare_schedule::PrepareStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout: Option<crate::distribution::RolloutOverview>,
    pub activation: Option<String>,
    pub components: Vec<UpdateRow>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct UpdateRow {
    pub component: String,
    pub status: String,
    pub installed: String,
    pub available: String,
    pub source: String,
}

impl UpdateRow {
    pub fn from_columns([component, status, installed, available, source]: [String; 5]) -> Self {
        Self {
            component,
            status,
            installed,
            available,
            source,
        }
    }

    pub fn into_columns(self) -> [String; 5] {
        [
            self.component,
            self.status,
            self.installed,
            self.available,
            self.source,
        ]
    }

    pub fn upgrade_args(&self) -> Option<Vec<&str>> {
        if self.status != "upgrade available" {
            return None;
        }
        match self.component.as_str() {
            "cli" => Some(vec!["upgrade"]),
            "daemon" => Some(vec!["daemon", "upgrade"]),
            "app browser" => Some(vec!["app", "browser", "upgrade"]),
            "app tui" => Some(vec!["app", "tui", "upgrade"]),
            name => name
                .strip_prefix("mod ")
                .map(|name| vec!["mod", "upgrade", name]),
        }
    }
}
