//! Durable controller input bridge and launch/retire writes for one owner.
use crate::session::host::endpoint::api::{OutcomeState, Request, Response};
use crate::session::host::endpoint::wire::InputAct;
use crate::session::host::inventory::disk::{Error, Store};
use crate::session::host::inventory::model::{
    self, Fence, InputMutation, InputPhase, Key, Lookup, Mutation, Target,
};
use crate::session::host::lifecycle::entry::Client;
use crate::session::host::operations::result::Completion;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) enum Progress {
    Pending,
    Complete(Completion),
    Forgotten,
    Conflict,
    OutOfOrder,
    /// Persisted admission and host absence disagree; never synthesize a retry.
    Indeterminate,
    /// The host answered but its lease is held, e.g. by the admitted act itself.
    Busy,
    /// Transport failure or a refused connection; retain identity.
    Unavailable,
}
/// Metadata namespace a daemon writes once it closed a session's child.
pub(crate) const CLOSING: &str = "closing";
/// Per-instance remote input policy. Missing or unknown data is disabled.
pub(crate) const REMOTE_INPUT_POLICY: &str = "remote-input-policy";

/// Canonical explicit cwd captured when this exact instance was reserved.
pub(crate) const LAUNCH_WORKDIR: &str = "launch-workdir";

pub(crate) fn launch_workdir(entry: &model::Entry) -> Option<PathBuf> {
    let value = entry.metadata.get(LAUNCH_WORKDIR)?;
    if value.schema != 1 {
        return None;
    }
    let path = serde_json::from_str::<PathBuf>(value.payload.get()).ok()?;
    path.is_absolute().then_some(path)
}

pub(crate) fn remote_input_disabled(entry: &model::Entry) -> bool {
    let Some(value) = entry.metadata.get(REMOTE_INPUT_POLICY) else {
        return true;
    };
    if value.schema != 1 {
        return true;
    }
    serde_json::from_str::<bool>(value.payload.get()).unwrap_or(true)
}
/// One writer claim: a fresh nonce under the next epoch. A host publishing
/// between our read and commit is retried, not fatal.
fn new_claim(store: &Store) -> Result<Fence, Error> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| Error::Data(model::Error::Unavailable))?;
    let until = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match store.commit(
            store.read()?.cursor(),
            None,
            Mutation::Claim { nonce },
            Duration::from_secs(1),
        ) {
            Ok(applied) => return Ok(applied.fence),
            Err(Error::Busy | Error::Data(model::Error::StaleRevision))
                if std::time::Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}
pub(crate) struct Owner {
    store: Store,
    /// Replaced only by [`Owner::reclaim`].
    fence: std::sync::Mutex<Fence>,
}
impl Owner {
    /// A process-level owner, shared across sessions; not one new claim per act.
    pub fn claim(store: Store) -> Result<Self, Error> {
        let fence = new_claim(&store)?;
        Ok(Self {
            store,
            fence: std::sync::Mutex::new(fence),
        })
    }
    /// Claim again with a newer epoch, fencing whoever claimed since; for a
    /// daemon that takes its sessions back after a failed handover (#713).
    /// Work under the old fence then fails with `StaleFence`, never twice.
    pub fn reclaim(&self) -> Result<(), Error> {
        let fence = new_claim(&self.store)?;
        *self.fence.lock().unwrap_or_else(|e| e.into_inner()) = fence;
        Ok(())
    }
    fn fence(&self) -> Fence {
        *self.fence.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Durable publication precedes any host connection, effect or caller receipt.
    pub fn reserve(
        &self,
        target: Target,
        intent: [u8; 16],
        client: [u8; 16],
        sequence: u64,
        act: InputAct,
    ) -> Result<Key, Error> {
        let key = Key {
            client,
            sequence,
            payload: act
                .digest()
                .map_err(|reason| Error::Data(model::Error::Invalid(reason)))?,
        };
        let index = self.store.read()?;
        let existing = match index.lookup(&target, &key)? {
            Lookup::Pending(pending) => Some(pending),
            Lookup::Complete(result) => Some(&result.reservation),
            Lookup::Absent => None,
            _ => return Err(Error::Data(model::Error::Conflict)),
        };
        if let Some(existing) = existing {
            return if existing.intent == intent {
                Ok(key)
            } else {
                Err(Error::Data(model::Error::Conflict))
            };
        }
        self.commit(
            target,
            InputMutation::Reserve {
                intent,
                key: key.clone(),
                act,
            },
        )?;
        #[cfg(test)]
        tests::cut(1);
        Ok(key)
    }
    /// Caller may recover a key from disk without having received reserve's ACK.
    /// All RPCs occur outside the file lock; only the stored original act is sent.
    pub fn resume(&self, target: Target, key: Key, endpoint: &Path) -> Result<Progress, Error> {
        let index = self.store.read()?;
        let pending = match index.lookup(&target, &key)? {
            Lookup::Complete(result) => return Ok(Progress::Complete(result.completion.clone())),
            Lookup::Forgotten => return Ok(Progress::Forgotten),
            Lookup::Conflict => return Ok(Progress::Conflict),
            Lookup::OutOfOrder => return Ok(Progress::OutOfOrder),
            Lookup::Absent => return Ok(Progress::Indeterminate),
            Lookup::Pending(pending) => pending.clone(),
        };
        // Skip the disk commit only while this exact fence (store incarnation,
        // epoch, nonce) is current and already wrote the act; otherwise Adopt
        // runs and a newer claim fails with StaleFence before any RPC.
        let fence = self.fence();
        if pending.writer_epoch != fence.epoch() || index.fence() != fence {
            self.commit(copy_target(&target), InputMutation::Adopt(key.clone()))?;
        }
        let Ok(mut peer) = Client::open_recovering(endpoint, target.identity.clone()) else {
            return Ok(Progress::Unavailable);
        };
        // A durably admitted act only needs observation. No controller lease
        // or input dispatch is needed to recover that act's original result.
        let was_admitted = pending.phase == InputPhase::Admitted;
        if !was_admitted {
            // Prior connections and the entire admitted act must drain first. This
            // physical lease is independent of the durable controller writer fence.
            match peer.acquire(self.writer()) {
                Ok(Response::Granted { .. }) => {}
                // A live host still running an admitted act (or another holder).
                Ok(Response::Error { code }) if code == "controller_busy" => {
                    return Ok(Progress::Busy)
                }
                // A newer daemon reached this host first; this owner may not write.
                Ok(Response::Error { code }) if code == "superseded_writer" => {
                    return Err(Error::Data(model::Error::StaleFence))
                }
                _ => return Ok(Progress::Unavailable),
            }
        }
        let request = Request::Recover {
            client: key.client,
            sequence: key.sequence,
            act: pending.act.clone(),
        };
        let response = match peer.request(&request) {
            Ok(response) => response,
            Err(_) => return Ok(Progress::Unavailable),
        };
        if !was_admitted
            && matches!(
                response,
                Response::Outcome {
                    state: OutcomeState::New,
                    completion: None
                }
            )
        {
            return self.admit_reserved(target, key, pending.act, &mut peer);
        }
        self.observe_outcome(target, key, response)
    }
    pub fn index(&self) -> Result<model::Index, Error> {
        self.store.read()
    }
    /// What a fencing host is shown; it refuses every older writer after this.
    pub fn writer(&self) -> crate::session::host::endpoint::api::Writer {
        self.fence().writer()
    }
    /// Whether this owner's exact fence is still the store's current writer.
    pub fn current(&self) -> Result<bool, Error> {
        Ok(self.store.read()?.fence() == self.fence())
    }
    /// Durable launch reservation under this owner's fence, before any spawn.
    /// Contention (another writer, such as a background retire, committed
    /// first) is retried briefly; nothing was reserved by a refused commit.
    pub fn reserve_launch(&self, name: String, entry: model::Entry) -> Result<(), Error> {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match self.store.commit(
                self.store.read()?.cursor(),
                Some(self.fence()),
                Mutation::ReserveLaunch {
                    name: name.clone(),
                    entry: entry.clone(),
                },
                Duration::from_secs(1),
            ) {
                Ok(_) => return Ok(()),
                Err(Error::Busy | Error::Data(model::Error::StaleRevision))
                    if std::time::Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
    }
    /// Cancel only when this launcher knows the OS created no process.
    /// Exact identity, launch and current writer fence prevent deleting a successor.
    pub fn cancel_unspawned(&self, target: Target, launch: [u8; 16]) -> Result<(), Error> {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let current = self.store.read()?;
            let target = copy_target(&target);
            match self.store.commit(
                current.cursor(),
                Some(self.fence()),
                Mutation::CancelUnspawned { target, launch },
                Duration::from_secs(1),
            ) {
                Ok(_) => return Ok(()),
                Err(Error::Busy | Error::Data(model::Error::StaleRevision))
                    if std::time::Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Persist this exact instance's remote input policy under the current fence.
    pub fn set_remote_input_disabled(&self, target: Target, disabled: bool) -> Result<(), Error> {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let index = self.store.read()?;
            let entry = index
                .entries
                .get(&target.name)
                .ok_or(Error::Data(model::Error::Conflict))?;
            if entry.identity != target.identity {
                return Err(Error::Data(model::Error::Conflict));
            }
            let expected = entry.metadata.get(REMOTE_INPUT_POLICY).map(|v| v.revision);
            let update = model::MetadataUpdate {
                namespace: REMOTE_INPUT_POLICY.into(),
                expected,
                value: model::Namespace::new(1, if disabled { "true" } else { "false" })
                    .map_err(Error::Data)?,
            };
            match self.store.commit(
                index.cursor(),
                Some(self.fence()),
                Mutation::Metadata {
                    target: copy_target(&target),
                    update,
                },
                Duration::from_secs(1),
            ) {
                Ok(_) => return Ok(()),
                Err(Error::Busy | Error::Data(model::Error::StaleRevision))
                    if std::time::Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Durable close intent: discovery tears such an entry down instead of
    /// registering it again. Idempotent; contention is retried briefly.
    pub fn mark_closing(&self, target: Target) -> Result<(), Error> {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let index = self.store.read()?;
            let entry = index
                .entries
                .get(&target.name)
                .ok_or(Error::Data(model::Error::Unavailable))?;
            if entry.identity != target.identity {
                return Err(Error::Data(model::Error::Conflict));
            }
            if entry.metadata.contains_key(CLOSING) {
                return Ok(());
            }
            let update = model::MetadataUpdate {
                namespace: CLOSING.into(),
                expected: None,
                value: model::Namespace::new(1, "true").map_err(Error::Data)?,
            };
            match self.store.commit(
                index.cursor(),
                Some(self.fence()),
                Mutation::Metadata {
                    target: copy_target(&target),
                    update,
                },
                Duration::from_secs(1),
            ) {
                Ok(_) => return Ok(()),
                Err(Error::Busy | Error::Data(model::Error::StaleRevision))
                    if std::time::Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
    }
    /// Remove an exited, settled entry; the host must already be stopped.
    pub fn retire(&self, target: Target) -> Result<(), Error> {
        let index = self.store.read()?;
        let identity = target.identity.clone();
        let endpoint = index
            .entries
            .get(&target.name)
            .filter(|entry| entry.identity == identity)
            .and_then(|entry| entry.birth.as_ref())
            .map(|birth| Path::new(birth.endpoint()));
        self.store.commit(
            index.cursor(),
            Some(self.fence()),
            Mutation::Exit {
                target,
                operation: model::ExitMutation::Retire,
            },
            Duration::from_secs(1),
        )?;
        if let Some(endpoint) = endpoint {
            crate::session::host::endpoint::unix::remove_owner_record(endpoint, &identity);
        }
        Ok(())
    }
    /// Explicit stop can retire an abandoned instance even if it died before
    /// publishing a settled exit. Check the proof against the same revision
    /// and identity used by the fenced mutation.
    pub fn retire_dead(&self, target: Target) -> Result<bool, Error> {
        let index = self.store.read()?;
        let Some(entry) = index.entries.get(&target.name) else {
            return Ok(true);
        };
        if entry.identity != target.identity {
            return Ok(true);
        }
        let Some(birth) = &entry.birth else {
            return Ok(false);
        };
        let endpoint = Path::new(birth.endpoint());
        if !crate::session::host::endpoint::unix::recorded_owner(endpoint, &entry.identity)
            .is_ok_and(|process| crate::session::host::endpoint::unix::owner_exited(process.host))
        {
            return Ok(false);
        }
        self.store.commit(
            index.cursor(),
            Some(self.fence()),
            Mutation::Exit {
                target,
                operation: model::ExitMutation::RetireDead {
                    launch: entry.launch,
                },
            },
            Duration::from_secs(1),
        )?;
        crate::session::host::endpoint::unix::remove_owner_record(endpoint, &entry.identity);
        Ok(true)
    }
    /// Called after verified process termination or an explicit stale-listener removal.
    #[cfg(target_os = "macos")]
    pub(in crate::session::host) fn retire_confirmed_removal(
        &self,
        target: &Target,
    ) -> Result<(), Error> {
        let until = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            let index = self.store.read()?;
            let Some(entry) = index.entries.get(&target.name) else {
                return Ok(());
            };
            if entry.identity != target.identity {
                return Err(Error::Data(model::Error::Conflict));
            }
            let result = self.store.commit(
                index.cursor(),
                Some(self.fence()),
                Mutation::Exit {
                    target: Target {
                        name: target.name.clone(),
                        identity: target.identity.clone(),
                    },
                    operation: model::ExitMutation::RetireDead {
                        launch: entry.launch,
                    },
                },
                Duration::from_millis(200),
            );
            match result {
                Ok(_) => return Ok(()),
                Err(Error::Data(model::Error::Conflict)) if std::time::Instant::now() < until => {
                    continue
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Publish that the caller received this exact result; then it may be GC'd.
    pub fn consume(
        &self,
        target: Target,
        key: Key,
        intent: [u8; 16],
        completion: &Completion,
    ) -> Result<(), Error> {
        let index = self.store.read()?;
        let expected = index
            .entries
            .get(&target.name)
            .and_then(|entry| entry.metadata.get("consumer"))
            .map(|namespace| namespace.revision);
        let encoded = serde_json::to_vec(completion)
            .map_err(|_| Error::Data(model::Error::Invalid("completion encoding")))?;
        let receipt = serde_json::json!({"sequence": key.sequence}).to_string();
        let checkpoint = model::ConsumerCheckpoint {
            intent,
            outcome: model::hash(&encoded),
            metadata: model::MetadataUpdate {
                namespace: "consumer".into(),
                expected,
                value: model::Namespace::new(1, &receipt).map_err(Error::Data)?,
            },
        };
        self.commit(target, InputMutation::Consume { key, checkpoint })
    }
    /// This is the only resolver branch that may submit bytes to the host.
    fn admit_reserved(
        &self,
        target: Target,
        key: Key,
        act: InputAct,
        peer: &mut Client,
    ) -> Result<Progress, Error> {
        let response = peer.request(&Request::Input {
            client: key.client,
            sequence: key.sequence,
            act,
        });
        #[cfg(test)]
        if matches!(response, Ok(Response::Admitted)) {
            tests::cut(2);
            tests::cut(3);
        }
        let phase = if matches!(response, Ok(Response::Admitted)) {
            InputPhase::Admitted
        } else {
            InputPhase::Indeterminate
        };
        self.commit(target, InputMutation::Observe { key, phase })?;
        Ok(Progress::Pending)
    }

    fn observe_outcome(
        &self,
        target: Target,
        key: Key,
        response: Response,
    ) -> Result<Progress, Error> {
        match response {
            Response::Outcome {
                state: OutcomeState::Complete,
                completion: Some(completion),
            } => {
                let completion = completion.bounded();
                self.commit(
                    target,
                    InputMutation::Complete {
                        key,
                        completion: completion.clone(),
                    },
                )?;
                Ok(Progress::Complete(completion))
            }
            Response::Outcome {
                state: OutcomeState::Pending,
                completion: None,
            } => Ok(Progress::Pending),
            Response::Outcome {
                state: OutcomeState::Forgotten,
                completion: None,
            } => Ok(Progress::Forgotten),
            Response::Outcome {
                state: OutcomeState::Conflict,
                completion: None,
            } => Ok(Progress::Conflict),
            Response::Outcome {
                state: OutcomeState::OutOfOrder,
                completion: None,
            } => Ok(Progress::OutOfOrder),
            _ => Ok(Progress::Indeterminate),
        }
    }
    fn commit(&self, target: Target, operation: InputMutation) -> Result<(), Error> {
        self.store.commit(
            self.store.read()?.cursor(),
            Some(self.fence()),
            Mutation::Input { target, operation },
            Duration::from_secs(1),
        )?;
        Ok(())
    }
}
fn copy_target(target: &Target) -> Target {
    Target {
        name: target.name.clone(),
        identity: target.identity.clone(),
    }
}
#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
