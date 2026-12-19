//! Session state for one execution node.

use remuda_core::session::agent::ExitInfo;
use remuda_core::Registry;
use std::path::Path;
use std::sync::Arc;

#[cfg(unix)]
use super::host::hosted::{Hosting, NewHosted};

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

    /// Public identity and execution state for the owning Lua image. Provider
    /// locations and launch credentials are held by the recovery controller.
    pub(crate) fn agent_recovery_snapshot(
        &self,
    ) -> std::io::Result<Vec<remuda_core::workspace::agent_recovery::Slot>> {
        #[cfg(unix)]
        use remuda_core::workspace::agent_recovery::{Phase as Reported, Slot};
        #[cfg(not(unix))]
        return Ok(Vec::new());
        #[cfg(unix)]
        self.hosts.active_agent_recoveries().map(|slots| {
            slots
                .into_iter()
                .map(|slot| {
                    use super::recovery::Phase;
                    let (phase, replacement) = match slot.phase {
                        Phase::Stopping => (Reported::Stopping, None),
                        Phase::Stopped => (Reported::Stopped, None),
                        Phase::Starting(instance) => (Reported::Starting, Some(instance)),
                    };
                    Slot {
                        name: slot.name,
                        id: slot.session,
                        instance_id: slot.instance,
                        phase,
                        replacement,
                    }
                })
                .collect()
        })
    }

    #[cfg(unix)]
    pub(crate) fn owned_agent_binding(
        &self,
        target: RecoveryTarget<'_>,
        provider: &str,
    ) -> std::io::Result<Option<(String, String)>> {
        let Some(handle) = self.registry.hosted(target.name) else {
            return Ok(None);
        };
        let identity = handle.identity();
        if identity.id != target.id || identity.instance != target.instance {
            return Ok(None);
        }
        self.hosts
            .owned_agent_binding(identity, provider)
            .map(|binding| binding.map(|binding| (binding.path, binding.nonce)))
    }

    #[cfg(unix)]
    pub(crate) fn saved_agent_conversation(
        &self,
        target: RecoveryTarget<'_>,
    ) -> std::io::Result<Option<(String, String)>> {
        self.hosts
            .saved_agent_conversation(target.name, target.id, target.instance)
    }

    /// Prepare before issuing Close; the durable stop stays unresolved until
    /// the host reaper can prove that this exact execution retired.
    #[cfg(unix)]
    pub(crate) fn stop_agent(
        &self,
        name: &str,
        logical_id: &str,
        instance_id: &str,
        provider: &str,
        conversation: &str,
        report: impl FnOnce(SessionExit),
    ) -> std::io::Result<bool> {
        let Some(handle) = self.registry.hosted(name) else {
            return Ok(false);
        };
        let target = handle.identity();
        if target.id != logical_id || target.instance != instance_id {
            return Ok(false);
        }
        if !self
            .hosts
            .prepare_agent_stop(target, provider, conversation)?
        {
            return Ok(false);
        }
        let removed = self
            .registry
            .close_instance(name, instance_id)
            .transpose()
            .map_err(|error| std::io::Error::other(error.to_string()))?
            .unwrap_or_default();
        if removed {
            self.hosts.retire_closed(name, instance_id);
            report(SessionExit::closed(name, logical_id, instance_id, None));
        }
        // A reaper may have removed the exact execution first. The durable
        // intent was still accepted and the reaper owns its exit publication.
        Ok(true)
    }

    #[cfg(unix)]
    pub(crate) fn start_agent_replacement(
        &self,
        target: RecoveryTarget<'_>,
        command: Vec<String>,
        cwd: &str,
        env: std::collections::HashMap<String, String>,
    ) -> Result<remuda_core::session::operations::Identity, String> {
        let _in_flight =
            crate::daemon::NewRequestInFlight::start().ok_or("daemon shutdown is in progress")?;
        if !super::host::hosting() || command.is_empty() {
            return Err("agent recovery requires hosted sessions and a provider launch".into());
        }
        if self.registry.hosted(target.name).is_some() || self.registry.get(target.name).is_some() {
            return Err("the previous session has not finished stopping".into());
        }
        let claimed = self
            .hosts
            .claim_agent_resume(target.name, target.id, target.instance)
            .map_err(|error| error.to_string())?
            .ok_or("the stopped session could not be claimed")?;
        let super::recovery::Phase::Starting(instance) = &claimed.phase else {
            return Err("the stopped session has no replacement claim".into());
        };
        self.hosts.spawn(
            &self.registry,
            &NewHosted {
                name: &claimed.name,
                session_id: &claimed.session,
                recovery_instance: Some(instance),
                command: &command,
                size: crate::terminal::terminal_size(),
                cwd: Some(cwd),
                env: &crate::daemon::session_environment(&claimed.name, &claimed.session, env),
                remote_input_disabled: claimed.remote_input_disabled,
            },
        )?;
        self.registry
            .hosted(&claimed.name)
            .filter(|handle| {
                handle.identity().id == claimed.session && &handle.identity().instance == instance
            })
            .map(|handle| handle.identity().clone())
            .ok_or_else(|| "the exact replacement has not published".to_owned())
    }

    #[cfg(unix)]
    pub(crate) fn finish_agent_replacement(
        &self,
        target: RecoveryTarget<'_>,
        conversation: &str,
    ) -> std::io::Result<bool> {
        let Some(handle) = self.registry.hosted(target.name) else {
            return Ok(false);
        };
        let identity = handle.identity();
        if identity.id != target.id || identity.instance != target.instance {
            return Ok(false);
        }
        self.hosts.finish_agent_resume(identity, conversation)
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

#[cfg(unix)]
pub(crate) struct RecoveryTarget<'a> {
    pub(crate) name: &'a str,
    pub(crate) id: &'a str,
    pub(crate) instance: &'a str,
}
