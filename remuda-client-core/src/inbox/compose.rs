//! Bind a new root and its possible confirmation to the approved Inbox.

use super::{workspace, Failure, Inbox, Reply, ScopedRequest, TopicRoster, WorkspaceInboxOp};
use remuda_core::{
    protocol::Response,
    workspace::inbox::{ComposeAction, ComposeIntent, ComposeTarget, InboxOp},
};
use serde::Deserialize;
use std::io;

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Ok {
        value: Answer,
    },
    Rejected {
        reason: String,
    },
    #[serde(other)]
    Unavailable,
}

#[derive(Deserialize)]
#[serde(tag = "compose", rename_all = "snake_case")]
enum Answer {
    Ready {
        operator_id: String,
    },
    Committed {
        message_id: String,
        delivery: Option<String>,
    },
    ReadOnly,
    Stale,
    Unconfirmed,
}

enum Call {
    Answer(Answer),
    Unsupported,
    Unavailable,
}

#[derive(Clone)]
pub(super) struct PreparedCompose {
    target: ComposeTarget,
    intent: ComposeIntent,
}

impl ScopedRequest {
    /// Resolve the operator before displaying the final review. An existing
    /// New Chat can retain its old writer after an explicit unsupported Prepare.
    pub fn prepare_composition(
        mut self,
        inbox: &dyn Inbox,
        topic: Option<TopicRoster>,
    ) -> Result<Self, Failure> {
        let InboxOp::SendMany {
            recipients,
            subject,
            text,
        } = &self.operation
        else {
            return Err(rejected("This Inbox request cannot create a topic."));
        };
        let target = ComposeTarget {
            source: self.source().destination().to_owned(),
            topic,
        };
        let operator_id = match call(inbox, &target, ComposeAction::Prepare, None) {
            Call::Answer(Answer::Ready { operator_id }) if !operator_id.is_empty() => operator_id,
            Call::Unsupported if target.topic.is_none() => return Ok(self),
            Call::Unsupported => {
                return Err(rejected(
                    "Update Remuda and Butler on this Inbox node to start a topic.",
                ))
            }
            Call::Answer(Answer::Stale) => {
                return Err(rejected("The participants changed. Open the roster again."))
            }
            _ => return Err(rejected("Could not verify the source Inbox.")),
        };
        self.compose = Some(PreparedCompose {
            target,
            intent: ComposeIntent {
                operator_id,
                recipients: recipients.clone(),
                subject: subject.clone(),
                text: text.clone(),
            },
        });
        Ok(self)
    }

    pub fn supports_compose_confirmation(&self) -> bool {
        self.compose.is_some()
    }

    pub fn submit_composition(&self, inbox: &dyn Inbox) -> Result<Reply, Failure> {
        let Some(prepared) = &self.compose else {
            return self.execute(inbox);
        };
        resolve(call(
            inbox,
            &prepared.target,
            ComposeAction::Submit {
                intent: prepared.intent.clone(),
            },
            self.request_id.as_deref(),
        ))
    }

    pub fn confirm_composition(&self, inbox: &dyn Inbox) -> Result<Reply, Failure> {
        let Some(prepared) = &self.compose else {
            return Err(unconfirmed());
        };
        match resolve(call(
            inbox,
            &prepared.target,
            ComposeAction::Confirm {
                intent: prepared.intent.clone(),
            },
            self.request_id.as_deref(),
        )) {
            Ok(sent) => Ok(sent),
            Err(_) => Err(unconfirmed()),
        }
    }
}

fn rejected(message: &str) -> Failure {
    Failure {
        message: format!("{message} Draft kept."),
        uncertain: false,
    }
}

fn unconfirmed() -> Failure {
    Failure {
        message: "Send unconfirmed. Draft kept. Check the source Inbox.".into(),
        uncertain: true,
    }
}

fn resolve(result: Call) -> Result<Reply, Failure> {
    match result {
        Call::Answer(Answer::Committed {
            message_id,
            delivery,
        }) if !message_id.is_empty() => Ok(Reply::Sent {
            message_id,
            queued: delivery.as_deref() == Some("queued"),
        }),
        Call::Answer(Answer::ReadOnly) => {
            Err(rejected("This Inbox no longer authorizes the send."))
        }
        Call::Answer(Answer::Stale) => {
            Err(rejected("The participants changed. Open the roster again."))
        }
        _ => Err(unconfirmed()),
    }
}

fn unsupported(reason: &str) -> bool {
    let first = reason.lines().next().unwrap_or_default();
    matches!(
        first,
        "unknown operator mail request" | "runtime error: unknown operator mail request"
    ) || first.starts_with("unknown variant `scoped_compose`, expected ")
        || first.starts_with("could not read the request: unknown variant `scoped_compose`")
}

fn call(
    inbox: &dyn Inbox,
    target: &ComposeTarget,
    action: ComposeAction,
    id: Option<&str>,
) -> Call {
    let request = WorkspaceInboxOp::Scoped {
        source: Some(target.source.clone()),
        operation: InboxOp::ScopedCompose {
            target: target.clone(),
            action,
        },
        request_id: id.map(str::to_owned),
    };
    match workspace::workspace_response(inbox, &request) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Call::Unsupported,
        Ok(Response::Error(reason)) if unsupported(&reason) => Call::Unsupported,
        Ok(Response::Value(value)) => match serde_json::from_str(&value) {
            Ok(Outcome::Ok { value }) => Call::Answer(value),
            Ok(Outcome::Rejected { reason }) if unsupported(&reason) => Call::Unsupported,
            _ => Call::Unavailable,
        },
        _ => Call::Unavailable,
    }
}
