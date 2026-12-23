//! Thread rows projected from authorized Inbox history.

use super::{Message, Page};

pub struct Topic<'a> {
    pub id: &'a str,
    root: Option<&'a Message>,
    first_visible: Option<&'a Message>,
    pub latest: &'a Message,
    pub unread: usize,
    pub reply_count: usize,
    pub last_reply_at: Option<&'a str>,
    last_index: usize,
}

impl<'a> Topic<'a> {
    pub fn preview(&self) -> Option<&'a Message> {
        self.root.or(self.first_visible)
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
        let root = (message.message_id == message.thread_id).then_some(message);
        let unread =
            usize::from(message.from.kind.as_deref() != Some("operator") && !message.is_read);
        let reply = usize::from(root.is_none());
        let reply_at = root.is_none().then_some(message.created_at.as_str());
        if let Some(topic) = topics
            .iter_mut()
            .find(|topic| topic.latest.same_thread(message))
        {
            topic.root = root.or(topic.root);
            topic.latest = message;
            topic.unread += unread;
            topic.reply_count += reply;
            topic.last_reply_at = reply_at.or(topic.last_reply_at);
            topic.last_index = index;
        } else {
            topics.push(Topic {
                id: &message.thread_id,
                root,
                first_visible: None,
                latest: message,
                unread,
                reply_count: reply,
                last_reply_at: reply_at,
                last_index: index,
            });
        }
    }
    for topic in &mut topics {
        if let Some(summary) = page
            .topics
            .iter()
            .find(|summary| summary.matches(topic.latest))
        {
            topic.root = summary
                .root
                .as_ref()
                .filter(|root| root.message_id == topic.id && root.same_thread(topic.latest))
                .or(topic.root);
            topic.first_visible = summary.first_visible.as_ref().filter(|message| {
                message.receipt_of.is_none() && message.same_thread(topic.latest)
            });
            topic.unread = summary.unread_count.unwrap_or(topic.unread);
            topic.reply_count = summary.reply_count;
            topic.last_reply_at = summary.last_reply_at.as_deref().or(topic.last_reply_at);
        }
    }
    topics.sort_by_key(|topic| topic.last_index);
    topics
}
