//! Own the worker route from presentation until the delivery retry deadline.

use super::Receipt;
use remuda_core::protocol::BrowserDocumentRequest as DocumentRequest;
use std::sync::{mpsc, Arc};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Registration {
    Accepted,
    AlreadyPresented,
    Unavailable,
}

struct Presentation {
    request: DocumentRequest,
    worker: Arc<mpsc::Sender<Receipt>>,
    deadline: Instant,
    reported: bool,
}

#[derive(Default)]
pub(super) struct ReceiptRoutes {
    presentations: Vec<Presentation>,
}

impl ReceiptRoutes {
    pub(super) fn register(
        &mut self,
        request: DocumentRequest,
        worker: Arc<mpsc::Sender<Receipt>>,
        deadline: Instant,
        now: Instant,
    ) -> Registration {
        self.expire(now);
        if self
            .presentations
            .iter()
            .any(|entry| entry.request == request)
        {
            return Registration::AlreadyPresented;
        }
        if now >= deadline {
            return Registration::Unavailable;
        }
        self.presentations.push(Presentation {
            request,
            worker,
            deadline,
            reported: false,
        });
        Registration::Accepted
    }

    pub(super) fn remove(
        &mut self,
        request: &DocumentRequest,
        worker: &Arc<mpsc::Sender<Receipt>>,
    ) {
        self.presentations
            .retain(|entry| &entry.request != request || !Arc::ptr_eq(&entry.worker, worker));
    }

    pub(super) fn report(&mut self, receipt: Receipt, now: Instant) -> bool {
        self.expire(now);
        let Some(entry) = self
            .presentations
            .iter_mut()
            .find(|entry| entry.request == receipt.0 && !entry.reported)
        else {
            return false;
        };
        entry.reported = true;
        entry.worker.send(receipt).is_ok()
    }

    pub(super) fn retains(&self, worker: &Arc<mpsc::Sender<Receipt>>) -> bool {
        self.presentations
            .iter()
            .any(|entry| Arc::ptr_eq(&entry.worker, worker))
    }

    pub(super) fn expire(&mut self, now: Instant) {
        self.presentations.retain(|entry| now < entry.deadline);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::protocol::{BrowserDocumentOrigin, BrowserDocumentOutcome as Outcome};
    use std::time::Duration;

    fn request(origin: Option<&str>, name: &str) -> DocumentRequest {
        DocumentRequest {
            id: "the-same-id".into(),
            uri: format!("remuda:///fixture/{name}"),
            origin: origin.map(|node| BrowserDocumentOrigin {
                node: node.into(),
                session: "publisher".into(),
                instance_id: "publisher-session-instance".into(),
            }),
        }
    }

    #[test]
    fn exact_presentation_route_keeps_original_worker_alive_during_discovery_loss() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(15);
        let mut routes = ReceiptRoutes::default();
        let (discovered, governing_worker) = mpsc::channel();
        let discovered = Arc::new(discovered);
        let original = Arc::downgrade(&discovered);
        let (local, local_worker) = mpsc::channel();
        let remote = request(Some("m1"), "remote.md");
        let legacy = request(None, "local.md");
        assert_eq!(
            routes.register(remote.clone(), discovered.clone(), deadline, now),
            Registration::Accepted
        );
        assert_eq!(
            routes.register(legacy.clone(), Arc::new(local), deadline, now),
            Registration::Accepted
        );

        drop(discovered);
        assert!(original.upgrade().is_some());
        assert!(!routes.report((request(Some("m2"), "remote.md"), Outcome::Displayed), now));
        assert!(!routes.report((request(Some("m1"), "other.md"), Outcome::Displayed), now));
        assert!(!routes.report((request(None, "remote.md"), Outcome::Displayed), now));
        let exact = (remote, Outcome::Displayed);
        assert!(routes.report(exact.clone(), now));
        assert_eq!(governing_worker.try_recv().unwrap(), exact);
        assert!(!routes.report(exact, now));
        assert_eq!(governing_worker.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(local_worker.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert!(routes.report((legacy.clone(), Outcome::Displayed), now));
        assert_eq!(
            local_worker.try_recv().unwrap(),
            (legacy, Outcome::Displayed)
        );

        routes.expire(deadline);
        assert!(original.upgrade().is_none());
        assert_eq!(
            governing_worker.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn removal_and_expiration_release_the_presentation_route() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(15);
        let mut routes = ReceiptRoutes::default();
        let (source, _worker) = mpsc::channel();
        let source = Arc::new(source);
        let first = request(Some("m1"), "first.md");
        let second = request(Some("m1"), "second.md");

        assert_eq!(
            routes.register(first.clone(), source.clone(), deadline, now),
            Registration::Accepted
        );
        assert_eq!(
            routes.register(first.clone(), source.clone(), deadline, now),
            Registration::AlreadyPresented
        );
        assert_eq!(
            routes.register(second.clone(), source.clone(), now, now),
            Registration::Unavailable
        );

        routes.remove(&first, &source);
        assert_eq!(
            routes.register(second.clone(), source.clone(), deadline, now),
            Registration::Accepted
        );
        let future_deadline = deadline + Duration::from_secs(15);
        assert_eq!(
            routes.register(first, source, future_deadline, deadline),
            Registration::Accepted
        );
        assert!(!routes.report((second, Outcome::Displayed), deadline));
    }
}
