//! Bind one reviewed membership removal to its exact source and request ID.

use super::{new_request_id, workspace, Inbox, WorkspaceInboxOp};
use remuda_core::{
    protocol::Response,
    workspace::inbox::{GroupReplyTarget, InboxOp, ThreadRemovalAction, ThreadRemovalIntent},
};
use serde::Deserialize;
use std::io;

#[derive(Clone)]
pub struct GroupRemoval {
    target: GroupReplyTarget,
    intent: ThreadRemovalIntent,
    request_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "removal", rename_all = "snake_case")]
pub enum RemovalOutcome {
    Committed { revision: u64 },
    ReadOnly,
    Stale,
    Unconfirmed,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Answer {
    Ok {
        value: RemovalOutcome,
    },
    Denied,
    Rejected {
        reason: String,
    },
    #[serde(other)]
    Unconfirmed,
}

impl GroupRemoval {
    pub fn review(target: GroupReplyTarget, intent: ThreadRemovalIntent) -> io::Result<Self> {
        Ok(Self {
            target,
            intent,
            request_id: new_request_id()?,
        })
    }

    pub fn submit(&self, inbox: &dyn Inbox) -> RemovalOutcome {
        self.call(
            inbox,
            ThreadRemovalAction::Submit {
                intent: self.intent.clone(),
            },
        )
    }

    pub fn confirm(&self, inbox: &dyn Inbox) -> RemovalOutcome {
        self.call(
            inbox,
            ThreadRemovalAction::Confirm {
                intent: self.intent.clone(),
            },
        )
    }

    fn call(&self, inbox: &dyn Inbox, action: ThreadRemovalAction) -> RemovalOutcome {
        let request = WorkspaceInboxOp::Scoped {
            source: Some(self.target.source.clone()),
            operation: InboxOp::GuardedThreadRemove {
                target: self.target.clone(),
                action,
            },
            request_id: Some(self.request_id.clone()),
        };
        match workspace::workspace_response(inbox, &request) {
            Ok(Response::Value(value)) => match serde_json::from_str(&value) {
                Ok(Answer::Ok {
                    value: RemovalOutcome::Committed { revision },
                }) if self.intent.revision.checked_add(1) == Some(revision) => {
                    RemovalOutcome::Committed { revision }
                }
                Ok(Answer::Ok {
                    value: RemovalOutcome::Stale,
                }) => RemovalOutcome::Stale,
                Ok(
                    Answer::Ok {
                        value: RemovalOutcome::ReadOnly,
                    }
                    | Answer::Denied,
                ) => RemovalOutcome::ReadOnly,
                Ok(Answer::Rejected { reason }) if unsupported(&reason) => RemovalOutcome::ReadOnly,
                _ => RemovalOutcome::Unconfirmed,
            },
            Ok(Response::Error(reason)) if unsupported(&reason) => RemovalOutcome::ReadOnly,
            Err(error) if error.kind() == io::ErrorKind::Unsupported => RemovalOutcome::ReadOnly,
            _ => RemovalOutcome::Unconfirmed,
        }
    }
}

fn unsupported(reason: &str) -> bool {
    let reason = reason.lines().next().unwrap_or_default();
    reason.contains("unknown variant `guarded_thread_remove`")
        || matches!(
            reason,
            "unknown operator mail request" | "runtime error: unknown operator mail request"
        )
}
