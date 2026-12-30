//! Version 1 of the connected node's workspace Inbox operation contract.

use super::inbox::InboxOp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const STANDALONE_INBOX: &str = "local";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryDirection {
    Recent,
    RefreshRecent,
    Older,
    Newer,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryCursor {
    pub loaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_seq: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyCursor {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    #[serde(default)]
    pub watched: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHistoryScope {
    pub session: String,
    pub instance_id: String,
    pub sources: BTreeMap<String, SessionHistorySource>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHistorySource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceInboxOp {
    History {
        direction: HistoryDirection,
        #[serde(default)]
        cursors: BTreeMap<String, HistoryCursor>,
        /// Resume deferred sources. The caller can only narrow its authorized set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        only_sources: Option<Vec<String>>,
    },
    SessionHistory {
        target: SessionHistoryScope,
        direction: HistoryDirection,
        #[serde(default)]
        cursors: BTreeMap<String, HistoryCursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        only_sources: Option<Vec<String>>,
    },
    ReplyEvents {
        #[serde(default)]
        cursors: BTreeMap<String, ReplyCursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        only_sources: Option<Vec<String>>,
    },
    /// An existing selected operation at its exact mailbox. The default
    /// source is used only for a port that already addresses that mailbox.
    Scoped {
        source: Option<String>,
        operation: InboxOp,
        request_id: Option<String>,
    },
    ReplyAll {
        source: String,
        message_id: String,
        text: String,
        request_id: String,
    },
}

impl WorkspaceInboxOp {
    pub fn is_write(&self) -> bool {
        match self {
            Self::ReplyAll { .. } => true,
            Self::Scoped { operation, .. } => operation.is_write(),
            Self::History { .. } | Self::SessionHistory { .. } | Self::ReplyEvents { .. } => false,
        }
    }

    pub fn allows_scoped(operation: &InboxOp) -> bool {
        matches!(
            operation,
            InboxOp::List { .. }
                | InboxOp::Send { .. }
                | InboxOp::Reply { .. }
                | InboxOp::DirectReply { .. }
                | InboxOp::GuardedGroupReply { .. }
                | InboxOp::SendMany { .. }
                | InboxOp::ScopedCompose { .. }
                | InboxOp::ReplyMany { .. }
                | InboxOp::Forward { .. }
                | InboxOp::ScopedForward { .. }
                | InboxOp::ThreadRoster { .. }
                | InboxOp::ThreadSend { .. }
                | InboxOp::ThreadAdmit { .. }
                | InboxOp::ThreadRemove { .. }
                | InboxOp::GuardedThreadRemove { .. }
                | InboxOp::History {
                    session: Some(_),
                    instance_id: Some(_),
                    ..
                }
        )
    }
}

impl std::fmt::Debug for WorkspaceInboxOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::History { .. } => "WorkspaceInboxOp::History",
            Self::SessionHistory { .. } => "WorkspaceInboxOp::SessionHistory",
            Self::ReplyEvents { .. } => "WorkspaceInboxOp::ReplyEvents",
            Self::Scoped { .. } => "WorkspaceInboxOp::Scoped",
            Self::ReplyAll { .. } => "WorkspaceInboxOp::ReplyAll",
        })
    }
}
