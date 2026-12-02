//! The conversation view of the current workspace selection.

pub(super) mod inbox;

use super::{session_tree::action_button, LocalGui, Selection};
use crate::theme::theme;
use gpui::{div, prelude::*, rgb, Context, FocusHandle, ScrollHandle, Window};
use gpui_kit::base::ScrollbarMode;
use inbox::{Inbox, Message, NativeInbox, Page, Request, ResultPage};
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
    visible: bool,
    drafts: HashMap<Selection, Conversation>,
    pending: bool,
    replies: (Sender<ResultPage>, Receiver<ResultPage>),
    pub(super) controls: Option<FocusHandle>,
}

struct Conversation {
    scroll: ScrollHandle,
    page: Option<Page>,
    opened: Option<Message>,
    next_refresh: Instant,
    notice: Option<String>,
}

impl WorkspaceConversation {
    pub(super) fn unavailable() -> Self {
        Self {
            inbox: None,
            visible: false,
            drafts: HashMap::new(),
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
        Self::with_inbox(NativeInbox)
    }

    pub(super) fn supports(&self, selection: Option<&Selection>) -> bool {
        selection
            .zip(self.inbox.as_ref())
            .is_some_and(|(selection, inbox)| inbox.supports(selection))
    }

    pub(super) fn is_visible(&self, selection: Option<&Selection>) -> bool {
        self.visible && self.supports(selection)
    }

    fn ensure(&mut self, selection: &Selection) {
        self.drafts
            .entry(selection.clone())
            .or_insert_with(|| Conversation {
                scroll: ScrollHandle::new(),
                page: None,
                opened: None,
                next_refresh: Instant::now(),
                notice: None,
            });
    }

    fn request(&mut self, selection: &Selection, request: Request) {
        if self.pending {
            return;
        }
        let Some(inbox) = self
            .inbox
            .as_ref()
            .filter(|inbox| inbox.supports(selection))
        else {
            return;
        };
        let inbox = inbox.clone();
        self.pending = true;
        let selection = selection.clone();
        let reply = self.replies.0.clone();
        std::thread::spawn(move || {
            let result = request.execute(&*inbox, &selection);
            let _ = reply.send((selection, result));
        });
    }

    fn tick(&mut self, selection: Option<&Selection>) {
        if let Ok((target, result)) = self.replies.1.try_recv() {
            self.pending = false;
            if let Some(conversation) = self.drafts.get_mut(&target) {
                conversation.complete(result);
            }
        }
        let Some(selection) = selection.filter(|selection| self.is_visible(Some(selection))) else {
            return;
        };
        self.ensure(selection);
        if Instant::now() >= self.drafts[selection].next_refresh {
            self.request(selection, Request::Page);
        }
    }
}

impl Conversation {
    fn complete(&mut self, result: Result<inbox::Reply, String>) {
        self.next_refresh = Instant::now() + Duration::from_secs(4);
        match result {
            Ok(inbox::Reply::Page(page)) => {
                self.page = Some(page);
            }
            Ok(inbox::Reply::Opened(message)) => {
                if let Some(row) = self.page.as_mut().and_then(|page| {
                    page.messages
                        .iter_mut()
                        .find(|row| row.message_id == message.message_id)
                }) {
                    row.is_read = message.is_read;
                }
                self.opened = Some(message);
            }
            Err(error) => self.notice = Some(error),
        }
    }
}

impl LocalGui {
    pub(super) fn showing_conversation(&self) -> bool {
        self.conversation.is_visible(self.selection.as_ref())
    }

    pub(super) fn select_conversation(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selection) = self.selection.as_ref().cloned() else {
            return;
        };
        if !self.conversation.supports(Some(&selection)) {
            return;
        }
        if enabled {
            let unconfirmed = self.line_submission.interrupt();
            self.stop_input_transport();
            self.live_notice = unconfirmed
                .then_some("Input outcome unconfirmed · check the terminal before retrying");
        }
        self.conversation.visible = enabled;
        self.node_details_requested = false;
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        self.tick_conversation();
        cx.notify();
    }

    pub(super) fn tick_conversation(&mut self) {
        let selection = self
            .selection
            .as_ref()
            .filter(|selection| !self.showing_node_details() && self.selection_current(selection));
        self.conversation.tick(selection);
    }

    fn conversation_action(&mut self, request: Request, cx: &mut Context<Self>) {
        if let Some(selection) = self
            .selection
            .as_ref()
            .filter(|selection| self.showing_conversation() && self.selection_current(selection))
        {
            if let Some(state) = self.conversation.drafts.get_mut(selection) {
                state.notice = None;
            }
            self.conversation.request(selection, request);
            cx.notify();
        }
    }

    pub(super) fn conversation_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self
            .selection
            .as_ref()
            .and_then(|key| self.conversation.drafts.get(key));
        let busy = self.conversation.pending;
        let current = self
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
            .when(state.is_none(), |pane| pane.child("Loading conversation…"))
            .when_some(state, |pane, state| {
                pane.child(
                    action_button("conversation-refresh", "Refresh", false)
                        .disabled(busy || !current)
                        .on_click(
                            cx.listener(|gui, _, _, cx| gui.conversation_action(Request::Page, cx)),
                        ),
                )
                .child(conversation_messages(state, busy || !current, cx))
                .when_some(state.notice.as_ref(), |pane, notice| {
                    pane.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme().muted))
                            .child(notice.clone()),
                    )
                })
            })
    }
}

fn conversation_messages(
    state: &Conversation,
    disabled: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let content = div()
        .id("conversation-messages")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&state.scroll)
        .when_some(state.page.as_ref(), |list, page| {
            list.when(page.messages.is_empty(), |list| {
                list.child("No messages yet")
            })
            .children(page.messages.iter().map(|message| {
                let id = message.message_id.clone();
                let opened = state
                    .opened
                    .as_ref()
                    .filter(|opened| opened.message_id == id);
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(theme().divider))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().text_sm().truncate().child(message.subject.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme().muted))
                                            .truncate()
                                            .child(format!(
                                                "{} · {}{}",
                                                message.from.alias,
                                                message.created_at,
                                                if message.is_reply() { " · Reply" } else { "" }
                                            )),
                                    ),
                            )
                            .child(
                                action_button(
                                    format!("conversation-open-{id}"),
                                    if message.is_read { "Open" } else { "Unread" },
                                    !message.is_read,
                                )
                                .disabled(disabled)
                                .on_click(cx.listener(
                                    move |gui, _, _, cx| {
                                        gui.conversation_action(Request::Open(id.clone()), cx)
                                    },
                                )),
                            ),
                    )
                    .when_some(opened, |row, message| {
                        row.child(
                            div()
                                .min_w_0()
                                .text_sm()
                                .whitespace_normal()
                                .child(message.text.clone()),
                        )
                    })
            }))
        });
    crate::widgets::scroll_area(&state.scroll, ScrollbarMode::Scrolling, theme(), content)
}
