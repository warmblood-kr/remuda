//! Lua cluster discovery and typed Butler cluster operations.

use crate::cluster;
use crate::cluster::membership::nodes::ClusterSnapshot;
use crate::cluster::membership::registry::NodeState;
use crate::cluster::queries::{pinned_instance, resolve_call, ResolvedCall};
use crate::terminal::text::{is_terminal_control, strip_terminal_controls};
use mlua::{Lua, Table, Value};
use remuda_core::protocol::{Request, Response};
use remuda_core::session::registry::{RemoteTeamLeader, TeamLeader};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PEER_TIMEOUT: Duration = Duration::from_secs(8);
const PEER_JOB_LIMIT: usize = 32;

pub(crate) fn receive_butler_mail(
    image: &crate::script::image::Image,
    source: &str,
    envelope: &str,
) -> Response {
    use std::fmt::Write as _;
    let mut code = String::from("local receive = remuda._butler_receive_cluster_mail; if not receive then error('Butler cluster mail support is unavailable', 0) end; return receive(");
    // Encode both arguments as Lua byte escapes. The peer supplies data only.
    for (index, value) in [source, envelope].iter().enumerate() {
        if index > 0 {
            code.push(',');
        }
        code.push('"');
        for byte in value.bytes() {
            let _ = write!(code, "\\{byte:03}");
        }
        code.push('"');
    }
    code.push(')');
    match image.eval(&code, Some("=Butler cluster mail")) {
        Ok(receipt) => Response::Value(receipt),
        Err(error) => Response::error(error),
    }
}

type PeerJob<T> = (Instant, Option<Result<T, String>>);

struct PeerJobs<T> {
    active: Arc<Mutex<HashMap<u64, PeerJob<T>>>>,
    next: Cell<u64>,
}

impl<T: Send + 'static> PeerJobs<T> {
    fn new() -> Self {
        Self {
            active: Arc::new(Mutex::new(HashMap::new())),
            next: Cell::new(0),
        }
    }

    fn start(
        &self,
        queue_full: &str,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> mlua::Result<u64> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        active.retain(|_, (started, _)| started.elapsed() < PEER_TIMEOUT * 2);
        if active.len() >= PEER_JOB_LIMIT {
            return Err(mlua::Error::runtime(queue_full));
        }
        let id = self.next.get() + 1;
        self.next.set(id);
        active.insert(id, (Instant::now(), None));
        drop(active);
        let jobs = self.active.clone();
        if let Err(error) = std::thread::Builder::new().spawn(move || {
            let result = work();
            if let Some((_, slot)) = jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_mut(&id)
            {
                *slot = Some(result);
            }
        }) {
            self.active
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&id);
            return Err(mlua::Error::external(error));
        }
        Ok(id)
    }

    fn poll(&self, id: u64, unknown: &str, timed_out: &str) -> (Option<T>, Option<String>) {
        let mut jobs = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some((started, result)) = jobs.get_mut(&id) else {
            return (None, Some(unknown.to_owned()));
        };
        let result = result
            .take()
            .or_else(|| (started.elapsed() >= PEER_TIMEOUT * 2).then(|| Err(timed_out.to_owned())));
        if result.is_some() {
            jobs.remove(&id);
        }
        match result {
            Some(Ok(value)) => (Some(value), None),
            Some(Err(reason)) => (None, Some(reason)),
            None => (None, None),
        }
    }
}

fn resolve_peer_fingerprint(target: &str, local_error: &str) -> mlua::Result<String> {
    match resolve_call(target, None).map_err(mlua::Error::external)? {
        ResolvedCall::Remote { fingerprint, .. } => Ok(fingerprint),
        ResolvedCall::Local => Err(mlua::Error::runtime(local_error)),
    }
}

fn butler_mail_bindings(lua: &Lua, cluster: &Table) -> mlua::Result<()> {
    let jobs = Rc::new(PeerJobs::new());
    let completed = jobs.clone();
    cluster.set(
        "_butler_mail_start",
        lua.create_function(move |_, (target, envelope): (String, String)| {
            let fingerprint = resolve_peer_fingerprint(
                &target,
                "use the bare member name for local Butler mail",
            )?;
            let request = Request::ClusterButlerMail { envelope };
            if serde_json::to_vec(&request)
                .map_err(mlua::Error::external)?
                .len()
                > crate::cluster::transport::listener::MAX_CLUSTER_REQUEST_BYTES
            {
                return Err(mlua::Error::runtime(
                    "Butler message exceeds the cluster frame limit",
                ));
            }
            let peer = fingerprint.clone();
            let job = jobs.start("Butler cluster mail queue is full", move || {
                match crate::daemon::status::request_peer(&fingerprint, &request, PEER_TIMEOUT) {
                    Ok(Response::Value(receipt)) => Ok(receipt),
                    Ok(Response::Error(reason)) => Err(reason),
                    Ok(_) => Err("unexpected Butler cluster mail response".into()),
                    Err(error) => Err(error.to_string()),
                }
            })?;
            // A caller may use the response to prepare a follow-up operation.
            // Return the exact peer that was selected for this request.
            Ok((job, peer))
        })?,
    )?;
    cluster.set(
        "_butler_mail_poll",
        lua.create_function(move |_, id: u64| {
            Ok(completed.poll(
                id,
                "unknown Butler cluster mail job",
                "Butler cluster mail timed out; delivery is unconfirmed",
            ))
        })?,
    )?;
    Ok(())
}

fn peer_inbox_bindings(lua: &Lua, cluster: &Table) -> mlua::Result<()> {
    let jobs = Rc::new(PeerJobs::new());
    let completed = jobs.clone();
    cluster.set(
        "_peer_inbox_validate",
        lua.create_function(|_, serialized: String| {
            cluster::inbox::PeerEnvelope::parse(serialized)
                .map(|_| true)
                .map_err(mlua::Error::external)
        })?,
    )?;
    cluster.set(
        "_peer_inbox_start",
        lua.create_function(move |_, (target, serialized): (String, String)| {
            let envelope =
                cluster::inbox::PeerEnvelope::parse(serialized).map_err(mlua::Error::external)?;
            let fingerprint =
                resolve_peer_fingerprint(&target, "peer inbox requires a remote node")?;
            if fingerprint != target {
                return Err(mlua::Error::runtime(
                    "peer inbox requires the target fingerprint",
                ));
            }
            jobs.start("peer inbox queue is full", move || {
                cluster::inbox::send(&fingerprint, envelope, PEER_TIMEOUT)
                    .map_err(|error| error.to_string())
            })
        })?,
    )?;
    cluster.set(
        "_peer_inbox_poll",
        lua.create_function(move |_, id: u64| {
            Ok(completed.poll(
                id,
                "unknown peer inbox job",
                "peer inbox timed out; delivery is unconfirmed",
            ))
        })?,
    )?;
    Ok(())
}

fn verified_session_reference(
    fingerprint: String,
    name: String,
) -> Result<RemoteTeamLeader, String> {
    let response = crate::daemon::status::request_peer(&fingerprint, &Request::List, PEER_TIMEOUT)
        .map_err(|error| strip_terminal_controls(&error.to_string()).into_owned())?;
    let Response::Sessions(rows) = response else {
        return Err("the admitted peer did not return its session list".into());
    };
    let instance_id = pinned_instance(&rows, &name)?;
    let reference = RemoteTeamLeader {
        node_fingerprint: fingerprint,
        leader: TeamLeader { name, instance_id },
    };
    reference.validate()?;
    Ok(reference)
}

fn session_reference_bindings(lua: &Lua, cluster: &Table) -> mlua::Result<()> {
    let jobs = Rc::new(PeerJobs::new());
    let completed = jobs.clone();
    cluster.set(
        "_session_reference_start",
        lua.create_function(move |_, (target, name): (String, String)| {
            if [&target, &name].iter().any(|value| {
                value.is_empty() || value.len() > 256 || value.chars().any(is_terminal_control)
            }) {
                return Err(mlua::Error::runtime("invalid node or session reference"));
            }
            let fingerprint =
                resolve_peer_fingerprint(&target, "a remote session reference requires a peer")?;
            jobs.start("cluster session reference queue is full", move || {
                verified_session_reference(fingerprint, name)
            })
        })?,
    )?;
    cluster.set(
        "_session_reference_poll",
        lua.create_function(move |lua, id: u64| {
            let (reference, reason) = completed.poll(
                id,
                "unknown cluster session reference job",
                "cluster session reference timed out",
            );
            let table = if let Some(reference) = reference {
                let table = lua.create_table()?;
                table.set("node_fingerprint", reference.node_fingerprint)?;
                table.set("name", reference.leader.name)?;
                table.set("instance_id", reference.leader.instance_id)?;
                Some(table)
            } else {
                None
            };
            Ok((table, reason))
        })?,
    )?;
    Ok(())
}

/// One admitted node, as much as a script may see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRow {
    /// Deterministic user-facing node id, e.g. `node-abcd1234`.
    pub id: String,
    /// Exact authentication identity, for disambiguation only.
    pub fingerprint: String,
    /// Optional human alias. Display metadata, never an authentication fact.
    pub alias: Option<String>,
    /// Always `admitted`; revoked entries are not offered as targets.
    pub state: &'static str,
    /// Whether this row is the node running the script.
    pub self_node: bool,
}

/// Build rows from one snapshot. Aliases are local display metadata; a
/// duplicated alias is retained for both nodes so the caller can see why a
/// target is ambiguous, but neither row is preferred.
pub fn rows(snapshot: &ClusterSnapshot) -> Vec<NodeRow> {
    snapshot
        .entries()
        .iter()
        .filter(|entry| entry.state == NodeState::Admitted)
        .map(|entry| {
            let alias = snapshot
                .aliases
                .get(&entry.node_fp)
                .map(|alias| strip_terminal_controls(alias).into_owned())
                .filter(|alias| !alias.is_empty());
            NodeRow {
                id: cluster::membership::addressing::node_label(&entry.node_fp),
                fingerprint: entry.node_fp.clone(),
                alias,
                state: "admitted",
                self_node: entry.node_fp == snapshot.identity.node_fp,
            }
        })
        .collect()
}

/// `remuda.cluster` namespace.
pub fn bindings(lua: &Lua) -> mlua::Result<Table> {
    let cluster_table = lua.create_table()?;
    cluster_table.set(
        "owner_mailbox_id",
        lua.create_function(|_, ()| {
            cluster::operator::inbox::owner_mailbox_id().map_err(mlua::Error::external)
        })?,
    )?;
    cluster_table.set(
        "_ensure_owner_mailbox",
        lua.create_function(|_, ()| {
            cluster::operator::inbox::ensure_owner_mailbox().map_err(mlua::Error::external)
        })?,
    )?;
    cluster_table.set(
        "nodes",
        lua.create_function(|lua, ()| -> mlua::Result<(Value, Option<String>)> {
            let snapshot = match cluster::membership::nodes::snapshot() {
                Ok(Some(snapshot)) => snapshot,
                Ok(None) => return Ok((Value::Nil, Some("no_cluster".to_owned()))),
                Err(_) => return Ok((Value::Nil, Some("cluster_state_unreadable".to_owned()))),
            };
            let list = lua.create_table()?;
            for row in rows(&snapshot) {
                let table = lua.create_table()?;
                table.set("id", row.id)?;
                table.set("fingerprint", row.fingerprint)?;
                if let Some(alias) = row.alias {
                    table.set("alias", alias)?;
                }
                table.set("state", row.state)?;
                table.set("self", row.self_node)?;
                list.set(list.len()? + 1, table)?;
            }
            Ok((Value::Table(list), None))
        })?,
    )?;
    butler_mail_bindings(lua, &cluster_table)?;
    peer_inbox_bindings(lua, &cluster_table)?;
    session_reference_bindings(lua, &cluster_table)?;
    Ok(cluster_table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::identity::NodeIdentity;
    use crate::cluster::membership::registry::{AuthorizedNode, Registry};
    use std::collections::BTreeMap;

    fn entry(fingerprint: &str, state: NodeState) -> AuthorizedNode {
        AuthorizedNode {
            node_fp: fingerprint.to_owned(),
            static_pubkey: String::new(),
            format_major: 1,
            format_minor: 0,
            endpoint: Some("192.0.2.1:7441".to_owned()),
            delivered_by: None,
            state,
            version: 1,
            by: String::new(),
            optional_fields: BTreeMap::new(),
        }
    }

    fn snapshot(entries: Vec<AuthorizedNode>, aliases: &[(&str, &str)]) -> ClusterSnapshot {
        ClusterSnapshot {
            identity: NodeIdentity {
                node_name: "self".to_owned(),
                node_fp: "SHA256:self".to_owned(),
                static_pubkey: vec![0; 32],
            },
            registry: Registry {
                authorized_nodes: entries,
            },
            aliases: aliases
                .iter()
                .map(|(fingerprint, alias)| ((*fingerprint).to_owned(), (*alias).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn admitted_self_and_peer_rows_carry_no_endpoint_or_key() {
        let snapshot = snapshot(
            vec![
                entry("SHA256:self", NodeState::Admitted),
                entry("SHA256:peer", NodeState::Admitted),
            ],
            &[("SHA256:peer", "studio")],
        );
        let rows = rows(&snapshot);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].id,
            cluster::membership::addressing::node_label("SHA256:self")
        );
        assert!(rows[0].self_node);
        assert_eq!(rows[0].alias, None);
        assert_eq!(rows[1].alias.as_deref(), Some("studio"));
        assert_eq!(rows[1].state, "admitted");
        assert!(!rows[1].self_node);
    }

    #[test]
    fn revoked_entries_are_not_offered() {
        let snapshot = snapshot(
            vec![
                entry("SHA256:self", NodeState::Admitted),
                entry("SHA256:gone", NodeState::Revoked),
            ],
            &[],
        );
        let rows = rows(&snapshot);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].fingerprint, "SHA256:self");
    }

    #[test]
    fn duplicate_aliases_both_appear_so_the_caller_can_see_the_ambiguity() {
        let snapshot = snapshot(
            vec![
                entry("SHA256:a", NodeState::Admitted),
                entry("SHA256:b", NodeState::Admitted),
            ],
            &[("SHA256:a", "studio"), ("SHA256:b", "studio")],
        );
        let rows = rows(&snapshot);
        assert_eq!(
            rows.iter()
                .filter(|row| row.alias.as_deref() == Some("studio"))
                .count(),
            2
        );
    }

    #[test]
    fn control_characters_in_an_alias_never_reach_lua() {
        let snapshot = snapshot(
            vec![entry("SHA256:peer", NodeState::Admitted)],
            &[("SHA256:peer", "st\u{1b}]0;pwn\u{7}udio")],
        );
        let rows = rows(&snapshot);
        assert_eq!(rows[0].alias.as_deref(), Some("st]0;pwnudio"));
    }
}
