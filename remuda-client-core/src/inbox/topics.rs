//! Thread rows projected from authorized Inbox history.

use super::{InboxSource, Message, Page, TopicSummary};

pub struct Topic<'a> {
    pub id: &'a str,
    loaded_root: Option<&'a Message>,
    summary: Option<&'a TopicSummary>,
    pub latest: &'a Message,
    pub unread: usize,
    pub reply_count: usize,
    pub last_reply_at: Option<&'a str>,
    last_index: usize,
}

impl<'a> Topic<'a> {
    fn new(message: &'a Message, summary: Option<&'a TopicSummary>) -> Self {
        Self {
            id: &message.thread_id,
            loaded_root: None,
            summary,
            latest: message,
            unread: summary
                .and_then(|summary| summary.unread_count)
                .unwrap_or(0),
            reply_count: summary.map_or(0, |summary| summary.reply_count),
            last_reply_at: summary.and_then(|summary| summary.last_reply_at.as_deref()),
            last_index: 0,
        }
    }

    fn observe(&mut self, index: usize, message: &'a Message) {
        self.latest = message;
        self.last_index = index;

        // Only fill gaps in the mailbox projection from the loaded page.
        if self
            .summary
            .and_then(|summary| summary.unread_count)
            .is_none()
            && message.from.kind.as_deref() != Some("operator")
            && !message.is_read
        {
            self.unread += 1;
        }
        if message.message_id == self.id {
            self.loaded_root = Some(message);
            return;
        }
        if self.summary.is_none() {
            self.reply_count += 1;
        }
        if self
            .summary
            .and_then(|summary| summary.last_reply_at.as_ref())
            .is_none()
        {
            self.last_reply_at = Some(&message.created_at);
        }
    }

    pub fn preview(&self) -> Option<&'a Message> {
        self.summary
            .and_then(|summary| summary.root.as_ref())
            .filter(|root| root.message_id == self.id && root.same_thread(self.latest))
            .or(self.loaded_root)
            .or_else(|| {
                self.summary
                    .and_then(|summary| summary.first_visible.as_ref())
                    .filter(|message| {
                        message.receipt_of.is_none() && message.same_thread(self.latest)
                    })
            })
    }
}

pub fn topics(page: &Page) -> Vec<Topic<'_>> {
    let mut topics: Vec<Topic<'_>> = Vec::new();
    for (index, message) in page
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.receipt_of.is_none())
    {
        if let Some(topic) = topics
            .iter_mut()
            .find(|topic| topic.latest.same_thread(message))
        {
            topic.observe(index, message);
        } else {
            let summary = page.topics.iter().find(|summary| summary.matches(message));
            let mut topic = Topic::new(message, summary);
            topic.observe(index, message);
            topics.push(topic);
        }
    }
    topics.sort_by_key(|topic| topic.last_index);
    topics
}

/// Group envelope eligible for a reply control. Butler authorizes the operation.
pub fn can_reply_all(message: &Message) -> bool {
    message.receipt_of.is_none() && !message.recipients.is_empty()
}

/// Prefer the canonical group envelope. A participant's mailbox may only
/// contain replies, so use its first visible group envelope or loaded history.
pub fn group_reply_parent<'a>(
    topics: &'a [TopicSummary],
    messages: &'a [Message],
    previous: Option<&'a Message>,
    thread: &str,
    source: Option<&InboxSource>,
) -> Option<&'a Message> {
    previous
        .into_iter()
        .chain(topics.iter().flat_map(|topic| {
            topic
                .reply_anchor
                .iter()
                .chain(&topic.root)
                .chain(&topic.first_visible)
        }))
        .chain(messages)
        .filter(|message| {
            message.thread_id == thread
                && message.storage_node() == source.map(InboxSource::destination)
                && can_reply_all(message)
        })
        // Keep the same envelope unless history provides a more complete audience.
        .min_by_key(|message| {
            (
                message.message_id != thread || message.in_reply_to_id().is_some(),
                std::cmp::Reverse(message.recipients.len()),
            )
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(source: &str, id: &str, at: &str, sender: &str) -> Message {
        let mut msg: Message = serde_json::from_value(json!({
            "message_id": id, "thread_id": "topic",
            "from": {"alias": sender, "kind": sender, "host": "local"},
            "subject": "Conversation", "created_at": at, "text": id, "is_read": false,
        }))
        .unwrap();
        msg.source = Some(InboxSource::local(source.into()));
        msg
    }

    #[test]
    fn topic_rows_prefer_exact_source_summary_and_preserve_partial_fallback() {
        let own = message("modern", "topic", "01", "operator");
        let receipt = Message {
            receipt_of: Some(own.message_id.clone()),
            ..message("receipts-only", "receipt", "05", "agent")
        };
        let page = Page {
            messages: vec![
                message("legacy", "topic", "01", "operator"),
                message("modern", "reply", "02", "agent"),
                message("partial", "reply", "03", "agent"),
                message("legacy", "reply", "04", "agent"),
                receipt,
            ],
            topics: vec![
                TopicSummary {
                    thread_id: "topic".into(),
                    source: own.source.clone(),
                    root: Some(own),
                    first_visible: None,
                    reply_anchor: None,
                    reply_count: 12,
                    unread_count: Some(0),
                    last_reply_at: Some("09".into()),
                },
                TopicSummary {
                    thread_id: "topic".into(),
                    source: Some(InboxSource::local("partial".into())),
                    root: Some(message("modern", "topic", "01", "operator")),
                    first_visible: Some(message("partial", "off-page", "01", "agent")),
                    reply_anchor: None,
                    reply_count: 5,
                    unread_count: None,
                    last_reply_at: None,
                },
            ],
            ..Page::default()
        };
        let projected = topics(&page);
        let facts = projected
            .iter()
            .map(|topic| {
                (
                    topic.latest.storage_node(),
                    topic.preview().map(|m| m.message_id.as_str()),
                    topic.reply_count,
                    topic.unread,
                    topic.last_reply_at,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            facts,
            [
                (Some("modern"), Some("topic"), 12, 0, Some("09")),
                (Some("partial"), Some("off-page"), 5, 1, Some("03")),
                (Some("legacy"), Some("topic"), 1, 1, Some("04")),
            ]
        );
        assert_eq!(
            projected[1].preview().unwrap().storage_node(),
            Some("partial")
        );
        assert!(topics(&Page::default()).is_empty());
    }
}
