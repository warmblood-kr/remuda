//! IPC compatibility for workspace document requests and replies.

use super::{valid_id, DocumentRequest, Outcome, Receipt, WorkspaceDelivery};
use crate::drive::{chunk::DriveChunk, listing::DriveListing};
use remuda_core::protocol::{Request, Response, WorkspaceDocumentOp};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;
use std::time::Duration;

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Outcome(Outcome),
    Event(Option<DocumentRequest>),
    Document(String),
    Directory(DriveListing),
    WorkspacePeers(Vec<String>),
    Chunk(DriveChunk),
    DocumentChanged,
    Accepted,
    Denied,
    Invalid,
    ReadFailed,
}

impl Reply {
    /// Only an event response may deliver a request to the subscription.
    pub fn into_polled_document(self) -> Option<DocumentRequest> {
        match self {
            Self::Event(request) => request,
            _ => None,
        }
    }

    /// A transport reply confirms a receipt only when the listener accepted it.
    pub fn confirm_receipt(self) -> io::Result<()> {
        match self {
            Self::Accepted => Ok(()),
            Self::Denied => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "document receipt refused",
            )),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid document receipt reply",
            )),
        }
    }
}

const OPERATOR_SUBSCRIBER_PREFIX: &str = "operator-";

fn operator_subscriber_id(key: &[u8; 32], window: &str) -> Option<String> {
    use std::fmt::Write as _;

    if !valid_id(window) {
        return None;
    }
    let mut instance = OPERATOR_SUBSCRIBER_PREFIX.to_owned();
    for byte in key {
        write!(instance, "{byte:02x}").expect("formatting into a String cannot fail");
    }
    instance.push('-');
    instance.push_str(window);
    valid_id(&instance).then_some(instance)
}

pub(crate) fn respond_local(
    delivery: &WorkspaceDelivery,
    operation: WorkspaceDocumentOp,
) -> Response {
    if matches!(&operation,
        WorkspaceDocumentOp::Poll { instance, .. } | WorkspaceDocumentOp::Finish { instance, .. }
            if instance.starts_with(OPERATOR_SUBSCRIBER_PREFIX)
    ) {
        return encode_reply(Reply::Denied);
    }
    respond(delivery, operation)
}

/// Handle a document operation from a connection authorized for this operator.
pub fn respond_operator(
    delivery: &WorkspaceDelivery,
    operator_key: &[u8; 32],
    mut operation: WorkspaceDocumentOp,
) -> Response {
    match operation {
        WorkspaceDocumentOp::Poll {
            ref mut instance, ..
        }
        | WorkspaceDocumentOp::Finish {
            ref mut instance, ..
        } => {
            let Some(principal) = operator_subscriber_id(operator_key, instance) else {
                return encode_reply(Reply::Invalid);
            };
            *instance = principal;
            respond(delivery, operation)
        }
        _ => encode_reply(Reply::Denied),
    }
}

/// Wait for a document event for a window on a connection whose operator key
/// has already been authenticated and authorized to receive workspace documents.
/// `after` suppresses an event sent on this connection while it awaits a receipt.
pub fn wait_operator(
    delivery: &WorkspaceDelivery,
    operator_key: &[u8; 32],
    window: &str,
    after: Option<&DocumentRequest>,
    wait: Duration,
) -> Reply {
    let Some(instance) = operator_subscriber_id(operator_key, window) else {
        return Reply::Invalid;
    };
    match delivery.wait_for_event(&instance, after, wait) {
        Ok(event) => Reply::Event(event),
        Err(outcome) => Reply::Outcome(outcome),
    }
}

fn respond(delivery: &WorkspaceDelivery, operation: WorkspaceDocumentOp) -> Response {
    let answer = match operation {
        WorkspaceDocumentOp::Poll { instance, known }
            if valid_id(&instance) && known.len() <= super::MAX_PENDING =>
        {
            let mut delivery = delivery.lock();
            match delivery.poll_skipping(&instance, std::time::Instant::now(), |request| {
                known.iter().any(|key| key.identifies(request))
            }) {
                Ok(event) => Reply::Event(event),
                Err(outcome) => Reply::Outcome(outcome),
            }
        }
        WorkspaceDocumentOp::Finish {
            instance,
            request,
            outcome,
        } if valid_id(&instance) => {
            let mut delivery = delivery.lock();
            if delivery.finish(&instance, &request, outcome, std::time::Instant::now()) {
                Reply::Accepted
            } else {
                Reply::Denied
            }
        }
        _ => Reply::Invalid,
    };
    encode_reply(answer)
}

pub(crate) fn encode_reply(answer: Reply) -> Response {
    serde_json::to_string(&answer)
        .map_or_else(|error| Response::error(error.to_string()), Response::Value)
}

pub fn poll(
    instance: &str,
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<Option<DocumentRequest>> {
    poll_excluding(instance, &[], send)
}

pub fn poll_excluding(
    instance: &str,
    known: &[DocumentRequest],
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<Option<DocumentRequest>> {
    send(WorkspaceDocumentOp::Poll {
        instance: instance.to_owned(),
        known: known.iter().map(DocumentRequest::key).collect(),
    })
    .map(Reply::into_polled_document)
}

pub fn finish(
    instance: &str,
    (request, outcome): Receipt,
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<()> {
    send(WorkspaceDocumentOp::Finish {
        instance: instance.to_owned(),
        request,
        outcome,
    })
    .and_then(Reply::confirm_receipt)
}

pub fn decode_reply(response: Response) -> io::Result<Reply> {
    match response {
        Response::Value(value) => serde_json::from_str(&value).map_err(io::Error::other),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::other("unexpected workspace document response")),
    }
}

pub fn daemon_request(socket: &Path, request: &Request) -> io::Result<Response> {
    crate::connection::local::request_with_timeout(socket, request, Duration::from_secs(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_distinguishes_acceptance_refusal_and_invalid_replies() {
        let submit = |reply| {
            finish(
                "window",
                (
                    DocumentRequest {
                        id: "open-test".into(),
                        uri: "remuda:///shared/test.md".into(),
                        origin: None,
                    },
                    Outcome::Displayed,
                ),
                |_| Ok(reply),
            )
        };

        assert!(submit(Reply::Accepted).is_ok());
        assert_eq!(
            submit(Reply::Denied).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        for reply in [Reply::Invalid, Reply::Event(None)] {
            assert_eq!(
                submit(reply).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn polling_with_a_known_request_can_deliver_another_on_the_same_wire() {
        let delivery = WorkspaceDelivery::default();
        let a = DocumentRequest {
            id: "a".into(),
            uri: "remuda:///a".into(),
            origin: None,
        };
        let b = DocumentRequest {
            id: "b".into(),
            uri: "remuda:///b".into(),
            origin: None,
        };
        let poll = |input| {
            let op = serde_json::from_value(input).unwrap();
            decode_reply(respond_local(&delivery, op)).unwrap()
        };
        let legacy = serde_json::json!({"Poll":{"instance":"window"}});
        assert!(matches!(poll(legacy.clone()), Reply::Event(None)));
        assert_eq!(delivery.publish(a.clone()), Outcome::Pending);
        assert_eq!(delivery.publish(b.clone()), Outcome::Pending);
        assert!(matches!(poll(legacy.clone()), Reply::Event(Some(event)) if event == a));
        let modern = serde_json::json!({"Poll":{"instance":"window", "known":[{"id":"a"}]}});
        assert!(matches!(poll(modern), Reply::Event(Some(event)) if event == b));
        assert!(matches!(poll(legacy), Reply::Event(Some(event)) if event == a));
    }

    #[test]
    fn waiting_and_polling_windows_share_publications_and_receipts() {
        let delivery = WorkspaceDelivery::default();
        let request = DocumentRequest {
            id: "open-1".into(),
            uri: "remuda:///shared/test.md".into(),
            origin: None,
        };
        let poll = || WorkspaceDocumentOp::Poll {
            instance: "local-window".into(),
            known: Vec::new(),
        };
        let finish = || WorkspaceDocumentOp::Finish {
            instance: "window-1".into(),
            request: request.clone(),
            outcome: Outcome::Displayed,
        };
        let operator = [1; 32];
        let local_poll = || decode_reply(respond_local(&delivery, poll())).unwrap();
        assert!(matches!(local_poll(), Reply::Event(None)));
        assert!(matches!(
            wait_operator(&delivery, &operator, "window-1", None, Duration::ZERO),
            Reply::Event(None)
        ));
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                wait_operator(
                    &delivery,
                    &operator,
                    "window-1",
                    None,
                    Duration::from_secs(2),
                )
            });
            assert_eq!(delivery.publish(request.clone()), Outcome::Pending);
            assert!(matches!(local_poll(), Reply::Event(Some(got)) if got == request));
            assert!(matches!(waiting.join().unwrap(), Reply::Event(Some(got)) if got == request));
        });

        // A connected stream suppresses its pending delivery. A reconnect
        // with the same window can recover it until presentation is confirmed.
        assert!(matches!(
            wait_operator(
                &delivery,
                &operator,
                "window-1",
                Some(&request),
                Duration::ZERO
            ),
            Reply::Event(None)
        ));
        assert!(matches!(
            wait_operator(&delivery, &operator, "window-1", None, Duration::ZERO),
            Reply::Event(Some(got)) if got == request
        ));
        let receipt = |key| decode_reply(respond_operator(&delivery, &key, finish())).unwrap();
        assert!(matches!(receipt([2; 32]), Reply::Denied));
        assert!(matches!(receipt(operator), Reply::Accepted));
        assert!(matches!(
            wait_operator(&delivery, &operator, "window-1", None, Duration::ZERO),
            Reply::Event(None)
        ));
        assert!(matches!(local_poll(), Reply::Event(Some(got)) if got == request));
    }

    #[test]
    fn workspace_operator_subscribers_are_stable_and_device_scoped() {
        let id = super::operator_subscriber_id(&[1; 32], "window-1").unwrap();
        assert_eq!(
            id,
            super::operator_subscriber_id(&[1; 32], "window-1").unwrap()
        );
        assert_ne!(
            id,
            super::operator_subscriber_id(&[2; 32], "window-1").unwrap()
        );
        assert_ne!(
            id,
            super::operator_subscriber_id(&[1; 32], "window-2").unwrap()
        );
        assert!(id.starts_with(super::OPERATOR_SUBSCRIBER_PREFIX));
        assert!(super::operator_subscriber_id(&[1; 32], "").is_none());
        assert!(super::operator_subscriber_id(&[1; 32], "path/window").is_none());
        assert!(super::operator_subscriber_id(&[1; 32], &"x".repeat(55)).is_none());

        let delivery = WorkspaceDelivery::default();
        let request = DocumentRequest {
            id: "open-1".into(),
            uri: "remuda:///shared/test.md".into(),
            origin: None,
        };
        let poll = |instance: &str| WorkspaceDocumentOp::Poll {
            instance: instance.into(),
            known: Vec::new(),
        };
        let finish = |instance: &str| WorkspaceDocumentOp::Finish {
            instance: instance.into(),
            request: request.clone(),
            outcome: Outcome::Displayed,
        };
        let operator = |key, operation| {
            decode_reply(respond_operator(&delivery, &[key; 32], operation)).unwrap()
        };
        let local = |operation| decode_reply(respond_local(&delivery, operation)).unwrap();
        assert!(matches!(local(poll(&id)), Reply::Denied));
        assert!(matches!(operator(1, poll("window-1")), Reply::Event(None)));
        assert_eq!(delivery.publish(request.clone()), Outcome::Pending);
        assert!(matches!(operator(1, poll("window-1")), Reply::Event(Some(got)) if got == request));
        assert!(matches!(local(finish(&id)), Reply::Denied));
        assert!(matches!(operator(2, finish("window-1")), Reply::Denied));
        assert!(matches!(operator(1, finish("window-1")), Reply::Accepted));
        assert!(matches!(operator(1, poll("window-1")), Reply::Event(None)));
    }
}
