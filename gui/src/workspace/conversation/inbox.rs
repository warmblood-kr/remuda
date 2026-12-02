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
}

pub(super) struct NativeInbox;

impl Inbox for NativeInbox {
    fn supports(&self, selection: &Selection) -> bool {
        selection.peer.is_none()
    }

    fn request(&self, _: &Selection, command: InboxOp) -> io::Result<Response> {
        remuda::connection::local::request_with_timeout(
            &remuda::daemon::socket_path("default"),
            &DaemonRequest::LocalOperatorInbox(command),
            Duration::from_secs(8),
        )
    }
}

#[derive(Clone)]
pub(super) enum Request {
    Page,
    Open(String),
}

#[derive(Deserialize)]
pub(super) struct Page {
    pub(super) messages: Vec<Message>,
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
}

#[derive(Clone, Deserialize)]
pub(super) struct Sender {
    pub(super) alias: String,
}

impl Message {
    pub(super) fn is_reply(&self) -> bool {
        self.in_reply_to.is_some() && self.message_id != self.thread_id
    }
}

pub(super) enum Reply {
    Page(Page),
    Opened(Message),
}

pub(super) type ResultPage = (Selection, Result<Reply, String>);

impl Request {
    pub(super) fn execute(
        &self,
        inbox: &dyn Inbox,
        selection: &Selection,
    ) -> Result<Reply, String> {
        let session = &selection.name;
        let instance = &selection.instance;
        let command = match self {
            Self::Page => InboxOp::List {
                session: session.clone(),
                instance_id: instance.clone(),
                after_seq: None,
            },
            Self::Open(message_id) => InboxOp::Open {
                message_id: message_id.clone(),
            },
        };
        let unavailable = || "Could not load the conversation from Butler.".to_owned();
        match inbox.request(selection, command) {
            Ok(Response::Value(json)) => self.decode(&json).ok_or_else(unavailable),
            Ok(Response::Error(message)) => Err(message),
            _ => Err(unavailable()),
        }
    }

    fn decode(&self, json: &str) -> Option<Reply> {
        match self {
            Self::Page => serde_json::from_str(json).ok().map(Reply::Page),
            Self::Open(id) => serde_json::from_str::<Message>(json)
                .ok()
                .filter(|message| &message.message_id == id)
                .map(Reply::Opened),
        }
    }
}
