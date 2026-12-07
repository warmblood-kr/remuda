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

const PEER: &[u8] = b"remuda-butler-peer-inbox-v2\n";
const GROUP: &[u8] = b"remuda-butler-peer-inbox-v3\n";
const MANAGED_THREAD: &[u8] = b"remuda-butler-peer-inbox-v4\n";
pub(super) const CHANNELS: [&[u8]; 3] = [PEER, GROUP, MANAGED_THREAD];
const MAX_ENVELOPE: usize = MAX_REQUEST_PAYLOAD - PEER.len();

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Send,
    Reply,
    SendMany,
    ReplyAll,
    Forward,
    ThreadDelivery,
    ThreadCommand,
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
    Command {
        node: String,
    },
}

impl Expectation {
    fn node(&self) -> Option<&str> {
        match self {
            Self::One => None,
            Self::Group { node, .. } | Self::Command { node } => Some(node),
        }
    }
}

pub(crate) struct PeerEnvelope {
    json: String,
    message_id: String,
    expected: Expectation,
    channel: &'static [u8],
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
        let (channel, expected) = match (header.version, header.direction) {
            (2, Direction::Send | Direction::Reply) => (PEER, Expectation::One),
            (3, Direction::SendMany | Direction::ReplyAll | Direction::Forward) => (
                GROUP,
                group_destination(header.target_node, header.recipients)?,
            ),
            (4, Direction::ThreadDelivery) => (
                MANAGED_THREAD,
                group_destination(
                    Some(managed_thread_node(header.target_node)?),
                    header.recipients,
                )?,
            ),
            (4, Direction::ThreadCommand) => (
                MANAGED_THREAD,
                Expectation::Command {
                    node: managed_thread_node(header.target_node)?.to_owned(),
                },
            ),
            _ => return Err(invalid("unsupported peer inbox envelope version or kind")),
        };
        let message_id = header.id.to_owned();
        Ok(Self {
            json,
            message_id,
            expected,
            channel,
        })
    }

    pub(crate) fn json(&self) -> &str {
        &self.json
    }

    fn check_destination(&self, node: &str) -> io::Result<()> {
        if self
            .expected
            .node()
            .is_some_and(|expected| expected != node)
        {
            return Err(invalid("peer group belongs to a different destination"));
        }
        Ok(())
    }
}

fn group_destination(node: Option<&str>, addresses: Vec<Destination>) -> io::Result<Expectation> {
    let node = node.ok_or_else(|| invalid("peer group has no destination"))?;
    if addresses.len() > 64 {
        return Err(invalid("too many peer group recipients"));
    }
    let mut recipients = BTreeSet::new();
    for address in addresses.into_iter().filter(|address| address.node == node) {
        if !recipients.insert((address.session, address.instance_id)) {
            return Err(invalid("duplicate destination in peer group"));
        }
    }
    if recipients.is_empty() {
        return Err(invalid("peer group has no recipient at its destination"));
    }
    Ok(Expectation::Group {
        node: node.to_owned(),
        recipients,
    })
}

fn managed_thread_node(node: Option<&str>) -> io::Result<&str> {
    use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};

    node.filter(|value| {
        value
            .strip_prefix("SHA256:")
            .filter(|encoded| encoded.len() == 43)
            .is_some_and(|encoded| STANDARD_NO_PAD.decode_slice(encoded, &mut [0; 33]) == Ok(32))
    })
    .ok_or_else(|| invalid("managed peer thread requires a destination fingerprint"))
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CommandAck {
    message_id: String,
    status: CommandStatus,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum CommandStatus {
    Accepted,
    Rejected,
}

fn checked_ack(ack: &str, message_id: &str, expected: &Expectation) -> io::Result<String> {
    if let Expectation::Command { .. } = expected {
        let ack = serde_json::from_str::<CommandAck>(ack)
            .map_err(|_| io::Error::other("invalid peer thread command acknowledgment"))?;
        if ack.message_id != message_id {
            return Err(io::Error::other(
                "invalid peer thread command acknowledgment",
            ));
        }
        return serde_json::to_string(&ack).map_err(io::Error::other);
    }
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
        if channel != envelope.channel {
            return Err(invalid("peer inbox version does not match its channel"));
        }
        if envelope.expected.node().is_some() {
            let (local, _) = crate::cluster::membership::nodes::load()?
                .ok_or_else(|| invalid("peer group address unavailable"))?;
            envelope.check_destination(&local.node_fp)?;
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
    envelope.check_destination(peer)?;
    let destination = resolve_target(peer, None)?;
    let private = identity::load_static_private_key()?;
    let mut payload = envelope.channel.to_vec();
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
                match envelope.channel {
                    MANAGED_THREAD => "peer does not support group inbox v4",
                    GROUP => "peer does not support group inbox v3",
                    _ => "peer does not support threaded inbox v2",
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
    const OTHER_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
    const NODE: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn thread_command() -> serde_json::Value {
        json!({"version": 4, "kind": "thread_command", "id": ID, "target_node": NODE})
    }

    #[test]
    fn managed_thread_commands_are_bound_to_channel_and_destination() {
        let command = thread_command();
        let body = command.to_string();
        let envelope = PeerEnvelope::parse(body.clone()).unwrap();
        assert_eq!(envelope.channel, MANAGED_THREAD);
        assert!(envelope.check_destination(NODE).is_ok());
        assert!(envelope.check_destination("other destination").is_err());

        let receiver: PeerReceiver = Arc::new(|_, _| panic!("v3 channel must not call v4"));
        let response = receive(Some(&receiver), &[0; 32], body.as_bytes(), GROUP).unwrap();
        assert!(matches!(
            serde_json::from_slice(&response).unwrap(),
            Response::Error(message) if message == "peer inbox version does not match its channel"
        ));

        let mut wrong_version = command.clone();
        wrong_version["version"] = json!(3);
        assert!(PeerEnvelope::parse(wrong_version.to_string()).is_err());
        let mut wrong_kind = command.clone();
        wrong_kind["kind"] = json!("reply_all");
        assert!(PeerEnvelope::parse(wrong_kind.to_string()).is_err());
        for target in [serde_json::Value::Null, json!("node alias")] {
            let mut wrong_target = command.clone();
            wrong_target["target_node"] = target;
            assert!(PeerEnvelope::parse(wrong_target.to_string()).is_err());
        }
    }

    #[test]
    fn managed_thread_command_acknowledges_only_the_exact_request() {
        let envelope = PeerEnvelope::parse(thread_command().to_string()).unwrap();
        for status in ["accepted", "rejected"] {
            let ack = json!({"message_id": ID, "status": status});
            assert!(checked_ack(&ack.to_string(), ID, &envelope.expected).is_ok());
        }
        for ack in [
            json!({"message_id": OTHER_ID, "status": "accepted"}),
            json!({"message_id": ID, "status": "pending"}),
            json!({"message_id": ID, "recipient_id": ID}),
            json!({"message_id": ID, "status": "accepted", "recipients": []}),
        ] {
            assert!(checked_ack(&ack.to_string(), ID, &envelope.expected).is_err());
        }
    }

    #[test]
    fn managed_thread_uses_the_existing_frame_limit() {
        let mut wire = thread_command();
        wire["test_payload"] = json!("");
        let len = MAX_REQUEST_PAYLOAD - MANAGED_THREAD.len() - wire.to_string().len();
        wire["test_payload"] = json!("x".repeat(len));
        assert!(PeerEnvelope::parse(wire.to_string()).is_ok());
        wire["test_payload"] = json!("x".repeat(len + 1));
        assert!(PeerEnvelope::parse(wire.to_string()).is_err());
    }

    #[test]
    fn group_ack_must_account_for_each_exact_destination() {
        for (version, kind, channel) in [
            (3, "send_many", GROUP),
            (4, "thread_delivery", MANAGED_THREAD),
        ] {
            let wire = PeerEnvelope::parse(
                json!({
                    "version": version, "kind": kind, "id": ID, "target_node": NODE,
                    "recipients": [
                        {"node": NODE, "session": "same", "instance_id": "first"},
                        {"node": NODE, "session": "same", "instance_id": "second"},
                        {"node": "peer-c", "session": "same", "instance_id": "third"},
                    ],
                })
                .to_string(),
            )
            .unwrap();
            assert_eq!(wire.channel, channel);
            let mut ack = json!({"message_id": ID, "recipients": [
                {"session": "same", "instance_id": "first", "status": "accepted", "recipient_id": ID},
                {"session": "same", "instance_id": "second", "status": "rejected"},
            ]});
            assert!(checked_ack(&ack.to_string(), ID, &wire.expected).is_ok());
            ack["recipients"][1]["instance_id"] = json!("third");
            assert!(checked_ack(&ack.to_string(), ID, &wire.expected).is_err());
        }
    }
}
