//! Workspace catalog state and polling strategies, separate from window effects.
use crate::{cluster_status, peer_is_unique, Peer, Selection, Session, STALE_HELPER};
use remuda_core::session_identity::{
    observe_selection, SelectedSession, SessionAvailability, SnapshotFreshness,
};
use remuda_core::workspace_catalog::CatalogSnapshot;
use remuda_core::workspace_refresh::{RefreshCadence, RefreshLane, RefreshTicket};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::mpsc,
    time::{Duration, Instant},
};

pub(super) trait SessionCatalogSource: Send + Sync {
    fn sessions(&self) -> Result<Vec<Session>, String>;
    fn peers(&self) -> Result<Vec<Peer>, String>;
    fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String>;
}

pub(super) enum CatalogTarget {
    Sessions,
    SessionsSoon,
    Nodes,
    Peer(String),
}

#[derive(Clone, Copy)]
pub(super) struct CatalogInterest<'a> {
    pub(super) selected_peer: Option<&'a str>,
    pub(super) expanded: &'a HashSet<String>,
}

impl<'a> CatalogInterest<'a> {
    pub(super) fn new(selection: Option<&'a Selection>, expanded: &'a HashSet<String>) -> Self {
        Self {
            selected_peer: selection.and_then(|selection| selection.peer.as_deref()),
            expanded,
        }
    }

    fn includes(self, fingerprint: &str) -> bool {
        self.selected_peer == Some(fingerprint) || self.expanded.contains(fingerprint)
    }
}

pub(super) enum CatalogEffect {
    InvalidatePreview,
    ClearSelection,
    ReconcileSelection,
    PruneExpanded,
    StaleHelper,
    #[cfg(target_os = "ios")]
    ExpandPeer(String),
    #[cfg(target_os = "ios")]
    SuspendInput,
}

pub(super) trait CatalogCoordinator {
    fn refresh(
        &self,
        state: &mut CatalogState,
        target: CatalogTarget,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect>;

    fn tick(
        &self,
        state: &mut CatalogState,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect>;

    fn drain(
        &self,
        _state: &mut CatalogState,
        _interest: CatalogInterest<'_>,
    ) -> Vec<CatalogEffect> {
        Vec::new()
    }
}

/// A disconnected SSH workspace has no local or remote catalog to poll.
pub(super) struct DisconnectedCatalog;

impl CatalogCoordinator for DisconnectedCatalog {
    fn refresh(
        &self,
        _state: &mut CatalogState,
        _target: CatalogTarget,
        _interest: CatalogInterest<'_>,
        _now: Instant,
    ) -> Vec<CatalogEffect> {
        Vec::new()
    }

    fn tick(
        &self,
        _state: &mut CatalogState,
        _interest: CatalogInterest<'_>,
        _now: Instant,
    ) -> Vec<CatalogEffect> {
        Vec::new()
    }
}

pub(super) struct SplitCatalog<T>(pub(super) T);

impl<T: SessionCatalogSource + Clone + 'static> CatalogCoordinator for SplitCatalog<T> {
    fn refresh(
        &self,
        state: &mut CatalogState,
        target: CatalogTarget,
        interest: CatalogInterest<'_>,
        _now: Instant,
    ) -> Vec<CatalogEffect> {
        match target {
            CatalogTarget::Sessions => {
                state.refresh_sessions(&self.0);
                vec![CatalogEffect::InvalidatePreview]
            }
            CatalogTarget::SessionsSoon => {
                state.session_cadence.request_now();
                Vec::new()
            }
            CatalogTarget::Nodes => {
                let effect = if interest
                    .selected_peer
                    .is_some_and(|fp| !peer_is_unique(&state.peers, fp))
                {
                    CatalogEffect::ClearSelection
                } else {
                    CatalogEffect::InvalidatePreview
                };
                state.refresh_nodes(&self.0);
                vec![effect]
            }
            CatalogTarget::Peer(peer) => {
                state.queue_peer_refresh(&self.0, peer, true);
                Vec::new()
            }
        }
    }

    fn tick(
        &self,
        state: &mut CatalogState,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        if state
            .session_cadence
            .take(now, Duration::from_secs(5), false)
        {
            if let Some(ticket) = state.session_refresh.start_now() {
                state.load_sessions(&self.0, ticket);
            }
            if state.remote_active.is_none() {
                let visible: Vec<_> = state
                    .peers
                    .iter()
                    .filter(|peer| {
                        interest.includes(&peer.fingerprint)
                            && !state
                                .peer_status
                                .get(&peer.fingerprint)
                                .is_some_and(|status| {
                                    status.state == cluster_status::Reachability::Offline
                                })
                    })
                    .map(|peer| peer.fingerprint.clone())
                    .collect();
                for peer in visible {
                    state.queue_peer_refresh(&self.0, peer, false);
                }
            }
        }
        Vec::new()
    }

    fn drain(&self, state: &mut CatalogState, interest: CatalogInterest<'_>) -> Vec<CatalogEffect> {
        state.drain_split(&self.0, interest)
    }
}

type PeerJob = (RefreshTicket, Option<RefreshTicket>, String);
type RemoteResult = (PeerJob, Result<Vec<Session>, String>);

#[derive(Default)]
pub(super) struct PeerSessions {
    pub(super) rows: CatalogSnapshot<Session>,
    pub(super) loading: bool,
    pub(super) refresh: RefreshLane,
}

pub(super) struct CatalogState {
    pub(super) sessions: CatalogSnapshot<Session>,
    pub(super) loading: bool,
    pub(super) session_refresh: RefreshLane,
    pub(super) sender: mpsc::Sender<(RefreshTicket, Result<Vec<Session>, String>)>,
    results: mpsc::Receiver<(RefreshTicket, Result<Vec<Session>, String>)>,
    pub(super) peers: Vec<Peer>,
    pub(super) nodes_loading: bool,
    pub(super) nodes_error: bool,
    pub(super) node_refresh: RefreshLane,
    pub(super) nodes_sender: mpsc::Sender<(RefreshTicket, Result<Vec<Peer>, String>)>,
    nodes_results: mpsc::Receiver<(RefreshTicket, Result<Vec<Peer>, String>)>,
    pub(super) remote_sessions: HashMap<String, PeerSessions>,
    remote_active: Option<PeerJob>,
    remote_pending: VecDeque<PeerJob>,
    pub(super) remote_sender: mpsc::Sender<RemoteResult>,
    remote_results: mpsc::Receiver<RemoteResult>,
    pub(super) peer_status: HashMap<String, cluster_status::PeerStatus>,
    session_cadence: RefreshCadence<Instant>,
    #[cfg(target_os = "ios")]
    pub(super) paired: Option<crate::ipad_pairing::PairedWorkspace>,
}

impl CatalogState {
    pub(super) fn new() -> Self {
        let (sender, results) = mpsc::channel();
        let (nodes_sender, nodes_results) = mpsc::channel();
        let (remote_sender, remote_results) = mpsc::channel();
        Self {
            sessions: Default::default(),
            loading: false,
            session_refresh: RefreshLane::default(),
            sender,
            results,
            peers: vec![],
            nodes_loading: false,
            nodes_error: false,
            node_refresh: RefreshLane::default(),
            nodes_sender,
            nodes_results,
            remote_sessions: HashMap::new(),
            remote_active: None,
            remote_pending: VecDeque::new(),
            remote_sender,
            remote_results,
            peer_status: HashMap::new(),
            session_cadence: RefreshCadence::new(Instant::now()),
            #[cfg(target_os = "ios")]
            paired: None,
        }
    }

    pub(super) fn mouse_tracking(&self, selection: &Selection) -> bool {
        let SelectedSession::Current(index) = self.selection_state(selection) else {
            return false;
        };
        match selection.peer.as_ref() {
            Some(peer) => self
                .remote_sessions
                .get(peer)
                .and_then(|sessions| sessions.rows.get(index)),
            None => self.sessions.get(index),
        }
        .is_some_and(|row| row.mouse_tracking)
    }

    pub(super) fn selection_state(&self, s: &Selection) -> SelectedSession {
        let (rows, fresh) = if let Some(fp) = &s.peer {
            let Some(sessions) = self.remote_sessions.get(fp) else {
                return SelectedSession::Stale;
            };
            (
                sessions.rows.rows(),
                self.peer_current(fp) && !sessions.loading && sessions.rows.is_current(),
            )
        } else {
            (
                self.sessions.rows(),
                !self.loading && self.sessions.is_current(),
            )
        };
        observe_selection(
            if fresh {
                SnapshotFreshness::Fresh
            } else {
                SnapshotFreshness::Stale
            },
            rows.iter().map(|row| {
                (
                    row.name.as_str(),
                    row.instance_id.as_deref(),
                    SessionAvailability::from_flags(row.alive, row.unavailable),
                )
            }),
            &s.name,
            Some(&s.instance),
        )
    }

    fn refresh_nodes(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        self.remote_pending.clear();
        for sessions in self.remote_sessions.values_mut() {
            sessions.loading = false;
            sessions.rows.mark_stale();
            sessions.refresh.invalidate();
        }
        self.node_refresh.request();
        self.nodes_loading = true;
        self.launch_nodes(catalog);
    }
    fn launch_nodes(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        let Some(ticket) = self.node_refresh.start() else {
            return;
        };
        let sender = self.nodes_sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.peers();
            let _ = sender.send((ticket, result));
        });
    }
    pub(super) fn peer_current(&self, fingerprint: &str) -> bool {
        !self.nodes_loading && !self.nodes_error && peer_is_unique(&self.peers, fingerprint)
    }
    fn queue_peer_refresh(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        fp: String,
        foreground: bool,
    ) {
        if !self.peer_current(&fp) {
            return;
        }
        let sessions = self.remote_sessions.entry(fp.clone()).or_default();
        sessions.loading |= foreground;
        let ticket = sessions.refresh.request();
        self.remote_pending.retain(|(_, _, queued)| queued != &fp);
        self.remote_pending
            .push_back((ticket, self.node_refresh.latest(), fp));
        self.launch_peer(catalog);
    }
    fn take_peer_job(&mut self) -> Option<PeerJob> {
        if self.remote_active.is_some() {
            return None;
        }
        while let Some(job @ (ticket, directory, _)) = self.remote_pending.pop_front() {
            let fp = &job.2;
            if directory == self.node_refresh.latest() && self.peer_current(fp) {
                let Some(sessions) = self.remote_sessions.get_mut(fp) else {
                    continue;
                };
                if sessions.refresh.latest() != Some(ticket) {
                    continue;
                }
                if sessions.refresh.start() == Some(ticket) {
                    self.remote_active = Some(job.clone());
                    return Some(job);
                }
            } else if let Some(sessions) = self.remote_sessions.get_mut(fp) {
                sessions.refresh.invalidate();
                sessions.loading = false;
            }
        }
        None
    }
    fn launch_peer(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        let Some(job) = self.take_peer_job() else {
            return;
        };
        let sender = self.remote_sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.peer_sessions(&job.2);
            let _ = sender.send((job, result));
        });
    }
    fn refresh_sessions(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        self.session_refresh.request();
        self.loading = true;
        self.launch(catalog);
    }
    fn launch(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if let Some(ticket) = self.session_refresh.start() {
            self.load_sessions(catalog, ticket);
        }
    }
    fn load_sessions(
        &self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        ticket: RefreshTicket,
    ) {
        let sender = self.sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.sessions();
            let _ = sender.send((ticket, result));
        });
    }
    #[cfg(test)]
    pub(super) fn pause_peer_worker(&mut self) -> PeerJob {
        let placeholder = self.remote_active.get_or_insert_with(|| {
            let ticket = RefreshLane::default().start_now().unwrap();
            (ticket, None, "fixture-worker".into())
        });
        placeholder.clone()
    }
    #[cfg(test)]
    pub(super) fn start_test_peer_job(&mut self) -> PeerJob {
        self.remote_active = None;
        self.take_peer_job().unwrap()
    }
    #[cfg(test)]
    pub(super) fn peer_work_is_idle(&self) -> bool {
        self.remote_active.is_none() && self.remote_pending.is_empty()
    }
    fn drain_split(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        interest: CatalogInterest<'_>,
    ) -> Vec<CatalogEffect> {
        let mut effects = Vec::new();
        while let Ok((ticket, result)) = self.results.try_recv() {
            if self.session_refresh.complete(ticket) {
                self.loading = false;
                if self
                    .sessions
                    .observe(result)
                    .is_err_and(|error| error == STALE_HELPER)
                {
                    effects.push(CatalogEffect::StaleHelper);
                }
                if interest.selected_peer.is_none() {
                    effects.push(CatalogEffect::ReconcileSelection);
                }
            }
            self.launch(catalog);
        }
        while let Ok((ticket, result)) = self.nodes_results.try_recv() {
            if self.node_refresh.complete(ticket) {
                self.nodes_loading = false;
                match result {
                    Ok(peers) => {
                        self.peers = peers;
                        self.nodes_error = false;
                    }
                    Err(error) => {
                        if error == STALE_HELPER {
                            effects.push(CatalogEffect::StaleHelper);
                        }
                        self.nodes_error = true;
                    }
                }
                if !self.nodes_error {
                    if interest
                        .selected_peer
                        .is_some_and(|fp| !peer_is_unique(&self.peers, fp))
                    {
                        effects.push(CatalogEffect::ClearSelection);
                    }
                    effects.push(CatalogEffect::PruneExpanded);
                    let peers = &self.peers;
                    self.remote_sessions
                        .retain(|fp, _| peer_is_unique(peers, fp));
                    let expanded: Vec<_> = self
                        .peers
                        .iter()
                        .filter(|peer| interest.includes(&peer.fingerprint))
                        .map(|peer| peer.fingerprint.clone())
                        .collect();
                    for fp in expanded {
                        self.queue_peer_refresh(catalog, fp, true);
                    }
                }
            }
            self.launch_nodes(catalog);
        }
        while let Ok((job, result)) = self.remote_results.try_recv() {
            if self.remote_active.as_ref() != Some(&job) {
                continue;
            }
            self.remote_active = None;
            let (ticket, directory, fp) = job;
            let admitted = directory == self.node_refresh.latest() && self.peer_current(&fp);
            if let Some(sessions) = self.remote_sessions.get_mut(&fp) {
                let accepted = sessions.refresh.complete(ticket);
                if accepted && admitted {
                    sessions.loading = false;
                    if sessions
                        .rows
                        .observe(result)
                        .is_err_and(|error| error == STALE_HELPER)
                    {
                        effects.push(CatalogEffect::StaleHelper);
                    }
                    if interest.selected_peer == Some(fp.as_str()) {
                        effects.push(CatalogEffect::ReconcileSelection);
                    }
                }
            }
            self.launch_peer(catalog);
        }
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_catalog_policy_drives_refresh_and_tick_without_a_view() {
        let coordinator = SplitCatalog(crate::WorkerCatalog);
        let mut state = CatalogState::new();
        // An outstanding load leaves the new generation queued and prevents
        // this state-machine test from spawning another worker.
        let active = state.session_refresh.start_now().unwrap();
        let expanded = HashSet::new();
        let interest = CatalogInterest::new(None, &expanded);
        let now = Instant::now();
        let effects = coordinator.refresh(&mut state, CatalogTarget::Sessions, interest, now);
        assert!(matches!(
            effects.as_slice(),
            [CatalogEffect::InvalidatePreview]
        ));
        assert!(state.loading);
        let queued = state.session_refresh.latest().unwrap();
        assert_ne!(active, queued);
        assert_eq!(state.session_refresh.active(), Some(active));

        coordinator.refresh(&mut state, CatalogTarget::SessionsSoon, interest, now);
        coordinator.tick(&mut state, interest, now);
        assert_eq!(
            state.session_cadence.next(Duration::from_secs(5)),
            Some(now + Duration::from_secs(5))
        );
        assert_eq!(state.session_refresh.latest(), Some(queued));
    }
}
