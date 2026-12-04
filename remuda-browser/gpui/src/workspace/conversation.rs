//! The conversation view of the current workspace selection.

pub(super) use remuda::workspace::inbox;
mod group;
mod presentation;
#[cfg(test)]
mod tests;

use super::{session_tree::action_button, LocalGui, Selection};
use crate::theme::theme;
use gpui::{
    div, prelude::*, px, rgb, App, Context, Entity, EntityInputHandler, FocusHandle, ScrollHandle,
    Window,
};
use gpui_kit::base::{input::TextareaState, ScrollbarMode};
use inbox::{Inbox, Message, NativeInbox, Page, Request};
use std::{
    collections::HashMap,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    time::{Duration, Instant},
};

pub(super) struct WorkspaceConversation {
    inbox: Option<Arc<dyn Inbox>>,
    preference: Option<bool>,
    drafts: HashMap<Selection, Conversation>,
    archive: Option<Conversation>,
    pub(super) archive_visible: bool,
    pending: bool,
    replies: (Sender<ResultPage>, Receiver<ResultPage>),
    pub(super) controls: Option<FocusHandle>,
}

type ResultPage = (
    Option<Selection>,
    Request,
    Result<inbox::Reply, inbox::Failure>,
);

struct Conversation {
    editor: Entity<TextareaState>,
    timeline: Timeline,
    behind_thread: Option<Timeline>,
    reply_to: Option<Message>,
    group: Option<group::Composition>,
    notice: Option<String>,
    unconfirmed: bool,
}

struct Timeline {
    thread_id: Option<String>,
    scroll: ScrollHandle,
    page: Option<Page>,
    cursors: Vec<Option<u64>>,
    opened: Option<Message>,
    opened_links: Vec<String>,
    next_refresh: Instant,
}

impl WorkspaceConversation {
    pub(super) fn unavailable() -> Self {
        Self {
            inbox: None,
            preference: None,
            drafts: HashMap::new(),
            archive: None,
            archive_visible: false,
            pending: false,
            replies: mpsc::channel(),
            controls: None,
        }
    }

    pub(super) fn with_inbox(inbox: impl Inbox + 'static) -> Self {
        Self {
            inbox: Some(Arc::new(inbox)),
            ..Self::unavailable()
        }
    }

    pub(super) fn native() -> Self {
        Self::with_inbox(NativeInbox::new(&remuda::daemon::socket_path("default")))
    }

    pub(super) fn supports(&self, selection: Option<&Selection>) -> bool {
        selection
            .zip(self.inbox.as_ref())
            .is_some_and(|(selection, inbox)| inbox.supports(selection))
    }

    pub(super) fn has_inbox(&self) -> bool {
        self.inbox.is_some()
    }

    fn is_visible(&self, selection: Option<&Selection>, compact: bool) -> bool {
        self.archive_visible || self.preference.unwrap_or(compact) && self.supports(selection)
    }

    fn ensure(&mut self, selection: &Selection, window: &mut Window, cx: &mut App) {
        self.drafts
            .entry(selection.clone())
            .or_insert_with(|| Conversation::new(window, cx));
    }

    fn request(&mut self, selection: Option<&Selection>, request: Request) {
        if self.pending {
            return;
        }
        let Some(inbox) = self
            .inbox
            .as_ref()
            .filter(|inbox| selection.is_none_or(|selection| inbox.supports(selection)))
        else {
            return;
        };
        let inbox = inbox.clone();
        self.pending = true;
        let selection = selection.cloned();
        let reply = self.replies.0.clone();
        std::thread::spawn(move || {
            let result = match &selection {
                Some(selection) => request.execute(&*inbox, selection),
                None => request.execute_archive(&*inbox),
            };
            let _ = reply.send((selection, request, result));
        });
    }

    fn tick(
        &mut self,
        selection: Option<&Selection>,
        visible: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Ok((target, request, result)) = self.replies.1.try_recv() {
            self.pending = false;
            let state = match &target {
                Some(selection) => self.drafts.get_mut(selection),
                None => self.archive.as_mut(),
            };
            if let Some(conversation) = state {
                conversation.complete(request, result, window, cx);
            }
        }
        if self.archive_visible && visible {
            let state = self
                .archive
                .get_or_insert_with(|| Conversation::new(window, cx));
            if Instant::now() >= state.timeline.next_refresh {
                let request = state.timeline.refresh();
                self.request(None, request);
            }
            return;
        }
        let Some(selection) = selection.filter(|_| visible) else {
            return;
        };
        self.ensure(selection, window, cx);
        let state = &self.drafts[selection];
        if Instant::now() >= state.timeline.next_refresh {
            self.request(Some(selection), state.timeline.refresh());
        }
    }
}

impl Conversation {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        crate::widgets::init_kit(cx);
        Self {
            editor: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 6)
                    .placeholder("Write a message")
                    .submit_on_enter(false)
            }),
            timeline: Timeline::new(None),
            behind_thread: None,
            reply_to: None,
            group: None,
            notice: None,
            unconfirmed: false,
        }
    }

    fn complete(
        &mut self,
        request: Request,
        result: Result<inbox::Reply, inbox::Failure>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.timeline.next_refresh = Instant::now() + Duration::from_secs(4);
        match result {
            Ok(inbox::Reply::Page(page)) => {
                self.timeline.replace_page(&request, page);
            }
            Ok(inbox::Reply::Opened(message)) => {
                if let Some(row) = self.timeline.page.as_mut().and_then(|page| {
                    page.messages
                        .iter_mut()
                        .find(|row| row.message_id == message.message_id)
                }) {
                    row.is_read = message.is_read;
                }
                self.timeline.opened_links = remuda::document::links::in_message(&message.text);
                self.timeline.opened = Some(*message);
            }
            Ok(inbox::Reply::Sent { queued }) => {
                if let Some(text) = request.sent_text() {
                    self.editor.update(cx, |editor, cx| {
                        if editor.value().as_ref() == text
                            && editor.marked_text_range(window, cx).is_none()
                        {
                            editor.set_value("", window, cx);
                        }
                    });
                }
                self.reply_to = None;
                self.group = None;
                self.notice = Some(if queued {
                    "Message queued for delivery".into()
                } else {
                    "Message sent".into()
                });
                self.timeline.next_refresh = Instant::now();
            }
            Err(error) => {
                if !self.unconfirmed {
                    self.notice = Some(error.message);
                }
                self.unconfirmed |= request.is_write() && error.uncertain;
            }
        }
    }
}

impl Timeline {
    fn new(thread_id: Option<String>) -> Self {
        Self {
            thread_id,
            scroll: ScrollHandle::new(),
            page: None,
            cursors: vec![None],
            opened: None,
            opened_links: Vec::new(),
            next_refresh: Instant::now(),
        }
    }

    fn page_request(&self, cursor: Option<u64>, movement: inbox::PageMove) -> Request {
        match &self.thread_id {
            Some(thread_id) => Request::Thread {
                thread_id: thread_id.clone(),
                after_seq: cursor,
                movement,
            },
            None => Request::Page(cursor, movement),
        }
    }

    fn refresh(&self) -> Request {
        self.page_request(*self.cursors.last().unwrap(), inbox::PageMove::Current)
    }

    fn replace_page(&mut self, request: &Request, page: Page) {
        if let Some((cursor, movement)) = request.page_movement() {
            match movement {
                inbox::PageMove::Current => {}
                inbox::PageMove::Newer => self.cursors.push(cursor),
                inbox::PageMove::Older => {
                    self.cursors.pop();
                }
            }
            if movement != inbox::PageMove::Current {
                self.scroll.set_offset(gpui::Point::default());
            }
        }
        self.page = Some(page);
    }
}

impl LocalGui {
    fn open_conversation_thread(
        &mut self,
        thread_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.conversation_state_mut() {
            if state.timeline.thread_id.as_deref() == Some(thread_id.as_str()) {
                return;
            }
            let previous = std::mem::replace(&mut state.timeline, Timeline::new(Some(thread_id)));
            if state.behind_thread.is_none() {
                state.behind_thread = Some(previous);
            }
            self.tick_conversation(window, cx);
        }
    }

    fn conversation_state_mut(&mut self) -> Option<&mut Conversation> {
        if self.conversation.archive_visible {
            self.conversation.archive.as_mut()
        } else {
            self.selection
                .as_ref()
                .and_then(|key| self.conversation.drafts.get_mut(key))
        }
    }

    pub(super) fn select_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.conversation.archive_visible = true;
        self.node_details_requested = false;
        self.stop_terminal_for_conversation();
        self.close_sidebar_overlay(window, cx);
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        self.tick_conversation(window, cx);
        cx.notify();
    }

    pub(super) fn showing_conversation(&self, window: &Window) -> bool {
        self.conversation.is_visible(
            self.selection.as_ref(),
            self.platform.defaults_to_conversation(window),
        )
    }

    pub(super) fn stop_terminal_for_conversation(&mut self) {
        let unconfirmed = self.line_submission.interrupt();
        self.stop_input_transport();
        self.live_notice =
            unconfirmed.then_some("Input outcome unconfirmed · check the terminal before retrying");
    }

    pub(super) fn select_conversation(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conversation.archive_visible = false;
        let Some(selection) = self.selection.as_ref().cloned() else {
            return;
        };
        if !self.conversation.supports(Some(&selection)) {
            return;
        }
        if enabled {
            self.stop_terminal_for_conversation();
        }
        self.conversation.preference = Some(enabled);
        self.node_details_requested = false;
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        self.tick_conversation(window, cx);
        cx.notify();
    }

    pub(super) fn tick_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self
            .selection
            .as_ref()
            .filter(|selection| !self.showing_node_details() && self.selection_current(selection));
        let visible = self.showing_conversation(window);
        self.conversation.tick(selection, visible, window, cx);
    }

    fn conversation_action(&mut self, request: Request, window: &Window, cx: &mut Context<Self>) {
        if self.conversation.archive_visible {
            if let Some(state) = self.conversation.archive.as_mut() {
                state.notice = None;
            }
            self.conversation.request(None, request);
            cx.notify();
            return;
        }
        if let Some(selection) = self.selection.as_ref().filter(|selection| {
            self.showing_conversation(window) && self.selection_current(selection)
        }) {
            if let Some(state) = self.conversation.drafts.get_mut(selection) {
                if !state.unconfirmed {
                    state.notice = None;
                }
            }
            self.conversation.request(Some(selection), request);
            cx.notify();
        }
    }

    fn send_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.conversation_state_mut() else {
            return;
        };
        let text = state.editor.read(cx).value().to_string();
        if state.unconfirmed
            || text.len() > 64 * 1024
            || state.editor.update(cx, |editor, cx| {
                editor.marked_text_range(window, cx).is_some()
            })
        {
            return;
        }
        let request = if let Some(composition) = &state.group {
            composition.request(&text, cx)
        } else if !text.trim().is_empty() {
            Some(Request::Send {
                text,
                subject: None,
                reply_to: state
                    .reply_to
                    .as_ref()
                    .map(|message| message.message_id.clone()),
            })
        } else {
            None
        };
        if let Some(request) = request {
            self.conversation_action(request, window, cx);
        }
    }

    pub(super) fn active_thread_subject(&self) -> Option<String> {
        let state = self
            .selection
            .as_ref()
            .and_then(|key| self.conversation.drafts.get(key))?;
        let timeline = &state.timeline;
        presentation::topic(timeline.page.as_ref()?, timeline.thread_id.as_deref()?)
    }

    fn choose_reply(&mut self, message: &Message, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.conversation_state_mut() {
            state.reply_to = Some(message.clone());
            state
                .editor
                .update(cx, |editor, cx| editor.focus(window, cx));
            self.platform.request_keyboard(window);
            cx.notify();
        }
    }

    pub(super) fn keep_latest_reply_visible(&mut self) {
        if let Some(state) = self.conversation_state_mut() {
            let latest = state.timeline.page.as_ref().and_then(|page| {
                page.messages
                    .iter()
                    .rev()
                    .find(|message| message.receipt_of.is_none())
            });
            if state
                .reply_to
                .as_ref()
                .zip(latest)
                .is_some_and(|(reply, latest)| reply.message_id == latest.message_id)
            {
                state.timeline.scroll.scroll_to_bottom();
            }
        }
    }

    pub(super) fn conversation_pane(
        &self,
        title: &str,
        use_rail: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let archive = self.conversation.archive_visible;
        let state = if archive {
            self.conversation.archive.as_ref()
        } else {
            self.selection
                .as_ref()
                .and_then(|key| self.conversation.drafts.get(key))
        };
        let exact_session = self
            .selection
            .as_ref()
            .map(|selection| selection.name.as_str());
        let busy = self.conversation.pending;
        let recipient = title.to_owned();
        let current = archive
            || self
                .selection
                .as_ref()
                .is_some_and(|selection| self.selection_current(selection));
        div()
            .id("conversation-pane")
            .debug_selector(|| "conversation-pane".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .when(state.is_none(), |pane| {
                pane.child(if current {
                    if archive {
                        "Loading archive…"
                    } else {
                        "Loading conversation…"
                    }
                } else {
                    "Session unavailable"
                })
            })
            .when_some(state, |pane, state| {
                let in_thread = state.timeline.thread_id.is_some();
                let may_send = !state.editor.read(cx).value().trim().is_empty()
                    || state
                        .group
                        .as_ref()
                        .is_some_and(group::Composition::allows_empty_body);
                let main = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap_2()
                    .child(conversation_toolbar(state, busy || !current, cx))
                    .when(in_thread, |pane| {
                        pane.child(presentation::thread_messages(
                            state,
                            exact_session,
                            busy || !current,
                            self.documents.is_some(),
                            !archive,
                            cx,
                        ))
                    })
                    .when(
                        !in_thread && state.timeline.opened.is_none() && !archive,
                        |pane| pane.child(presentation::topic_list(state, busy || !current, cx)),
                    )
                    .when(
                        !in_thread && (state.timeline.opened.is_some() || archive),
                        |pane| {
                            pane.child(conversation_messages(
                                state,
                                busy || !current,
                                self.documents.is_some(),
                                !archive,
                                cx,
                            ))
                        },
                    )
                    .when_some(state.group.as_ref(), |pane, composition| {
                        pane.child(self.group_fields(composition, busy || state.unconfirmed, cx))
                    })
                    .when_some(state.reply_to.as_ref(), |pane, parent| {
                        pane.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(div().flex_1().min_w_0().truncate().text_sm().child(
                                    format!(
                                        "Replying to {} · {}",
                                        parent.from.alias,
                                        parent.text.chars().take(110).collect::<String>()
                                    ),
                                ))
                                .child(
                                    action_button("conversation-new-message", "New message", false)
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(state) =
                                                this.selection.as_ref().and_then(|key| {
                                                    this.conversation.drafts.get_mut(key)
                                                })
                                            {
                                                state.reply_to = None;
                                                cx.notify();
                                            }
                                        })),
                                ),
                        )
                    })
                    .when_some(state.notice.as_ref(), |pane, notice| {
                        pane.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme().muted))
                                .child(notice.clone()),
                        )
                    })
                    .when(state.unconfirmed, |pane| {
                        pane.child(
                            action_button(
                                "conversation-acknowledge",
                                "I checked the conversation",
                                false,
                            )
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(state) = this.conversation_state_mut() {
                                    state.unconfirmed = false;
                                    state.notice = None;
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .when(!archive || state.group.is_some(), |pane| {
                        pane.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .min_w_0()
                                .w_full()
                                .max_w(px(746.))
                                .mx_auto()
                                .pt_2()
                                .border_t_1()
                                .border_color(rgb(theme().border))
                                .child(
                                    div()
                                        .id("conversation-draft")
                                        .debug_selector(|| "conversation-draft".into())
                                        .flex_1()
                                        .min_w_0()
                                        .bg(rgb(theme().input))
                                        .p_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(theme().border))
                                        .on_click(cx.listener(|gui, _, window, _| {
                                            gui.platform.request_keyboard(window);
                                        }))
                                        .child(crate::widgets::editing::text_area(
                                            &state.editor,
                                            self.platform.mobile,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_xs()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .text_color(rgb(theme().muted))
                                                .child(format!("To · {recipient}")),
                                        )
                                        .child(
                                            action_button(
                                                "conversation-send",
                                                state.group.as_ref().map_or(
                                                    if state.reply_to.is_some() {
                                                        "Send reply"
                                                    } else {
                                                        "Send"
                                                    },
                                                    group::Composition::button_label,
                                                ),
                                                true,
                                            )
                                            .bg(rgb(if may_send {
                                                theme().primary
                                            } else {
                                                theme().surface
                                            }))
                                            .text_color(rgb(if may_send {
                                                theme().on_primary
                                            } else {
                                                theme().muted
                                            }))
                                            .px_4()
                                            .py_2()
                                            .disabled(
                                                !may_send
                                                    || busy
                                                    || !current
                                                    || state.unconfirmed
                                                    || state
                                                        .group
                                                        .as_ref()
                                                        .is_some_and(|group| !group.has_targets()),
                                            )
                                            .on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    this.send_conversation(window, cx)
                                                }),
                                            ),
                                        ),
                                ),
                        )
                    });
                pane.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .gap_4()
                        .child(main)
                        .when(use_rail && in_thread && !archive, |layout| {
                            layout.child(presentation::context_panel(state, busy || !current, cx))
                        }),
                )
            })
    }
}

fn conversation_toolbar(
    state: &Conversation,
    disabled: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let timeline = &state.timeline;
    let request = timeline.refresh();
    div()
        .flex()
        .gap_2()
        .when(state.behind_thread.is_some(), |toolbar| {
            toolbar.child(
                action_button("conversation-back-from-thread", "‹ All topics", false)
                    .bg(rgb(theme().bg))
                    .text_color(rgb(theme().link))
                    .disabled(disabled)
                    .on_click(cx.listener(|gui, _, _, cx| {
                        if let Some(state) = gui.conversation_state_mut() {
                            if let Some(timeline) = state.behind_thread.take() {
                                state.timeline = timeline;
                                cx.notify();
                            }
                        }
                    })),
            )
        })
        .when(
            state.group.is_none() && state.timeline.thread_id.is_none(),
            |toolbar| {
                toolbar.child(
                    action_button("conversation-group-message", "New group", false)
                        .disabled(disabled || state.unconfirmed)
                        .on_click(cx.listener(|gui, _, window, cx| {
                            gui.start_group(group::Kind::New, window, cx);
                        })),
                )
            },
        )
        .child(
            action_button("conversation-refresh", "Refresh", false)
                .disabled(disabled)
                .on_click(cx.listener(move |gui, _, window, cx| {
                    gui.conversation_action(request.clone(), window, cx)
                })),
        )
        .when_some(
            timeline.cursors.iter().rev().nth(1).copied(),
            |toolbar, previous| {
                let request = timeline.page_request(previous, inbox::PageMove::Older);
                toolbar.child(
                    action_button("conversation-older", "Older", false)
                        .disabled(disabled)
                        .on_click(cx.listener(move |gui, _, window, cx| {
                            gui.conversation_action(request.clone(), window, cx)
                        })),
                )
            },
        )
        .when_some(
            timeline.page.as_ref().and_then(|page| page.next_after_seq),
            |toolbar, next| {
                let request = timeline.page_request(Some(next), inbox::PageMove::Newer);
                toolbar.child(
                    action_button("conversation-newer", "Newer", false)
                        .disabled(disabled)
                        .on_click(cx.listener(move |gui, _, window, cx| {
                            gui.conversation_action(request.clone(), window, cx)
                        })),
                )
            },
        )
}

fn conversation_messages(
    state: &Conversation,
    disabled: bool,
    has_reader: bool,
    can_reply: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let timeline = &state.timeline;
    let content = div()
        .id("conversation-messages")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&timeline.scroll)
        .when_some(timeline.page.as_ref(), |list, page| {
            list.when(page.messages.is_empty(), |list| {
                list.child(
                    div()
                        .text_sm()
                        .text_color(rgb(theme().muted))
                        .child("No messages yet"),
                )
            })
            .children(page.messages.iter().map(|message| {
                let id = message.message_id.clone();
                let opened = timeline
                    .opened
                    .as_ref()
                    .filter(|opened| opened.message_id == id);
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_1()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(theme().divider))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().text_sm().truncate().child(message.subject.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .text_color(rgb(theme().muted))
                                            .child(
                                                div().truncate().child(message.from.alias.clone()),
                                            )
                                            .child(presentation::meta_label(
                                                &message.message_id,
                                                message.created_at.clone(),
                                                presentation::time(message),
                                            ))
                                            .when(!message.is_read, |metadata| {
                                                metadata.child(presentation::unread_dot(
                                                    format!(
                                                        "archive-unread-{}",
                                                        message.message_id
                                                    ),
                                                    "Unread message".into(),
                                                ))
                                            }),
                                    ),
                            )
                            .child(
                                action_button(format!("conversation-open-{id}"), "Open", false)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.conversation_action(
                                            Request::Open(id.clone()),
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                            .when_some(
                                opened.filter(|message| can_reply && message.can_reply()),
                                |header, message| {
                                    let message = message.clone();
                                    header.child(
                                        action_button("conversation-reply", "Reply", false)
                                            .disabled(disabled)
                                            .on_click(cx.listener(move |gui, _, window, cx| {
                                                if let Some(state) =
                                                    gui.selection.as_ref().and_then(|key| {
                                                        gui.conversation.drafts.get_mut(key)
                                                    })
                                                {
                                                    state.reply_to = Some(message.clone());
                                                    state.editor.update(cx, |editor, cx| {
                                                        editor.focus(window, cx)
                                                    });
                                                    gui.platform.request_keyboard(window);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                },
                            ),
                    )
                    .when_some(opened, |row, message| {
                        let thread = message.thread_id.clone();
                        row.when(has_reader && !timeline.opened_links.is_empty(), |row| {
                            row.child(document_links(&timeline.opened_links, cx))
                        })
                        .when(timeline.thread_id.is_none(), |row| {
                            row.child(
                                action_button("conversation-show-thread", "Open thread", false)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.open_conversation_thread(thread.clone(), window, cx);
                                    })),
                            )
                        })
                        .child(group::message_actions(
                            message,
                            disabled || state.unconfirmed,
                            cx,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .text_sm()
                                .whitespace_normal()
                                .child(message.text.clone()),
                        )
                    })
            }))
        });
    crate::widgets::scroll_area(&timeline.scroll, ScrollbarMode::Scrolling, theme(), content)
}

fn document_links(uris: &[String], cx: &mut Context<LocalGui>) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(uris.iter().enumerate().map(|(index, uri)| {
            let uri = uri.clone();
            let name = uri.rsplit('/').next().unwrap_or_default();
            action_button(
                format!("conversation-document-{index}"),
                name.to_owned(),
                false,
            )
            .accessibility_label(format!("Open {name}"))
            .text_color(rgb(theme().fg))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(documents) = &this.documents {
                    if this.platform.mobile {
                        window.dismiss_virtual_keyboard();
                    }
                    documents.update(cx, |reader, cx| {
                        reader.open_drive_link(&uri);
                        cx.notify();
                    });
                }
            }))
        }))
}
