//! Instance-bound automatic input. Only the final, bounded authorization
//! crosses the caller's event loop. The host owns the actual PTY effect.
use super::*;
use crate::session::host::endpoint::api::{InlineInput, OutcomeState};

#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Refused(&'static str),
    Submitted,
    Uncertain,
}

pub(crate) enum Prepared {
    Guarded(Guarded),
    Legacy(Legacy),
}

pub(crate) struct Guarded {
    host: Arc<HostSession>,
    controller: Client,
    attempt: [u8; 16],
}

pub(crate) struct Legacy {
    host: Arc<HostSession>,
    input: InlineInput,
    prepared_at: Instant,
}

pub(super) const PREPARE_REFUSED: &str = "host_prepare_refused";
const HUMAN_ATTACHED: &str = "human_attached";
const LEGACY_AUTHORIZATION: Duration = Duration::from_millis(1500);

impl HostSession {
    pub(crate) fn inline_observer(self: Arc<Self>, attempt: [u8; 16]) -> Observer {
        Observer {
            host: self,
            attempt,
        }
    }

    pub(crate) fn prepare_inline(
        self: Arc<Self>,
        input: InlineInput,
    ) -> std::result::Result<Prepared, &'static str> {
        let refused = PREPARE_REFUSED;
        self.check_inline_owner()?;
        let mut controller =
            match Client::open_inline(&self.endpoint, Role::Control, self.identity.clone()) {
                Ok(controller) => controller,
                // open_inline verifies the exact host before reporting a missing
                // capability. A transport or admission refusal never selects legacy.
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    return self.prepare_legacy(input).map(Prepared::Legacy);
                }
                Err(_) => return Err(refused),
            };
        if !matches!(
            controller
                .acquire(self.owner.writer())
                .map_err(|_| refused)?,
            Response::Granted { .. }
        ) {
            return Err(refused);
        }
        let attempt = input.attempt;
        if !matches!(
            controller
                .request(&Request::PrepareInline { input })
                .map_err(|_| refused)?,
            Response::Ok
        ) {
            return Err(refused);
        }
        Ok(Prepared::Guarded(Guarded {
            host: self,
            controller,
            attempt,
        }))
    }

    fn check_inline_owner(&self) -> std::result::Result<(), &'static str> {
        let index = self.owner.index().map_err(|_| PREPARE_REFUSED)?;
        if crate::session::host::lifecycle::recovery::remote_input_disabled(
            self.entry(&index).map_err(|_| PREPARE_REFUSED)?,
        ) || index.fence().writer() != self.owner.writer()
        {
            return Err(PREPARE_REFUSED);
        }
        Ok(())
    }

    fn prepare_legacy(
        self: Arc<Self>,
        input: InlineInput,
    ) -> std::result::Result<Legacy, &'static str> {
        use crate::session::host::endpoint::api::{ACTIVITY, INLINE_ADMISSION};
        let unsupported = "host_inline_unsupported";
        let controller = Client::open_recovering(&self.endpoint, self.identity.clone())
            .map_err(|_| unsupported)?;
        // Retained input and activity predate guarded admission. A host that
        // advertises guarded admission stays on the guarded route.
        if !controller.offers(ACTIVITY) || controller.offers(INLINE_ADMISSION) {
            return Err(unsupported);
        }
        Ok(Legacy {
            host: self,
            input,
            prepared_at: Instant::now(),
        })
    }
}

impl Legacy {
    pub(crate) fn submit(self) -> Outcome {
        let Self {
            host,
            input,
            prepared_at,
        } = self;
        let result = host.act_after(
            InputAct::TypeText {
                text: input.text,
                settle_ms: input.settle_ms,
            },
            Some(input.attempt),
            || {
                host.check_inline_owner().map_err(Error::Protocol)?;
                let observation = SessionOperations::inspect(&*host)
                    .map_err(|_| Error::Protocol(PREPARE_REFUSED))?;
                if !matches!(observation.lifecycle, Lifecycle::Running) || observation.closing {
                    return Err(Error::Protocol(PREPARE_REFUSED));
                }
                // The old host cannot compare human generations at admission.
                // Leave any attached terminal to its user, even if it looks idle.
                if observation.attached {
                    return Err(Error::Protocol(HUMAN_ATTACHED));
                }
                if prepared_at.elapsed() >= LEGACY_AUTHORIZATION {
                    return Err(Error::Protocol(PREPARE_REFUSED));
                }
                Ok(())
            },
        );
        match result {
            Ok(completion) => completion_outcome(completion),
            Err(Error::Protocol(PREPARE_REFUSED)) => Outcome::Refused(PREPARE_REFUSED),
            Err(Error::Protocol(HUMAN_ATTACHED)) => Outcome::Refused(HUMAN_ATTACHED),
            // Ordinary hosted input might have reserved or written the act.
            // Its ledger handles it; do not arrange a second submission.
            _ => Outcome::Uncertain,
        }
    }
}

impl Guarded {
    pub(crate) fn observer(&self) -> Observer {
        self.host.clone().inline_observer(self.attempt)
    }

    pub(crate) fn commit(mut self) -> std::result::Result<(), Outcome> {
        let _pass = self
            .host
            .gate
            .enter()
            .map_err(|_| Outcome::Refused("daemon_draining"))?;
        match self.controller.commit_inline() {
            Ok(Response::Admitted) | Err(_) => Ok(()),
            Ok(Response::InlineRefused) => Err(Outcome::Refused("host_refused")),
            _ => Err(Outcome::Uncertain),
        }
    }
}

pub(crate) struct Observer {
    host: Arc<HostSession>,
    attempt: [u8; 16],
}

impl Observer {
    pub(crate) fn wait(self) -> Outcome {
        let mut viewer = match Client::open_inline(
            &self.host.endpoint,
            Role::View,
            self.host.identity.clone(),
        ) {
            Ok(viewer) => viewer,
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                // The legacy attempt is recorded by the existing owner ledger.
                // A recovery read never resumes a pending act or sends input.
                let Ok(index) = self.host.owner.index() else {
                    return Outcome::Uncertain;
                };
                return self
                    .host
                    .entry(&index)
                    .ok()
                    .and_then(|entry| legacy_inline_result(entry, self.attempt))
                    .map_or(Outcome::Uncertain, |result| {
                        completion_outcome(result.clone())
                    });
            }
            Err(_) => return Outcome::Uncertain,
        };
        let until = Instant::now() + Duration::from_secs(35);
        while Instant::now() < until {
            match viewer.request(&Request::RecoverInline {
                attempt: self.attempt,
            }) {
                Ok(Response::Outcome {
                    state: OutcomeState::Pending,
                    ..
                }) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(Response::Outcome {
                    state: OutcomeState::Complete,
                    completion: Some(completion),
                }) => {
                    return completion_outcome(completion);
                }
                _ => break,
            }
        }
        Outcome::Uncertain
    }
}

fn completion_outcome(completion: Completion) -> Outcome {
    match completion {
        Completion {
            delivery: HostDelivery::Written,
            reply: Reply::Submission(Submission::Submitted),
        } => Outcome::Submitted,
        Completion {
            delivery: HostDelivery::Rejected,
            ..
        } => Outcome::Refused("host_rejected_input"),
        _ => Outcome::Uncertain,
    }
}

pub(crate) fn token_bytes(token: &str) -> Option<[u8; 16]> {
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut attempt = [0; 16];
    for (index, byte) in attempt.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&token[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(attempt)
}

pub(crate) fn input(token: &str, text: String, human_idle_ms: u64) -> Option<InlineInput> {
    let attempt = token_bytes(token)?;
    if attempt == [0; 16]
        || text.is_empty()
        || text.len() > 2 * 1024 + 224
        || text.chars().any(|c| c.is_control() && c != '\n')
        || human_idle_ms > 60_000
    {
        return None;
    }
    Some(InlineInput {
        attempt,
        text,
        settle_ms: remuda_core::DEFAULT_INPUT_SETTLE.as_millis() as u64,
        human_idle_ms,
    })
}
