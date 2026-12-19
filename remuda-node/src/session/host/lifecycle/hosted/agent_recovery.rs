//! Durable stop and resume of one hosted execution.

use super::{hex, random, Hosting, Hosts, NewHosted};
use crate::session::host::endpoint::api::Identity as HostIdentity;
use crate::session::host::inventory::model::{Entry, Index, Phase};
use crate::session::recovery::{Journal, Phase as RecoveryPhase, Slot};
use std::io;
use std::path::PathBuf;

/// A missing listener or an evicted retirement record cannot prove that the
/// child exited. Require the completed host's full identity and observed exit.
pub(in crate::session::host) fn proves_agent_retirement(slot: &Slot, inventory: &Index) -> bool {
    !inventory.entries.contains_key(&slot.name)
        && inventory.tombstones.iter().any(|done| {
            done.name == slot.name
                && done.identity.session == slot.session
                && done.identity.instance == slot.instance
                && done.identity.host == slot.host
                && done.generation != 0
        })
}

/// The binding path and correlation nonce from the launch record itself.
pub(in crate::session) struct OwnedAgentBinding {
    pub path: String,
    pub nonce: String,
}

impl Hosting {
    pub(in crate::session) fn owned_agent_binding(
        &self,
        target: &remuda_core::session::operations::Identity,
        provider: &str,
    ) -> io::Result<Option<OwnedAgentBinding>> {
        let Some(hosts) = self.hosts(false)? else {
            return Ok(None);
        };
        let index = hosts
            .owner
            .index()
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        let Some(entry) = index.entries.get(&target.name).filter(|entry| {
            Some(entry.identity.host) == target.host
                && entry.identity.session == target.id
                && entry.identity.instance == target.instance
                && entry.phase == Phase::Registered
        }) else {
            return Ok(None);
        };
        let launch: super::Launch = serde_json::from_str(entry.launch_payload.get())?;
        Ok(recovery_binding(&launch, provider))
    }

    pub(in crate::session) fn prepare_agent_stop(
        &self,
        target: &remuda_core::session::operations::Identity,
        provider: &str,
        conversation: &str,
    ) -> io::Result<bool> {
        let _permit = self.gate.enter().map_err(io::Error::other)?;
        let Some(host) = target.host else {
            return Ok(false);
        };
        let Some(hosts) = self.hosts(false)? else {
            return Ok(false);
        };
        let expected = HostIdentity {
            host,
            session: target.id.clone(),
            instance: target.instance.clone(),
        };
        hosts.begin_recovery(&target.name, &expected, provider, conversation)
    }

    pub(in crate::session) fn saved_agent_conversation(
        &self,
        name: &str,
        id: &str,
        instance: &str,
    ) -> io::Result<Option<(String, String)>> {
        let Some(slot) = self.agent_recovery_slot(name)? else {
            return Ok(None);
        };
        Ok((slot.session == id
            && slot.instance == instance
            && slot.phase == RecoveryPhase::Stopped)
            .then_some((slot.provider, slot.conversation)))
    }

    pub(in crate::session) fn active_agent_recoveries(&self) -> io::Result<Vec<Slot>> {
        // Lua can boot while this daemon is still a reload candidate. It may
        // read recovery intents but cannot claim the host inventory or advance them.
        let directory = self.state_root()?.join("recovery");
        let Some(journal) = Journal::open_existing(&directory)? else {
            return Ok(Vec::new());
        };
        journal.active()
    }

    pub(in crate::session) fn agent_recovery_slot(&self, name: &str) -> io::Result<Option<Slot>> {
        let Some(hosts) = self.hosts(false)? else {
            return Ok(None);
        };
        hosts.recovery_slot(name)
    }

    pub(in crate::session) fn claim_agent_resume(
        &self,
        name: &str,
        session: &str,
        stopped_instance: &str,
    ) -> io::Result<Option<Slot>> {
        let _permit = self.gate.enter().map_err(io::Error::other)?;
        let Some(hosts) = self.hosts(false)? else {
            return Ok(None);
        };
        hosts.claim_recovery(name, session, stopped_instance)
    }

    pub(in crate::session) fn finish_agent_resume(
        &self,
        target: &remuda_core::session::operations::Identity,
        conversation: &str,
    ) -> io::Result<bool> {
        let _permit = self.gate.enter().map_err(io::Error::other)?;
        let Some(hosts) = self.hosts(false)? else {
            return Ok(false);
        };
        hosts.finish_recovery(target, conversation)
    }
}

fn recovery_binding(launch: &super::Launch, provider: &str) -> Option<OwnedAgentBinding> {
    let expected = match provider {
        "codex" => "_codex_tui",
        "opencode" => "_opencode_tui",
        _ => return None,
    };
    let mut arguments = launch.argv.iter();
    arguments.next()?;
    let verb = match arguments.next()?.as_str() {
        "-s" | "--server" => {
            arguments.next()?;
            arguments.next()?.as_str()
        }
        verb => verb,
    };
    if verb != expected {
        return None;
    }
    let mut bindings = arguments
        .as_slice()
        .windows(2)
        .filter(|pair| pair[0] == "--binding");
    let path = &bindings.next()?[1];
    if bindings.next().is_some() || !std::path::Path::new(path).is_absolute() {
        return None;
    }
    let nonce = launch
        .env
        .iter()
        .find(|(name, _)| name == "REMUDA_BUTLER_BINDING_NONCE")
        .map(|(_, value)| value.clone())?;
    Some(OwnedAgentBinding {
        path: path.clone(),
        nonce,
    })
}

impl Hosts {
    fn recovery_directory(&self) -> PathBuf {
        self.root.join("recovery")
    }

    pub(super) fn recovery_slot(&self, name: &str) -> io::Result<Option<Slot>> {
        let Some(journal) = Journal::open_existing(&self.recovery_directory())? else {
            return Ok(None);
        };
        let Some(slot) = journal.find(name)? else {
            return Ok(None);
        };
        if slot.phase == RecoveryPhase::Stopped {
            return Ok(Some(slot));
        }
        let index = self
            .owner
            .index()
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        if index.fence().writer() != self.owner.writer() {
            return Ok(Some(slot));
        }
        let settled = match &slot.phase {
            RecoveryPhase::Stopping if proves_agent_retirement(&slot, &index) => {
                journal.record_stop(&slot)?
            }
            RecoveryPhase::Starting(replacement)
                if !index.entries.contains_key(name)
                    && index.tombstones.iter().any(|retired| {
                        retired.name == name
                            && retired.identity.session == slot.session
                            && retired.identity.instance == *replacement
                            && retired.generation != 0
                    }) =>
            {
                journal.release_launch(name, &slot.session, replacement)?
            }
            _ => false,
        };
        if settled {
            return journal.find(name);
        }
        Ok(Some(slot))
    }

    fn claim_recovery(
        &self,
        name: &str,
        session: &str,
        stopped_instance: &str,
    ) -> io::Result<Option<Slot>> {
        let _serial = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut slot) = self.recovery_slot(name)? else {
            return Ok(None);
        };
        if slot.session != session
            || slot.instance != stopped_instance
            || slot.phase != RecoveryPhase::Stopped
        {
            return Ok(None);
        }
        let index = self
            .owner
            .index()
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        if index.fence().writer() != self.owner.writer() || index.entries.contains_key(name) {
            return Ok(None);
        }
        let next = hex(&random::<16>().map_err(io::Error::other)?);
        let Some(journal) = Journal::open_existing(&self.recovery_directory())? else {
            return Ok(None);
        };
        if !journal.claim(&slot, &next)? {
            return Ok(None);
        }
        slot.phase = RecoveryPhase::Starting(next);
        Ok(Some(slot))
    }

    /// The caller supplies a verified provider conversation. Check the exact
    /// registered execution at the owning inventory before authorizing stop.
    fn begin_recovery(
        &self,
        name: &str,
        expected: &HostIdentity,
        provider: &str,
        conversation: &str,
    ) -> io::Result<bool> {
        let _serial = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let index = self
            .owner
            .index()
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        if index.fence().writer() != self.owner.writer() {
            return Ok(false);
        }
        let Some(entry) = index.entries.get(name).filter(|entry| {
            entry.identity == *expected
                && entry.phase == Phase::Registered
                && !entry
                    .metadata
                    .contains_key(crate::session::host::lifecycle::recovery::CLOSING)
        }) else {
            return Ok(false);
        };
        Journal::open(&self.recovery_directory())?.begin(&Slot {
            name: name.into(),
            session: expected.session.clone(),
            instance: expected.instance.clone(),
            host: expected.host,
            provider: provider.into(),
            conversation: conversation.into(),
            remote_input_disabled: crate::session::host::lifecycle::recovery::remote_input_disabled(
                entry,
            ),
            phase: RecoveryPhase::Stopping,
        })
    }

    fn finish_recovery(
        &self,
        target: &remuda_core::session::operations::Identity,
        conversation: &str,
    ) -> io::Result<bool> {
        let _serial = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let index = self
            .owner
            .index()
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        if index.fence().writer() != self.owner.writer()
            || !index.entries.get(&target.name).is_some_and(|entry| {
                Some(entry.identity.host) == target.host
                    && entry.identity.session == target.id
                    && entry.identity.instance == target.instance
                    && entry.phase == Phase::Registered
                    && !entry
                        .metadata
                        .contains_key(crate::session::host::lifecycle::recovery::CLOSING)
            })
        {
            return Ok(false);
        }
        let Some(journal) = Journal::open_existing(&self.recovery_directory())? else {
            return Ok(false);
        };
        let Some(slot) = journal.find(&target.name)? else {
            return Ok(false);
        };
        if slot.conversation != conversation {
            return Ok(false);
        }
        journal.finish(&target.name, &target.id, &target.instance)
    }

    pub(super) fn release_unspawned(
        &self,
        name: &str,
        session: &str,
        instance: &str,
    ) -> io::Result<()> {
        if let Some(journal) = Journal::open_existing(&self.recovery_directory())? {
            if journal.release_launch(name, session, instance)? {
                return Ok(());
            }
        }
        Err(io::Error::other(
            "the approved recovery claim is unavailable",
        ))
    }

    pub(super) fn reserve_launch(
        &self,
        request: &NewHosted<'_>,
        entry: Entry,
    ) -> Result<(), String> {
        let _serial = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let journal = Journal::open_existing(&self.recovery_directory())
            .map_err(|error| error.to_string())?;
        let allowed = match journal {
            Some(journal) => journal
                .admits_launch(request.name, request.session_id, request.recovery_instance)
                .map_err(|error| error.to_string())?,
            None => request.recovery_instance.is_none(),
        };
        if !allowed {
            return Err(format!(
                "session reserved for agent recovery: {}",
                request.name
            ));
        }
        self.owner
            .reserve_launch(request.name.to_owned(), entry)
            .map_err(|error| format!("session host reservation: {error:?}"))
    }
}
