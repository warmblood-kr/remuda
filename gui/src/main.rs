use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, SharedString, Window, WindowBounds,
    WindowOptions,
};
use remuda_core::session_identity::{
    observe_selection, SelectedSession, SessionAvailability, SnapshotFreshness,
};
use remuda_native::node_status::{Node as StatusNode, Status as NodeMetricsStatus};
use remuda_native::remote_front::WorkspacePeerInfo as Peer;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::{mpsc, Arc},
    time::{Duration, Instant, SystemTime},
};

mod browser;
mod browser_media;
mod clipboard_image;
mod cluster_status;
mod document_split;
#[allow(dead_code)]
mod input_helper;
#[cfg(target_os = "ios")]
mod ios_viewport;
#[cfg(target_os = "ios")]
mod ipad_pairing;
mod line_input;
mod live_session;
#[cfg(target_os = "macos")]
mod macos_lifecycle;
#[cfg(any(target_os = "macos", windows))]
mod native_document;
mod preview;
mod terminal_view;
mod workspace_platform;
use terminal_view::Screen;
use workspace_platform::WorkspacePlatform;
#[cfg(target_os = "macos")]
mod macos_icon;
mod provider;
mod session_tree;
mod ssh_workspace;
use ssh_workspace::SshWorkspace;
#[cfg(any(target_os = "macos", windows))]
mod tray;
#[cfg(windows)]
mod windows_icon;
#[cfg(windows)]
mod windows_input;

const WORKER_ABI: &str = "--remuda-gui-worker-abi-1";
gpui_kit::assets::icon_assets!(
    WorkspaceIcons,
    [
        Mic,
        Square,
        ChevronDown,
        ChevronRight,
        Close,
        Database,
        Download,
        File,
        FileCode,
        FileImage,
        FileText,
        Folder,
        Maximize,
        MessageSquare,
        Minimize,
        RefreshCw,
        Image,
        ZoomIn,
    ]
);

const PREVIEW_ABI: &str = "--remuda-gui-preview-abi-2";
const STALE_HELPER: &str = "GUI helper version changed; restart the GUI";

#[derive(Serialize, Deserialize)]
struct WorkerReply<T> {
    abi: String,
    payload: T,
}

fn write_worker_reply<T: Serialize>(payload: &T, tagged: bool) -> i32 {
    write_worker_reply_with_abi(payload, tagged.then_some(WORKER_ABI))
}

fn write_worker_reply_with_abi<T: Serialize>(payload: &T, abi: Option<&str>) -> i32 {
    let result = if let Some(abi) = abi {
        serde_json::to_writer(
            std::io::stdout(),
            &WorkerReply {
                abi: abi.to_owned(),
                payload,
            },
        )
    } else {
        serde_json::to_writer(std::io::stdout(), payload)
    };
    i32::from(result.is_err())
}

fn read_worker_reply<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    read_worker_reply_with_abi(bytes, WORKER_ABI)
}

fn read_worker_reply_with_abi<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    abi: &str,
) -> Result<T, String> {
    let reply: WorkerReply<T> =
        serde_json::from_slice(bytes).map_err(|_| STALE_HELPER.to_string())?;
    if reply.abi != abi {
        return Err(STALE_HELPER.to_string());
    }
    Ok(reply.payload)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Session {
    name: String,
    instance_id: Option<String>,
    alive: bool,
    unavailable: bool,
    #[serde(default)]
    decoration: Option<SessionDecoration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    leader: Option<remuda_core::registry::TeamLeader>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SessionDecoration {
    glyph: String,
    detail: String,
}

fn session_team_decoration(team: &remuda_core::registry::SessionTeam) -> Option<SessionDecoration> {
    let detail = [team.agent_kind.as_deref(), team.model.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    (!detail.is_empty()).then(|| SessionDecoration {
        glyph: "●".into(),
        detail,
    })
}

fn session_rows(
    rows: Vec<remuda_core::SessionSummary>,
    view: Option<remuda_core::session_view::SessionView>,
) -> Vec<Session> {
    let view = view.filter(|view| view.validate().is_ok());
    rows.into_iter()
        .map(|row| {
            let team = row.team.filter(|team| team.validate().is_ok());
            let decoration = row.instance_id.as_ref().and_then(|instance| {
                let entry = view
                    .as_ref()?
                    .entries()
                    .iter()
                    .find(|entry| entry.name == row.name && &entry.instance_id == instance)?;
                let line = entry.plain_line(0)?;
                let line = line.trim_start();
                let (glyph, name_and_detail) = ["🏇", "○", "●", "!"]
                    .into_iter()
                    .find_map(|glyph| {
                        line.strip_prefix(glyph).and_then(|rest| {
                            let rest = rest.trim_start();
                            rest.strip_prefix(&row.name)
                                .filter(|suffix| suffix.is_empty() || suffix.starts_with(' '))
                                .map(|_| (glyph, rest))
                        })
                    })
                    .unwrap_or(("●", line));
                let mut detail = name_and_detail
                    .strip_prefix(&row.name)?
                    .trim()
                    .trim_start_matches('·')
                    .trim()
                    .to_owned();
                for line in (1..entry.lines.len()).filter_map(|i| entry.plain_line(i)) {
                    if !line.trim().is_empty() {
                        if !detail.is_empty() {
                            detail.push_str(" · ");
                        }
                        detail.push_str(line.trim());
                    }
                }
                Some(SessionDecoration {
                    glyph: glyph.into(),
                    detail,
                })
            });
            let decoration = decoration
                .filter(|value| !value.detail.is_empty() || value.glyph != "●")
                .or_else(|| team.as_ref().and_then(session_team_decoration));
            Session {
                name: row.name,
                instance_id: row.instance_id,
                alive: row.alive,
                unavailable: row.unavailable,
                decoration,
                leader: team.and_then(|team| team.leader),
            }
        })
        .collect()
}

const SESSION_VIEW_WIDTH: u16 = remuda_native::net::join::CLIENT_SESSION_VIEW_WIDTH;

trait SessionCatalogSource: Send + Sync {
    fn sessions(&self) -> Result<Vec<Session>, String>;
    fn peers(&self) -> Result<Vec<Peer>, String>;
    fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String>;
}

enum CatalogTarget {
    Sessions,
    SessionsSoon,
    Nodes,
    Peer(String),
}

trait CatalogCoordinator {
    fn refresh(&self, gui: &mut LocalGui, target: CatalogTarget);

    fn tick(&self, gui: &mut LocalGui, now: Instant);

    fn drain(&self, _gui: &mut LocalGui) {}
}

struct SplitCatalog<T>(T);

impl<T: SessionCatalogSource + Clone + 'static> CatalogCoordinator for SplitCatalog<T> {
    fn refresh(&self, gui: &mut LocalGui, target: CatalogTarget) {
        match target {
            CatalogTarget::Sessions => gui.refresh_split_sessions(&self.0),
            CatalogTarget::SessionsSoon => gui.next_session_refresh = Instant::now(),
            CatalogTarget::Nodes => gui.refresh_split_nodes(&self.0),
            CatalogTarget::Peer(peer) => gui.queue_peer_refresh(&self.0, peer, true),
        }
    }

    fn tick(&self, gui: &mut LocalGui, now: Instant) {
        if now < gui.next_session_refresh {
            return;
        }
        gui.next_session_refresh = now + Duration::from_secs(5);
        if !gui.busy {
            gui.pending = true;
            gui.launch(&self.0);
        }
        if !gui.remote_busy {
            let selected_peer = gui.selection.as_ref().and_then(|s| s.peer.as_ref());
            let visible: Vec<_> = gui
                .peers
                .iter()
                .filter(|p| {
                    (gui.expanded_peers.contains(&p.fingerprint)
                        || selected_peer == Some(&p.fingerprint))
                        && !gui
                            .peer_status
                            .get(&p.fingerprint)
                            .is_some_and(|s| s.state == cluster_status::Reachability::Offline)
                })
                .map(|p| p.fingerprint.clone())
                .collect();
            for peer in visible {
                gui.queue_peer_refresh(&self.0, peer, false);
            }
        }
    }

    fn drain(&self, gui: &mut LocalGui) {
        gui.drain_split_catalog(&self.0);
    }
}

#[derive(Clone)]
struct WorkerCatalog;

impl WorkerCatalog {
    fn fetch<T: serde::de::DeserializeOwned>(
        path: std::path::PathBuf,
        args: &[&str],
    ) -> Result<T, String> {
        provider::output(&path, args, provider::TIMEOUT).and_then(|bytes| read_worker_reply(&bytes))
    }
}

impl SessionCatalogSource for WorkerCatalog {
    fn sessions(&self) -> Result<Vec<Session>, String> {
        #[cfg(test)]
        let path = std::env::var_os("REMUDA_GUI_ACCEPTANCE_WORKER")
            .map(std::path::PathBuf::from)
            .map(Ok)
            .unwrap_or_else(std::env::current_exe);
        #[cfg(not(test))]
        let path = std::env::current_exe();
        Self::fetch(
            path.map_err(|error| error.to_string())?,
            &["--internal-list-worker", WORKER_ABI],
        )
    }

    fn peers(&self) -> Result<Vec<Peer>, String> {
        let path = std::env::current_exe().map_err(|error| error.to_string())?;
        Self::fetch(path, &["--internal-nodes-worker", WORKER_ABI])
    }

    fn peer_sessions(&self, peer: &str) -> Result<Vec<Session>, String> {
        let path = std::env::current_exe().map_err(|error| error.to_string())?;
        Self::fetch(path, &["--internal-peer-worker", peer, WORKER_ABI])
    }
}

fn worker_deadline() {
    std::thread::spawn(|| {
        std::thread::sleep(provider::TIMEOUT);
        std::process::exit(124);
    });
}

// This worker makes only a List request. Its own deadline survives GUI exit,
// including when native IPC setup stalls before the client's read timeout.
fn worker(tagged: bool) -> i32 {
    worker_deadline();
    let path = remuda_native::daemon::socket_path("default");
    let rows = match remuda_native::client::request(&path, &remuda_core::protocol::Request::List) {
        Ok(remuda_core::protocol::Response::Sessions(rows)) => rows,
        _ => return 1,
    };
    let view = match remuda_native::client::request_with_timeout(
        &path,
        &remuda_core::protocol::Request::RenderedSessionList {
            width: SESSION_VIEW_WIDTH,
        },
        Duration::from_secs(2),
    ) {
        Ok(remuda_core::protocol::Response::RenderedSessionList(view)) => Some(view),
        _ => None,
    };
    write_worker_reply(&session_rows(rows, view), tagged)
}

fn peer_is_unique(peers: &[Peer], fingerprint: &str) -> bool {
    !fingerprint.is_empty()
        && peers
            .iter()
            .filter(|p| p.fingerprint == fingerprint)
            .count()
            == 1
        && peers
            .iter()
            .any(|p| p.fingerprint == fingerprint && p.admitted)
}

// A fingerprint is resolved again immediately before the authenticated request.
fn peer_worker(fingerprint: &str, tagged: bool) -> i32 {
    use remuda_core::protocol::{Request, Response};
    use remuda_native::{
        cluster,
        cluster_api::{resolve_call, ResolvedCall},
        net::cluster_client::ClusterClient,
    };
    worker_deadline();
    let list = || -> Result<Vec<Session>, ()> {
        if !peer_is_unique(&discover_peers().map_err(|_| ())?, fingerprint) {
            return Err(());
        }
        let ResolvedCall::Remote {
            fingerprint: resolved,
            address,
            pinned_static_key,
        } = resolve_call(fingerprint, None).map_err(|_| ())?
        else {
            return Err(());
        };
        if resolved != fingerprint {
            return Err(());
        }
        let private = cluster::identity::load_static_private_key().map_err(|_| ())?;
        let Response::Sessions(rows) = ClusterClient::system()
            .request(address, &pinned_static_key, &private, &Request::List)
            .map_err(|_| ())?
        else {
            return Err(());
        };
        let view = match ClusterClient::system().request(
            address,
            &pinned_static_key,
            &private,
            &Request::RenderedSessionList {
                width: SESSION_VIEW_WIDTH,
            },
        ) {
            Ok(Response::RenderedSessionList(view)) => Some(view),
            _ => None,
        };
        if !peer_is_unique(&discover_peers().map_err(|_| ())?, fingerprint) {
            return Err(());
        }
        Ok(session_rows(rows, view))
    };
    match list() {
        Ok(rows) => write_worker_reply(&rows, tagged),
        Err(()) => 1,
    }
}

// A missing cluster is the normal local-only case; other errors are not.
fn discover_peers() -> std::io::Result<Vec<Peer>> {
    remuda_native::cluster::snapshot().map(peers_from_snapshot)
}

fn peers_from_snapshot(snapshot: Option<remuda_native::cluster::ClusterSnapshot>) -> Vec<Peer> {
    snapshot.map(Peer::from_snapshot).unwrap_or_default()
}

fn node_status_worker(peer: Option<String>) -> i32 {
    worker_deadline();
    let node = peer.map_or_else(
        || StatusNode::Local(remuda_native::daemon::socket_path("default")),
        StatusNode::Peer,
    );
    match node.request() {
        Ok(sample) => write_worker_reply(&sample, true),
        Err(_) => 1,
    }
}

fn fetch_node_status(
    node: StatusNode,
) -> std::io::Result<Option<remuda_core::protocol::NodeMetrics>> {
    #[cfg(test)]
    let path = std::env::var_os("REMUDA_GUI_ACCEPTANCE_WORKER")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)?;
    #[cfg(not(test))]
    let path = std::env::current_exe()?;
    let mut args = vec!["--internal-status-worker", WORKER_ABI];
    if let StatusNode::Peer(fp) = &node {
        args.push(fp);
    }
    let bytes = provider::output(&path, &args, provider::TIMEOUT).map_err(std::io::Error::other)?;
    read_worker_reply(&bytes).map_err(std::io::Error::other)
}

fn nodes_worker(tagged: bool) -> i32 {
    worker_deadline();
    match discover_peers() {
        Ok(rows) => write_worker_reply(&rows, tagged),
        Err(_) => 1,
    }
}

fn label(value: &str) -> String {
    let mut text = String::from("\"");
    for ch in value.chars() {
        if ch == '\\' || ch == '"' {
            text.push('\\');
            text.push(ch);
        } else if ch.is_control() || remuda_core::protocol::is_secret_prompt_format_or_separator(ch)
        {
            text.push_str(&format!("\\u{{{:x}}}", ch as u32));
        } else {
            text.push(ch);
        }
    }
    text.push('"');
    text
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Selection {
    peer: Option<String>,
    name: String,
    instance: String,
}
type PreviewResult = (u64, Selection, Result<Screen, String>);

type RemoteResult = (u64, u64, String, Result<Vec<Session>, String>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum TreeRow {
    Node(Option<String>),
    Session(Option<String>, String, Option<String>),
}

#[derive(Default)]
struct PeerSessions {
    rows: Vec<Session>,
    loading: bool,
    error: bool,
    generation: u64,
}

struct LocalGui {
    platform: WorkspacePlatform,
    #[cfg(target_os = "ios")]
    paired: Option<ipad_pairing::PairedWorkspace>,
    ssh: Option<SshWorkspace>,
    catalog: Arc<dyn CatalogCoordinator>,
    tree_focus: Option<gpui::FocusHandle>,
    tree_scroll: gpui::ScrollHandle,
    search: Option<String>,
    attention_only: bool,
    show_help: bool,
    sidebar_width: f32,
    resize_start: Option<(f32, f32)>,
    sidebar_touch_resize: bool,
    document_split: document_split::DocumentSplit,
    node_status: Option<cluster_status::ClusterStatus>,
    selected_node_status: NodeMetricsStatus,
    node_details_requested: bool,
    force_close_notice: Option<String>,
    session_menu: Option<(gpui::Point<gpui::Pixels>, Selection)>,
    peer_status: HashMap<String, cluster_status::PeerStatus>,
    live: Option<live_session::LiveSession>,
    live_focus: Option<gpui::FocusHandle>,
    sidebar_tabs_focus: Option<gpui::FocusHandle>,
    content_tabs_focus: Option<gpui::FocusHandle>,
    refresh_focus: Option<gpui::FocusHandle>,
    attention_focus: Option<gpui::FocusHandle>,
    keys_focus: Option<gpui::FocusHandle>,
    session_action_focus: Option<gpui::FocusHandle>,
    terminal_layout_focus: Option<gpui::FocusHandle>,
    documents: Option<gpui::Entity<browser::Browser>>,
    drive_selected: bool,
    live_notice: Option<&'static str>,
    preview_failed: bool,
    line_input: Option<line_input::LineInput>,
    line_submission: remuda_core::line_submission::LineSubmission,
    clipboard_images: clipboard_image::ClipboardImages,
    line_history: HashMap<Selection, line_input::LineHistory>,
    viewport: terminal_view::Viewport,
    preview_viewport: preview::ViewportPolicy,
    requested_size: Option<remuda_core::agent::Size>,
    next_session_refresh: Instant,
    next_live_preview: Instant,
    focused_row: TreeRow,
    local_expanded: bool,
    expanded_peers: std::collections::HashSet<String>,
    preview_received: Option<Instant>,
    helper_changed: bool,
    selection: Option<Selection>,
    preview: Option<Screen>,
    terminal_scroll: terminal_view::HistoryScroll,
    terminal_selection: terminal_view::TextSelection,
    preview_generation: u64,
    preview_busy: bool,
    preview_pending: Option<(u64, Selection)>,
    preview_sender: mpsc::Sender<PreviewResult>,
    preview_results: mpsc::Receiver<PreviewResult>,
    sessions: Vec<Session>,
    error: bool,
    loading: bool,
    generation: u64,
    busy: bool,
    pending: bool,
    sender: mpsc::Sender<(u64, Result<Vec<Session>, String>)>,
    results: mpsc::Receiver<(u64, Result<Vec<Session>, String>)>,
    peers: Vec<Peer>,
    nodes_loading: bool,
    nodes_error: bool,
    nodes_generation: u64,
    nodes_busy: bool,
    nodes_pending: bool,
    nodes_sender: mpsc::Sender<(u64, Result<Vec<Peer>, String>)>,
    nodes_results: mpsc::Receiver<(u64, Result<Vec<Peer>, String>)>,
    remote_sessions: HashMap<String, PeerSessions>,
    remote_generation: u64,
    remote_busy: bool,
    remote_pending: VecDeque<(u64, u64, String)>,
    remote_sender: mpsc::Sender<RemoteResult>,
    remote_results: mpsc::Receiver<RemoteResult>,
}
impl LocalGui {
    fn new() -> Self {
        Self::with_platform(WorkspacePlatform::current())
    }

    fn with_platform(platform: WorkspacePlatform) -> Self {
        let (preview_sender, preview_results) = mpsc::channel();
        let (sender, results) = mpsc::channel();
        let (nodes_sender, nodes_results) = mpsc::channel();
        let (remote_sender, remote_results) = mpsc::channel();
        Self {
            platform,
            #[cfg(target_os = "ios")]
            paired: None,
            ssh: None,
            catalog: Arc::new(SplitCatalog(WorkerCatalog)),
            tree_focus: None,
            tree_scroll: gpui::ScrollHandle::new(),
            search: None,
            attention_only: false,
            show_help: false,
            sidebar_width: 266.,
            resize_start: None,
            sidebar_touch_resize: false,
            document_split: document_split::DocumentSplit::new(platform.touch_dividers),
            node_status: None,
            selected_node_status: NodeMetricsStatus::default(),
            node_details_requested: false,
            force_close_notice: None,
            session_menu: None,
            peer_status: HashMap::new(),
            live: None,
            live_focus: None,
            sidebar_tabs_focus: None,
            content_tabs_focus: None,
            refresh_focus: None,
            attention_focus: None,
            keys_focus: None,
            session_action_focus: None,
            terminal_layout_focus: None,
            documents: None,
            drive_selected: false,
            live_notice: None,
            preview_failed: false,
            line_input: None,
            line_submission: Default::default(),
            clipboard_images: Default::default(),
            line_history: HashMap::new(),
            viewport: Default::default(),
            preview_viewport: Default::default(),
            requested_size: None,
            next_session_refresh: Instant::now() + Duration::from_secs(5),
            next_live_preview: Instant::now(),
            focused_row: TreeRow::Node(None),
            local_expanded: true,
            expanded_peers: Default::default(),
            preview_received: None,
            helper_changed: false,
            selection: None,
            preview: None,
            terminal_scroll: Default::default(),
            terminal_selection: Default::default(),
            preview_generation: 0,
            preview_busy: false,
            preview_pending: None,
            preview_sender,
            preview_results,
            sessions: vec![],
            error: false,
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
        }
    }
    fn cancel_preview_request(&mut self) {
        self.preview_generation = self
            .preview_generation
            .checked_add(1)
            .expect("generation exhausted");
        self.preview_pending = None;
    }
    fn clear_preview(&mut self) {
        self.cancel_preview_request();
        self.detach();
        self.live_notice = None;
        self.selection = None;
        self.preview = None;
        self.terminal_scroll = Default::default();
        self.terminal_selection.clear();
        self.preview_received = None;
        self.preview_failed = false;
    }
    fn is_paired_browser(&self) -> bool {
        #[cfg(target_os = "ios")]
        {
            self.paired.is_some()
        }
        #[cfg(not(target_os = "ios"))]
        {
            false
        }
    }

    fn session_input(
        &self,
        selection: &Selection,
        compose: bool,
    ) -> std::io::Result<live_session::LiveSession> {
        #[cfg(target_os = "ios")]
        if let Some(transport) = self.paired_transport(selection) {
            return live_session::LiveSession::paired(transport, selection, compose);
        }
        match &self.ssh {
            Some(connection) => {
                live_session::LiveSession::ssh(connection.clone(), selection, compose)
            }
            None => live_session::LiveSession::new(selection, compose),
        }
    }

    fn selection_state(&self, s: &Selection) -> SelectedSession {
        let (rows, fresh) = if let Some(fp) = &s.peer {
            let Some(sessions) = self.remote_sessions.get(fp) else {
                return SelectedSession::Stale;
            };
            (
                &sessions.rows,
                self.peer_current(fp) && !sessions.loading && !sessions.error,
            )
        } else {
            (&self.sessions, !self.loading && !self.error)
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

    fn selection_current(&self, s: &Selection) -> bool {
        matches!(self.selection_state(s), SelectedSession::Current(_))
    }

    fn reconcile_selected_session(&mut self) {
        let Some(selection) = &self.selection else {
            return;
        };
        match self.selection_state(selection) {
            SelectedSession::Current(_) => self.schedule_preview(),
            SelectedSession::Missing
            | SelectedSession::Replaced
            | SelectedSession::Ambiguous(_) => {
                self.cancel_preview_request();
                self.preview = None;
                self.preview_received = None;
                self.preview_failed = true;
                self.terminal_scroll = Default::default();
                self.terminal_selection.clear();
                if self.live.is_some() {
                    self.suspend_input();
                }
            }
            SelectedSession::Stale
            | SelectedSession::Unavailable(_)
            | SelectedSession::Ended(_) => {
                if self.live.is_some() {
                    self.suspend_input();
                }
            }
            SelectedSession::Unbound => {}
        }
    }

    fn select_session(&mut self, peer: Option<String>, row: Session) {
        self.node_details_requested = false;
        let Some(instance) = row.instance_id else {
            self.clear_preview();
            return;
        };
        let s = Selection {
            peer,
            name: row.name,
            instance,
        };
        if !self.selection_current(&s) {
            if self.line_input.is_none() {
                self.clear_preview();
            }
            return;
        }
        if self.selection.as_ref() == Some(&s) {
            return;
        }
        self.clear_preview();
        self.selection = Some(s);
        self.schedule_preview();
    }
    fn schedule_preview(&mut self) {
        if let Some(s) = self.selection.clone().filter(|s| self.selection_current(s)) {
            self.preview_pending = Some((self.preview_generation, s));
            self.launch_preview();
        }
    }
    fn stop_input_transport(&mut self) -> bool {
        self.requested_size = None;
        if let Some(live) = self.live.take() {
            live.stop();
            true
        } else {
            false
        }
    }

    fn detach(&mut self) {
        self.line_input = None;
        self.line_submission = Default::default();
        if self.stop_input_transport() {
            self.live_notice = Some("Detached · session keeps running");
        }
    }

    fn suspend_input(&mut self) {
        if self.line_input.is_some() {
            let unconfirmed = self.line_submission.interrupt();
            self.stop_input_transport();
            self.live_notice = Some(if unconfirmed {
                "Input outcome unconfirmed · check the terminal before retrying"
            } else {
                "Connection interrupted · draft retained"
            });
        } else {
            self.detach();
            self.live_notice = Some("Session unavailable · detached");
        }
    }

    fn selected_peer_offline(&self) -> bool {
        self.selection
            .as_ref()
            .and_then(|s| s.peer.as_deref())
            .and_then(|fp| self.peer_status.get(fp))
            .is_some_and(|status| {
                matches!(
                    status.state,
                    cluster_status::Reachability::Offline
                        | cluster_status::Reachability::Connecting
                )
            })
    }

    fn open_session_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(docs) = &self.documents {
            docs.update(cx, |docs, cx| docs.focus_terminal_for_input(window, cx));
        }
        if self.is_paired_browser() && self.line_input.is_none() {
            if let Some(selection) = self.selection.clone() {
                self.stop_input_transport();
                let history = self.line_history.entry(selection).or_default().clone();
                self.line_input = Some(line_input::LineInput::with_history(
                    history,
                    self.platform.composer,
                    window,
                    cx,
                ));
            }
        }
        if self.line_input.is_some() {
            self.focus_terminal_input(window, cx);
            if self.is_paired_browser() {
                self.platform.request_keyboard(window);
            }
            cx.notify();
        } else {
            self.attach_input(window, cx, true);
        }
    }

    fn attach_input(&mut self, window: &mut Window, cx: &mut Context<Self>, compose: bool) {
        if self.selected_peer_offline() {
            return;
        }
        if let Some(selection) = self
            .selection
            .as_ref()
            .filter(|s| self.selection_current(s))
        {
            let live = self.session_input(selection, compose);
            match live {
                Ok(live) => {
                    let history = compose.then(|| {
                        self.line_history
                            .entry(selection.clone())
                            .or_default()
                            .clone()
                    });
                    self.detach();
                    self.live = Some(live);
                    self.line_input = history.map(|history| {
                        line_input::LineInput::with_history(
                            history,
                            self.platform.composer,
                            window,
                            cx,
                        )
                    });
                    self.live_notice = None;
                    self.next_live_preview = Instant::now();
                    self.focus_terminal_input(window, cx);
                    if compose && self.is_paired_browser() {
                        self.platform.request_keyboard(window);
                    }
                }
                Err(error) => {
                    self.live_notice = Some(match error.kind() {
                        std::io::ErrorKind::Unsupported => live_session::SSH_PEER_READ_ONLY,
                        _ => "Could not attach. Check session and input permissions.",
                    });
                }
            }
            cx.notify();
        }
    }

    fn focus_terminal_input(&self, window: &mut Window, cx: &mut App) {
        if let Some(input) = &self.line_input {
            input.focus(window, cx);
        } else if let Some(focus) = &self.live_focus {
            focus.focus(window, cx);
        }
    }

    fn input_current(&mut self) -> bool {
        if self.selected_peer_offline()
            || self.preview_failed
            || !self
                .selection
                .as_ref()
                .is_some_and(|s| self.selection_current(s))
        {
            self.suspend_input();
            return false;
        }
        true
    }

    fn close_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .line_input
            .as_ref()
            .is_some_and(|editor| editor.composing(window, cx))
        {
            return;
        }
        self.detach();
        if let Some(focus) = &self.tree_focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn submit_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.input_current() {
            cx.notify();
            return;
        }
        if self.live.is_none() && self.line_input.is_some() {
            let Some(selection) = self.selection.as_ref() else {
                return;
            };
            match self.session_input(selection, true) {
                Ok(live) => self.live = Some(live),
                Err(_) => {
                    self.live_notice = Some("Could not reconnect · draft retained");
                    cx.notify();
                    return;
                }
            }
        }
        if self.line_submission.is_pending() {
            self.live_notice = Some("Previous line pending · draft retained");
            cx.notify();
            return;
        }
        let (Some(live), Some(editor)) = (&self.live, &mut self.line_input) else {
            return;
        };
        if editor.composing(window, cx) {
            return;
        }
        self.live_notice = Some(match editor.bytes(cx) {
            Ok(bytes) => match live.submit_line(&bytes) {
                live_session::Submit::Queued => {
                    self.line_submission.queued(bytes);
                    "Sending line…"
                }
                live_session::Submit::Busy => "Previous line pending · draft retained",
                _ => "Line could not be sent · draft retained",
            },
            Err(reason) => reason,
        });
        self.mark_terminal_input(cx);
        cx.notify();
    }

    fn paste_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.line_input else {
            return;
        };
        if editor.composing(window, cx) {
            return;
        }
        if let Some(clipboard) = cx
            .read_from_clipboard()
            .or_else(clipboard_image::read_fallback)
        {
            if let Some(image) = clipboard_image::first_image(&clipboard) {
                self.paste_terminal_image(image);
            } else if let Some(text) = clipboard.text() {
                editor.insert(&text.replace("\r\n", "\n").replace('\r', "\n"), window, cx);
            }
        }
        self.mark_terminal_input(cx);
        cx.notify();
    }

    fn paste_terminal_image(&mut self, image: &gpui::Image) {
        use live_session::Submit;
        let Some(live) = &self.live else { return };
        self.live_notice = Some(
            if self.ssh.is_some() || self.selection.as_ref().is_some_and(|s| s.peer.is_some()) {
                "Clipboard images require a session on this device"
            } else {
                match self.clipboard_images.paste(image, live) {
                    Ok(Submit::Queued) => "Pasting image into the terminal…",
                    Ok(Submit::Busy) => "Previous input pending · image was not pasted",
                    Ok(_) => "Input unavailable · image was not pasted",
                    Err(reason) => reason,
                }
            },
        );
    }

    fn mark_terminal_input(&self, cx: &mut App) {
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, _| docs.mark_terminal_input());
        }
    }

    fn live_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if self.terminal_selection.copy(key, self.preview.as_ref(), cx) {
            cx.stop_propagation();
            return;
        }
        self.mark_terminal_input(cx);
        if self.live.is_none() {
            if key.key == "enter" && !key.modifiers.modified() {
                self.open_session_composer(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let modifiers = key.modifiers;
        if key.key == "\\" && modifiers.control && !modifiers.alt && !modifiers.platform {
            self.detach();
            if let Some(focus) = &self.tree_focus {
                focus.focus(window, cx);
            }
        } else if self.input_current() {
            if self.line_input.is_some() {
                // The Kit editor is the sole owner of text and IME events.
                return;
            }
            let paste = key.key == "v"
                && (modifiers.platform
                    || (modifiers.control && (modifiers.shift || cfg!(windows))));
            let clipboard = paste
                .then(|| {
                    cx.read_from_clipboard()
                        .or_else(clipboard_image::read_fallback)
                })
                .flatten();
            if let Some(image) = clipboard.as_ref().and_then(clipboard_image::first_image) {
                self.paste_terminal_image(image);
            } else if let Some(bytes) = live_session::key_bytes(key) {
                self.live_notice = Some(match self.live.as_ref().unwrap().submit(&bytes) {
                    live_session::Submit::Queued => "Input pending",
                    live_session::Submit::Busy => "Input still pending · key was not sent",
                    live_session::Submit::Invalid => "Unsupported input",
                    live_session::Submit::Stopped => "Input unavailable · detach and reconnect",
                });
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn scroll_terminal(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        let limit = self
            .preview
            .as_ref()
            .map_or(0, |screen| screen.scrollback_len);
        if self.terminal_scroll.apply(event.delta, limit) {
            self.cancel_preview_request();
            self.schedule_preview();
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(documents) = &self.documents {
            documents.update(cx, |docs, cx| docs.tick(window, cx));
        }
        self.drain();
        self.update_selected_node_status();
        self.tick_catalog(Instant::now());
        #[cfg(target_os = "ios")]
        self.retry_paired_preview();
        let was_offline = self.selected_peer_offline();
        if let Some(status) = &self.node_status {
            self.peer_status = status.snapshot();
        }
        let offline = self.selected_peer_offline();
        if was_offline && !offline {
            if let Some(fp) = self.selection.as_ref().and_then(|s| s.peer.clone()) {
                self.refresh_peer(fp);
            }
        }
        if self.live.is_some()
            && (offline
                || self.preview_failed
                || !self
                    .selection
                    .as_ref()
                    .is_some_and(|selection| self.selection_current(selection)))
        {
            self.suspend_input();
        }
        let reading_document = self.documents.as_ref().is_some_and(|docs| {
            let docs = docs.read(cx);
            docs.owns_document_focus(window, cx)
                || docs.maximized() == Some(browser::Content::Document)
                || (!browser::Browser::wide(window) && docs.showing_document())
        });
        // Focusing a workspace control does not activate another pane.
        let navigating_controls = [
            &self.sidebar_tabs_focus,
            &self.content_tabs_focus,
            &self.refresh_focus,
            &self.attention_focus,
            &self.keys_focus,
            &self.session_action_focus,
            &self.terminal_layout_focus,
        ]
        .into_iter()
        .flatten()
        .any(|focus| focus.contains_focused(window, cx));
        if !self.is_paired_browser()
            && self.live.is_some()
            && !reading_document
            && !navigating_controls
            && !self
                .live_focus
                .as_ref()
                .is_some_and(|focus| focus.contains_focused(window, cx))
        {
            self.detach();
        }
        if !reading_document
            && self.line_input.is_some()
            && self
                .live_focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window))
        {
            // Closing a shared document can return focus to the terminal pane.
            self.focus_terminal_input(window, cx);
        }
        if let Some(event) = self.live.as_ref().and_then(live_session::LiveSession::poll) {
            self.apply_live_event(event, window, cx);
        }
        #[cfg(target_os = "ios")]
        let waiting_retry = self
            .paired
            .as_ref()
            .is_some_and(|paired| paired.preview_retry.is_some());
        #[cfg(not(target_os = "ios"))]
        let waiting_retry = false;
        if (self.live.is_some() || (self.is_paired_browser() && self.line_input.is_some()))
            && Instant::now() >= self.next_live_preview
            && !self.preview_busy
            && !waiting_retry
        {
            self.next_live_preview = Instant::now()
                + Duration::from_millis(if self.is_paired_browser() { 750 } else { 400 });
            self.schedule_preview();
        }
    }
    fn apply_live_event(
        &mut self,
        event: live_session::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            live_session::Event::Applied => {
                if let (Some(bytes), Some(editor)) =
                    (self.line_submission.acknowledge(), &mut self.line_input)
                {
                    editor.acknowledge(&bytes, window, cx);
                }
                self.live_notice = None;
                self.next_live_preview = Instant::now();
            }
            live_session::Event::PasteUnavailable => {
                self.live_notice = Some("The terminal does not accept bracketed paste");
            }
            live_session::Event::NotAcknowledged => {
                self.suspend_input();
                self.live_notice =
                    Some("Input outcome unconfirmed · check the terminal before retrying");
            }
        }
    }

    fn launch_preview(&mut self) {
        if self.preview_busy {
            return;
        }
        let Some((generation, selection)) = self.preview_pending.take() else {
            return;
        };
        if self.selection.as_ref() != Some(&selection) || !self.selection_current(&selection) {
            return;
        }
        let source = self
            .ssh
            .clone()
            .map_or(preview::Source::Worker, preview::Source::Ssh);
        #[cfg(target_os = "ios")]
        let source = self
            .paired_transport(&selection)
            .map_or(source, preview::Source::Paired);
        let resize = self
            .preview_viewport
            .session_resize(self.viewport.get())
            .filter(|size| self.live.is_some() && self.requested_size != Some(*size));
        if resize.is_some() {
            self.requested_size = resize;
        }
        let scroll = self.terminal_scroll.offset;
        self.preview_busy = true;
        let sender = self.preview_sender.clone();
        std::thread::spawn(move || {
            let result = source.read(&selection, resize, scroll);
            let _ = sender.send((generation, selection, result));
        });
    }
    fn refresh(&mut self) {
        self.request_catalog(CatalogTarget::Sessions);
    }

    fn refresh_nodes(&mut self) {
        self.request_catalog(CatalogTarget::Nodes);
    }

    fn refresh_peer(&mut self, peer: String) {
        self.request_catalog(CatalogTarget::Peer(peer));
    }

    fn request_catalog(&mut self, target: CatalogTarget) {
        self.catalog.clone().refresh(self, target);
    }

    fn tick_catalog(&mut self, now: Instant) {
        self.catalog.clone().tick(self, now);
    }

    fn refresh_split_nodes(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        if self
            .selection
            .as_ref()
            .and_then(|s| s.peer.as_deref())
            .is_some_and(|fp| !peer_is_unique(&self.peers, fp))
        {
            self.clear_preview();
        } else {
            self.cancel_preview_request();
            if self.live.is_some() || self.line_input.is_some() {
                self.suspend_input();
            }
        }
        self.remote_pending.clear();
        for sessions in self.remote_sessions.values_mut() {
            sessions.loading = false;
            sessions.error = true;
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
    fn peer_current(&self, fingerprint: &str) -> bool {
        !self.nodes_loading && !self.nodes_error && peer_is_unique(&self.peers, fingerprint)
    }
    fn set_expanded(&mut self, peer: Option<String>, expanded: bool) {
        match peer {
            None => self.local_expanded = expanded,
            Some(fp) if expanded && self.peer_current(&fp) => {
                if self.expanded_peers.insert(fp.clone()) {
                    self.refresh_peer(fp);
                }
            }
            Some(fp) if !expanded => {
                self.expanded_peers.remove(&fp);
            }
            Some(_) => {}
        }
    }
    fn is_expanded(&self, peer: Option<&str>) -> bool {
        peer.map_or(self.local_expanded, |fp| self.expanded_peers.contains(fp))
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
    fn refresh_split_sessions(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        self.cancel_preview_request();
        if self.live.is_some() || self.line_input.is_some() {
            self.suspend_input();
        }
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
    fn showing_node_details(&self) -> bool {
        matches!(self.focused_row, TreeRow::Node(_)) && self.node_details_requested
    }

    fn confirm_force_close(
        &mut self,
        selected: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let peer = selected.peer.clone();
        let name = selected.name;
        let node_label = peer
            .as_ref()
            .and_then(|fp| self.peers.iter().find(|node| &node.fingerprint == fp))
            .map_or_else(|| "This device".into(), |node| node.label.clone());
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Force close {name} on {node_label}?"),
            Some("This ends the session process and its host. Unsaved work may be lost."),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok("Force Close"),
            ],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if confirmation.await.ok() != Some(1) {
                return;
            }
            let target = peer.clone().map_or_else(
                || StatusNode::Local(remuda_native::daemon::socket_path("default")),
                StatusNode::Peer,
            );
            let result = cx
                .background_executor()
                .spawn(async move {
                    use remuda_core::protocol::Response;
                    match target.force_close(name.clone(), selected.instance) {
                        Ok(Response::Ok) => format!("Force-closed {name}"),
                        Ok(Response::RemoteControlDisabled) => {
                            "Remote control is disabled on the host node".into()
                        }
                        Ok(Response::Error(error)) => error,
                        Ok(_) => "Daemon did not confirm force close".into(),
                        Err(error) => {
                            format!("Force close outcome could not be confirmed: {error}")
                        }
                    }
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.force_close_notice = Some(result);
                if let Some(peer) = peer {
                    this.refresh_peer(peer);
                } else {
                    this.request_catalog(CatalogTarget::SessionsSoon);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn selected_status_target(&self) -> Option<StatusNode> {
        if self.ssh.is_some() || !self.showing_node_details() || self.drive_selected {
            return None;
        }
        match &self.focused_row {
            TreeRow::Node(None) => Some(StatusNode::Local(remuda_native::daemon::socket_path(
                "default",
            ))),
            TreeRow::Node(Some(fp)) if self.peer_current(fp) => Some(StatusNode::Peer(fp.clone())),
            _ => None,
        }
    }

    fn update_selected_node_status(&mut self) {
        let node = self.selected_status_target();
        self.selected_node_status
            .update_with(node, fetch_node_status);
    }

    fn drain(&mut self) {
        while let Ok((generation, selection, result)) = self.preview_results.try_recv() {
            self.preview_busy = false;
            if generation == self.preview_generation
                && self.selection.as_ref() == Some(&selection)
                && self.selection_current(&selection)
            {
                match result {
                    Ok(body) => {
                        #[cfg(target_os = "ios")]
                        if let Some(paired) = &mut self.paired {
                            paired.preview_retry = None;
                        }
                        self.preview_received = Some(Instant::now());
                        if body.resize_refused && self.live.is_some() {
                            self.live_notice = Some("Terminal resize unavailable");
                        }
                        self.preview = Some(body);
                        self.preview_failed = false;
                    }
                    Err(error) => {
                        #[cfg(target_os = "ios")]
                        if let Some(paired) = &mut self.paired {
                            if error == ipad_pairing::SESSION_RESTARTED {
                                self.clear_preview();
                                self.refresh();
                                continue;
                            }
                            paired.preview_retry = Some(Instant::now() + Duration::from_secs(2));
                            if self
                                .preview_received
                                .is_some_and(|at| at.elapsed() < Duration::from_secs(8))
                            {
                                continue;
                            }
                        }
                        self.helper_changed |= error == STALE_HELPER;
                        self.preview_failed = true;
                        if self.preview.is_none() {
                            self.preview = Some(if error == STALE_HELPER {
                                Screen {
                                    text: STALE_HELPER.into(),
                                    ..Screen::default()
                                }
                            } else {
                                #[cfg(target_os = "ios")]
                                let message = if self.paired.is_some() {
                                    format!("Snapshot unavailable. {error}")
                                } else {
                                    "Snapshot unavailable.".into()
                                };
                                #[cfg(not(target_os = "ios"))]
                                let message = "Snapshot unavailable.".into();
                                Screen {
                                    text: message,
                                    ..Screen::default()
                                }
                            });
                        }
                    }
                }
            }
            self.launch_preview();
        }
        self.catalog.clone().drain(self);
    }

    fn drain_split_catalog(&mut self, catalog: &(impl SessionCatalogSource + Clone + 'static)) {
        while let Ok((generation, result)) = self.results.try_recv() {
            self.busy = false;
            if generation == self.generation {
                self.loading = false;
                match result {
                    Ok(rows) => {
                        self.sessions = rows;
                        self.error = false;
                    }
                    Err(error) => {
                        self.helper_changed |= error == STALE_HELPER;
                        self.error = true;
                    }
                }
                if self.selection.as_ref().is_some_and(|s| s.peer.is_none()) {
                    self.reconcile_selected_session();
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
                        self.helper_changed |= error == STALE_HELPER;
                        self.nodes_error = true;
                    }
                }
                if !self.nodes_error {
                    if self
                        .selection
                        .as_ref()
                        .and_then(|s| s.peer.as_deref())
                        .is_some_and(|fp| !peer_is_unique(&self.peers, fp))
                    {
                        self.clear_preview();
                    }
                    let peers = &self.peers;
                    self.expanded_peers.retain(|fp| peer_is_unique(peers, fp));
                    self.remote_sessions
                        .retain(|fp, _| peer_is_unique(peers, fp));
                    let expanded = self
                        .peers
                        .iter()
                        .filter(|p| {
                            self.expanded_peers.contains(&p.fingerprint)
                                || self.selection.as_ref().and_then(|s| s.peer.as_ref())
                                    == Some(&p.fingerprint)
                        })
                        .map(|p| p.fingerprint.clone())
                        .collect::<Vec<_>>();
                    for fp in expanded {
                        self.refresh_peer(fp);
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
                    match result {
                        Ok(rows) => {
                            sessions.rows = rows;
                            sessions.error = false;
                        }
                        Err(error) => {
                            self.helper_changed |= error == STALE_HELPER;
                            sessions.error = true;
                        }
                    }
                    if self.selection.as_ref().and_then(|s| s.peer.as_deref()) == Some(fp.as_str())
                    {
                        self.reconcile_selected_session();
                    }
                }
            }
            self.launch_peer(catalog);
        }
    }
}
fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some("--internal-font-check") {
        gpui_kit::platform::headless().run(|app| {
            let has_fonts = !app.text_system().all_font_names().is_empty();
            if !has_fonts {
                eprintln!("GPUI macOS text backend did not enumerate any fonts");
            }
            std::process::exit(i32::from(!has_fonts));
        });
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args().nth(1).as_deref() == Some("--browser-auto") {
        use remuda_core::protocol::{Request, Response};
        let local = remuda_native::client::request_with_timeout(
            &remuda_native::daemon::socket_path("default"),
            &Request::Version,
            std::time::Duration::from_secs(1),
        );
        if !matches!(local, Ok(Response::Value(_))) {
            tray::pick_browser();
            return;
        }
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--browser-picker")) {
        tray::pick_browser();
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--tray")) {
        #[cfg(any(target_os = "macos", windows))]
        std::process::exit(tray::main());
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            eprintln!("The Remuda tray is available on macOS and Windows");
            std::process::exit(2);
        }
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-build-id") {
        use std::io::Write;
        if std::env::args().len() != 2 {
            std::process::exit(2);
        }
        let status = writeln!(
            std::io::stdout().lock(),
            "{}",
            remuda_native::dist::BUILD_VERSION
        );
        std::process::exit(i32::from(status.is_err()));
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-input-worker") {
        std::process::exit(input_helper::worker(
            &std::env::args().skip(2).collect::<Vec<_>>(),
        ));
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-preview-worker") {
        let mut args = std::env::args().skip(2).collect::<Vec<_>>();
        let abi = match (args.len(), args.last().map(String::as_str)) {
            (5, Some(WORKER_ABI)) => Some(WORKER_ABI),
            (6 | 7, Some(PREVIEW_ABI)) => Some(PREVIEW_ABI),
            (4, _) => None,
            _ => std::process::exit(1),
        };
        if abi.is_some() {
            args.pop();
        }
        std::process::exit(preview::worker(&args, abi));
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-list-worker") {
        std::process::exit(worker(
            std::env::args().nth(2).as_deref() == Some(WORKER_ABI),
        ));
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-status-worker") {
        let tagged = std::env::args().nth(2).as_deref() == Some(WORKER_ABI);
        std::process::exit(if tagged {
            node_status_worker(std::env::args().nth(3))
        } else {
            1
        });
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-nodes-worker") {
        std::process::exit(nodes_worker(
            std::env::args().nth(2).as_deref() == Some(WORKER_ABI),
        ));
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-peer-worker") {
        let tagged = std::env::args().nth(3).as_deref() == Some(WORKER_ABI);
        std::process::exit(
            std::env::args()
                .nth(2)
                .map_or(1, |fp| peer_worker(&fp, tagged)),
        );
    }
    let destination = if std::env::args().nth(1).as_deref() == Some("--browser") {
        match std::env::args().nth(2) {
            Some(host) if remuda_native::net::browser::valid_ssh_destination(&host) => Some(host),
            _ => {
                eprintln!("Expected a Browser SSH hostname, IP address or config alias");
                std::process::exit(2);
            }
        }
    } else {
        None
    };
    let browser = match destination
        .as_ref()
        .map(|_| remuda_native::net::browser::Client::from_env())
        .transpose()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("Browser credentials: {error}");
            std::process::exit(1);
        }
    };
    #[cfg(target_os = "macos")]
    if destination.is_none() {
        use std::{cell::Cell, rc::Rc};
        let primary = match macos_lifecycle::PrimaryWindow::acquire() {
            Ok(Some(primary)) => primary,
            Ok(None) => return,
            Err(error) => {
                eprintln!("remuda gui: cannot open the Remuda window: {error}");
                std::process::exit(1);
            }
        };
        let window = Rc::new(Cell::new(None));
        let app = gpui_kit::application().with_assets(WorkspaceIcons);
        let reopen = window.clone();
        app.on_reopen(move |cx| show_local_window(&reopen, cx));
        app.run(move |cx| {
            macos_lifecycle::install_menu(cx, macos_lifecycle::WindowKind::Remuda);
            show_local_window(&window, cx);
            cx.spawn(async move |cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if primary.take_open_request() {
                    cx.update(|cx| show_local_window(&window, cx));
                }
            })
            .detach();
        });
        return;
    }
    #[cfg(windows)]
    native_document::configure_platform();
    #[cfg(target_os = "ios")]
    let app = gpui_platform::application().with_assets(WorkspaceIcons);
    #[cfg(not(target_os = "ios"))]
    let app = gpui_kit::application().with_assets(WorkspaceIcons);
    #[cfg(target_os = "macos")]
    app.on_reopen(|cx| {
        if let Some(window) = cx.windows().first().copied() {
            macos_lifecycle::activate(window, cx);
        }
    });
    #[cfg(target_os = "ios")]
    let links = {
        let (sender, receiver) = async_channel::bounded(1);
        app.on_open_urls(move |urls| {
            if let Some(invite) = urls.iter().find_map(|url| ipad_pairing::decode_qr_url(url)) {
                let _ = sender.try_send(invite);
            }
        });
        receiver
    };
    app.run(move |cx: &mut App| {
        let bounds = default_window_bounds(cx);
        if let Some(destination) = destination {
            #[cfg(target_os = "macos")]
            {
                macos_lifecycle::install_menu(cx, macos_lifecycle::WindowKind::Browser);
                cx.on_window_closed(|cx, _| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
            }
            let probe_host = destination.clone();
            let probe = cx
                .background_executor()
                .spawn(async move { SshWorkspace::connect(&probe_host) });
            cx.spawn(async move |cx| {
                let probed = probe.await;
                let _ = cx.update(|cx| match probed {
                    Ok(connection) => {
                        open_workspace(cx, bounds, Some((connection, browser.flatten())));
                        cx.activate(true);
                    }
                    Err(_) => browser::open(cx, bounds, destination, browser.flatten()),
                });
            })
            .detach();
            return;
        }
        #[cfg(target_os = "ios")]
        ipad_pairing::open(cx, bounds, links);
        #[cfg(not(target_os = "ios"))]
        open_local_window(cx, bounds);
        cx.activate(true);
    });
}

fn workspace_tab_navigation(
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
    from_terminal: bool,
) {
    let key = &event.keystroke;
    let modifiers = key.modifiers;
    if key.key != "tab"
        || modifiers.control != from_terminal
        || modifiers.alt
        || modifiers.platform
        || modifiers.function
    {
        return;
    }
    if modifiers.shift {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
    cx.stop_propagation();
}

fn scroll_area(
    scroll: &gpui::ScrollHandle,
    mode: gpui_kit::base::ScrollbarMode,
    content: impl IntoElement,
) -> impl IntoElement {
    use gpui_kit::base::Scrollbar;
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(content)
        .child(Scrollbar::vertical(scroll).mode(mode).styles(|styles| {
            styles
                .thumb(|thumb| thumb.bg(rgb(0x647083)))
                .thumb_hover(|thumb| thumb.bg(rgb(0x8a9bb2)))
                .thumb_active(|thumb| thumb.bg(rgb(0xadcceb)))
        }))
}

fn default_window_bounds(cx: &App) -> Bounds<gpui::Pixels> {
    Bounds::centered(None, size(px(1000.), px(650.)), cx)
}

#[cfg(target_os = "macos")]
fn show_local_window(window: &std::cell::Cell<Option<gpui::AnyWindowHandle>>, cx: &mut App) {
    let handle = window
        .get()
        .filter(|handle| cx.windows().contains(handle))
        .unwrap_or_else(|| open_local_window(cx, default_window_bounds(cx)));
    window.set(Some(handle));
    macos_lifecycle::activate(handle, cx);
}

fn open_local_window(cx: &mut App, bounds: Bounds<gpui::Pixels>) -> gpui::AnyWindowHandle {
    open_workspace(cx, bounds, None)
}

fn open_workspace(
    cx: &mut App,
    bounds: Bounds<gpui::Pixels>,
    external: Option<(SshWorkspace, Option<remuda_native::net::browser::Client>)>,
) -> gpui::AnyWindowHandle {
    let window = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                #[cfg(target_os = "macos")]
                macos_lifecycle::install_window(
                    window,
                    cx,
                    if external.is_some() {
                        macos_lifecycle::WindowKind::Browser
                    } else {
                        macos_lifecycle::WindowKind::Remuda
                    },
                );
                #[cfg(windows)]
                {
                    window.set_window_title(if external.is_some() {
                        "Remuda Browser"
                    } else {
                        "Remuda"
                    });
                    windows_icon::install(window);
                    windows_input::install(window);
                }
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                let window = window.window_handle();
                cx.new(move |cx| {
                    let mut gui = LocalGui::new();
                    gui.tree_focus = Some(focus);
                    let live_focus = cx.focus_handle();
                    gui.live_focus = Some(live_focus.clone());
                    if let Some((connection, client)) = external {
                        gui.ssh = Some(connection.clone());
                        gui.catalog = Arc::new(SplitCatalog(connection.clone()));
                        gui.documents =
                            Some(cx.new(|cx| {
                                browser::Browser::ssh(connection, client, live_focus, cx)
                            }));
                    } else {
                        let client = match remuda_native::net::browser::Client::from_env() {
                            Ok(client) => client,
                            Err(error) => {
                                eprintln!("Remuda Drive credentials: {error}");
                                None
                            }
                        };
                        gui.documents =
                            Some(cx.new(|cx| browser::Browser::local(client, live_focus, cx)));
                        gui.node_status = cluster_status::ClusterStatus::start().ok();
                    }

                    gui.refresh();
                    gui.refresh_nodes();
                    cx.spawn(async move |weak, cx| loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(150))
                            .await;
                        if window
                            .update(cx, |_, window, cx| {
                                weak.update(cx, |this: &mut LocalGui, cx| {
                                    this.tick(window, cx);
                                    cx.notify();
                                })
                            })
                            .is_err()
                        {
                            break;
                        }
                    })
                    .detach();
                    gui
                })
            },
        )
        .unwrap();
    window.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn local_gui_reuses_the_open_window_and_recreates_a_closed_one(cx: &mut gpui::TestAppContext) {
        let window = std::cell::Cell::new(None);
        let first = cx.update(|app| {
            show_local_window(&window, app);
            let first = window.get().unwrap();
            show_local_window(&window, app);
            assert!(window.get() == Some(first));
            assert_eq!(app.windows().len(), 1);
            first
                .update(app, |_, window, _| window.remove_window())
                .unwrap();
            first
        });
        cx.run_until_parked();
        cx.update(|app| {
            assert!(app.windows().is_empty());
            show_local_window(&window, app);
            assert!(window.get() != Some(first));
            assert_eq!(app.windows().len(), 1);
        });
    }

    #[gpui::test]
    fn open_remuda_keeps_the_session_when_showing_drive_and_documents(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let documents = cx.new(|cx| browser::Browser::local(None, focus.clone(), cx));
            let mut gui = LocalGui::new();
            gui.live_focus = Some(focus);
            gui.documents = Some(documents);
            gui.sessions = vec![row("research")];
            gui.preview = Some(
                terminal_view::Screen::from_cells(vec![vec![remuda_core::agent::StyledCell {
                    text: "terminal output".into(),
                    hyperlink: Some("remuda:///docs/guide.md".into()),
                    ..Default::default()
                }]])
                .unwrap(),
            );
            gui
        });
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        assert!(cx.debug_bounds("local-sessions-tab").is_some());
        assert!(cx.debug_bounds("local-drive-tab").is_some());
        assert!(cx.debug_bounds("session-0").is_some());
        assert!(cx.debug_bounds("terminal-link-0-0").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.documents
                .as_ref()
                .unwrap()
                .update(cx, |docs, cx| docs.seed_test_document(window, cx));
            cx.notify();
        });
        assert!(cx.debug_bounds("browser-document-body").is_some());
        cx.simulate_resize(gpui::size(px(1420.), px(720.)));
        view.update(cx, |_, cx| cx.notify());
        assert!(cx.debug_bounds("browser-document-body").unwrap().size.width > px(1000.));

        assert!(cx.debug_bounds("local-terminal-tab").is_none());
        assert!(cx.debug_bounds("document-layout").is_none());
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        let terminal = cx.debug_bounds("local-terminal-tab").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            !gui.documents.as_ref().unwrap().read(app).showing_document()
                && gui.preview.as_ref().unwrap().text.trim_end() == "terminal output"
        }));
    }

    #[gpui::test]
    fn clicking_local_terminal_file_link_opens_the_document_pane(cx: &mut gpui::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("guide.md");
        std::fs::write(&path, "# Opened from terminal").unwrap();
        let uri = url::Url::from_file_path(path).unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let focus = cx.focus_handle();
            let mut gui = LocalGui::new();
            gui.documents = Some(cx.new(|cx| browser::Browser::local(None, focus, cx)));
            gui.preview_busy = true;
            gui.sessions = vec![row("local")];
            gui.select_session(None, gui.sessions[0].clone());
            gui.preview = Some(
                terminal_view::Screen::from_cells(vec![vec![remuda_core::agent::StyledCell {
                    text: "Open guide".into(),
                    hyperlink: Some(uri.to_string()),
                    ..Default::default()
                }]])
                .unwrap(),
            );
            gui
        });
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        let link = cx.debug_bounds("terminal-link-0-0").unwrap();
        cx.simulate_click(link.center(), gpui::Modifiers::none());
        let timeout = Instant::now() + Duration::from_secs(3);
        while cx.debug_bounds("browser-document-body").is_none() {
            assert!(Instant::now() < timeout, "the linked document did not open");
            view.update_in(cx, |gui, window, cx| {
                gui.documents
                    .as_ref()
                    .unwrap()
                    .update(cx, |docs, cx| docs.tick(window, cx));
                cx.notify();
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn workspace_tabs_keep_navigation_out_of_the_local_composer(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let input_focus = cx.focus_handle();
            let documents = cx.new(|cx| browser::Browser::local(None, input_focus.clone(), cx));
            let mut gui = LocalGui::new();
            gui.live_focus = Some(input_focus);
            gui.documents = Some(documents);
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            gui.open_session_composer(window, cx);
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui
        });
        cx.simulate_resize(gpui::size(px(840.), px(620.)));
        cx.update(|window, app| window.draw(app).clear(app));
        cx.simulate_keystrokes("ctrl-tab end home right");
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .sidebar_tabs_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
            gui.tick(window, cx);
            assert!(!gui.drive_selected);
            assert!(gui.live.is_some());
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        cx.simulate_keystrokes("tab tab tab tab end");
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .content_tabs_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
        });
        view.read_with(cx, |gui, app| {
            assert!(!gui.drive_selected);
            assert!(!gui.documents.as_ref().unwrap().read(app).showing_document());
        });
        cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab");
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .sidebar_tabs_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
        });
        cx.simulate_keystrokes("end enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(view.read_with(cx, |gui, _| gui.drive_selected));
        let sessions = cx.debug_bounds("local-sessions-tab").unwrap();
        cx.simulate_click(sessions.center(), gpui::Modifiers::none());
        assert!(view.read_with(cx, |gui, _| !gui.drive_selected));

        let terminal = cx.debug_bounds("local-terminal-tab").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-shift-tab shift-tab end space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(view.read_with(cx, |gui, app| gui
            .documents
            .as_ref()
            .unwrap()
            .read(app)
            .showing_document()));

        view.update_in(cx, |gui, window, cx| {
            gui.documents
                .as_ref()
                .unwrap()
                .update(cx, |docs, cx| docs.seed_test_document(window, cx));
            cx.notify();
        });
        cx.simulate_resize(gpui::size(px(1119.), px(720.)));
        assert!(cx.debug_bounds("local-split-tab").is_none());
        assert!(cx.debug_bounds("browser-document-body").is_some());
        assert!(cx.debug_bounds("session-pane").is_none());
        cx.simulate_resize(gpui::size(px(1120.), px(720.)));
        assert!(cx.debug_bounds("local-split-tab").is_none());
        assert!(cx.debug_bounds("terminal-layout").is_some());
        let tabs = cx.debug_bounds("document-tab-bar").unwrap();
        assert!(tabs.contains(&cx.debug_bounds("document-layout").unwrap().center()));
        let divider = cx.debug_bounds("document-split-divider").unwrap();
        let document = cx.debug_bounds("browser-document-body").unwrap();
        let terminal_pane = cx.debug_bounds("session-pane").unwrap();
        let start = divider.center();
        let end = gpui::point(start.x - px(80.), start.y);
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: start,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: end,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: end,
            ..Default::default()
        });
        let resized = cx.debug_bounds("browser-document-body").unwrap();
        assert_eq!(resized.size.width, document.size.width + px(80.));
        assert_eq!(
            cx.debug_bounds("session-pane").unwrap().size.width,
            terminal_pane.size.width - px(80.)
        );
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: gpui::point(end.x + px(40.), end.y),
            ..Default::default()
        });
        assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), resized);
        cx.simulate_resize(gpui::size(px(1119.), px(720.)));
        assert!(cx.debug_bounds("document-split-divider").is_none());
        cx.simulate_resize(gpui::size(px(1120.), px(720.)));
        assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), resized);

        assert!(cx.debug_bounds("local-terminal-tab").is_none());
        let session = cx.debug_bounds("session-pane").unwrap();
        let maximize = cx.debug_bounds("terminal-layout").unwrap();
        cx.simulate_click(maximize.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        assert!(cx.debug_bounds("document-split-divider").is_none());
        assert!(cx.debug_bounds("session-pane").unwrap().size.width > session.size.width);
        let restore = cx.debug_bounds("terminal-layout").unwrap();
        cx.simulate_click(restore.center(), gpui::Modifiers::none());
        assert_eq!(
            cx.debug_bounds("session-pane").unwrap().size.width,
            session.size.width
        );

        let maximize = cx.debug_bounds("document-layout").unwrap();
        cx.simulate_click(maximize.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("session-pane").is_none());
        assert!(cx.debug_bounds("document-split-divider").is_none());
        assert!(cx.debug_bounds("browser-document-body").unwrap().size.width > resized.size.width);
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .documents
                .as_ref()
                .unwrap()
                .read(cx)
                .owns_document_focus(window, cx));
            gui.tick(window, cx);
            assert!(gui.live.is_some());
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        let restore = cx.debug_bounds("document-layout").unwrap();
        cx.simulate_click(restore.center(), gpui::Modifiers::none());
        assert_eq!(cx.debug_bounds("browser-document-body").unwrap(), resized);

        let terminal = cx.debug_bounds("terminal-layout").unwrap();
        cx.simulate_click(terminal.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("browser-document-body").is_none());
        assert!(cx.debug_bounds("session-pane").is_some());
    }

    #[test]
    fn worker_reply_rejects_legacy_and_wrong_abi() {
        assert_eq!(
            read_worker_reply::<Vec<String>>(br#"["old"]"#).unwrap_err(),
            STALE_HELPER
        );
        assert_eq!(
            read_worker_reply::<Vec<String>>(br#"{"abi":"wrong","payload":[]}"#).unwrap_err(),
            STALE_HELPER
        );
        let bytes = serde_json::to_vec(&WorkerReply {
            abi: WORKER_ABI.to_owned(),
            payload: vec!["ok"],
        })
        .unwrap();
        assert_eq!(
            read_worker_reply::<Vec<String>>(&bytes).unwrap(),
            vec!["ok"]
        );
    }
    #[gpui::test]
    fn helper_abi_error_shows_restart_notice(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| LocalGui::new());
        view.update(cx, |gui, cx| {
            gui.sender
                .send((gui.generation, Err(STALE_HELPER.into())))
                .unwrap();
            gui.drain();
            cx.notify();
        });
        assert!(cx.read(|app| view.read(app).helper_changed));
        assert!(cx.debug_bounds("helper-changed").is_some());
    }
    #[gpui::test]
    #[ignore = "run the isolated real-daemon acceptance supervisor"]
    fn real_local_daemon_reaches_session_row(cx: &mut gpui::TestAppContext) {
        assert!(std::env::var_os("REMUDA_GUI_ACCEPTANCE_WORKER").is_some());
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.refresh();
            gui
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let expect_stale = std::env::var_os("REMUDA_GUI_EXPECT_STALE").is_some();
        loop {
            view.update(cx, |gui, cx| {
                gui.drain();
                cx.notify();
            });
            cx.run_until_parked();
            let found = cx.read(|app| {
                let gui = view.read(app);
                if expect_stale {
                    gui.helper_changed
                } else {
                    gui.sessions
                        .iter()
                        .any(|row| row.name == "local-gui-proof" && row.alive)
                }
            });
            if found {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "real session did not reach the GUI model"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if expect_stale {
            assert!(cx.debug_bounds("helper-changed").is_some());
            assert!(cx.read(|app| view.read(app).sessions.is_empty()));
            return;
        }
        assert!(cx.read(|app| view.read(app).expanded_peers.is_empty()));
        assert_eq!(
            cx.read(|app| view.read(app).sessions.len()),
            1,
            "fixture must have exactly one local session"
        );
        assert_eq!(
            cx.read(|app| view.read(app).sessions[0].name.clone()),
            "local-gui-proof"
        );
        assert!(
            cx.debug_bounds("session-0").is_some(),
            "exact local session row was not laid out"
        );
        let node = cx.debug_bounds("node-local").unwrap();
        cx.simulate_click(node.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("selected-node-status").is_some());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            view.update(cx, |gui, cx| {
                gui.update_selected_node_status();
                cx.notify();
            });
            cx.run_until_parked();
            let sampled = cx.read(|app| {
                let gui = view.read(app);
                let target = gui.selected_status_target().unwrap();
                let details = gui.selected_node_status.details_for(&target);
                details.age.is_some()
                    && details
                        .metrics
                        .iter()
                        .all(|metric| metric.percent.is_some())
            });
            if sampled {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "live metrics did not reach the GUI"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn peer(fp: &str, name: &str) -> Peer {
        Peer {
            fingerprint: fp.into(),
            label: name.into(),
            admitted: true,
        }
    }
    #[test]
    fn node_snapshot_keeps_membership_states_and_local_only_is_empty() {
        use remuda_native::cluster::{ClusterSnapshot, NodeIdentity, Registry};
        assert!(peers_from_snapshot(None).is_empty());
        let entries = serde_json::json!([
            {"node_fp":"self","static_pubkey":"x","state":"admitted","version":1,"by":"self"},
            {"node_fp":"peer1","static_pubkey":"x","state":"admitted","version":1,"by":"self"},
            {"node_fp":"peer2","static_pubkey":"x","state":"revoked","version":1,"by":"self"}
        ]);
        let snapshot = ClusterSnapshot {
            identity: NodeIdentity {
                node_name: "local".into(),
                node_fp: "self".into(),
                static_pubkey: vec![],
            },
            registry: Registry {
                authorized_nodes: serde_json::from_value(entries).unwrap(),
            },
            aliases: [("peer1".into(), "alpha".into())].into_iter().collect(),
        };
        let peers = peers_from_snapshot(Some(snapshot));
        assert_eq!(peers[0], peer("peer1", "alpha"));
        assert_eq!(peers[1].fingerprint, "peer2");
        assert!(!peers[1].admitted);
    }
    #[test]
    fn peer_selection_requires_unique_current_full_fingerprint() {
        let mut gui = LocalGui::new();
        gui.remote_busy = true;
        gui.peers = vec![peer("full-a", "same"), peer("full-b", "same")];
        gui.set_expanded(Some("full-a".into()), true);
        assert!(gui.expanded_peers.contains("full-a"));
        gui.nodes_loading = true;
        gui.set_expanded(Some("full-b".into()), true);
        assert!(!gui.expanded_peers.contains("full-b"));
        gui.nodes_loading = false;
        gui.nodes_error = true;
        assert!(!gui.peer_current("full-a"));
        gui.nodes_error = false;
        gui.peers.push(peer("full-a", "duplicate"));
        assert!(!gui.peer_current("full-a"));
        assert!(gui.peer_current("full-b"));
        assert!(!gui.peer_current("same"));
        gui.peers.push(Peer {
            admitted: false,
            ..peer("full-b", "revoked duplicate")
        });
        assert!(!gui.peer_current("full-b"));
    }
    #[test]
    fn peers_load_independently_and_directory_changes_discard_late_replies() {
        let mut gui = LocalGui::new();
        gui.peers = vec![peer("a", "alpha"), peer("b", "beta")];
        gui.remote_busy = true;
        gui.set_expanded(Some("a".into()), true);
        gui.set_expanded(Some("b".into()), true);
        let (a, directory, a_fp) = gui.remote_pending.pop_front().unwrap();
        let (b, _, b_fp) = gui.remote_pending.pop_front().unwrap();
        gui.remote_sender
            .send((a, directory, a_fp, Ok(vec![row("session-a")])))
            .unwrap();
        gui.drain();
        assert_eq!(gui.remote_sessions["a"].rows[0].name, "session-a");
        assert!(gui.remote_sessions["b"].loading);

        gui.nodes_busy = true;
        gui.refresh_nodes();
        gui.remote_sender
            .send((b, directory, b_fp, Ok(vec![row("stale")])))
            .unwrap();
        gui.drain();
        assert!(gui.remote_sessions["b"].rows.is_empty());
        assert!(gui.remote_sessions["a"].error);
    }
    #[test]
    fn peer_failure_retains_stale_rows_and_exact_instance_identity() {
        let mut gui = LocalGui::new();
        gui.peers = vec![peer("a", "a")];
        gui.remote_busy = true;
        gui.set_expanded(Some("a".into()), true);
        let (generation, directory, fp) = gui.remote_pending.pop_front().unwrap();
        gui.remote_sender
            .send((generation, directory, fp, Ok(vec![row("proof")])))
            .unwrap();
        gui.drain();
        assert_eq!(
            gui.remote_sessions["a"].rows[0].instance_id.as_deref(),
            Some("instance")
        );
        gui.remote_busy = true;
        gui.refresh_peer("a".into());
        let (generation, directory, fp) = gui.remote_pending.pop_front().unwrap();
        gui.remote_sender
            .send((generation, directory, fp, Err("offline".into())))
            .unwrap();
        gui.drain();
        let peer = &gui.remote_sessions["a"];
        assert!(peer.error && !peer.loading);
        assert_eq!(peer.rows[0].name, "proof");
    }
    #[test]
    fn queued_peer_work_is_not_dispatched_after_revocation_or_duplicate() {
        for duplicate in [false, true] {
            let mut gui = LocalGui::new();
            gui.peers = vec![peer("a", "a")];
            gui.remote_busy = true;
            gui.set_expanded(Some("a".into()), true);
            if duplicate {
                gui.peers.push(peer("a", "duplicate"));
            } else {
                gui.peers[0].admitted = false;
            }
            gui.remote_sender
                .send((0, 0, "old".into(), Ok(vec![])))
                .unwrap();
            gui.drain();
            assert!(!gui.remote_busy && gui.remote_pending.is_empty());
            assert!(gui.remote_sessions["a"].rows.is_empty());
        }
    }
    #[gpui::test]
    fn tree_filters_navigation_without_discarding_the_preview(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            let mut ended = row("test-runner");
            ended.alive = false;
            gui.sessions = vec![row("codex-main"), ended];
            gui.preview = Some("saved screen".into());
            gui
        });
        view.update_in(cx, |gui, window, cx| {
            gui.tree_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("/ r u n n e r down");
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.search.as_deref() == Some("runner")
                && gui.tree_rows().len() == 2
                && matches!(&gui.focused_row, TreeRow::Session(_, name, _) if name == "test-runner")
                && gui.preview.as_ref().map(|screen| screen.text.as_str()) == Some("saved screen")
        }));
        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("!");
        assert!(
            cx.read(|app| view.read(app).attention_only && view.read(app).tree_rows().len() == 2)
        );
    }

    #[gpui::test]
    #[cfg(not(target_os = "ios"))]
    fn sidebar_toggles_preserve_tree_shortcuts_and_focus(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            let mut failed = row("failed");
            failed.alive = false;
            gui.sessions = vec![row("agent"), failed];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            let live_focus = cx.focus_handle();
            gui.live_focus = Some(live_focus);
            gui.open_session_composer(window, cx);
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui
        });
        view.update_in(cx, |gui, window, cx| {
            gui.attention_focus.as_ref().unwrap().focus(window, cx);
            gui.tick(window, cx);
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        view.update_in(cx, |gui, window, _| {
            assert!(gui.attention_only);
            assert_eq!(gui.tree_rows().len(), 2);
            assert!(gui.local_expanded);
            assert!(!gui.node_details_requested);
            assert_eq!(gui.selection.as_ref().unwrap().name, "agent");
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
        });
        cx.simulate_keystrokes("!");
        assert!(!view.read_with(cx, |gui, _| gui.attention_only));
        let attention = cx.debug_bounds("tree-filter").unwrap();
        cx.simulate_click(attention.center(), gpui::Modifiers::none());
        assert!(view.read_with(cx, |gui, _| gui.attention_only));

        view.update_in(cx, |gui, window, cx| {
            gui.keys_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(cx.debug_bounds("tree-shortcuts").is_some());
        view.update_in(cx, |gui, window, _| {
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
        });
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("tree-shortcuts").is_none());
        cx.simulate_keystrokes("?");
        assert!(cx.debug_bounds("tree-shortcuts").is_some());
        let keys = cx.debug_bounds("tree-help").unwrap();
        cx.simulate_click(keys.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("tree-shortcuts").is_none());
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn right_click_on_unavailable_session_only_opens_the_context_menu(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.preview_busy = true;
            gui.remote_busy = true;
            gui.local_expanded = true;
            let mut unavailable = row("unavailable");
            unavailable.unavailable = true;
            gui.sessions = vec![unavailable];
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        assert!(cx.debug_bounds("session-context-menu").is_none());
        let row = cx.debug_bounds("session-0").unwrap();
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Right,
            position: row.center(),
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        assert!(!cx.has_pending_prompt());
        let action = cx.debug_bounds("session-menu-force-close").unwrap();
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.force_close_notice.is_none()
                && gui.selection.is_none()
                && gui.sessions.len() == 1
                && gui
                    .session_menu
                    .as_ref()
                    .is_some_and(|(_, target)| target.name == "unavailable")
        }));
        cx.simulate_click(action.center(), gpui::Modifiers::none());
        assert!(cx.has_pending_prompt());
        assert!(cx.debug_bounds("session-context-menu").is_none());
        cx.simulate_prompt_answer("Cancel");
        assert!(cx.read(|app| view.read(app).force_close_notice.is_none()));
    }

    #[gpui::test]
    fn node_selection_shows_details_and_session_selection_restores_the_pane(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.preview_busy = true;
            gui.remote_busy = true;
            gui.sessions = vec![row("local")];
            gui.peers = vec![peer("a", "alpha")];
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(650.)));
        let peer = cx.debug_bounds("node-peer-0").unwrap();
        cx.simulate_click(peer.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).showing_node_details()));
        assert!(cx.debug_bounds("selected-node-status").is_some());
        let session = cx.debug_bounds("session-0").unwrap();
        cx.simulate_click(session.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            !gui.showing_node_details() && gui.selection.as_ref().is_some_and(|s| s.name == "local")
        }));
        assert!(cx.debug_bounds("session-pane").is_some());
    }

    #[gpui::test]
    fn peer_branches_fold_independently_and_preserve_the_preview(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.preview_busy = true;
            gui.remote_busy = true;
            gui.peers = vec![peer("a", "alpha"), peer("b", "beta")];
            gui.sessions = vec![row("local")];
            gui
        });
        for key in ["node-peer-0", "node-peer-1"] {
            let node = cx.debug_bounds(key).unwrap();
            cx.simulate_click(node.center(), gpui::Modifiers::none());
        }
        view.update(cx, |gui, cx| {
            for (id, row_name) in [("a", "remote-a"), ("b", "remote-b")] {
                let state = gui.remote_sessions.get_mut(id).unwrap();
                state.rows = vec![row(row_name)];
                state.loading = false;
            }
            cx.notify();
        });
        let alpha = cx.debug_bounds("node-peer-0").unwrap();
        let child = cx.debug_bounds("peer-session-0-0").unwrap();
        assert!(child.origin.x > alpha.origin.x && child.origin.y > alpha.origin.y);
        assert!(cx.debug_bounds("session-0").is_some());
        assert!(cx.debug_bounds("peer-session-1-0").is_some());
        cx.simulate_click(child.center(), gpui::Modifiers::none());
        view.update(cx, |gui, cx| {
            let (generation, target) = gui.preview_pending.take().unwrap();
            gui.preview_sender
                .send((generation, target, Ok("test snapshot".into())))
                .unwrap();
            gui.drain();
            cx.notify();
        });
        view.update_in(cx, |gui, window, cx| {
            gui.tree_focus.as_ref().unwrap().focus(window, cx)
        });
        cx.simulate_keystrokes("left");
        let alpha_session = TreeRow::session(Some("a".into()), &row("remote-a"));
        let beta_session = TreeRow::session(Some("b".into()), &row("remote-b"));
        assert!(cx.read(|app| {
            let visible = view.read(app).tree_rows();
            !visible.contains(&alpha_session) && visible.contains(&beta_session)
        }));
        assert!(cx.read(|app| view.read(app).preview_received.is_some()));
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .preview
                .as_ref()
                .map(|screen| screen.text.clone()))
                .as_deref(),
            Some("test snapshot")
        );
        cx.simulate_keystrokes("right");
        assert!(cx.read(|app| view.read(app).tree_rows().contains(&alpha_session)));
        cx.simulate_keystrokes("down");
        assert!(cx.read(|app| view.read(app).focused_row == alpha_session));
        let local = cx.debug_bounds("node-local").unwrap();
        cx.simulate_click(local.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            !gui.local_expanded && gui.tree_rows().contains(&beta_session)
        }));
    }
    #[test]
    fn node_replies_reject_old_generations_and_mark_errors_stale() {
        let mut gui = LocalGui::new();
        gui.peers = vec![peer("full-a", "first")];
        gui.expanded_peers.insert("full-a".into());
        gui.nodes_busy = true;
        gui.refresh_nodes();
        let old = gui.nodes_generation;
        gui.refresh_nodes();
        let current = gui.nodes_generation;
        gui.nodes_pending = false;
        gui.nodes_sender
            .send((old, Ok(vec![peer("wrong", "stale")])))
            .unwrap();
        gui.drain();
        assert!(gui.nodes_loading);
        assert_eq!(gui.peers[0].fingerprint, "full-a");
        gui.nodes_busy = true;
        gui.nodes_sender
            .send((current, Err("unavailable".into())))
            .unwrap();
        gui.drain();
        assert!(gui.nodes_error);
        assert_eq!(gui.peers[0].fingerprint, "full-a");
        assert!(gui.expanded_peers.contains("full-a"));
        assert!(!gui.peer_current("full-a"));
    }
    fn row(name: &str) -> Session {
        Session {
            name: name.into(),
            instance_id: Some("instance".into()),
            alive: true,
            unavailable: false,
            decoration: None,
            leader: None,
        }
    }
    #[test]
    fn butler_display_data_requires_matching_instance_and_removes_style_codes() {
        use remuda_core::session_view::{SessionView, ViewEntry};

        let summary: remuda_core::SessionSummary = serde_json::from_value(serde_json::json!({
            "name": "agent",
            "instance_id": "new",
            "alive": true,
            "idle": { "secs": 0, "nanos": 0 },
            "size": { "cols": 80, "rows": 24 },
            "attached": false,
        }))
        .unwrap();
        let entry = ViewEntry {
            name: "agent".into(),
            instance_id: "new".into(),
            lines: vec!["🏇 \x1b[1magent\x1b[0m  \x1b[2mCodex · model-a · 23K 18%\x1b[0m".into()],
        };
        let view = SessionView::new(vec![summary.clone()], 1, vec![entry.clone()]);
        let rows = session_rows(vec![summary.clone()], Some(view.clone()));
        let decoration = rows[0].decoration.as_ref().unwrap();
        assert_eq!(decoration.glyph, "🏇");
        assert_eq!(decoration.detail, "Codex · model-a · 23K 18%");

        let mut replacement = summary;
        replacement.instance_id = Some("replacement".into());
        assert!(session_rows(vec![replacement], Some(view))[0]
            .decoration
            .is_none());
    }

    #[gpui::test]
    fn enter_on_a_session_opens_a_local_draft(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.focused_row = TreeRow::session(None, &gui.sessions[0]);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            gui.tree_focus = Some(focus);
            gui
        });
        cx.simulate_keystrokes("enter h space i");
        assert!(cx.debug_bounds("line-composer").is_some());
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"h i\r"
        );
        cx.simulate_keystrokes("escape");
        assert!(cx.read(|app| view.read(app).line_input.is_none()));
    }

    #[gpui::test]
    fn composer_keys_edit_lines_and_restore_draft_after_recalling_history(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.focused_row = TreeRow::session(None, &gui.sessions[0]);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            gui.tree_focus = Some(focus);
            gui
        });
        cx.simulate_keystrokes("enter");
        view.update_in(cx, |gui, window, cx| {
            let editor = gui.line_input.as_mut().unwrap();
            editor.insert("previous input", window, cx);
            let bytes = editor.bytes(cx).unwrap();
            editor.acknowledge(&bytes, window, cx);
            cx.notify();
        });
        cx.simulate_keystrokes("escape enter a b c shift-enter x y z ctrl-a ctrl-f up");
        // Keep the same column in the first line. Backspace proves the
        // cursor moved into the draft before Up reaches the history.
        cx.simulate_keystrokes("backspace ctrl-e ctrl-b up");
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"previous input\r",
        );
        // Down restores the original draft and its cursor between b and c.
        cx.simulate_keystrokes("down ctrl-k");
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"b\nxyz\r",
        );
    }

    #[test]
    fn workspace_catalog_policy_drives_refresh_and_tick() {
        struct InjectedCatalog;

        impl CatalogCoordinator for InjectedCatalog {
            fn refresh(&self, gui: &mut LocalGui, target: CatalogTarget) {
                gui.search = Some(match target {
                    CatalogTarget::Sessions | CatalogTarget::SessionsSoon => "sessions".into(),
                    CatalogTarget::Nodes => "nodes".into(),
                    CatalogTarget::Peer(node) => node,
                });
            }

            fn tick(&self, gui: &mut LocalGui, now: Instant) {
                gui.next_session_refresh = now;
            }
        }

        let mut gui = LocalGui::new();
        gui.catalog = Arc::new(InjectedCatalog);
        gui.refresh();
        assert_eq!(gui.search.as_deref(), Some("sessions"));
        gui.refresh_nodes();
        assert_eq!(gui.search.as_deref(), Some("nodes"));
        gui.refresh_peer("peer".into());
        assert_eq!(gui.search.as_deref(), Some("peer"));
        let now = Instant::now();
        gui.tick_catalog(now);
        assert_eq!(gui.next_session_refresh, now);
        assert!(!gui.busy);
    }

    #[test]
    fn stale_reply_is_ignored_and_failure_preserves_old_rows() {
        let mut gui = LocalGui::new();
        gui.sessions = vec![row("old")];
        gui.busy = true;
        gui.refresh();
        let old = gui.generation;
        gui.refresh();
        let latest = gui.generation;
        gui.pending = false;
        gui.sender.send((old, Ok(vec![row("wrong")]))).unwrap();
        gui.drain();
        assert_eq!(gui.sessions, vec![row("old")]);
        assert!(gui.loading);
        gui.busy = true;
        gui.sender.send((latest, Err("offline".into()))).unwrap();
        gui.drain();
        assert!(gui.error);
        assert!(!gui.loading);
        assert_eq!(gui.sessions, vec![row("old")]);
        gui.busy = true;
        gui.refresh();
        let current = gui.generation;
        gui.pending = false;
        gui.sender.send((current, Ok(vec![]))).unwrap();
        gui.drain();
        assert!(!gui.error);
        assert!(gui.sessions.is_empty());
    }
    #[test]
    fn selected_snapshot_survives_interruption_and_reorder_until_instance_replacement() {
        let mut gui = LocalGui::new();
        gui.preview_busy = true;
        gui.sessions = vec![row("proof"), row("other")];
        gui.select_session(None, row("proof"));
        gui.preview = Some("last known screen".into());
        gui.preview_received = Some(Instant::now());

        gui.sender.send((0, Err("offline".into()))).unwrap();
        gui.drain();
        assert_eq!(gui.selection.as_ref().unwrap().name, "proof");
        assert_eq!(gui.preview.as_ref().unwrap().text, "last known screen");

        gui.sender
            .send((0, Ok(vec![row("other"), row("proof")])))
            .unwrap();
        gui.drain();
        assert_eq!(gui.selection.as_ref().unwrap().name, "proof");
        assert!(gui.selection_current(gui.selection.as_ref().unwrap()));

        let mut replacement = row("proof");
        replacement.instance_id = Some("replacement".into());
        gui.sender.send((0, Ok(vec![replacement]))).unwrap();
        gui.drain();
        assert!(
            gui.preview.is_none(),
            "a positive replacement must retire the old screen"
        );
        assert!(!gui.selection_current(gui.selection.as_ref().unwrap()));
    }

    #[test]
    fn preview_requires_current_unique_instance_and_fences_late_replies() {
        let mut gui = LocalGui::new();
        gui.preview_busy = true;
        gui.sessions = vec![row("one"), row("two")];
        gui.select_session(None, row("one"));
        let (old, selected) = gui.preview_pending.take().unwrap();
        gui.select_session(None, row("two"));
        gui.preview_pending = None;
        gui.preview_sender
            .send((old, selected, Ok("stale".into())))
            .unwrap();
        gui.drain();
        assert!(gui.preview.is_none());
        gui.preview_busy = true;
        gui.select_session(None, row("one"));
        let (generation, selection) = gui.preview_pending.take().unwrap();
        gui.sessions[0].instance_id = Some("replacement".into());
        gui.preview_sender
            .send((generation, selection, Ok("stale".into())))
            .unwrap();
        gui.drain();
        assert!(gui.preview.is_none());
        gui.sessions = vec![row("one"), row("one")];
        gui.select_session(None, row("one"));
        assert!(gui.selection.is_none());
        gui.sessions = vec![row("one")];
        gui.error = true;
        gui.select_session(None, row("one"));
        assert!(gui.selection.is_none());
    }
    #[gpui::test]
    fn clicking_session_displays_current_snapshot(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.preview_busy = true;
            gui.sessions = vec![row("local")];
            gui
        });
        let session = cx.debug_bounds("session-0").unwrap();
        cx.simulate_click(session.center(), gpui::Modifiers::none());
        view.update(cx, |gui, cx| {
            let (generation, selection) = gui.preview_pending.take().unwrap();
            gui.preview_sender
                .send((generation, selection, Ok("screen text".into())))
                .unwrap();
            gui.drain();
            cx.notify();
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.tree_focus.as_ref().unwrap().focus(window, cx)
        });
        let editor = cx.debug_bounds("line-composer").unwrap();
        cx.simulate_click(editor.center(), gpui::Modifiers::none());
        view.update_in(cx, |gui, window, cx| {
            let editor = gui.line_input.as_ref().unwrap().state.read(cx);
            assert!(gpui::Focusable::focus_handle(editor, cx).is_focused(window));
            assert!(editor
                .cursor_layout()
                .is_some_and(|(bounds, _)| bounds.size.height > px(0.)));
        });
        cx.simulate_keystrokes("a");
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .line_input
                .as_ref()
                .unwrap()
                .bytes(app)
                .unwrap()),
            b"a\r"
        );
        assert!(cx.debug_bounds("preview").is_some());
        assert_eq!(
            cx.read(|app| view
                .read(app)
                .preview
                .as_ref()
                .map(|screen| screen.text.clone()))
                .as_deref(),
            Some("screen text")
        );
    }
    #[gpui::test]
    fn session_sidebar_scrolls_without_scrolling_the_terminal(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.sessions = (0..70).map(|i| row(&format!("agent-{i}"))).collect();
            gui
        });
        cx.simulate_resize(gpui::size(px(1000.), px(540.)));
        let tree = cx.read(|app| view.read(app).tree_scroll.bounds());
        cx.simulate_event(gpui::ScrollEvent {
            position: tree.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -6.)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        let offset = cx.read(|app| {
            let gui = view.read(app);
            assert_eq!(gui.terminal_scroll.offset, 0);
            assert!(gui.tree_scroll.offset().y < px(0.));
            gui.tree_scroll.offset().y
        });
        let track = gpui::point(tree.right() - px(6.), tree.bottom() - px(10.));
        cx.simulate_click(track, gpui::Modifiers::none());
        assert!(cx.read(|app| {
            let gui = view.read(app);
            gui.tree_scroll.offset().y < offset && gui.terminal_scroll.offset == 0
        }));
    }

    #[gpui::test]
    fn detached_terminal_drag_focuses_the_pane_and_copies(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            gui.preview = Some(
                Screen::from_cells(vec![vec![remuda_core::agent::StyledCell {
                    text: "shell output".into(),
                    ..Default::default()
                }]])
                .unwrap(),
            );
            let sidebar = cx.focus_handle();
            sidebar.focus(window, cx);
            gui.tree_focus = Some(sidebar);
            gui
        });
        let screen = cx.debug_bounds("selectable-terminal").unwrap();
        let start = gpui::point(screen.left() + px(1.), screen.center().y);
        let end = gpui::point(screen.left() + px(150.), screen.center().y);
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: start,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            pressed_button: Some(gpui::MouseButton::Left),
            position: end,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: end,
            ..Default::default()
        });
        cx.simulate_keystrokes("ctrl-shift-c");
        assert_eq!(
            cx.read(|app| app.read_from_clipboard().unwrap().text().unwrap()),
            "shell output"
        );
    }

    #[gpui::test]
    fn detached_terminal_enter_and_wheel_use_the_selected_session(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            gui.preview = Some(Screen {
                scrollback_len: 12,
                ..Screen::default()
            });
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            gui.live_focus = Some(focus);
            gui
        });
        let terminal = cx.debug_bounds("preview").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: terminal.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(cx.read(|app| view.read(app).terminal_scroll.offset), 3);
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("line-composer").is_some());
        assert!(cx.read(|app| view.read(app).line_input.is_some()));
    }

    #[test]
    fn preview_peer_revocation_and_refresh_discard_queued_work() {
        let mut gui = LocalGui::new();
        gui.preview_busy = true;
        gui.peers = vec![peer("full", "peer")];
        gui.remote_sessions.insert(
            "full".into(),
            PeerSessions {
                rows: vec![row("one")],
                ..Default::default()
            },
        );
        gui.select_session(Some("full".into()), row("one"));
        gui.peers[0].admitted = false;
        gui.preview_sender
            .send((
                0,
                Selection {
                    peer: None,
                    name: "old".into(),
                    instance: "old".into(),
                },
                Ok("old".into()),
            ))
            .unwrap();
        gui.drain();
        assert!(!gui.preview_busy && gui.preview_pending.is_none());
        assert!(gui.preview.is_none());
        gui.nodes_busy = true;
        gui.refresh_nodes();
        assert!(gui.selection.is_none());
    }
    #[test]
    fn labels_escape_controls_and_literal_escapes() {
        assert_ne!(label("\u{1b}"), label("\\u{1b}"));
        assert!(label("a\u{202e}b").contains("\\u{202e}"));
        assert_eq!(label("한글"), "\"한글\"");
    }
    #[gpui::test]
    fn stale_node_cannot_reopen_after_it_is_collapsed(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.remote_busy = true;
            gui.peers = vec![peer("full-a", "peer")];
            gui
        });
        let button = cx.debug_bounds("node-peer-0").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).expanded_peers.contains("full-a")));
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        view.update(cx, |gui, cx| {
            gui.nodes_loading = true;
            cx.notify();
        });
        let button = cx.debug_bounds("node-peer-0").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).expanded_peers.is_empty()));
    }
    #[gpui::test]
    fn workspace_touch_profile_controls_composer_and_divider(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let platform = WorkspacePlatform::touch(|window| Bounds {
                origin: gpui::point(px(0.), px(20.)),
                size: gpui::size(window.viewport_size().width, px(200.)),
            });
            let mut gui = LocalGui::with_platform(platform);
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            gui.line_input = Some(line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            ));
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        assert!(cx.debug_bounds("send-terminal-line").is_some());
        assert!(cx.debug_bounds("tree-find").is_none());
        assert_eq!(cx.debug_bounds("session-sidebar").unwrap().top(), px(20.));
        cx.simulate_resize(gpui::size(px(1000.), px(620.)));
        assert_eq!(
            cx.debug_bounds("sidebar-divider").unwrap().size.width,
            px(20.)
        );
    }

    #[gpui::test]
    fn workspace_composer_keeps_the_draft_during_temporary_interruption(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("keep this draft", window, cx));
            gui.line_input = Some(editor);
            gui.loading = true;
            assert!(!gui.input_current());
            assert_eq!(
                gui.line_input
                    .as_ref()
                    .and_then(|editor| editor.bytes(cx).ok()),
                Some(b"keep this draft\r".to_vec())
            );
            gui.loading = false;
            assert!(gui.input_current());
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
    }

    #[gpui::test]
    fn workspace_composer_clears_only_the_unchanged_acknowledged_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = cx.add_window_view(|window, cx| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            let editor = line_input::LineInput::with_history(
                Default::default(),
                gui.platform.composer,
                window,
                cx,
            );
            assert!(editor.insert("draft", window, cx));
            gui.line_submission.queued(editor.bytes(cx).unwrap());
            assert!(editor.insert(" edited", window, cx));
            gui.line_input = Some(editor);

            gui.apply_live_event(live_session::Event::Applied, window, cx);
            let editor = gui.line_input.as_ref().unwrap();
            assert_eq!(editor.bytes(cx).unwrap(), b"draft edited\r");

            gui.line_submission.queued(editor.bytes(cx).unwrap());
            gui.apply_live_event(live_session::Event::NotAcknowledged, window, cx);
            assert!(!gui.line_submission.is_pending());
            assert!(gui.live_notice.unwrap().contains("unconfirmed"));
            gui.apply_live_event(live_session::Event::Applied, window, cx);
            let editor = gui.line_input.as_ref().unwrap();
            assert_eq!(editor.bytes(cx).unwrap(), b"draft edited\r");

            gui.line_submission.queued(editor.bytes(cx).unwrap());
            gui.apply_live_event(live_session::Event::Applied, window, cx);
            assert_eq!(gui.line_input.as_ref().unwrap().bytes(cx).unwrap(), b"\r");
            gui
        });
        assert!(cx.debug_bounds("line-composer").is_some());
    }

    #[gpui::test]
    fn session_action_buttons_keep_the_connection_until_detach_is_activated(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.sessions = vec![row("agent")];
            gui.preview_busy = true;
            gui.select_session(None, gui.sessions[0].clone());
            gui
        });
        assert!(cx.debug_bounds("attach-session").is_some());
        view.update_in(cx, |gui, window, cx| {
            gui.session_action_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(cx.debug_bounds("line-composer").is_some());
        view.update_in(cx, |gui, window, cx| {
            assert!(gui
                .live_focus
                .as_ref()
                .unwrap()
                .contains_focused(window, cx));
            gui.line_input.as_ref().unwrap().insert("draft", window, cx);
            gui.session_action_focus.as_ref().unwrap().focus(window, cx);
            gui.tick(window, cx);
            assert_eq!(
                gui.line_input.as_ref().unwrap().bytes(cx).unwrap(),
                b"draft\r"
            );
        });
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert!(cx.debug_bounds("line-composer").is_none());
        view.update_in(cx, |gui, window, _| {
            assert!(gui.live.is_none());
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
        });
        let compose = cx.debug_bounds("attach-session").unwrap();
        cx.simulate_click(compose.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("line-composer").is_some());
        let detach = cx.debug_bounds("detach-session").unwrap();
        cx.simulate_click(detach.center(), gpui::Modifiers::none());
        assert!(cx.debug_bounds("line-composer").is_none());
    }

    #[gpui::test]
    fn refresh_click_starts_new_generation(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| {
            let mut gui = LocalGui::new();
            gui.busy = true;
            gui.sessions = vec![row("local")];
            gui
        });
        let button = cx.debug_bounds("refresh").expect("refresh rendered");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        assert!(cx.read(|app| view.read(app).loading));
        assert_eq!(cx.read(|app| view.read(app).generation), 1);
        assert_eq!(
            cx.read(|app| view.read(app).sessions[0].name.clone()),
            "local"
        );
        view.update_in(cx, |gui, window, cx| {
            assert!(gui.tree_focus.as_ref().unwrap().is_focused(window));
            gui.refresh_focus.as_ref().unwrap().focus(window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        view.update_in(cx, |gui, window, _| {
            assert_eq!(gui.generation, 2);
            assert!(!gui.node_details_requested);
            assert!(gui.refresh_focus.as_ref().unwrap().is_focused(window));
        });
    }
}
