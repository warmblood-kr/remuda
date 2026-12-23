//! Version 1 of the connected node's workspace Inbox operation contract.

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
    ReplyAll {
        source: String,
        message_id: String,
        text: String,
        request_id: String,
    },
}

impl WorkspaceInboxOp {
    pub fn is_write(&self) -> bool {
        matches!(self, Self::ReplyAll { .. })
    }
}

impl std::fmt::Debug for WorkspaceInboxOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::History { .. } => "WorkspaceInboxOp::History",
            Self::ReplyAll { .. } => "WorkspaceInboxOp::ReplyAll",
        })
    }
}
