//! Live routing metadata for one paired connection.

use remuda_native::net::join::{ClientTerminalTarget, OperatorGateway};
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub(super) struct PairedRoute(Arc<RwLock<RouteState>>);

pub(super) struct RouteState {
    pub(super) primary: Option<String>,
    pub(super) primary_label: Option<String>,
    pub(super) standby: Option<OperatorGateway>,
}

impl PairedRoute {
    pub(super) fn new(primary: Option<String>, standby: Option<OperatorGateway>) -> Self {
        Self(Arc::new(RwLock::new(RouteState {
            primary,
            primary_label: None,
            standby,
        })))
    }

    pub(super) fn read<T>(&self, read: impl FnOnce(&RouteState) -> T) -> T {
        let state = self.0.read().unwrap_or_else(|error| error.into_inner());
        read(&state)
    }

    pub(super) fn observe_primary(&self, fingerprint: String, label: String) -> bool {
        let mut state = self.0.write().unwrap_or_else(|error| error.into_inner());
        let changed = state.primary.as_ref() != Some(&fingerprint);
        state.primary = Some(fingerprint);
        state.primary_label = Some(label);
        changed
    }

    pub(super) fn observe_standby(&self, standby: OperatorGateway) {
        self.0
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .standby = Some(standby);
    }

    pub(super) fn standby(&self) -> Option<OperatorGateway> {
        self.read(|state| state.standby.clone())
    }

    pub(super) fn bind(
        &self,
        peer: Option<&str>,
        name: &str,
        instance: &str,
    ) -> Option<BoundPairedTarget> {
        let target = self.read(|state| {
            let node = peer.or(state.primary.as_deref())?.to_owned();
            Some(ClientTerminalTarget {
                node,
                name: name.to_owned(),
                instance_id: instance.to_owned(),
            })
        })?;
        Some(BoundPairedTarget {
            target,
            route: self.clone(),
        })
    }
}

#[derive(Clone)]
pub(super) struct BoundPairedTarget {
    pub(super) target: ClientTerminalTarget,
    route: PairedRoute,
}

impl BoundPairedTarget {
    pub(super) fn standby(&self) -> Option<OperatorGateway> {
        self.route.standby()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(expires_at: u64) -> OperatorGateway {
        OperatorGateway {
            address: "127.0.0.1:7441".parse().unwrap(),
            public_key: [1; 32],
            expires_at,
            terminal_input: true,
            documents: true,
        }
    }

    #[test]
    fn paired_adapters_see_lease_renewal_without_retargeting_an_existing_session() {
        let catalog = PairedRoute::new(Some("original".into()), Some(lease(100)));
        let terminal = catalog.clone();
        let documents = catalog.clone();
        let pending_input = terminal.bind(None, "agent", "first-instance").unwrap();
        let linked_file = documents.bind(None, "agent", "first-instance").unwrap();

        catalog.observe_standby(lease(200));
        catalog.observe_primary("observed".into(), "Observed node".into());

        for bound in [&pending_input, &linked_file] {
            assert_eq!(bound.target.node, "original");
            assert_eq!(bound.target.instance_id, "first-instance");
            assert_eq!(bound.standby().unwrap().expires_at, 200);
        }
        for adapter in [&terminal, &documents] {
            let bound = adapter.bind(None, "agent", "other-instance").unwrap();
            assert_eq!(bound.target.node, "observed");
            assert_eq!(bound.target.instance_id, "other-instance");
            assert_eq!(bound.standby().unwrap().expires_at, 200);
            assert!(adapter.read(|state| state.primary_label.as_deref() == Some("Observed node")));
        }
    }
}
