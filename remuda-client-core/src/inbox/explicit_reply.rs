//! Submit the existing ThreadSend intent through the exact managed group writer.

use super::{workspace, Failure, Inbox, Reply, ScopedRequest, WorkspaceInboxOp};
use remuda_core::{
    protocol::Response,
    workspace::inbox::{GroupReplyAction, GroupReplySubsetIntent, GroupReplyTarget, InboxOp},
};
use serde::Deserialize;
use std::io;

#[derive(Clone)]
pub(super) struct ExplicitReply {
    target: GroupReplyTarget,
    audience: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "explicit_group", rename_all = "snake_case")]
enum Outcome {
    Ready { audience: String },
    Confirmed { message_id: String },
    Unsupported,
    ReadOnly,
    Stale,
    Unconfirmed,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ResponseValue {
    Ok {
        value: Outcome,
    },
    Denied,
    Rejected {
        reason: String,
    },
    #[serde(other)]
    Unavailable,
}

fn unavailable(message: &str) -> Failure {
    Failure {
        message: message.into(),
        uncertain: false,
    }
}

fn unconfirmed() -> Failure {
    Failure {
        message: "Delivery unconfirmed. Check the saved message at the original Inbox.".into(),
        uncertain: true,
    }
}

fn unsupported(reason: &str) -> bool {
    let reason = reason.lines().next().unwrap_or_default();
    reason.contains("unknown variant `explicit_recipients`")
        || reason.contains("unknown variant `guarded_group_reply`")
        || matches!(
            reason,
            "unknown operator mail request" | "runtime error: unknown operator mail request"
        )
}

fn response(inbox: &dyn Inbox, request: &WorkspaceInboxOp) -> Option<Outcome> {
    match workspace::workspace_response(inbox, request) {
        Ok(Response::Value(value)) => match serde_json::from_str(&value) {
            Ok(ResponseValue::Ok { value }) => Some(value),
            Ok(ResponseValue::Denied) => Some(Outcome::ReadOnly),
            Ok(ResponseValue::Rejected { reason }) if unsupported(&reason) => {
                Some(Outcome::Unsupported)
            }
            Err(_) if value_is_previous_reply_wire(&value) => Some(Outcome::Unsupported),
            _ => None,
        },
        Ok(Response::Error(reason)) if unsupported(&reason) => Some(Outcome::Unsupported),
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Some(Outcome::Unsupported),
        _ => None,
    }
}

fn value_is_previous_reply_wire(value: &str) -> bool {
    // The preceding Butler responds to an unrecognized mode with this exact shape.
    serde_json::from_str::<serde_json::Value>(value).is_ok_and(|value| {
        value == serde_json::json!({"status": "ok", "value": {"group": "read_only"}})
    })
}

impl ScopedRequest {
    pub fn guard_explicit_reply(mut self, target: GroupReplyTarget) -> Result<Self, Failure> {
        let InboxOp::ThreadSend { message_id, .. } = &self.operation else {
            return Err(unavailable(
                "This request has no selected thread recipients.",
            ));
        };
        if target.source != self.source().destination() || &target.message_id != message_id {
            return Err(unavailable(
                "The selected recipients belong to a different Inbox.",
            ));
        }
        self.explicit_reply = Some(ExplicitReply {
            target,
            audience: None,
        });
        Ok(self)
    }

    pub fn uses_explicit_reply_confirmation(&self) -> bool {
        self.explicit_reply
            .as_ref()
            .is_some_and(|reply| reply.audience.is_some())
    }

    pub fn submit_explicit_reply(&mut self, inbox: &dyn Inbox) -> Option<Result<Reply, Failure>> {
        let (
            InboxOp::ThreadSend {
                recipients, text, ..
            },
            Some(request_id),
            Some(review),
        ) = (
            &self.operation,
            &self.request_id,
            self.explicit_reply.as_mut(),
        )
        else {
            return None;
        };
        let call = |intent, request_id| {
            response(
                inbox,
                &WorkspaceInboxOp::Scoped {
                    source: Some(review.target.source.clone()),
                    operation: InboxOp::GuardedGroupReply {
                        target: review.target.clone(),
                        action: GroupReplyAction::ExplicitRecipients {
                            recipients: recipients.clone(),
                            intent,
                        },
                    },
                    request_id,
                },
            )
        };
        let receive = |answer| match answer {
            Some(Outcome::Confirmed { message_id }) if !message_id.is_empty() => Ok(Reply::Sent {
                message_id,
                queued: false,
            }),
            Some(Outcome::Stale) => Err(unavailable(
                "The selected audience changed. Review your recipients. Draft kept.",
            )),
            Some(Outcome::ReadOnly) => Err(unavailable(
                "This Inbox no longer authorizes the reply. Draft kept.",
            )),
            _ => Err(unconfirmed()),
        };
        if let Some(audience) = &review.audience {
            return Some(receive(call(
                GroupReplySubsetIntent::Confirm {
                    text: text.clone(),
                    audience: audience.clone(),
                },
                Some(request_id.clone()),
            )));
        }
        match call(GroupReplySubsetIntent::Prepare, None) {
            Some(Outcome::Ready { audience }) if !audience.is_empty() => {
                let result = receive(call(
                    GroupReplySubsetIntent::Submit {
                        text: text.clone(),
                        audience: audience.clone(),
                    },
                    Some(request_id.clone()),
                ));
                review.audience = Some(audience);
                Some(result)
            }
            Some(Outcome::Unsupported) => {
                self.explicit_reply = None;
                Some(self.execute(inbox))
            }
            _ => Some(Err(unavailable(
                "Could not verify the selected thread recipients. Draft kept.",
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{GroupRecipient, InboxSource, RecipientRole, Request, Selection};
    use serde_json::json;
    use std::sync::Mutex;

    struct Port {
        old: bool,
        calls: Mutex<Vec<(&'static str, Option<String>)>>,
    }

    impl Inbox for Port {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("explicit reply must remain scoped to the original source");
        }

        fn workspace_inbox(&self, op: &WorkspaceInboxOp) -> io::Result<Response> {
            let WorkspaceInboxOp::Scoped {
                source,
                operation,
                request_id,
            } = op
            else {
                panic!("unexpected Inbox operation");
            };
            assert_eq!(source.as_deref(), Some("origin"));
            let mut calls = self.calls.lock().unwrap();
            let value = match operation {
                InboxOp::GuardedGroupReply {
                    action: GroupReplyAction::ExplicitRecipients { recipients, intent },
                    ..
                } => {
                    assert_eq!(recipients[0].role, RecipientRole::Cc);
                    match intent {
                        GroupReplySubsetIntent::Prepare => {
                            calls.push(("prepare", request_id.clone()));
                            if self.old {
                                json!({"group":"read_only"})
                            } else {
                                json!({"explicit_group":"ready","audience":"reviewed"})
                            }
                        }
                        GroupReplySubsetIntent::Submit { audience, .. } => {
                            assert_eq!(audience, "reviewed");
                            calls.push(("submit", request_id.clone()));
                            return Ok(Response::Uncertain);
                        }
                        GroupReplySubsetIntent::Confirm { audience, .. } => {
                            assert_eq!(audience, "reviewed");
                            calls.push(("confirm", request_id.clone()));
                            json!({"explicit_group":"confirmed","message_id":"saved"})
                        }
                    }
                }
                InboxOp::ThreadSend { recipients, .. } if self.old => {
                    assert_eq!(recipients[0].role, RecipientRole::Cc);
                    calls.push(("legacy", request_id.clone()));
                    json!({"message_id":"saved"})
                }
                _ => panic!("unexpected Inbox operation"),
            };
            Ok(Response::Value(
                json!({"status":"ok", "value":value}).to_string(),
            ))
        }
    }

    fn scoped() -> ScopedRequest {
        Request::Group(InboxOp::ThreadSend {
            message_id: "parent".into(),
            text: "Reply".into(),
            recipients: vec![GroupRecipient {
                session: "member".into(),
                instance_id: "exact".into(),
                node: None,
                role: RecipientRole::Cc,
            }],
        })
        .scoped_with_request_id(
            InboxSource::local("origin".into()),
            None,
            "same-request".into(),
        )
        .and_then(|request| {
            request.guard_explicit_reply(GroupReplyTarget {
                source: "origin".into(),
                thread_id: "root".into(),
                message_id: "parent".into(),
                operator_id: "operator".into(),
            })
        })
        .unwrap_or_else(|failure| panic!("{}", failure.message))
    }

    #[test]
    fn original_roles_survive_preflight_and_confirmation_uses_one_request() {
        let same = Some("same-request".to_owned());
        let port = Port {
            old: false,
            calls: Mutex::default(),
        };
        let mut request = scoped();
        assert!(request
            .submit_explicit_reply(&port)
            .unwrap()
            .is_err_and(|failure| failure.uncertain));
        assert!(request.uses_explicit_reply_confirmation());
        assert!(matches!(
            request.submit_explicit_reply(&port),
            Some(Ok(Reply::Sent { queued: false, .. }))
        ));
        assert_eq!(
            *port.calls.lock().unwrap(),
            [
                ("prepare", None),
                ("submit", same.clone()),
                ("confirm", same.clone())
            ]
        );

        let old = Port {
            old: true,
            calls: Mutex::default(),
        };
        assert!(matches!(
            scoped().submit_explicit_reply(&old),
            Some(Ok(Reply::Sent { .. }))
        ));
        assert_eq!(
            *old.calls.lock().unwrap(),
            [("prepare", None), ("legacy", same)]
        );
    }
}
