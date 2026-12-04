//! Access the owner's mailbox from paired devices and trusted relays.

use crate::cluster::{
    encoding::fingerprint,
    identity, membership,
    remote::{ClientError, ClusterClient},
    storage,
    transport::frame::MAX_REQUEST_PAYLOAD,
};
use remuda_core::{protocol::Response, workspace::inbox::InboxOp};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub(in crate::cluster) const CLIENT: &[u8] = b"remuda-operator-inbox-v1\n";
pub(in crate::cluster) const RELAY: &[u8] = b"remuda-operator-inbox-relay-v1\n";
const TIMEOUT: Duration = Duration::from_secs(3);
const MAILBOX_FILE: &str = "browser-owner-mailbox";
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    #[serde(default)]
    routes: HashMap<String, String>,
    #[serde(default)]
    mailboxes: HashMap<String, MailboxGrant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailboxGrant {
    mailbox_id: String,
    gateways: Vec<String>,
}

impl Grants {
    fn load() -> io::Result<Self> {
        const MAX_BYTES: u64 = 16 * 1024;
        let path = storage::cluster_state_dir()?.join("cluster/operator-inbox.json");
        storage::check_existing_private_file(&path)?;
        let file = std::fs::File::open(&path)?;
        storage::check_private_file(&file, "operator inbox grants", &path)?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(denied());
        }
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }
}

fn route_allowed(device: &str, home: &str) -> bool {
    Grants::load().is_ok_and(|grants| grants.routes.get(device).is_some_and(|route| route == home))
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

type Dispatch = dyn Fn(InboxOp, String, Option<&str>) -> Result<String, String> + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct Home(Option<Arc<Dispatch>>);

impl Home {
    pub(crate) fn new(
        dispatch: impl Fn(InboxOp, String, Option<&str>) -> Result<String, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(Some(Arc::new(dispatch)))
    }

    pub(in crate::cluster) fn reply(
        &self,
        gateway_key: &[u8],
        payload: &[u8],
    ) -> Result<Response, io::Error> {
        let forwarded: RelayRequest<'_> = serde_json::from_slice(payload)?;
        let (local, _) = membership::nodes::load()?.ok_or_else(denied)?;
        if forwarded.request.home != local.node_fp {
            return Err(denied());
        }
        let gateway = fingerprint(gateway_key);
        let mailbox = granted_mailbox(forwarded.device, &gateway)?;
        let dispatch = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("workspace inbox is unavailable"))?;
        let reply = dispatch(
            forwarded.request.operation,
            mailbox.clone(),
            forwarded.request.request_id,
        )
        .map(Response::Value)
        .map_err(io::Error::other)?;
        if granted_mailbox(forwarded.device, &gateway)? != mailbox {
            return Err(denied());
        }
        Ok(reply)
    }

    pub(in crate::cluster) fn reply_to_owner(&self, payload: &[u8]) -> io::Result<PairedReply> {
        let request: InboxRequest<'_> = serde_json::from_slice(payload)?;
        let (local, _) = membership::nodes::load()?.ok_or_else(denied)?;
        if request.home != local.node_fp {
            return Err(denied());
        }
        let mailbox = match std::env::var("REMUDA_BUTLER_OPERATOR_MAILBOX_ID") {
            Ok(id) if valid_mailbox_id(&id) => id,
            Ok(_) => return Err(io::Error::other("invalid configured operator mailbox ID")),
            Err(std::env::VarError::NotPresent) => owner_mailbox_id()?.ok_or_else(denied)?,
            Err(error) => return Err(io::Error::other(error)),
        };
        let dispatch = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("workspace inbox is unavailable"))?;
        let reply = dispatch(request.operation, mailbox, request.request_id)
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
    local_relay: impl FnOnce(&[u8], &[u8]) -> io::Result<Vec<u8>>,
) -> io::Result<PairedReply> {
    let request: InboxRequest<'_> = serde_json::from_slice(payload)?;
    let device = fingerprint(device_key);
    if !route_allowed(&device, request.home) {
        return Err(denied());
    }
    let (local, _) = membership::nodes::load()?.ok_or_else(denied)?;
    let home = request.home;
    let mut forwarded = RELAY.to_vec();
    serde_json::to_writer(
        &mut forwarded,
        &RelayRequest {
            device: &device,
            request,
        },
    )?;
    let bytes = if home == local.node_fp {
        local_relay(&forwarded, &local.static_pubkey)?
    } else {
        let peer = membership::addressing::resolve_target(home, None)?;
        let private = identity::load_static_private_key()?;
        match ClusterClient::system()
            .with_request_timeout(TIMEOUT)
            .request_payload(
                peer.address,
                &peer.pinned_static_key,
                &private,
                &forwarded,
                false,
            ) {
            Ok(reply) => reply,
            Err(
                ClientError::Unreachable
                | ClientError::PeerNotListening
                | ClientError::PeerClosedConnection
                | ClientError::Timeout,
            ) => {
                return Ok(PairedReply::HomeConnectionLost);
            }
            Err(error) => return Err(io::Error::other(error)),
        }
    };
    if !route_allowed(&device, home) {
        return Err(denied());
    }
    serde_json::from_slice(&bytes)
        .map(PairedReply::Outcome)
        .map_err(io::Error::other)
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "operator inbox access denied",
    )
}
