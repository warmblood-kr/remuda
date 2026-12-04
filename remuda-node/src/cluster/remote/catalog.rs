//! Catalog and input transport through the pinned cluster peer client.

use crate::workspace::catalog::remote::{
    poll_with_statuses, selected_snapshot, selected_sync_request, selected_sync_source,
    should_sync, synced_snapshot, RemoteInputTransport, RemoteList, RemotePoll, RemotePoller,
    RemoteSessionSnapshot, RemoteTarget, RemoteTransport, REMOTE_SYNC_TIMEOUT,
};
use remuda_core::protocol::{Request, Response};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One-shot Noise client used by the remote composer.
type RemoteTargetResolver = dyn Fn(&str) -> io::Result<crate::cluster::membership::addressing::ResolvedTarget>
    + Send
    + Sync;

pub struct ClusterRemoteInput {
    client: super::client::ClusterClient,
    local_static_private: zeroize::Zeroizing<Vec<u8>>,
    resolve: Box<RemoteTargetResolver>,
}

impl ClusterRemoteInput {
    pub fn system() -> io::Result<Self> {
        let local_static_private = crate::cluster::identity::load_static_private_key()?;
        let timeout = Duration::from_secs(1);
        let client = super::client::ClusterClient::with_timeouts(
            std::sync::Arc::new(crate::platform::clock::SystemWallClock::new()),
            super::client::ClientTimeouts {
                connect: timeout,
                read: timeout,
                total: timeout,
            },
        );
        Ok(Self::with_client(local_static_private, client, |node| {
            crate::cluster::membership::addressing::resolve_target(node, None)
        }))
    }

    pub fn with_client(
        local_static_private: zeroize::Zeroizing<Vec<u8>>,
        client: super::client::ClusterClient,
        resolve: impl Fn(&str) -> io::Result<crate::cluster::membership::addressing::ResolvedTarget>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            client,
            local_static_private,
            resolve: Box::new(resolve),
        }
    }
}

impl RemoteInputTransport for ClusterRemoteInput {
    fn send_input(&self, node: &str, request: &Request) -> io::Result<Response> {
        let target = (self.resolve)(node)?;
        let line_client;
        let client = if matches!(request, Request::InputLine { .. }) {
            line_client = self.client.with_request_timeout(Duration::from_secs(8));
            &line_client
        } else {
            &self.client
        };
        client
            .request(
                target.address,
                &target.pinned_static_key,
                &self.local_static_private,
                request,
            )
            .map_err(io::Error::other)
    }

    fn send_view(&self, node: &str, width: u16) -> io::Result<Response> {
        let target = (self.resolve)(node)?;
        let client = self.client.with_request_timeout(Duration::from_secs(3));
        client
            .request(
                target.address,
                &target.pinned_static_key,
                &self.local_static_private,
                &Request::RenderedSessionList { width },
            )
            .map_err(io::Error::other)
    }
}

/// Build poll targets from admitted registry entries. The shared target resolver
/// uses each entry's endpoint for routing and its pinned key for authentication.
pub fn registry_targets(
    registry: &crate::cluster::membership::registry::Registry,
    local_fingerprint: &str,
) -> Vec<RemoteTarget> {
    registry_targets_with_aliases(registry, local_fingerprint, &BTreeMap::new())
}

fn registry_targets_with_aliases(
    registry: &crate::cluster::membership::registry::Registry,
    local_fingerprint: &str,
    aliases: &BTreeMap<String, String>,
) -> Vec<RemoteTarget> {
    registry
        .authorized_nodes
        .iter()
        .filter(|entry| {
            entry.state == crate::cluster::membership::registry::NodeState::Admitted
                && entry.node_fp != local_fingerprint
        })
        .map(|entry| RemoteTarget {
            name: aliases.get(&entry.node_fp).cloned().unwrap_or_else(|| {
                crate::cluster::membership::addressing::node_label(&entry.node_fp)
            }),
            registry_key: entry.node_fp.clone(),
            addr_override: None,
        })
        .collect()
}

/// Remote protocol implementation using the cluster's shared target resolver
/// and pinned one-shot Noise client.
type TargetResolver = dyn Fn(&RemoteTarget) -> io::Result<crate::cluster::membership::addressing::ResolvedTarget>
    + Send
    + Sync;

pub struct ClusterRemoteTransport {
    client: super::client::ClusterClient,
    local_static_private: zeroize::Zeroizing<Vec<u8>>,
    resolve: Box<TargetResolver>,
}

impl ClusterRemoteTransport {
    pub fn system() -> io::Result<Self> {
        let local_static_private = crate::cluster::identity::load_static_private_key()?;
        let timeout = REMOTE_SYNC_TIMEOUT + Duration::from_secs(5);
        let client = super::client::ClusterClient::with_timeouts(
            Arc::new(crate::platform::clock::SystemWallClock::new()),
            super::client::ClientTimeouts {
                connect: Duration::from_secs(5),
                read: timeout,
                total: timeout,
            },
        );
        Ok(Self::with_client(local_static_private, client, |target| {
            crate::cluster::membership::addressing::resolve_target(
                &target.registry_key,
                target.addr_override,
            )
        }))
    }

    /// Construct with injected pinned identity resolution, primarily for
    /// isolated two-node tests. Production uses [`Self::system`].
    pub fn with_client(
        local_static_private: zeroize::Zeroizing<Vec<u8>>,
        client: super::client::ClusterClient,
        resolve: impl Fn(&RemoteTarget) -> io::Result<crate::cluster::membership::addressing::ResolvedTarget>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            client,
            local_static_private,
            resolve: Box::new(resolve),
        }
    }

    fn request(
        &self,
        target: &crate::cluster::membership::addressing::ResolvedTarget,
        request: &Request,
    ) -> io::Result<Response> {
        self.client
            .request(
                target.address,
                &target.pinned_static_key,
                &self.local_static_private,
                request,
            )
            .map_err(io::Error::other)
    }

    fn list_sessions(
        &self,
        target: &crate::cluster::membership::addressing::ResolvedTarget,
    ) -> io::Result<Vec<remuda_core::session::registry::SessionSummary>> {
        match self.request(target, &Request::List)? {
            Response::Sessions(sessions) => Ok(sessions),
            Response::Error(error) => Err(io::Error::other(error)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected remote List response: {other:?}"),
            )),
        }
    }

    /// Read the selected session with one request: a Sync long-poll against a
    /// captured prior, else a capture. The next Sync refreshes bracketed paste.
    fn selected_session_snapshot(
        &self,
        target: &crate::cluster::membership::addressing::ResolvedTarget,
        session: &remuda_core::session::registry::SessionSummary,
        prior: Option<&RemoteSessionSnapshot>,
    ) -> io::Result<RemoteSessionSnapshot> {
        let request = match prior.filter(|prior| should_sync(Some(prior))) {
            Some(prior) => selected_sync_request(prior),
            None => Request::CaptureStyled {
                name: session.name.clone(),
                scrollback: 0,
            },
        };
        let response = self.request(target, &request)?;
        selected_snapshot(session, prior, &request, response)
    }
}

impl RemoteTransport for ClusterRemoteTransport {
    fn poll_node(
        &self,
        target: &RemoteTarget,
        selected_session: Option<&str>,
        previous: &[RemoteSessionSnapshot],
    ) -> io::Result<RemotePoll> {
        let resolved = (self.resolve)(target)?;
        let started = Instant::now();
        let sessions = self.list_sessions(&resolved)?;
        Ok(poll_with_statuses(
            RemoteList::new(sessions),
            selected_session,
            previous,
            started,
            |session, prior| self.selected_session_snapshot(&resolved, session, prior),
        ))
    }

    /// One Sync for the selected session. Overload, errors and timeouts fail
    /// the poll (backoff); a restart or a missing prior asks for a List.
    fn sync_selected(
        &self,
        target: &RemoteTarget,
        selected_session: &str,
        previous: &[RemoteSessionSnapshot],
    ) -> io::Result<Option<Vec<RemoteSessionSnapshot>>> {
        let Some(prior) = selected_sync_source(previous, selected_session) else {
            return Ok(None);
        };
        let resolved = (self.resolve)(target)?;
        let response = self.request(&resolved, &selected_sync_request(prior))?;
        Ok(synced_snapshot(prior, response)?.map(|updated| {
            previous
                .iter()
                .map(|old| {
                    if old == prior {
                        updated.clone()
                    } else {
                        old.clone()
                    }
                })
                .collect()
        }))
    }
}

struct UnavailableRemoteTransport(String);

impl RemoteTransport for UnavailableRemoteTransport {
    fn poll_node(
        &self,
        _target: &RemoteTarget,
        _selected_session: Option<&str>,
        _previous: &[RemoteSessionSnapshot],
    ) -> io::Result<RemotePoll> {
        Err(io::Error::other(self.0.clone()))
    }
}

impl RemotePoller {
    pub fn from_registry(
        registry: &crate::cluster::membership::registry::Registry,
        local_fingerprint: &str,
    ) -> io::Result<Self> {
        let aliases = crate::cluster::configuration::node_aliases()?;
        let targets = registry_targets_with_aliases(registry, local_fingerprint, &aliases);
        let transport: Arc<dyn RemoteTransport> = match ClusterRemoteTransport::system() {
            Ok(transport) => Arc::new(transport),
            Err(error) => Arc::new(UnavailableRemoteTransport(format!(
                "remote transport unavailable: {error}"
            ))),
        };
        let local_fingerprint = local_fingerprint.to_owned();
        Ok(Self::new(targets, transport).with_directory(move || {
            let Some((_, registry)) = crate::cluster::membership::nodes::load()? else {
                return Err(io::Error::other("cluster identity unavailable"));
            };
            let aliases = crate::cluster::configuration::node_aliases()?;
            Ok(registry_targets_with_aliases(
                &registry,
                &local_fingerprint,
                &aliases,
            ))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_targets_exclude_revoked_members() {
        let registry = crate::cluster::membership::registry::Registry {
            authorized_nodes: vec![
                crate::cluster::membership::registry::AuthorizedNode {
                    node_fp: "admitted-fingerprint".into(),
                    static_pubkey: String::new(),
                    format_major: 1,
                    format_minor: 0,
                    endpoint: None,
                    delivered_by: None,
                    optional_fields: Default::default(),
                    state: crate::cluster::membership::registry::NodeState::Admitted,
                    version: 1,
                    by: "local".into(),
                },
                crate::cluster::membership::registry::AuthorizedNode {
                    node_fp: "revoked-fingerprint".into(),
                    static_pubkey: String::new(),
                    format_major: 1,
                    format_minor: 0,
                    endpoint: None,
                    delivered_by: None,
                    optional_fields: Default::default(),
                    state: crate::cluster::membership::registry::NodeState::Revoked,
                    version: 1,
                    by: "local".into(),
                },
            ],
        };
        let targets = registry_targets(&registry, "local");
        let aliases = BTreeMap::from([("admitted-fingerprint".into(), "macbook".into())]);
        let aliased = super::registry_targets_with_aliases(&registry, "local", &aliases);
        assert_eq!(aliased[0].registry_key, targets[0].registry_key);
        assert_eq!(aliased[0].name, "macbook");
        assert_eq!(
            targets[0].name,
            crate::cluster::membership::addressing::node_label("admitted-fingerprint")
        );
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].registry_key, "admitted-fingerprint");
    }
}
