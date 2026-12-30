//! Client decoding and compatibility for the shared Inbox endpoint.

use super::{Failure, Inbox, InboxSource, Message, Page, Reply, Request, TopicSummary};
use remuda_core::{
    protocol::Response,
    workspace::cluster_inbox::{HistoryCursor, WorkspaceInboxOp},
};
use serde::Deserialize;
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Ok,
    Unchanged,
    Deferred,
    Rejected,
    Legacy,
    Denied,
    Unavailable,
}

#[derive(Deserialize)]
pub struct WorkspaceHistory {
    messages: Vec<WorkspaceMessage>,
    topics: Vec<WorkspaceTopic>,
    pub cursors: BTreeMap<String, HistoryCursor>,
    pub coverage: BTreeMap<String, Coverage>,
    pub more_newer: bool,
    pub default_home: Option<String>,
}

#[derive(Deserialize)]
struct WorkspaceMessage {
    source: String,
    message: Message,
}

#[derive(Deserialize)]
struct WorkspaceTopic {
    source: String,
    topic: TopicSummary,
}

impl WorkspaceHistory {
    pub fn load(inbox: &dyn Inbox, request: &WorkspaceInboxOp) -> io::Result<Self> {
        let page = Self::load_partial(inbox, request)?;
        if page
            .coverage
            .values()
            .any(|status| *status == Coverage::Legacy)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "An authorized mailbox requires a direct Inbox history read",
            ));
        }
        Ok(page)
    }

    /// Preserve healthy results and typed per-source coverage for callers that
    /// do not perform a direct Inbox history fallback.
    pub fn load_partial(inbox: &dyn Inbox, request: &WorkspaceInboxOp) -> io::Result<Self> {
        match workspace_response(inbox, request)? {
            Response::Value(value) => serde_json::from_str(&value).map_err(io::Error::other),
            Response::Error(reason) => Err(io::Error::other(reason)),
            Response::RateLimited => {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "Inbox is busy"))
            }
            _ => Err(io::Error::other(
                "Could not load workspace Inbox from Butler",
            )),
        }
    }

    pub fn source(&self, destination: String) -> InboxSource {
        InboxSource {
            destination,
            remote_node: None,
            default_home: self.default_home.clone(),
        }
    }

    pub fn into_page(self) -> Page {
        self.into_page_with(|_| None)
    }

    pub fn into_page_with(self, known: impl Fn(&str) -> Option<InboxSource>) -> Page {
        let source = |destination: String| {
            known(&destination).unwrap_or_else(|| InboxSource {
                destination,
                remote_node: None,
                default_home: self.default_home.clone(),
            })
        };
        Page {
            messages: self
                .messages
                .into_iter()
                .map(|event| {
                    let mut message = event.message;
                    message.source = Some(source(event.source));
                    message
                })
                .collect(),
            topics: self
                .topics
                .into_iter()
                .map(|event| {
                    let mut topic = event.topic;
                    topic.bind_source(&source(event.source));
                    topic
                })
                .collect(),
            next_after_seq: None,
            previous_before_seq: None,
            newest_seq: None,
            thread_unread_count: None,
        }
    }
}

#[derive(Deserialize)]
pub struct WorkspaceReplyEvents<T> {
    pages: Vec<SourcePage<T>>,
    pub coverage: BTreeMap<String, Coverage>,
    default_home: Option<String>,
}

#[derive(Deserialize)]
struct SourcePage<T> {
    source: String,
    value: T,
}

impl<T: serde::de::DeserializeOwned> WorkspaceReplyEvents<T> {
    pub fn load(inbox: &dyn Inbox, request: &WorkspaceInboxOp) -> io::Result<Self> {
        let result = Self::load_partial(inbox, request)?;
        if result
            .coverage
            .values()
            .any(|status| *status == Coverage::Legacy)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "An authorized mailbox requires the previous reply events protocol",
            ));
        }
        Ok(result)
    }

    /// Preserve modern pages for consumers that can read explicit legacy sources.
    pub fn load_partial(inbox: &dyn Inbox, request: &WorkspaceInboxOp) -> io::Result<Self> {
        match workspace_response(inbox, request)? {
            Response::Value(value) => serde_json::from_str(&value).map_err(io::Error::other),
            Response::Error(reason) => Err(io::Error::other(reason)),
            _ => Err(io::Error::other(
                "Could not load workspace reply events from Butler",
            )),
        }
    }

    pub fn sources(&self) -> Vec<InboxSource> {
        self.coverage
            .keys()
            .map(|source| InboxSource {
                destination: source.clone(),
                remote_node: None,
                default_home: self.default_home.clone(),
            })
            .collect()
    }

    pub fn into_pages(self) -> impl Iterator<Item = (InboxSource, T)> {
        self.pages.into_iter().map(move |row| {
            (
                InboxSource {
                    destination: row.source,
                    remote_node: None,
                    default_home: self.default_home.clone(),
                },
                row.value,
            )
        })
    }
}

pub(super) fn workspace_response(
    inbox: &dyn Inbox,
    request: &WorkspaceInboxOp,
) -> io::Result<Response> {
    match inbox.workspace_inbox(request)? {
        Response::Error(reason) if unsupported(&reason) => {
            Err(io::Error::new(io::ErrorKind::Unsupported, reason))
        }
        answer => Ok(answer),
    }
}

fn unsupported(reason: &str) -> bool {
    let first = reason.lines().next().unwrap_or_default();
    matches!(
        first,
        "Butler workspace Inbox v1 is unavailable"
            | "runtime error: Butler workspace Inbox v1 is unavailable"
    ) || first.contains("could not read the request: unknown variant `LocalWorkspaceInboxV1`")
        || first.contains("could not read the request: unknown variant `scoped`")
        || first.starts_with("unknown variant `scoped`, expected ")
        || first.contains("could not read the request: unknown variant `reply_events`")
        || first.starts_with("unknown variant `reply_events`, expected ")
        || first.contains("could not read the request: unknown variant `session_history`")
        || first.starts_with("unknown variant `session_history`, expected ")
        || matches!(
            first,
            "unsupported workspace inbox operation"
                | "runtime error: unsupported workspace inbox operation"
        )
}

pub(super) fn scoped(
    inbox: &dyn Inbox,
    request: &Request,
    source: Option<&InboxSource>,
    operation: &remuda_core::workspace::inbox::InboxOp,
    request_id: Option<&str>,
) -> Option<Result<Reply, Failure>> {
    if !WorkspaceInboxOp::allows_scoped(operation) {
        return None;
    }
    let request_id = match (request_id, operation.is_write()) {
        (Some(id), _) => Some(id.to_owned()),
        (None, true) => match crate::new_request_id() {
            Ok(id) => Some(id),
            Err(error) => {
                return Some(Err(Failure {
                    message: error.to_string(),
                    uncertain: false,
                }))
            }
        },
        (None, false) => None,
    };
    invoke(
        inbox,
        request,
        &WorkspaceInboxOp::Scoped {
            source: source.map(|source| source.destination().to_owned()),
            operation: operation.clone(),
            request_id,
        },
    )
}

pub(super) fn invoke(
    inbox: &dyn Inbox,
    request: &Request,
    operation: &WorkspaceInboxOp,
) -> Option<Result<Reply, Failure>> {
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "snake_case")]
    enum Answer {
        Ok { value: serde_json::Value },
        Denied,
        Rejected { reason: String },
        Uncertain,
        Legacy,
        Deferred,
    }
    let settled = |message| {
        Err(Failure {
            message,
            uncertain: false,
        })
    };
    let unconfirmed = || Err(Failure::unknown(request));
    Some(match workspace_response(inbox, operation) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => return None,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied
            ) =>
        {
            settled(error.to_string())
        }
        Ok(Response::RateLimited) => settled("Inbox is busy. Draft kept.".into()),
        Ok(Response::Error(reason)) => settled(reason),
        Ok(Response::Value(value)) => match serde_json::from_str(&value) {
            Ok(Answer::Ok { value }) => request
                .decode(&value.to_string())
                .ok_or_else(|| Failure::unknown(request)),
            Ok(Answer::Denied) => settled("Inbox access denied. Draft kept.".into()),
            Ok(Answer::Rejected { reason }) => settled(reason),
            Ok(Answer::Legacy | Answer::Deferred) if !operation.is_write() => return None,
            _ => unconfirmed(),
        },
        _ => unconfirmed(),
    })
}
