//! A cluster peer as a session-screen port: each request goes to the peer's
//! remote front over the pinned Noise channel, whose allowlist decides.
//! Peer I/O runs on background threads so a slow peer never stalls the screen.
use super::{KeyStream, SessionPort};
use crate::cluster::transport::peer_link::{NoiseLink, PeerLink};
use crate::session::preview::CaptureFailure;
use remuda_core::protocol::{Request, Response};
use remuda_core::session::identity::{
    observe_summary_selection, SelectedSession, SnapshotFreshness,
};
use remuda_core::workspace::refresh::{RefreshCadence, RefreshLane, SelectedRefresh};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Bounds one round trip to the peer.
const REMOTE_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// A submitted line may wait for its Return to land, as on the cluster tree.
const REMOTE_LINE_TIMEOUT: Duration = Duration::from_secs(8);
/// Gap between background reads of the list and the shown screen.
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How long the screen waits for a first answer before showing "waiting".
const FIRST_ANSWER_WAIT: Duration = Duration::from_millis(300);

type ScreenKey = (String, String, usize);
type CachedReply = Result<Response, Arc<io::Error>>;
type CachedScreen = (ScreenKey, CachedReply);

#[derive(Default)]
struct Cache {
    list: Option<CachedReply>,
    screen: Option<CachedScreen>,
    /// The requested (name, instance, scrollback) on this port's node.
    capture: SelectedRefresh<ScreenKey>,
    last_ok: Option<Instant>,
}

fn capture_refusal(list: &Response, name: &str, expected: &str) -> Option<io::Result<Response>> {
    let rows = match list {
        Response::Sessions(rows) => rows,
        Response::Busy | Response::RateLimited => return Some(Ok(list.clone())),
        _ => return Some(Err(io::Error::other(CaptureFailure::Unavailable))),
    };
    let failure =
        match observe_summary_selection(SnapshotFreshness::Fresh, rows, name, Some(expected)) {
            SelectedSession::Current(_) | SelectedSession::Ended(_) => return None,
            SelectedSession::Missing => CaptureFailure::Missing,
            SelectedSession::Unavailable(_) | SelectedSession::Stale => CaptureFailure::Unavailable,
            SelectedSession::Ambiguous(_) | SelectedSession::Unbound => {
                CaptureFailure::UnverifiedInstance
            }
            SelectedSession::Replaced => match rows.iter().find(|row| row.name == name) {
                Some(row) if row.unavailable => CaptureFailure::Unavailable,
                Some(row) if row.instance_id.is_none() => CaptureFailure::UnverifiedInstance,
                _ => CaptureFailure::Replaced,
            },
        };
    Some(Err(io::Error::other(failure)))
}

struct Shared {
    cache: Mutex<Cache>,
    changed: Condvar,
    stop: AtomicBool,
    view: Mutex<ViewCache>,
}

struct ViewCache {
    key: Option<ViewKey>,
    refresh: RefreshLane,
    cadence: RefreshCadence<Instant>,
    answer: Option<(Instant, remuda_core::workspace::session_view::SessionView)>,
}

impl Default for ViewCache {
    fn default() -> Self {
        Self {
            key: None,
            refresh: RefreshLane::default(),
            cadence: RefreshCadence::immediate(),
            answer: None,
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct ViewKey {
    width: u16,
    selected: Option<(String, String)>,
}
const VIEW_TTL: Duration = Duration::from_secs(2);
const VIEW_RETRY: Duration = Duration::from_millis(250);

pub struct RemotePort {
    link: Arc<dyn PeerLink>,
    shared: Arc<Shared>,
    lines: mpsc::Sender<Request>,
    replies: Mutex<mpsc::Receiver<io::Result<Response>>>,
    node: String,
}

impl RemotePort {
    /// Resolve NODE (label or fingerprint) to its admitted pin and address.
    pub fn system(node: &str) -> io::Result<Self> {
        let target = crate::cluster::membership::addressing::resolve_target(node, None)?;
        let local_static_private = crate::cluster::identity::load_static_private_key()?;
        Ok(Self::with_link(
            node,
            Arc::new(NoiseLink::new(local_static_private, target)),
        ))
    }

    pub fn with_link(node: &str, link: Arc<dyn PeerLink>) -> Self {
        let shared = Arc::new(Shared {
            cache: Mutex::new(Cache::default()),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
            view: Mutex::new(ViewCache::default()),
        });
        spawn_reader(link.clone(), shared.clone());
        let (lines, replies) = spawn_writer(link.clone());
        Self {
            link,
            shared,
            lines,
            replies: Mutex::new(replies),
            node: node.into(),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.shared
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The cached answer, waiting briefly for a first one.
    fn cached(&self, pick: impl Fn(&Cache) -> Option<CachedReply>) -> io::Result<Response> {
        let deadline = Instant::now() + FIRST_ANSWER_WAIT;
        let mut cache = self.cache();
        loop {
            if let Some(answer) = pick(&cache) {
                return answer.map_err(|error| io::Error::new(error.kind(), error));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::other(format!("waiting for node {}", self.node)));
            }
            cache = self
                .shared
                .changed
                .wait_timeout(cache, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }
}

impl Drop for RemotePort {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.changed.notify_all();
    }
}

fn spawn_reader(link: Arc<dyn PeerLink>, shared: Arc<Shared>) {
    std::thread::spawn(move || {
        while !shared.stop.load(Ordering::SeqCst) {
            let list = link.send(&Request::List, REMOTE_REQUEST_TIMEOUT);
            let work = {
                let mut cache = shared
                    .cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                cache.capture.start_now()
            };
            let screen = work.map(|(ticket, key)| {
                let request = Request::CaptureStyled {
                    name: key.0.clone(),
                    scrollback: key.2,
                };
                (ticket, key, link.send(&request, REMOTE_REQUEST_TIMEOUT))
            });
            let mut cache = shared
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if list.is_ok() {
                cache.last_ok = Some(Instant::now());
            }
            cache.list = Some(list.map_err(Arc::new));
            let wanted = screen.map(|(ticket, key, answer)| {
                if cache.capture.complete(ticket) == Some(&key) {
                    cache.screen = Some((key.clone(), answer.map_err(Arc::new)));
                }
                key
            });
            shared.changed.notify_all();
            // A target change also wakes a reader that is between captures.
            let _ = shared
                .changed
                .wait_timeout_while(cache, POLL_INTERVAL, |cache| {
                    cache.capture.target() == wanted.as_ref() && !shared.stop.load(Ordering::SeqCst)
                });
        }
    });
}

/// One line at a time, in order; the screen's input queue owns retries.
fn spawn_writer(
    link: Arc<dyn PeerLink>,
) -> (mpsc::Sender<Request>, mpsc::Receiver<io::Result<Response>>) {
    let (line_tx, line_rx) = mpsc::channel::<Request>();
    let (reply_tx, reply_rx) = mpsc::channel();
    std::thread::spawn(move || {
        for request in line_rx {
            if reply_tx
                .send(link.send(&request, REMOTE_LINE_TIMEOUT))
                .is_err()
            {
                return;
            }
        }
    });
    (line_tx, reply_rx)
}

/// A bounded, ordered stream of input to one exact remote session instance.
pub struct RemoteKeys {
    sender: mpsc::SyncSender<Vec<u8>>,
    failure: Arc<Mutex<Option<String>>>,
    stopped: Arc<AtomicBool>,
}

impl Drop for RemoteKeys {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
    }
}

impl KeyStream for RemoteKeys {
    fn keys(&self, bytes: &[u8]) -> io::Result<()> {
        self.check()?;
        if bytes.len() > crate::connection::gateway::MAX_REMOTE_INPUT_BATCH_BYTES {
            return Err(io::Error::other(
                "remote input exceeds the batch limit; nothing was queued",
            ));
        }
        if !bytes.is_empty() {
            self.sender.try_send(bytes.to_vec()).map_err(|error| {
                io::Error::other(format!("remote input could not be queued: {error}"))
            })?;
        }
        Ok(())
    }

    fn check(&self) -> io::Result<()> {
        match self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(error) => Err(io::Error::other(error.clone())),
            None => Ok(()),
        }
    }
}

fn remote_keys(
    link: Arc<dyn PeerLink>,
    name: String,
    instance_id: String,
) -> io::Result<RemoteKeys> {
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).map_err(|error| io::Error::other(error.to_string()))?;
    let client_id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    let (sender, receiver) = mpsc::sync_channel::<Vec<u8>>(128);
    let failure = Arc::new(Mutex::new(None));
    let stopped = Arc::new(AtomicBool::new(false));
    let worker_failure = failure.clone();
    let worker_stopped = stopped.clone();
    std::thread::spawn(move || {
        for (index, bytes) in receiver.into_iter().enumerate() {
            if worker_stopped.load(Ordering::SeqCst) {
                break;
            }
            let request = Request::Input {
                name: name.clone(),
                instance_id: instance_id.clone(),
                client_id: client_id.clone(),
                seq: index as u64 + 1,
                bytes,
            };
            let result = link.send(&request, REMOTE_LINE_TIMEOUT);
            if !matches!(result, Ok(Response::Ack { .. })) {
                let message = format!("remote input stopped ({result:?}); delivery may be uncertain; remaining keys discarded");
                *worker_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
                break;
            }
        }
    });
    Ok(RemoteKeys {
        sender,
        failure,
        stopped,
    })
}

impl SessionPort for RemotePort {
    type Keys = RemoteKeys;

    fn request(&self, request: &Request) -> io::Result<Response> {
        match request {
            Request::List => self.cached(|cache| cache.list.clone()),
            Request::CaptureStyled { .. } => Err(io::Error::other(
                "remote preview requires an exact instance",
            )),
            // One-shot user actions (close, new, resize) wait for their answer.
            other => self.link.send(other, REMOTE_REQUEST_TIMEOUT),
        }
    }

    fn hold(&self, _name: &str) -> io::Result<RemoteKeys> {
        Err(io::Error::other("remote input requires an exact instance"))
    }

    fn hold_instance(&self, name: &str, instance: Option<&str>) -> io::Result<RemoteKeys> {
        let expected = instance
            .filter(|id| !id.is_empty())
            .ok_or_else(|| io::Error::other("peer did not provide a session instance"))?;
        let Response::Sessions(rows) = self.request(&Request::List)? else {
            return Err(io::Error::other("peer did not return a session list"));
        };
        let current =
            crate::cluster::queries::pinned_instance(&rows, name).map_err(io::Error::other)?;
        if current != expected {
            return Err(io::Error::other("session instance changed; select again"));
        }
        remote_keys(self.link.clone(), name.to_owned(), expected.to_owned())
    }

    fn capture_instance(
        &self,
        name: &str,
        instance: Option<&str>,
        scrollback: usize,
    ) -> io::Result<Response> {
        let expected = instance
            .filter(|id| !id.is_empty())
            .ok_or_else(|| io::Error::other(CaptureFailure::UnverifiedInstance))?;
        if let Some(refused) = capture_refusal(&self.request(&Request::List)?, name, expected) {
            return refused;
        }
        let key = (name.to_owned(), expected.to_owned(), scrollback);
        {
            let mut cache = self.cache();
            if cache.capture.select(&key) {
                self.shared.changed.notify_all();
            }
        }
        self.cached(|cache| {
            // List can finish while this request waits. Consult the same
            // connection's newest observation under the frame cache lock.
            match cache.list.as_ref()? {
                Ok(list) => {
                    if let Some(refused) = capture_refusal(list, name, expected) {
                        return Some(refused.map_err(Arc::new));
                    }
                }
                Err(error) => return Some(Err(error.clone())),
            }
            let (read, answer) = cache.screen.as_ref()?;
            if read.0 != key.0 || read.1 != key.1 || (read.2 != key.2 && answer.is_err()) {
                return None;
            }
            Some(match answer {
                Ok(Response::StyledScreen {
                    instance_id: Some(id),
                    ..
                }) if id == expected => answer.clone(),
                Ok(Response::StyledScreen {
                    instance_id: None, ..
                }) => Err(Arc::new(io::Error::other(
                    CaptureFailure::UnverifiedInstance,
                ))),
                Ok(Response::StyledScreen { .. }) => {
                    Err(Arc::new(io::Error::other(CaptureFailure::Replaced)))
                }
                other => other.clone(),
            })
        })
    }

    fn resize_instance(
        &self,
        name: &str,
        instance: Option<&str>,
        size: remuda_core::session::agent::Size,
    ) -> io::Result<Response> {
        let instance_id = instance
            .filter(|instance| !instance.is_empty())
            .ok_or_else(|| io::Error::other("peer did not provide a session instance"))?;
        self.request(&Request::ResizeSession {
            name: name.to_owned(),
            instance_id: instance_id.to_owned(),
            size,
        })
    }

    fn session_list_view(
        &self,
        width: u16,
        selected: Option<(&str, &str)>,
    ) -> Option<remuda_core::workspace::session_view::SessionView> {
        let key = ViewKey {
            width,
            selected: selected.map(|(name, instance)| (name.into(), instance.into())),
        };
        let mut cache = self
            .shared
            .view
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.key.as_ref() != Some(&key) {
            cache.key = Some(key.clone());
            cache.refresh.invalidate();
            cache.cadence.request_now();
            cache.answer = None;
        }
        let now = Instant::now();
        let answer = cache
            .answer
            .as_ref()
            .filter(|(started, _)| now.duration_since(*started) < VIEW_TTL)
            .map(|(_, view)| view.clone());
        if cache.refresh.active().is_none() && cache.cadence.take(now, VIEW_RETRY, false) {
            let ticket = cache.refresh.start_now().expect("idle refresh lane");
            let shared = self.shared.clone();
            let link = self.link.clone();
            std::thread::spawn(move || {
                let response = link.send(
                    &Request::RenderedSessionList { width: key.width },
                    REMOTE_REQUEST_TIMEOUT,
                );
                let mut cache = shared
                    .view
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if cache.refresh.complete(ticket) {
                    cache.answer = match response {
                        Ok(Response::RenderedSessionList(view)) if now.elapsed() < VIEW_TTL => {
                            Some((now, view))
                        }
                        _ => None,
                    };
                }
            });
        }
        answer
    }

    fn probe(&self) -> io::Result<()> {
        let recent = self
            .cache()
            .last_ok
            .is_some_and(|at| at.elapsed() < Duration::from_secs(10));
        if recent {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "node {} is not answering",
                self.node
            )))
        }
    }

    fn probe_verdict(&self, _error: &io::Error) -> (bool, bool) {
        // An unreachable peer may come back; never declare it gone at once.
        (false, false)
    }

    fn label(&self) -> String {
        format!("node {}", self.node)
    }

    fn has_lua(&self) -> bool {
        false
    }

    fn restartable(&self) -> bool {
        false
    }

    fn remote_node(&self) -> Option<String> {
        Some(self.node.clone())
    }

    fn staleness(&self) -> Option<Duration> {
        Some(
            self.cache()
                .last_ok
                .map_or(Duration::MAX, |at| at.elapsed()),
        )
    }

    fn submit(&self, request: Request) -> io::Result<()> {
        self.lines
            .send(request)
            .map_err(|_| io::Error::other("remote line sender stopped"))
    }

    fn take_replies(&self) -> Vec<io::Result<Response>> {
        self.replies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .try_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer that answers List at once and stalls every write until released.
    #[derive(Default)]
    struct SlowPeer {
        release: Mutex<bool>,
        released: Condvar,
        sent: Mutex<Vec<Request>>,
    }

    impl PeerLink for SlowPeer {
        fn send(&self, request: &Request, _timeout: Duration) -> io::Result<Response> {
            self.sent.lock().unwrap().push(request.clone());
            match request {
                Request::List => Ok(Response::Sessions(vec![remuda_core::SessionSummary {
                    id: "id".into(),
                    name: "build".into(),
                    instance_id: Some("i".into()),
                    output_version: None,
                    alive: true,
                    idle: Duration::ZERO,
                    output_idle: None,
                    size: remuda_core::Size::new(80, 24),
                    attached: false,
                    human_idle: None,
                    mouse_tracking: false,
                    unavailable: false,
                    program_status: None,
                    program_title: None,
                    program_status_age_ms: None,
                    remote_input_disabled: false,
                    team: None,
                }])),
                Request::CaptureStyled { .. } => Ok(Response::Error("no such session".into())),
                _ => {
                    let release = self.release.lock().unwrap();
                    let _released = self.released.wait_while(release, |go| !*go).unwrap();
                    Ok(Response::Ack { duplicate: false })
                }
            }
        }
    }

    impl SlowPeer {
        fn release(&self) {
            *self.release.lock().unwrap() = true;
            self.released.notify_all();
        }
    }

    #[test]
    fn capture_wait_rechecks_the_newest_catalog_before_display() {
        struct Peer {
            next_list: Mutex<Option<mpsc::Receiver<()>>>,
            sent_list: AtomicBool,
        }
        impl PeerLink for Peer {
            fn send(&self, request: &Request, timeout: Duration) -> io::Result<Response> {
                match request {
                    Request::List => {
                        let mut reply = SlowPeer::default().send(request, timeout)?;
                        if self.sent_list.swap(true, Ordering::SeqCst) {
                            if let Some(release) = self.next_list.lock().unwrap().take() {
                                release.recv_timeout(Duration::from_secs(2)).unwrap();
                            }
                            let Response::Sessions(rows) = &mut reply else {
                                unreachable!();
                            };
                            rows[0].instance_id = Some("replacement".into());
                        }
                        Ok(reply)
                    }
                    Request::CaptureStyled { .. } => Ok(Response::StyledScreen {
                        rows: vec![],
                        instance_id: Some("i".into()),
                        output_version: Some(1),
                        wrapped: vec![],
                        scrollback_len: 0,
                        scrollback_total: 0,
                        cursor: remuda_core::session::agent::Cursor {
                            row: 0,
                            col: 0,
                            visible: false,
                        },
                    }),
                    other => panic!("unexpected request: {other:?}"),
                }
            }
        }

        let (release, next_list) = mpsc::channel();
        let port = Arc::new(RemotePort::with_link(
            "gateway",
            Arc::new(Peer {
                next_list: Mutex::new(Some(next_list)),
                sent_list: AtomicBool::new(false),
            }),
        ));
        let capture = {
            let port = port.clone();
            std::thread::spawn(move || port.capture_instance("build", Some("i"), 0))
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while port.cache().capture.target().is_none() {
            assert!(Instant::now() < deadline, "capture never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        release.send(()).unwrap();
        let result = capture.join().unwrap();
        assert!(
            matches!(result, Err(ref error) if crate::session::preview::CaptureFailure::from_io(error) == crate::session::preview::CaptureFailure::Replaced),
            "newer catalog must veto the old frame: {result:?}"
        );
    }

    #[test]
    fn cached_preview_never_crosses_same_name_instance_changes() {
        struct Peer(AtomicBool);
        impl PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> io::Result<Response> {
                let instance = if self.0.load(Ordering::SeqCst) {
                    "new"
                } else {
                    "old"
                };
                match request {
                    Request::List => Ok(Response::Sessions(vec![remuda_core::SessionSummary {
                        id: instance.into(),
                        name: "proof".into(),
                        instance_id: Some(instance.into()),
                        output_version: None,
                        alive: true,
                        idle: Duration::ZERO,
                        output_idle: None,
                        size: remuda_core::Size::new(80, 24),
                        attached: false,
                        human_idle: None,
                        mouse_tracking: false,
                        unavailable: false,
                        program_status: None,
                        program_title: None,
                        program_status_age_ms: None,
                        remote_input_disabled: false,
                        team: None,
                    }])),
                    Request::CaptureStyled { .. } => Ok(Response::StyledScreen {
                        rows: vec![],
                        instance_id: Some(instance.into()),
                        output_version: Some(1),
                        wrapped: vec![],
                        scrollback_len: 0,
                        scrollback_total: 0,
                        cursor: remuda_core::session::agent::Cursor {
                            row: 0,
                            col: 0,
                            visible: false,
                        },
                    }),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        let peer = Arc::new(Peer(AtomicBool::new(false)));
        let port = RemotePort::with_link("peer", peer.clone());
        assert!(
            matches!(port.capture_instance("proof", Some("old"), 0), Ok(Response::StyledScreen { instance_id: Some(id), .. }) if id == "old")
        );
        peer.0.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match port.capture_instance("proof", Some("new"), 0) {
                Ok(Response::StyledScreen {
                    instance_id: Some(id),
                    ..
                }) => {
                    assert_eq!(id, "new");
                    break;
                }
                Err(_) => {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => panic!("unexpected preview: {other:?}"),
            }
        }
    }

    #[test]
    fn stalled_view_never_blocks_the_base_list_and_old_peer_falls_back() {
        let peer = Arc::new(SlowPeer::default());
        let port = RemotePort::with_link("peer", peer.clone());
        let started = Instant::now();
        assert!(port.session_list_view(40, None).is_none());
        assert!(matches!(
            port.request(&Request::List),
            Ok(Response::Sessions(_))
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        peer.release();
        std::thread::sleep(Duration::from_millis(30));
        assert!(
            port.session_list_view(40, None).is_none(),
            "unsupported view keeps the plain list"
        );
    }

    #[test]
    fn stale_or_wrong_generation_views_are_not_exposed() {
        let peer = Arc::new(SlowPeer::default());
        let port = RemotePort::with_link("peer", peer.clone());
        let old = ViewKey {
            width: 40,
            selected: None,
        };
        {
            let mut cache = port.shared.view.lock().unwrap();
            cache.key = Some(old);
            cache.cadence = RefreshCadence::new(Instant::now());
            cache.answer = Some((
                Instant::now() - VIEW_TTL,
                remuda_core::workspace::session_view::SessionView::new(vec![], 1, vec![]),
            ));
        }
        assert!(
            port.session_list_view(40, None).is_none(),
            "expired view is discarded"
        );
        assert!(
            port.session_list_view(20, None).is_none(),
            "resizing drops the old view"
        );
        assert!(
            port.session_list_view(20, Some(("session", "new-instance")))
                .is_none(),
            "selection changes drop old views"
        );
        peer.release();
    }

    #[test]
    fn late_success_for_old_width_is_discarded_before_next_request() {
        struct Peer {
            started: AtomicBool,
            release: Mutex<bool>,
            gate: Condvar,
        }
        impl PeerLink for Peer {
            fn send(&self, request: &Request, _: Duration) -> io::Result<Response> {
                match request {
                    Request::List => Ok(Response::Sessions(vec![])),
                    Request::RenderedSessionList { width: 40 } => {
                        self.started.store(true, Ordering::SeqCst);
                        let release = self.release.lock().unwrap();
                        let _release = self.gate.wait_while(release, |ok| !*ok).unwrap();
                        Ok(Response::RenderedSessionList(
                            remuda_core::workspace::session_view::SessionView::new(
                                vec![],
                                1,
                                vec![],
                            ),
                        ))
                    }
                    Request::RenderedSessionList { .. } => Ok(Response::RenderedSessionList(
                        remuda_core::workspace::session_view::SessionView::new(vec![], 1, vec![]),
                    )),
                    _ => Ok(Response::Error("unsupported".into())),
                }
            }
        }
        let peer = Arc::new(Peer {
            started: AtomicBool::new(false),
            release: Mutex::new(false),
            gate: Condvar::new(),
        });
        let port = RemotePort::with_link("peer", peer.clone());
        assert!(port.session_list_view(40, None).is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !peer.started.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(port.session_list_view(20, None).is_none());
        *peer.release.lock().unwrap() = true;
        peer.gate.notify_all();
        while port.shared.view.lock().unwrap().refresh.active().is_some() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            port.shared.view.lock().unwrap().answer.is_none(),
            "old response must not be cached"
        );
        assert!(port.session_list_view(20, None).is_none());
        while port.session_list_view(20, None).is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_peer_takes_composed_lines_through_its_writer() {
        let peer = Arc::new(SlowPeer::default());
        let port = RemotePort::with_link("peer", peer.clone());
        assert!(port.accepts_lines());
        assert_eq!(port.remote_node().as_deref(), Some("peer"));
        peer.release();
    }

    #[test]
    fn reads_come_from_the_background_cache() {
        let peer = Arc::new(SlowPeer::default());
        let port = RemotePort::with_link("peer", peer.clone());
        assert!(matches!(
            port.request(&Request::List),
            Ok(Response::Sessions(_))
        ));
        assert!(port.probe().is_ok());
        peer.release();
    }

    #[test]
    fn a_stalled_line_never_blocks_the_screen() {
        let peer = Arc::new(SlowPeer::default());
        let port = RemotePort::with_link("peer", peer.clone());
        let line = Request::InputLine {
            name: "build".into(),
            instance_id: "i".into(),
            client_id: "0".repeat(32),
            seq: 1,
            bytes: b"make\r".to_vec(),
        };
        let started = Instant::now();
        port.submit(line).unwrap();
        assert!(port.take_replies().is_empty());
        assert!(matches!(
            port.request(&Request::List),
            Ok(Response::Sessions(_))
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "screen kept going"
        );
        peer.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut replies = Vec::new();
        while replies.is_empty() && Instant::now() < deadline {
            replies = port.take_replies();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            replies[..],
            [Ok(Response::Ack { duplicate: false })]
        ));
    }

    #[test]
    fn the_shown_screen_is_read_for_the_session_asked_for() {
        let peer = Arc::new(SlowPeer::default());
        let port = RemotePort::with_link("peer", peer.clone());
        let answer = port.capture_instance("build", Some("i"), 0);
        assert!(matches!(answer, Ok(Response::Error(reason)) if reason == "no such session"));
        assert!(peer.sent.lock().unwrap().iter().any(|request| matches!(
            request,
            Request::CaptureStyled { name, scrollback: 0 } if name == "build"
        )));
        peer.release();
    }
}
