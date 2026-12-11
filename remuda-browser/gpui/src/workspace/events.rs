//! Subscribes the workspace independently of the selected session or document.

use super::{browser, catalog::CatalogState, session_tree, LocalGui};
use crate::theme::theme;
use gpui::{div, prelude::*, px, rgb, AnyElement, Context, Window};
use gpui_kit::assets::IconName;
use remuda_client::inbox::{ConversationSources, Inbox, InboxSource};
#[cfg(not(target_os = "android"))]
use remuda_core::protocol::Request;
use remuda_core::{
    protocol::Response,
    workspace::events::{AttentionReason, Event, Kind},
    workspace::inbox::InboxOp,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{mpsc, Arc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RETAINED: usize = 128;
const MIN_INTERVAL: Duration = Duration::from_secs(3);
const NATIVE_ALERT_MAX_AGE: u64 = 60;

#[derive(Clone)]
pub(super) enum Connection {
    #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
    Local,
    #[cfg(any(test, not(target_os = "android")))]
    Ssh(super::SshWorkspace),
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Paired(remuda::cluster::operator::pairing::PairedConnection),
}

impl Connection {
    fn poll(&self, source: Option<&str>, after: Option<&str>) -> Option<Vec<Event>> {
        #[cfg(not(target_os = "android"))]
        let request = match source {
            Some(peer) => Request::WorkspacePeerEvents {
                peer: peer.into(),
                after: after.map(str::to_owned),
            },
            None => Request::WorkspaceEvents {
                after: after.map(str::to_owned),
            },
        };
        let result = match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => remuda_client::local::request_with_timeout(
                remuda::distribution::BUILD_VERSION,
                &remuda_client::ipc::socket_path("default"),
                &request,
                Duration::from_millis(950),
            ),
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(ssh) => ssh.request(&request),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(connection) => connection.workspace_events(source, after),
        };
        match result.ok()? {
            Response::WorkspaceEvents(mut events) => {
                events.retain(|event| matches!(event.kind, Kind::SessionAttention { .. }));
                Some(events)
            }
            _ => None,
        }
    }

    fn sources(&self, catalog: &CatalogState) -> Vec<Option<String>> {
        match self {
            #[cfg(any(test, not(any(target_os = "ios", target_os = "android"))))]
            Self::Local => local_and_peers(catalog),
            #[cfg(any(test, not(target_os = "android")))]
            Self::Ssh(_) => local_and_peers(catalog),
            #[cfg(any(target_os = "ios", target_os = "android"))]
            Self::Paired(_) => catalog
                .primary_fingerprint
                .iter()
                .chain(catalog.peers.iter().filter(|peer| peer.admitted).map(|peer| &peer.fingerprint))
                .map(|id| Some(id.clone()))
                .collect(),
        }
    }
}

#[cfg(any(test, not(target_os = "android")))]
fn local_and_peers(catalog: &CatalogState) -> Vec<Option<String>> {
    std::iter::once(None).chain(
        catalog.peers.iter().filter(|peer| peer.admitted).map(|peer| Some(peer.fingerprint.clone())),
    ).collect()
}

#[derive(Clone)]
enum Destination {
    Session(Option<String>),
    Chat(InboxSource),
}

enum Update {
    Sessions(Option<String>, Vec<Event>),
    Chat(InboxSource, ReplyPage),
    Mailboxes(Vec<InboxSource>),
}

#[derive(serde::Deserialize)]
struct ReplyPage {
    events: Vec<ReplyEvent>,
    after_seq: u64,
}

#[derive(serde::Deserialize)]
struct ReplyEvent {
    message_id: String,
    thread_id: String,
    created_at: String,
    #[serde(default)]
    subject: String,
}

impl From<ReplyEvent> for Event {
    fn from(reply: ReplyEvent) -> Self {
        Self {
            id: reply.message_id,
            unix_seconds: chrono::DateTime::parse_from_rfc3339(&reply.created_at)
                .map_or(0, |time| time.timestamp().max(0) as u64),
            kind: Kind::ChatReply {
                thread_id: reply.thread_id,
                subject: reply.subject,
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Notifications {
    pub(super) open: bool,
    connection: Option<Connection>,
    inbox: Option<Arc<dyn Inbox>>,
    active: Option<mpsc::Receiver<Update>>,
    last_poll: Option<Instant>,
    cursors: HashMap<Option<String>, Option<String>>,
    mailboxes: Vec<InboxSource>,
    next_discovery: Option<Instant>,
    mail_cursors: HashMap<InboxSource, u64>,
    history: VecDeque<(Destination, Event)>,
    unread: usize,
}

impl Notifications {
    pub(super) fn connect(&mut self, connection: Connection) {
        self.connection = Some(connection);
    }

    pub(super) fn set_inbox(&mut self, inbox: Arc<dyn Inbox>) {
        self.inbox = Some(inbox);
    }

    pub(super) fn tick(
        &mut self,
        catalog: &CatalogState,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        let mut changed = false;
        while let Some(active) = &self.active {
            match active.try_recv() {
                Ok(Update::Sessions(node, events)) => {
                    let latest = events.last().map(|event| event.id.clone());
                    let live = if let Some(cursor) = latest {
                        self.cursors.insert(node.clone(), Some(cursor)).is_some()
                    } else {
                        self.cursors.entry(node.clone()).or_insert(None);
                        false
                    };
                    changed |= self.accept(Destination::Session(node), events, live, platform);
                }
                Ok(Update::Chat(source, page)) => {
                    let live = self
                        .mail_cursors
                        .insert(source.clone(), page.after_seq)
                        .is_some();
                    changed |= self.accept(
                        Destination::Chat(source),
                        page.events.into_iter().map(Event::from),
                        live,
                        platform,
                    );
                }
                Ok(Update::Mailboxes(mailboxes)) => self.mailboxes = mailboxes,
                Err(mpsc::TryRecvError::Empty) => return changed,
                Err(mpsc::TryRecvError::Disconnected) => self.active = None,
            }
        }
        self.poll(catalog);
        changed
    }

    fn accept(
        &mut self,
        source: Destination,
        events: impl IntoIterator<Item = Event>,
        live: bool,
        platform: crate::platform::WorkspacePlatform,
    ) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut changed = false;
        for event in events {
            if self.history.iter().any(|(_, seen)| seen.id == event.id) {
                continue;
            }
            if live && now.saturating_sub(event.unix_seconds) <= NATIVE_ALERT_MAX_AGE {
                platform.notify(&event);
            }
            self.history.push_back((source.clone(), event));
            if !self.open {
                self.unread = (self.unread + 1).min(RETAINED);
            }
            changed = true;
        }
        while self.history.len() > RETAINED {
            self.history.pop_front();
        }
        changed
    }

    fn poll(&mut self, catalog: &CatalogState) {
        let now = Instant::now();
        let Some(connection) = self.connection.clone().filter(|_| {
            self.last_poll
                .is_none_or(|last| now.duration_since(last) >= MIN_INTERVAL)
        }) else {
            return;
        };
        let sources = connection.sources(catalog);
        self.cursors.retain(|source, _| sources.contains(source));
        let requests: Vec<_> = sources
            .into_iter()
            .map(|source| {
                let after = self.cursors.get(&source).cloned().flatten();
                (source, after)
            })
            .collect();
        let inbox = self.inbox.clone();
        let discover = self.next_discovery.is_none_or(|at| now >= at).then(|| {
            self.next_discovery = Some(now + Duration::from_secs(30));
            catalog
                .peers
                .iter()
                .map(|peer| peer.fingerprint.clone())
                .collect::<Vec<_>>()
        });
        let mailboxes_from_previous_poll = self.mailboxes.clone();
        let mail_cursors = self.mail_cursors.clone();
        let (sender, receiver) = mpsc::channel();
        self.last_poll = Some(now);
        self.active = Some(receiver);
        std::thread::spawn(move || {
            for (source, after) in requests {
                if let Some(page) = connection.poll(source.as_deref(), after.as_deref()) {
                    if sender.send(Update::Sessions(source, page)).is_err() {
                        return;
                    }
                }
            }
            let Some(inbox) = inbox else { return };
            let mailboxes = discover.and_then(|peers| {
                ConversationSources::discover_mailboxes(inbox.as_ref(), &peers)
                    .ok()
                    .map(|sources| sources.map_or_else(Vec::new, |sources| sources.all))
            });
            if let Some(sources) = &mailboxes {
                if sender.send(Update::Mailboxes(sources.clone())).is_err() {
                    return;
                }
            }
            for source in mailboxes.unwrap_or(mailboxes_from_previous_poll) {
                let operation = InboxOp::ReplyEvents {
                    after_seq: mail_cursors.get(&source).copied(),
                };
                if let Ok(Response::Value(json)) =
                    inbox.request_at(source.destination(), operation, None)
                {
                    if let Ok(page) = serde_json::from_str(&json) {
                        if sender.send(Update::Chat(source, page)).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
}

impl LocalGui {
    pub(super) fn notification_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.notifications.connection.as_ref()?;
        let count = self.notifications.unread;
        Some(
            div()
                .flex()
                .items_center()
                .child(
                    browser::icon_button(
                        "workspace-notifications",
                        IconName::Bell,
                        "Notifications",
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.notifications.open = !this.notifications.open;
                        if this.notifications.open {
                            this.notifications.unread = 0;
                            this.platform.enable_notifications();
                        }
                        cx.notify();
                    })),
                )
                .when(count > 0, |button| {
                    button.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme().subtle))
                            .child(count.to_string()),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn notification_center(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.notifications.open {
            return None;
        }
        let mut events: Vec<_> = self.notifications.history.iter().collect();
        events.sort_by_key(|(_, event)| std::cmp::Reverse(event.unix_seconds));
        let events = events
            .into_iter()
            .map(|(source, event)| {
                let detail = match (source, &event.kind) {
                    (Destination::Session(node), Kind::SessionAttention { session, .. }) => {
                        format!(
                            "{} / {}",
                            self.notification_node(node.as_deref()),
                            session_tree::display_label(session)
                        )
                    }
                    (Destination::Chat(source), Kind::ChatReply { subject, .. }) => {
                        let node = self.notification_node(Some(source.destination()));
                        if subject.is_empty() {
                            node
                        } else {
                            format!("{node} / {}", session_tree::display_label(subject))
                        }
                    }
                    _ => String::new(),
                };
                let source = source.clone();
                let kind = event.kind.clone();
                div()
                    .id(gpui::SharedString::from(format!(
                        "workspace-event-{}",
                        event.id
                    )))
                    .debug_selector({
                        let id = event.id.clone();
                        move || format!("workspace-event-{id}").into()
                    })
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(theme().selected)))
                    .child(div().text_sm().child(title(&kind)))
                    .child(div().text_xs().text_color(rgb(theme().muted)).child(detail))
                    .on_click(
                        cx.listener(move |this, _, window, cx| match (&source, &kind) {
                            (
                                Destination::Session(node),
                                Kind::SessionAttention {
                                    session,
                                    instance_id,
                                    ..
                                },
                            ) => {
                                this.open_session_alert(
                                    node.as_ref(),
                                    session,
                                    instance_id,
                                    window,
                                    cx,
                                );
                            }
                            (Destination::Chat(source), Kind::ChatReply { thread_id, .. }) => {
                                this.notifications.open = false;
                                this.drive_selected = false;
                                this.select_threads(window, cx);
                                this.open_thread_from_overview(
                                    thread_id.clone(),
                                    Some(source.clone()),
                                    window,
                                    cx,
                                );
                            }
                            _ => {}
                        }),
                    )
            })
            .collect::<Vec<_>>();
        Some(
            div()
                .id("workspace-notification-center")
                .debug_selector(|| "workspace-notification-center".into())
                .absolute()
                .top(px(44.))
                .right_2()
                .w(px((width - 16.).clamp(0., 345.)))
                .max_h(px(420.))
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .bg(rgb(theme().surface))
                .border_1()
                .border_color(rgb(theme().border))
                .rounded_md()
                .occlude()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .px_2()
                        .child("Notifications")
                        .child(
                            browser::icon_button(
                                "workspace-notifications-close",
                                IconName::Close,
                                "Close notifications",
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notifications.open = false;
                                cx.notify();
                            })),
                        ),
                )
                .child(
                    div()
                        .id("workspace-notification-list")
                        .min_h_0()
                        .overflow_y_scroll()
                        .when(events.is_empty(), |list| {
                            list.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .text_sm()
                                    .text_color(rgb(theme().muted))
                                    .child("No notifications"),
                            )
                        })
                        .children(events),
                )
                .into_any_element(),
        )
    }
}

pub(crate) fn title(kind: &Kind) -> &'static str {
    match kind {
        Kind::SessionAttention {
            reason: AttentionReason::Permission,
            ..
        } => "Approval needed",
        Kind::SessionAttention {
            reason: AttentionReason::Question,
            ..
        } => "Response needed",
        Kind::ChatReply { .. } => "New chat reply",
    }
}

impl LocalGui {
    fn notification_node(&self, node: Option<&str>) -> String {
        let primary = self.catalog_state.primary_fingerprint.as_deref();
        let Some(node) = node.filter(|node| Some(*node) != primary) else {
            return self.primary_node_label();
        };
        self.catalog_state
            .peers
            .iter()
            .find(|peer| peer.fingerprint == node)
            .map_or_else(
                || session_tree::display_label(node),
                |peer| session_tree::display_label(&peer.label),
            )
    }

    fn open_session_alert(
        &mut self,
        node: Option<&String>,
        session: &str,
        instance: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let peer =
            node.filter(|node| Some(*node) != self.catalog_state.primary_fingerprint.as_ref());
        let super::SelectedSession::Current(row) =
            self.catalog_state
                .observed_session(peer.map(String::as_str), session, instance)
        else {
            self.workspace_notice = Some("That session is unavailable".into());
            return cx.notify();
        };
        let item = match peer {
            Some(peer) => self
                .catalog_state
                .remote_sessions
                .get(peer)
                .and_then(|sessions| sessions.rows.get(row)),
            None => self.catalog_state.sessions.get(row),
        };
        let Some(item) = item.cloned() else { return };
        self.notifications.open = false;
        self.drive_selected = false;
        self.select_session(peer.cloned(), item);
        self.select_conversation(false, window, cx);
        if let Some(docs) = &self.documents {
            docs.update(cx, |docs, cx| docs.select_terminal(cx));
        }
        self.close_sidebar_overlay(window, cx);
        cx.notify();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::workspace::session::Session;

    #[gpui::test]
    fn attention_center_opens_the_exact_session_once(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut workspace = LocalGui::new();
            workspace.catalog_state.sessions.replace(vec![Session {
                name: "needs-review".into(),
                instance_id: Some("instance".into()),
                alive: true,
                unavailable: false,
                mouse_tracking: false,
                decoration: None,
                leader: None,
                remote_leader: None,
            }]);
            let event = Event {
                id: "fixture".into(),
                unix_seconds: 1,
                kind: Kind::SessionAttention {
                    session: "needs-review".into(),
                    instance_id: "instance".into(),
                    reason: AttentionReason::Permission,
                },
            };
            for _ in 0..2 {
                workspace.notifications.accept(
                    Destination::Session(None),
                    [event.clone()],
                    false,
                    workspace.platform,
                );
            }
            workspace.notifications.open = true;
            workspace
        });
        assert_eq!(
            view.read_with(cx, |gui, _| gui.notifications.history.len()),
            1
        );
        assert!(cx.debug_bounds("workspace-notification-center").is_some());
        let item = cx.debug_bounds("workspace-event-fixture").unwrap();
        cx.simulate_click(item.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("workspace-notification-center").is_none());
        assert_eq!(
            view.read_with(cx, |gui, _| gui
                .selection
                .as_ref()
                .unwrap()
                .instance
                .clone()),
            "instance"
        );
    }
}
