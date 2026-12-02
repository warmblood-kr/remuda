//! Connections to the remote workspace helper over SSH.

mod remote;
mod workspace;

pub(crate) use remote::SshRemoteTransport;
pub(crate) use workspace::is_queue_refusal;
pub use workspace::{BootstrapFailure, SshInput, SshWorkspace, AUTHENTICATED_SSH_OPTIONS};
