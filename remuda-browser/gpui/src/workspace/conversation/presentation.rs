use super::{action_button, document_links, group, inbox, Conversation, LocalGui};
use crate::theme::theme;
use gpui_kit::base::ScrollbarMode;

use gpui::{div, prelude::*, px, rgb, Context, FontWeight, ScrollHandle};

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

pub(super) fn topic(page: &inbox::Page, id: &str) -> Option<String> {
    page.messages
        .iter()
        .find(|message| message.message_id == id)
        .or_else(|| page.messages.first())
        .map(|message| message.subject.trim_start_matches("Re: ").into())
}

pub(super) fn thread_messages(
    state: &Conversation,
    reply_to_session: Option<&str>,
    disabled: bool,
    has_reader: bool,
    can_reply: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let timeline = &state.timeline;
    let scroll: &ScrollHandle = &timeline.scroll;
    let colors = theme();
    let list = div()
        .id("conversation-thread-timeline")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .when_some(timeline.page.as_ref(), |list, page| {
            let messages = &page.messages;
            let date = messages
                .first()
                .and_then(|message| message.created_at.get(..10));
            list.child(
                div()
                    .flex()
                    .flex_col()
                    .max_w(px(770.))
                    .w_full()
                    .mx_auto()
                    .px_3()
                    .pt_2()
                    .gap_3()
                    .pb_3()
                    .when_some(date, |body, date| {
                        body.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .text_xs()
                                .text_color(rgb(colors.muted))
                                .child(div().h(px(1.)).flex_1().bg(rgb(colors.divider)))
                                .child(date.to_owned())
                                .child(div().h(px(1.)).flex_1().bg(rgb(colors.divider))),
                        )
                    })
                    .children(
                        messages
                            .iter()
                            .filter(|message| message.receipt_of.is_none())
                            .map(|message| {
                                let outbound = mine(message);
                                let who = author(message);
                                let avatar = if outbound {
                                    "Y".into()
                                } else {
                                    message
                                        .from
                                        .alias
                                        .chars()
                                        .take(1)
                                        .collect::<String>()
                                        .to_uppercase()
                                };
                                let quote = message
                                    .in_reply_to_id()
                                    .and_then(|parent| {
                                        messages.iter().find(|entry| entry.message_id == parent)
                                    })
                                    .map(|parent| {
                                        parent.text.chars().take(100).collect::<String>()
                                    });
                                let linked_docs =
                                    remuda::document::links::in_message(&message.text);
                                let body = linked_docs
                                    .iter()
                                    .fold(message.text.clone(), |text, uri| text.replace(uri, ""))
                                    .trim()
                                    .to_owned();
                                let received = messages.iter().find(|item| {
                                    item.receipt_of.as_deref() == Some(message.message_id.as_str())
                                });
                                let avatar = div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(34.))
                                    .rounded_md()
                                    .bg(rgb(if outbound {
                                        colors.selected
                                    } else {
                                        colors.surface
                                    }))
                                    .text_color(rgb(colors.fg))
                                    .font_weight(FontWeight::BOLD)
                                    .text_sm()
                                    .child(avatar);
                                let open_id = message.message_id.clone();
                                let reply_message = message.clone();
                                let block = div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .min_w_0()
                                    .when(outbound, |block| block.max_w(px(520.)))
                                    .when(!outbound, |block| block.flex_1())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(who),
                                            )
                                            .child(meta_label(
                                                &message.message_id,
                                                message.created_at.clone(),
                                                time(message),
                                            ))
                                            .when(!outbound && !message.is_read, |byline| {
                                                byline.child(unread_dot(
                                                    format!("unread-{}", message.message_id),
                                                    "Unread message".into(),
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .min_w_0()
                                            .p_3()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(rgb(if outbound {
                                                colors.handle
                                            } else {
                                                colors.border
                                            }))
                                            .bg(rgb(if outbound {
                                                colors.selected
                                            } else {
                                                colors.panel
                                            }))
                                            .when_some(quote, |bubble, quote| {
                                                bubble.child(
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
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .line_height(px(22.))
                                                    .whitespace_normal()
                                                    .child(body),
                                            )
                                            .when(
                                                has_reader && !linked_docs.is_empty(),
                                                |bubble| {
                                                    bubble.child(document_links(&linked_docs, cx))
                                                },
                                            ),
                                    )
                                    .when_some(received, |block, receipt| {
                                        block.child(meta_label(
                                            &receipt.message_id,
                                            format!("Read by {}", receipt.from.alias),
                                            "✓✓",
                                        ))
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .items_start()
                                            .when(
                                                can_reply
                                                    && message.can_reply()
                                                    && reply_to_session
                                                        == Some(message.from.alias.as_str()),
                                                |bar| {
                                                    bar.child(
                                                        action_button(
                                                            format!(
                                                                "thread-reply-{}",
                                                                message.message_id
                                                            ),
                                                            "Reply",
                                                            false,
                                                        )
                                                        .bg(rgb(colors.bg))
                                                        .text_color(rgb(colors.link))
                                                        .disabled(disabled)
                                                        .on_click(cx.listener(
                                                            move |gui, _, window, cx| {
                                                                gui.choose_reply(
                                                                    &reply_message,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                    )
                                                },
                                            )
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
                                                            gui.conversation_action(
                                                                inbox::Request::Open(
                                                                    open_id.clone(),
                                                                ),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                                )
                                            })
                                            .child(group::message_actions(
                                                message,
                                                disabled || state.unconfirmed,
                                                cx,
                                            )),
                                    );
                                let row = div().flex().gap_3().min_w_0().items_start();
                                if outbound {
                                    row.justify_end().child(block).child(avatar)
                                } else {
                                    row.child(avatar).child(block)
                                }
                            }),
                    ),
            )
        });
    state
        .timeline
        .keep_scroll_position(crate::widgets::scroll_area(
            scroll,
            ScrollbarMode::Scrolling,
            colors,
            list,
        ))
}

struct Topic<'a> {
    id: &'a str,
    title: &'a str,
    latest: &'a inbox::Message,
    unread: usize,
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
        let unread = usize::from(!mine(message) && !message.is_read);
        if let Some(topic) = topics
            .iter_mut()
            .find(|topic| topic.id == message.thread_id)
        {
            if message.message_id == message.thread_id {
                topic.title = &message.subject;
            }
            topic.latest = message;
            topic.unread += unread;
            topic.last_index = index;
        } else {
            topics.push(Topic {
                id: &message.thread_id,
                title: message.subject.trim_start_matches("Re: "),
                latest: message,
                unread,
                last_index: index,
            });
        }
    }
    topics.sort_by_key(|topic| topic.last_index);
    topics
}

pub(super) fn topic_list(
    state: &Conversation,
    disabled: bool,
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
                    .px_2()
                    .pt_3()
                    .when(topics.is_empty(), |list| {
                        list.child(
                            div()
                                .text_color(rgb(colors.muted))
                                .child("No conversations yet"),
                        )
                    })
                    .children(topics.into_iter().map(|topic| {
                        let thread = topic.id.to_owned();
                        let excerpt = remuda::document::links::in_message(&topic.latest.text)
                            .iter()
                            .fold(topic.latest.text.clone(), |text, uri| text.replace(uri, ""))
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        let selector = format!("topic-{thread}");
                        gpui_kit::base::Button::new(selector.clone())
                            .debug_selector(move || selector.clone())
                            .w_full()
                            .flex()
                            .flex_col()
                            .items_start()
                            .min_w_0()
                            .gap_1()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(rgb(colors.border))
                            .bg(rgb(colors.panel))
                            .disabled(disabled)
                            .hover(|button| button.bg(rgb(colors.hover)))
                            .focus_visible(|button| button.border_color(rgb(colors.accent)))
                            .on_click(cx.listener(move |gui, _, window, cx| {
                                gui.open_conversation_thread(thread.clone(), window, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .min_w_0()
                                    .w_full()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(topic.title.to_owned()),
                                    )
                                    .when(topic.unread > 0, |line| {
                                        line.child(unread_dot(
                                            format!("topic-unread-{}", topic.id),
                                            format!("{} unread", topic.unread),
                                        ))
                                    }),
                            )
                            .child(div().w_full().min_w_0().truncate().text_sm().child(excerpt))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(colors.muted))
                                    .child(author(topic.latest))
                                    .child(meta_label(
                                        &topic.latest.message_id,
                                        topic.latest.created_at.clone(),
                                        time(topic.latest),
                                    )),
                            )
                    })),
            )
        });
    state
        .timeline
        .keep_scroll_position(crate::widgets::scroll_area(
            scroll,
            ScrollbarMode::Scrolling,
            colors,
            list,
        ))
}

pub(super) fn context_panel(
    state: &Conversation,
    disabled: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let colors = theme();
    let selected = state.timeline.thread_id.clone();
    let related = state
        .behind_thread
        .as_ref()
        .and_then(|timeline| timeline.page.as_ref())
        .map(topics)
        .unwrap_or_default();
    div()
        .w(px(224.))
        .flex_none()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .border_l_1()
        .border_color(rgb(colors.border))
        .bg(rgb(colors.panel))
        .when(!related.is_empty(), |rail| {
            rail.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Topics"),
            )
        })
        .children(related.into_iter().map(|topic| {
            let active = selected.as_deref() == Some(topic.id);
            let id = topic.id.to_owned();
            action_button(
                format!("related-topic-{id}"),
                topic.title.to_owned(),
                active,
            )
            .w_full()
            .justify_start()
            .p_2()
            .rounded_md()
            .disabled(disabled || active)
            .on_click(cx.listener(move |gui, _, window, cx| {
                gui.open_conversation_thread(id.clone(), window, cx);
            }))
        }))
}
