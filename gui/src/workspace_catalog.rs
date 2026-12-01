//! Workspace catalog state and polling strategies, separate from window effects.
use crate::{cluster_status, peer_is_unique, Peer, Selection, Session, STALE_HELPER};
use remuda_core::session_identity::{
    observe_selection, SelectedSession, SessionAvailability, SnapshotFreshness,
};
use remuda_core::workspace_catalog::CatalogSnapshot;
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
        now: Instant,
    ) -> Vec<CatalogEffect> {
        match target {
            CatalogTarget::Sessions => {
                state.refresh_sessions(&self.0);
                vec![CatalogEffect::InvalidatePreview]
            }
            CatalogTarget::SessionsSoon => {
                state.next_session_refresh = now;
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
        if now >= state.next_session_refresh {
            state.next_session_refresh = now + Duration::from_secs(5);
            if !state.busy {
                state.pending = true;
                state.launch(&self.0);
            }
            if !state.remote_busy {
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

type RemoteResult = (u64, u64, String, Result<Vec<Session>, String>);

#[derive(Default)]
pub(super) struct PeerSessions {
    pub(super) rows: CatalogSnapshot<Session>,
    pub(super) loading: bool,
    pub(super) generation: u64,
}

pub(super) struct CatalogState {
    pub(super) sessions: CatalogSnapshot<Session>,
    pub(super) loading: bool,
    pub(super) generation: u64,
    pub(super) busy: bool,
    pub(super) pending: bool,
    pub(super) sender: mpsc::Sender<(u64, Result<Vec<Session>, String>)>,
    results: mpsc::Receiver<(u64, Result<Vec<Session>, String>)>,
    pub(super) peers: Vec<Peer>,
    pub(super) nodes_loading: bool,
    pub(super) nodes_error: bool,
    pub(super) nodes_generation: u64,
    pub(super) nodes_busy: bool,
    pub(super) nodes_pending: bool,
    pub(super) nodes_sender: mpsc::Sender<(u64, Result<Vec<Peer>, String>)>,
    nodes_results: mpsc::Receiver<(u64, Result<Vec<Peer>, String>)>,
    pub(super) remote_sessions: HashMap<String, PeerSessions>,
    remote_generation: u64,
    pub(super) remote_busy: bool,
    pub(super) remote_pending: VecDeque<(u64, u64, String)>,
    pub(super) remote_sender: mpsc::Sender<RemoteResult>,
    remote_results: mpsc::Receiver<RemoteResult>,
    pub(super) peer_status: HashMap<String, cluster_status::PeerStatus>,
    next_session_refresh: Instant,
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
            generation: 0,
            busy: false,
            pending: false,
            sender,
            results,
            peers: vec![],
            nodes_loading: false,
            nodes_error: false,
            nodes_generation: 0,
            nodes_busy: false,
            nodes_pending: false,
            nodes_sender,
            nodes_results,
            remote_sessions: HashMap::new(),
            remote_generation: 0,
            remote_busy: false,
            remote_pending: VecDeque::new(),
            remote_sender,
            remote_results,
            peer_status: HashMap::new(),
            next_session_refresh: Instant::now() + Duration::from_secs(5),
            #[cfg(target_os = "ios")]
            paired: None,
        }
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
        }
        self.nodes_generation = self
            .nodes_generation
            .checked_add(1)
            .expect("generation exhausted");
        self.nodes_loading = true;
        self.nodes_pending = true;
        self.launch_nodes(catalog);
    }
    fn launch_nodes(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if self.nodes_busy || !self.nodes_pending {
            return;
        }
        self.nodes_busy = true;
        self.nodes_pending = false;
        let generation = self.nodes_generation;
        let sender = self.nodes_sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.peers();
            let _ = sender.send((generation, result));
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
        self.remote_generation = self
            .remote_generation
            .checked_add(1)
            .expect("generation exhausted");
        let sessions = self.remote_sessions.entry(fp.clone()).or_default();
        sessions.loading |= foreground;
        sessions.generation = self.remote_generation;
        self.remote_pending.retain(|(_, _, queued)| queued != &fp);
        self.remote_pending
            .push_back((self.remote_generation, self.nodes_generation, fp));
        self.launch_peer(catalog);
    }
    fn launch_peer(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if self.remote_busy {
            return;
        }
        let (generation, directory, fp) = loop {
            let Some((generation, directory, fp)) = self.remote_pending.pop_front() else {
                return;
            };
            if directory == self.nodes_generation && self.peer_current(&fp) {
                break (generation, directory, fp);
            }
        };
        self.remote_busy = true;
        let sender = self.remote_sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.peer_sessions(&fp);
            let _ = sender.send((generation, directory, fp, result));
        });
    }
    fn refresh_sessions(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("generation exhausted");
        self.loading = true;
        self.pending = true;
        self.launch(catalog);
    }
    fn launch(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if self.busy || !self.pending {
            return;
        }
        self.busy = true;
        self.pending = false;
        let generation = self.generation;
        let sender = self.sender.clone();
        let catalog = catalog.clone();
        std::thread::spawn(move || {
            let result = catalog.sessions();
            let _ = sender.send((generation, result));
        });
    }
    fn drain_split(
        &mut self,
        catalog: &(impl SessionCatalogSource + Clone + 'static),
        interest: CatalogInterest<'_>,
    ) -> Vec<CatalogEffect> {
        let mut effects = Vec::new();
        while let Ok((generation, result)) = self.results.try_recv() {
            self.busy = false;
            if generation == self.generation {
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
        while let Ok((generation, result)) = self.nodes_results.try_recv() {
            self.nodes_busy = false;
            if generation == self.nodes_generation {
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
        while let Ok((generation, directory, fp, result)) = self.remote_results.try_recv() {
            self.remote_busy = false;
            if directory == self.nodes_generation && self.peer_current(&fp) {
                if let Some(sessions) = self
                    .remote_sessions
                    .get_mut(&fp)
                    .filter(|state| state.generation == generation)
                {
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
        state.busy = true;
        let expanded = HashSet::new();
        let interest = CatalogInterest::new(None, &expanded);
        let now = Instant::now();
        let effects = coordinator.refresh(&mut state, CatalogTarget::Sessions, interest, now);
        assert!(matches!(
            effects.as_slice(),
            [CatalogEffect::InvalidatePreview]
        ));
        assert!(state.loading && state.pending);
        assert_eq!(state.generation, 1);

        coordinator.refresh(&mut state, CatalogTarget::SessionsSoon, interest, now);
        coordinator.tick(&mut state, interest, now);
        assert_eq!(state.next_session_refresh, now + Duration::from_secs(5));
        assert_eq!(state.generation, 1);
    }
}
