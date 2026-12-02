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
use std::{collections::BTreeSet, io, sync::Arc, time::Duration};

pub(super) const PEER: &[u8] = b"remuda-butler-peer-inbox-v2\n";
pub(super) const GROUP: &[u8] = b"remuda-butler-peer-inbox-v3\n";
const MAX_ENVELOPE: usize = MAX_REQUEST_PAYLOAD - PEER.len();

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Send,
    Reply,
    SendMany,
    ReplyAll,
    Forward,
}

#[derive(Deserialize)]
struct Header<'a> {
    version: u8,
    #[serde(rename = "kind")]
    direction: Direction,
    id: &'a str,
    target_node: Option<&'a str>,
    #[serde(default)]
    recipients: Vec<Destination>,
}

#[derive(Deserialize)]
struct Destination {
    node: String,
    session: String,
    instance_id: Option<String>,
}

#[derive(Clone)]
enum Expectation {
    One,
    Group {
        node: String,
        recipients: BTreeSet<(String, Option<String>)>,
    },
}

pub(crate) struct PeerEnvelope {
    json: String,
    message_id: String,
    expected: Expectation,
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
        if !is_id(header.id) {
            return Err(invalid("invalid peer inbox message ID"));
        }
        let expected = match (header.version, header.direction) {
            (2, Direction::Send | Direction::Reply) => Expectation::One,
            (3, Direction::SendMany | Direction::ReplyAll | Direction::Forward) => {
                let node = header
                    .target_node
                    .ok_or_else(|| invalid("peer group has no destination"))?;
                if header.recipients.len() > 64 {
                    return Err(invalid("too many peer group recipients"));
                }
                let mut recipients = BTreeSet::new();
                for address in header
                    .recipients
                    .into_iter()
                    .filter(|address| address.node == node)
                {
                    if !recipients.insert((address.session, address.instance_id)) {
                        return Err(invalid("duplicate destination in peer group"));
                    }
                }
                if recipients.is_empty() {
                    return Err(invalid("peer group has no recipient at its destination"));
                }
                Expectation::Group {
                    node: node.to_owned(),
                    recipients,
                }
            }
            _ => return Err(invalid("unsupported peer inbox envelope version or kind")),
        };
        let message_id = header.id.to_owned();
        Ok(Self {
            json,
            message_id,
            expected,
        })
    }

    pub(crate) fn json(&self) -> &str {
        &self.json
    }

    fn preamble(&self) -> &'static [u8] {
        match self.expected {
            Expectation::One => PEER,
            Expectation::Group { .. } => GROUP,
        }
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GroupAck {
    message_id: String,
    recipients: Vec<RecipientAck>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecipientAck {
    session: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance_id: Option<String>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    recipient_id: Option<String>,
}

fn checked_ack(ack: &str, message_id: &str, expected: &Expectation) -> io::Result<String> {
    if let Expectation::Group { recipients, .. } = expected {
        let ack = serde_json::from_str::<GroupAck>(ack)
            .map_err(|_| io::Error::other("invalid peer group acknowledgment"))?;
        let roles_match = ack
            .recipients
            .iter()
            .all(|receipt| match receipt.status.as_str() {
                "accepted" => receipt.recipient_id.as_deref().is_some_and(is_id),
                "rejected" => receipt.recipient_id.is_none(),
                _ => false,
            });
        let received = ack
            .recipients
            .iter()
            .map(|receipt| (receipt.session.clone(), receipt.instance_id.clone()))
            .collect::<BTreeSet<_>>();
        if ack.message_id != message_id
            || ack.recipients.len() != recipients.len()
            || &received != recipients
            || !roles_match
        {
            return Err(io::Error::other("invalid peer group acknowledgment"));
        }
        return serde_json::to_string(&ack).map_err(io::Error::other);
    }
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
    channel: &[u8],
) -> io::Result<Vec<u8>> {
    let outcome = (|| {
        let receiver = receiver.ok_or_else(|| io::Error::other("peer inbox is unavailable"))?;
        let json =
            std::str::from_utf8(bytes).map_err(|_| invalid("invalid peer inbox envelope"))?;
        let envelope = PeerEnvelope::parse(json.to_owned())?;
        if channel != envelope.preamble() {
            return Err(invalid("peer inbox version does not match its channel"));
        }
        if let Expectation::Group { node, .. } = &envelope.expected {
            let (local, _) = crate::cluster::membership::nodes::load()?
                .ok_or_else(|| invalid("peer group address unavailable"))?;
            if &local.node_fp != node {
                return Err(invalid("peer group belongs to a different destination"));
            }
        }
        let message_id = envelope.message_id.clone();
        let expected = envelope.expected.clone();
        let ack = receiver(envelope, fingerprint(authenticated_key)).map_err(io::Error::other)?;
        checked_ack(&ack, &message_id, &expected)
    })();
    let response = match outcome {
        Ok(ack) => Response::Value(ack),
        Err(error) => Response::error(error.to_string()),
    };
    serde_json::to_vec(&response).map_err(io::Error::other)
}

pub(crate) fn send(peer: &str, envelope: PeerEnvelope, timeout: Duration) -> io::Result<String> {
    if let Expectation::Group { node, .. } = &envelope.expected {
        if peer != node {
            return Err(invalid("peer group belongs to a different destination"));
        }
    }
    let destination = resolve_target(peer, None)?;
    let private = identity::load_static_private_key()?;
    let mut payload = envelope.preamble().to_vec();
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
        Response::Value(ack) => checked_ack(&ack, &envelope.message_id, &envelope.expected),
        Response::Error(error) if OLD_BUILD_REFUSALS.contains(&error.as_str()) => {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                if envelope.preamble() == PEER {
                    "peer does not support threaded inbox v2"
                } else {
                    "peer does not support group inbox v3"
                },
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    #[test]
    fn group_ack_must_account_for_each_exact_destination() {
        let wire = PeerEnvelope::parse(
            json!({
                "version": 3, "kind": "send_many", "id": ID, "target_node": "peer-b",
                "recipients": [
                    {"node": "peer-b", "session": "same", "instance_id": "first"},
                    {"node": "peer-b", "session": "same", "instance_id": "second"},
                    {"node": "peer-c", "session": "same", "instance_id": "third"},
                ],
            })
            .to_string(),
        )
        .unwrap();
        let mut ack = json!({"message_id": ID, "recipients": [
            {"session": "same", "instance_id": "first", "status": "accepted", "recipient_id": ID},
            {"session": "same", "instance_id": "second", "status": "rejected"},
        ]});
        assert!(checked_ack(&ack.to_string(), ID, &wire.expected).is_ok());
        ack["recipients"][1]["instance_id"] = json!("third");
        assert!(checked_ack(&ack.to_string(), ID, &wire.expected).is_err());
    }
}
