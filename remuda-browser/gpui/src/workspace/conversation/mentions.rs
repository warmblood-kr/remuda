//! Inline recipient selection for an authenticated group reply.

use super::{action_button, theme, InboxSource, LocalGui, Message, ReplyTo, Request, Selection};
use gpui::{
    div, prelude::*, px, rgb, App, Context, Entity, EntityInputHandler, Focusable, KeyDownEvent,
    ScrollHandle, Window,
};
use gpui_kit::base::input::{InlineToken, InputContent, TextareaState};
use remuda_core::workspace::inbox::{GroupRecipient, InboxOp, RecipientRole};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
};

#[derive(PartialEq, Eq)]
struct Query {
    range: Range<usize>,
    needle: String,
}

fn fragment_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':')
}

fn query(text: &str, caret: usize) -> Option<Query> {
    let before = text.get(..caret)?;
    let at = before.rfind('@')?;
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|ch| !ch.is_whitespace() && !matches!(ch, '(' | '[' | '{'))
        || !before[at + 1..].chars().all(fragment_char)
    {
        return None;
    }
    Some(Query {
        range: at..caret,
        needle: before[at + 1..].to_lowercase(),
    })
}

#[derive(Default)]
pub(super) struct Draft {
    targets: HashMap<String, ReplyTo>,
    dismissed: RefCell<Option<Query>>,
    active: usize,
    scroll: ScrollHandle,
}

impl Draft {
    pub(super) fn replies<'a, 'editor>(
        &'a self,
        editor: &'editor TextareaState,
    ) -> impl Iterator<Item = &'a ReplyTo> + use<'a, 'editor> {
        editor
            .tokens()
            .iter()
            .filter_map(move |span| self.targets.get(span.token().id().as_ref()))
    }

    pub(super) fn multiple_reply(
        &self,
        editor: &TextareaState,
        text: &str,
    ) -> Result<Option<(Request, InboxSource)>, &'static str> {
        let replies: Vec<_> = self.replies(editor).collect();
        let [first, _, ..] = replies.as_slice() else {
            return Ok(None);
        };
        let first = *first;
        const WRONG_SCOPE: &str =
            "The selected recipients no longer share this thread. Draft kept.";
        let source = first.parent.source.as_ref().ok_or(WRONG_SCOPE)?;
        let mut seen = HashSet::new();
        let mut recipients = Vec::with_capacity(replies.len());
        for reply in replies {
            if reply.parent.message_id != first.parent.message_id
                || reply.parent.source.as_ref() != Some(source)
            {
                return Err(WRONG_SCOPE);
            }
            let target = reply.selected_recipient.as_ref().ok_or(WRONG_SCOPE)?;
            if seen.insert(target) {
                recipients.push(GroupRecipient {
                    session: target.name.clone(),
                    instance_id: target.instance.clone(),
                    node: target.peer.clone(),
                    role: RecipientRole::To,
                });
            }
        }
        Ok((recipients.len() > 1).then(|| {
            (
                Request::Group(InboxOp::ReplyMany {
                    message_id: first.parent.message_id.clone(),
                    recipients,
                    text: text.to_owned(),
                }),
                source.clone(),
            )
        }))
    }

    pub(super) fn clear(&mut self, editor: &Entity<TextareaState>, cx: &mut App) {
        self.targets.clear();
        self.dismissed.take();
        self.active = 0;
        editor.update(cx, |editor, cx| {
            if !editor.tokens().is_empty() {
                // Explicit scope changes leave the visible body available for editing.
                let _ = editor.set_tokens(InputContent::new(editor.value()), cx);
            }
        });
    }
}

struct Candidate {
    label: String,
    mention: String,
    target: Selection,
}

struct Picker<'a> {
    parent: &'a Message,
    query: Query,
    candidates: Vec<Candidate>,
    active: usize,
}

impl LocalGui {
    pub(super) fn dismiss_pasted_mention(&self, cx: &mut Context<Self>) {
        let Some(state) = self.conversation_state() else {
            return;
        };
        let editor = state.editor.read(cx);
        let selection = editor.selected_range();
        let pasted = query(editor.value().as_ref(), selection.start);
        state.mentions.dismissed.replace(pasted);
        cx.notify();
    }

    fn mention_picker(&self, cx: &App) -> Option<Picker<'_>> {
        let state = self.conversation_state()?;
        let editor = state.editor.read(cx);
        let selection = editor.selected_range();
        if state.group.is_some()
            || state.unconfirmed
            || self.conversation.mail_pending
            || !selection.is_empty()
        {
            return None;
        }
        let parent = self.verified_group_root()?;
        let query = query(editor.value().as_ref(), selection.start);
        if query.is_some() && *state.mentions.dismissed.borrow() == query {
            return None;
        }
        state.mentions.dismissed.take();
        let query = query?;
        let selected: HashSet<_> = state
            .mentions
            .replies(editor)
            .filter_map(|reply| reply.selected_recipient.as_ref())
            .collect();
        let candidates: Vec<_> = self
            .group_reply_targets(state, parent)
            .into_iter()
            .filter(|(_, target)| !selected.contains(target))
            .filter_map(|(label, target)| {
                let node = target
                    .peer
                    .as_deref()
                    .or(self.catalog_state.primary_fingerprint.as_deref());
                let mention = match node.filter(|node| Some(*node) != parent.storage_node()) {
                    Some(node) => {
                        let label = self
                            .catalog_state
                            .peers
                            .iter()
                            .find(|peer| peer.fingerprint == node)
                            .map_or(node, |peer| peer.label.as_str());
                        format!("@{}:{label}", target.name)
                    }
                    None => format!("@{}", target.name),
                };
                (mention.to_lowercase().contains(&query.needle)
                    || label.to_lowercase().contains(&query.needle))
                .then_some(Candidate {
                    label,
                    mention,
                    target,
                })
            })
            .collect();
        let active = state
            .mentions
            .active
            .min(candidates.len().saturating_sub(1));
        Some(Picker {
            parent,
            query,
            candidates,
            active,
        })
    }

    pub(super) fn mention_menu(
        &self,
        disabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let state = self.conversation_state()?;
        if disabled || !state.editor.read(cx).focus_handle(cx).is_focused(window) {
            return None;
        }
        let picker = self.mention_picker(cx)?;
        let active = picker.active;
        let empty = picker.candidates.is_empty();
        Some(
            div()
                .id("mention-menu")
                .debug_selector(|| "mention-menu".into())
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(150.))
                .overflow_y_scroll()
                .track_scroll(&state.mentions.scroll)
                .rounded_md()
                .border_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().panel))
                .p_1()
                .when(empty, |menu| menu.child("No matching participants"))
                .children(
                    picker
                        .candidates
                        .into_iter()
                        .enumerate()
                        .map(|(index, candidate)| {
                            action_button(
                                format!("mention-recipient-{index}"),
                                candidate.label,
                                index == active,
                            )
                            .focusable(false)
                            .on_click(cx.listener(
                                move |gui, _, window, cx| {
                                    gui.accept_mention(Some(&candidate.target), window, cx);
                                },
                            ))
                        }),
                ),
        )
    }

    pub(super) fn mention_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified() || !matches!(key, "up" | "down" | "escape") {
            return;
        }
        let Some(picker) = self.mention_picker(cx) else {
            return;
        };
        let Picker {
            query,
            active,
            candidates,
            ..
        } = picker;
        let state = self
            .conversation_state_mut()
            .expect("a mention picker has a draft");
        if state.editor.update(cx, |editor, cx| {
            editor.marked_text_range(window, cx).is_some()
        }) {
            return;
        }
        let last = candidates.len().saturating_sub(1);
        match key {
            "escape" => {
                state.mentions.dismissed.replace(Some(query));
            }
            "up" => state.mentions.active = active.saturating_sub(1),
            "down" => state.mentions.active = (active + 1).min(last),
            _ => unreachable!(),
        }
        if key != "escape" {
            state.mentions.scroll.scroll_to_item(state.mentions.active);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// True when a visible query handled Enter, including a query with no match.
    pub(super) fn accept_mention(
        &mut self,
        clicked: Option<&Selection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(picker) = self.mention_picker(cx) else {
            return false;
        };
        let Picker {
            parent,
            query,
            active,
            candidates,
        } = picker;
        let candidate = match clicked {
            Some(target) => candidates
                .into_iter()
                .find(|candidate| &candidate.target == target),
            None => candidates.into_iter().nth(active),
        };
        let parent = parent.clone();
        let state = self
            .conversation_state_mut()
            .expect("a mention picker has a draft");
        let Some(candidate) = candidate else {
            state.mentions.dismissed.replace(Some(query));
            cx.notify();
            return true;
        };
        let target = candidate.target;
        let id = format!("remuda-mention:{target:?}");
        let token = InlineToken::new(id.clone(), candidate.mention);
        let inserted = state.editor.update(cx, |editor, cx| {
            let next = editor.value()[query.range.end..].chars().next();
            let append_space = next.is_none_or(char::is_alphanumeric);
            if editor
                .replace_range_with_token(query.range, token, window, cx)
                .is_err()
            {
                return false;
            }
            if append_space {
                editor.replace_text_in_range(None, " ", window, cx);
            }
            editor.focus(window, cx);
            true
        });
        if inserted {
            state.mentions.targets.insert(
                id,
                ReplyTo {
                    parent,
                    selected_recipient: Some(target),
                },
            );
            state.mentions.dismissed.take();
            state.mentions.active = 0;
            state.reply_to = None;
            state.notice = None;
            self.platform.request_keyboard(window);
            cx.notify();
        }
        true
    }
}
