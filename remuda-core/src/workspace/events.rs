//! Events that the workspace can present to the operator.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub unix_seconds: u64,
    pub kind: Kind,
}

/// A successful poll carries authoritative active waits even when the cursor
/// is absent or older than the replay buffer.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub active: Vec<Event>,
    pub recent: Vec<Event>,
    pub cursor: Option<String>,
    pub continuous: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    ChatReply {
        thread_id: String,
        subject: String,
    },
    SessionAttention {
        session: String,
        instance_id: String,
        reason: AttentionReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum AttentionReason {
    Permission,
    Question,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AttentionUpdate {
    Waiting(AttentionReason),
    Resolved(AttentionReason),
    Clear,
}
