//! The conversation view of the current workspace selection.

pub(super) use remuda::workspace::inbox;
mod attachments;
mod group;
mod history;
mod message_body;
mod presentation;
#[cfg(test)]
mod tests;

use super::{
    session_tree::{action_button, action_control},
    LocalGui, Selection,
};
use crate::theme::theme;
use gpui::{
    div, prelude::*, px, rgb, App, Context, Entity, EntityInputHandler, FocusHandle, KeyBinding,
    MouseButton, NavigationDirection, Pixels, ScrollEvent, ScrollHandle, ScrollSource,
    SharedString, TouchPhase, Window,
};
use gpui_kit::{
    assets::IconName,
    base::{
        input::{Enter, TextareaState},
        Button, Popover, ScrollbarMode,
    },
};
use inbox::{
    ConversationSources, Inbox, InboxSource, Message, NativeInbox, Page, Request, ScopedRequest,
};
use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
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
    mail_pending: bool,
    history_pending: bool,
    replies: (Sender<ResultPage>, Receiver<ResultPage>),
    pub(super) controls: Option<FocusHandle>,
}

struct ResultPage {
    selection: Option<Selection>,
    thread: Option<String>,
    source: Option<InboxSource>,
    result: ConversationReply,
    started_at: Instant,
}

struct ComposerKeymap;
impl gpui::Global for ComposerKeymap {}

#[derive(Clone)]
enum ConversationRequest {
    Mail(Request),
    NewThread(Request, InboxSource),
    ScopedMail(ScopedRequest),
    History(history::Read),
}

enum ConversationReply {
    Mail(
        Request,
        Option<ScopedRequest>,
        Result<inbox::Reply, inbox::Failure>,
    ),
    History(history::Read, Result<history::Batch, inbox::Failure>, bool),
    Sources(history::Sources, Option<history::Batch>),
}

struct ReadFailure {
    message: String,
    retry: ConversationRequest,
}

struct Conversation {
    editor: Entity<TextareaState>,
    timeline: Timeline,
    behind_thread: Option<Timeline>,
    reply_to: Option<Message>,
    group: Option<group::Composition>,
    notice: Option<String>,
    unconfirmed: bool,
    pending_write: Option<ScopedRequest>,
    attachments: Vec<attachments::Attachment>,
    attachment_pending: bool,
}

struct SentMessage {
    id: String,
    acknowledged_at: Instant,
}

struct Timeline {
    thread_id: Option<String>,
    source: Option<InboxSource>,
    sources: Option<history::Sources>,
    checked_routes: bool,
    route_unavailable: bool,
    scroll: ScrollHandle,
    page: Option<Page>,
    history: history::Cursor,
    anchor_extent: Rc<Cell<Option<Pixels>>>,
    next_older: Instant,
    opened: Option<Message>,
    read_failure: Option<ReadFailure>,
    latest_pull: Option<Pixels>,
    reveal_sent: Option<SentMessage>,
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
            mail_pending: false,
            history_pending: false,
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

    fn dispatch(&mut self, selection: Option<&Selection>, request: ConversationRequest) {
        let pending = match &request {
            ConversationRequest::History(_) => &mut self.history_pending,
            _ => &mut self.mail_pending,
        };
        if *pending {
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
        *pending = true;
        let timeline = match selection {
            Some(selection) => self.drafts.get(selection),
            None => self.archive.as_ref(),
        }
        .map(|conversation| &conversation.timeline);
        let thread = timeline.and_then(|timeline| timeline.thread_id.clone());
        let source = timeline.and_then(|timeline| timeline.source.clone());
        let sources = timeline.and_then(|timeline| timeline.sources.clone());
        let discover =
            thread.is_none() && timeline.is_some_and(|timeline| !timeline.checked_routes);
        let selection = selection.cloned();
        let reply = self.replies.0.clone();
        let started_at = Instant::now();
        std::thread::spawn(move || {
            let result = match request {
                ConversationRequest::Mail(request) => {
                    let result = match &selection {
                        Some(selection) => request.execute(&*inbox, selection),
                        None => request.execute_archive(&*inbox),
                    };
                    ConversationReply::Mail(request, None, result)
                }
                ConversationRequest::NewThread(request, observed) => {
                    let prepared = selection
                        .as_ref()
                        .ok_or_else(|| inbox::Failure {
                            message: "Choose a session to send a message.".into(),
                            uncertain: false,
                        })
                        .and_then(|selection| {
                            request
                                .clone()
                                .prepare_new_thread(&*inbox, selection, &observed)
                        });
                    match prepared {
                        Ok(scoped) => {
                            let result = scoped.execute(&*inbox);
                            ConversationReply::Mail(request, Some(scoped), result)
                        }
                        Err(error) => ConversationReply::Mail(request, None, Err(error)),
                    }
                }
                ConversationRequest::ScopedMail(request) => {
                    let result = request.execute(&*inbox);
                    ConversationReply::Mail(request.request().clone(), Some(request), result)
                }
                ConversationRequest::History(request) => {
                    let sources = match selection.as_ref().filter(|_| discover) {
                        Some(selection) => {
                            match ConversationSources::discover(&*inbox, selection) {
                                Ok(sources) => Ok(sources.map(history::Sources::new)),
                                Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                                    Ok(None)
                                }
                                Err(error) => Err(error),
                            }
                        }
                        None => Ok(sources),
                    };
                    match (sources, selection.as_ref()) {
                        (Err(error), _) => ConversationReply::History(
                            request,
                            Err(inbox::Failure {
                                message: error.to_string(),
                                uncertain: false,
                            }),
                            true,
                        ),
                        (Ok(Some(mut sources)), Some(selection)) => {
                            let batch = sources.fetch(request, &*inbox, Some(selection));
                            ConversationReply::Sources(sources, batch)
                        }
                        _ => ConversationReply::History(
                            request,
                            match source.as_ref() {
                                Some(source) => request.execute_at(
                                    &*inbox,
                                    selection.as_ref(),
                                    thread.as_deref(),
                                    Some(source),
                                ),
                                None => {
                                    request.execute(&*inbox, selection.as_ref(), thread.as_deref())
                                }
                            },
                            false,
                        ),
                    }
                }
            };
            let _ = reply.send(ResultPage {
                selection,
                thread,
                source,
                result,
                started_at,
            });
        });
    }

    fn tick(
        &mut self,
        selection: Option<&Selection>,
        visible: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let mut changed = false;
        while let Ok(response) = self.replies.1.try_recv() {
            let selected = response
                .selection
                .as_ref()
                .map_or(self.archive_visible, |target| {
                    !self.archive_visible && Some(target) == selection
                });
            match &response.result {
                ConversationReply::Mail(..) => {
                    self.mail_pending = false;
                    changed |= visible;
                }
                ConversationReply::History(..) | ConversationReply::Sources(..) => {
                    self.history_pending = false;
                }
            }
            let state = match &response.selection {
                Some(selection) => self.drafts.get_mut(selection),
                None => self.archive.as_mut(),
            };
            if let Some(conversation) = state {
                changed |= conversation.complete(response, window, cx) && visible && selected;
            }
        }
        if self.archive_visible && visible {
            changed |= self.archive.is_none();
            let state = self
                .archive
                .get_or_insert_with(|| Conversation::new(window, cx));
            if let Some(request) = state.timeline.poll() {
                self.dispatch(None, ConversationRequest::History(request));
            }
            return changed;
        }
        let Some(selection) = selection.filter(|_| visible) else {
            return changed;
        };
        changed |= !self.drafts.contains_key(selection);
        self.ensure(selection, window, cx);
        let state = &self.drafts[selection];
        if let Some(request) = state.timeline.poll() {
            self.dispatch(Some(selection), ConversationRequest::History(request));
        }
        changed
    }
}

impl Conversation {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        crate::widgets::init_kit(cx);
        if !cx.has_global::<ComposerKeymap>() {
            cx.bind_keys([KeyBinding::new(
                "ctrl-enter",
                Enter {
                    secondary: true,
                    shift: false,
                },
                Some("ConversationComposer > Input"),
            )]);
            cx.set_global(ComposerKeymap);
        }
        Self {
            editor: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 2)
                    .placeholder("Write a message")
                    .submit_on_enter(false)
            }),
            timeline: Timeline::new(None),
            behind_thread: None,
            reply_to: None,
            group: None,
            notice: None,
            unconfirmed: false,
            pending_write: None,
            attachments: Vec::new(),
            attachment_pending: false,
        }
    }

    fn show_thread(&mut self, thread_id: String, source: Option<InboxSource>) -> bool {
        if self.timeline.is_thread(&thread_id, source.as_ref()) {
            return false;
        }
        let mut timeline = Timeline::new(Some(thread_id));
        timeline.source = source;
        let previous = std::mem::replace(&mut self.timeline, timeline);
        if self.behind_thread.is_none() {
            self.behind_thread = Some(previous);
        }
        true
    }

    fn complete(&mut self, response: ResultPage, window: &mut Window, cx: &mut App) -> bool {
        let same_timeline = self.timeline.thread_id == response.thread
            && self.timeline.source.as_ref().map(InboxSource::destination)
                == response.source.as_ref().map(InboxSource::destination);
        let (request, scoped, result) = match response.result {
            ConversationReply::Mail(request, scoped, result) => {
                if !same_timeline && !request.is_write() {
                    return false;
                }
                (request, scoped, result)
            }
            ConversationReply::History(request, result, route_unavailable) => {
                if !same_timeline {
                    return false;
                }
                let route_changed = self.timeline.route_unavailable != route_unavailable;
                let route_recovered = self.timeline.route_unavailable && !route_unavailable;
                self.timeline.checked_routes = !route_unavailable;
                self.timeline.route_unavailable = route_unavailable;
                return match result {
                    Ok(batch) => {
                        let recovered = self.timeline.read_failure.as_ref().is_some_and(|failure| {
                            matches!(failure.retry, ConversationRequest::History(retry) if retry == request || route_recovered)
                        });
                        if recovered {
                            self.timeline.read_failure = None;
                        }
                        self.timeline.accept_history(batch, response.started_at)
                            || recovered
                            || route_changed
                    }
                    Err(error) => {
                        self.timeline.next_refresh = Instant::now() + Duration::from_secs(4);
                        self.timeline.next_older = self.timeline.next_refresh;
                        let changed = self
                            .timeline
                            .read_failure
                            .as_ref()
                            .is_none_or(|failure| failure.message != error.message);
                        self.timeline.read_failure = Some(ReadFailure {
                            message: error.message,
                            retry: ConversationRequest::History(request),
                        });
                        changed || route_changed
                    }
                };
            }
            ConversationReply::Sources(sources, batch) => {
                if !same_timeline {
                    return false;
                }
                let mut changed = !self.timeline.checked_routes || self.timeline.route_unavailable;
                self.timeline.checked_routes = true;
                self.timeline.route_unavailable = false;
                let failure = sources.failure_status();
                self.timeline.sources = Some(sources);
                if let Some(batch) = batch {
                    changed |= self.timeline.accept_history(batch, response.started_at);
                } else {
                    self.timeline.next_refresh = Instant::now() + Duration::from_secs(4);
                    self.timeline.next_older = self.timeline.next_refresh;
                }
                if self
                    .timeline
                    .read_failure
                    .as_ref()
                    .is_none_or(|failure| matches!(failure.retry, ConversationRequest::History(_)))
                {
                    changed |= self
                        .timeline
                        .read_failure
                        .as_ref()
                        .map(|error| &error.message)
                        != failure.as_ref();
                    self.timeline.read_failure = failure.map(|message| ReadFailure {
                        message,
                        retry: ConversationRequest::History(history::Read::recent()),
                    });
                }
                return changed;
            }
        };
        match result {
            Ok(inbox::Reply::Page(_)) => return false,
            Ok(inbox::Reply::Opened(message)) => {
                if self.timeline.read_failure.as_ref().is_some_and(|failure| {
                    matches!(
                        &failure.retry,
                        ConversationRequest::Mail(_) | ConversationRequest::ScopedMail(_)
                    )
                }) {
                    self.timeline.read_failure = None;
                }
                if let Some(row) = self.timeline.page.as_mut().and_then(|page| {
                    page.messages
                        .iter_mut()
                        .find(|row| row.same_message(&message))
                }) {
                    row.is_read = message.is_read;
                }
                self.timeline.opened = Some(*message);
            }
            Ok(inbox::Reply::Sent { message_id, queued }) => {
                self.pending_write = None;
                self.unconfirmed = false;
                if let Some(text) = request.sent_text() {
                    self.editor.update(cx, |editor, cx| {
                        if attachments::message_text(editor.value().as_ref(), &self.attachments)
                            == text
                            && editor.marked_text_range(window, cx).is_none()
                        {
                            editor.set_value("", window, cx);
                            self.attachments.clear();
                        }
                    });
                }
                self.reply_to = None;
                self.group = None;
                self.notice = Some(if queued {
                    "Message queued for delivery".into()
                } else {
                    "Saved to inbox".into()
                });
                let now = Instant::now();
                self.timeline.reveal_sent = Some(SentMessage {
                    id: message_id,
                    acknowledged_at: now,
                });
                self.timeline.next_refresh = now;
            }
            Err(error) if request.is_write() => {
                if !self.unconfirmed {
                    self.notice = Some(error.message);
                }
                self.unconfirmed |= error.uncertain;
                if error.uncertain {
                    self.pending_write = scoped;
                }
            }
            Err(error) => {
                self.timeline.read_failure = Some(ReadFailure {
                    message: error.message,
                    retry: scoped.map_or(
                        ConversationRequest::Mail(request),
                        ConversationRequest::ScopedMail,
                    ),
                });
            }
        }
        true
    }
}

impl Timeline {
    fn new(thread_id: Option<String>) -> Self {
        Self {
            thread_id,
            source: None,
            sources: None,
            checked_routes: false,
            route_unavailable: false,
            scroll: ScrollHandle::new(),
            page: None,
            history: history::Cursor::Unloaded,
            anchor_extent: Rc::new(Cell::new(None)),
            next_older: Instant::now(),
            opened: None,
            read_failure: None,
            latest_pull: None,
            reveal_sent: None,
            next_refresh: Instant::now(),
        }
    }

    fn poll(&self) -> Option<history::Read> {
        let now = Instant::now();
        let has_older = self
            .sources
            .as_ref()
            .map_or_else(|| self.history.has_older(), history::Sources::has_older);
        let near_top = has_older
            && self.scroll.bounds().size.height > px(0.)
            && self.scroll.offset().y > -px(24.)
            && now >= self.next_older;
        // Locate a just-sent message before fetching older history.
        if near_top && self.reveal_sent.is_none() {
            return Some(self.read_history(true));
        }
        (now >= self.next_refresh).then(|| self.read_history(false))
    }

    fn is_thread(&self, id: &str, source: Option<&InboxSource>) -> bool {
        self.thread_id.as_deref() == Some(id)
            && self.source.as_ref().map(InboxSource::destination)
                == source.map(InboxSource::destination)
    }

    fn read_history(&self, near_top: bool) -> history::Read {
        self.sources.as_ref().map_or_else(
            || self.history.read(near_top),
            |sources| sources.read(near_top),
        )
    }

    fn pull_for_latest(&mut self, event: &ScrollEvent, line_height: Pixels) -> bool {
        if event.source != ScrollSource::Touch {
            return false;
        }
        let upward = -event.delta.pixel_delta(line_height).y;
        match event.touch_phase {
            TouchPhase::Started => {
                let distance_to_end =
                    (self.scroll.max_offset().y + self.scroll.offset().y).max(px(0.));
                self.latest_pull = (self.page.is_some()
                    && self.scroll.bounds().contains(&event.position)
                    && distance_to_end <= px(24.)
                    && upward >= px(0.))
                .then_some(upward - distance_to_end);
                false
            }
            TouchPhase::Moved => {
                if let Some(distance) = &mut self.latest_pull {
                    *distance += upward;
                }
                false
            }
            TouchPhase::Ended => self
                .latest_pull
                .take()
                .is_some_and(|distance| distance + upward >= px(56.)),
            TouchPhase::Cancelled => {
                self.latest_pull = None;
                false
            }
        }
    }

    fn accept_history(&mut self, batch: history::Batch, started_at: Instant) -> bool {
        let changed = self.accept(batch);
        // History requested before acknowledgment may not contain the sent message.
        if self
            .reveal_sent
            .as_ref()
            .is_some_and(|sent| sent.acknowledged_at > started_at)
        {
            self.next_refresh = Instant::now();
        }
        changed
    }

    fn accept(&mut self, mut batch: history::Batch) -> bool {
        use history::Direction;
        let now = Instant::now();
        self.next_older = now + Duration::from_millis(120);
        let follow = self.scroll.max_offset().y + self.scroll.offset().y < px(24.);
        let more_newer = if self.sources.is_some() {
            batch.more_newer()
        } else {
            self.history.accept(&mut batch)
        };
        self.next_refresh = if more_newer {
            now
        } else {
            now + Duration::from_secs(4)
        };
        let mut changed = self.page.is_none();
        let page = self.page.get_or_insert_with(|| Page {
            messages: Vec::new(),
            topics: Vec::new(),
            next_after_seq: None,
            previous_before_seq: None,
            newest_seq: None,
        });
        if self.sources.is_some() {
            // A provisional read before discovery can only identify the
            // default mailbox. Replace those rows with scoped results.
            let prior_len = (page.messages.len(), page.topics.len());
            page.messages.retain(|message| message.source.is_some());
            page.topics.retain(|topic| topic.source.is_some());
            changed |= prior_len != (page.messages.len(), page.topics.len());
        }
        for topic in batch.topics {
            if let Some(current) = page.topics.iter_mut().find(|current| {
                current.thread_id == topic.thread_id && current.source == topic.source
            }) {
                changed |= *current != topic;
                *current = topic;
            } else {
                page.topics.push(topic);
                changed = true;
            }
        }
        let mut known: HashMap<_, _> = page
            .messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                (
                    (
                        message.storage_node().map(str::to_owned),
                        message.message_id.clone(),
                    ),
                    index,
                )
            })
            .collect();
        let mut added_messages = Vec::new();
        for message in batch.messages {
            let key = (
                message.storage_node().map(str::to_owned),
                message.message_id.clone(),
            );
            if let Some(&index) = known.get(&key) {
                if let Some(previous) = page.messages.get_mut(index) {
                    changed |= *previous != message;
                    *previous = message;
                }
            } else {
                known.insert(key, page.messages.len() + added_messages.len());
                added_messages.push(message);
            }
        }
        let added = !added_messages.is_empty();
        match batch.direction {
            Direction::Older if added => {
                self.anchor_extent.set(Some(self.scroll.max_offset().y));
                page.messages.splice(..0, added_messages);
            }
            _ => page.messages.extend(added_messages),
        }
        if self.sources.is_some() {
            page.messages.sort_by(|left, right| {
                (
                    left.created_at.as_str(),
                    left.storage_node(),
                    left.message_id.as_str(),
                )
                    .cmp(&(
                        right.created_at.as_str(),
                        right.storage_node(),
                        right.message_id.as_str(),
                    ))
            });
        }
        let sent_visible = self.reveal_sent.as_ref().is_some_and(|sent| {
            page.messages
                .iter()
                .any(|message| message.message_id == sent.id)
        });
        if sent_visible {
            self.reveal_sent = None;
        }
        if sent_visible
            || matches!(batch.direction, Direction::Recent)
            || (added && follow && matches!(batch.direction, Direction::Newer))
        {
            self.scroll.scroll_to_bottom();
        }
        changed || added || sent_visible
    }

    fn keep_scroll_position(
        &self,
        content: impl IntoElement,
        cx: &Context<LocalGui>,
    ) -> impl IntoElement {
        let extent = self.anchor_extent.clone();
        let scroll = self.scroll.clone();
        let viewport_height = scroll.bounds().size.height;
        let followed_end = scroll.max_offset().y + scroll.offset().y < px(24.);
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .relative()
            .child(content)
            .child(
                gpui::canvas(
                    |bounds, _, _| bounds,
                    move |_, bounds, window, _| {
                        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                            if phase.capture()
                                && event.source == ScrollSource::Touch
                                && bounds.contains(&event.position)
                            {
                                let _ = view.update(cx, |gui, cx| {
                                    gui.conversation_pull(event, window, cx);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .on_children_prepainted(move |_, window, _| {
                if let Some(previous) = extent.take() {
                    let delta = (scroll.max_offset().y - previous).max(px(0.));
                    let mut offset = scroll.offset();
                    offset.y -= delta;
                    let scroll = scroll.clone();
                    window.on_next_frame(move |window, _| {
                        scroll.set_offset(offset);
                        window.refresh();
                    });
                } else if followed_end
                    && viewport_height > px(0.)
                    && scroll.bounds().size.height != viewport_height
                {
                    let scroll = scroll.clone();
                    window.on_next_frame(move |window, _| {
                        scroll.scroll_to_bottom();
                        window.refresh();
                    });
                }
            })
    }
}

impl LocalGui {
    fn open_conversation_thread(
        &mut self,
        thread_id: String,
        source: Option<InboxSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .conversation_state_mut()
            .is_some_and(|state| state.show_thread(thread_id, source))
        {
            self.tick_conversation(window, cx);
            cx.notify();
        }
    }

    pub(super) fn close_conversation_thread(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self.conversation_state_mut() else {
            return false;
        };
        let Some(mut timeline) = state.behind_thread.take() else {
            return false;
        };
        timeline.next_refresh = Instant::now();
        state.timeline = timeline;
        state.reply_to = None;
        window.dismiss_virtual_keyboard();
        cx.notify();
        true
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

    pub(super) fn tick_conversation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selection = self
            .selection
            .as_ref()
            .filter(|selection| !self.showing_node_details() && self.selection_current(selection));
        let visible = self.showing_conversation(window);
        self.conversation.tick(selection, visible, window, cx)
    }

    fn conversation_action_at(
        &mut self,
        request: Request,
        source: Option<InboxSource>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if request.is_write() {
            if let Some(state) = self
                .conversation_state_mut()
                .filter(|state| !state.unconfirmed)
            {
                state.notice = None;
            }
        }
        let request = match source {
            Some(source) if request.starts_thread() => {
                ConversationRequest::NewThread(request, source)
            }
            Some(source) => {
                let selection = self
                    .selection
                    .as_ref()
                    .filter(|_| !self.conversation.archive_visible);
                match request.scoped(source, selection) {
                    Ok(request) => ConversationRequest::ScopedMail(request),
                    Err(error) => {
                        if let Some(state) = self.conversation_state_mut() {
                            state.notice = Some(error.message);
                            cx.notify();
                        }
                        return;
                    }
                }
            }
            None => ConversationRequest::Mail(request),
        };
        self.dispatch_conversation(request, window, cx);
    }

    fn dispatch_conversation(
        &mut self,
        request: ConversationRequest,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.conversation.archive_visible {
            self.conversation.dispatch(None, request);
        } else if let Some(selection) = self.selection.as_ref().filter(|selection| {
            self.showing_conversation(window) && self.selection_current(selection)
        }) {
            self.conversation.dispatch(Some(selection), request);
        }
        cx.notify();
    }

    fn refresh_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.conversation_state_mut() {
            let timeline = &mut state.timeline;
            let request = if timeline.source.is_some() || timeline.sources.is_some() {
                history::Read::recent()
            } else {
                timeline.checked_routes = false;
                timeline.read_history(false)
            };
            self.dispatch_conversation(ConversationRequest::History(request), window, cx);
        }
    }

    fn retry_conversation_read(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(request) = self
            .conversation_state_mut()
            .and_then(|state| state.timeline.read_failure.as_ref())
            .map(|failure| failure.retry.clone())
        {
            self.dispatch_conversation(request, window, cx);
        }
    }

    fn conversation_pull(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::sidebar::SidebarPlacement;

        if !self.platform.mobile {
            return;
        }
        let placement =
            SidebarPlacement::for_width(f32::from(self.platform.viewport(window).size.width));
        let obscured = (placement != SidebarPlacement::Docked
            && self.sidebar.visible(placement, true))
            || gpui_kit::base::GlobalState::is_in_deferred_context(cx);
        let refresh = self.conversation_state_mut().is_some_and(|state| {
            if obscured {
                state.timeline.latest_pull = None;
                false
            } else {
                state.timeline.pull_for_latest(event, window.line_height())
            }
        });
        if refresh {
            self.refresh_conversation(window, cx);
        }
    }

    fn send_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.conversation_state_mut() else {
            return;
        };
        let text =
            attachments::message_text(state.editor.read(cx).value().as_ref(), &state.attachments);
        if state.unconfirmed
            || state.attachment_pending
            || text.len() > 64 * 1024
            || state.editor.update(cx, |editor, cx| {
                editor.marked_text_range(window, cx).is_some()
            })
        {
            return;
        }
        let (request, source) = if let Some(composition) = &state.group {
            (
                composition.request(&text, cx),
                composition.source().cloned(),
            )
        } else if !text.trim().is_empty() {
            let reply_to = state
                .reply_to
                .as_ref()
                .map(|message| message.message_id.clone())
                .or_else(|| state.timeline.thread_id.clone());
            let source = if reply_to.is_some() {
                state
                    .reply_to
                    .as_ref()
                    .and_then(|message| message.source.clone())
                    .or_else(|| state.timeline.source.clone())
            } else {
                if state.timeline.route_unavailable || !state.timeline.checked_routes {
                    state.notice = Some("Inbox routing unavailable. Draft kept.".into());
                    cx.notify();
                    return;
                }
                match state
                    .timeline
                    .sources
                    .as_ref()
                    .and_then(|sources| sources.preferred().or_else(|| sources.legacy()))
                {
                    Some((source, true)) => Some(source.clone()),
                    Some((_, false)) => {
                        state.notice = Some("Session inbox unavailable. Draft kept.".into());
                        cx.notify();
                        return;
                    }
                    None => None,
                }
            };
            (
                Some(Request::Send {
                    text,
                    subject: None,
                    reply_to,
                }),
                source,
            )
        } else {
            (None, None)
        };
        if let Some(request) = request {
            self.conversation_action_at(request, source, window, cx);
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
        let busy = self.conversation.mail_pending;
        let loading_history = self.conversation.history_pending;
        let current = archive
            || self
                .selection
                .as_ref()
                .is_some_and(|selection| self.selection_current(selection));
        div()
            .id("conversation-pane")
            .debug_selector(|| "conversation-pane".into())
            .on_mouse_up(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|gui, _, window, cx| {
                    if gui.close_conversation_thread(window, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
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
                let main = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap_2()
                    .child(conversation_toolbar(state, busy || !current, cx))
                    .when(state.timeline.page.is_none() && loading_history, |pane| {
                        pane.child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme().muted))
                                .child("Loading conversation…"),
                        )
                    })
                    .when(in_thread, |pane| {
                        pane.child(presentation::thread_messages(
                            state,
                            exact_session,
                            busy || !current,
                            self.documents.as_ref().map(gpui::Entity::downgrade),
                            !archive,
                            self.platform.mobile,
                            cx,
                        ))
                    })
                    .when(
                        !in_thread && state.timeline.opened.is_none() && !archive,
                        |pane| {
                            pane.child(presentation::topic_list(
                                state,
                                busy || !current,
                                self.documents.as_ref().map(gpui::Entity::downgrade),
                                cx,
                            ))
                        },
                    )
                    .when(
                        !in_thread && (state.timeline.opened.is_some() || archive),
                        |pane| {
                            pane.child(conversation_messages(
                                state,
                                busy || !current,
                                self.documents.as_ref().map(gpui::Entity::downgrade),
                                !archive,
                                self.platform.mobile,
                                cx,
                            ))
                        },
                    )
                    .when_some(state.timeline.read_failure.as_ref(), |pane, failure| {
                        pane.child(
                            div()
                                .id("conversation-read-failure")
                                .debug_selector(|| "conversation-read-failure".into())
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(theme().muted))
                                        .child(failure.message.clone()),
                                )
                                .child(
                                    action_button("conversation-retry-read", "Retry", false)
                                        .disabled(busy || !current)
                                        .on_click(cx.listener(|gui, _, window, cx| {
                                            gui.retry_conversation_read(window, cx);
                                        })),
                                ),
                        )
                    })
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
                    .when_some(state.pending_write.as_ref(), |pane, pending| {
                        let pending = pending.clone();
                        pane.child(
                            action_button(
                                "conversation-retry-send",
                                "Retry original message",
                                false,
                            )
                            .disabled(busy || !current)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.dispatch_conversation(
                                        ConversationRequest::ScopedMail(pending.clone()),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                    })
                    .when(state.unconfirmed && state.pending_write.is_none(), |pane| {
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
                        pane.child(self.conversation_composer(state, title, busy || !current, cx))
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
                            layout.children(presentation::context_panel(
                                state,
                                busy || !current,
                                cx,
                            ))
                        }),
                )
            })
    }

    fn conversation_composer(
        &self,
        state: &Conversation,
        title: &str,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let group = state.group.as_ref();
        let may_send = state
            .editor
            .read(cx)
            .text()
            .chars()
            .any(|c| !c.is_whitespace())
            || !state.attachments.is_empty()
            || group.is_some_and(group::Composition::allows_empty_body);
        let send = if let Some(group) = group {
            action_button("conversation-send", group.button_label(), true)
        } else {
            let label = if state.timeline.thread_id.is_some() || state.reply_to.is_some() {
                "Send reply"
            } else {
                "Send"
            };
            crate::document::browser::icon_button(
                "conversation-send",
                gpui_kit::assets::IconName::ArrowUp,
                label,
            )
            .w(px(40.))
            .rounded_md()
        };
        let send = send
            .h(px(36.))
            .flex()
            .items_center()
            .justify_center()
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
            .disabled(
                !may_send
                    || disabled
                    || state.unconfirmed
                    || state.attachment_pending
                    || group.is_some_and(|group| !group.has_targets()),
            )
            .on_click(cx.listener(|this, _, window, cx| this.send_conversation(window, cx)));

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .min_w_0()
            .w_full()
            .max_w(px(746.))
            .mx_auto()
            .pt_2()
            .border_t_1()
            .border_color(rgb(theme().border))
            .when(group.is_some(), |composer| {
                composer.child(
                    div()
                        .id("conversation-composer-recipient")
                        .debug_selector(|| "conversation-composer-recipient".into())
                        .text_xs()
                        .truncate()
                        .text_color(rgb(theme().muted))
                        .child(format!("To · {title}")),
                )
            })
            .when(!state.attachments.is_empty(), |composer| {
                composer.child(self.conversation_attachments(state, cx))
            })
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .min_w_0()
                    .when(self.conversation.can_attach_files(), |row| {
                        row.child(self.conversation_attachment_button(
                            disabled || state.attachment_pending || state.unconfirmed,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .id("conversation-draft")
                            .key_context("ConversationComposer")
                            .debug_selector(|| "conversation-draft".into())
                            .flex_1()
                            .min_w_0()
                            .min_h(px(36.))
                            .bg(rgb(theme().input))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(theme().border))
                            .on_click(cx.listener(|gui, _, window, _| {
                                gui.platform.request_keyboard(window);
                            }))
                            .capture_action(cx.listener(move |gui, enter: &Enter, window, cx| {
                                if enter.secondary {
                                    if !disabled {
                                        gui.send_conversation(window, cx);
                                    }
                                    cx.stop_propagation();
                                }
                            }))
                            .capture_action(cx.listener(
                                |gui, _: &gpui_kit::base::input::Paste, window, cx| {
                                    if gui.paste_conversation_image(window, cx) {
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .child(crate::widgets::editing::text_area(
                                &state.editor,
                                self.platform.mobile,
                            )),
                    )
                    .child(send),
            )
    }
}

fn message_action_button(
    id: impl Into<SharedString>,
    icon: IconName,
    label: &'static str,
    touch: bool,
) -> Button {
    action_control(id, false)
        .bg(rgb(theme().bg))
        .text_color(rgb(theme().link))
        .when(touch, |button| button.size(px(40.)))
        .accessibility_label(label)
        .tooltip(move |_, cx| cx.new(|_| crate::widgets::FullName(label.into())).into())
        .child(icon)
}

fn conversation_toolbar(
    state: &Conversation,
    disabled: bool,
    cx: &mut Context<LocalGui>,
) -> impl IntoElement {
    let add_recipients = state.group.is_none() && state.timeline.thread_id.is_none();
    let can_add_recipients = add_recipients && !disabled && !state.unconfirmed;
    let view = cx.weak_entity();
    div()
        .flex()
        .gap_2()
        .justify_between()
        .when(state.behind_thread.is_some(), |toolbar| {
            toolbar.child(
                action_button("conversation-back-from-thread", "‹ All topics", false)
                    .bg(rgb(theme().bg))
                    .text_color(rgb(theme().link))
                    .disabled(disabled)
                    .on_click(cx.listener(|gui, _, window, cx| {
                        gui.close_conversation_thread(window, cx);
                    })),
            )
        })
        .child(
            Popover::new("conversation-actions")
                .anchor(gpui::Anchor::TopRight)
                .ml_auto()
                .trigger(
                    action_button("conversation-more", "", false)
                        .accessibility_label("More conversation actions")
                        .child(gpui_kit::assets::IconName::Ellipsis),
                )
                .content(move |_, _, popover_cx| {
                    let refresh_view = view.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(theme().border))
                        .bg(rgb(theme().panel))
                        .child(
                            action_button("conversation-refresh", "Refresh", false)
                                .disabled(disabled)
                                .on_click(popover_cx.listener(move |popover, _, window, cx| {
                                    popover.dismiss(window, cx);
                                    let _ = refresh_view.update(cx, |gui, cx| {
                                        gui.refresh_conversation(window, cx);
                                    });
                                })),
                        )
                        .when(add_recipients, |menu| {
                            menu.child(
                                action_button(
                                    "conversation-group-message",
                                    "Add recipients…",
                                    false,
                                )
                                .disabled(!can_add_recipients)
                                .on_click(popover_cx.listener(move |popover, _, window, cx| {
                                    popover.dismiss(window, cx);
                                    let _ = view.update(cx, |gui, cx| {
                                        gui.start_group(group::Kind::New, window, cx);
                                    });
                                })),
                            )
                        })
                }),
        )
}

fn conversation_messages(
    state: &Conversation,
    disabled: bool,
    reader: Option<gpui::WeakEntity<crate::document::browser::Browser>>,
    can_reply: bool,
    touch: bool,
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
                let source = message.source.clone();
                let opened = timeline
                    .opened
                    .as_ref()
                    .filter(|opened| opened.same_message(message));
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
                                        gui.conversation_action_at(
                                            Request::Open(id.clone()),
                                            source.clone(),
                                            window,
                                            cx,
                                        )
                                    })),
                            ),
                    )
                    .when_some(opened, |row, message| {
                        let thread = message.thread_id.clone();
                        let source = message.source.clone();
                        row.when(timeline.thread_id.is_none(), |row| {
                            row.child(
                                action_button("conversation-show-thread", "Open thread", false)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |gui, _, window, cx| {
                                        gui.open_conversation_thread(
                                            thread.clone(),
                                            source.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(group::message_actions(
                            message,
                            can_reply.then_some("conversation-reply".into()),
                            disabled,
                            state.unconfirmed,
                            touch,
                            cx,
                        ))
                        .child(message_body::MessageBody {
                            key: format!(
                                "opened-{}-{}",
                                message.storage_node().unwrap_or_default(),
                                message.message_id
                            ),
                            text: message.text.clone(),
                            reader: reader.clone(),
                        })
                    })
            }))
        });
    timeline.keep_scroll_position(
        crate::widgets::scroll_area(&timeline.scroll, ScrollbarMode::Scrolling, theme(), content),
        cx,
    )
}
