mod conversation;
mod drive;
mod intent;

use super::profile::Profile;
use crate::cluster::{
    membership::{nodes, registry::NodeState},
    queries,
};
use crate::session::input::{InputTransport, LocalInput, PeerInput};
use remuda_core::{
    protocol::{Request, Response},
    workspace::catalog::Selection,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub node: Option<String>,
    pub session: String,
    pub instance_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Node {
    pub node: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalWrite {
    pub target: Target,
    pub request_id: String,
    pub text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionStart {
    pub launch: String,
    pub name: String,
}

impl Target {
    fn select(self, profile: &Profile) -> Result<Selection, String> {
        if !profile.allows_session(&self.session)
            || self
                .node
                .as_deref()
                .is_some_and(|peer| !profile.allows_peer(peer))
        {
            return Err("session is outside this workspace profile".into());
        }
        if self.instance_id.is_empty() {
            return Err("the exact session instance ID is required".into());
        }
        Ok(Selection {
            peer: self.node,
            name: self.session,
            instance: self.instance_id,
        })
    }
}

pub(super) struct Workspace<'a> {
    pub socket: &'a Path,
    pub profile: &'a Profile,
}

impl Workspace<'_> {
    pub fn nodes(&self) -> Result<Value, String> {
        let Some(cluster) = nodes::snapshot().map_err(|_| "cluster catalog unavailable")? else {
            return Ok(json!({"local": {}, "peers": []}));
        };
        let peers: Vec<_> = cluster
            .entries()
            .iter()
            .filter(|node| {
                node.state == NodeState::Admitted
                    && node.node_fp != cluster.identity.node_fp
                    && self.profile.allows_peer(&node.node_fp)
            })
            .map(|node| json!({"node": node.node_fp, "label": cluster.aliases.get(&node.node_fp)}))
            .collect();
        Ok(
            json!({"local": {"fingerprint": cluster.identity.node_fp, "label": cluster.identity.node_name}, "peers": peers}),
        )
    }

    pub fn sessions(&self, query: Node) -> Result<Value, String> {
        let response = self.request(query.node.as_deref(), &Request::List)?;
        let Response::Sessions(sessions) = response else {
            return Err(problem(response));
        };
        let rows: Vec<_> = sessions.into_iter()
            .filter(|row| self.profile.allows_session(&row.name))
            .map(|row| json!({
                "node": query.node, "session": row.name, "instance_id": row.instance_id,
                "alive": row.alive, "unavailable": row.unavailable, "status": row.program_status,
                "status_age_ms": row.program_status_age_ms,
                "remote_input_disabled": row.remote_input_disabled,
            }))
            .collect();
        Ok(json!({"sessions": rows}))
    }

    pub fn terminal(&self, target: Target) -> Result<Value, String> {
        let target = target.select(self.profile)?;
        let response = self.request(
            target.peer.as_deref(),
            &Request::Sync {
                name: target.name,
                instance_id: Some(target.instance.clone()),
                since: 0,
                timeout_ms: 0,
            },
        )?;
        match response {
            Response::Sync {
                instance_id,
                output_version,
                snapshot,
            } if instance_id == target.instance => Ok(
                json!({"instance_id": instance_id, "output_version": output_version,
                    "screen": queries::render_rows(&snapshot.rows)}),
            ),
            other => Err(problem(other)),
        }
    }

    pub fn send(&self, args: TerminalWrite) -> Result<Value, String> {
        let target = args.target.select(self.profile)?;
        queries::validate_send_text(&args.text)?;
        validate_request_id(&args.request_id)?;
        let receipt = |duplicate: bool| {
            json!({
                "applied":true,"duplicate":duplicate,"request_id":args.request_id,"submission":"unconfirmed"
            })
        };
        let db = match intent::reserve(&target, &args.request_id, &args.text)? {
            intent::Claim::Duplicate => return Ok(receipt(true)),
            intent::Claim::New(db) => db,
        };
        // The remote variant also enforces the session's policy on the local node.
        let request = Request::RemoteInputLine {
            name: target.name,
            instance_id: target.instance,
            client_id: args.request_id.clone(),
            seq: 1,
            bytes: args.text.into_bytes(),
        };
        // A daemon ACK covers the input batch, even when Return had no observable
        // effect. Only the harness can confirm acceptance of the task.
        match self.request(target.peer.as_deref(), &request) {
            Ok(Response::Ack { duplicate }) => {
                db.execute("UPDATE intents SET ack=1 WHERE id=?1", [&args.request_id])
                    .map_err(|_| "Input ACK could not be saved. Do not resend.")?;
                Ok(receipt(duplicate))
            }
            Err(_) | Ok(Response::Uncertain | Response::WriteTimeout) => Err(format!(
                "Input delivery unconfirmed for {}. Inspect the session, task receipt and pending approvals. Do not resend automatically.",
                args.request_id
            )),
            Ok(other) => Err(problem(other)),
        }
    }

    pub fn start(&self, args: SessionStart) -> Result<Value, String> {
        if !self.profile.allows_session(&args.name) {
            return Err("session is outside this workspace profile".into());
        }
        let argv = self
            .profile
            .launch
            .get(&args.launch)
            .ok_or("unknown workspace launch")?;
        let response = self
            .request(
                None,
                &Request::NewWithInstance {
                    name: Some(args.name),
                    command: argv.clone(),
                    size: remuda_core::Size::new(80, 24),
                    cwd: None,
                    env: None,
                    remote_input_disabled: false,
                },
            )
            .map_err(|_| "session launch unconfirmed; inspect the session list before retrying")?;
        match response {
            Response::SessionStarted { name, instance_id } => {
                Ok(json!({"session": name, "instance_id": instance_id}))
            }
            other => Err(problem(other)),
        }
    }

    fn request(&self, peer: Option<&str>, request: &Request) -> Result<Response, String> {
        let result = match peer {
            None => LocalInput(self.socket.into()).send(request),
            Some(peer) if self.profile.allows_peer(peer) => {
                PeerInput::new(peer.into()).and_then(|mut adapter| adapter.send(request))
            }
            Some(_) => return Err("node is outside this workspace profile".into()),
        };
        result.map_err(|error| error.to_string())
    }
}

fn validate_request_id(id: &str) -> Result<(), String> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err("request_id must be 32 lowercase hex digits; reuse it on retry".into());
    }
    Ok(())
}

fn problem(response: Response) -> String {
    match response {
        Response::Error(reason) => reason,
        Response::WrongInstance => "session instance has changed; refresh the session list".into(),
        Response::RemoteControlDisabled => {
            "terminal input was refused by the session or node policy".into()
        }
        Response::Uncertain | Response::WriteTimeout => {
            "delivery unconfirmed; inspect the session before retrying".into()
        }
        Response::Busy | Response::RateLimited | Response::SyncAtCapacity => {
            "workspace is busy; try again".into()
        }
        _ => "unexpected workspace response".into(),
    }
}
