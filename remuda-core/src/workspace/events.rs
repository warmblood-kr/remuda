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
    /// One-shot session notices share the replay cursor. Older readers ignore
    /// this field and can still decode every event in active and recent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Event>,
    /// Active sign-in requests are separate so older clients can read the page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sign_in: Vec<Event>,
    pub cursor: Option<String>,
    pub continuous: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    ChatReply {
        thread_id: String,
        subject: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        sender: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        preview: String,
    },
    SessionAttention {
        session: String,
        instance_id: String,
        reason: AttentionReason,
    },
    AutoReviewDenied {
        session: String,
        instance_id: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum AttentionReason {
    Permission,
    Question,
    CodexSignIn,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AttentionUpdate {
    Waiting(AttentionReason),
    Resolved(AttentionReason),
    Clear,
    AutoReviewDenied { review_id: String },
}

pub const MAX_REVIEW_ID_BYTES: usize = 128;
