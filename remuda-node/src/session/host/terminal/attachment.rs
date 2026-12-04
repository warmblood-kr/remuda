//! A human attached to a host-backed session through the daemon (#713).
//! One Human-role connection holds one checked grant. Each write is one raw
//! sequence that the daemon waits to settle and then retires, so the host's
//! outcome window never fills and a later Stop is never held up by it.
//! A host that predates the human counters in Inspect cannot be granted;
//! the daemon's attach then stays read-only.
use crate::session::host::endpoint::api::{
    HumanCounters, Identity as HostIdentity, Request, Response,
};
use crate::session::host::lifecycle::entry::Client;
use crate::session::host::operations::result::Delivery;
use crate::session::host::terminal::human::{Raw, Retire};
use remuda_core::session::agent::{AgentError, OutputWakeup};
use remuda_core::session::operations::{
    AttachmentOperations, Error, Identity, Result, Unavailable,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long one write may take to settle before it is reported uncertain.
const SETTLE_DEADLINE: Duration = Duration::from_secs(30);
const SETTLE_POLL: Duration = Duration::from_millis(1);
/// Between tries while the host's raw window is full.
const BUSY_POLL: Duration = Duration::from_millis(20);
/// Grant races (another viewer granted between Inspect and grant) retried.
const GRANT_ATTEMPTS: usize = 3;

pub(crate) struct HostAttachment<'a> {
    session: &'a crate::session::host::endpoint::remote::HostSession,
    identity: Identity,
    grant: u64,
    client: Mutex<Client>,
    last_raw: Mutex<u64>,
    displaced: AtomicBool,
    gate: Arc<crate::session::host::operations::gate::Gate>,
}

impl<'a> HostAttachment<'a> {
    pub fn open(
        session: &'a crate::session::host::endpoint::remote::HostSession,
        endpoint: &Path,
        host: HostIdentity,
        identity: Identity,
        gate: Arc<crate::session::host::operations::gate::Gate>,
    ) -> Result<Self> {
        let _pass = gate.enter()?;
        let mut client = Client::open_human(endpoint, host)
            .map_err(|_| Error::Unavailable(Unavailable::Unsupported))?;
        for _ in 0..GRANT_ATTEMPTS {
            let counters = counters(&mut client)?;
            let response = client
                .request(&Request::HumanGrant {
                    request: random()?,
                    expected: counters.high_water,
                    recovery_secret: random()?,
                })
                .map_err(transport)?;
            match response {
                Response::HumanGranted { grant, .. } => {
                    // Earlier grants are inactive now; their leftovers would
                    // block this grant's writes. Best effort: a write retries.
                    let _ = session.discard_abandoned_raw();
                    return Ok(Self {
                        session,
                        identity,
                        grant,
                        client: Mutex::new(client),
                        last_raw: Mutex::new(counters.last_raw),
                        displaced: AtomicBool::new(false),
                        gate: Arc::clone(&gate),
                    });
                }
                Response::Error { code } if code == "human_grant_stale" => {}
                Response::Error { .. } => return Err(Error::Protocol("host refused attach")),
                _ => return Err(Error::Protocol("unexpected host grant reply")),
            }
        }
        Err(Error::Agent(AgentError::Busy))
    }

    fn client(&self) -> std::sync::MutexGuard<'_, Client> {
        self.client.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write one chunk as the next raw sequence, wait for it to settle, then
    /// retire it.
    fn write_chunk(
        &self,
        client: &mut Client,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let mut last_raw = self.last_raw.lock().unwrap_or_else(|e| e.into_inner());
        let mut sequence = *last_raw + 1;
        let mut resynced = false;
        let state = loop {
            let state = raw(client.request(&Request::HumanInput {
                grant: self.grant,
                sequence,
                bytes: bytes.to_vec(),
            }))?;
            match state {
                // Another grant's write moved the sequence; it is ours to follow once.
                Raw::OutOfOrder if !resynced => {
                    resynced = true;
                    sequence = counters(client)?.last_raw + 1;
                }
                // The window is full: the caller releases every lock and polls.
                Raw::Busy => return Err(Error::Agent(AgentError::Busy)),
                state => break state,
            }
        };
        let delivery = match state {
            Raw::New | Raw::Pending => self.settle(client, sequence, bytes, cancelled)?,
            Raw::Complete(delivery) => delivery,
            Raw::Stale => {
                self.displaced.store(true, Ordering::SeqCst);
                return Err(Error::Agent(AgentError::Attached));
            }
            Raw::Forgotten | Raw::Conflict | Raw::OutOfOrder => {
                return Err(Error::Protocol("host refused the input sequence"));
            }
            Raw::Busy => return Err(Error::Agent(AgentError::Busy)),
        };
        *last_raw = sequence;
        // A gone grant's leftovers ahead of ours make our cut conflict.
        if !retire(client, sequence) && self.session.discard_abandoned_raw().is_ok() {
            retire(client, sequence);
        }
        match delivery {
            Delivery::Written => Ok(()),
            Delivery::Rejected => Err(Error::Agent(AgentError::Io(
                "host rejected the input before writing it".into(),
            ))),
            Delivery::Indeterminate => Err(Error::Agent(AgentError::Io(
                "input may have been written partially".into(),
            ))),
        }
    }

    /// Write one chunk, releasing the gate and client while the host's raw
    /// window is full. No lock is held across the poll, so a takeover, a stop,
    /// or another viewer's grant can proceed and cancel this wait.
    fn write_chunk_waiting(&self, bytes: &[u8], cancelled: &dyn Fn() -> bool) -> Result<()> {
        let wait = BusyWait::new(Instant::now());
        loop {
            let outcome = {
                let _pass = self.gate.enter()?;
                let mut client = self.client();
                self.write_chunk(&mut client, bytes, cancelled)
            };
            match outcome {
                Ok(()) => return Ok(()),
                Err(Error::Agent(AgentError::Busy)) => {
                    wait.poll(Instant::now(), cancelled())?;
                    let _ = self.session.discard_abandoned_raw();
                    std::thread::sleep(BUSY_POLL);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// A detach stops the wait; what it leaves unretired a later grant discards.
    fn settle(
        &self,
        client: &mut Client,
        sequence: u64,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Delivery> {
        let until = Instant::now() + SETTLE_DEADLINE;
        loop {
            match raw(client.request(&Request::RecoverRaw {
                grant: self.grant,
                sequence,
                bytes: bytes.to_vec(),
            }))? {
                Raw::Complete(delivery) => return Ok(delivery),
                Raw::Pending if cancelled() => return Err(Error::Agent(AgentError::Attached)),
                Raw::Pending if Instant::now() < until => std::thread::sleep(SETTLE_POLL),
                Raw::Pending => {
                    return Err(Error::Agent(AgentError::Io(
                        "input did not settle in time".into(),
                    )))
                }
                _ => return Err(Error::Protocol("host lost the input outcome")),
            }
        }
    }
}

impl AttachmentOperations for HostAttachment<'_> {
    fn identity(&self) -> Identity {
        self.identity.clone()
    }
    fn generation(&self) -> u64 {
        self.grant
    }
    /// A newer grant took over, seen by a refused write or by Inspect.
    fn displaced(&self) -> Result<bool> {
        if self.displaced.load(Ordering::SeqCst) {
            return Ok(true);
        }
        let taken = counters(&mut self.client())?.high_water > self.grant;
        if taken {
            self.displaced.store(true, Ordering::SeqCst);
        }
        Ok(taken)
    }
    fn writer_timed_out(&self) -> Result<bool> {
        Ok(false)
    }
    fn write_raw(
        &self,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
        on_start: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<()> {
        for chunk in bytes.chunks(crate::session::host::endpoint::wire::MAX_INPUT) {
            if cancelled() {
                break;
            }
            on_start();
            self.write_chunk_waiting(chunk, cancelled)?;
        }
        Ok(())
    }
    /// The daemon paints host attaches from typed viewports instead.
    fn screen_bytes(&self) -> Result<Vec<u8>> {
        Err(Error::Unavailable(Unavailable::Unsupported))
    }
    fn wakeup(&self) -> Result<Option<OutputWakeup>> {
        Ok(None)
    }
}

/// Best effort: a cut that cannot retire now is retired by a later one.
fn retire(client: &mut Client, last: u64) -> bool {
    let Ok(Response::RawCut { cut }) = client.request(&Request::RawCut { last }) else {
        return false;
    };
    matches!(
        client.request(&Request::AcknowledgeRaw { cut }),
        Ok(Response::Retired {
            state: Retire::Retired | Retire::Forgotten
        })
    )
}

fn counters(client: &mut Client) -> Result<HumanCounters> {
    match client.request(&Request::Inspect).map_err(transport)? {
        Response::Info { info } => info
            .human
            .ok_or(Error::Unavailable(Unavailable::Unsupported)),
        Response::Error { .. } => Err(Error::Unavailable(Unavailable::Recovering)),
        _ => Err(Error::Protocol("unexpected host inspect reply")),
    }
}

fn raw(response: std::io::Result<Response>) -> Result<Raw> {
    match response.map_err(transport)? {
        Response::RawOutcome { state } => Ok(state),
        Response::Error { code } if code == "host_stopping" => {
            Err(Error::Unavailable(Unavailable::Recovering))
        }
        Response::Error { .. } => Err(Error::Protocol("host refused the input")),
        _ => Err(Error::Protocol("unexpected host input reply")),
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable(Unavailable::Transport))?;
    Ok(bytes)
}

fn transport(_: std::io::Error) -> Error {
    Error::Unavailable(Unavailable::Transport)
}

/// One write's wait while the host's raw window is full. The caller polls with
/// no gate or client lock held, so this only bounds and cancels the wait.
struct BusyWait {
    until: Instant,
}

impl BusyWait {
    fn new(now: Instant) -> Self {
        Self {
            until: now + SETTLE_DEADLINE,
        }
    }

    /// Continue polling, or end with the reason the write is refused.
    fn poll(&self, now: Instant, cancelled: bool) -> Result<()> {
        if cancelled {
            return Err(Error::Agent(AgentError::Attached));
        }
        if now >= self.until {
            return Err(Error::Agent(AgentError::Io(
                "the session's host is not taking input".into(),
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BusyWait, SETTLE_DEADLINE};
    use remuda_core::session::agent::AgentError;
    use remuda_core::session::operations::Error;
    use std::time::{Duration, Instant};

    fn io_message(result: Result<(), Error>) -> String {
        match result {
            Err(Error::Agent(AgentError::Io(message))) => message,
            other => panic!("expected an explicit refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_full_host_window_is_bounded_cancellable_and_refuses_at_the_ceiling() {
        let now = Instant::now();
        let wait = BusyWait {
            until: now + Duration::from_secs(1),
        };
        assert!(wait.poll(now, false).is_ok(), "a fresh wait keeps polling");
        assert!(
            matches!(
                wait.poll(now, true),
                Err(Error::Agent(AgentError::Attached))
            ),
            "a detach or takeover ends the wait immediately"
        );
        let refusal = io_message(wait.poll(now + Duration::from_secs(2), false));
        assert!(
            refusal.contains("not taking input"),
            "the ceiling is an explicit refusal, not a replay: {refusal}"
        );
        assert!(
            BusyWait::new(now).until <= now + SETTLE_DEADLINE,
            "the default ceiling is bounded"
        );
    }
}
