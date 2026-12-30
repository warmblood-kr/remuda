//! Workspace inbox operations shared by views and transports.

use super::schedule::ScheduleOp;
use serde::{Deserialize, Serialize};

/// Maximum body or preview bytes the native Codex inbox helper accepts.
pub const INLINE_BODY_BYTES: usize = 2 * 1024;

/// Authorized routing choices, independent of current reachability.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxRoutes {
    pub local_home: Option<String>,
    pub legacy_home: Option<String>,
    pub destinations: Vec<String>,
    #[serde(default)]
    pub prefer_node_inbox: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InboxOp {
    /// Inspect the received mail for a catalog instance on the destination node.
    SessionInbox {
        session: String,
        instance_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        before_seq: Option<u64>,
    },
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
    History {
        #[serde(skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        before_seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
    },
    /// Read a specifically granted result through the local Butler tunnel only.
    ButlerTaskResult {
        thread_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        event_id: Option<String>,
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
    ReplyEvents {
        #[serde(skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        watched: Vec<String>,
    },
    Reply {
        session: String,
        instance_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        message_id: String,
        text: String,
    },
    /// A guarded use of the existing operator Reply from an exact F8 source.
    DirectReply {
        target: DirectReplyTarget,
        action: DirectReplyAction,
    },
    /// A Native reply bound to an exact authoritative group audience.
    GuardedGroupReply {
        target: GroupReplyTarget,
        action: GroupReplyAction,
    },
    ScopedCompose {
        target: ComposeTarget,
        action: ComposeAction,
    },
    SendMany {
        recipients: Vec<GroupRecipient>,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
    },
    ReplyAll {
        message_id: String,
        text: String,
    },
    /// Reply to selected existing participants without changing membership.
    ReplyMany {
        message_id: String,
        recipients: Vec<GroupRecipient>,
        text: String,
    },
    ThreadRoster {
        message_id: String,
    },
    ThreadSend {
        message_id: String,
        text: String,
        recipients: Vec<GroupRecipient>,
    },
    /// Add To recipients and send to the active thread audience.
    ThreadAdmit {
        message_id: String,
        text: String,
        recipients: Vec<GroupRecipient>,
    },
    /// Commit or confirm one reviewed removal at its existing group authority.
    GuardedThreadRemove {
        target: GroupReplyTarget,
        action: ThreadRemovalAction,
    },
    ThreadRemove {
        message_id: String,
        recipient: GroupRecipient,
        revision: u64,
    },
    ScheduledMail {
        operation: ScheduleOp,
    },
    ScopedForward {
        target: ForwardTarget,
        action: ForwardAction,
    },
    Forward {
        message_id: String,
        recipients: Vec<GroupRecipient>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposeTarget {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<TopicRoster>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicRoster {
    pub parent_id: String,
    pub revision: u64,
    pub active: Vec<GroupRecipient>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ComposeAction {
    Prepare,
    Submit { intent: ComposeIntent },
    Confirm { intent: ComposeIntent },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposeIntent {
    pub operator_id: String,
    pub recipients: Vec<GroupRecipient>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub text: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectReplyTarget {
    pub source: String,
    pub operator_id: String,
    pub thread_id: String,
    pub message_id: String,
    pub recipient_id: String,
    pub session: String,
    pub instance_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum DirectReplyAction {
    Prepare,
    Submit { text: String },
    Confirm { text: String },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupReplyTarget {
    pub source: String,
    pub operator_id: String,
    pub thread_id: String,
    pub message_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThreadRemovalAction {
    Submit { intent: ThreadRemovalIntent },
    Confirm { intent: ThreadRemovalIntent },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadRemovalIntent {
    pub revision: u64,
    pub pending: bool,
    pub recipient: GroupRecipient,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum GroupReplyAction {
    Prepare,
    Submit {
        text: String,
        audience: String,
    },
    Confirm {
        text: String,
        audience: String,
    },
    // Separate tags ensure an older peer cannot mistake a selected reply for Reply All.
    PrepareSelected {
        recipient: GroupRecipient,
    },
    SubmitSelected {
        recipient: GroupRecipient,
        text: String,
        audience: String,
    },
    ConfirmSelected {
        recipient: GroupRecipient,
        text: String,
        audience: String,
    },
    /// Invite one exact new participant and send to the reviewed group.
    Admit {
        recipient: GroupRecipient,
        intent: GroupReplySubsetIntent,
    },
    SelectedSubset {
        recipients: Vec<GroupRecipient>,
        intent: GroupReplySubsetIntent,
    },
    /// A reviewed ThreadSend with explicit To/CC, including any To admissions.
    ExplicitRecipients {
        recipients: Vec<GroupRecipient>,
        intent: GroupReplySubsetIntent,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum GroupReplySubsetIntent {
    Prepare,
    Submit { text: String, audience: String },
    Confirm { text: String, audience: String },
}

impl GroupReplyAction {
    pub fn is_prepare(&self) -> bool {
        matches!(
            self,
            Self::Prepare
                | Self::PrepareSelected { .. }
                | Self::SelectedSubset {
                    intent: GroupReplySubsetIntent::Prepare,
                    ..
                }
                | Self::Admit {
                    intent: GroupReplySubsetIntent::Prepare,
                    ..
                }
                | Self::ExplicitRecipients {
                    intent: GroupReplySubsetIntent::Prepare,
                    ..
                }
        )
    }

    pub fn is_submission(&self) -> bool {
        matches!(
            self,
            Self::Submit { .. }
                | Self::SubmitSelected { .. }
                | Self::SelectedSubset {
                    intent: GroupReplySubsetIntent::Submit { .. },
                    ..
                }
                | Self::Admit {
                    intent: GroupReplySubsetIntent::Submit { .. },
                    ..
                }
                | Self::ExplicitRecipients {
                    intent: GroupReplySubsetIntent::Submit { .. },
                    ..
                }
        )
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardTarget {
    pub source: String,
    pub message_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForwardAction {
    Prepare,
    Submit { intent: ForwardIntent },
    Confirm { intent: ForwardIntent },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardIntent {
    pub operator_id: String,
    pub recipients: Vec<GroupRecipient>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRecipient {
    pub session: String,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    pub role: RecipientRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientRole {
    To,
    Cc,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ThreadRoster {
    pub revision: u64,
    pub can_manage: bool,
    #[serde(default)]
    pub guarded_membership: bool,
    pub members: Vec<ThreadMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_recipients: Option<Vec<GroupRecipient>>,
}

impl ThreadRoster {
    pub fn active_group_recipients(&self, source: &str) -> Vec<GroupRecipient> {
        if let Some(recipients) = &self.active_recipients {
            return recipients.clone();
        }
        self.members
            .iter()
            .filter_map(|member| member.group_recipient(source))
            .collect()
    }

    pub fn reply_recipient_at(&self, index: usize, source: &str) -> Option<GroupRecipient> {
        let candidate = self.members.get(index)?.group_recipient(source)?;
        match &self.active_recipients {
            Some(active) => active.contains(&candidate).then_some(candidate),
            None => Some(candidate),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ThreadMember {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default)]
    pub pending: bool,
}

impl ThreadMember {
    fn group_recipient(&self, source: &str) -> Option<GroupRecipient> {
        if self.pending {
            return None;
        }
        Some(GroupRecipient {
            session: self.session.clone(),
            instance_id: self.instance_id.clone()?,
            node: Some(self.node.as_deref().unwrap_or(source).to_owned()),
            role: RecipientRole::To,
        })
    }
}

impl InboxOp {
    /// Group writes, replies and their checks that require an explicit Native source.
    pub fn native_reply_source(&self) -> Option<&str> {
        match self {
            Self::DirectReply { target, .. } => Some(&target.source),
            Self::ScopedCompose { target, .. } => Some(&target.source),
            Self::GuardedGroupReply { target, .. } | Self::GuardedThreadRemove { target, .. } => {
                Some(&target.source)
            }
            _ => None,
        }
    }

    /// Operations whose source is part of the intent, rather than a routing hint.
    pub fn pinned_source(&self) -> Option<&str> {
        match self {
            Self::ScopedForward { target, .. } => Some(&target.source),
            _ => self.native_reply_source(),
        }
    }

    pub fn is_write(&self) -> bool {
        match self {
            Self::SessionInbox { .. }
            | Self::List { .. }
            | Self::Archive { .. }
            | Self::History { .. }
            | Self::ButlerTaskResult { .. }
            | Self::Open { .. }
            | Self::ReplyEvents { .. }
            | Self::ThreadRoster { .. } => false,
            Self::DirectReply { action, .. } => matches!(action, DirectReplyAction::Submit { .. }),
            Self::GuardedGroupReply { action, .. } => action.is_submission(),
            Self::GuardedThreadRemove { action, .. } => {
                matches!(action, ThreadRemovalAction::Submit { .. })
            }
            Self::ScopedForward { action, .. } => matches!(action, ForwardAction::Submit { .. }),
            Self::ScopedCompose { action, .. } => matches!(action, ComposeAction::Submit { .. }),
            Self::ScheduledMail { operation } => operation.is_write(),
            _ => true,
        }
    }
}

// Request diagnostics must never print a private inbox message.
impl std::fmt::Debug for InboxOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::SessionInbox { .. } => "InboxOp::SessionInbox",
            Self::List { .. } => "InboxOp::List",
            Self::Archive { .. } => "InboxOp::Archive",
            Self::History { .. } => "InboxOp::History",
            Self::ButlerTaskResult { .. } => "InboxOp::ButlerTaskResult",
            Self::Send { .. } => "InboxOp::Send",
            Self::Open { .. } => "InboxOp::Open",
            Self::ReplyEvents { .. } => "InboxOp::ReplyEvents",
            Self::Reply { .. } => "InboxOp::Reply",
            Self::DirectReply { .. } => "InboxOp::DirectReply",
            Self::GuardedGroupReply { .. } => "InboxOp::GuardedGroupReply",
            Self::SendMany { .. } => "InboxOp::SendMany",
            Self::ScopedCompose { .. } => "InboxOp::ScopedCompose",
            Self::ReplyAll { .. } => "InboxOp::ReplyAll",
            Self::ReplyMany { .. } => "InboxOp::ReplyMany",
            Self::ThreadRoster { .. } => "InboxOp::ThreadRoster",
            Self::ThreadSend { .. } => "InboxOp::ThreadSend",
            Self::ThreadAdmit { .. } => "InboxOp::ThreadAdmit",
            Self::ThreadRemove { .. } => "InboxOp::ThreadRemove",
            Self::GuardedThreadRemove { .. } => "InboxOp::GuardedThreadRemove",
            Self::ScheduledMail { .. } => "InboxOp::ScheduledMail",
            Self::ScopedForward { .. } => "InboxOp::ScopedForward",
            Self::Forward { .. } => "InboxOp::Forward",
        })
    }
}

#[cfg(test)]
mod roster_projection_tests {
    use super::*;

    #[test]
    fn old_rosters_project_active_instances_and_explicit_empty_stays_empty() {
        let mut roster: ThreadRoster = serde_json::from_value(serde_json::json!({
            "revision": 1, "can_manage": true, "members": [
                {"session":"owner"},
                {"session":"eligible", "instance_id":"one"},
                {"session":"pending", "instance_id":"two", "pending":true},
            ],
        }))
        .unwrap();
        let eligible = roster.active_group_recipients("source");
        assert_eq!(eligible.len(), 1);
        assert_eq!(eligible[0].node.as_deref(), Some("source"));
        assert_eq!(
            roster.reply_recipient_at(1, "source").as_ref(),
            eligible.first()
        );
        assert!(roster.reply_recipient_at(2, "source").is_none());

        roster.active_recipients = Some(Vec::new());
        assert!(roster.active_group_recipients("source").is_empty());
        assert!(roster.reply_recipient_at(1, "source").is_none());
    }
}
