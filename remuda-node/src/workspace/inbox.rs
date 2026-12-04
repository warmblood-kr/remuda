//! Inbox projections and authenticated service ports shared by workspace views.

use crate::{cluster::operator::pairing::PairedConnection, connection};
use remuda_core::{
    protocol::{Request as DaemonRequest, Response},
    workspace::inbox::InboxOp,
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub use remuda_core::workspace::catalog::Selection;
pub use remuda_core::workspace::inbox::{GroupRecipient, RecipientRole};

pub trait Inbox: Send + Sync {
    fn supports(&self, selection: &Selection) -> bool;
    /// Send an already scoped operation. Mailbox-wide queries have no live selection.
    fn request(&self, command: InboxOp) -> io::Result<Response>;

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        selection.peer.as_deref()
    }
}

pub struct NativeInbox(PathBuf);

impl NativeInbox {
    pub fn new(path: &Path) -> Self {
        Self(path.into())
    }
}

impl Inbox for NativeInbox {
    fn supports(&self, _: &Selection) -> bool {
        true
    }

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        connection::local::request_with_timeout(
            &self.0,
            &DaemonRequest::LocalOperatorInbox(command),
            Duration::from_secs(8),
        )
    }
}

pub struct PairedInbox(pub PairedConnection);

impl PairedInbox {
    /// Scope one logical submission to its existing ID, including an explicit replay.
    pub fn with_request_id<'a>(&'a self, request_id: &'a str) -> impl Inbox + 'a {
        PairedInboxRequest {
            inbox: self,
            request_id,
        }
    }
}

struct PairedInboxRequest<'a> {
    inbox: &'a PairedInbox,
    request_id: &'a str,
}

impl Inbox for PairedInboxRequest<'_> {
    fn supports(&self, selection: &Selection) -> bool {
        self.inbox.supports(selection)
    }

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        self.inbox.remote_node(selection)
    }

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        self.inbox
            .0
            .inbox_request(self.inbox.0.inbox_home(), &command, Some(self.request_id))
    }
}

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

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        let request_id = if command.is_write() {
            Some(PairedConnection::new_inbox_request_id()?)
        } else {
            None
        };
        self.0
            .inbox_request(self.0.inbox_home(), &command, request_id.as_deref())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageMove {
    Current,
    Older,
    Newer,
}

#[derive(Clone)]
pub enum Request {
    Page(Option<u64>, PageMove),
    Thread {
        thread_id: String,
        after_seq: Option<u64>,
        movement: PageMove,
    },
    Open(String),
    Send {
        text: String,
        reply_to: Option<String>,
        subject: Option<String>,
    },
    Group(InboxOp),
}

#[derive(Deserialize, Serialize)]
pub struct Page {
    pub messages: Vec<Message>,
    pub next_after_seq: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Message {
    pub message_id: String,
    pub thread_id: String,
    in_reply_to: Option<String>,
    pub from: Sender,
    pub subject: String,
    pub created_at: String,
    pub text: String,
    pub is_read: bool,
    pub receipt_of: Option<String>,
    pub forward_of: Option<String>,
    #[serde(default)]
    pub recipients: Vec<Recipient>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Recipient {
    pub role: RecipientRole,
    pub address: Sender,
    pub is_read: Option<bool>,
    pub delivery: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Sender {
    pub alias: String,
    pub kind: Option<String>,
    pub host: Option<String>,
}

impl Message {
    pub fn in_reply_to_id(&self) -> Option<&str> {
        self.in_reply_to.as_deref()
    }

    pub fn is_reply(&self) -> bool {
        self.in_reply_to.is_some() && self.message_id != self.thread_id
    }

    pub fn can_reply(&self) -> bool {
        self.from.kind.as_deref() != Some("operator") && self.receipt_of.is_none()
    }
}

pub enum Reply {
    Page(Page),
    Opened(Box<Message>),
    Sent { queued: bool },
}

pub struct Failure {
    pub message: String,
    pub uncertain: bool,
}

impl Failure {
    fn unknown(request: &Request) -> Self {
        if request.is_write() {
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

impl Request {
    pub fn page_movement(&self) -> Option<(Option<u64>, PageMove)> {
        match self {
            Self::Page(cursor, movement)
            | Self::Thread {
                after_seq: cursor,
                movement,
                ..
            } => Some((*cursor, *movement)),
            _ => None,
        }
    }

    pub fn sent_text(&self) -> Option<&str> {
        match self {
            Self::Send { text, .. }
            | Self::Group(InboxOp::SendMany { text, .. } | InboxOp::ReplyAll { text, .. }) => {
                Some(text)
            }
            Self::Group(InboxOp::Forward { text, .. }) => Some(text.as_deref().unwrap_or("")),
            _ => None,
        }
    }

    pub fn is_write(&self) -> bool {
        match self {
            Self::Send { .. } => true,
            Self::Group(command) => command.is_write(),
            Self::Open(_) | Self::Page(_, _) | Self::Thread { .. } => false,
        }
    }

    pub fn execute(&self, inbox: &dyn Inbox, selection: &Selection) -> Result<Reply, Failure> {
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
                subject,
            } => InboxOp::Send {
                session: session.clone(),
                instance_id: instance.clone(),
                node,
                text: text.clone(),
                subject: subject.clone(),
            },
            Self::Send {
                text,
                reply_to: Some(parent),
                ..
            } => InboxOp::Reply {
                session: session.clone(),
                instance_id: instance.clone(),
                node,
                message_id: parent.clone(),
                text: text.clone(),
            },
            Self::Group(command) => command.clone(),
            Self::Thread { .. } => return self.execute_archive(inbox),
        };
        self.execute_command(inbox, command)
    }

    pub fn execute_archive(&self, inbox: &dyn Inbox) -> Result<Reply, Failure> {
        let command = match self {
            Self::Page(after_seq, _) => InboxOp::Archive {
                after_seq: *after_seq,
                member_id: None,
                thread_id: None,
            },
            Self::Thread {
                thread_id,
                after_seq,
                ..
            } => InboxOp::Archive {
                after_seq: *after_seq,
                member_id: None,
                thread_id: Some(thread_id.clone()),
            },
            Self::Open(message_id) => InboxOp::Open {
                message_id: message_id.clone(),
            },
            Self::Group(command) => command.clone(),
            Self::Send { .. } => {
                return Err(Failure {
                    message: "Choose a session to send a message.".into(),
                    uncertain: false,
                })
            }
        };
        self.execute_command(inbox, command)
    }

    fn execute_command(&self, inbox: &dyn Inbox, command: InboxOp) -> Result<Reply, Failure> {
        match inbox.request(command) {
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
            Self::Page(_, _) | Self::Thread { .. } => {
                serde_json::from_str(json).ok().map(Reply::Page)
            }
            Self::Open(id) => serde_json::from_str::<Box<Message>>(json)
                .ok()
                .filter(|message| &message.message_id == id)
                .map(Reply::Opened),
            Self::Send { .. } | Self::Group(_) => serde_json::from_str::<Sent>(json)
                .ok()
                .filter(|receipt| !receipt.message_id.is_empty())
                .map(|receipt| Reply::Sent {
                    queued: receipt.delivery.as_deref() == Some("queued"),
                }),
        }
    }
}
