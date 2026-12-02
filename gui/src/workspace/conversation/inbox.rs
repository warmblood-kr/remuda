//! The workspace inbox contract and native daemon adapter.

use crate::workspace::Selection;
use remuda_core::{
    protocol::{Request as DaemonRequest, Response},
    workspace::inbox::InboxOp,
};
use serde::Deserialize;
use std::{io, time::Duration};

pub(in crate::workspace) trait Inbox: Send + Sync {
    fn supports(&self, selection: &Selection) -> bool;
    fn request(&self, selection: &Selection, command: InboxOp) -> io::Result<Response>;

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        selection.peer.as_deref()
    }
}

pub(super) struct NativeInbox;

impl Inbox for NativeInbox {
    fn supports(&self, _: &Selection) -> bool {
        true
    }

    fn request(&self, _: &Selection, command: InboxOp) -> io::Result<Response> {
        remuda::connection::local::request_with_timeout(
            &remuda::daemon::socket_path("default"),
            &DaemonRequest::LocalOperatorInbox(command),
            Duration::from_secs(8),
        )
    }
}

#[cfg(target_os = "ios")]
pub(in crate::workspace) struct PairedInbox(
    pub remuda::cluster::operator::pairing::PairedConnection,
);

#[cfg(target_os = "ios")]
impl Inbox for PairedInbox {
    fn supports(&self, selection: &Selection) -> bool {
        selection.peer.is_some()
    }

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        selection
            .peer
            .as_deref()
            .filter(|node| *node != self.0.inbox_home())
    }

    fn request(&self, _: &Selection, command: InboxOp) -> io::Result<Response> {
        use remuda::cluster::operator::pairing::PairedConnection;

        let request_id = if matches!(command, InboxOp::Send { .. } | InboxOp::Reply { .. }) {
            Some(PairedConnection::new_inbox_request_id()?)
        } else {
            None
        };
        self.0
            .inbox_request(self.0.inbox_home(), &command, request_id.as_deref())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PageMove {
    Current,
    Older,
    Newer,
}

#[derive(Clone)]
pub(super) enum Request {
    Page(Option<u64>, PageMove),
    Open(String),
    Send {
        text: String,
        reply_to: Option<String>,
    },
}

#[derive(Deserialize)]
pub(super) struct Page {
    pub(super) messages: Vec<Message>,
    pub(super) next_after_seq: Option<u64>,
}

#[derive(Clone, Deserialize)]
pub(super) struct Message {
    pub(super) message_id: String,
    thread_id: String,
    in_reply_to: Option<String>,
    pub(super) from: Sender,
    pub(super) subject: String,
    pub(super) created_at: String,
    pub(super) text: String,
    pub(super) is_read: bool,
    pub(super) receipt_of: Option<String>,
}

#[derive(Clone, Deserialize)]
pub(super) struct Sender {
    pub(super) alias: String,
    pub(super) kind: Option<String>,
}

impl Message {
    pub(super) fn is_reply(&self) -> bool {
        self.in_reply_to.is_some() && self.message_id != self.thread_id
    }

    pub(super) fn can_reply(&self) -> bool {
        self.from.kind.as_deref() != Some("operator") && self.receipt_of.is_none()
    }
}

pub(super) enum Reply {
    Page(Page),
    Opened(Message),
    Sent { queued: bool },
}

pub(super) struct Failure {
    pub(super) message: String,
    pub(super) uncertain: bool,
}

impl Failure {
    fn unknown(request: &Request) -> Self {
        if matches!(request, Request::Send { .. }) {
            Self {
                message:
                    "Delivery unconfirmed. Draft kept. Check the conversation before sending again."
                        .into(),
                uncertain: true,
            }
        } else {
            Self {
                message: "Could not load the conversation from Butler.".into(),
                uncertain: false,
            }
        }
    }
}

pub(super) type ResultPage = (Selection, Request, Result<Reply, Failure>);

impl Request {
    pub(super) fn execute(
        &self,
        inbox: &dyn Inbox,
        selection: &Selection,
    ) -> Result<Reply, Failure> {
        let session = &selection.name;
        let instance = &selection.instance;
        let node = inbox.remote_node(selection).map(str::to_owned);
        let command = match self {
            Self::Page(after_seq, _) => InboxOp::List {
                session: session.clone(),
                instance_id: instance.clone(),
                node,
                after_seq: *after_seq,
            },
            Self::Open(message_id) => InboxOp::Open {
                message_id: message_id.clone(),
            },
            Self::Send {
                text,
                reply_to: None,
            } => InboxOp::Send {
                session: session.clone(),
                instance_id: instance.clone(),
                node,
                text: text.clone(),
                subject: None,
            },
            Self::Send {
                text,
                reply_to: Some(parent),
            } => InboxOp::Reply {
                session: session.clone(),
                instance_id: instance.clone(),
                node,
                message_id: parent.clone(),
                text: text.clone(),
            },
        };
        match inbox.request(selection, command) {
            Ok(Response::Value(json)) => self.decode(&json).ok_or_else(|| Failure::unknown(self)),
            Ok(Response::Error(message)) => Err(Failure {
                message,
                uncertain: false,
            }),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::Unsupported
                ) =>
            {
                Err(Failure {
                    message: error.to_string(),
                    uncertain: false,
                })
            }
            _ => Err(Failure::unknown(self)),
        }
    }

    fn decode(&self, json: &str) -> Option<Reply> {
        #[derive(Deserialize)]
        struct Sent {
            message_id: String,
            delivery: Option<String>,
        }
        match self {
            Self::Page(_, _) => serde_json::from_str(json).ok().map(Reply::Page),
            Self::Open(id) => serde_json::from_str::<Message>(json)
                .ok()
                .filter(|message| &message.message_id == id)
                .map(Reply::Opened),
            Self::Send { .. } => serde_json::from_str::<Sent>(json)
                .ok()
                .filter(|receipt| !receipt.message_id.is_empty())
                .map(|receipt| Reply::Sent {
                    queued: receipt.delivery.as_deref() == Some("queued"),
                }),
        }
    }
}
