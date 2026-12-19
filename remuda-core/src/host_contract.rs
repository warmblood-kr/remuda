//! Portable session-host identity, opening, and status messages.

use crate::host_wire::Hello;
use serde::{Deserialize, Serialize};

/// The durable inventory writer a daemon presents: store incarnation, epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Writer {
    pub store: [u8; 16],
    pub epoch: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum PublicationStatus {
    Starting = 0,
    Ready = 1,
    Unavailable = 2,
    Complete = 3,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub host: [u8; 16],
    pub session: String,
    pub instance: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    View,
    Control,
    Human,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub protocol: Hello,
    pub role: Role,
    pub expected: Option<Identity>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u16,
    pub identity: Identity,
    pub name: String,
    pub agent: String,
    pub cwd: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Lifecycle {
    Running,
    Exited,
    Unavailable,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum OutputEnd {
    Open,
    Eof,
    Hangup,
    ReadFailure,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Info {
    #[serde(default)]
    pub publication: Option<PublicationStatus>,
    pub identity: Identity,
    pub name: String,
    pub pid: Option<u32>,
    pub lifecycle: Lifecycle,
    pub exit_code: Option<u32>,
    pub signal: Option<i32>,
    pub signal_name: Option<String>,
    pub generation: u64,
    pub rows: u16,
    pub cols: u16,
    pub output_eof: bool,
    pub output_end: OutputEnd,
    pub drained_generation: Option<u64>,
    pub host_build: String,
    pub unsupported_osc: u64,
    pub query_overflow: u64,
    pub backend_fault: bool,
    pub active_connections: usize,
    /// Optional for older hosts; daemon observations need these Session fields.
    #[serde(default)]
    pub activity: Option<Activity>,
    /// Additive advisory OSC 7501 report. Older hosts omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status: Option<Box<crate::session::agent::ProgramStatus>>,
    /// Bounded, control-free task title that arrived with the same report.
    /// Local host protocol only; the daemon maps it to a local-only summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_title: Option<String>,
    /// Monotonic age at Inspect time; never refreshed by a read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status_age_ms: Option<u64>,
    /// Where human input stands, so a daemon can take a grant and continue
    /// the raw sequence. Absent on older hosts: their attach stays read-only.
    #[serde(default)]
    pub human: Option<HumanCounters>,
}
/// The human grant high-water (the core attach generation) and the last raw
/// input sequence any grant reserved. Both only grow within a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanCounters {
    pub high_water: u64,
    pub last_raw: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    pub idle_ms: u64,
    pub output_idle_ms: u64,
    pub human_idle_ms: Option<u64>,
    pub attached: bool,
    pub closing: bool,
    pub mouse: crate::session::agent::MouseState,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlineInput {
    pub attempt: [u8; 16],
    pub text: String,
    pub settle_ms: u64,
    pub human_idle_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::Open;
    use serde_json::json;

    #[test]
    fn opening_preserves_role_expected_identity_and_strict_shape() {
        let host = [0u8; 16];
        let mut message = json!({
            "protocol": {"magic": [82, 77, 72, 83], "major": 1, "minor": 0, "required": []},
            "role": "View",
            "expected": {"host": host, "session": "probe", "instance": "exact"}
        });
        let open: Open = serde_json::from_value(message.clone()).unwrap();
        assert_eq!(serde_json::to_value(open).unwrap(), message);
        let mut unknown_role = message.clone();
        unknown_role["role"] = json!("FutureRole");
        assert!(serde_json::from_value::<Open>(unknown_role).is_err());
        message["unexpected"] = json!(true);
        assert!(serde_json::from_value::<Open>(message).is_err());
    }
}
