//! The node-owned Butler scheduled-mail contract.

use serde::{Deserialize, Serialize};

pub const MAX_MESSAGE_BYTES: usize = 2048;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleOp {
    List,
    Create {
        creation_id: String,
        name: String,
        target: String,
        spec: String,
        once: bool,
        text: String,
    },
}

impl ScheduleOp {
    pub fn is_write(&self) -> bool {
        matches!(self, Self::Create { .. })
    }

    // Butler owns cadence and live-target validation. Bound wire fields before
    // they enter the daemon's Lua queue.
    pub fn validate(&self) -> Result<(), String> {
        let Self::Create {
            creation_id,
            name,
            target,
            spec,
            text,
            ..
        } = self
        else {
            return Ok(());
        };
        let is_alphanumeric = |byte: u8| byte.is_ascii_alphanumeric();
        if creation_id.len() != 32 || !creation_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Invalid schedule creation ID.".into());
        }
        if name.is_empty()
            || name.len() > 32
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err("Use 1–32 lowercase letters, digits or hyphens for the name.".into());
        }
        if target.is_empty()
            || target.len() > 64
            || !target
                .bytes()
                .all(|byte| is_alphanumeric(byte) || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err("Select a session on this node.".into());
        }
        if spec.is_empty() || spec.len() > 24 || spec.chars().any(char::is_control) {
            return Err("Invalid schedule time.".into());
        }
        if text.trim().is_empty()
            || text.len() > MAX_MESSAGE_BYTES
            || text.chars().any(|ch| ch.is_control() && ch != '\n')
        {
            return Err(format!(
                "Enter a message of up to {MAX_MESSAGE_BYTES} bytes."
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Schedules {
    pub timezone: String,
    pub limit: usize,
    pub entries: Vec<ScheduledMail>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ScheduledMail {
    pub name: String,
    pub target: String,
    pub spec: String,
    pub once: bool,
    pub completed: bool,
    pub enabled: bool,
    pub preview: String,
}
