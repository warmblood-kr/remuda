//! Bounded workspace event history. Readers each carry their own cursor.

use crate::script::image::{CallerContext, CallerKind};
use remuda_core::{
    protocol::Response,
    workspace::events::{AttentionReason, AttentionUpdate, Event, Kind, Page, MAX_REVIEW_ID_BYTES},
    Registry,
};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const RETAINED: usize = 128;
const PAGE_SIZE: usize = 24;
const MAX_ACTIVE: usize = 128;

#[derive(Clone, Default)]
pub(crate) struct Feed(Arc<Mutex<History>>);

struct History {
    start: Option<String>,
    events: VecDeque<RecordedEvent>,
    pending: HashMap<(String, String, AttentionReason), Event>,
}

struct RecordedEvent {
    event: Event,
    review_id: Option<String>,
}

impl History {
    fn record(&mut self, event: Event, review_id: Option<String>) {
        self.events.push_back(RecordedEvent { event, review_id });
        if self.events.len() > RETAINED {
            self.events.pop_front();
        }
    }
}

impl Default for History {
    fn default() -> Self {
        Self {
            start: event_id().ok(),
            events: VecDeque::new(),
            pending: HashMap::new(),
        }
    }
}

fn new_event(kind: Kind) -> mlua::Result<Event> {
    Ok(Event {
        id: event_id()?,
        unix_seconds: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        kind,
    })
}

fn event_id() -> mlua::Result<String> {
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).map_err(|error| mlua::Error::runtime(error.to_string()))?;
    Ok(id.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl Feed {
    pub(crate) fn report(
        &self,
        registry: &Registry,
        caller: &CallerContext,
        update: AttentionUpdate,
    ) -> mlua::Result<bool> {
        let (CallerKind::Session, Some(session), Some(instance)) = (
            &caller.kind,
            caller.session.as_deref(),
            caller.instance_id.as_deref(),
        ) else {
            return Err(mlua::Error::runtime("session caller required"));
        };
        registry
            .validate_live_instance(session, instance)
            .map_err(|_| mlua::Error::runtime("session instance is unavailable"))?;
        let recorded = match update {
            AttentionUpdate::Waiting(reason) => self.attention(session, instance, reason),
            AttentionUpdate::Clear => {
                self.clear_attention(session, instance);
                Ok(true)
            }
            AttentionUpdate::AutoReviewDenied { review_id } => {
                return self.review_denied(session, instance, review_id);
            }
            AttentionUpdate::Resolved(reason) => Ok(self
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
                .remove(&(session.to_owned(), instance.to_owned(), reason))
                .is_some()),
        }?;
        // Exit may have raced the first check and its callback. An event
        // observed after the exit check must never remain pending.
        if recorded && registry.validate_live_instance(session, instance).is_err() {
            self.clear_attention(session, instance);
            return Ok(false);
        }
        Ok(recorded)
    }

    fn attention(
        &self,
        session: &str,
        instance: &str,
        reason: AttentionReason,
    ) -> mlua::Result<bool> {
        let key = (session.to_owned(), instance.to_owned(), reason);
        let mut history = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if history.pending.contains_key(&key) {
            return Ok(false);
        }
        if history.pending.len() >= MAX_ACTIVE {
            return Err(mlua::Error::runtime("workspace attention capacity reached"));
        }
        let event = new_event(Kind::SessionAttention {
            session: session.to_owned(),
            instance_id: instance.to_owned(),
            reason,
        })?;
        history.pending.insert(key, event.clone());
        history.record(event, None);
        Ok(true)
    }

    fn review_denied(
        &self,
        session: &str,
        instance: &str,
        review_id: String,
    ) -> mlua::Result<bool> {
        if review_id.is_empty() || review_id.len() > MAX_REVIEW_ID_BYTES {
            return Err(mlua::Error::runtime("invalid auto-review ID"));
        }
        let mut history = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if history.events.iter().any(|record| {
            record.review_id.as_deref() == Some(review_id.as_str())
                && matches!(&record.event.kind, Kind::AutoReviewDenied { session: name, instance_id }
                    if name == session && instance_id == instance)
        }) {
            return Ok(false);
        }
        let event = new_event(Kind::AutoReviewDenied {
            session: session.to_owned(),
            instance_id: instance.to_owned(),
        })?;
        history.record(event, Some(review_id));
        Ok(true)
    }

    pub(crate) fn clear_attention(&self, session: &str, instance: &str) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .retain(|(name, id, _), _| name != session || id != instance);
    }

    pub(crate) fn response(&self, after: Option<&str>) -> Response {
        let history = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let position = after.and_then(|id| {
            if Some(id) == history.start.as_deref() && history.events.len() < RETAINED {
                return Some(0);
            }
            history
                .events
                .iter()
                .position(|record| record.event.id == id)
                .map(|index| index + 1)
        });
        let start = position.unwrap_or_else(|| history.events.len().saturating_sub(PAGE_SIZE));
        let page = history.events.iter().skip(start).take(PAGE_SIZE);
        let cursor = page
            .clone()
            .next_back()
            .or_else(|| history.events.back())
            .map(|record| record.event.id.clone())
            .or_else(|| history.start.clone());
        let (notices, recent) = page
            .map(|record| record.event.clone())
            .filter(|event| !is_sign_in(event))
            .partition(|event| matches!(event.kind, Kind::AutoReviewDenied { .. }));
        let mut active: Vec<_> = history.pending.values().cloned().collect();
        active.sort_unstable_by(|left, right| {
            (left.unix_seconds, &left.id).cmp(&(right.unix_seconds, &right.id))
        });
        // Older clients cannot decode the new reason in active/recent.
        let (sign_in, active): (Vec<_>, Vec<_>) = active.into_iter().partition(is_sign_in);
        Response::WorkspaceEvents(Box::new(Page {
            sign_in,
            active,
            recent,
            notices,
            cursor,
            continuous: position.is_some(),
        }))
    }
}

fn is_sign_in(event: &Event) -> bool {
    matches!(
        event.kind,
        Kind::SessionAttention {
            reason: AttentionReason::CodexSignIn,
            ..
        }
    )
}

pub(crate) fn install(
    lua: &mlua::Lua,
    remuda: &mlua::Table,
    caller: Rc<RefCell<CallerContext>>,
    registry: Arc<Registry>,
    feed: Feed,
) -> mlua::Result<()> {
    remuda.set(
        "_workspace_attention",
        lua.create_function(move |_, (event, review_id): (String, Option<String>)| {
            let update = match event.as_str() {
                "permission" => AttentionUpdate::Waiting(AttentionReason::Permission),
                "question" => AttentionUpdate::Waiting(AttentionReason::Question),
                "clear-permission" => AttentionUpdate::Resolved(AttentionReason::Permission),
                "clear-question" => AttentionUpdate::Resolved(AttentionReason::Question),
                "clear" => AttentionUpdate::Clear,
                "auto-review-denied" => AttentionUpdate::AutoReviewDenied {
                    review_id: review_id.unwrap_or_default(),
                },
                _ => return Ok(false),
            };
            feed.report(&registry, &caller.borrow(), update)
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(feed: &Feed, cursor: Option<&str>) -> Page {
        let Response::WorkspaceEvents(page) = feed.response(cursor) else {
            panic!("expected workspace events");
        };
        *page
    }

    #[test]
    fn a_notice_advances_the_shared_cursor_without_breaking_legacy_readers() {
        #[derive(serde::Deserialize)]
        struct LegacyPage {
            active: Vec<Event>,
            recent: Vec<Event>,
            cursor: Option<String>,
        }

        let feed = Feed::default();
        let initial = snapshot(&feed, None);
        assert!(feed
            .review_denied("work", "instance", "receipt".into())
            .unwrap());
        assert!(!feed
            .review_denied("work", "instance", "receipt".into())
            .unwrap());
        let notice = snapshot(&feed, initial.cursor.as_deref());
        assert!(notice.continuous && notice.active.is_empty() && notice.recent.is_empty());
        assert_eq!(notice.notices.len(), 1);
        assert_ne!(notice.cursor, initial.cursor);
        let legacy: LegacyPage =
            serde_json::from_value(serde_json::to_value(&notice).unwrap()).unwrap();
        assert!(legacy.active.is_empty() && legacy.recent.is_empty());
        assert_eq!(legacy.cursor, notice.cursor);
        assert!(snapshot(&feed, notice.cursor.as_deref()).notices.is_empty());
    }

    #[test]
    fn repeated_expiry_is_one_active_wait_outside_legacy_fields() {
        let feed = Feed::default();
        for _ in 0..29 {
            feed.attention("work", "instance", AttentionReason::CodexSignIn)
                .unwrap();
        }
        let page = snapshot(&feed, None);
        assert_eq!(page.sign_in.len(), 1);
        assert!(page.active.is_empty() && page.recent.is_empty() && page.notices.is_empty());
        feed.clear_attention("work", "instance");
        assert!(snapshot(&feed, None).sign_in.is_empty());
    }

    #[test]
    fn independent_readers_reconcile_waits_even_after_cursor_loss() {
        let feed = Feed::default();
        assert!(feed
            .attention("work", "instance-1", AttentionReason::Permission)
            .unwrap());
        assert!(!feed
            .attention("work", "instance-1", AttentionReason::Permission)
            .unwrap());
        let first = snapshot(&feed, None);
        assert_eq!(first.active, first.recent);
        assert_eq!(first, snapshot(&feed, None));
        let cursor = first.cursor.as_deref();
        let unchanged = snapshot(&feed, cursor);
        assert_eq!(unchanged.active, first.active);
        assert!(unchanged.recent.is_empty() && unchanged.continuous);

        feed.clear_attention("work", "other-instance");
        assert_eq!(snapshot(&feed, cursor).active, first.active);
        feed.clear_attention("work", "instance-1");
        let resolved = snapshot(&feed, cursor);
        assert!(resolved.active.is_empty());
        assert!(resolved.recent.is_empty());
        assert!(feed
            .attention("work", "instance-2", AttentionReason::Permission)
            .unwrap());
        let second = snapshot(&feed, cursor);
        assert_ne!(second.cursor, first.cursor);
        assert_eq!(second.active, second.recent);

        for i in 0..RETAINED {
            let session = i.to_string();
            feed.attention(&session, "short", AttentionReason::Question)
                .unwrap();
            feed.clear_attention(&session, "short");
        }
        let replay = snapshot(&feed, cursor);
        assert!(!replay.continuous);
        assert_eq!(replay.active, second.active);
        assert_eq!(replay.recent.len(), PAGE_SIZE);
    }
}
