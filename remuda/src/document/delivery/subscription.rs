//! A view reports successful presentation after its renderer delivers the frame.

use remuda_core::protocol::{
    BrowserDocumentOutcome as Outcome, BrowserDocumentRequest as DocumentRequest,
};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Receipt = (DocumentRequest, Outcome);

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
    let (local_results, local_receiver) = mpsc::channel();
    let local = source.clone();
    let local_documents = documents.clone();
    std::thread::spawn(move || serve(local, local_documents, local_receiver, PollCadence::Local));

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
                            std::thread::spawn(move || {
                                serve(peer, documents, receiver, PollCadence::Peer)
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

fn serve<S: DocumentSource>(
    source: S,
    documents: mpsc::SyncSender<S::Document>,
    results: mpsc::Receiver<Receipt>,
    poll_cadence: PollCadence,
) {
    static NEXT_SUBSCRIBER: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let serial = NEXT_SUBSCRIBER.fetch_add(1, Ordering::Relaxed);
    let instance = format!("{}-{time}-{serial}", std::process::id());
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
    let mut current = None;
    let mut outcome = None;
    loop {
        match results.try_recv() {
            Ok((request, receipt)) if current.as_ref() == Some(&request) => outcome = Some(receipt),
            Err(mpsc::TryRecvError::Disconnected) => return,
            _ => {}
        }
        let result = source.poll(&instance);
        let poll_failed = result.is_err();
        let pending = result.unwrap_or_default();
        if let Some(request) = &pending {
            if current.as_ref() != Some(request) {
                trace_request(&request.id, format_args!("dispatched via {poll_cadence:?}"));
                current = Some(request.clone());
                outcome = load
                    .try_send(request.clone())
                    .err()
                    .map(|_| Outcome::ReadFailed);
            }
        }
        while let Ok((request, result)) = documents_loaded.try_recv() {
            if current.as_ref() != Some(&request) {
                continue;
            }
            trace_request(
                &request.id,
                format_args!("read {:?}", result.as_ref().map(|_| ())),
            );
            match result {
                Ok(document) => match documents.try_send(document) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => return,
                    Err(mpsc::TrySendError::Full(_)) => outcome = Some(Outcome::ReadFailed),
                },
                Err(error) => outcome = Some(error),
            }
        }
        if let (Some(request), Some(outcome)) = (pending, outcome) {
            let id = request.id.clone();
            trace_request(&id, format_args!("sending receipt {outcome:?}"));
            let receipt = source.finish(&instance, (request, outcome));
            trace_request(
                &id,
                format_args!("receipt {:?}", receipt.map_err(|err| err.kind())),
            );
        }
        std::thread::sleep(poll_cadence.interval(poll_failed));
    }
}
