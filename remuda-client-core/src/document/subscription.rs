//! A view reports successful presentation after its renderer delivers the frame.

use super::DELIVERY_TTL;
use remuda_core::protocol::{
    BrowserDocumentOutcome as Outcome, BrowserDocumentRequest as DocumentRequest,
};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod routes;
use routes::{ReceiptRoutes, Registration};

pub type Receipt = (DocumentRequest, Outcome);

const MAX_IN_FLIGHT: usize = 2;
const MAX_RECENT_REQUESTS: usize = 16;

struct WorkerRoute {
    routes: Weak<Mutex<ReceiptRoutes>>,
    sender: Weak<mpsc::Sender<Receipt>>,
}

impl WorkerRoute {
    fn register(&self, request: &DocumentRequest, deadline: Instant) -> Registration {
        match (self.routes.upgrade(), self.sender.upgrade()) {
            (Some(routes), Some(sender)) => routes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .register(request.clone(), sender, deadline, Instant::now()),
            _ => Registration::Unavailable,
        }
    }

    fn release(&self, request: &DocumentRequest) {
        if let (Some(routes), Some(sender)) = (self.routes.upgrade(), self.sender.upgrade()) {
            routes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(request, &sender);
        }
    }
}

struct DocumentJob<D> {
    request: DocumentRequest,
    deadline: Instant,
    state: DocumentState<D>,
}

enum DocumentState<D> {
    Reading(mpsc::Receiver<Result<D, Outcome>>),
    Ready(D),
    Presenting,
    Receipt(Outcome),
}

enum Progress {
    Active,
    Retired,
    Closed,
}

impl<D: Send + 'static> DocumentJob<D> {
    fn start(
        source: &impl DocumentSource<Document = D>,
        request: DocumentRequest,
        deadline: Instant,
    ) -> Self {
        let (loaded, response) = mpsc::sync_channel(1);
        let reader = source.clone();
        let to_read = request.clone();
        let state = if std::thread::Builder::new()
            .spawn(move || {
                let _ = loaded.send(reader.read(to_read));
            })
            .is_ok()
        {
            DocumentState::Reading(response)
        } else {
            DocumentState::Receipt(Outcome::ReadFailed)
        };
        Self {
            request,
            deadline,
            state,
        }
    }

    fn advance(&mut self, documents: &mpsc::SyncSender<D>, now: Instant) -> Progress {
        if let DocumentState::Reading(response) = &self.state {
            let result = match response.try_recv() {
                Ok(result) => result,
                // A blocked reader still owns this slot until it returns.
                Err(mpsc::TryRecvError::Empty) => return Progress::Active,
                Err(mpsc::TryRecvError::Disconnected) => Err(Outcome::ReadFailed),
            };
            trace_request(
                &self.request.id,
                format_args!("read {:?}", result.as_ref().map(|_| ())),
            );
            self.state = match result {
                Ok(document) => DocumentState::Ready(document),
                Err(outcome) => DocumentState::Receipt(outcome),
            };
        }
        if now >= self.deadline {
            return Progress::Retired;
        }
        match std::mem::replace(&mut self.state, DocumentState::Presenting) {
            DocumentState::Ready(document) => match documents.try_send(document) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(document)) => {
                    self.state = DocumentState::Ready(document);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return Progress::Closed,
            },
            other => self.state = other,
        };
        Progress::Active
    }
}

fn remember(recent: &mut VecDeque<DocumentRequest>, request: DocumentRequest) {
    if recent.len() == MAX_RECENT_REQUESTS {
        recent.pop_front();
    }
    recent.push_back(request);
}

fn finish_next<S: DocumentSource>(
    jobs: &mut VecDeque<DocumentJob<S::Document>>,
    recent: &mut VecDeque<DocumentRequest>,
    source: &S,
    instance: &str,
    worker_route: &WorkerRoute,
) {
    let Some((index, outcome)) = jobs
        .iter()
        .enumerate()
        .find_map(|(index, job)| match job.state {
            DocumentState::Receipt(outcome) => Some((index, outcome)),
            _ => None,
        })
    else {
        return;
    };
    let job = jobs.remove(index).expect("the selected job still exists");
    trace_request(&job.request.id, format_args!("sending receipt {outcome:?}"));
    let result = source.finish(instance, (job.request.clone(), outcome));
    trace_request(
        &job.request.id,
        format_args!(
            "receipt {:?}",
            result.as_ref().map_err(|error| error.kind())
        ),
    );
    if result.is_err_and(|error| {
        !matches!(
            error.kind(),
            io::ErrorKind::PermissionDenied
                | io::ErrorKind::InvalidData
                | io::ErrorKind::InvalidInput
        )
    }) {
        jobs.push_back(job);
    } else {
        worker_route.release(&job.request);
        remember(recent, job.request);
    }
}

/// Trace one request in an isolated debug build without logging its document or credentials.
#[doc(hidden)]
pub fn trace_request(id: &str, event: std::fmt::Arguments<'_>) {
    #[cfg(debug_assertions)]
    if std::env::var_os("REMUDA_DOCUMENT_TRACE_ID").is_some_and(|selected| selected == id) {
        eprintln!("document {id}: {event}");
    }
    #[cfg(not(debug_assertions))]
    let _ = (id, event);
}

pub trait DocumentSource: Clone + Send + 'static {
    type Document: Send + 'static;

    fn poll(&self, instance: &str) -> io::Result<Option<DocumentRequest>>;
    fn poll_excluding(
        &self,
        instance: &str,
        _in_flight: &[DocumentRequest],
    ) -> io::Result<Option<DocumentRequest>> {
        self.poll(instance)
    }
    fn finish(&self, instance: &str, receipt: Receipt) -> io::Result<()>;
    fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome>;

    fn discover(&self) -> io::Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn peer(&self, _fingerprint: String) -> Option<Self> {
        None
    }
}

#[derive(Clone, Copy, Debug)]
enum PollCadence {
    Local,
    Peer,
}

impl PollCadence {
    fn interval(self, failed: bool) -> Duration {
        Duration::from_millis(match (self, failed) {
            (Self::Local, _) => 200,
            (Self::Peer, false) => 750,
            (Self::Peer, true) => 2500,
        })
    }
}

/// Start one view's subscription and route its receipts back to the source.
pub fn subscribe<S: DocumentSource>(
    source: S,
    documents: mpsc::SyncSender<S::Document>,
    results: mpsc::Receiver<Receipt>,
) {
    std::thread::spawn(move || route(source, documents, results));
}

fn route<S: DocumentSource>(
    source: S,
    documents: mpsc::SyncSender<S::Document>,
    results: mpsc::Receiver<Receipt>,
) {
    let instance = window_instance();
    let routes = Arc::new(Mutex::new(ReceiptRoutes::default()));
    let _local = start_source(
        source.clone(),
        documents.clone(),
        instance.clone(),
        &routes,
        PollCadence::Local,
    );

    // Discovery can block in the transport. Existing sources must still receive
    // presentation receipts while the next peer snapshot is outstanding.
    let (discovered, snapshots) = mpsc::sync_channel(1);
    let discovery = source.clone();
    std::thread::spawn(move || loop {
        if discovered.send(discovery.discover()).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_secs(3));
    });

    let mut peers = HashMap::<String, Arc<mpsc::Sender<Receipt>>>::new();
    loop {
        if let Ok(Ok(available)) = snapshots.try_recv() {
            {
                let mut table = routes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                table.expire(Instant::now());
                peers.retain(|node, worker| available.contains(node) || table.retains(worker));
            }
            for fingerprint in available {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    peers.entry(fingerprint.clone())
                {
                    if let Some(peer) = source.peer(fingerprint) {
                        entry.insert(start_source(
                            peer,
                            documents.clone(),
                            instance.clone(),
                            &routes,
                            PollCadence::Peer,
                        ));
                    }
                }
            }
        }
        match results.recv_timeout(Duration::from_millis(150)) {
            Ok(receipt) => {
                routes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .report(receipt, Instant::now());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn start_source<S: DocumentSource>(
    source: S,
    documents: mpsc::SyncSender<S::Document>,
    instance: String,
    routes: &Arc<Mutex<ReceiptRoutes>>,
    cadence: PollCadence,
) -> Arc<mpsc::Sender<Receipt>> {
    let (sender, receiver) = mpsc::channel();
    let sender = Arc::new(sender);
    let route = WorkerRoute {
        routes: Arc::downgrade(routes),
        sender: Arc::downgrade(&sender),
    };
    std::thread::spawn(move || serve(source, documents, receiver, cadence, &instance, &route));
    sender
}

fn window_instance() -> String {
    static NEXT_SUBSCRIBER: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let serial = NEXT_SUBSCRIBER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{time}-{serial}", std::process::id())
}

fn serve<S: DocumentSource>(
    source: S,
    documents: mpsc::SyncSender<S::Document>,
    results: mpsc::Receiver<Receipt>,
    poll_cadence: PollCadence,
    instance: &str,
    worker_route: &WorkerRoute,
) {
    let mut jobs = VecDeque::<DocumentJob<S::Document>>::new();
    let mut recent = VecDeque::new();
    loop {
        match results.try_recv() {
            Ok((request, outcome)) => {
                if let Some(job) = jobs.iter_mut().find(|job| {
                    job.request == request && matches!(job.state, DocumentState::Presenting)
                }) {
                    job.state = DocumentState::Receipt(outcome);
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => return,
            Err(mpsc::TryRecvError::Empty) => {}
        }

        let now = Instant::now();
        let mut closed = false;
        jobs.retain_mut(|job| match job.advance(&documents, now) {
            Progress::Active => true,
            Progress::Retired => {
                worker_route.release(&job.request);
                remember(&mut recent, job.request.clone());
                false
            }
            Progress::Closed => {
                closed = true;
                false
            }
        });
        if closed {
            return;
        }
        finish_next(&mut jobs, &mut recent, &source, instance, worker_route);

        let in_flight: Vec<_> = jobs.iter().map(|job| job.request.clone()).collect();
        let has_room = jobs.len() < MAX_IN_FLIGHT;
        let result = if has_room {
            source.poll_excluding(instance, &in_flight)
        } else {
            // Keep the window lease while both presentation slots are occupied.
            source.poll(instance)
        };
        let poll_failed = result.is_err();
        if let Some(request) = result
            .unwrap_or_default()
            .filter(|request| has_room && !in_flight.contains(request) && !recent.contains(request))
        {
            let deadline = Instant::now() + DELIVERY_TTL;
            if worker_route.register(&request, deadline) == Registration::Accepted {
                trace_request(&request.id, format_args!("dispatched via {poll_cadence:?}"));
                jobs.push_back(DocumentJob::start(&source, request, deadline));
            }
        }
        std::thread::sleep(poll_cadence.interval(poll_failed));
    }
}

#[cfg(test)]
mod tests {
    mod multiple_origins;
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct CommittedReceipt {
        event: DocumentRequest,
        finished: Arc<AtomicBool>,
        reads: Arc<AtomicU64>,
        attempts: mpsc::Sender<(String, Receipt)>,
    }

    impl DocumentSource for CommittedReceipt {
        type Document = DocumentRequest;

        fn poll(&self, _instance: &str) -> io::Result<Option<DocumentRequest>> {
            Ok((!self.finished.load(Ordering::SeqCst)).then(|| self.event.clone()))
        }

        fn finish(&self, instance: &str, receipt: Receipt) -> io::Result<()> {
            let already_committed = self.finished.swap(true, Ordering::SeqCst);
            self.attempts.send((instance.into(), receipt)).unwrap();
            if already_committed {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "lost response after committing the receipt",
                ))
            }
        }

        fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(request)
        }
    }

    #[test]
    fn retries_the_exact_committed_receipt_even_after_poll_stops_returning_it() {
        let (attempts, attempted) = mpsc::channel();
        let (documents, rendered) = mpsc::sync_channel(1);
        let (results, receipts) = mpsc::channel();
        let event = DocumentRequest {
            id: "lost-receipt".into(),
            uri: "remuda:///fixture.md".into(),
            origin: None,
        };
        let source = CommittedReceipt {
            event: event.clone(),
            finished: Arc::new(AtomicBool::new(false)),
            reads: Arc::new(AtomicU64::new(0)),
            attempts,
        };
        subscribe(source.clone(), documents, receipts);

        let timeout = Duration::from_secs(3);
        assert_eq!(rendered.recv_timeout(timeout).unwrap(), event);
        let expected = (event, Outcome::Displayed);
        results.send(expected.clone()).unwrap();
        let first = attempted.recv_timeout(timeout).unwrap();
        assert_eq!(first.1, expected);
        let retry = attempted
            .recv_timeout(timeout)
            .expect("an empty poll must not prevent retrying the committed receipt");
        assert_eq!(retry, first, "retry keeps the exact request and window");
        assert_eq!(source.reads.load(Ordering::SeqCst), 1);
        assert!(matches!(
            rendered.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[derive(Clone)]
    struct IndependentDocuments {
        events: [DocumentRequest; 2],
        released: Arc<Mutex<mpsc::Receiver<()>>>,
        reads: mpsc::Sender<String>,
        probes: mpsc::Sender<()>,
        finished: Arc<Mutex<Vec<Receipt>>>,
        receipts: mpsc::Sender<(String, Receipt)>,
    }

    impl DocumentSource for IndependentDocuments {
        type Document = DocumentRequest;

        fn poll(&self, instance: &str) -> io::Result<Option<DocumentRequest>> {
            self.poll_excluding(instance, &[])
        }

        fn poll_excluding(
            &self,
            _instance: &str,
            in_flight: &[DocumentRequest],
        ) -> io::Result<Option<DocumentRequest>> {
            let _ = self.probes.send(());
            let finished = self.finished.lock().unwrap();
            Ok(self
                .events
                .iter()
                .find(|event| {
                    !in_flight.contains(event)
                        && !finished.iter().any(|(finished, _)| finished == *event)
                })
                .cloned())
        }

        fn finish(&self, instance: &str, receipt: Receipt) -> io::Result<()> {
            self.finished.lock().unwrap().push(receipt.clone());
            self.receipts.send((instance.into(), receipt)).unwrap();
            Ok(())
        }

        fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome> {
            self.reads.send(request.id.clone()).unwrap();
            if request == self.events[0] && self.released.lock().unwrap().recv().is_err() {
                return Err(Outcome::ReadFailed);
            }
            Ok(request)
        }
    }

    fn event(id: &str) -> DocumentRequest {
        DocumentRequest {
            id: id.into(),
            uri: format!("remuda:///{id}.md"),
            origin: None,
        }
    }

    #[test]
    fn independent_reads_wait_for_render_capacity_and_confirm_their_own_receipts() {
        let (release, released) = mpsc::channel();
        let (reads, started) = mpsc::channel();
        let (probes, polled) = mpsc::channel();
        let (receipts, finished) = mpsc::channel();
        let (documents, rendered) = mpsc::sync_channel(1);
        let (results, reported) = mpsc::channel();
        let (first, second, existing) = (event("held"), event("ready"), event("existing"));
        documents.send(existing.clone()).unwrap();
        subscribe(
            IndependentDocuments {
                events: [first.clone(), second.clone()],
                released: Arc::new(Mutex::new(released)),
                reads,
                probes,
                finished: Arc::new(Mutex::new(Vec::new())),
                receipts,
            },
            documents,
            reported,
        );

        let timeout = Duration::from_secs(4);
        assert_eq!(started.recv_timeout(timeout).unwrap(), first.id);
        assert_eq!(
            started.recv_timeout(timeout).expect("B starts with A held"),
            second.id
        );
        // Leave the render queue occupied while the subscription advances.
        while polled.try_recv().is_ok() {}
        polled.recv_timeout(timeout).unwrap();
        polled.recv_timeout(timeout).unwrap();
        assert!(matches!(
            finished.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert_eq!(rendered.recv_timeout(timeout).unwrap(), existing);
        assert_eq!(rendered.recv_timeout(timeout).unwrap(), second);
        results.send((second.clone(), Outcome::Displayed)).unwrap();
        let (window, b_receipt) = finished.recv_timeout(timeout).unwrap();
        assert_eq!(b_receipt, (second, Outcome::Displayed));

        release.send(()).unwrap();
        assert_eq!(rendered.recv_timeout(timeout).unwrap(), first);
        results.send((first.clone(), Outcome::Displayed)).unwrap();
        assert_eq!(
            finished.recv_timeout(timeout).unwrap(),
            (window, (first, Outcome::Displayed))
        );
        assert!(matches!(started.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(matches!(
            rendered.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[derive(Clone)]
    struct IntermittentPeer {
        event: DocumentRequest,
        peer: bool,
        published: Arc<AtomicBool>,
        omit: Arc<AtomicBool>,
        discoveries: mpsc::Sender<bool>,
        attempts: mpsc::Sender<(bool, String, Receipt)>,
    }

    impl DocumentSource for IntermittentPeer {
        type Document = DocumentRequest;

        fn discover(&self) -> io::Result<Vec<String>> {
            let absent = self.omit.load(Ordering::SeqCst);
            self.discoveries.send(absent).ok();
            Ok(if absent {
                Vec::new()
            } else {
                vec!["m1".into()]
            })
        }

        fn peer(&self, fingerprint: String) -> Option<Self> {
            assert_eq!(fingerprint, "m1");
            Some(Self {
                peer: true,
                ..self.clone()
            })
        }

        fn poll(&self, _window: &str) -> io::Result<Option<DocumentRequest>> {
            Ok((self.peer && self.published.load(Ordering::SeqCst)).then(|| self.event.clone()))
        }

        fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome> {
            Ok(request)
        }

        fn finish(&self, window: &str, receipt: Receipt) -> io::Result<()> {
            self.attempts
                .send((self.peer, window.into(), receipt))
                .unwrap();
            if self.published.swap(false, Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "committed, response lost",
                ));
            }
            Ok(())
        }
    }

    #[test]
    fn receipt_goes_to_exact_original_source_after_peer_leaves_discovery() {
        let (discoveries, observed_discovery) = mpsc::channel();
        let (attempts, observed_finish) = mpsc::channel();
        let (view, shown) = mpsc::sync_channel(1);
        let (results, receipts) = mpsc::channel();
        let request = DocumentRequest {
            id: "discovery-loss".into(),
            uri: "remuda:///fixture/remote.md".into(),
            origin: Some(remuda_core::protocol::BrowserDocumentOrigin {
                node: "m1".into(),
                session: "publisher".into(),
                instance_id: "publisher-instance".into(),
            }),
        };
        let omit = Arc::new(AtomicBool::new(false));
        subscribe(
            IntermittentPeer {
                event: request.clone(),
                peer: false,
                published: Arc::new(AtomicBool::new(true)),
                omit: omit.clone(),
                discoveries,
                attempts,
            },
            view,
            receipts,
        );

        let timeout = Duration::from_secs(6);
        assert!(!observed_discovery.recv_timeout(timeout).unwrap());
        assert_eq!(shown.recv_timeout(timeout).unwrap(), request);
        omit.store(true, Ordering::SeqCst);
        assert!(observed_discovery.recv_timeout(timeout).unwrap());

        let displayed = (request, Outcome::Displayed);
        results.send(displayed.clone()).unwrap();
        let first = observed_finish.recv_timeout(Duration::from_secs(3)).expect(
            "the original peer must receive the displayed receipt even after an empty discovery",
        );
        assert!(first.0);
        assert_eq!(first.2, displayed);
        assert_eq!(observed_finish.recv_timeout(timeout).unwrap(), first);
    }
}
