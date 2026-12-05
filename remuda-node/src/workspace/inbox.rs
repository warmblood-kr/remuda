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
pub use remuda_core::workspace::inbox::{GroupRecipient, InboxRoutes, RecipientRole};

pub trait Inbox: Send + Sync {
    fn supports(&self, selection: &Selection) -> bool;
    /// Send an already scoped operation. Mailbox-wide queries have no live selection.
    fn request(&self, command: InboxOp) -> io::Result<Response>;

    /// Provisioned destinations. A successful scoped read establishes whether
    /// the destination currently accepts the operator and has a loaded inbox.
    fn routes(&self) -> io::Result<InboxRoutes> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "scoped inbox unavailable",
        ))
    }

    /// Submit one operation to its stable mailbox destination. Write retries
    /// reuse the original destination, command and request ID.
    fn request_at(
        &self,
        _target: &str,
        _command: InboxOp,
        _request_id: Option<&str>,
    ) -> io::Result<Response> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "scoped inbox unavailable",
        ))
    }

    fn remote_node<'a>(&self, selection: &'a Selection) -> Option<&'a str> {
        selection.peer.as_deref()
    }
}

pub struct NativeInbox(PathBuf);

impl NativeInbox {
    pub fn new(path: &Path) -> Self {
        Self(path.into())
    }

    fn local_request(&self, request: &DaemonRequest) -> io::Result<Response> {
        connection::local::request_with_timeout(&self.0, request, Duration::from_secs(8))
    }
}

impl Inbox for NativeInbox {
    fn supports(&self, _: &Selection) -> bool {
        true
    }

    fn request(&self, command: InboxOp) -> io::Result<Response> {
        self.local_request(&DaemonRequest::LocalOperatorInbox(command))
    }

    fn routes(&self) -> io::Result<InboxRoutes> {
        decode_routes(self.local_request(&DaemonRequest::LocalOperatorInboxRoutes)?)
    }

    fn request_at(
        &self,
        target: &str,
        command: InboxOp,
        request_id: Option<&str>,
    ) -> io::Result<Response> {
        self.local_request(&DaemonRequest::LocalOperatorInboxAt {
            destination: target.to_owned(),
            operation: command,
            request_id: request_id.map(str::to_owned),
        })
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

    fn routes(&self) -> io::Result<InboxRoutes> {
        decode_routes(self.0.inbox_routes()?)
    }

    fn request_at(
        &self,
        target: &str,
        command: InboxOp,
        request_id: Option<&str>,
    ) -> io::Result<Response> {
        self.0.inbox_request(target, &command, request_id)
    }
}

fn decode_routes(response: Response) -> io::Result<InboxRoutes> {
    match response {
        Response::Value(routes) => serde_json::from_str(&routes).map_err(io::Error::other),
        Response::RateLimited => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "inbox gateway is busy",
        )),
        Response::Error(reason)
            if reason.contains("access denied")
                || reason.contains("requires the local operator") =>
        {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, reason))
        }
        Response::Error(reason) => Err(io::Error::other(reason)),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "scoped inbox unavailable",
        )),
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
    History {
        thread_id: Option<String>,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_before_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seq: Option<u64>,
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
    Sent { message_id: String, queued: bool },
}

pub struct Failure {
    pub message: String,
    pub uncertain: bool,
}

impl Failure {
    /// Only an older daemon or Butler rejects a valid history operation this way.
    pub fn history_unsupported(&self) -> bool {
        let first_line = self.message.lines().next().unwrap_or_default();
        let reason = first_line
            .strip_prefix("bad request: ")
            .unwrap_or(first_line);
        reason.starts_with("unknown variant `history`, expected one of `list`, `archive`,")
            || matches!(
                reason,
                "unknown operator mail request" | "runtime error: unknown operator mail request"
            )
    }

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
            Self::Open(_) | Self::Page(_, _) | Self::Thread { .. } | Self::History { .. } => false,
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
            Self::History {
                thread_id,
                before_seq,
                after_seq,
            } => InboxOp::History {
                session: Some(session.clone()),
                instance_id: Some(instance.clone()),
                node,
                thread_id: thread_id.clone(),
                before_seq: *before_seq,
                after_seq: *after_seq,
            },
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
            Self::History {
                thread_id,
                before_seq,
                after_seq,
            } => InboxOp::History {
                session: None,
                instance_id: None,
                node: None,
                thread_id: thread_id.clone(),
                before_seq: *before_seq,
                after_seq: *after_seq,
            },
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
            Self::Page(_, _) | Self::Thread { .. } | Self::History { .. } => {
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
                    message_id: receipt.message_id,
                    queued: receipt.delivery.as_deref() == Some("queued"),
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn history_preserves_scope_and_decodes_both_cursors() {
        struct HistoryBackend(Mutex<Vec<InboxOp>>);

        impl Inbox for HistoryBackend {
            fn supports(&self, _: &Selection) -> bool {
                true
            }

            fn request(&self, command: InboxOp) -> io::Result<Response> {
                assert!(!command.is_write());
                self.0.lock().unwrap().push(command);
                Ok(Response::Value(
                    r#"{"messages":[],"previous_before_seq":20,"newest_seq":30}"#.into(),
                ))
            }
        }

        let backend = HistoryBackend(Mutex::new(Vec::new()));
        let scope = Selection {
            name: "agent".into(),
            instance: "instance".into(),
            peer: Some("peer".into()),
        };
        let request = Request::History {
            thread_id: Some("thread".into()),
            before_seq: Some(42),
            after_seq: None,
        };

        let Ok(Reply::Page(page)) = request.execute(&backend, &scope) else {
            panic!("history page not decoded");
        };
        assert_eq!(page.previous_before_seq, Some(20));
        assert_eq!(page.newest_seq, Some(30));
        assert_eq!(page.next_after_seq, None);
        assert!(matches!(
            request.execute_archive(&backend),
            Ok(Reply::Page(_))
        ));

        let requests = backend.0.into_inner().unwrap();
        assert!(matches!(
            requests.as_slice(),
            [
                InboxOp::History {
                    session: Some(session),
                    instance_id: Some(instance),
                    node: Some(node),
                    thread_id: Some(thread),
                    before_seq: Some(42),
                    after_seq: None,
                },
                InboxOp::History {
                    session: None,
                    instance_id: None,
                    node: None,
                    thread_id: Some(archive_thread),
                    before_seq: Some(42),
                    after_seq: None,
                }
            ] if session == "agent" && instance == "instance" && node == "peer"
                && thread == "thread" && archive_thread == "thread"
        ));
    }

    #[test]
    fn history_compatibility_fallback_requires_an_explicit_legacy_rejection() {
        let failure = |message: &str| Failure {
            message: message.into(),
            uncertain: false,
        };

        assert!(failure(
            "bad request: unknown variant `history`, expected one of `list`, `archive`, `send` at line 1"
        )
        .history_unsupported());
        assert!(
            failure("runtime error: unknown operator mail request\nstack traceback:")
                .history_unsupported()
        );
        assert!(!failure("operator inbox access denied").history_unsupported());
        assert!(
            !failure("lost the connection to the configured mailbox home").history_unsupported()
        );

        let legacy: Page = serde_json::from_str(r#"{"messages":[],"next_after_seq":8}"#).unwrap();
        assert_eq!(legacy.next_after_seq, Some(8));
        assert_eq!(legacy.previous_before_seq, None);
        assert_eq!(legacy.newest_seq, None);
    }
}
