//! Document publication, window subscriptions and presentation receipts.

pub mod wire;

pub use remuda_client_core::document::{
    subscribe, trace_request, DocumentSource, Receipt, DELIVERY_TTL,
};

pub use remuda_core::protocol::{BrowserDocumentOrigin, BrowserDocumentOutcome as Outcome};
use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const SINK_TTL: Duration = Duration::from_secs(5);
const MAX_RESULTS: usize = 64;
const MAX_SUBSCRIBERS: usize = 16;
const MAX_PENDING: usize = 8;

pub use remuda_core::protocol::BrowserDocumentRequest as DocumentRequest;

pub(crate) fn valid_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

enum Recipient {
    Waiting,
    Dispatched,
    Finished(Outcome),
}

struct Pending {
    request: DocumentRequest,
    deadline: Instant,
    discovery_deadline: Instant,
    recipients: HashMap<String, Recipient>,
}

impl Pending {
    fn expire(&mut self, subscribers: &HashMap<String, Instant>, now: Instant) -> Option<Outcome> {
        for (instance, recipient) in &mut self.recipients {
            if now < self.deadline && subscribers.contains_key(instance) {
                continue;
            }
            match recipient {
                Recipient::Waiting => *recipient = Recipient::Finished(Outcome::NoActiveBrowser),
                Recipient::Dispatched => *recipient = Recipient::Finished(Outcome::Unknown),
                Recipient::Finished(_) => {}
            }
        }
        if now < self.discovery_deadline {
            return None;
        }
        summarize(self.recipients.values())
    }
}

// A single display takes precedence over failures. Otherwise report the
// strongest failure, independent of the order in which browsers replied.
fn summarize<'a>(recipients: impl Iterator<Item = &'a Recipient>) -> Option<Outcome> {
    const FAILURES: &[Outcome] = &[Outcome::TooLarge, Outcome::Unknown, Outcome::ReadFailed];
    let mut strongest = FAILURES.len();
    let mut displayed = 0;
    let mut total = 0;
    for recipient in recipients {
        let Recipient::Finished(outcome) = recipient else {
            return None;
        };
        total += 1;
        if *outcome == Outcome::Displayed {
            displayed += 1;
        } else if let Some(rank) = FAILURES.iter().position(|failure| failure == outcome) {
            strongest = strongest.min(rank);
        }
    }
    Some(match displayed {
        0 => FAILURES
            .get(strongest)
            .copied()
            .unwrap_or(Outcome::NoActiveBrowser),
        n if n == total => Outcome::Displayed,
        _ => Outcome::PartiallyDisplayed,
    })
}

struct Completed {
    request: DocumentRequest,
    outcome: Outcome,
    recipients: HashMap<String, Recipient>,
}

/// The workspace's publication and receipt store, shared by polling and
/// event-driven transports. Socket I/O runs outside this store.
#[derive(Default)]
pub struct WorkspaceDelivery {
    delivery: Mutex<Delivery>,
    published: Condvar,
}

impl WorkspaceDelivery {
    /// Publish through the workspace's existing subscriber and receipt rules.
    pub fn publish(&self, request: DocumentRequest) -> Outcome {
        let outcome = self.lock().publish_workspace(request, Instant::now());
        if outcome == Outcome::Pending {
            self.published.notify_all();
        }
        outcome
    }

    fn lock(&self) -> MutexGuard<'_, Delivery> {
        self.delivery
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn wait_for_event(
        &self,
        instance: &str,
        after: Option<&DocumentRequest>,
        wait: Duration,
    ) -> Result<Option<DocumentRequest>, Outcome> {
        // Refresh the subscriber lease before half of its TTL can elapse.
        let deadline = Instant::now() + wait.min(SINK_TTL / 2);
        let mut delivery = self.lock();
        loop {
            let now = Instant::now();
            if let Some(event) =
                delivery.poll_skipping(instance, now, |request| after == Some(request))?
            {
                return Ok(Some(event));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            (delivery, _) = self
                .published
                .wait_timeout(delivery, remaining)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

#[derive(Default)]
pub(crate) struct Delivery {
    pending: VecDeque<Pending>,
    results: VecDeque<Completed>,
    subscribers: HashMap<String, Instant>,
}

impl Delivery {
    pub(crate) fn publish(&mut self, request: DocumentRequest, now: Instant) -> Outcome {
        self.publish_with_discovery(request, now, Duration::ZERO)
    }

    pub(crate) fn publish_workspace(&mut self, request: DocumentRequest, now: Instant) -> Outcome {
        self.publish_with_discovery(request, now, SINK_TTL)
    }

    fn publish_with_discovery(
        &mut self,
        request: DocumentRequest,
        now: Instant,
        discovery: Duration,
    ) -> Outcome {
        self.expire(now);
        if let Some(prior) = self
            .results
            .iter()
            .find(|prior| prior.request.id == request.id && prior.request.origin == request.origin)
        {
            return if prior.request == request {
                prior.outcome
            } else {
                Outcome::ConflictingRequest
            };
        }
        if let Some(pending) = self.pending.iter().find(|pending| {
            pending.request.id == request.id && pending.request.origin == request.origin
        }) {
            return if pending.request == request {
                Outcome::Pending
            } else {
                Outcome::ConflictingRequest
            };
        }
        if self.pending.len() >= MAX_PENDING {
            return Outcome::Busy;
        }
        if discovery.is_zero() && self.subscribers.is_empty() {
            return Outcome::NoActiveBrowser;
        }
        self.pending.push_back(Pending {
            request,
            deadline: now + DELIVERY_TTL,
            discovery_deadline: now + discovery,
            recipients: self
                .subscribers
                .keys()
                .map(|instance| (instance.clone(), Recipient::Waiting))
                .collect(),
        });
        Outcome::Pending
    }

    pub(crate) fn poll(
        &mut self,
        instance: &str,
        now: Instant,
    ) -> Result<Option<DocumentRequest>, Outcome> {
        self.poll_skipping(instance, now, |_| false)
    }

    fn poll_skipping(
        &mut self,
        instance: &str,
        now: Instant,
        skip: impl Fn(&DocumentRequest) -> bool,
    ) -> Result<Option<DocumentRequest>, Outcome> {
        self.expire(now);
        if !self.subscribers.contains_key(instance) && self.subscribers.len() >= MAX_SUBSCRIBERS {
            return Err(Outcome::Busy);
        }
        self.subscribers.insert(instance.to_owned(), now);
        Ok(self.pending.iter_mut().find_map(|pending| {
            if skip(&pending.request) {
                return None;
            }
            if now < pending.discovery_deadline && pending.recipients.len() < MAX_SUBSCRIBERS {
                pending
                    .recipients
                    .entry(instance.to_owned())
                    .or_insert(Recipient::Waiting);
            }
            let recipient = pending.recipients.get_mut(instance)?;
            if matches!(recipient, Recipient::Finished(_)) {
                return None;
            }
            *recipient = Recipient::Dispatched;
            Some(pending.request.clone())
        }))
    }

    pub(crate) fn finish(
        &mut self,
        instance: &str,
        request: &DocumentRequest,
        outcome: Outcome,
        now: Instant,
    ) -> bool {
        self.expire(now);
        if !matches!(
            outcome,
            Outcome::Displayed | Outcome::ReadFailed | Outcome::TooLarge
        ) {
            return false;
        }
        let Some(pending) = self
            .pending
            .iter_mut()
            .find(|pending| pending.request == *request)
        else {
            return self.results.iter().any(|result| {
                result.request == *request
                    && matches!(
                        result.recipients.get(instance),
                        Some(Recipient::Finished(prior)) if *prior == outcome
                    )
            });
        };
        match pending.recipients.get_mut(instance) {
            Some(Recipient::Finished(prior)) => return *prior == outcome,
            Some(recipient @ Recipient::Dispatched) => *recipient = Recipient::Finished(outcome),
            _ => return false,
        }
        self.expire(now);
        true
    }

    fn expire(&mut self, now: Instant) {
        self.subscribers
            .retain(|_, last| now.saturating_duration_since(*last) < SINK_TTL);
        for _ in 0..self.pending.len() {
            let mut pending = self.pending.pop_front().expect("pending delivery");
            if let Some(outcome) = pending.expire(&self.subscribers, now) {
                if self.results.len() == MAX_RESULTS {
                    self.results.pop_front();
                }
                self.results.push_back(Completed {
                    request: pending.request,
                    outcome,
                    recipients: pending.recipients,
                });
            } else {
                self.pending.push_back(pending);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn incomplete_receipts_wait_and_failure_order_is_stable() {
        use super::{summarize, Outcome::*, Recipient::*};
        let mut replies = [Finished(ReadFailed), Finished(Unknown), Finished(TooLarge)];
        assert_eq!(summarize(replies.iter()), Some(TooLarge));
        replies.reverse();
        assert_eq!(summarize(replies.iter()), Some(TooLarge));
        replies[0] = Finished(Displayed);
        assert_eq!(summarize(replies.iter()), Some(PartiallyDisplayed));
        replies[2] = Waiting;
        assert_eq!(summarize(replies.iter()), None);
    }

    use super::*;

    fn request() -> DocumentRequest {
        DocumentRequest {
            id: "first".into(),
            uri: "remuda:///pilot/reading.md".into(),
            origin: None,
        }
    }

    #[test]
    fn publisher_can_arrive_first_and_each_window_must_ack_its_own_delivery() {
        let now = Instant::now();
        let request = request();
        let mut delivery = Delivery::default();
        assert_eq!(
            delivery.publish_workspace(request.clone(), now),
            Outcome::Pending
        );
        assert!(!delivery.finish("one", &request, Outcome::Displayed, now));
        assert_eq!(delivery.poll("one", now), Ok(Some(request.clone())));
        assert!(delivery.finish("one", &request, Outcome::Displayed, now));
        assert_eq!(delivery.poll("one", now), Ok(None));
        assert_eq!(
            delivery.publish_workspace(request.clone(), now),
            Outcome::Pending
        );
        assert_eq!(delivery.poll("two", now), Ok(Some(request.clone())));
        assert!(!delivery.finish("other", &request, Outcome::Displayed, now));
        assert!(delivery.finish("two", &request, Outcome::Displayed, now));
        let closed = now + SINK_TTL;
        assert_eq!(
            delivery.publish_workspace(request.clone(), closed),
            Outcome::Displayed
        );
        assert_eq!(delivery.poll("late", closed), Ok(None));
        let other = DocumentRequest {
            uri: "remuda:///other.md".into(),
            ..request
        };
        assert_eq!(
            delivery.publish_workspace(other, closed),
            Outcome::ConflictingRequest
        );
    }

    #[test]
    fn one_window_expiring_does_not_erase_another_windows_display_receipt() {
        let now = Instant::now();
        let request = request();
        let mut delivery = Delivery::default();
        assert_eq!(delivery.poll("one", now), Ok(None));
        assert_eq!(delivery.poll("two", now), Ok(None));
        assert_eq!(
            delivery.publish_workspace(request.clone(), now),
            Outcome::Pending
        );
        assert_eq!(delivery.poll("one", now), Ok(Some(request.clone())));
        assert_eq!(delivery.poll("two", now), Ok(Some(request.clone())));
        assert!(delivery.finish("one", &request, Outcome::Displayed, now));
        let expired = now + SINK_TTL;
        assert_eq!(
            delivery.publish_workspace(request.clone(), expired),
            Outcome::PartiallyDisplayed
        );
        assert!(!delivery.finish("two", &request, Outcome::Displayed, expired));
    }

    #[test]
    fn exact_receipt_survives_a_lost_response_and_completed_publication() {
        let now = Instant::now();
        let request = request();
        let mut delivery = Delivery::default();
        assert_eq!(
            delivery.publish_workspace(request.clone(), now),
            Outcome::Pending
        );
        assert_eq!(delivery.poll("window", now), Ok(Some(request.clone())));
        // The origin commits this receipt, but the caller never sees the reply.
        assert!(delivery.finish("window", &request, Outcome::Displayed, now));
        assert_eq!(delivery.poll("window", now), Ok(None));
        let completed = now + SINK_TTL;
        assert_eq!(
            delivery.publish_workspace(request.clone(), completed),
            Outcome::Displayed
        );
        assert!(delivery.finish("window", &request, Outcome::Displayed, completed));
        assert!(!delivery.finish("another-window", &request, Outcome::Displayed, completed));
        assert!(!delivery.finish("window", &request, Outcome::ReadFailed, completed));
        let different_body = DocumentRequest {
            uri: "remuda:///pilot/different.md".into(),
            ..request
        };
        assert!(!delivery.finish("window", &different_body, Outcome::Displayed, completed));
    }

    #[test]
    fn independent_publications_keep_legacy_order_and_exact_window_receipts() {
        let delivery = WorkspaceDelivery::default();
        let a = request();
        let b = DocumentRequest {
            id: "second".into(),
            ..a.clone()
        };
        let now = Instant::now();
        assert_eq!(delivery.lock().poll("legacy", now), Ok(None));
        assert_eq!(
            delivery.wait_for_event("modern", None, Duration::ZERO),
            Ok(None)
        );
        assert_eq!(delivery.publish(a.clone()), Outcome::Pending);
        assert_eq!(delivery.publish(b.clone()), Outcome::Pending);
        assert_eq!(delivery.lock().poll("legacy", now), Ok(Some(a.clone())));
        assert_eq!(
            delivery.wait_for_event("modern", None, Duration::ZERO),
            Ok(Some(a.clone()))
        );
        assert_eq!(
            delivery.wait_for_event("modern", Some(&a), Duration::ZERO),
            Ok(Some(b.clone()))
        );
        assert!(!delivery
            .lock()
            .finish("legacy", &b, Outcome::Displayed, now));
        assert!(delivery
            .lock()
            .finish("modern", &b, Outcome::Displayed, now));
        assert_eq!(delivery.lock().poll("legacy", now), Ok(Some(a.clone())));
        assert!(delivery
            .lock()
            .finish("legacy", &a, Outcome::Displayed, now));
        assert_eq!(delivery.lock().poll("legacy", now), Ok(Some(b)));
        assert!(delivery
            .lock()
            .finish("modern", &a, Outcome::Displayed, now));
    }

    #[test]
    fn publication_without_subscribers_expires() {
        let now = Instant::now();
        let request = request();
        let mut delivery = Delivery::default();
        assert_eq!(
            delivery.publish_workspace(request.clone(), now),
            Outcome::Pending
        );
        assert_eq!(
            delivery.publish_workspace(request, now + SINK_TTL),
            Outcome::NoActiveBrowser
        );
    }
}
