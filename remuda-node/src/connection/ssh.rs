//! Connections to the remote workspace helper over SSH.

mod remote;
use remuda_client_core::ssh as workspace;

pub(crate) use remote::SshRemoteTransport;
pub(crate) use workspace::is_queue_refusal;
pub use workspace::{BootstrapFailure, SshInput, SshWorkspace, AUTHENTICATED_SSH_OPTIONS};

use remuda_core::protocol::Response;
use std::time::Duration;

pub fn catalog_and_input(
    workspace: &SshWorkspace,
) -> std::io::Result<(
    crate::workspace::catalog::remote::RemotePoller,
    std::sync::Arc<dyn crate::workspace::catalog::remote::RemoteInputTransport>,
)> {
    use std::sync::Arc;
    let transport = Arc::new(SshRemoteTransport(workspace.clone()));
    let poller = crate::workspace::catalog::remote::RemotePoller::from_ssh(transport.clone())?;
    Ok((poller, transport))
}

pub fn keymap(workspace: &SshWorkspace) -> Result<crate::terminal::keybindings::Snapshot, String> {
    crate::terminal::keybindings::wait_for_snapshot(Duration::from_secs(3), |remaining| {
        match workspace
            .request_keymap(remaining)
            .map_err(|error| error.to_string())?
        {
            Response::Value(json) => crate::terminal::keybindings::Snapshot::from_json(&json),
            // Older structured helpers can still use the same bundled TUI defaults.
            Response::Error(reason) if reason == "invalid workspace request" => {
                crate::terminal::keybindings::bundled_snapshot("")
            }
            Response::Error(reason) => Err(reason),
            _ => Err("unexpected SSH keymap reply".into()),
        }
    })
}
