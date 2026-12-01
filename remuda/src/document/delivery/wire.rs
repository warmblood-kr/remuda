//! IPC compatibility for workspace document requests and replies.

use super::{valid_id, Delivery, DocumentRequest, Receipt};
use crate::cluster::operator::browser::{self, Operation, Reply};
use remuda_core::protocol::{Request, Response, WorkspaceDocumentOp};
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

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
    delivery: &Mutex<Delivery>,
    operation: WorkspaceDocumentOp,
) -> Response {
    if matches!(&operation,
        WorkspaceDocumentOp::Poll { instance } | WorkspaceDocumentOp::Finish { instance, .. }
            if instance.starts_with(OPERATOR_SUBSCRIBER_PREFIX)
    ) {
        return encode_reply(Reply::Denied);
    }
    respond(delivery, operation)
}

pub(crate) fn respond_operator(
    delivery: &Mutex<Delivery>,
    operator_key: &[u8; 32],
    mut operation: WorkspaceDocumentOp,
) -> Response {
    match operation {
        WorkspaceDocumentOp::Poll { ref mut instance }
        | WorkspaceDocumentOp::Finish {
            ref mut instance, ..
        } => {
            let Some(principal) = operator_subscriber_id(operator_key, instance) else {
                return encode_reply(Reply::Invalid);
            };
            *instance = principal;
            respond(delivery, operation)
        }
        WorkspaceDocumentOp::ReadChunk {
            uri,
            offset,
            revision,
        } => encode_reply(browser::paired_drive(Operation::ReadChunk {
            uri,
            offset,
            revision,
        })),
        _ => encode_reply(Reply::Denied),
    }
}

fn respond(delivery: &Mutex<Delivery>, operation: WorkspaceDocumentOp) -> Response {
    let answer = match operation {
        WorkspaceDocumentOp::Peers => {
            let peers = crate::cluster::membership::nodes::load()
                .ok()
                .flatten()
                .map_or_else(Vec::new, |(local, registry)| {
                    registry
                        .authorized_nodes
                        .into_iter()
                        .filter(|peer| {
                            peer.node_fp != local.node_fp
                                && peer.endpoint.is_some()
                                && peer.state
                                    == crate::cluster::membership::registry::NodeState::Admitted
                        })
                        .take(16)
                        .map(|peer| peer.node_fp)
                        .collect()
                });
            Reply::WorkspacePeers(peers)
        }
        WorkspaceDocumentOp::List { directory, after } => {
            match browser::list_local_drive(directory.as_deref(), after.as_deref()) {
                Ok(listing) => Reply::Directory(listing),
                Err(_) => Reply::ReadFailed,
            }
        }
        WorkspaceDocumentOp::ReadChunk {
            uri,
            offset,
            revision,
        } => browser::workspace_document_read(&uri, offset, revision.as_deref()),
        WorkspaceDocumentOp::Poll { instance } if valid_id(&instance) => {
            let mut delivery = delivery
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match delivery.poll(&instance, std::time::Instant::now()) {
                Ok(event) => Reply::Event(event),
                Err(outcome) => Reply::Outcome(outcome),
            }
        }
        WorkspaceDocumentOp::Finish {
            instance,
            request,
            outcome,
        } if valid_id(&instance) => {
            let mut delivery = delivery
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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

fn encode_reply(answer: Reply) -> Response {
    serde_json::to_string(&answer)
        .map_or_else(|error| Response::error(error.to_string()), Response::Value)
}

pub fn poll(
    instance: &str,
    send: impl FnOnce(WorkspaceDocumentOp) -> io::Result<Reply>,
) -> io::Result<Option<DocumentRequest>> {
    send(WorkspaceDocumentOp::Poll {
        instance: instance.to_owned(),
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
    .map(|_| ())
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
    use crate::document::delivery::Outcome;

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

        let delivery = Mutex::new(Delivery::default());
        let request = DocumentRequest {
            id: "open-1".into(),
            uri: "remuda:///shared/test.md".into(),
            origin: None,
        };
        let poll = |instance: &str| WorkspaceDocumentOp::Poll {
            instance: instance.into(),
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
        assert_eq!(
            delivery
                .lock()
                .unwrap()
                .publish_workspace(request.clone(), std::time::Instant::now()),
            Outcome::Pending
        );
        assert!(matches!(operator(1, poll("window-1")), Reply::Event(Some(got)) if got == request));
        assert!(matches!(local(finish(&id)), Reply::Denied));
        assert!(matches!(operator(2, finish("window-1")), Reply::Denied));
        assert!(matches!(operator(1, finish("window-1")), Reply::Accepted));
        assert!(matches!(operator(1, poll("window-1")), Reply::Event(None)));
    }
}
