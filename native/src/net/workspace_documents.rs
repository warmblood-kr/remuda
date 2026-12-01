//! Document subscriptions shared by workspace views. A view reports successful
//! presentation only after its own renderer has delivered the frame.
use super::browser::{DocumentRequest, Operation, Outcome, Reply};
use remuda_core::protocol::{Request, Response, WorkspaceDocumentOp};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Receipt = (DocumentRequest, Outcome);

pub trait DocumentSource: Clone + Send + 'static {
    type Document: Send + 'static;

    fn send(&self, operation: &Operation) -> io::Result<Reply>;
    fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome>;

    fn discover(&self) -> io::Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn peer(&self, _fingerprint: String) -> Option<Self> {
        None
    }
}

#[derive(Clone, Copy)]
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
        let result = source.send(&Operation::Poll {
            instance: instance.clone(),
        });
        let poll_failed = result.is_err();
        let pending = match result {
            Ok(Reply::Event(Some(request))) => Some(request),
            _ => None,
        };
        if let Some(request) = &pending {
            if current.as_ref() != Some(request) {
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
            let _ = source.send(&Operation::Finish {
                instance: instance.clone(),
                request,
                outcome,
            });
        }
        std::thread::sleep(poll_cadence.interval(poll_failed));
    }
}

pub fn workspace_operation(operation: &Operation) -> io::Result<WorkspaceDocumentOp> {
    match operation {
        Operation::Poll { instance } => Ok(WorkspaceDocumentOp::Poll {
            instance: instance.clone(),
        }),
        Operation::Finish {
            instance,
            request,
            outcome,
        } => Ok(WorkspaceDocumentOp::Finish {
            instance: instance.clone(),
            request: request.clone(),
            outcome: *outcome,
        }),
        _ => Err(io::Error::other("unsupported document operation")),
    }
}

pub fn decode_reply(response: Response) -> io::Result<Reply> {
    match response {
        Response::Value(value) => serde_json::from_str(&value).map_err(io::Error::other),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::other("unexpected workspace document response")),
    }
}

pub fn daemon_request(socket: &Path, request: &Request) -> io::Result<Response> {
    crate::client::request_with_timeout(socket, request, Duration::from_secs(3))
}
