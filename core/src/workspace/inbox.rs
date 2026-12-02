//! Workspace inbox operations shared by views and transports.

use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InboxOp {
    List {
        session: String,
        instance_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
    },
    Archive {
        #[serde(skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        member_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    Send {
        session: String,
        instance_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
    },
    Open {
        message_id: String,
    },
    Reply {
        session: String,
        instance_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        message_id: String,
        text: String,
    },
}

// Request diagnostics must never print a private inbox message.
impl std::fmt::Debug for InboxOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::List { .. } => "InboxOp::List",
            Self::Archive { .. } => "InboxOp::Archive",
            Self::Send { .. } => "InboxOp::Send",
            Self::Open { .. } => "InboxOp::Open",
            Self::Reply { .. } => "InboxOp::Reply",
        })
    }
}
