//! Inbox projections and authenticated service ports shared by workspace views.

pub use remuda_core::workspace::cluster_inbox::{
    HistoryCursor, HistoryDirection, ReplyCursor, SessionHistoryScope, SessionHistorySource,
    WorkspaceInboxOp,
};
use remuda_core::{protocol::Response, workspace::inbox::InboxOp};
use serde::{Deserialize, Serialize};
use std::io;

mod compose;
mod explicit_reply;
mod forward;
mod removal;
mod topics;
mod workspace;
pub use removal::{GroupRemoval, RemovalOutcome};
pub use topics::{can_reply_all, group_reply_parent, topics, Topic};
pub use workspace::{Coverage, WorkspaceHistory, WorkspaceReplyEvents};

pub use remuda_core::workspace::catalog::Selection;
pub use remuda_core::workspace::inbox::{
    GroupRecipient, InboxRoutes, RecipientRole, ThreadMember, ThreadRoster, TopicRoster,
};

/// A local receipt is for the draft only. Retry checks the original revision
/// and must succeed before the URI can enter an outgoing message.
pub enum AttachmentPublication {
    Ready(String),
    Local { uri: String, retry: RetryShare },
}

pub type RetryShare = Box<dyn Fn() -> Result<(), String> + Send + Sync>;

pub trait Inbox: Send + Sync {
    fn supports(&self, selection: &Selection) -> bool;
    /// Send an already scoped operation. Mailbox-wide queries have no live selection.
    fn request(&self, command: InboxOp) -> io::Result<Response>;

    /// Call the connected node's versioned workspace Inbox. Older client
    /// adapters may support the individual mailbox primitives only.
    fn workspace_inbox(&self, _: &WorkspaceInboxOp) -> io::Result<Response> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "workspace Inbox v1 unavailable",
        ))
    }

    fn supports_direct_reply(&self) -> bool {
        false
    }

    fn supports_thread_roster(&self) -> bool {
        false
    }

    fn supports_attachments(&self) -> bool {
        false
    }

    fn store_attachment(&self, _name: &str, _bytes: &[u8]) -> Result<String, String> {
        Err("This connection cannot upload Drive attachments.".into())
    }

    fn prepare_attachment(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<AttachmentPublication, String> {
        self.store_attachment(name, bytes)
            .map(AttachmentPublication::Ready)
    }

    /// Provisioned destinations. A successful scoped read establishes whether
    /// the destination currently accepts the operator and has a loaded inbox.
    fn routes(&self) -> io::Result<InboxRoutes> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "scoped inbox unavailable",
        ))
    }

    fn routes_for(&self, _selection: &Selection) -> io::Result<InboxRoutes> {
        self.routes()
    }

    /// Candidate destinations for an operator-wide view. A scoped request
    /// must still authenticate its destination before any mailbox is exposed.
    fn mailbox_routes(&self, _admitted_peers: &[String]) -> io::Result<InboxRoutes> {
        self.routes()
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

    fn default_mailbox<'a>(&'a self, routes: &'a InboxRoutes) -> Option<&'a str> {
        routes.local_home.as_deref()
    }
}

pub use crate::new_request_id;

/// Read the exact catalog instance at its storage node. The gateway and the
/// operator's Chat mailbox routing never determine which mailbox to inspect.
pub fn session_inbox_page(
    inbox: &dyn Inbox,
    selection: &Selection,
    before_seq: Option<u64>,
) -> io::Result<Page> {
    let operation = InboxOp::SessionInbox {
        session: selection.name.clone(),
        instance_id: selection.instance.clone(),
        before_seq,
    };
    let response = match selection.peer.as_deref() {
        Some(node) => inbox.request_at(node, operation, None),
        None => inbox.request(operation),
    }?;
    match response {
        Response::Value(payload) => serde_json::from_str(&payload).map_err(io::Error::other),
        Response::RateLimited => Err(io::Error::new(io::ErrorKind::WouldBlock, "Inbox is busy. Try again.")),
        Response::Error(reason) if reason.contains("unknown variant `session_inbox`")
            || reason.contains("untagged enum Relay") =>
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Session Inbox requires an updated Remuda daemon on the target node and its gateway.",
            ))
        }
        Response::Error(reason) if reason.contains("access denied")
            || reason.contains("requires the local operator") =>
        {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "Session inbox access denied."))
        }
        Response::Error(reason) => Err(io::Error::other(reason)),
        _ => Err(io::Error::other("Could not load the session inbox.")),
    }
}

pub fn decode_routes(response: Response) -> io::Result<InboxRoutes> {
    match response {
        Response::Value(routes) => serde_json::from_str(&routes).map_err(io::Error::other),
        Response::RateLimited => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "inbox gateway is busy",
        )),
        Response::Error(reason)
            if reason.contains(
                "could not read the request: unknown variant `LocalOperatorInboxRoutes`",
            ) =>
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "scoped inbox unavailable",
            ))
        }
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

#[derive(Default, Deserialize, Serialize)]
pub struct Page {
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<TopicSummary>,
    pub next_after_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_before_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_unread_count: Option<usize>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TopicSummary {
    pub thread_id: String,
    pub root: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_visible: Option<Message>,
    /// An authorized group envelope for replying, independent of the visible page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_anchor: Option<Message>,
    pub reply_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_count: Option<usize>,
    #[serde(skip)]
    pub source: Option<InboxSource>,
}

impl TopicSummary {
    fn bind_source(&mut self, source: &InboxSource) {
        self.source = Some(source.clone());
        for message in self
            .root
            .iter_mut()
            .chain(&mut self.first_visible)
            .chain(&mut self.reply_anchor)
        {
            message.source = Some(source.clone());
        }
    }

    pub fn matches(&self, message: &Message) -> bool {
        self.thread_id == message.thread_id && self.storage_node() == message.storage_node()
    }

    pub fn storage_node(&self) -> Option<&str> {
        self.source.as_ref().map(InboxSource::destination)
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Message {
    pub message_id: String,
    pub thread_id: String,
    in_reply_to: Option<String>,
    pub from: Sender,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Sender>,
    pub subject: String,
    pub created_at: String,
    pub text: String,
    pub is_read: bool,
    pub receipt_of: Option<String>,
    pub forward_of: Option<String>,
    #[serde(default)]
    pub recipients: Vec<Recipient>,
    // Provenance comes from the authenticated dispatch, never a wire field.
    #[serde(skip)]
    pub source: Option<InboxSource>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Recipient {
    pub role: RecipientRole,
    pub address: Sender,
    pub is_read: Option<bool>,
    pub delivery: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Sender {
    #[serde(default, skip_serializing)]
    pub id: Option<String>,
    pub alias: String,
    pub kind: Option<String>,
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

impl Sender {
    /// Resolve a message address relative to the authenticated mailbox that
    /// supplied it. Legacy aliases without an instance cannot select a session.
    pub fn session_selection(&self, storage_node: Option<&str>) -> Option<Selection> {
        let session = self
            .session
            .as_ref()
            .filter(|session| !session.is_empty())?;
        let instance = self
            .instance_id
            .as_ref()
            .filter(|instance| !instance.is_empty())?;
        if self.kind.as_deref() == Some("operator") {
            return None;
        }
        let peer = match self.host.as_deref()? {
            "local" => storage_node
                .filter(|node| *node != remuda_core::workspace::cluster_inbox::STANDALONE_INBOX)
                .map(str::to_owned),
            qualified => {
                let node = qualified
                    .strip_prefix("cluster:")
                    .filter(|node| !node.is_empty())?;
                Some(node.to_owned())
            }
        };
        Some(Selection {
            peer,
            name: session.clone(),
            instance: instance.clone(),
        })
    }
}

impl Message {
    pub fn group_target_at(
        &self,
        source: &InboxSource,
        thread_id: &str,
    ) -> Option<remuda_core::workspace::inbox::GroupReplyTarget> {
        if self.storage_node()? != source.destination()
            || self.thread_id != thread_id
            || self.receipt_of.is_some()
        {
            return None;
        }
        let operator = std::iter::once(&self.from)
            .chain(self.recipients.iter().map(|recipient| &recipient.address))
            .find(|address| {
                address.kind.as_deref() == Some("operator")
                    && address.host.as_deref() == Some("local")
            })?;
        Some(remuda_core::workspace::inbox::GroupReplyTarget {
            source: source.destination().to_owned(),
            operator_id: operator.id.clone()?,
            thread_id: thread_id.to_owned(),
            message_id: self.message_id.clone(),
        })
    }

    pub fn same_thread(&self, other: &Self) -> bool {
        self.storage_node() == other.storage_node() && self.thread_id == other.thread_id
    }

    pub fn same_message(&self, other: &Self) -> bool {
        self.storage_node() == other.storage_node() && self.message_id == other.message_id
    }

    pub fn storage_node(&self) -> Option<&str> {
        self.source.as_ref().map(InboxSource::destination)
    }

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
    ThreadRoster(ThreadRoster),
    ParticipantRemoved,
}

/// A single authorized Inbox endpoint and its view of the selected counterpart.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InboxSource {
    destination: String,
    remote_node: Option<String>,
    default_home: Option<String>,
}

impl InboxSource {
    pub fn local(destination: String) -> Self {
        Self {
            default_home: Some(destination.clone()),
            destination,
            remote_node: None,
        }
    }

    pub fn relative_node(&self, selection: &Selection) -> Option<String> {
        selection
            .peer
            .as_deref()
            .or(self.default_home.as_deref())
            .or(self.remote_node.as_deref())
            .filter(|node| *node != self.destination)
            .map(str::to_owned)
    }

    pub fn destination(&self) -> &str {
        &self.destination
    }

    pub fn default_mailbox(&self) -> Option<&str> {
        self.default_home.as_deref()
    }
}

pub struct ConversationSources {
    pub preferred: Option<InboxSource>,
    pub all: Vec<InboxSource>,
}

impl ConversationSources {
    /// Discover the destinations of unfiltered operator history independently
    /// of which sessions happen to be running or selected.
    pub fn discover_mailboxes(
        inbox: &dyn Inbox,
        admitted_peers: &[String],
    ) -> io::Result<Option<Self>> {
        let mut routes = inbox.mailbox_routes(admitted_peers)?;
        let default_home = inbox.default_mailbox(&routes).map(str::to_owned);
        routes.destinations.extend(routes.local_home);
        routes.destinations.extend(routes.legacy_home);
        routes.destinations.extend(default_home.iter().cloned());
        routes
            .destinations
            .retain(|destination| !destination.is_empty());
        routes.destinations.sort_unstable();
        routes.destinations.dedup();
        let all: Vec<_> = routes
            .destinations
            .into_iter()
            .map(|destination| InboxSource {
                destination,
                remote_node: None,
                default_home: default_home.clone(),
            })
            .collect();
        Ok((!all.is_empty()).then_some(Self {
            preferred: None,
            all,
        }))
    }

    pub fn discover(inbox: &dyn Inbox, selection: &Selection) -> io::Result<Option<Self>> {
        Self::discover_with_default(inbox, selection).map(|(sources, _)| sources)
    }

    /// Return the verified identity even when a session uses the ordinary
    /// inbox port. It is also the destination used by a scoped thread view.
    pub fn discover_with_default(
        inbox: &dyn Inbox,
        selection: &Selection,
    ) -> io::Result<(Option<Self>, Option<String>)> {
        let routes = inbox.routes_for(selection)?;
        let default_home = inbox.default_mailbox(&routes);
        let sources = Self::for_selection(&routes, selection, default_home);
        Ok((sources, default_home.map(str::to_owned)))
    }

    /// A session's history can include messages saved under a prior gateway.
    /// Keep the writing route first, and query other authorized mailboxes
    /// with the same exact session filter.
    pub fn discover_session_history(
        inbox: &dyn Inbox,
        selection: &Selection,
    ) -> io::Result<(Option<Self>, Option<String>)> {
        let routes = inbox.routes_for(selection)?;
        let default_home = inbox.default_mailbox(&routes);
        let mut sources = Self::for_selection(&routes, selection, default_home);
        if let Some(sources) = &mut sources {
            let counterpart = selection.peer.as_deref().or(routes.local_home.as_deref());
            for destination in default_home
                .into_iter()
                .chain(routes.destinations.iter().map(String::as_str))
            {
                if destination.is_empty()
                    || sources
                        .all
                        .iter()
                        .any(|source| source.destination == destination)
                {
                    continue;
                }
                sources.all.push(InboxSource {
                    destination: destination.to_owned(),
                    remote_node: counterpart
                        .filter(|node| *node != destination)
                        .map(str::to_owned),
                    default_home: default_home.map(str::to_owned),
                });
            }
        }
        Ok((sources, default_home.map(str::to_owned)))
    }

    fn for_selection(
        routes: &InboxRoutes,
        selection: &Selection,
        default_home: Option<&str>,
    ) -> Option<Self> {
        let counterpart = selection.peer.as_ref().or(routes.local_home.as_ref())?;
        let legacy = routes.legacy_home.as_ref()?;
        let current = routes.destinations.contains(counterpart);
        // Ordinary local/paired usage can keep using its existing Inbox port.
        if default_home == Some(legacy.as_str()) && (legacy == counterpart || !current) {
            return None;
        }
        let source = |destination: &String| InboxSource {
            destination: destination.clone(),
            remote_node: (destination != counterpart).then(|| counterpart.clone()),
            default_home: default_home.map(str::to_owned),
        };
        let current = current.then(|| source(counterpart));
        let mut all = vec![source(legacy)];
        if let Some(current) = current.as_ref().filter(|source| **source != all[0]) {
            all.push(current.clone());
        }
        let preferred = current.filter(|_| routes.prefer_node_inbox);
        Some(Self { preferred, all })
    }

    pub fn new_thread_source(&self) -> Option<&InboxSource> {
        self.preferred.as_ref().or_else(|| self.all.first())
    }
}

#[derive(Clone)]
pub struct ScopedRequest {
    request: Request,
    source: InboxSource,
    operation: InboxOp,
    request_id: Option<String>,
    forward: Option<forward::ForwardSubmission>,
    compose: Option<compose::PreparedCompose>,
    removal: Option<removal::ScopedRemoval>,
    explicit_reply: Option<explicit_reply::ExplicitReply>,
}

impl ScopedRequest {
    pub fn execute(&self, inbox: &dyn Inbox) -> Result<Reply, Failure> {
        if self.uses_forward_confirmation() {
            return self.confirm_forward(inbox);
        }
        if let (InboxOp::ReplyAll { message_id, text }, Some(request_id)) =
            (&self.operation, &self.request_id)
        {
            let operation = WorkspaceInboxOp::ReplyAll {
                source: self.source.destination.clone(),
                message_id: message_id.clone(),
                text: text.clone(),
                request_id: request_id.clone(),
            };
            if let Some(result) = workspace::invoke(inbox, &self.request, &operation) {
                return result;
            }
        }
        self.request.execute_at(
            inbox,
            &self.source,
            self.operation.clone(),
            self.request_id.as_deref(),
        )
    }

    pub fn request(&self) -> &Request {
        &self.request
    }

    pub fn source(&self) -> &InboxSource {
        &self.source
    }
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
    pub fn starts_thread(&self) -> bool {
        matches!(self, Self::Send { reply_to: None, .. })
    }

    /// Recheck the ingress preference before the first write. A retry uses
    /// the resulting frozen ScopedRequest even if the preference changes.
    pub fn prepare_new_thread(
        self,
        inbox: &dyn Inbox,
        selection: &Selection,
        observed: &InboxSource,
    ) -> Result<ScopedRequest, Failure> {
        let unavailable = || Failure {
            message: "Inbox routing unavailable. Draft kept.".into(),
            uncertain: false,
        };
        let sources = ConversationSources::discover(inbox, selection)
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        let source = sources.new_thread_source().ok_or_else(unavailable)?;
        if source.destination() != observed.destination() {
            Request::Page(None, PageMove::Current).read_at(inbox, source, Some(selection))?;
        }
        self.scoped(source.clone(), Some(selection))
    }

    /// Chat starts from the authenticated operator's default mailbox. A selected
    /// session, the first recipient and the order of discovered peers are irrelevant.
    pub fn prepare_chat(self, inbox: &dyn Inbox) -> Result<ScopedRequest, Failure> {
        let unavailable = || Failure {
            message: "Your inbox is unavailable. Draft kept.".into(),
            uncertain: false,
        };
        let routes = inbox.routes().map_err(|_| unavailable())?;
        let home = inbox
            .default_mailbox(&routes)
            .filter(|home| !home.is_empty())
            .ok_or_else(unavailable)?;
        let source = InboxSource {
            destination: home.into(),
            remote_node: None,
            default_home: Some(home.into()),
        };
        Self::History {
            thread_id: None,
            before_seq: None,
            after_seq: None,
        }
        .read_at(inbox, &source, None)
        .map_err(|_| unavailable())?;
        self.scoped(source, None)
    }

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
            | Self::Group(
                InboxOp::SendMany { text, .. }
                | InboxOp::ReplyAll { text, .. }
                | InboxOp::ReplyMany { text, .. }
                | InboxOp::ThreadSend { text, .. }
                | InboxOp::ThreadAdmit { text, .. },
            ) => Some(text),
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
        let node = inbox.remote_node(selection).map(str::to_owned);
        self.execute_command(inbox, self.selected_operation(selection, node)?)
    }

    fn selected_operation(
        &self,
        selection: &Selection,
        node: Option<String>,
    ) -> Result<InboxOp, Failure> {
        let session = &selection.name;
        let instance = &selection.instance;
        Ok(match self {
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
            Self::Thread { .. } => return self.archive_operation(),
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
        })
    }

    pub fn execute_archive(&self, inbox: &dyn Inbox) -> Result<Reply, Failure> {
        self.execute_command(inbox, self.archive_operation()?)
    }

    fn archive_operation(&self) -> Result<InboxOp, Failure> {
        Ok(match self {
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
                });
            }
        })
    }

    pub fn scoped(
        self,
        source: InboxSource,
        selection: Option<&Selection>,
    ) -> Result<ScopedRequest, Failure> {
        let operation = self.operation_at(&source, selection)?;
        let request_id = if operation.is_write() {
            Some(new_request_id().map_err(|error| Failure {
                message: error.to_string(),
                uncertain: false,
            })?)
        } else {
            None
        };
        Ok(ScopedRequest {
            request: self,
            source,
            operation,
            request_id,
            forward: None,
            compose: None,
            removal: None,
            explicit_reply: None,
        })
    }

    /// Bind a write to the identity supplied by a caller that can replay it.
    pub fn scoped_with_request_id(
        self,
        source: InboxSource,
        selection: Option<&Selection>,
        request_id: String,
    ) -> Result<ScopedRequest, Failure> {
        let operation = self.operation_at(&source, selection)?;
        if !operation.is_write() {
            return Err(Failure {
                message: "A request ID is only used for an inbox write.".into(),
                uncertain: false,
            });
        }
        Ok(ScopedRequest {
            request: self,
            source,
            operation,
            request_id: Some(request_id),
            forward: None,
            compose: None,
            removal: None,
            explicit_reply: None,
        })
    }

    pub fn read_at(
        &self,
        inbox: &dyn Inbox,
        source: &InboxSource,
        selection: Option<&Selection>,
    ) -> Result<Reply, Failure> {
        if self.is_write() {
            return Err(Failure {
                message: "Inbox writes need a pinned submission.".into(),
                uncertain: false,
            });
        }
        self.execute_at(inbox, source, self.operation_at(source, selection)?, None)
    }

    fn operation_at(
        &self,
        source: &InboxSource,
        selection: Option<&Selection>,
    ) -> Result<InboxOp, Failure> {
        let mut operation = match selection {
            Some(selection) => {
                // The operation's target is relative to the storage node,
                // independent of the list that supplied this thread source.
                let node = source.relative_node(selection);
                self.selected_operation(selection, node)
            }
            None => self.archive_operation(),
        }?;
        // The group composer expresses addresses relative to the default
        // mailbox. A pinned submission can use another mailbox.
        let recipients = match &mut operation {
            InboxOp::Forward { recipients, .. }
            | InboxOp::SendMany { recipients, .. }
            | InboxOp::ReplyMany { recipients, .. }
            | InboxOp::ThreadSend { recipients, .. }
            | InboxOp::ThreadAdmit { recipients, .. } => recipients.as_mut_slice(),
            InboxOp::ThreadRemove { recipient, .. } => std::slice::from_mut(recipient),
            _ => &mut [],
        };
        for recipient in recipients {
            let absolute = recipient
                .node
                .take()
                .or_else(|| source.default_home.clone());
            recipient.node = absolute.filter(|node| node != &source.destination);
        }
        Ok(operation)
    }

    fn execute_command(&self, inbox: &dyn Inbox, command: InboxOp) -> Result<Reply, Failure> {
        workspace::scoped(inbox, self, None, &command, None)
            .unwrap_or_else(|| self.decode_response(inbox.request(command)))
    }

    fn execute_at(
        &self,
        inbox: &dyn Inbox,
        source: &InboxSource,
        command: InboxOp,
        request_id: Option<&str>,
    ) -> Result<Reply, Failure> {
        let mut reply = workspace::scoped(inbox, self, Some(source), &command, request_id)
            .unwrap_or_else(|| {
                self.decode_response(inbox.request_at(&source.destination, command, request_id))
            })?;
        match &mut reply {
            Reply::Page(page) => {
                for message in &mut page.messages {
                    message.source = Some(source.clone());
                }
                for topic in &mut page.topics {
                    topic.bind_source(source);
                }
            }
            Reply::Opened(message) => message.source = Some(source.clone()),
            Reply::Sent { .. } | Reply::ThreadRoster(_) | Reply::ParticipantRemoved => {}
        }
        Ok(reply)
    }

    fn decode_response(&self, response: io::Result<Response>) -> Result<Reply, Failure> {
        match response {
            Ok(Response::Value(json)) => self.decode(&json).ok_or_else(|| Failure::unknown(self)),
            Ok(Response::Error(message)) => {
                let message = if matches!(self, Self::Group(InboxOp::ThreadAdmit { .. }))
                    && (message.contains("unknown variant `thread_admit`")
                        || message.contains("unknown operator mail request"))
                {
                    "Update Remuda and Butler on this thread's inbox node to add participants. Draft kept.".to_owned()
                } else {
                    message
                };
                Err(Failure {
                    message,
                    uncertain: false,
                })
            }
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
            Self::Group(InboxOp::ThreadRoster { .. } | InboxOp::ThreadRemove { .. }) => {
                serde_json::from_str(json).ok().map(Reply::ThreadRoster)
            }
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

    struct RoutedFixture(InboxRoutes);

    #[test]
    fn scoped_thread_membership_preserves_destination_and_decodes_roster() {
        let source = InboxSource {
            destination: "writer".into(),
            remote_node: None,
            default_home: Some("home".into()),
        };
        let recipient = GroupRecipient {
            session: "agent".into(),
            instance_id: "current".into(),
            node: None,
            role: RecipientRole::Cc,
        };
        let send = Request::Group(InboxOp::ThreadSend {
            message_id: "root".into(),
            text: "copy".into(),
            recipients: vec![recipient.clone()],
        });
        let InboxOp::ThreadSend { recipients, .. } = send
            .operation_at(&source, None)
            .unwrap_or_else(|_| panic!("invalid scoped send"))
        else {
            panic!("lost thread send");
        };
        assert_eq!(recipients[0].node.as_deref(), Some("home"));
        assert_eq!(recipients[0].role, RecipientRole::Cc);

        let remove = Request::Group(InboxOp::ThreadRemove {
            message_id: "root".into(),
            revision: 2,
            recipient: GroupRecipient {
                node: Some("writer".into()),
                role: RecipientRole::To,
                ..recipient
            },
        });
        let InboxOp::ThreadRemove { recipient, .. } = remove
            .operation_at(&source, None)
            .unwrap_or_else(|_| panic!("invalid scoped removal"))
        else {
            panic!("lost thread removal");
        };
        assert!(recipient.node.is_none());
        let Some(Reply::ThreadRoster(roster)) =
            remove.decode(r#"{"revision":3,"can_manage":true,"members":[]}"#)
        else {
            panic!("incompatible roster response");
        };
        assert_eq!(roster.revision, 3);
        assert!(remove.sent_text().is_none());
    }

    impl Inbox for RoutedFixture {
        fn supports(&self, _: &Selection) -> bool {
            true
        }

        fn request(&self, _: InboxOp) -> io::Result<Response> {
            panic!("scoped test used the default mailbox")
        }

        fn routes(&self) -> io::Result<InboxRoutes> {
            Ok(self.0.clone())
        }

        fn request_at(
            &self,
            target: &str,
            operation: InboxOp,
            _: Option<&str>,
        ) -> io::Result<Response> {
            assert!(matches!(target, "m1" | "m2"));
            let InboxOp::List { node, .. } = operation else {
                panic!("wrong inbox operation");
            };
            assert_eq!(node.as_deref(), (target == "m2").then_some("m1"));
            Ok(Response::Value(
                serde_json::json!({
                    "messages": [{
                        "source": {"destination": "m2", "remote_node": null},
                        "message_id": "message",
                        "thread_id": "thread",
                        "from": {"alias": "agent", "host": "m2"},
                        "subject": "Topic",
                        "created_at": "2026-12-05T00:00:00Z",
                        "text": "Body",
                        "is_read": false,
                    }]
                })
                .to_string(),
            ))
        }
    }

    #[test]
    fn scoped_inbox_uses_authenticated_provenance_and_rebases_forward_addresses() {
        let selection = Selection {
            name: "agent".into(),
            instance: "instance".into(),
            peer: Some("m1".into()),
        };
        let fixture = RoutedFixture(InboxRoutes {
            local_home: Some("home".into()),
            legacy_home: Some("m2".into()),
            destinations: vec!["home".into(), "m2".into(), "m1".into()],
            prefer_node_inbox: true,
        });
        let sources = ConversationSources::discover(&fixture, &selection)
            .unwrap()
            .unwrap();
        assert_eq!(
            sources
                .all
                .iter()
                .map(InboxSource::destination)
                .collect::<Vec<_>>(),
            ["m2", "m1"],
        );
        let source = sources.preferred.unwrap();
        let Ok(Reply::Page(page)) =
            Request::Page(None, PageMove::Current).read_at(&fixture, &source, Some(&selection))
        else {
            panic!("scoped list failed");
        };
        assert_eq!(page.messages[0].storage_node(), Some("m1"));
        let mut same_row = page.messages[0].clone();
        same_row.source.as_mut().unwrap().remote_node = Some("other context".into());
        assert!(same_row.same_message(&page.messages[0]));
        assert!(same_row.same_thread(&page.messages[0]));
        let topic = TopicSummary {
            thread_id: same_row.thread_id.clone(),
            source: same_row.source.clone(),
            root: None,
            first_visible: None,
            reply_anchor: None,
            reply_count: 0,
            last_reply_at: None,
            unread_count: None,
        };
        assert!(topic.matches(&page.messages[0]));

        let overview = ConversationSources::discover_mailboxes(&fixture, &[])
            .unwrap()
            .unwrap();
        let source_at_m2 = overview
            .all
            .into_iter()
            .find(|source| source.destination() == "m2")
            .unwrap();
        let reply = Request::Send {
            text: "scoped reply".into(),
            reply_to: Some("message".into()),
            subject: None,
        }
        .scoped(source_at_m2, Some(&selection))
        .unwrap_or_else(|error| panic!("{}", error.message));
        assert!(matches!(
            reply.operation,
            InboxOp::Reply { node: Some(node), .. } if node == "m1"
        ));
        let recipient = |node: Option<&str>| GroupRecipient {
            session: "agent".into(),
            instance_id: "instance".into(),
            node: node.map(str::to_owned),
            role: RecipientRole::To,
        };
        let request = Request::Group(InboxOp::Forward {
            message_id: "message".into(),
            recipients: vec![
                recipient(Some("m1")),
                recipient(None),
                recipient(Some("m2")),
            ],
            text: None,
        });
        let Ok(submission) = request.scoped(source, None) else {
            panic!("scoped forward could not be prepared");
        };
        let InboxOp::Forward { recipients, .. } = submission.operation else {
            panic!("scoped forward changed its operation");
        };
        let addresses: Vec<_> = recipients
            .iter()
            .map(|entry| entry.node.as_deref())
            .collect();
        assert_eq!(addresses, [None, Some("home"), Some("m2")]);
        assert!(submission.request_id.is_some());
    }

    #[test]
    fn mailbox_discovery_deduplicates_routes_and_respects_the_transport_boundary() {
        let fixture = RoutedFixture(InboxRoutes {
            local_home: Some("home".into()),
            legacy_home: Some("legacy".into()),
            destinations: vec!["home".into(), "remote".into(), "remote".into()],
            prefer_node_inbox: true,
        });

        let discovery = ConversationSources::discover_mailboxes(&fixture, &["other-peer".into()])
            .unwrap()
            .unwrap();
        let endpoints: Vec<_> = discovery.all.iter().map(InboxSource::destination).collect();
        assert_eq!(endpoints, ["home", "legacy", "remote"]);
        assert!(discovery
            .all
            .iter()
            .all(|source| source.remote_node.is_none()));
        assert!(discovery.preferred.is_none());

        let empty = RoutedFixture(InboxRoutes::default());
        assert!(ConversationSources::discover_mailboxes(&empty, &[])
            .unwrap()
            .is_none());
    }

    #[test]
    fn optional_participant_and_unread_metadata_preserve_legacy_compatibility() {
        let mut message = serde_json::json!({
            "message_id": "topic",
            "thread_id": "topic",
            "from": {"alias": "operator", "kind": "operator", "host": "local"},
            "to": {"alias": "member", "host": "cluster:m1", "session": "agent", "instance_id": "one"},
            "subject": "Topic",
            "created_at": "2026-12-05T00:00:00Z",
            "text": "Body",
            "is_read": false,
        });
        let receipt = serde_json::from_value::<Message>(message.clone()).unwrap();
        assert!(receipt.from.session_selection(Some("m2")).is_none());
        let to = receipt.to.unwrap().session_selection(Some("m2")).unwrap();
        assert_eq!(to.peer.as_deref(), Some("m1"));
        assert_eq!(to.name, "agent");
        assert_eq!(to.instance, "one");
        message.as_object_mut().unwrap().remove("to");
        message["from"]["host"] = "local".into();
        message["from"]["kind"] = "codex".into();
        message["from"]["session"] = "agent".into();
        message["from"]["instance_id"] = "two".into();
        let receipt = serde_json::from_value::<Message>(message).unwrap();
        assert!(receipt.to.is_none());
        assert_eq!(
            receipt.from.session_selection(Some("m2")),
            Some(Selection {
                peer: Some("m2".into()),
                name: "agent".into(),
                instance: "two".into(),
            }),
        );
        let mut wire = serde_json::json!({"thread_id": "topic", "reply_count": 1});
        assert!(serde_json::from_value::<TopicSummary>(wire.clone())
            .unwrap()
            .unread_count
            .is_none());
        wire["unread_count"] = 0.into();
        assert_eq!(
            serde_json::from_value::<TopicSummary>(wire)
                .unwrap()
                .unread_count,
            Some(0),
        );
    }

    #[test]
    fn scope_discovery_keeps_the_existing_port_when_the_target_is_not_provisioned() {
        let selection = Selection {
            name: "agent".into(),
            instance: "instance".into(),
            peer: Some("m1".into()),
        };
        let mut fixture = RoutedFixture(InboxRoutes {
            local_home: Some("home".into()),
            legacy_home: Some("home".into()),
            destinations: vec!["home".into()],
            prefer_node_inbox: true,
        });
        let (sources, default) =
            ConversationSources::discover_with_default(&fixture, &selection).unwrap();
        assert!(sources.is_none());
        assert_eq!(default.as_deref(), Some("home"));
        fixture.0.legacy_home = Some("m2".into());
        fixture.0.destinations.push("m2".into());
        let sources = ConversationSources::discover(&fixture, &selection)
            .unwrap()
            .unwrap();
        assert!(sources.preferred.is_none());
        assert_eq!(sources.all[0].destination(), "m2");
    }

    #[test]
    fn new_thread_rollback_keeps_both_stores_and_refreshes_the_default_before_sending() {
        let selection = Selection {
            name: "agent".into(),
            instance: "instance".into(),
            peer: Some("m1".into()),
        };
        let mut fixture = RoutedFixture(InboxRoutes {
            local_home: Some("home".into()),
            legacy_home: Some("m2".into()),
            destinations: vec!["m2".into(), "m1".into()],
            prefer_node_inbox: true,
        });
        let before = ConversationSources::discover(&fixture, &selection)
            .unwrap()
            .unwrap();
        let observed = before.new_thread_source().unwrap();
        assert_eq!(observed.destination(), "m1");
        fixture.0.prefer_node_inbox = false;
        let rolled_back = ConversationSources::discover(&fixture, &selection)
            .unwrap()
            .unwrap();
        assert_eq!(before.all, rolled_back.all);
        assert_eq!(rolled_back.new_thread_source().unwrap().destination(), "m2");

        let request = Request::Send {
            text: "new default".into(),
            reply_to: None,
            subject: None,
        };
        let prepared = request
            .prepare_new_thread(&fixture, &selection, observed)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(prepared.source.destination(), "m2");
        assert!(prepared.request_id.is_some());
        assert!(matches!(
            prepared.operation,
            InboxOp::Send { node: Some(node), .. } if node == "m1"
        ));
    }

    #[test]
    fn an_older_daemon_and_a_permission_denial_have_distinct_route_outcomes() {
        let legacy = decode_routes(Response::error(
            "the daemon: it could not read the request: unknown variant `LocalOperatorInboxRoutes`",
        ));
        let denied = decode_routes(Response::error("operator inbox access denied"));
        assert_eq!(legacy.unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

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

#[cfg(test)]
mod workspace_tests;
