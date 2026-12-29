//! Bind one reviewed membership removal to its exact source and request ID.

use super::{new_request_id, workspace, Failure, Inbox, Reply, ScopedRequest, WorkspaceInboxOp};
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

#[derive(Clone)]
pub(super) struct ScopedRemoval {
    command: GroupRemoval,
    submitted: bool,
}

enum Attempt {
    Answer(RemovalOutcome),
    Unsupported,
    Unavailable,
}

impl Attempt {
    fn into_outcome(self) -> RemovalOutcome {
        match self {
            Self::Answer(answer) => answer,
            Self::Unsupported => RemovalOutcome::ReadOnly,
            Self::Unavailable => RemovalOutcome::Unconfirmed,
        }
    }
}

impl ScopedRequest {
    /// Attach the reviewed active/pending status to the existing GUI request.
    pub fn guard_removal(
        mut self,
        target: GroupReplyTarget,
        pending: bool,
    ) -> Result<Self, Failure> {
        let (
            InboxOp::ThreadRemove {
                message_id,
                recipient,
                revision,
            },
            Some(id),
        ) = (&self.operation, &self.request_id)
        else {
            return Err(refused("This request cannot remove a participant."));
        };
        if target.source != self.source().destination() || &target.message_id != message_id {
            return Err(refused("The participant belongs to a different Inbox."));
        }
        self.removal = Some(ScopedRemoval {
            command: GroupRemoval {
                target,
                intent: ThreadRemovalIntent {
                    recipient: recipient.clone(),
                    revision: *revision,
                    pending,
                },
                request_id: id.clone(),
            },
            submitted: false,
        });
        Ok(self)
    }

    pub fn uses_removal_confirmation(&self) -> bool {
        self.removal
            .as_ref()
            .is_some_and(|removal| removal.submitted)
    }

    pub fn submit_gui_removal(&mut self, inbox: &dyn Inbox) -> Option<Result<Reply, Failure>> {
        let removal = self.removal.as_mut()?;
        if removal.submitted {
            return Some(match removal.command.confirm(inbox) {
                RemovalOutcome::Committed { .. } => Ok(Reply::ParticipantRemoved),
                _ => Err(unknown_result()),
            });
        }
        match removal.command.check(inbox) {
            Attempt::Unsupported => {
                self.removal = None;
                Some(self.execute(inbox))
            }
            Attempt::Answer(RemovalOutcome::Unconfirmed) => {
                removal.submitted = true;
                Some(match removal.command.submit(inbox) {
                    RemovalOutcome::Committed { .. } => Ok(Reply::ParticipantRemoved),
                    RemovalOutcome::ReadOnly => {
                        Err(refused("This Inbox no longer authorizes the removal."))
                    }
                    RemovalOutcome::Stale => Err(refused(
                        "The participants changed. Review the current roster.",
                    )),
                    RemovalOutcome::Unconfirmed => Err(unknown_result()),
                })
            }
            Attempt::Answer(RemovalOutcome::Committed { .. }) => {
                Some(Ok(Reply::ParticipantRemoved))
            }
            _ => Some(Err(refused(
                "Could not verify the current Inbox for removal.",
            ))),
        }
    }
}

fn refused(message: &str) -> Failure {
    Failure {
        message: message.into(),
        uncertain: false,
    }
}

fn unknown_result() -> Failure {
    Failure {
        message: "Removal unconfirmed. Check the saved change at the original Inbox.".into(),
        uncertain: true,
    }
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
        .into_outcome()
    }

    pub fn confirm(&self, inbox: &dyn Inbox) -> RemovalOutcome {
        self.check(inbox).into_outcome()
    }

    fn check(&self, inbox: &dyn Inbox) -> Attempt {
        self.call(
            inbox,
            ThreadRemovalAction::Confirm {
                intent: self.intent.clone(),
            },
        )
    }

    fn call(&self, inbox: &dyn Inbox, action: ThreadRemovalAction) -> Attempt {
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
                    Attempt::Answer(RemovalOutcome::Committed { revision })
                }
                Ok(Answer::Ok {
                    value: RemovalOutcome::Committed { .. },
                }) => Attempt::Unavailable,
                Ok(Answer::Ok { value }) => Attempt::Answer(value),
                Ok(Answer::Denied) => Attempt::Answer(RemovalOutcome::ReadOnly),
                Ok(Answer::Rejected { reason }) if unsupported(&reason) => Attempt::Unsupported,
                _ => Attempt::Unavailable,
            },
            Ok(Response::Error(reason)) if unsupported(&reason) => Attempt::Unsupported,
            Err(error) if error.kind() == io::ErrorKind::Unsupported => Attempt::Unsupported,
            _ => Attempt::Unavailable,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{InboxSource, Request, Selection};
    use remuda_core::workspace::inbox::{GroupRecipient, RecipientRole};
    use serde_json::json;
    use std::sync::Mutex;

    struct Port {
        legacy: bool,
        calls: Mutex<Vec<&'static str>>,
    }

    impl Inbox for Port {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("removal must stay scoped to its original Inbox");
        }

        fn workspace_inbox(&self, request: &WorkspaceInboxOp) -> io::Result<Response> {
            let WorkspaceInboxOp::Scoped {
                operation, source, ..
            } = request
            else {
                panic!("unexpected operation");
            };
            assert_eq!(source.as_deref(), Some("origin"));
            let mut calls = self.calls.lock().unwrap();
            let value = match operation {
                InboxOp::GuardedThreadRemove {
                    action: ThreadRemovalAction::Confirm { .. },
                    ..
                } => {
                    calls.push("check");
                    if self.legacy {
                        return Ok(Response::error("unknown operator mail request"));
                    }
                    if calls.len() == 1 {
                        json!({"removal":"unconfirmed"})
                    } else {
                        json!({"removal":"committed","revision":2})
                    }
                }
                InboxOp::GuardedThreadRemove {
                    action: ThreadRemovalAction::Submit { .. },
                    ..
                } => {
                    calls.push("submit");
                    return Ok(Response::Uncertain);
                }
                InboxOp::ThreadRemove { .. } if self.legacy => {
                    calls.push("legacy");
                    json!({"revision":2,"can_manage":true,"members":[]})
                }
                _ => panic!("unexpected operation"),
            };
            Ok(Response::Value(
                json!({"status":"ok","value":value}).to_string(),
            ))
        }
    }

    #[test]
    fn gui_removal_confirms_uncertainty_and_uses_legacy_only_after_explicit_rejection() {
        for legacy in [false, true] {
            let port = Port {
                legacy,
                calls: Mutex::default(),
            };
            let mut action = Request::Group(InboxOp::ThreadRemove {
                message_id: "original".into(),
                recipient: GroupRecipient {
                    session: "member".into(),
                    instance_id: "exact".into(),
                    node: None,
                    role: RecipientRole::To,
                },
                revision: 1,
            })
            .scoped(InboxSource::local("origin".into()), None)
            .unwrap_or_else(|error| panic!("{}", error.message))
            .guard_removal(
                GroupReplyTarget {
                    source: "origin".into(),
                    operator_id: "operator".into(),
                    thread_id: "root".into(),
                    message_id: "original".into(),
                },
                true,
            )
            .unwrap_or_else(|error| panic!("{}", error.message));
            let result = action.submit_gui_removal(&port).unwrap();
            if legacy {
                assert!(matches!(result, Ok(Reply::ThreadRoster(_))));
                assert_eq!(*port.calls.lock().unwrap(), ["check", "legacy"]);
            } else {
                assert!(matches!(
                    result,
                    Err(Failure {
                        uncertain: true,
                        ..
                    })
                ));
                assert!(action.uses_removal_confirmation());
                assert!(matches!(
                    action.submit_gui_removal(&port),
                    Some(Ok(Reply::ParticipantRemoved))
                ));
                assert_eq!(*port.calls.lock().unwrap(), ["check", "submit", "check"]);
            }
        }
    }
}
