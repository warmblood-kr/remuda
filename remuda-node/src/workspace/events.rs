//! Bounded workspace event history. Readers each carry their own cursor.

use crate::script::image::{CallerContext, CallerKind};
use remuda_core::{
    protocol::Response,
    workspace::events::{AttentionReason, AttentionUpdate, Event, Kind, Page},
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
    events: VecDeque<Event>,
    pending: HashMap<(String, String, AttentionReason), Event>,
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
            AttentionUpdate::Waiting(reason) => self.attention(session, instance, Some(reason)),
            AttentionUpdate::Clear => self.attention(session, instance, None),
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
        reason: Option<AttentionReason>,
    ) -> mlua::Result<bool> {
        let Some(reason) = reason else {
            self.clear_attention(session, instance);
            return Ok(true);
        };
        let key = (session.to_owned(), instance.to_owned(), reason);
        let mut history = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if history.pending.contains_key(&key) {
            return Ok(false);
        }
        if history.pending.len() >= MAX_ACTIVE {
            return Err(mlua::Error::runtime("workspace attention capacity reached"));
        }
        let id = event_id()?;
        let unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let event = Event {
            id,
            unix_seconds,
            kind: Kind::SessionAttention {
                session: session.to_owned(),
                instance_id: instance.to_owned(),
                reason,
            },
        };
        history.pending.insert(key, event.clone());
        history.events.push_back(event);
        if history.events.len() > RETAINED {
            history.events.pop_front();
        }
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
                .position(|event| event.id == id)
                .map(|index| index + 1)
        });
        let start = position.unwrap_or_else(|| history.events.len().saturating_sub(PAGE_SIZE));
        let recent: Vec<_> = history
            .events
            .iter()
            .skip(start)
            .take(PAGE_SIZE)
            .cloned()
            .collect();
        let cursor = recent
            .last()
            .or_else(|| history.events.back())
            .map(|event| event.id.clone())
            .or_else(|| history.start.clone());
        let mut active: Vec<_> = history.pending.values().cloned().collect();
        active.sort_unstable_by(|left, right| {
            (left.unix_seconds, &left.id).cmp(&(right.unix_seconds, &right.id))
        });
        Response::WorkspaceEvents(Page {
            active,
            recent,
            cursor,
            continuous: position.is_some(),
        })
    }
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
        lua.create_function(move |_, event: String| {
            let update = match event.as_str() {
                "permission" => AttentionUpdate::Waiting(AttentionReason::Permission),
                "question" => AttentionUpdate::Waiting(AttentionReason::Question),
                "clear-permission" => AttentionUpdate::Resolved(AttentionReason::Permission),
                "clear-question" => AttentionUpdate::Resolved(AttentionReason::Question),
                "clear" => AttentionUpdate::Clear,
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
        page
    }

    #[test]
    fn independent_readers_reconcile_waits_even_after_cursor_loss() {
        let feed = Feed::default();
        assert!(feed
            .attention("work", "instance-1", Some(AttentionReason::Permission))
            .unwrap());
        assert!(!feed
            .attention("work", "instance-1", Some(AttentionReason::Permission))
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
            .attention("work", "instance-2", Some(AttentionReason::Permission))
            .unwrap());
        let second = snapshot(&feed, cursor);
        assert_ne!(second.cursor, first.cursor);
        assert_eq!(second.active, second.recent);

        for i in 0..RETAINED {
            let session = i.to_string();
            feed.attention(&session, "short", Some(AttentionReason::Question))
                .unwrap();
            feed.clear_attention(&session, "short");
        }
        let replay = snapshot(&feed, cursor);
        assert!(!replay.continuous);
        assert_eq!(replay.active, second.active);
        assert_eq!(replay.recent.len(), PAGE_SIZE);
    }
}
