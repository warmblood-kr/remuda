//! Current thread participants, observed from the authenticated inbox.

use super::{action_button, inbox, theme, Conversation, InboxOp, LocalGui, Request};
use gpui::{div, prelude::*, px, rgb, Context};
use inbox::{InboxSource, ThreadRoster};

#[derive(Default)]
pub(super) struct Participants {
    pub(super) visible: bool,
    pub(super) refresh: bool,
    roster: Option<ThreadRoster>,
    problem: Option<String>,
}

impl Participants {
    pub(super) fn accept(&mut self, roster: ThreadRoster) {
        if self
            .roster
            .as_ref()
            .is_none_or(|seen| roster.revision >= seen.revision)
        {
            self.roster = Some(roster);
            self.problem = None;
        }
    }

    pub(super) fn fail(&mut self, error: inbox::Failure) {
        let reason = error.message.lines().next().unwrap_or_default();
        let unsupported = reason == "runtime error: Butler managed threads are unavailable"
            || reason == "Butler managed threads are unavailable"
            || reason.contains("unknown variant `thread_roster`");
        self.problem = Some(if unsupported {
            "Update Remuda and Butler to manage participants.".to_owned()
        } else {
            reason.to_owned()
        });
    }
}

pub(super) fn anchor(state: &Conversation) -> Option<(&str, &InboxSource)> {
    state.timeline.thread_id.as_ref()?;
    let parent = state.timeline.group_reply_parent.as_ref()?;
    let source = parent.source.as_ref().or(state.timeline.source.as_ref())?;
    Some((&parent.message_id, source))
}

pub(super) fn refresh_request(state: &mut Conversation) -> Option<inbox::ScopedRequest> {
    if !state.roster.visible || !state.roster.refresh || state.unconfirmed {
        return None;
    }
    let (message_id, source) = anchor(state)?;
    let request = Request::Group(InboxOp::ThreadRoster {
        message_id: message_id.to_owned(),
    })
    .scoped(source.clone(), None)
    .ok()?;
    state.roster.refresh = false;
    Some(request)
}

impl LocalGui {
    pub(super) fn open_participants(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self
            .conversation_state_mut()
            .filter(|state| anchor(state).is_some())
        {
            state.roster.visible = true;
            state.roster.refresh = true;
            cx.notify();
        }
    }
}

pub(super) fn panel(
    state: &Conversation,
    disabled: bool,
    node_label: impl Fn(&str) -> String,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let participants = &state.roster;
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .p_2()
        .bg(rgb(theme().panel))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().text_sm().child("Participants"))
                .child(
                    action_button("thread-participants-refresh", "Refresh", false)
                        .disabled(disabled)
                        .on_click(cx.listener(|gui, _, _, cx| gui.open_participants(cx))),
                )
                .child(
                    action_button("thread-participants-close", "Close", false).on_click(
                        cx.listener(|gui, _, _, cx| {
                            if let Some(state) = gui.conversation_state_mut() {
                                state.roster.visible = false;
                                cx.notify();
                            }
                        }),
                    ),
                ),
        )
        .when_some(participants.problem.as_ref(), |panel, problem| {
            panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .child(problem.clone()),
            )
        })
        .when(
            participants.roster.is_none() && participants.problem.is_none(),
            |panel| panel.child(div().text_xs().child("Loading participants…")),
        )
        .when_some(participants.roster.as_ref(), |panel, roster| {
            panel.child(
                div()
                    .id("thread-participant-list")
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .children(roster.members.iter().map(|member| {
                        let mut label = member.node.as_ref().map_or_else(
                            || member.session.clone(),
                            |node| format!("{} · {}", member.session, node_label(node)),
                        );
                        if member.pending {
                            label.push_str(" · Joining…");
                        }
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().truncate().text_sm().child(label))
                    })),
            )
        })
}
