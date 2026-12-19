//! The SSH helper's typed requests, limits and handshake.

use serde::{Deserialize, Serialize};

/// Maximum single JSON frame accepted by the remote front (512 KiB).
pub const MAX_FRAME_BYTES: usize = 512 * 1024;

/// Fixed remote command and greeting for an already authenticated SSH stream.
pub const WORKSPACE_COMMAND: &str = "remuda _browser-workspace";
pub const WORKSPACE_IDENTITY_REQUEST: &[u8] = b"\"BrowserSourceNode\"";
pub const WORKSPACE_KEYMAP_REQUEST: &[u8] = b"\"BrowserKeymapSnapshot\"";
pub const WORKSPACE_HELLO: &[u8] = b"remuda-browser-workspace-v1\n";
pub const MAX_WORKSPACE_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePeerInfo {
    pub fingerprint: String,
    pub label: String,
    pub admitted: bool,
}

/// The SSH stdio peer surface is separate from the daemon request set.
#[derive(Serialize, Deserialize)]
pub enum WorkspacePeerRequest {
    WorkspacePeer(WorkspacePeerOp),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum WorkspacePeerOp {
    Directory,
    ControlSupport,
    NodeOperationsSupport,
    Session {
        peer: String,
        operation: WorkspacePeerSessionOp,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum WorkspacePeerSessionOp {
    AgentRecovery(remuda_core::workspace::agent_recovery::Operation),
    NodeStatus,
    ForceClose {
        name: String,
        instance_id: String,
        confirm: bool,
    },
    Close {
        name: String,
        instance_id: String,
        confirm: bool,
    },
    List,
    MouseState {
        name: String,
        instance_id: String,
    },
    RenderedList {
        width: u16,
    },
    Capture {
        name: String,
        instance_id: String,
        scrollback: usize,
    },
    Input {
        name: String,
        instance_id: String,
        client_id: String,
        seq: u64,
        bytes: Vec<u8>,
        line: bool,
    },
    Resize {
        name: String,
        instance_id: String,
        size: remuda_core::session::agent::Size,
    },
}
