//! Keep one scoped Forward intent across submission and read-only confirmation.

use super::{workspace, Failure, Inbox, Reply, ScopedRequest, WorkspaceInboxOp};
use remuda_core::{
    protocol::Response,
    workspace::inbox::{ForwardAction, ForwardIntent, ForwardTarget, InboxOp},
};
use serde::Deserialize;
use std::io;

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Answer {
    Ok {
        value: ForwardAnswer,
    },
    Rejected {
        reason: String,
    },
    Denied,
    #[serde(other)]
    Unavailable,
}

#[derive(Deserialize)]
#[serde(tag = "forward", rename_all = "snake_case")]
enum ForwardAnswer {
    Ready {
        operator_id: String,
    },
    Committed {
        message_id: String,
        delivery: Option<String>,
    },
    ReadOnly,
    Unconfirmed,
}

enum Call {
    Answer(ForwardAnswer),
    Unsupported,
    Unavailable,
}

#[derive(Clone)]
pub(super) enum ForwardSubmission {
    Legacy,
    Pinned {
        target: ForwardTarget,
        intent: ForwardIntent,
    },
}

impl ScopedRequest {
    /// New clients use the exact same writer. Only a GUI that already offered
    /// Forward can use its old path on an explicitly unsupported server.
    pub fn submit_forward(
        &mut self,
        inbox: &dyn Inbox,
        legacy_gui: bool,
    ) -> Result<Reply, Failure> {
        let InboxOp::Forward {
            message_id,
            recipients,
            text,
        } = &self.operation
        else {
            return self.execute(inbox);
        };
        match self.forward {
            Some(ForwardSubmission::Pinned { .. }) => return self.confirm_forward(inbox),
            Some(ForwardSubmission::Legacy) => return self.execute(inbox),
            None => {}
        }
        let Some(id) = self.request_id.as_ref() else {
            return Err(not_submitted("Forward needs a request ID."));
        };
        let target = ForwardTarget {
            source: self.source.destination().to_owned(),
            message_id: message_id.clone(),
        };
        let operator_id = match call(inbox, &target, ForwardAction::Prepare, None) {
            Call::Answer(ForwardAnswer::Ready { operator_id }) if !operator_id.is_empty() => {
                operator_id
            }
            Call::Unsupported if legacy_gui => {
                self.forward = Some(ForwardSubmission::Legacy);
                return self.execute(inbox);
            }
            Call::Unsupported => {
                return Err(not_submitted(
                    "Update Remuda and Butler on this Inbox node to forward from Chat.",
                ))
            }
            _ => {
                return Err(not_submitted(
                    "Could not verify the original Inbox for Forward.",
                ))
            }
        };
        let intent = ForwardIntent {
            operator_id,
            recipients: recipients.clone(),
            text: text.clone(),
        };
        self.forward = Some(ForwardSubmission::Pinned {
            target: target.clone(),
            intent: intent.clone(),
        });
        response(call(
            inbox,
            &target,
            ForwardAction::Submit { intent },
            Some(id),
        ))
    }

    pub fn uses_forward_confirmation(&self) -> bool {
        matches!(self.forward, Some(ForwardSubmission::Pinned { .. }))
    }

    pub fn confirm_forward(&self, inbox: &dyn Inbox) -> Result<Reply, Failure> {
        let (Some(ForwardSubmission::Pinned { target, intent }), Some(id)) =
            (&self.forward, &self.request_id)
        else {
            return Err(unconfirmed());
        };
        match response(call(
            inbox,
            target,
            ForwardAction::Confirm {
                intent: intent.clone(),
            },
            Some(id),
        )) {
            Ok(sent) => Ok(sent),
            Err(_) => Err(unconfirmed()),
        }
    }
}

fn not_submitted(message: &str) -> Failure {
    Failure {
        message: format!("{message} Draft kept."),
        uncertain: false,
    }
}

fn unconfirmed() -> Failure {
    Failure {
        message: "Forward unconfirmed. Draft kept. Check the original Inbox for the saved copy."
            .into(),
        uncertain: true,
    }
}

fn response(result: Call) -> Result<Reply, Failure> {
    match result {
        Call::Answer(ForwardAnswer::Committed {
            message_id,
            delivery,
        }) if !message_id.is_empty() => Ok(Reply::Sent {
            message_id,
            queued: delivery.as_deref() == Some("queued"),
        }),
        Call::Answer(ForwardAnswer::ReadOnly) => Err(not_submitted(
            "Forward is no longer authorized for this Inbox.",
        )),
        _ => Err(unconfirmed()),
    }
}

fn unsupported(reason: &str) -> bool {
    let reason = reason.lines().next().unwrap_or_default();
    matches!(
        reason,
        "unknown operator mail request" | "runtime error: unknown operator mail request"
    ) || reason.starts_with("unknown variant `scoped_forward`, expected ")
        || reason.contains("could not read the request: unknown variant `scoped_forward`")
        || reason.starts_with("data did not match any variant of untagged enum Relay")
}

fn call(
    inbox: &dyn Inbox,
    target: &ForwardTarget,
    action: ForwardAction,
    id: Option<&str>,
) -> Call {
    let request = WorkspaceInboxOp::Scoped {
        source: Some(target.source.clone()),
        operation: InboxOp::ScopedForward {
            target: target.clone(),
            action,
        },
        request_id: id.map(str::to_owned),
    };
    match workspace::workspace_response(inbox, &request) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Call::Unsupported,
        Ok(Response::Error(reason)) if unsupported(&reason) => Call::Unsupported,
        Ok(Response::Value(value)) => match serde_json::from_str(&value) {
            Ok(Answer::Ok { value }) => Call::Answer(value),
            Ok(Answer::Rejected { reason }) if unsupported(&reason) => Call::Unsupported,
            _ => Call::Unavailable,
        },
        _ => Call::Unavailable,
    }
}
