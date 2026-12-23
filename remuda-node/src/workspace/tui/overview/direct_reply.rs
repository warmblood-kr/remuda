//! A reply from the overview holds one immutable intent until it is confirmed.

use super::{Inbox, Message, ThreadTarget};
use crate::terminal::{
    input::composer::{ComposerAction, LineComposer},
    keybindings::Snapshot,
};
use crossterm::event::{Event, KeyCode, KeyEventKind};
use remuda_client_core::inbox::{new_request_id, WorkspaceInboxOp};
use remuda_core::{
    protocol::Response,
    workspace::inbox::{DirectReplyAction, DirectReplyTarget, InboxOp},
};
use serde::Deserialize;
use std::sync::{mpsc, Arc};

pub(super) struct Parent {
    target: DirectReplyTarget,
    alias: String,
}

impl Parent {
    pub(super) fn new(thread: &ThreadTarget, message: &Message) -> Option<Self> {
        let source = thread.source.destination();
        let to = message.to.as_ref()?;
        let from = &message.from;
        if message.storage_node()? != source
            || message.thread_id != thread.id
            || from.kind.is_none()
            || from.kind.as_deref() == Some("operator")
            || from.host.as_deref() != Some("local")
            || to.kind.as_deref() != Some("operator")
            || to.host.as_deref() != Some("local")
            || message.receipt_of.is_some()
            || message.forward_of.is_some()
            || !message.recipients.is_empty()
        {
            return None;
        }
        Some(Self {
            alias: from.alias.clone(),
            target: DirectReplyTarget {
                source: source.into(),
                operator_id: to.id.clone()?,
                thread_id: thread.id.clone(),
                message_id: message.message_id.clone(),
                recipient_id: from.id.clone()?,
                session: from.session.clone()?,
                instance_id: from.instance_id.clone()?,
            },
        })
    }

    fn belongs_to(&self, thread: &ThreadTarget) -> bool {
        self.target.source == thread.source.destination() && self.target.thread_id == thread.id
    }
}

#[derive(Deserialize)]
#[serde(tag = "direct", rename_all = "snake_case")]
enum Evidence {
    Ready,
    ReadOnly,
    Unconfirmed,
    Confirmed { message_id: String },
}

#[derive(Deserialize)]
struct ReplyOutcome {
    value: Evidence,
}

fn call(
    inbox: &dyn Inbox,
    source: DirectReplyTarget,
    action: DirectReplyAction,
    request_id: Option<String>,
) -> Option<Evidence> {
    let command = WorkspaceInboxOp::Scoped {
        source: Some(source.source.clone()),
        operation: InboxOp::DirectReply {
            target: source,
            action,
        },
        request_id,
    };
    let Response::Value(value) = inbox.workspace_inbox(&command).ok()? else {
        return None;
    };
    serde_json::from_str::<ReplyOutcome>(&value)
        .ok()
        .map(|reply| reply.value)
}

enum State {
    Preparing,
    ReadOnly(Option<String>),
    Draft(LineComposer),
    Pending { request_id: String, text: String },
    Confirmed,
}

pub(super) struct DirectReply {
    parent: Parent,
    state: State,
    job: Option<Job>,
}

struct Job {
    answer: mpsc::Receiver<Option<Evidence>>,
    submitting: bool,
}

impl DirectReply {
    pub(super) fn prepare(parent: Parent, inbox: &Arc<dyn Inbox>) -> Self {
        let mut reply = Self {
            parent,
            state: State::Preparing,
            job: None,
        };
        reply.run(inbox, DirectReplyAction::Prepare, None);
        reply
    }

    fn run(&mut self, inbox: &Arc<dyn Inbox>, action: DirectReplyAction, id: Option<String>) {
        let inbox = Arc::clone(inbox);
        let source = self.parent.target.clone();
        let submitting = matches!(action, DirectReplyAction::Submit { .. });
        let (sender, answer) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = sender.send(call(inbox.as_ref(), source, action, id));
        });
        self.job = Some(Job { answer, submitting });
    }

    pub(super) fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let reply = match job.answer.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let submitting = job.submitting;
        self.job = None;
        match (&self.state, reply) {
            (State::Preparing, Some(Evidence::Ready)) => {
                self.state = State::Draft(LineComposer::default())
            }
            (State::Preparing, _) => self.state = State::ReadOnly(None),
            (State::Pending { .. }, Some(Evidence::Confirmed { message_id }))
                if !message_id.is_empty() =>
            {
                self.state = State::Confirmed;
            }
            (State::Pending { text, .. }, Some(Evidence::ReadOnly)) if submitting => {
                self.state = State::ReadOnly(Some(text.clone()));
            }
            // Even a generic denial after submission can hide a committed write. Keep
            // the exact intent and use the read-only check on subsequent input.
            _ => {}
        }
    }

    pub(super) fn holds_submission(&self) -> bool {
        matches!(self.state, State::Pending { .. })
    }

    pub(super) fn applies(&self, thread: &ThreadTarget) -> bool {
        self.parent.belongs_to(thread)
    }

    pub(super) fn cancel_on(&self, event: &Event) -> bool {
        matches!(
            self.state,
            State::Draft(_) | State::ReadOnly(_) | State::Preparing
        ) && matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc)
    }

    pub(super) fn event(
        &mut self,
        event: &Event,
        inbox: &Arc<dyn Inbox>,
        keymap: &Snapshot,
    ) -> bool {
        if let State::Draft(input) = &mut self.state {
            match event {
                Event::Paste(text) => input.insert_text(text),
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if matches!(input.handle_key(*key, keymap), ComposerAction::Submit(_))
                        && !input.text().trim().is_empty()
                        && input.text().len() <= 65536
                    {
                        let text = input.text().to_owned();
                        match new_request_id() {
                            Ok(id) => {
                                self.state = State::Pending {
                                    request_id: id.clone(),
                                    text: text.clone(),
                                };
                                self.run(inbox, DirectReplyAction::Submit { text }, Some(id));
                            }
                            Err(_) => self.state = State::ReadOnly(Some(text)),
                        }
                    }
                }
                _ => {}
            }
            return true;
        }
        let Event::Key(key) = event else { return false };
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return false;
        }
        if let State::Pending { request_id, text } = &self.state {
            if key.code == KeyCode::Char('c') && self.job.is_none() {
                self.run(
                    inbox,
                    DirectReplyAction::Confirm { text: text.clone() },
                    Some(request_id.clone()),
                );
                return true;
            }
            return matches!(key.code, KeyCode::Enter | KeyCode::Char('r' | 'c'));
        }
        false
    }

    pub(super) fn lines(&self, width: usize) -> Vec<String> {
        match &self.state {
            State::Preparing => vec!["Checking reply recipient…".into()],
            State::ReadOnly(draft) => draft
                .iter()
                .cloned()
                .chain(["Reply unavailable · read only".into()])
                .collect(),
            State::Draft(input) => {
                let mut lines = vec![format!(
                    "Reply to {} · Enter sends · Esc cancels",
                    self.parent.alias
                )];
                lines.extend(input.display_lines("> ", width, 3));
                if input.text().len() > 65536 {
                    lines.push("Reply exceeds 64 KiB".into());
                }
                lines
            }
            State::Pending { text, .. } => {
                let status = if self.job.is_some() {
                    "Checking submission…"
                } else {
                    "Reply unconfirmed · c check status · draft kept"
                };
                let mut lines = super::plain_lines(text, width);
                lines.truncate(3);
                lines.push(status.into());
                lines
            }
            State::Confirmed => vec!["Reply saved to Inbox".into()],
        }
    }
}
