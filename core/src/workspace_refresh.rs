//! Request and cadence ownership for workspace observations, independent of I/O.

use std::ops::Add;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefreshTicket(u64);

/// A single-flight refresh lane. Explicit requests supersede older results;
/// background callers may start an observation only when no worker is active.
#[derive(Default)]
pub struct RefreshLane {
    latest: Option<RefreshTicket>,
    pending: Option<RefreshTicket>,
    active: Option<RefreshTicket>,
}

impl RefreshLane {
    pub fn request(&mut self) -> RefreshTicket {
        // Tickets remain distinct even if a connector or its peer is rebuilt
        // with the same routing key while an earlier worker is still running.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |sequence| {
                sequence.checked_add(1)
            })
            .expect("workspace refresh ticket exhausted");
        let ticket = RefreshTicket(sequence);
        self.latest = Some(ticket);
        self.pending = Some(ticket);
        ticket
    }

    pub fn latest(&self) -> Option<RefreshTicket> {
        self.latest
    }

    pub fn active(&self) -> Option<RefreshTicket> {
        self.active
    }

    pub fn start(&mut self) -> Option<RefreshTicket> {
        if self.active.is_some() {
            return None;
        }
        let ticket = self.pending.take()?;
        self.active = Some(ticket);
        Some(ticket)
    }

    pub fn start_now(&mut self) -> Option<RefreshTicket> {
        if self.active.is_some() {
            return None;
        }
        if self.pending.is_none() {
            self.request();
        }
        self.start()
    }

    /// Drop outstanding authority without freeing the running worker's slot.
    pub fn invalidate(&mut self) {
        self.latest = None;
        self.pending = None;
    }

    pub fn complete(&mut self, ticket: RefreshTicket) -> bool {
        if self.active != Some(ticket) {
            return false;
        }
        self.active = None;
        self.latest == Some(ticket)
    }

    /// For synchronous connectors, reserve and complete the same lane without
    /// handing an intermediate ticket through the UI loop.
    pub fn collect<T>(&mut self, load: impl FnOnce() -> T) -> Option<T> {
        let ticket = self.start_now()?;
        let result = load();
        self.complete(ticket).then_some(result)
    }
}

/// Monotonic refresh cadence. The connector supplies its interval and clock.
pub struct RefreshCadence<Time>(Option<Time>);

impl<Time: Add<Duration, Output = Time> + Copy + Ord> RefreshCadence<Time> {
    pub const fn immediate() -> Self {
        Self(None)
    }

    pub fn new(last: Time) -> Self {
        Self(Some(last))
    }

    pub fn request_now(&mut self) {
        self.0 = None;
    }

    pub fn next(&self, interval: Duration) -> Option<Time> {
        self.0.map(|last| last + interval)
    }

    pub fn take(&mut self, now: Time, interval: Duration, forced: bool) -> bool {
        if !forced && self.next(interval).is_some_and(|due| now < due) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::RefreshLane;

    #[test]
    fn only_the_active_latest_ticket_can_publish_a_catalog_result() {
        let mut lane = RefreshLane::default();
        let old = lane.start_now().unwrap();
        let unrelated = RefreshLane::default().start_now().unwrap();
        lane.request();
        let latest = lane.request();
        assert_eq!(lane.start_now(), None);
        assert!(!lane.complete(unrelated));
        assert_eq!(lane.active(), Some(old));
        assert!(!lane.complete(old));
        assert_eq!(lane.start(), Some(latest));
        assert!(!lane.complete(old));
        assert!(lane.complete(latest));
        assert!(!lane.complete(latest));
    }
}
