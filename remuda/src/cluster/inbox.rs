//! Threaded Inbox envelopes travel only between admitted cluster peers.

use crate::cluster::{
    encoding::fingerprint,
    identity,
    membership::addressing::resolve_target,
    remote::ClusterClient,
    transport::{frame::MAX_REQUEST_PAYLOAD, peer_link::OLD_BUILD_REFUSALS},
};
use remuda_core::protocol::Response;
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc, time::Duration};

pub(super) const PEER: &[u8] = b"remuda-butler-peer-inbox-v2\n";
const MAX_ENVELOPE: usize = MAX_REQUEST_PAYLOAD - PEER.len();

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Send,
    Reply,
}

#[derive(Deserialize)]
struct Header<'a> {
    version: u8,
    #[serde(rename = "kind")]
    _direction: Direction,
    id: &'a str,
}

pub(crate) struct PeerEnvelope {
    json: String,
    message_id: String,
}

impl PeerEnvelope {
    pub(crate) fn parse(json: String) -> io::Result<Self> {
        if json.len() > MAX_ENVELOPE {
            return Err(invalid(format!(
                "peer inbox envelope exceeds the {MAX_ENVELOPE}-byte cluster wire limit"
            )));
        }
        let header: Header<'_> =
            serde_json::from_str(&json).map_err(|_| invalid("invalid peer inbox envelope"))?;
        if header.version != 2 || !is_id(header.id) {
            return Err(invalid(
                "expected a v2 peer inbox envelope with a message ID",
            ));
        }
        let message_id = header.id.to_owned();
        Ok(Self { json, message_id })
    }

    pub(crate) fn json(&self) -> &str {
        &self.json
    }
}

pub(super) fn is_id(id: &str) -> bool {
    id.len() == 26
        && id.starts_with(|ch: char| matches!(ch, '0'..='7'))
        && id
            .bytes()
            .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    message_id: String,
    recipient_id: String,
}

fn checked_ack(ack: &str, message_id: &str) -> io::Result<String> {
    let ack = serde_json::from_str::<Ack>(ack)
        .map_err(|_| io::Error::other("invalid peer inbox acknowledgment"))?;
    if ack.message_id != message_id || !is_id(&ack.recipient_id) {
        return Err(io::Error::other("invalid peer inbox acknowledgment"));
    }
    serde_json::to_string(&ack).map_err(io::Error::other)
}

pub(crate) type PeerReceiver =
    Arc<dyn Fn(PeerEnvelope, String) -> Result<String, String> + Send + Sync>;

pub(super) fn receive(
    receiver: Option<&PeerReceiver>,
    authenticated_key: &[u8],
    bytes: &[u8],
) -> io::Result<Vec<u8>> {
    let outcome = (|| {
        let receiver = receiver.ok_or_else(|| io::Error::other("peer inbox is unavailable"))?;
        let json =
            std::str::from_utf8(bytes).map_err(|_| invalid("invalid peer inbox envelope"))?;
        let envelope = PeerEnvelope::parse(json.to_owned())?;
        let message_id = envelope.message_id.clone();
        let ack = receiver(envelope, fingerprint(authenticated_key)).map_err(io::Error::other)?;
        checked_ack(&ack, &message_id)
    })();
    let response = match outcome {
        Ok(ack) => Response::Value(ack),
        Err(error) => Response::error(error.to_string()),
    };
    serde_json::to_vec(&response).map_err(io::Error::other)
}

pub(crate) fn send(peer: &str, envelope: PeerEnvelope, timeout: Duration) -> io::Result<String> {
    let destination = resolve_target(peer, None)?;
    let private = identity::load_static_private_key()?;
    let mut payload = PEER.to_vec();
    payload.extend_from_slice(envelope.json.as_bytes());
    let response = ClusterClient::system()
        .with_request_timeout(timeout)
        .request_payload(
            destination.address,
            &destination.pinned_static_key,
            &private,
            &payload,
            false,
        )
        .map_err(io::Error::other)?;
    if destination != resolve_target(peer, None)? {
        return Err(io::Error::other("peer inbox destination changed"));
    }
    match serde_json::from_slice(&response).map_err(io::Error::other)? {
        Response::Value(ack) => checked_ack(&ack, &envelope.message_id),
        Response::Error(error) if OLD_BUILD_REFUSALS.contains(&error.as_str()) => {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "peer does not support threaded inbox v2",
            ))
        }
        Response::Error(error) => Err(io::Error::other(error)),
        Response::RateLimited => Err(io::Error::other("peer inbox request is busy; retry")),
        _ => Err(io::Error::other("unexpected peer inbox response")),
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
