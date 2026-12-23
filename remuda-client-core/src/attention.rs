//! Source-bound observations of terminal attention for workspace clients.

use remuda_core::{
    protocol::{Request, Response},
    workspace::events::{AttentionReason, Event, Kind, Page},
};
use std::{
    collections::HashMap,
    io,
    time::{Duration, Instant},
};

const MAX_OBSERVATION_AGE: Duration = Duration::from_secs(8);

pub fn request(source: Option<&str>, after: Option<&str>) -> Request {
    let after = after.map(str::to_owned);
    match source {
        Some(peer) => Request::WorkspacePeerEvents {
            peer: peer.into(),
            after,
        },
        None => Request::WorkspaceEvents { after },
    }
}

pub fn decode(response: io::Result<Response>) -> Option<Page> {
    match response.ok()? {
        Response::WorkspaceEvents(page) => Some(*page),
        _ => None,
    }
}

type Source = Option<String>;

#[derive(Default)]
pub struct Observations {
    sources: HashMap<Source, Observation>,
}

struct Observation {
    cursor: Option<String>,
    active: Vec<Event>,
    requested_at: Instant,
}

impl Observations {
    pub fn cursor(&self, source: &Source) -> Option<&str> {
        self.sources.get(source)?.cursor.as_deref()
    }

    /// Only successful pages replace an observation or advance its cursor.
    pub fn accept(&mut self, source: Source, page: &Page, requested_at: Instant) -> Option<bool> {
        if self
            .sources
            .get(&source)
            .is_some_and(|observation| observation.requested_at > requested_at)
        {
            return None;
        }
        let active: Vec<_> = page.active.iter().chain(&page.sign_in).cloned().collect();
        let changed = self
            .sources
            .get(&source)
            .map_or(!active.is_empty(), |old| old.active != active);
        self.sources.insert(
            source,
            Observation {
                cursor: page.cursor.clone(),
                active,
                requested_at,
            },
        );
        Some(changed)
    }

    /// Hide departed sources while keeping their independent replay positions.
    pub fn hide_unlisted(&mut self, mut listed: impl FnMut(&Source) -> bool) -> bool {
        let mut changed = false;
        for (source, observation) in &mut self.sources {
            if !listed(source) && !observation.active.is_empty() {
                observation.active.clear();
                changed = true;
            }
        }
        changed
    }

    pub fn pending(&self, source: &Source, event_id: &str) -> bool {
        self.sources
            .get(source)
            .is_some_and(|observation| observation.active.iter().any(|event| event.id == event_id))
    }

    pub fn pending_count(&self) -> usize {
        self.sources.values().map(|value| value.active.len()).sum()
    }

    pub fn is_fresh(&self, source: &Source, now: Instant) -> bool {
        self.sources.get(source).is_some_and(|observation| {
            now.saturating_duration_since(observation.requested_at) < MAX_OBSERVATION_AGE
        })
    }

    pub fn reasons<'a>(
        &'a self,
        source: &Source,
        name: &'a str,
        instance: &'a str,
        now: Instant,
    ) -> impl Iterator<Item = AttentionReason> + 'a {
        self.sources
            .get(source)
            .filter(|_| self.is_fresh(source, now))
            .into_iter()
            .flat_map(|observation| &observation.active)
            .filter_map(move |event| match &event.kind {
                Kind::SessionAttention {
                    session,
                    instance_id,
                    reason,
                } if session == name && instance_id == instance => Some(*reason),
                _ => None,
            })
    }
}

pub fn label(reason: AttentionReason) -> &'static str {
    match reason {
        AttentionReason::Permission => "Approval needed",
        AttentionReason::Question => "Response needed",
        AttentionReason::CodexSignIn => "Codex sign-in expired",
    }
}

#[cfg(test)]
mod tests;
