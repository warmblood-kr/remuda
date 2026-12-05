//! A view reports successful presentation after its renderer delivers the frame.

use super::DELIVERY_TTL;
use remuda_core::protocol::{
    BrowserDocumentOutcome as Outcome, BrowserDocumentRequest as DocumentRequest,
};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Receipt = (DocumentRequest, Outcome);

const MAX_PENDING_RECEIPTS: usize = 16;

struct Dispatched {
    request: DocumentRequest,
    deadline: Instant,
}

#[derive(Default)]
struct ReceiptRetries {
    pending: VecDeque<(Receipt, Instant)>,
}

impl ReceiptRetries {
    fn can_dispatch(&self) -> bool {
        self.pending.len() < MAX_PENDING_RECEIPTS
    }

    fn record(&mut self, dispatched: &Dispatched, outcome: Outcome) {
        if self
            .pending
            .iter()
            .any(|((request, _), _)| *request == dispatched.request)
        {
            return;
        }
        self.pending
            .push_back(((dispatched.request.clone(), outcome), dispatched.deadline));
    }

    fn send_next(&mut self, source: &impl DocumentSource, instance: &str) {
        let now = Instant::now();
        self.pending.retain(|(_, deadline)| now < *deadline);
        let Some((receipt, deadline)) = self.pending.pop_front() else {
            return;
        };
        let id = &receipt.0.id;
        trace_request(id, format_args!("sending receipt {:?}", receipt.1));
        let result = source.finish(instance, receipt.clone());
        trace_request(
            id,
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
            self.pending.push_back((receipt, deadline));
        }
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
    let (local_results, local_receiver) = mpsc::channel();
    let local = source.clone();
    let local_documents = documents.clone();
    let local_instance = instance.clone();
    std::thread::spawn(move || {
        serve(
            local,
            local_documents,
            local_receiver,
            PollCadence::Local,
            &local_instance,
        )
    });

    let mut peers = HashMap::<String, mpsc::Sender<Receipt>>::new();
    let mut next_discovery = Instant::now();
    loop {
        if Instant::now() >= next_discovery {
            if let Ok(available) = source.discover() {
                peers.retain(|node, _| available.contains(node));
                for fingerprint in available {
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        peers.entry(fingerprint.clone())
                    {
                        if let Some(peer) = source.peer(fingerprint) {
                            let (sender, receiver) = mpsc::channel();
                            let documents = documents.clone();
                            let instance = instance.clone();
                            std::thread::spawn(move || {
                                serve(peer, documents, receiver, PollCadence::Peer, &instance)
                            });
                            entry.insert(sender);
                        }
                    }
                }
            }
            next_discovery = Instant::now() + Duration::from_secs(3);
        }
        match results.recv_timeout(Duration::from_millis(150)) {
            Ok(receipt) => {
                let route = receipt
                    .0
                    .origin
                    .as_ref()
                    .and_then(|origin| peers.get(&origin.node));
                let _ = route.unwrap_or(&local_results).send(receipt);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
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
) {
    let (load, requests) = mpsc::sync_channel::<DocumentRequest>(1);
    let (loaded, documents_loaded) = mpsc::sync_channel(1);
    let reader = source.clone();
    std::thread::spawn(move || {
        while let Ok(request) = requests.recv() {
            let result = reader.read(request.clone());
            if loaded.send((request, result)).is_err() {
                break;
            }
        }
    });
    let mut current: Option<Dispatched> = None;
    let mut receipts = ReceiptRetries::default();
    loop {
        match results.try_recv() {
            Ok((request, outcome)) => {
                if let Some(current) = current
                    .as_ref()
                    .filter(|current| current.request == request)
                {
                    receipts.record(current, outcome);
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => return,
            _ => {}
        }
        let result = source.poll(instance);
        let poll_failed = result.is_err();
        if let Some(request) = result.unwrap_or_default().filter(|request| {
            receipts.can_dispatch()
                && current
                    .as_ref()
                    .is_none_or(|current| &current.request != request)
        }) {
            trace_request(&request.id, format_args!("dispatched via {poll_cadence:?}"));
            let dispatched = Dispatched {
                request,
                deadline: Instant::now() + DELIVERY_TTL,
            };
            if load.try_send(dispatched.request.clone()).is_err() {
                receipts.record(&dispatched, Outcome::ReadFailed);
            }
            current = Some(dispatched);
        }
        while let Ok((request, result)) = documents_loaded.try_recv() {
            let Some(current) = current
                .as_ref()
                .filter(|current| current.request == request)
            else {
                continue;
            };
            trace_request(
                &request.id,
                format_args!("read {:?}", result.as_ref().map(|_| ())),
            );
            let failure = match result {
                Ok(document) => match documents.try_send(document) {
                    Ok(()) => None,
                    Err(mpsc::TrySendError::Disconnected(_)) => return,
                    Err(mpsc::TrySendError::Full(_)) => Some(Outcome::ReadFailed),
                },
                Err(error) => Some(error),
            };
            if let Some(outcome) = failure {
                receipts.record(current, outcome);
            }
        }
        receipts.send_next(&source, instance);
        std::thread::sleep(poll_cadence.interval(poll_failed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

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
}
