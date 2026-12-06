use super::{action_button, group, inbox, message_body::MessageBody, Conversation, LocalGui};
use crate::document::browser::Browser;
use crate::theme::theme;
use gpui_kit::base::ScrollbarMode;

use gpui::{div, prelude::*, px, relative, rgb, Context, FontWeight, WeakEntity};

pub(super) fn time(message: &inbox::Message) -> &str {
    message
        .created_at
        .split_once(['T', ' '])
        .and_then(|(_, time)| time.get(..5))
        .filter(|time| time.as_bytes()[2] == b':')
        .unwrap_or("")
}

pub(super) fn meta_label(id: &str, label: String, shown: &str) -> impl IntoElement {
    div()
        .id(format!("message-time-{id}"))
        .aria_label(label.clone())
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.clone())).into())
        .text_xs()
        .text_color(rgb(theme().muted))
        .child(shown.to_owned())
}

pub(super) fn unread_dot(id: String, label: String) -> impl IntoElement {
    div()
        .id(id)
        .aria_label(label.clone())
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.clone())).into())
        .size(px(6.))
        .flex_none()
        .rounded_full()
        .bg(rgb(theme().primary))
}

fn author(message: &inbox::Message) -> String {
    if mine(message) {
        "You".into()
    } else {
        message
            .from
            .host
            .as_deref()
            .filter(|host| *host != "local")
            .map_or_else(
                || message.from.alias.clone(),
                |host| format!("{} @ {host}", message.from.alias),
            )
    }
}

fn mine(message: &inbox::Message) -> bool {
    message.from.kind.as_deref() == Some("operator")
}

fn compact_timestamp(timestamp: &str) -> String {
    match timestamp.split_once(['T', ' ']) {
        Some((date, time)) if time.get(..5).is_some() => format!("{date} {}", &time[..5]),
        _ => timestamp.to_owned(),
    }
}

fn message_byline(message: &inbox::Message, unread: usize) -> impl IntoElement {
    let timestamp = compact_timestamp(&message.created_at);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(rgb(theme().muted))
        .child(author(message))
        .child(meta_label(
            &message.message_id,
            message.created_at.clone(),
            &timestamp,
        ))
        .when(unread > 0, |line| {
            line.child(unread_dot(
                format!("unread-{}", message.message_id),
                format!("{unread} unread"),
            ))
        })
}

fn message_block(outbound: bool) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .w(relative(if outbound { 0.82 } else { 1. }))
        .max_w(px(520.))
}

fn subject(message: &inbox::Message) -> Option<&str> {
    let subject = message.subject.trim_start_matches("Re: ");
    (!subject.is_empty() && subject != "Message from operator").then_some(subject)
}

pub(super) fn topic(page: &inbox::Page, id: &str) -> Option<String> {
    page.messages
        .iter()
        .find(|message| message.message_id == id)
        .or_else(|| {
            page.messages
                .iter()
                .find(|message| message.receipt_of.is_none())
        })
        .and_then(subject)
        .map(str::to_owned)
}

pub(super) fn remove_links(text: &str, links: &[String]) -> String {
    links
        .iter()
        .fold(text.to_owned(), |text, uri| text.replace(uri, ""))
}

fn excerpt(message: &inbox::Message) -> String {
    let links = remuda::document::links::in_message(&message.text);
    let text = remove_links(&message.text, &links);
    let snippet = text
        .split_whitespace()
        .take(20)
        .collect::<Vec<_>>()
        .join(" ");
    if snippet.is_empty() {
        links.into_iter().next().unwrap_or_default()
    } else {
        snippet
    }
}

pub(super) fn thread_messages(
    state: &Conversation,
    reply_to_session: Option<&str>,
    disabled: bool,
    reader: Option<WeakEntity<Browser>>,
    can_reply: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let timeline = &state.timeline;
    let scroll = &timeline.scroll;
    let colors = theme();
    let list = div()
        .id("conversation-thread-timeline")
        .debug_selector(|| "conversation-thread-timeline".into())
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .when_some(timeline.page.as_ref(), |list, page| {
            let messages = &page.messages;
            list.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .justify_end()
                    .min_h(relative(1.))
                    .max_w(px(770.))
                    .w_full()
                    .mx_auto()
                    .px_3()
                    .pt_2()
                    .pb_3()
                    .gap_3()
                    .children(
                        messages
                            .iter()
                            .filter(|message| message.receipt_of.is_none())
                            .map(|message| {
                                let outbound = mine(message);
                                let quote = message
                                    .in_reply_to_id()
                                    .and_then(|parent| {
                                        messages.iter().find(|entry| entry.message_id == parent)
                                    })
                                    .map(|parent| {
                                        parent.text.chars().take(100).collect::<String>()
                                    });
                                let received = messages.iter().find(|item| {
                                    item.receipt_of.as_deref() == Some(message.message_id.as_str())
                                });
                                let open_id = message.message_id.clone();
                                let source = message.source.clone();
                                let selector = format!("conversation-message-{open_id}");
                                let block = message_block(outbound)
                                    .id(selector.clone())
                                    .debug_selector(move || selector.clone())
                                    .child(message_byline(
                                        message,
                                        usize::from(!outbound && !message.is_read),
                                    ))
                                    .when_some(quote, |block, quote| {
                                        block.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(colors.muted))
                                                .pl_2()
                                                .border_l_2()
                                                .border_color(rgb(colors.handle))
                                                .truncate()
                                                .child(quote),
                                        )
                                    })
                                    .when(!message.text.is_empty(), |block| {
                                        block.child(MessageBody {
                                            key: format!(
                                                "thread-{}-{}",
                                                message.storage_node().unwrap_or_default(),
                                                message.message_id
                                            ),
                                            text: message.text.clone(),
                                            reader: reader.clone(),
                                        })
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .items_center()
                                            .when(outbound, |bar| bar.justify_end())
                                            .when_some(received, |bar, receipt| {
                                                bar.child(meta_label(
                                                    &receipt.message_id,
                                                    format!("Read by {}", receipt.from.alias),
                                                    "✓✓",
                                                ))
                                            })
                                            .when(!outbound && !message.is_read, |bar| {
                                                bar.child(
                                                    action_button(
                                                        format!(
                                                            "conversation-open-{}",
                                                            message.message_id
                                                        ),
                                                        "✓",
                                                        false,
                                                    )
                                                    .accessibility_label("Mark read")
                                                    .tooltip(|_, cx| {
                                                        cx.new(|_| {
                                                            crate::widgets::FullName(
                                                                "Mark read".into(),
                                                            )
                                                        })
                                                        .into()
                                                    })
                                                    .bg(rgb(colors.bg))
                                                    .text_color(rgb(colors.link))
                                                    .disabled(disabled)
                                                    .on_click(cx.listener(
                                                        move |gui, _, window, cx| {
                                                            gui.conversation_action_at(
                                                                inbox::Request::Open(
                                                                    open_id.clone(),
                                                                ),
                                                                source.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                                )
                                            })
                                            .child(group::message_actions(
                                                message,
                                                (can_reply
                                                    && reply_to_session
                                                        == Some(message.from.alias.as_str()))
                                                .then(|| {
                                                    format!("thread-reply-{}", message.message_id)
                                                        .into()
                                                }),
                                                disabled,
                                                state.unconfirmed,
                                                cx,
                                            )),
                                    );
                                div()
                                    .flex()
                                    .flex_none()
                                    .min_w_0()
                                    .when(outbound, |row| row.justify_end())
                                    .child(block)
                            }),
                    ),
            )
        });
    state.timeline.keep_scroll_position(
        crate::widgets::scroll_area(scroll, ScrollbarMode::Scrolling, colors, list),
        cx,
    )
}

struct Topic<'a> {
    id: &'a str,
    root: Option<&'a inbox::Message>,
    latest: &'a inbox::Message,
    unread: usize,
    reply_count: usize,
    last_reply_at: Option<&'a str>,
    last_index: usize,
}

fn topics(page: &inbox::Page) -> Vec<Topic<'_>> {
    let mut topics: Vec<Topic<'_>> = Vec::new();
    for (index, message) in page
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.receipt_of.is_none())
    {
        let root = (message.message_id == message.thread_id).then_some(message);
        let unread = usize::from(!mine(message) && !message.is_read);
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
            topic.reply_count = summary.reply_count;
            topic.last_reply_at = summary.last_reply_at.as_deref().or(topic.last_reply_at);
        }
    }
    topics.sort_by_key(|topic| topic.last_index);
    topics
}

pub(super) fn topic_list(
    state: &Conversation,
    disabled: bool,
    reader: Option<WeakEntity<Browser>>,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let colors = theme();
    let scroll = &state.timeline.scroll;
    let list = div()
        .id("conversation-topic-list")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .when_some(state.timeline.page.as_ref(), |list, page| {
            let topics = topics(page);
            list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .max_w(px(770.))
                    .w_full()
                    .mx_auto()
                    .px_3()
                    .pt_2()
                    .pb_3()
                    .when(
                        topics.is_empty() && state.timeline.read_failure.is_none(),
                        |list| {
                            list.child(
                                div()
                                    .text_color(rgb(colors.muted))
                                    .child("No conversations yet"),
                            )
                        },
                    )
                    .children(topics.into_iter().map(|topic| {
                        let thread = topic.id.to_owned();
                        let source = topic.latest.source.clone();
                        let selector = format!("topic-{thread}");
                        let element = source.as_ref().map_or_else(
                            || selector.clone(),
                            |source| format!("{selector}-{}", source.destination()),
                        );
                        let outbound = topic.root.is_some_and(mine);
                        let count = match topic.reply_count {
                            1 => "1 reply".to_owned(),
                            count => format!("{count} replies"),
                        };
                        let reply_selector = format!("{element}-replies");
                        let open_thread = thread.clone();
                        let open_source = source.clone();
                        let block = message_block(outbound)
                            .when_some(topic.root, |block, message| {
                                block.child(message_byline(message, topic.unread)).child(
                                    MessageBody {
                                        key: format!("{element}-root"),
                                        text: message.text.clone(),
                                        reader: reader.clone(),
                                    },
                                )
                            })
                            .when(topic.root.is_none(), |block| {
                                block.child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(colors.muted))
                                        .child("Original message unavailable"),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        action_button(reply_selector.clone(), count, false)
                                            .debug_selector(move || reply_selector.clone())
                                            .self_start()
                                            .text_xs()
                                            .text_color(rgb(colors.link))
                                            .disabled(disabled)
                                            .on_click(cx.listener(move |gui, _, window, cx| {
                                                cx.stop_propagation();
                                                gui.open_conversation_thread(
                                                    thread.clone(),
                                                    source.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .when_some(topic.last_reply_at, |footer, timestamp| {
                                        let label =
                                            format!("Last reply {}", compact_timestamp(timestamp));
                                        footer.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(colors.muted))
                                                .debug_selector(|| "conversation-last-reply".into())
                                                .child(label),
                                        )
                                    }),
                            );
                        div()
                            .id(element)
                            .debug_selector(move || selector.clone())
                            .flex()
                            .flex_none()
                            .min_w_0()
                            .when(outbound, |row| row.justify_end())
                            .child(block)
                            .when(!disabled, |row| {
                                row.on_click(cx.listener(move |gui, _, window, cx| {
                                    if gpui_kit::base::TextSelection::has_selection(window, cx) {
                                        return;
                                    }
                                    gui.open_conversation_thread(
                                        open_thread.clone(),
                                        open_source.clone(),
                                        window,
                                        cx,
                                    );
                                }))
                            })
                    })),
            )
        });
    state.timeline.keep_scroll_position(
        crate::widgets::scroll_area(scroll, ScrollbarMode::Scrolling, colors, list),
        cx,
    )
}

pub(super) fn context_panel(
    state: &Conversation,
    disabled: bool,
    cx: &mut Context<LocalGui>,
) -> Option<impl IntoElement> {
    let colors = theme();
    let related = state
        .behind_thread
        .as_ref()
        .and_then(|timeline| timeline.page.as_ref())
        .map(topics)
        .unwrap_or_default();
    if !related.iter().any(|topic| {
        !state
            .timeline
            .is_thread(topic.id, topic.latest.source.as_ref())
    }) {
        return None;
    }
    Some(
        div()
            .id("conversation-related-topics")
            .debug_selector(|| "conversation-related-topics".into())
            .w(px(224.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .border_l_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.panel))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Topics"),
            )
            .children(related.into_iter().map(|topic| {
                let source = topic.latest.source.clone();
                let active = state.timeline.is_thread(topic.id, source.as_ref());
                let id = topic.id.to_owned();
                let element = source.as_ref().map_or_else(
                    || format!("related-topic-{id}"),
                    |source| format!("related-topic-{id}-{}", source.destination()),
                );
                action_button(
                    element,
                    topic.root.and_then(subject).map_or_else(
                        || excerpt(topic.root.unwrap_or(topic.latest)),
                        str::to_owned,
                    ),
                    active,
                )
                .w_full()
                .justify_start()
                .p_2()
                .rounded_md()
                .disabled(disabled || active)
                .on_click(cx.listener(move |gui, _, window, cx| {
                    gui.open_conversation_thread(id.clone(), source.clone(), window, cx);
                }))
            })),
    )
}
