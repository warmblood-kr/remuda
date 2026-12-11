//! Bounded workspace event history. Readers each carry their own cursor.

use crate::script::image::{CallerContext, CallerKind};
use remuda_core::{
    protocol::Response,
    workspace::events::{AttentionReason, AttentionUpdate, Event, Kind},
    Registry,
};
use std::{
    cell::RefCell,
    collections::{HashSet, VecDeque},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const RETAINED: usize = 128;
const PAGE_SIZE: usize = 24;

#[derive(Clone, Default)]
pub(crate) struct Feed(Arc<Mutex<History>>);

#[derive(Default)]
struct History {
    events: VecDeque<Event>,
    pending: HashSet<(String, String, AttentionReason)>,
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
        match update {
            AttentionUpdate::Waiting(reason) => self.attention(session, instance, Some(reason)),
            AttentionUpdate::Clear => self.attention(session, instance, None),
            AttentionUpdate::Resolved(reason) => Ok(self
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
                .remove(&(session.to_owned(), instance.to_owned(), reason))),
        }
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
        if history.pending.contains(&key) {
            return Ok(false);
        }
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|error| mlua::Error::runtime(error.to_string()))?;
        let id = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        history.pending.insert(key);
        history.events.push_back(Event {
            id,
            unix_seconds,
            kind: Kind::SessionAttention {
                session: session.to_owned(),
                instance_id: instance.to_owned(),
                reason,
            },
        });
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
            .retain(|(name, id, _)| name != session || id != instance);
    }

    pub(crate) fn response(&self, after: Option<&str>) -> Response {
        let history = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let start = after
            .and_then(|id| history.events.iter().position(|event| event.id == id))
            .map_or_else(
                || history.events.len().saturating_sub(PAGE_SIZE),
                |index| index + 1,
            );
        Response::WorkspaceEvents(
            history
                .events
                .iter()
                .skip(start)
                .take(PAGE_SIZE)
                .cloned()
                .collect(),
        )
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

    #[test]
    fn independent_readers_replay_one_wait_and_a_new_wait_after_clear() {
        let feed = Feed::default();
        assert!(feed
            .attention("work", "instance-1", Some(AttentionReason::Permission))
            .unwrap());
        assert!(!feed
            .attention("work", "instance-1", Some(AttentionReason::Permission))
            .unwrap());
        let Response::WorkspaceEvents(first) = feed.response(None) else {
            panic!("expected workspace events");
        };
        assert_eq!(first.len(), 1);
        assert_eq!(
            feed.response(None),
            Response::WorkspaceEvents(first.clone())
        );
        assert_eq!(
            feed.response(Some(&first[0].id)),
            Response::WorkspaceEvents(vec![])
        );

        feed.clear_attention("work", "other-instance");
        assert!(!feed
            .attention("work", "instance-1", Some(AttentionReason::Permission))
            .unwrap());
        feed.clear_attention("work", "instance-1");
        assert!(feed
            .attention("work", "instance-1", Some(AttentionReason::Permission))
            .unwrap());
        let Response::WorkspaceEvents(second) = feed.response(Some(&first[0].id)) else {
            panic!("expected workspace events");
        };
        assert_eq!(second.len(), 1);
        assert_ne!(first[0].id, second[0].id);
    }
}
