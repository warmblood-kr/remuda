use super::super::*;
use remuda_core::protocol::BrowserDocumentOrigin;
use std::sync::atomic::{AtomicBool, AtomicUsize};

#[derive(Clone)]
struct Workspace {
    peer: Option<usize>,
    discovery_calls: Arc<AtomicUsize>,
    discovery_held: mpsc::Sender<()>,
    resume_discovery: Arc<Mutex<mpsc::Receiver<()>>>,
    online: Arc<AtomicBool>,
    finished: Arc<[AtomicBool; 2]>,
    attempts: mpsc::Sender<(usize, String, Receipt)>,
}

fn publication(peer: usize) -> DocumentRequest {
    DocumentRequest {
        id: "same-id".into(),
        uri: "remuda:///fixture/same.md".into(),
        origin: Some(BrowserDocumentOrigin {
            node: format!("node-{peer}"),
            session: "publisher".into(),
            instance_id: "publisher-instance".into(),
        }),
    }
}

impl DocumentSource for Workspace {
    type Document = DocumentRequest;

    fn discover(&self) -> io::Result<Vec<String>> {
        let call = self.discovery_calls.fetch_add(1, Ordering::SeqCst);
        if call == 1 {
            self.discovery_held.send(()).unwrap();
            if self.resume_discovery.lock().unwrap().recv().is_err() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            return Ok(vec!["0".into()]);
        }
        Ok(vec!["0".into(), "1".into()])
    }

    fn peer(&self, fingerprint: String) -> Option<Self> {
        Some(Self {
            peer: Some(fingerprint.parse().unwrap()),
            ..self.clone()
        })
    }

    fn poll(&self, _: &str) -> io::Result<Option<DocumentRequest>> {
        Ok(self
            .peer
            .filter(|&peer| !self.finished[peer].load(Ordering::SeqCst))
            .map(publication))
    }

    fn read(&self, request: DocumentRequest) -> Result<Self::Document, Outcome> {
        assert_eq!(request, publication(self.peer.unwrap()));
        Ok(request)
    }

    fn finish(&self, window: &str, receipt: Receipt) -> io::Result<()> {
        let peer = self.peer.unwrap();
        assert_eq!(receipt.0, publication(peer));
        self.attempts.send((peer, window.into(), receipt)).unwrap();
        if peer == 1 && !self.online.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        self.finished[peer].store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn independent_presentations_return_exact_receipts_during_slow_discovery() {
    let (discovery_held, started) = mpsc::channel();
    let (resume, resume_discovery) = mpsc::channel();
    let (attempts, observed) = mpsc::channel();
    let (documents, previews) = mpsc::sync_channel(2);
    let (presented, receipts) = mpsc::channel();
    let online = Arc::new(AtomicBool::new(false));
    subscribe(
        Workspace {
            peer: None,
            discovery_calls: Arc::default(),
            discovery_held,
            resume_discovery: Arc::new(Mutex::new(resume_discovery)),
            online: online.clone(),
            finished: Arc::default(),
            attempts,
        },
        documents,
        receipts,
    );

    let timeout = Duration::from_secs(5);
    let a = previews.recv_timeout(timeout).unwrap();
    let b = previews.recv_timeout(timeout).unwrap();
    assert!(
        a == publication(0) && b == publication(1) || a == publication(1) && b == publication(0)
    );
    started.recv_timeout(timeout).unwrap();
    assert_eq!(observed.try_recv(), Err(mpsc::TryRecvError::Empty));
    assert_eq!(previews.try_recv(), Err(mpsc::TryRecvError::Empty));

    let healthy = (publication(0), Outcome::Displayed);
    presented.send(healthy.clone()).unwrap();
    let (peer, window, receipt) = observed
        .recv_timeout(Duration::from_secs(2))
        .expect("the healthy source receives a painted receipt while discovery is still blocked");
    assert_eq!((peer, receipt), (0, healthy.clone()));

    let intermittent = (publication(1), Outcome::Displayed);
    presented.send(intermittent.clone()).unwrap();
    assert_eq!(
        observed.recv_timeout(timeout).unwrap(),
        (1, window.clone(), intermittent.clone())
    );
    resume.send(()).unwrap();
    presented.send(healthy).unwrap();
    online.store(true, Ordering::SeqCst);
    assert_eq!(
        observed.recv_timeout(timeout).unwrap(),
        (1, window, intermittent)
    );
    assert_eq!(previews.try_recv(), Err(mpsc::TryRecvError::Empty));
}
