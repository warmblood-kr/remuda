//! Session state for one execution node.

use remuda_core::session::agent::ExitInfo;
use remuda_core::Registry;
use std::path::Path;
use std::sync::Arc;

#[cfg(unix)]
use super::host::hosted::Hosting;

#[derive(Clone, Copy)]
pub(crate) enum ExitReason {
    Closed,
    Exited,
}

pub(crate) struct SessionExit {
    pub(crate) name: String,
    pub(crate) id: String,
    pub(crate) instance_id: String,
    pub(crate) reason: ExitReason,
    pub(crate) exit_info: Option<ExitInfo>,
}

impl SessionExit {
    pub(crate) fn closed(
        name: &str,
        id: &str,
        instance_id: &str,
        exit_info: Option<ExitInfo>,
    ) -> Self {
        Self {
            name: name.into(),
            id: id.into(),
            instance_id: instance_id.into(),
            reason: ExitReason::Closed,
            exit_info,
        }
    }
}

type ReapedSession = (String, String, String, &'static str, Option<ExitInfo>);

impl From<ReapedSession> for SessionExit {
    fn from((name, id, instance_id, reason, exit_info): ReapedSession) -> Self {
        let reason = match reason {
            "closed" => ExitReason::Closed,
            "exited" => ExitReason::Exited,
            _ => unreachable!("unexpected registry exit reason: {reason}"),
        };
        Self {
            name,
            id,
            instance_id,
            reason,
            exit_info,
        }
    }
}

pub(crate) struct SessionService {
    registry: Arc<Registry>,
    #[cfg(unix)]
    hosts: Arc<Hosting>,
}

impl SessionService {
    pub(crate) fn for_socket(socket: &Path, registry: Arc<Registry>) -> Self {
        #[cfg(not(unix))]
        let _ = socket;
        Self {
            registry,
            #[cfg(unix)]
            hosts: Arc::new(Hosting::for_socket(socket)),
        }
    }

    pub(crate) fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    #[cfg(unix)]
    pub(crate) fn hosts(&self) -> &Arc<Hosting> {
        &self.hosts
    }

    /// Retire each exited session and report its exact removed instance to
    /// the caller that won the registry removal.
    pub(crate) fn reap_exited(&self, mut report: impl FnMut(SessionExit)) {
        // Off by default. The flag is read from this node's environment.
        if std::env::var("REMUDA_KEEP_EXITED").is_ok_and(|value| value == "1") {
            return;
        }
        for reaped in self.registry.reap_with_exit_info() {
            report(reaped.into());
        }
        // Report the in-process exits before inspecting hosted sessions.
        for reaped in self.registry.reap_hosted_with_exit_info() {
            let exit = SessionExit::from(reaped);
            #[cfg(unix)]
            self.hosts.retire_closed(&exit.name, &exit.instance_id);
            report(exit);
        }
    }
}
