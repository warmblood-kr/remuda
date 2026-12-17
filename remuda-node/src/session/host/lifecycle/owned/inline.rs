use super::*;
use crate::platform::clock::monotonic_millis;
use crate::session::host::endpoint::api::{HumanCounters, InlineInput};
use std::collections::{HashSet, VecDeque};

/// Reserved in this immutable host incarnation. Normal controller Input must
/// never be able to submit on this stream.
pub(crate) const INLINE_CLIENT: [u8; 16] = *b"remuda-inline-v1";
const MAX_PENDING_MS: u64 = 1500;
const MAX_COMMIT_MS: u64 = 250;
const RETAINED: usize = 32;
const MAX_SEEN: usize = 65_536;

pub(crate) struct InlinePrepared {
    input: InlineInput,
    humans: HumanCounters,
    expires_ms: u64,
}

struct InlineEntry {
    attempt: [u8; 16],
    sequence: u64,
    act: InputAct,
}

#[derive(Default)]
pub(super) struct InlineLedger {
    sequence: u64,
    entries: VecDeque<InlineEntry>,
    seen: HashSet<[u8; 16]>,
}

impl Owned {
    pub fn prepare_inline(
        &self,
        fence: Fence,
        input: InlineInput,
    ) -> Result<InlinePrepared, Error> {
        if input.attempt == [0; 16]
            || input.text.is_empty()
            || input.text.len() > 2 * 1024 + 224
            || input.text.chars().any(|c| c.is_control() && c != '\n')
            || input.settle_ms > 5000
            || input.human_idle_ms > 60_000
        {
            return Err(Error::Invalid("invalid inline input"));
        }
        let coordinator = self.coordinator.lock().unwrap();
        coordinator.authorize_writer(fence)?;
        let now = monotonic_millis().map_err(|_| Error::Invalid("inline clock unavailable"))?;
        Ok(InlinePrepared {
            input,
            humans: coordinator.human_counters(),
            expires_ms: now.saturating_add(MAX_PENDING_MS),
        })
    }

    pub fn admit_inline(
        &self,
        fence: Fence,
        prepared: InlinePrepared,
        expires_ms: u64,
    ) -> Result<Admission, Error> {
        if self
            .view
            .health()
            .map_err(|_| Error::Invalid("host health unavailable"))?
            .2
            || !self.session.is_alive()
            || self.session.is_closing()
        {
            return Err(Error::Invalid("host backend unavailable"));
        }
        let mut coordinator = self.coordinator.lock().unwrap();
        let mut ledger = self.inline.lock().unwrap();
        if ledger.seen.contains(&prepared.input.attempt) {
            return Ok(Admission::Existing(Lookup::Forgotten));
        }
        if ledger.seen.len() >= MAX_SEEN {
            return Err(Error::Invalid("inline attempt ledger is full"));
        }
        if coordinator.human_counters() != prepared.humans
            || (self.session.is_attached()
                && self
                    .session
                    .human_idle_for()
                    .is_none_or(|age| age < Duration::from_millis(prepared.input.human_idle_ms)))
        {
            return Err(Error::Invalid("human input took precedence"));
        }
        let sequence = ledger
            .sequence
            .checked_add(1)
            .ok_or(Error::Invalid("inline sequence exhausted"))?;
        let act = InputAct::TypeText {
            text: prepared.input.text,
            settle_ms: prepared.input.settle_ms,
        };
        let now = monotonic_millis().map_err(|_| Error::Invalid("inline clock unavailable"))?;
        if now >= expires_ms || now >= prepared.expires_ms || expires_ms - now > MAX_COMMIT_MS {
            return Err(Error::Invalid("inline admission expired"));
        }
        let admitted = coordinator.admit(fence, INLINE_CLIENT, sequence, &act)?;
        if matches!(admitted, Admission::Started(_)) {
            ledger.sequence = sequence;
            ledger.seen.insert(prepared.input.attempt);
            ledger.entries.push_back(InlineEntry {
                attempt: prepared.input.attempt,
                sequence,
                act,
            });
            if ledger.entries.len() > RETAINED {
                ledger.entries.pop_front();
            }
        }
        Ok(admitted)
    }

    pub fn recover_inline(&self, attempt: [u8; 16]) -> Result<(Lookup, Option<Completion>), Error> {
        let coordinator = self.coordinator.lock().unwrap();
        let ledger = self.inline.lock().unwrap();
        let Some(entry) = ledger.entries.iter().find(|entry| entry.attempt == attempt) else {
            return Ok((Lookup::Forgotten, None));
        };
        let (state, completion) = coordinator.recover(INLINE_CLIENT, entry.sequence, &entry.act)?;
        Ok((state, completion.cloned()))
    }
}
