//! Addressing and actions for composed group mail in the workspace.

use super::{action_button, inbox, theme, Conversation, LocalGui, Message, Request, Selection};
use gpui::{div, prelude::*, px, rgb, App, Context, Entity, SharedString, Window};
use gpui_kit::{
    assets::IconName,
    base::{input::InputState, Button, Popover},
};
use remuda_core::workspace::inbox::InboxOp;

use inbox::{GroupRecipient, RecipientRole};

pub(super) enum Kind {
    New,
    ReplyAll(String, Option<inbox::InboxSource>),
    Forward(String, Option<inbox::InboxSource>),
}

pub(super) struct Composition {
    kind: Kind,
    subject: Option<Entity<InputState>>,
    recipients: Vec<GroupRecipient>,
}

impl Composition {
    pub(super) fn allows_empty_body(&self) -> bool {
        matches!(self.kind, Kind::Forward(..))
    }

    pub(super) fn has_targets(&self) -> bool {
        matches!(self.kind, Kind::ReplyAll(..))
            || self
                .recipients
                .iter()
                .any(|entry| entry.role == RecipientRole::To)
    }

    pub(super) fn button_label(&self) -> &'static str {
        match self.kind {
            Kind::New => "Send group",
            Kind::ReplyAll(..) => "Reply all",
            Kind::Forward(..) => "Forward",
        }
    }

    pub(super) fn source(&self) -> Option<&inbox::InboxSource> {
        match &self.kind {
            Kind::New => None,
            Kind::ReplyAll(_, source) | Kind::Forward(_, source) => source.as_ref(),
        }
    }

    pub(super) fn request(&self, text: &str, cx: &App) -> Option<Request> {
        if !self.has_targets() {
            return None;
        }
        let body = (!text.trim().is_empty()).then(|| text.to_owned());
        Some(Request::Group(match &self.kind {
            Kind::New => InboxOp::SendMany {
                recipients: self.recipients.clone(),
                subject: self.subject.as_ref().and_then(|field| {
                    let value = field.read(cx).value();
                    (!value.trim().is_empty()).then(|| value.trim().to_owned())
                }),
                text: body?,
            },
            Kind::ReplyAll(message_id, _) => InboxOp::ReplyAll {
                message_id: message_id.clone(),
                text: body?,
            },
            Kind::Forward(message_id, _) => InboxOp::Forward {
                message_id: message_id.clone(),
                recipients: self.recipients.clone(),
                text: body,
            },
        }))
    }

    fn role(&self, recipient: &GroupRecipient) -> Option<RecipientRole> {
        self.recipients
            .iter()
            .find(|entry| same_address(entry, recipient))
            .map(|entry| entry.role)
    }

    fn toggle(&mut self, recipient: GroupRecipient) {
        let existing = self
            .recipients
            .iter()
            .position(|entry| same_address(entry, &recipient));
        match existing {
            Some(at) if self.recipients[at].role == recipient.role => {
                self.recipients.remove(at);
            }
            Some(at) => self.recipients[at].role = recipient.role,
            None if self.recipients.len() < 64 => self.recipients.push(recipient),
            None => {}
        }
    }
}

fn same_address(left: &GroupRecipient, right: &GroupRecipient) -> bool {
    left.node == right.node
        && left.session == right.session
        && left.instance_id == right.instance_id
}

impl LocalGui {
    pub(super) fn start_group(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self
            .conversation_state_mut()
            .filter(|state| !state.unconfirmed)
        else {
            return;
        };
        let subject = matches!(kind, Kind::New)
            .then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Subject")));
        state.reply_to = None;
        state.notice = None;
        state.group = Some(Composition {
            kind,
            subject,
            recipients: Vec::new(),
        });
        cx.notify();
    }

    pub(super) fn choose_reply_all(
        &mut self,
        message_id: String,
        source: Option<inbox::InboxSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.conversation_state().filter(|state| !state.unconfirmed) else {
            return;
        };
        let source = source.or_else(|| state.timeline.source.clone());
        let editor = state.editor.clone();
        self.start_group(Kind::ReplyAll(message_id, source), window, cx);
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        self.platform.request_keyboard(window);
    }

    pub(super) fn group_reply_controls(
        &self,
        state: &Conversation,
        parent: &Message,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled = disabled || state.unconfirmed;
        let addressed = state.reply_to.as_ref();
        let selected = addressed
            .and_then(|reply| reply.selected_recipient.as_ref())
            .cloned();
        let parent = parent.clone();
        let mut targets = Vec::new();
        for sender in std::iter::once(&parent.from)
            .chain(parent.recipients.iter().map(|recipient| &recipient.address))
        {
            let Some(target) = self.message_recipient(state, &parent, sender) else {
                continue;
            };
            if targets.iter().any(|(_, previous)| previous == &target) {
                continue;
            }
            let name = match target.peer.as_deref() {
                Some(peer) => {
                    let label = self
                        .catalog_state
                        .peers
                        .iter()
                        .find(|node| node.fingerprint == peer)
                        .map_or(peer, |node| node.label.as_str());
                    format!("{} · {label}", sender.alias)
                }
                None => sender.alias.clone(),
            };
            targets.push((name, target));
        }
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                action_button("group-reply-all", "Reply all", addressed.is_none())
                    .disabled(disabled)
                    .on_click(cx.listener(|gui, _, _, cx| {
                        if let Some(state) = gui.conversation_state_mut() {
                            state.reply_to = None;
                            state.notice = None;
                            cx.notify();
                        }
                    })),
            )
            .when(!targets.is_empty(), |row| {
                let label = selected.as_ref().map_or_else(
                    || "Reply to…".to_owned(),
                    |target| format!("Reply to {}", target.name),
                );
                row.child(
                    Popover::new("group-reply-recipient-picker")
                        .anchor(gpui::Anchor::BottomLeft)
                        .trigger(
                            action_button("group-reply-to", label, addressed.is_some())
                                .disabled(disabled),
                        )
                        .content(move |_, _, popover_cx| {
                            div()
                                .id("group-reply-recipient-list")
                                .flex()
                                .flex_col()
                                .gap_1()
                                .max_h(px(200.))
                                .overflow_y_scroll()
                                .p_1()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(theme().border))
                                .bg(rgb(theme().panel))
                                .children(targets.iter().enumerate().map(
                                    |(index, (name, target))| {
                                        let button = action_button(
                                            format!("group-reply-recipient-{index}"),
                                            name.clone(),
                                            selected.as_ref() == Some(target),
                                        );
                                        let view = view.clone();
                                        let parent = parent.clone();
                                        let target = target.clone();
                                        button.on_click(popover_cx.listener(
                                            move |popover, _, window, cx| {
                                                popover.dismiss(window, cx);
                                                let _ = view.update(cx, |gui, cx| {
                                                    gui.choose_reply_recipient(
                                                        &parent,
                                                        Some(target.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ))
                                    },
                                ))
                        }),
                )
            })
    }

    fn group_candidates(&self) -> Vec<(String, GroupRecipient)> {
        let Some(inbox) = self.conversation.inbox.as_ref() else {
            return Vec::new();
        };
        let local = self
            .catalog_state
            .sessions
            .rows()
            .iter()
            .map(|row| (None, row));
        let peers = self
            .catalog_state
            .remote_sessions
            .iter()
            .flat_map(|(node, snapshot)| {
                snapshot
                    .rows
                    .rows()
                    .iter()
                    .map(move |row| (Some(node), row))
            });
        let mut candidates = local
            .chain(peers)
            .filter_map(|(tree_peer, row)| {
                let selection: Selection = self.catalog_state.bind_selection(
                    tree_peer.cloned(),
                    row.name.clone(),
                    row.instance_id.clone()?,
                )?;
                if !self.selection_current(&selection) || !inbox.supports(&selection) {
                    return None;
                }
                let node = inbox.remote_node(&selection).map(str::to_owned);
                let node_label = self
                    .catalog_state
                    .peers
                    .iter()
                    .find(|peer| Some(&peer.fingerprint) == tree_peer)
                    .map(|peer| peer.label.as_str());
                let label = node_label
                    .map_or_else(|| row.name.clone(), |name| format!("{name} / {}", row.name));
                Some((
                    label,
                    GroupRecipient {
                        session: selection.name,
                        instance_id: selection.instance,
                        node,
                        role: RecipientRole::To,
                    },
                ))
            })
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| left.0.cmp(&right.0));
        candidates
    }

    pub(super) fn group_fields(
        &self,
        composition: &Composition,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(composition.button_label())
                    .child(
                        action_button("conversation-cancel-group", "Cancel", false)
                            .disabled(disabled)
                            .on_click(cx.listener(|gui, _, _, cx| {
                                if let Some(state) = gui.conversation_state_mut() {
                                    state.group = None;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when_some(composition.subject.as_ref(), |pane, subject| {
                pane.child(
                    div()
                        .id("conversation-subject")
                        .on_click(cx.listener(|gui, _, window, _| {
                            gui.platform.request_keyboard(window);
                        }))
                        .child(crate::widgets::editing::text_field(
                            subject,
                            self.platform.mobile,
                        )),
                )
            })
            .when(!matches!(composition.kind, Kind::ReplyAll(..)), |pane| {
                pane.child(
                    div()
                        .id("conversation-recipients")
                        .max_h(px(132.))
                        .overflow_y_scroll()
                        .children(self.group_candidates().into_iter().enumerate().map(
                            |(index, (label, target))| {
                                let current = composition.role(&target);
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .pb_1()
                                    .child(
                                        div().flex_1().min_w_0().truncate().text_sm().child(label),
                                    )
                                    .children(
                                        [(RecipientRole::To, "To"), (RecipientRole::Cc, "CC")]
                                            .into_iter()
                                            .map(|(role, label)| {
                                                let recipient = GroupRecipient {
                                                    role,
                                                    ..target.clone()
                                                };
                                                action_button(
                                                    format!("group-recipient-{index}-{label}"),
                                                    label,
                                                    current == Some(role),
                                                )
                                                .disabled(disabled)
                                                .on_click(cx.listener(move |gui, _, _, cx| {
                                                    if let Some(group) = gui
                                                        .conversation_state_mut()
                                                        .and_then(|state| state.group.as_mut())
                                                    {
                                                        group.toggle(recipient.clone());
                                                        cx.notify();
                                                    }
                                                }))
                                            }),
                                    )
                            },
                        )),
                )
            })
    }
}

enum MessageAction {
    Reply,
    ReplyAll,
    Forward,
}

impl MessageAction {
    fn button(self, id: impl Into<SharedString>, touch: bool) -> Button {
        let (icon, label) = match self {
            Self::Reply => (IconName::Reply, "Reply"),
            Self::ReplyAll => (IconName::ReplyAll, "Reply all"),
            Self::Forward => (IconName::Forward, "Forward"),
        };
        super::message_action_button(id, icon, label, touch)
    }
}

pub(super) fn message_actions(
    message: &Message,
    reply_control_id: Option<SharedString>,
    disabled: bool,
    delivery_unconfirmed: bool,
    touch: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let reply = message.clone();
    let reply_all_id = message.message_id.clone();
    let reply_all_source = message.source.clone();
    let forward = message.message_id.clone();
    let forward_source = message.source.clone();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .when_some(message.forward_of.as_ref(), |actions, original| {
            actions.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .child(format!("Forwarded from {original}")),
            )
        })
        .when(!message.recipients.is_empty(), |actions| {
            actions.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(theme().muted))
                    .children(message.recipients.iter().map(|recipient| {
                        let role = match recipient.role {
                            RecipientRole::To => "To",
                            RecipientRole::Cc => "CC",
                        };
                        let read = match recipient.is_read {
                            Some(true) => " · read",
                            Some(false) => " · unread",
                            None => "",
                        };
                        let delivery = match recipient.delivery.as_deref() {
                            Some("queued") => " · queued",
                            Some("accepted") => " · delivered",
                            Some("rejected") => " · rejected",
                            _ => "",
                        };
                        let address = &recipient.address;
                        let address = address
                            .host
                            .as_deref()
                            .filter(|host| *host != "local")
                            .map_or_else(
                                || address.alias.clone(),
                                |host| format!("{host}/{}", address.alias),
                            );
                        div().child(format!("{role} {address}{delivery}{read}"))
                    })),
            )
        })
        .when(message.receipt_of.is_none(), |actions| {
            actions.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when_some(
                        reply_control_id.filter(|_| message.can_reply()),
                        |row, id| {
                            row.child(
                                MessageAction::Reply
                                    .button(id, touch)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.choose_reply(&reply, window, cx);
                                    })),
                            )
                        },
                    )
                    .child(
                        MessageAction::Forward
                            .button("conversation-forward", touch)
                            .disabled(disabled || delivery_unconfirmed)
                            .on_click(cx.listener(move |gui, _, window, cx| {
                                gui.start_group(
                                    Kind::Forward(forward.clone(), forward_source.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .when(can_reply_all(message), |row| {
                        row.child(
                            MessageAction::ReplyAll
                                .button("conversation-reply-all", touch)
                                .disabled(disabled || delivery_unconfirmed)
                                .on_click(cx.listener(move |gui, _, window, cx| {
                                    gui.choose_reply_all(
                                        reply_all_id.clone(),
                                        reply_all_source.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    }),
            )
        })
}

pub(super) fn can_reply_all(message: &Message) -> bool {
    message.receipt_of.is_none() && !message.recipients.is_empty()
}
