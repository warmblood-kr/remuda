//! Access the owner's mailbox from paired devices and trusted relays.

use crate::cluster::{
    encoding::fingerprint,
    identity, membership,
    remote::{ClientError, ClusterClient},
    storage,
    transport::frame::MAX_REQUEST_PAYLOAD,
};
use remuda_core::{
    protocol::Response,
    workspace::{
        cluster_inbox::STANDALONE_INBOX,
        inbox::{InboxOp, InboxRoutes},
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

mod native_grant;
pub(crate) use native_grant::{set_native_access, set_native_owner};

pub(in crate::cluster) const CLIENT: &[u8] = b"remuda-operator-inbox-v1\n";
pub(in crate::cluster) const CLIENT_WORKSPACE: &[u8] = b"remuda-workspace-inbox-v1\n";
pub(in crate::cluster) const CLIENT_ROUTES: &[u8] = b"remuda-operator-inbox-routes-v1\n";
pub(in crate::cluster) const RELAY: &[u8] = b"remuda-operator-inbox-relay-v1\n";
// This exact payload is outside the existing relay envelope. The pinned peer
// answers only whether the current native caller may use its inbox.
const DISCOVER_NATIVE: &[u8] = br#"{"discover":"native-operator-inbox"}"#;
const TIMEOUT: Duration = Duration::from_secs(3);
const MAILBOX_FILE: &str = "browser-owner-mailbox";
const GRANTS_FILE: &str = "operator-inbox.json";
const MAX_GRANTS_BYTES: u64 = 16 * 1024;
// Relay JSON adds an authenticated SHA-256 fingerprint with 43 unpadded
// Base64 characters, plus its wrapper and a longer protocol prefix.
const RELAY_ENVELOPE_BYTES: usize = RELAY.len() + br#"{"device":"SHA256:","request":}"#.len() + 43;

pub(in crate::cluster) fn encode_request(request: &InboxRequest<'_>) -> io::Result<Vec<u8>> {
    let mut payload = CLIENT.to_vec();
    serde_json::to_writer(&mut payload, request)?;
    if payload.len() - CLIENT.len() + RELAY_ENVELOPE_BYTES > MAX_REQUEST_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "paired inbox request exceeds the cluster wire limit",
        ));
    }
    Ok(payload)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cluster) struct InboxRequest<'a> {
    pub home: &'a str,
    pub operation: InboxOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<&'a str>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::cluster) enum PairedReply {
    Outcome(Response),
    HomeConnectionLost,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RelayRequest<'a> {
    device: &'a str,
    #[serde(borrow)]
    request: InboxRequest<'a>,
}

// The paired payload keeps its v1 shape. The listener authenticates
// a native caller as a current cluster member.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NativeRelayRequest<'a> {
    #[serde(borrow)]
    request: InboxRequest<'a>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Relay<'a> {
    Paired(#[serde(borrow)] RelayRequest<'a>),
    Native(#[serde(borrow)] NativeRelayRequest<'a>),
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    #[serde(default)]
    routes: HashMap<String, String>,
    #[serde(default)]
    mailboxes: HashMap<String, MailboxGrant>,
    #[serde(default)]
    destinations: HashMap<String, Vec<String>>,
    #[serde(default)]
    native_destinations: Option<Vec<String>>,
    #[serde(default)]
    native_legacy_home: Option<String>,
    #[serde(default)]
    native_owners: HashMap<String, String>,
    #[serde(default)]
    native_denied: Vec<String>,
    native_member_access: Option<bool>,
    prefer_node_inbox: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailboxGrant {
    mailbox_id: String,
    gateways: Vec<String>,
}

impl Grants {
    fn load() -> io::Result<Self> {
        let path = storage::cluster_state_dir()?
            .join("cluster")
            .join(GRANTS_FILE);
        serde_json::from_slice(&read_grants(&path)?).map_err(io::Error::other)
    }

    fn load_or_empty() -> io::Result<Self> {
        match Self::load() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            result => result,
        }
    }
}

fn read_grants(path: &Path) -> io::Result<Vec<u8>> {
    storage::check_existing_private_file(path)?;
    let file = std::fs::File::open(path)?;
    storage::check_private_file(&file, "operator inbox grants", path)?;
    let mut bytes = Vec::new();
    file.take(MAX_GRANTS_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_GRANTS_BYTES {
        return Err(denied());
    }
    Ok(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PairedRoute {
    DeviceGrant,
    OwnerPeer,
}

fn granted_mailbox(device: &str, gateway: &str) -> io::Result<String> {
    let grants = Grants::load().map_err(|_| denied())?;
    let grant = grants.mailboxes.get(device).ok_or_else(denied)?;
    if !grant.gateways.iter().any(|pin| pin == gateway)
        || !crate::cluster::inbox::is_id(&grant.mailbox_id)
    {
        return Err(denied());
    }
    Ok(grant.mailbox_id.clone())
}

fn native_mailbox(gateway: &str) -> io::Result<String> {
    let grants = Grants::load_or_empty().map_err(|_| denied())?;
    if let Some(mailbox) = grants.native_mailbox_override(gateway)? {
        return valid_mailbox_id(mailbox)
            .then(|| mailbox.to_owned())
            .ok_or_else(denied);
    }
    ensure_owner_mailbox()
}

pub(crate) fn ensure_owner_mailbox() -> io::Result<String> {
    configured_or_provisioned_owner(|| {
        let directory = storage::cluster_state_dir()?.join("cluster");
        provision_owner_mailbox(&directory)
    })
}

fn list_routes(
    local_home: Option<String>,
    legacy_home: Option<String>,
    mut destinations: Vec<String>,
    prefer_node_inbox: Option<bool>,
) -> InboxRoutes {
    if let Some(local) = &local_home {
        destinations.push(local.clone());
    }
    destinations.sort_unstable();
    destinations.dedup();
    InboxRoutes {
        local_home,
        legacy_home,
        destinations,
        prefer_node_inbox: prefer_node_inbox.unwrap_or(true),
    }
}

pub(in crate::cluster) fn paired_routes(
    device_key: &[u8],
    is_owner: bool,
) -> io::Result<InboxRoutes> {
    let grants = Grants::load_or_empty()?;
    let device = fingerprint(device_key);
    let mut destinations = grants.destinations.get(&device).cloned();
    let local_home = if is_owner {
        let (local, registry) = membership::nodes::load()?.ok_or_else(denied)?;
        destinations.get_or_insert_with(|| {
            registry
                .authorized_nodes
                .into_iter()
                .filter(|peer| peer.state == membership::registry::NodeState::Admitted)
                .filter(|peer| grants.native_permits(&peer.node_fp))
                .map(|peer| peer.node_fp)
                .collect()
        });
        Some(local.node_fp)
    } else {
        None
    };
    let mut destinations = destinations.unwrap_or_default();
    let legacy_home = local_home
        .clone()
        .or_else(|| grants.routes.get(&device).cloned());
    if let Some(legacy) = &legacy_home {
        destinations.push(legacy.clone());
    }
    Ok(list_routes(
        local_home,
        legacy_home,
        destinations,
        grants.prefer_node_inbox,
    ))
}

impl Grants {
    fn native_mailbox_override(&self, gateway: &str) -> io::Result<Option<&str>> {
        if self.native_member_access == Some(false)
            || self.native_denied.iter().any(|peer| peer == gateway)
        {
            return Err(denied());
        }
        Ok(self.native_owners.get(gateway).map(String::as_str))
    }

    fn paired_route(&self, device: &str, home: &str, is_owner: bool) -> Option<PairedRoute> {
        if !is_owner && self.routes.get(device).is_some_and(|route| route == home) {
            return Some(PairedRoute::DeviceGrant);
        }
        match self.destinations.get(device) {
            Some(destinations) => destinations
                .iter()
                .any(|node| node == home)
                .then_some(PairedRoute::DeviceGrant),
            None => (is_owner && self.native_permits(home)).then_some(PairedRoute::OwnerPeer),
        }
    }

    fn native_permits(&self, home: &str) -> bool {
        self.native_destinations
            .as_ref()
            .is_none_or(|destinations| destinations.iter().any(|node| node == home))
    }

    fn explicit_native_home(&self) -> Option<String> {
        self.native_legacy_home
            .as_ref()
            .filter(|home| self.native_permits(home))
            .cloned()
    }
}

pub(super) fn native_workspace_sources() -> io::Result<(String, Vec<String>)> {
    let (local, mut sources) = super::workspace_inbox::admitted_sources()?;
    let grants = Grants::load_or_empty()?;
    sources.retain(|peer| grants.native_permits(peer));
    sources.push(local.clone());
    sources.sort_unstable();
    sources.dedup();
    Ok((local, sources))
}

pub(crate) fn native_routes() -> io::Result<InboxRoutes> {
    let local = membership::nodes::load()?.map(|(local, _)| local.node_fp);
    let grants = Grants::load_or_empty()?;
    let Some(local) = local else {
        return Ok(list_routes(
            Some(STANDALONE_INBOX.into()),
            Some(STANDALONE_INBOX.into()),
            Vec::new(),
            grants.prefer_node_inbox,
        ));
    };
    let legacy = grants
        .explicit_native_home()
        .or_else(|| Some(local.clone()));
    Ok(list_routes(
        Some(local),
        legacy,
        grants.native_destinations.unwrap_or_default(),
        grants.prefer_node_inbox,
    ))
}

pub(crate) fn native_routes_for(home: &str) -> io::Result<InboxRoutes> {
    let local = membership::nodes::load()?.map(|(local, _)| local.node_fp);
    if local.as_deref().unwrap_or(STANDALONE_INBOX) == home {
        return native_routes();
    }
    let grants = Grants::load_or_empty()?;
    let mut legacy = grants.explicit_native_home();
    let mut destinations = grants.native_destinations.clone().unwrap_or_default();
    if grants.native_destinations.is_none() {
        discover_native(home)?;
        destinations.push(home.to_owned());
    } else if !grants.native_permits(home) {
        return match legacy {
            Some(_) => Ok(list_routes(
                local,
                legacy,
                destinations,
                grants.prefer_node_inbox,
            )),
            None => Err(denied()),
        };
    } else if grants.prefer_node_inbox == Some(false) {
        legacy = legacy.or_else(|| local.clone());
    }
    Ok(list_routes(
        local,
        legacy.or_else(|| Some(home.to_owned())),
        destinations,
        grants.prefer_node_inbox,
    ))
}

fn discover_native(home: &str) -> io::Result<()> {
    match relay_to_peer(home, &[RELAY, DISCOVER_NATIVE].concat(), false, None)? {
        PairedReply::Outcome(Response::Ok) => Ok(()),
        PairedReply::Outcome(Response::Error(reason)) if reason == denied().to_string() => {
            Err(denied())
        }
        PairedReply::Outcome(Response::Error(reason)) if reason.contains("untagged enum Relay") => {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The selected node needs a daemon update to discover its operator inbox.",
            ))
        }
        PairedReply::Outcome(Response::Error(reason)) => Err(io::Error::other(reason)),
        PairedReply::HomeConnectionLost => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "The selected node's operator inbox is unreachable.",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid operator inbox discovery response.",
        )),
    }
}

fn owner_mailbox() -> io::Result<Option<String>> {
    match std::env::var("REMUDA_BUTLER_OPERATOR_MAILBOX_ID") {
        Ok(id) if valid_mailbox_id(&id) => Ok(Some(id)),
        Ok(_) => Err(io::Error::other("invalid configured operator mailbox ID")),
        Err(std::env::VarError::NotPresent) => owner_mailbox_id(),
        Err(error) => Err(io::Error::other(error)),
    }
}

pub(crate) fn configured_owner_mailbox() -> io::Result<String> {
    owner_mailbox()?.ok_or_else(denied)
}

/// Bind a pilot to this node and its currently configured operator mailbox.
pub(crate) fn butler_tunnel_workspace() -> io::Result<(String, String)> {
    let (local, _) = membership::nodes::load()?.ok_or_else(denied)?;
    let mailbox = configured_owner_mailbox()?;
    let binding = format!("remuda-butler-mcp-v1:{}:{mailbox}", local.node_fp);
    Ok((format!("{:x}", Sha256::digest(binding)), mailbox))
}

fn configured_or_provisioned_owner(
    provision: impl FnOnce() -> io::Result<()>,
) -> io::Result<String> {
    if let Some(id) = owner_mailbox()? {
        return Ok(id);
    }
    provision()?;
    configured_owner_mailbox()
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum InboxAccess {
    OperatorMailbox(String),
    SessionInbox,
}

fn native_session_access(gateway: &str, device: Option<&str>) -> io::Result<InboxAccess> {
    if device.is_some() {
        return Err(denied());
    }
    let grants = Grants::load_or_empty().map_err(|_| denied())?;
    if let Some(mailbox) = grants.native_mailbox_override(gateway)? {
        if owner_mailbox()?.as_deref() != Some(mailbox) {
            return Err(denied());
        }
    }
    Ok(InboxAccess::SessionInbox)
}

type Dispatch = dyn Fn(InboxOp, InboxAccess, Option<&str>) -> Result<String, String> + Send + Sync;
pub(super) type RelayDispatch = dyn Fn(&[u8], &[u8]) -> io::Result<Vec<u8>> + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct Home(Option<Arc<Dispatch>>, Option<crate::script::image::Image>);

impl Home {
    pub(crate) fn new(
        dispatch: impl Fn(InboxOp, InboxAccess, Option<&str>) -> Result<String, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(Some(Arc::new(dispatch)), None)
    }

    pub(in crate::cluster) fn supports_workspace(&self) -> bool {
        self.1.is_some()
    }

    pub(crate) fn with_workspace(mut self, image: crate::script::image::Image) -> Self {
        self.1 = Some(image);
        self
    }

    pub(in crate::cluster) fn workspace(
        &self,
        key: &[u8],
        payload: &[u8],
        is_owner: bool,
        relay: &RelayDispatch,
    ) -> io::Result<Response> {
        let Some(image) = &self.1 else {
            return Ok(Response::error(crate::script::workspace_inbox::UNAVAILABLE));
        };
        super::workspace_inbox::paired(
            image,
            key,
            is_owner.then_some(self),
            relay,
            serde_json::from_slice(payload)?,
        )
    }

    pub(in crate::cluster) fn reply(
        &self,
        gateway_key: &[u8],
        payload: &[u8],
    ) -> Result<Response, io::Error> {
        if payload == DISCOVER_NATIVE {
            self.0.as_ref().ok_or_else(|| {
                io::Error::other("The selected node's operator inbox is unavailable.")
            })?;
            native_mailbox(&fingerprint(gateway_key))?;
            return Ok(Response::Ok);
        }
        let forwarded: Relay<'_> = serde_json::from_slice(payload)?;
        let (request, device) = match forwarded {
            Relay::Paired(relay) => (relay.request, Some(relay.device)),
            Relay::Native(relay) => (relay.request, None),
        };
        let (local, _) = membership::nodes::load()?.ok_or_else(denied)?;
        if request.home != local.node_fp
            || (device.is_some() && request.operation.native_reply_source().is_some())
        {
            return Err(denied());
        }
        let gateway = fingerprint(gateway_key);
        let session = matches!(request.operation, InboxOp::SessionInbox { .. });
        let scheduled = matches!(request.operation, InboxOp::ScheduledMail { .. });
        let grant = || {
            if session {
                return native_session_access(&gateway, device);
            }
            let mailbox = match device {
                Some(device) => granted_mailbox(device, &gateway),
                None => native_mailbox(&gateway),
            }?;
            if scheduled && configured_owner_mailbox()? != mailbox {
                return Err(denied());
            }
            Ok(InboxAccess::OperatorMailbox(mailbox))
        };
        // Serialize a guarded write with supported Native Inbox grant changes.
        // Use a different file from the membership lock read by the Lua writer.
        let guarded_forward = device.is_none()
            && request.operation.is_write()
            && matches!(request.operation, InboxOp::ScopedForward { .. });
        let _grant_guard = if guarded_forward
            || matches!(
                request.operation,
                InboxOp::GuardedGroupReply { .. }
                    | InboxOp::GuardedThreadRemove { .. }
                    | InboxOp::ScopedCompose { .. }
            ) {
            let lock = native_grant::lock()?;
            let (_, registry) = membership::nodes::load()?.ok_or_else(denied)?;
            if !registry.authorized_nodes.iter().any(|peer| {
                peer.node_fp == gateway && peer.state == membership::registry::NodeState::Admitted
            }) {
                return Err(denied());
            }
            Some(lock)
        } else {
            None
        };
        let access = grant()?;
        let dispatch = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("workspace inbox is unavailable"))?;
        let reply = dispatch(request.operation, access.clone(), request.request_id)
            .map(Response::Value)
            .map_err(io::Error::other)?;
        if grant()? != access {
            return Err(denied());
        }
        Ok(reply)
    }

    fn reply_to_owner(&self, request: InboxRequest<'_>) -> io::Result<PairedReply> {
        let access = if matches!(request.operation, InboxOp::SessionInbox { .. }) {
            InboxAccess::SessionInbox
        } else {
            InboxAccess::OperatorMailbox(configured_owner_mailbox()?)
        };
        let dispatch = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("workspace inbox is unavailable"))?;
        let reply = dispatch(request.operation, access, request.request_id)
            .map(Response::Value)
            .unwrap_or_else(Response::error);
        Ok(PairedReply::Outcome(reply))
    }
}

fn mailbox_path() -> io::Result<PathBuf> {
    Ok(storage::cluster_state_dir()?
        .join("cluster")
        .join(MAILBOX_FILE))
}

pub(crate) fn owner_mailbox_id() -> io::Result<Option<String>> {
    match read_mailbox_id(&mailbox_path()?) {
        Ok(id) => Ok(Some(id)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(in crate::cluster) fn provision_owner_mailbox(directory: &Path) -> io::Result<()> {
    let _lock = storage::StateLock::acquire(directory)?;
    provision_owner_mailbox_locked(directory)
}

fn provision_owner_mailbox_locked(directory: &Path) -> io::Result<()> {
    let path = directory.join(MAILBOX_FILE);
    match read_mailbox_id(&path) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut bytes = [0u8; 16];
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    bytes[..6].copy_from_slice(&timestamp.to_be_bytes()[10..]);
    getrandom::fill(&mut bytes[6..]).map_err(|error| io::Error::other(error.to_string()))?;
    let value = u128::from_be_bytes(bytes);
    let alphabet = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let id: Vec<u8> = (0..26)
        .rev()
        .map(|digit| alphabet[((value >> (digit * 5)) & 31) as usize])
        .collect();
    storage::atomic_write(&path, &id)
}

fn read_mailbox_id(path: &Path) -> io::Result<String> {
    storage::check_existing_private_file(path)?;
    let file = std::fs::File::open(path)?;
    storage::check_private_file(&file, "browser owner mailbox", path)?;
    let mut id = String::new();
    file.take(27).read_to_string(&mut id)?;
    if !valid_mailbox_id(&id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid browser owner mailbox ID",
        ));
    }
    Ok(id)
}

fn valid_mailbox_id(id: &str) -> bool {
    crate::cluster::inbox::is_id(id) && id.as_bytes()[0] <= b'7'
}

pub(in crate::cluster) fn route(
    device_key: &[u8],
    payload: &[u8],
    owner: Option<&Home>,
    local_relay: impl FnOnce(&[u8], &[u8]) -> io::Result<Vec<u8>>,
    deadline: Option<Instant>,
) -> io::Result<PairedReply> {
    let request: InboxRequest<'_> = serde_json::from_slice(payload)?;
    if request.operation.native_reply_source().is_some()
        || matches!(request.operation, InboxOp::ButlerTaskResult { .. })
    {
        return Err(denied());
    }
    let (local, _) = membership::nodes::load()?.ok_or_else(denied)?;
    if let Some(owner) = owner.filter(|_| request.home == local.node_fp) {
        return owner.reply_to_owner(request);
    }
    let device = fingerprint(device_key);
    let is_owner = owner.is_some();
    let home = request.home;
    let allowed_route = || {
        Grants::load_or_empty()
            .ok()
            .and_then(|grants| grants.paired_route(&device, home, is_owner))
    };
    let access = allowed_route().ok_or_else(denied)?;
    let reply = match access {
        PairedRoute::DeviceGrant if matches!(request.operation, InboxOp::SessionInbox { .. }) => {
            return Err(denied());
        }
        PairedRoute::DeviceGrant => {
            let forwarded = encode_relay(&RelayRequest {
                device: &device,
                request,
            })?;
            if home == local.node_fp {
                let bytes = local_relay(&forwarded, &local.static_pubkey)?;
                serde_json::from_slice(&bytes).map(PairedReply::Outcome)?
            } else {
                relay_to_peer(home, &forwarded, false, deadline)?
            }
        }
        PairedRoute::OwnerPeer => {
            if matches!(request.operation, InboxOp::ScheduledMail { .. }) {
                return Err(denied());
            }
            relay_native_request(request, deadline)?
        }
    };
    if allowed_route() != Some(access) {
        return Err(denied());
    }
    Ok(reply)
}

/// Only the daemon's local-operator IPC path can submit this relay.
pub(crate) fn route_native(
    home: &str,
    operation: InboxOp,
    request_id: Option<&str>,
    deadline: Option<Instant>,
) -> io::Result<Response> {
    if matches!(operation, InboxOp::ButlerTaskResult { .. }) {
        return Err(denied());
    }
    let allowed = || Grants::load_or_empty().is_ok_and(|grants| grants.native_permits(home));
    if !allowed() {
        return Err(denied());
    }
    let write = operation.is_write();
    let reply = relay_native_request(
        InboxRequest {
            home,
            operation,
            request_id,
        },
        deadline,
    )?;
    if !allowed() {
        return Err(denied());
    }
    match reply {
        PairedReply::Outcome(response) => Ok(response),
        PairedReply::HomeConnectionLost if write => Ok(Response::Uncertain),
        PairedReply::HomeConnectionLost => Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "lost the connection to the configured mailbox home",
        )),
    }
}

fn relay_native_request(
    request: InboxRequest<'_>,
    deadline: Option<Instant>,
) -> io::Result<PairedReply> {
    let home = request.home;
    let write = request.operation.is_write();
    let forwarded = encode_relay(&NativeRelayRequest { request })?;
    relay_to_peer(home, &forwarded, write, deadline)
}

fn encode_relay(request: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut forwarded = RELAY.to_vec();
    serde_json::to_writer(&mut forwarded, request)?;
    if forwarded.len() > MAX_REQUEST_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "operator inbox relay exceeds the cluster wire limit",
        ));
    }
    Ok(forwarded)
}

fn relay_to_peer(
    home: &str,
    forwarded: &[u8],
    uncertain_on_bad_ack: bool,
    deadline: Option<Instant>,
) -> io::Result<PairedReply> {
    let peer = membership::addressing::resolve_target(home, None)?;
    let private = identity::load_static_private_key()?;
    match ClusterClient::system()
        .with_request_timeout(TIMEOUT)
        .with_request_deadline(deadline)
        .request_payload(
            peer.address,
            &peer.pinned_static_key,
            &private,
            forwarded,
            false,
        ) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(response) => Ok(PairedReply::Outcome(response)),
            Err(_) if uncertain_on_bad_ack => Ok(PairedReply::Outcome(Response::Uncertain)),
            Err(error) => Err(io::Error::other(error)),
        },
        Err(
            ClientError::Unreachable
            | ClientError::PeerNotListening
            | ClientError::PeerClosedConnection
            | ClientError::Timeout,
        ) => Ok(PairedReply::HomeConnectionLost),
        Err(_) if uncertain_on_bad_ack => Ok(PairedReply::Outcome(Response::Uncertain)),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "operator inbox access denied",
    )
}
