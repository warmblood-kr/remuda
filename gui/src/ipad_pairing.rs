use crate::cluster_status::Reachability;
use crate::paired_route::{BoundPairedTarget, PairedRoute};
use crate::theme::theme;
use crate::{
    terminal_view::Screen, CatalogCoordinator, CatalogEffect, CatalogInterest, CatalogState,
    CatalogTarget, LocalGui, Peer, Selection, Session,
};
use gpui::{
    div, prelude::*, px, rgb, App, Bounds, ClickEvent, Context, Entity, InteractiveElement, Pixels,
    Render, ScrollEvent, ScrollSource, StatefulInteractiveElement, Styled, Subscription,
    TextInputAction, TouchPhase, Window, WindowBounds, WindowOptions,
};
use gpui_kit::base::input::{Input, InputEvent, InputState};
use remuda_core::protocol::{Request, Response};
use remuda_core::workspace_refresh::{RefreshLane, RefreshTicket};
use remuda_native::{
    cluster::join_line::{validate_endpoint, JoinLine, OperatorJoinLine},
    net::join::{self, ClientNodeSessions, ClientTerminalInput, OperatorGateway},
    strict_input::InputTransport,
};
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    passwords::{
        delete_generic_password, generic_password, set_generic_password_options, PasswordOptions,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

const QR_URL_PREFIX: &str = "remuda-ipad://pair?invite=";

const KEYCHAIN_SERVICE: &str = "dev.remuda.ipad-local.client-key";
const PROFILES_ACCOUNT: &str = "cluster-profiles-v1";
const ITEM_NOT_FOUND: i32 = -25300;

pub(super) enum Invitation {
    Client(JoinLine),
    Operator(OperatorJoinLine),
}

impl Invitation {
    fn decode(line: &str) -> io::Result<Self> {
        if line.starts_with("remuda-operator-join-v1 ") {
            OperatorJoinLine::decode(line).map(Self::Operator)
        } else {
            JoinLine::decode_client(line).map(Self::Client)
        }
    }

    fn issuer(&self) -> &JoinLine {
        match self {
            Self::Client(invite) => invite,
            Self::Operator(invite) => &invite.invitation,
        }
    }
}

#[derive(Default)]
struct Pairing {
    invite: Option<Invitation>,
    busy: bool,
    profiles: Profiles,
    form: Option<ClusterForm>,
    storage_available: bool,
    status: String,
    workspace: Option<Entity<LocalGui>>,
    actions: Option<SocketAddr>,
    confirming_removal: Option<SocketAddr>,
    swipe: Option<(SocketAddr, f32, f32)>,
}

type PairedCatalogReply = (Option<OperatorGateway>, io::Result<Vec<ClientNodeSessions>>);

pub(super) struct PairedWorkspace {
    connection: PairedConnection,
    next_refresh: Instant,
    list_failures: u8,
    node_failures: std::collections::HashMap<String, u8>,
    refresh_lane: RefreshLane,
    refresh: Option<(RefreshTicket, mpsc::Receiver<PairedCatalogReply>)>,
}

struct PairedCatalog;

impl CatalogCoordinator for PairedCatalog {
    fn refresh(
        &self,
        state: &mut CatalogState,
        target: CatalogTarget,
        _interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        if matches!(
            target,
            CatalogTarget::Sessions | CatalogTarget::SessionsSoon
        ) {
            state.start_paired_catalog(now);
        }
        Vec::new()
    }

    fn tick(
        &self,
        state: &mut CatalogState,
        interest: CatalogInterest<'_>,
        now: Instant,
    ) -> Vec<CatalogEffect> {
        state.advance_paired_catalog(now, interest.selected_peer)
    }
}

#[derive(Clone)]
pub(crate) struct PairedTransport {
    profile: Arc<Profile>,
    bound: BoundPairedTarget,
    pub(crate) cancelled: Arc<AtomicBool>,
}

impl PairedTransport {
    pub(crate) fn source_node(&self) -> &str {
        &self.bound.target.node
    }

    pub(crate) fn read_session_file(&self, uri: &str) -> Result<Vec<u8>, String> {
        let (key, private) = self
            .profile
            .credentials()
            .map_err(|error| error.to_string())?;
        let standby = self.bound.standby();
        remuda_native::net::browser::read_session_file_using(
            &self.bound.target.name,
            &self.bound.target.instance_id,
            uri,
            |request| {
                let Request::ReadSessionFile {
                    name,
                    instance_id,
                    uri,
                    offset,
                    revision,
                } = request
                else {
                    return Err(io::Error::other("Unsupported document operation."));
                };
                join::client_session_file_with_standby(
                    self.profile.address,
                    &key,
                    &private,
                    timestamp()?,
                    &join::ClientSessionFile {
                        node: self.bound.target.node.clone(),
                        name,
                        instance_id,
                        uri,
                        offset,
                        revision,
                    },
                    standby.as_ref(),
                )
            },
        )
        .map_err(|error| error.to_string())
    }

    pub(super) fn screen(
        &self,
        scrollback: usize,
    ) -> Result<Screen, remuda_native::session_preview::CaptureFailure> {
        use remuda_native::session_preview::{
            decode_capture, CaptureFailure, CaptureIdentity, PreviewOutput,
        };

        let (key, private) = self
            .profile
            .credentials()
            .map_err(|error| CaptureFailure::from_io(&error))?;
        let standby = self.bound.standby();
        let (reply, _) = join::client_terminal_capture_with_standby(
            self.profile.address,
            &key,
            &private,
            timestamp().map_err(|error| CaptureFailure::from_io(&error))?,
            &self.bound.target,
            scrollback,
            standby.as_ref(),
        )
        .map_err(|error| CaptureFailure::from_io(&error))?;
        decode_capture(
            Ok(reply),
            Some(&self.bound.target.instance_id),
            CaptureIdentity::Exact,
            PreviewOutput::Compact,
            true,
        )
        .map_err(|error| error.failure)
        .and_then(crate::preview::styled)
    }
}

impl InputTransport for PairedTransport {
    fn send(&mut self, request: &Request) -> io::Result<Response> {
        if let Request::InstanceMouseState { name, instance_id } = request {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(io::Error::other("Terminal input detached."));
            }
            if name != &self.bound.target.name || instance_id != &self.bound.target.instance_id {
                return Ok(Response::WrongInstance);
            }
            let (key, private) = self.profile.credentials()?;
            return join::client_terminal_mouse_state_with_standby(
                self.profile.address,
                &key,
                &private,
                timestamp()?,
                &self.bound.target,
                self.bound.standby().as_ref(),
            );
        }
        let (name, instance_id, client_id, seq, bytes, line) = match request {
            Request::Input {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
            } => (name, instance_id, client_id, seq, bytes, false),
            Request::RemoteInputLine {
                name,
                instance_id,
                client_id,
                seq,
                bytes,
            } => (name, instance_id, client_id, seq, bytes, true),
            _ => return Err(io::Error::other("Unsupported terminal operation.")),
        };
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("Terminal input detached."));
        }
        if name != &self.bound.target.name || instance_id != &self.bound.target.instance_id {
            return Ok(Response::WrongInstance);
        }
        let (key, private) = self.profile.credentials()?;
        let standby = self.bound.standby();
        join::client_terminal_input_via_ready_gateway(
            self.profile.address,
            &key,
            &private,
            timestamp()?,
            &ClientTerminalInput {
                node: self.bound.target.node.clone(),
                name: name.clone(),
                instance_id: instance_id.clone(),
                client_id: client_id.clone(),
                seq: *seq,
                bytes: bytes.clone(),
                line,
            },
            standby.as_ref(),
        )
    }
}

struct ClusterForm {
    editing: Option<SocketAddr>,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    _name_enter: Subscription,
    _endpoint_enter: Subscription,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Profiles {
    entries: Vec<Profile>,
    selected: Option<SocketAddr>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Profile {
    name: String,
    address: SocketAddr,
    issuer: Option<String>,
    #[serde(default)]
    public_key: Option<[u8; 32]>,
    #[serde(default)]
    credential_address: Option<SocketAddr>,
    #[serde(default)]
    standby: Option<OperatorGateway>,
    #[serde(default)]
    standby_fingerprint: Option<String>,
}

#[derive(Clone)]
pub(super) struct PairedConnection {
    profile: Arc<Profile>,
    route: PairedRoute,
}

impl PairedConnection {
    fn new(mut profile: Profile) -> Self {
        let route = PairedRoute::new(profile.issuer.clone(), profile.standby.take());
        Self {
            profile: Arc::new(profile),
            route,
        }
    }

    pub(super) fn primary_label(&self) -> String {
        self.route
            .read(|route| route.primary_label.clone())
            .unwrap_or_else(|| "Cluster".into())
    }

    fn transport(&self, peer: Option<&str>, name: &str, instance: &str) -> Option<PairedTransport> {
        Some(PairedTransport {
            profile: Arc::clone(&self.profile),
            bound: self.route.bind(peer, name, instance)?,
            cancelled: Default::default(),
        })
    }

    pub(super) fn terminal_transport(&self, selection: &Selection) -> Option<PairedTransport> {
        self.transport(
            selection.peer.as_deref(),
            &selection.name,
            &selection.instance,
        )
    }
}

#[derive(Clone)]
pub(crate) struct PairedDrive(PairedConnection);

impl PairedDrive {
    pub(crate) fn is_operator(&self) -> bool {
        self.0.profile.standby_fingerprint.is_some()
            || self.0.route.read(|route| route.standby.is_some())
    }

    pub(crate) fn workspace_request(&self, request: &Request) -> io::Result<Response> {
        use remuda_core::protocol::WorkspaceDocumentOp;
        let (primary, standby) = self
            .0
            .route
            .read(|route| (route.primary.clone(), route.standby.clone()));
        let (source, operation) = match request {
            Request::WorkspaceDocument(WorkspaceDocumentOp::Peers) => {
                (None, &WorkspaceDocumentOp::Peers)
            }
            Request::WorkspaceDocument(operation) => (primary.as_deref(), operation),
            Request::WorkspacePeerDocument { peer, operation } => (Some(peer.as_str()), operation),
            _ => return Err(io::Error::other("unsupported operator document request")),
        };
        let (key, private) = self.0.profile.credentials()?;
        let response = join::operator_workspace_document(
            self.0.profile.address,
            &key,
            &private,
            timestamp()?,
            source,
            operation,
            standby.as_ref(),
        )?;
        if matches!(operation, WorkspaceDocumentOp::Peers) {
            if let Response::Value(value) = response {
                use remuda_native::net::browser::Reply;
                if let Reply::WorkspacePeers(mut peers) = serde_json::from_str(&value)? {
                    peers.retain(|peer| Some(peer.as_str()) != primary.as_deref());
                    return Ok(Response::Value(serde_json::to_string(
                        &Reply::WorkspacePeers(peers),
                    )?));
                }
                return Ok(Response::Value(value));
            }
        }
        Ok(response)
    }

    pub(crate) fn terminal_file_source(
        &self,
        peer: Option<&str>,
        name: &str,
        instance: &str,
    ) -> Option<PairedTransport> {
        self.0.transport(peer, name, instance)
    }

    pub(crate) fn document_source(
        &self,
        origin: &remuda_core::protocol::BrowserDocumentOrigin,
    ) -> PairedTransport {
        self.0
            .transport(Some(&origin.node), &origin.session, &origin.instance_id)
            .expect("a document origin supplies its own source node")
    }

    pub(crate) fn list(
        &self,
        operation: &remuda_native::net::browser::Operation,
    ) -> Result<remuda_native::net::browser::DriveListing, String> {
        use remuda_native::net::browser::Reply;
        let (key, private) = self
            .0
            .profile
            .credentials()
            .map_err(|error| error.to_string())?;
        let now = timestamp().map_err(|error| error.to_string())?;
        let standby = self.0.route.standby();
        match join::client_drive_with_standby(
            self.0.profile.address,
            &key,
            &private,
            now,
            operation,
            standby.as_ref(),
        )
        .map_err(|error| error.to_string())?
        {
            Reply::Directory(listing) => Ok(listing),
            Reply::Denied => {
                Err("This node has not shared that Drive folder with the iPad.".into())
            }
            _ => Err("Could not load Drive.".into()),
        }
    }

    pub(crate) fn read(&self, uri: &str) -> Result<Vec<u8>, String> {
        let (key, private) = self
            .0
            .profile
            .credentials()
            .map_err(|error| error.to_string())?;
        let now = timestamp().map_err(|error| error.to_string())?;
        let standby = self.0.route.standby();
        join::client_read_drive_with_standby(
            self.0.profile.address,
            &key,
            &private,
            now,
            uri,
            standby.as_ref(),
        )
        .map_err(|error| error.to_string())
    }
}

impl Profile {
    fn credentials(&self) -> io::Result<([u8; 32], Zeroizing<Vec<u8>>)> {
        let issuer = self
            .issuer
            .as_deref()
            .ok_or_else(|| io::Error::other("Pair this cluster first."))?;
        let key = self
            .public_key
            .ok_or_else(|| io::Error::other("Pair this cluster first."))?;
        let account = key_account(self.credential_address(), issuer);
        let options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, &account);
        let private = Zeroizing::new(generic_password(options).map_err(io::Error::other)?);
        Ok((key, private))
    }

    fn credential_address(&self) -> SocketAddr {
        self.credential_address.unwrap_or(self.address)
    }
}

impl Profiles {
    fn load() -> io::Result<Self> {
        let options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, PROFILES_ACCOUNT);
        match generic_password(options) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(err) if err.code() == ITEM_NOT_FOUND => Ok(Self::default()),
            Err(err) => Err(io::Error::other(err)),
        }
    }

    fn save(&self) -> io::Result<()> {
        store_entry(PROFILES_ACCOUNT, &serde_json::to_vec(self)?)
    }

    fn selected(&self) -> Option<&Profile> {
        self.entries
            .iter()
            .find(|entry| Some(entry.address) == self.selected)
    }
}

pub(super) fn open(
    cx: &mut App,
    bounds: Bounds<Pixels>,
    links: async_channel::Receiver<Invitation>,
) {
    gpui_kit::init(cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        move |_, cx| {
            cx.new(|cx| {
                cx.spawn(async move |view, cx| {
                    while let Ok(invite) = links.recv().await {
                        if view
                            .update(cx, |view: &mut Pairing, cx| {
                                if !view.busy {
                                    view.invite = Some(invite);
                                    view.status.clear();
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                match Profiles::load() {
                    Ok(profiles) => Pairing {
                        profiles,
                        storage_available: true,
                        ..Pairing::default()
                    },
                    Err(error) => Pairing {
                        status: format!("Could not load saved clusters. {error}"),
                        ..Pairing::default()
                    },
                }
            })
        },
    )
    .expect("open iPad pairing window");
}

pub(super) fn decode_qr_url(url: &str) -> Option<Invitation> {
    let encoded = url.strip_prefix(QR_URL_PREFIX)?;
    if encoded.len() > 768 {
        return None;
    }
    let line = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()?;
    Invitation::decode(&line).ok()
}

impl Pairing {
    fn paste(&mut self, cx: &mut Context<Self>) {
        self.invite = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .and_then(|text| Invitation::decode(text.trim()).ok());
        self.status = if self.invite.is_some() {
            String::new()
        } else {
            "The clipboard does not contain a Remuda client invitation.".into()
        };
        cx.notify();
    }

    fn save_profiles(&mut self, profiles: Profiles) -> io::Result<()> {
        profiles.save()?;
        self.profiles = profiles;
        Ok(())
    }

    fn open_cluster(&mut self, address: SocketAddr, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.actions = None;
        self.confirming_removal = None;
        let mut profiles = self.profiles.clone();
        profiles.selected = Some(address);
        self.invite = None;
        if let Err(error) = self.save_profiles(profiles) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        if self
            .profiles
            .selected()
            .is_some_and(|entry| entry.public_key.is_some())
        {
            self.connect(window, cx);
        } else {
            self.status =
                "Scan a client invitation for this peer address, or paste one below.".into();
            cx.notify();
        }
    }

    fn show_row_actions(&mut self, address: SocketAddr, cx: &mut Context<Self>) {
        if !self.busy {
            self.actions = Some(address);
            self.confirming_removal = None;
            cx.notify();
        }
    }

    fn row_swipe(&mut self, address: SocketAddr, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.busy || event.source != ScrollSource::Touch {
            return;
        }
        if event.touch_phase == TouchPhase::Cancelled {
            self.swipe = None;
            return;
        }
        if event.touch_phase == TouchPhase::Started {
            self.swipe = Some((address, 0., 0.));
        }
        let Some((row, horizontal, vertical)) = &mut self.swipe else {
            return;
        };
        if *row != address {
            return;
        }
        let delta = event.delta.pixel_delta(px(20.));
        *horizontal += f32::from(delta.x);
        *vertical += f32::from(delta.y).abs();
        let swipe = *horizontal < -44. && -*horizontal > *vertical * 1.5;
        if event.touch_phase == TouchPhase::Ended {
            self.swipe = None;
            if swipe {
                self.show_row_actions(address, cx);
                cx.stop_propagation();
            }
        }
    }

    fn open_form(&mut self, profile: Option<Profile>, window: &mut Window, cx: &mut Context<Self>) {
        let editing = profile.as_ref().map(|entry| entry.address);
        let label = profile.map(|entry| entry.name).unwrap_or_default();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. Home")
                .default_value(label)
                .input_action(TextInputAction::Next)
        });
        let endpoint = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. 192.168.100.110:7441")
                .default_value(
                    editing
                        .map(|address| address.to_string())
                        .unwrap_or_default(),
                )
                .input_action(TextInputAction::Done)
        });
        let next = endpoint.downgrade();
        let name_enter = cx.subscribe_in(&name, window, move |_, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let _ = next.update(cx, |input, cx| input.focus(window, cx));
            }
        });
        let endpoint_enter = cx.subscribe_in(&endpoint, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add(cx);
                if this.form.is_none() {
                    window.dismiss_virtual_keyboard();
                }
            }
        });
        self.status.clear();
        self.form = Some(ClusterForm {
            editing,
            name,
            endpoint,
            _name_enter: name_enter,
            _endpoint_enter: endpoint_enter,
        });
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref() else {
            return;
        };
        let editing = form.editing;
        let name = form.name.read(cx).value().trim().to_owned();
        let endpoint = form.endpoint.read(cx).value();
        let endpoint = endpoint.trim();
        let address = endpoint.parse::<SocketAddr>().or_else(|_| {
            endpoint
                .parse::<std::net::IpAddr>()
                .map(|ip| SocketAddr::new(ip, 7441))
        });
        let Ok(address) = address else {
            self.status =
                "Enter the issuer’s LAN or VPN IP address, optionally followed by a port.".into();
            cx.notify();
            return;
        };
        if validate_endpoint(address).is_err() || name.chars().count() > 80 {
            self.status = "Use a valid issuer address and a name up to 80 characters.".into();
            cx.notify();
            return;
        }
        let mut profiles = self.profiles.clone();
        if profiles
            .entries
            .iter()
            .any(|profile| profile.address == address && Some(profile.address) != editing)
        {
            self.status = "That endpoint is already saved.".into();
        } else {
            let name = if name.is_empty() {
                address.to_string()
            } else {
                name
            };
            if let Some(profile) = profiles
                .entries
                .iter_mut()
                .find(|profile| Some(profile.address) == editing)
            {
                if profile.issuer.is_some() {
                    profile.credential_address = Some(profile.credential_address());
                }
                profile.name = name;
                profile.address = address;
            } else {
                profiles.entries.push(Profile {
                    name,
                    address,
                    issuer: None,
                    public_key: None,
                    credential_address: None,
                    standby: None,
                    standby_fingerprint: None,
                });
            }
            profiles.selected = Some(address);
            match self.save_profiles(profiles) {
                Ok(()) => {
                    self.form = None;
                    self.status.clear();
                }
                Err(error) => self.status = error.to_string(),
            }
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(invite) = self.invite.take() else {
            return;
        };
        if !self.storage_available {
            return;
        }
        let standby_fingerprint = match &invite {
            Invitation::Operator(invite) => Some(invite.standby_fingerprint.clone()),
            Invitation::Client(_) => None,
        };
        let address = invite.issuer().issuer_addr;
        let issuer = invite.issuer().issuer_fingerprint.clone();
        let public_key = invite.issuer().issuer_static_pubkey;
        let mut profiles = self.profiles.clone();
        if let Some(entry) = profiles
            .entries
            .iter()
            .find(|entry| entry.address == address)
        {
            if entry
                .issuer
                .as_ref()
                .is_some_and(|previous| previous != &issuer)
            {
                self.status =
                    "This address is paired with a different key. Remove the old key first.".into();
                cx.notify();
                return;
            }
        } else {
            profiles.entries.push(Profile {
                name: address.to_string(),
                address,
                issuer: None,
                public_key: None,
                credential_address: None,
                standby: None,
                standby_fingerprint: None,
            });
        }
        let credential_address = profiles
            .entries
            .iter()
            .find(|entry| entry.address == address)
            .map_or(address, Profile::credential_address);
        if profiles.entries.iter().any(|entry| {
            entry.address != address
                && entry.credential_address() == credential_address
                && entry.issuer.as_deref() == Some(issuer.as_str())
        }) {
            self.status = "This invitation belongs to another saved connection. Edit that connection to use this address.".into();
            cx.notify();
            return;
        }
        if let Some(entry) = profiles
            .entries
            .iter_mut()
            .find(|entry| entry.address == address)
        {
            entry.issuer = Some(issuer);
        }
        self.form = None;
        profiles.selected = Some(address);
        if let Err(error) = self.save_profiles(profiles) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        self.busy = true;
        self.status = "Pairing…".into();
        let pairing = cx
            .background_executor()
            .spawn(async move { redeem(&invite, credential_address) });
        cx.spawn(async move |view, cx| {
            let outcome = pairing.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                view.status = match outcome {
                    Ok(standby) => {
                        let ready = standby.is_some();
                        let mut profiles = view.profiles.clone();
                        if let Some(entry) = profiles
                            .entries
                            .iter_mut()
                            .find(|entry| entry.address == address)
                        {
                            entry.public_key = Some(public_key);
                            entry.standby = standby;
                            entry.standby_fingerprint = standby_fingerprint.clone();
                        }
                        match view.save_profiles(profiles) {
                            Ok(()) if ready => {
                                "Paired. Standby gateway is ready for read access.".into()
                            }
                            Ok(()) => "Paired with the issuing node.".into(),
                            Err(error) => {
                                format!("Paired, but could not save the connection. {error}")
                            }
                        }
                    }
                    Err(error) => format!("Pairing failed. {error}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.profiles.selected().cloned() else {
            return;
        };
        let request = profile.clone();
        self.busy = true;
        self.status = "Connecting…".into();
        let listing = cx
            .background_executor()
            .spawn(async move { request.list() });
        let handle = window.window_handle();
        cx.spawn(async move |view, cx| {
            let result = listing.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.busy = false;
                    match result {
                        Ok(nodes) => {
                            view.workspace =
                                Some(cx.new(|cx| paired_browser(profile, nodes, window, cx)));
                            view.status.clear();
                        }
                        Err(error) => {
                            eprintln!("remuda iPad: cluster open at {}: {error}", profile.address);
                            view.status = format!("Could not open cluster. {error}");
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn remove(&mut self, address: SocketAddr, forget_profile: bool, cx: &mut Context<Self>) {
        let Some(entry) = self
            .profiles
            .entries
            .iter()
            .find(|entry| entry.address == address)
        else {
            return;
        };
        self.actions = None;
        self.confirming_removal = None;
        let removed = entry.issuer.as_ref().map_or(Ok(()), |issuer| {
            remove_entry(&key_account(entry.credential_address(), issuer))
        });
        self.status = match removed {
            Ok(()) => {
                let mut profiles = self.profiles.clone();
                if forget_profile {
                    profiles.entries.retain(|entry| entry.address != address);
                    if profiles.selected == Some(address) {
                        profiles.selected = profiles.entries.first().map(|entry| entry.address);
                    }
                } else if let Some(entry) = profiles
                    .entries
                    .iter_mut()
                    .find(|entry| entry.address == address)
                {
                    entry.issuer = None;
                    entry.public_key = None;
                    entry.credential_address = None;
                }
                match self.save_profiles(profiles) {
                    Ok(()) => String::new(),
                    Err(error) => format!("Could not save the cluster list. {error}"),
                }
            }
            Err(error) => format!("Could not remove the client key. {error}"),
        };
        cx.notify();
    }
}

impl Pairing {
    fn cluster_row(&self, profile: &Profile, cx: &mut Context<Self>) -> impl IntoElement {
        let address = profile.address;
        let paired = profile.public_key.is_some();
        let has_key = profile.issuer.is_some();
        let actions_open = self.actions == Some(address);
        let confirming = self.confirming_removal == Some(address);
        let label = profile.name.clone();
        div()
            .id(gpui::SharedString::from(address.to_string()))
            .rounded_md()
            .bg(rgb(theme().surface))
            .child(
                div()
                    .id("cluster-row-main")
                    .relative()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .child(
                        div()
                            .id("open-cluster")
                            .flex_1()
                            .min_w_0()
                            .p_1()
                            .child(div().truncate().child(label))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme().muted))
                                    .child(format!(
                                        "{address} · {}",
                                        if paired { "Paired" } else { "Needs pairing" },
                                    )),
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                if event.is_secondary() {
                                    this.show_row_actions(address, cx);
                                } else {
                                    this.open_cluster(address, window, cx);
                                }
                            }))
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(move |this, _, _, cx| {
                                    this.show_row_actions(address, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .on_scroll(cx.listener(move |this, event, _, cx| {
                                this.row_swipe(address, event, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("cluster-actions")
                            .aria_label("Cluster actions")
                            .aria_expanded(actions_open)
                            .size(px(44.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xl()
                            .text_color(rgb(theme().info))
                            .child("⋯")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.actions == Some(address) {
                                    this.actions = None;
                                    this.confirming_removal = None;
                                    cx.notify();
                                } else {
                                    this.show_row_actions(address, cx);
                                }
                            })),
                    ),
            )
            .when(actions_open && !confirming, |row| {
                row.child(
                    div()
                        .flex()
                        .gap_2()
                        .px_2()
                        .pb_2()
                        .child(control("edit-cluster", "Edit").on_click(cx.listener(
                            move |this, _, window, cx| {
                                let profile = this
                                    .profiles
                                    .entries
                                    .iter()
                                    .find(|entry| entry.address == address)
                                    .cloned();
                                this.actions = None;
                                this.open_form(profile, window, cx);
                            },
                        )))
                        .child(
                            control(
                                "remove-cluster-action",
                                if has_key {
                                    "Remove Key"
                                } else {
                                    "Remove Cluster"
                                },
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.confirming_removal = Some(address);
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .when(confirming, |row| {
                row.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .px_2()
                        .pb_2()
                        .child(if has_key {
                            "Remove the client key from this iPad? You’ll need to pair again."
                        } else {
                            "Remove this saved cluster from the iPad?"
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(control("cancel-remove", "Cancel").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.confirming_removal = None;
                                        cx.notify();
                                    },
                                )))
                                .child(
                                    control("confirm-remove", "Remove")
                                        .text_color(rgb(theme().danger))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove(address, !has_key, cx)
                                        })),
                                ),
                        ),
                )
            })
    }
}

impl Render for Pairing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = crate::ios_viewport::usable_bounds(window);
        let root = div()
            .id("cluster-screen")
            .bg(rgb(theme().bg))
            .text_color(rgb(theme().fg))
            .w_full()
            .mt(visible.origin.y)
            .h(visible.size.height)
            .overflow_y_scroll()
            .px(px(24.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap_3();
        if let Some(invite) = &self.invite {
            let name = self
                .profiles
                .entries
                .iter()
                .find(|profile| profile.address == invite.issuer().issuer_addr)
                .map(|profile| profile.name.as_str());
            return root
                .child(div().text_xl().child("Pair Cluster"))
                .child(match name {
                    Some(name) => format!("Saved cluster: {name}"),
                    None => "This invitation will add a new saved cluster.".into(),
                })
                .child(format!("Peer address: {}", invite.issuer().issuer_addr))
                .child(invite.issuer().issuer_fingerprint.clone())
                .child("Compare this fingerprint with the one shown on the issuing node.")
                .child(
                    control("confirm-issuer", "Fingerprint matches · Pair")
                        .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                )
                .child(control("cancel-issuer", "Cancel").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.invite = None;
                        cx.notify();
                    },
                )));
        }
        if let Some(workspace) = &self.workspace {
            let name = self
                .profiles
                .selected()
                .map(|profile| profile.name.clone())
                .unwrap_or_default();
            return root
                .px_0()
                .py_0()
                .gap_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .h(px(34.))
                        .gap_2()
                        .px_2()
                        .bg(rgb(theme().panel))
                        .child(
                            div()
                                .id("back-to-clusters")
                                .h_full()
                                .flex()
                                .flex_none()
                                .items_center()
                                .px_2()
                                .text_sm()
                                .text_color(rgb(theme().info))
                                .child("‹ Clusters")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.workspace = None;
                                    this.status.clear();
                                    window.dismiss_virtual_keyboard();
                                    cx.notify();
                                })),
                        )
                        .child(div().min_w_0().truncate().text_sm().child(name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .child(workspace.clone()),
                );
        }
        if let Some(form) = &self.form {
            return root
                .child(
                    div()
                        .text_xl()
                        .flex_none()
                        .child(if form.editing.is_some() {
                            "Edit Cluster"
                        } else {
                            "Add Cluster"
                        }),
                )
                .child(
                    div()
                        .id("cluster-name")
                        .flex_none()
                        .child("Name")
                        .child(input_field("cluster-name-input", &form.name)),
                )
                .child(
                    div()
                        .id("cluster-endpoint")
                        .flex_none()
                        .child("Issuer address (LAN or VPN IP and optional port)")
                        .child(input_field("cluster-peer-input", &form.endpoint)),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap_3()
                        .child(
                            control("save-cluster", "Save Cluster").on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.add(cx);
                                    if this.form.is_none() {
                                        window.dismiss_virtual_keyboard();
                                    }
                                },
                            )),
                        )
                        .child(control("cancel-cluster", "Cancel").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.form = None;
                                this.status.clear();
                                window.dismiss_virtual_keyboard();
                                cx.notify();
                            },
                        ))),
                )
                .when(!self.status.is_empty(), |root| {
                    root.child(div().flex_none().child(self.status.clone()))
                });
        }
        root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(div().text_xl().child("Clusters"))
                .when(!self.busy && self.storage_available, |header| {
                    header.child(
                        div()
                            .id("add-cluster")
                            .aria_label("Add Cluster")
                            .size(px(44.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xl()
                            .rounded_md()
                            .bg(rgb(theme().selected))
                            .child("+")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_form(None, window, cx)),
                            ),
                    )
                }),
        )
        .child(
            div().id("cluster-list").flex().flex_col().gap_2().children(
                self.profiles
                    .entries
                    .iter()
                    .map(|profile| self.cluster_row(profile, cx)),
            ),
        )
        .when(
            self.profiles.entries.is_empty() && self.storage_available,
            |root| root.child("Add a cluster or scan a client invitation with Camera."),
        )
        .when(!self.busy && self.storage_available, |root| {
            root.child(
                div()
                    .id("paste-invitation")
                    .p_2()
                    .text_color(rgb(theme().info))
                    .child("Paste Invitation")
                    .on_click(cx.listener(|this, _, _, cx| this.paste(cx))),
            )
        })
        .when(!self.status.is_empty(), |root| {
            root.child(self.status.clone())
        })
    }
}

impl Profile {
    fn discover_standby(&self, standby: Option<&OperatorGateway>) -> Option<OperatorGateway> {
        let expected = self.standby_fingerprint.clone().or_else(|| {
            standby
                .map(|gateway| remuda_native::cluster::encoding::fingerprint(&gateway.public_key))
        })?;
        let now = timestamp().ok()?;
        if standby.is_some_and(|gateway| gateway.expires_at > (now as u64).saturating_add(90)) {
            return None;
        }
        let (key, private) = self.credentials().ok()?;
        join::operator_standby_status(self.address, &key, &private, now, &expected)
            .ok()
            .flatten()
    }

    fn list(&self) -> io::Result<Vec<ClientNodeSessions>> {
        self.list_via(self.standby.as_ref())
    }

    fn list_via(&self, standby: Option<&OperatorGateway>) -> io::Result<Vec<ClientNodeSessions>> {
        let (key, private) = self.credentials()?;
        join::client_cluster_sessions_with_standby(
            self.address,
            &key,
            &private,
            timestamp()?,
            standby,
        )
    }
}

fn paired_browser(
    profile: Profile,
    nodes: Vec<ClientNodeSessions>,
    window: &mut Window,
    cx: &mut Context<LocalGui>,
) -> LocalGui {
    let connection = PairedConnection::new(profile);
    let mut gui = LocalGui::with_components(
        crate::WorkspacePlatform::current().edge_to_edge(),
        crate::WorkspaceTerminal::paired(connection.clone()),
        Box::new(PairedCatalog),
        None,
    );
    let drive = PairedDrive(connection.clone());
    gui.catalog_state.paired = Some(PairedWorkspace {
        connection,
        next_refresh: Instant::now() + Duration::from_secs(12),
        list_failures: 0,
        node_failures: Default::default(),
        refresh_lane: RefreshLane::default(),
        refresh: None,
    });
    let focus = cx.focus_handle();
    gui.live_focus = Some(focus.clone());
    gui.documents = Some(cx.new(|cx| crate::browser::Browser::paired(drive, focus, cx)));
    let effects = gui.catalog_state.apply_paired_nodes(nodes, None);
    gui.apply_catalog_effects(effects);
    let handle = window.window_handle();
    cx.spawn(async move |weak, cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
        match handle.update(cx, |_, window, cx| {
            weak.update(cx, |view, cx| {
                view.tick(window, cx);
                cx.notify();
            })
        }) {
            Ok(Ok(())) => {}
            _ => break,
        }
    })
    .detach();
    gui
}

impl CatalogState {
    fn apply_paired_nodes(
        &mut self,
        nodes: Vec<ClientNodeSessions>,
        selected_peer: Option<&str>,
    ) -> Vec<CatalogEffect> {
        let Some(workspace) = &mut self.paired else {
            return Vec::new();
        };
        let mut effects = Vec::new();
        let previous_peers = std::mem::take(&mut self.peers);
        let mut previous_sessions = std::mem::take(&mut self.remote_sessions);
        let mut previous_status = std::mem::take(&mut self.peer_status);
        self.sessions.mark_stale();
        self.loading = false;
        workspace.list_failures = 0;
        workspace
            .node_failures
            .retain(|fingerprint, _| nodes.iter().any(|node| &node.fingerprint == fingerprint));
        for node in nodes {
            let fingerprint = node.fingerprint;
            let misses = workspace
                .node_failures
                .entry(fingerprint.clone())
                .or_default();
            *misses = if node.sessions.is_some() {
                0
            } else {
                misses.saturating_add(1)
            };
            let rows = node
                .view
                .and_then(|view| {
                    let validated = view
                        .validate_for_display(None, join::CLIENT_SESSION_VIEW_WIDTH)
                        .ok()?;
                    Some(crate::session_rows(
                        validated.sessions().to_vec(),
                        Some(view),
                    ))
                })
                .or_else(|| {
                    node.sessions.map(|rows| {
                        rows.into_iter()
                            .map(|row| {
                                let team = row.team.filter(|team| team.validate().is_ok());
                                Session {
                                    name: row.name,
                                    instance_id: row.instance_id,
                                    alive: row.alive,
                                    unavailable: row.unavailable,
                                    mouse_tracking: row.mouse_tracking,
                                    decoration: team
                                        .as_ref()
                                        .and_then(crate::session_team_decoration),
                                    leader: team.and_then(|team| team.leader),
                                }
                            })
                            .collect()
                    })
                });
            if node.issuer {
                let primary_changed = workspace
                    .connection
                    .route
                    .observe_primary(fingerprint, node.label);
                if primary_changed {
                    if selected_peer.is_none() {
                        effects.push(CatalogEffect::ClearSelection);
                    }
                    if rows.is_none() {
                        self.sessions.presentation_rows_mut().clear();
                    }
                }
                let _ = self.sessions.observe(rows.ok_or(()));
            } else {
                if !previous_peers
                    .iter()
                    .any(|peer| peer.fingerprint == fingerprint)
                {
                    effects.push(CatalogEffect::ExpandPeer(fingerprint.clone()));
                }
                let mut remote = previous_sessions.remove(&fingerprint).unwrap_or_default();
                let observed = remote.rows.observe(rows.ok_or(())).is_ok();
                let reachability = if observed {
                    Reachability::Reachable
                } else if *misses >= 3 {
                    Reachability::Offline
                } else {
                    previous_status
                        .remove(&fingerprint)
                        .map_or(Reachability::Offline, |status| status.state)
                };
                self.peer_status.insert(
                    fingerprint.clone(),
                    crate::cluster_status::PeerStatus {
                        state: reachability,
                        last_updated_at: None,
                    },
                );
                self.remote_sessions.insert(fingerprint.clone(), remote);
                self.peers.push(Peer {
                    fingerprint,
                    label: node.label,
                    admitted: true,
                });
            }
        }
        effects.push(CatalogEffect::ReconcileSelection);
        effects
    }

    fn start_paired_catalog(&mut self, now: Instant) {
        let Some(workspace) = &mut self.paired else {
            return;
        };
        let Some(ticket) = workspace.refresh_lane.start_now() else {
            return;
        };
        let connection = workspace.connection.clone();
        let (sender, receiver) = mpsc::channel();
        workspace.refresh = Some((ticket, receiver));
        workspace.next_refresh = now + Duration::from_secs(12);
        std::thread::spawn(move || {
            let current = connection.route.standby();
            let nodes = connection.profile.list_via(current.as_ref());
            let renewed = connection.profile.discover_standby(current.as_ref());
            let _ = sender.send((renewed, nodes));
        });
    }

    fn advance_paired_catalog(
        &mut self,
        now: Instant,
        selected_peer: Option<&str>,
    ) -> Vec<CatalogEffect> {
        let Some(workspace) = &mut self.paired else {
            return Vec::new();
        };
        if let Some((ticket, refresh)) = &workspace.refresh {
            let result = refresh.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) {
                return Vec::new();
            }
            let accepted = workspace.refresh_lane.complete(*ticket);
            workspace.refresh = None;
            if !accepted {
                return Vec::new();
            }
            let result = result.map(|(standby, nodes)| {
                if let Some(standby) = standby {
                    workspace.connection.route.observe_standby(standby);
                }
                nodes
            });
            match result {
                Ok(Ok(nodes)) => {
                    return self.apply_paired_nodes(nodes, selected_peer);
                }
                result @ (Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected)) => {
                    workspace.list_failures = workspace.list_failures.saturating_add(1);
                    workspace.next_refresh = now + Duration::from_secs(3);
                    let denied = matches!(result, Ok(Err(error)) if error.kind() == io::ErrorKind::PermissionDenied);
                    self.sessions.mark_stale();
                    for peer in self.remote_sessions.values_mut() {
                        peer.rows.mark_stale();
                    }
                    return vec![if denied || workspace.list_failures >= 3 {
                        CatalogEffect::SuspendInput
                    } else {
                        CatalogEffect::ReconcileSelection
                    }];
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        } else if now >= workspace.next_refresh {
            self.start_paired_catalog(now);
        }
        Vec::new()
    }
}

fn input_field(id: &'static str, state: &Entity<InputState>) -> impl IntoElement {
    let input = state.clone();
    div()
        .id(id)
        .bg(rgb(theme().surface))
        .rounded_md()
        .p_2()
        .on_click(move |_, window, cx| {
            input.update(cx, |state, cx| state.focus(window, cx));
            window.request_virtual_keyboard();
        })
        .child(Input::new(state))
}

fn control(id: &'static str, title: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .rounded_md()
        .px_4()
        .py_3()
        .bg(rgb(theme().selected))
        .child(title)
}

fn redeem(
    invite: &Invitation,
    credential_address: SocketAddr,
) -> io::Result<Option<OperatorGateway>> {
    let issuer = &invite.issuer().issuer_fingerprint;
    let account = key_account(credential_address, issuer);
    let key = client_key(&account)?;
    let now = timestamp()?;
    match invite {
        Invitation::Client(line) => join::pair_client(line, issuer, &key, now).map(|()| None),
        Invitation::Operator(line) => join::pair_operator(line, issuer, &key, now),
    }
}

fn timestamp() -> io::Result<i64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    i64::try_from(now.as_secs()).map_err(io::Error::other)
}

fn client_key(issuer: &str) -> io::Result<Zeroizing<Vec<u8>>> {
    let options = || PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, issuer);
    match generic_password(options()) {
        Ok(bytes) if bytes.len() == 32 => return Ok(Zeroizing::new(bytes)),
        Ok(bytes) => {
            drop(Zeroizing::new(bytes));
            return Err(io::Error::other("Invalid client key in Keychain."));
        }
        Err(err) if err.code() == ITEM_NOT_FOUND => {}
        Err(err) => return Err(io::Error::other(err)),
    }
    let key = remuda_native::net::join::generate_client_key()?;
    store_entry(issuer, &key)?;
    Ok(key)
}

fn key_account(address: SocketAddr, issuer: &str) -> String {
    format!("{address}/{issuer}")
}

fn remove_entry(account: &str) -> io::Result<()> {
    match delete_generic_password(KEYCHAIN_SERVICE, account) {
        Ok(()) => Ok(()),
        Err(err) if err.code() == ITEM_NOT_FOUND => Ok(()),
        Err(err) => Err(io::Error::other(err)),
    }
}

fn store_entry(account: &str, data: &[u8]) -> io::Result<()> {
    let mut entry = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, account);
    let protection = SecAccessControl::create_with_protection(
        Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
        0,
    )
    .map_err(io::Error::other)?;
    entry.set_access_control(protection);
    set_generic_password_options(data, entry).map_err(io::Error::other)
}
