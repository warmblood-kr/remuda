use super::{validate_request_id, Target, Workspace};
use crate::workspace::inbox::{
    ConversationSources, Inbox, InboxSource, NativeInbox, Reply, Request,
};
use remuda_core::workspace::catalog::Selection;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::script::mcp::workspace) struct ConversationRead {
    target: Target,
    mailbox: Option<String>,
    thread_id: Option<String>,
    before_seq: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::script::mcp::workspace) struct ConversationWrite {
    target: Target,
    mailbox: String,
    reply_to: Option<String>,
    subject: Option<String>,
    text: String,
    request_id: String,
}

impl Workspace<'_> {
    pub(in crate::script::mcp::workspace) fn conversation(
        &self,
        args: ConversationRead,
    ) -> Result<Value, String> {
        let selection = args.target.select(self.profile)?;
        let inbox = NativeInbox::new(self.socket);
        let source = choose_source(&inbox, &selection, args.mailbox.as_deref())?;
        let request = Request::History {
            thread_id: args.thread_id,
            before_seq: args.before_seq,
            after_seq: None,
        };
        let reply = request
            .read_at(&inbox, &source, Some(&selection))
            .map_err(|failure| failure.message)?;
        match reply {
            Reply::Page(page) => Ok(json!({"mailbox": source.destination(), "page": page})),
            _ => Err("unexpected conversation response".into()),
        }
    }

    pub(in crate::script::mcp::workspace) fn message(
        &self,
        args: ConversationWrite,
    ) -> Result<Value, String> {
        validate_request_id(&args.request_id)?;
        if args.text.trim().is_empty() {
            return Err("message text must not be empty".into());
        }
        let selection = args.target.select(self.profile)?;
        let inbox = NativeInbox::new(self.socket);
        let source = choose_source(&inbox, &selection, Some(&args.mailbox))?;
        let request = Request::Send {
            text: args.text,
            reply_to: args.reply_to,
            subject: args.subject,
        };
        let reply = request
            .scoped_with_request_id(source, Some(&selection), args.request_id)
            .and_then(|request| request.execute(&inbox))
            .map_err(|failure| failure.message)?;
        match reply {
            Reply::Sent { message_id, queued } => Ok(json!({
                "message_id": message_id, "queued": queued, "mailbox": args.mailbox,
            })),
            _ => Err("delivery unconfirmed; inspect the conversation before retrying".into()),
        }
    }
}

fn choose_source(
    inbox: &dyn Inbox,
    selection: &Selection,
    mailbox: Option<&str>,
) -> Result<InboxSource, String> {
    let (sources, home) = ConversationSources::discover_session_history(inbox, selection)
        .map_err(|error| error.to_string())?;
    match sources {
        Some(sources) => match mailbox {
            Some(mailbox) => sources
                .all
                .into_iter()
                .find(|source| source.destination() == mailbox),
            None => sources.new_thread_source().cloned(),
        },
        None => home
            .filter(|home| mailbox.is_none_or(|mailbox| mailbox == home))
            .map(InboxSource::local),
    }
    .ok_or_else(|| "mailbox is unavailable for this session".into())
}
