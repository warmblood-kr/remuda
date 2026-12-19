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

pub(crate) struct Prepared {
    host: Arc<HostSession>,
    controller: Client,
    attempt: [u8; 16],
}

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
        let refused = "host_prepare_refused";
        let index = self.owner.index().map_err(|_| refused)?;
        if crate::session::host::lifecycle::recovery::remote_input_disabled(
            self.entry(&index).map_err(|_| refused)?,
        ) || index.fence().writer() != self.owner.writer()
        {
            return Err(refused);
        }
        let mut controller =
            Client::open_inline(&self.endpoint, Role::Control, self.identity.clone()).map_err(
                |error| match error.kind() {
                    io::ErrorKind::Unsupported => "host_inline_unsupported",
                    _ => refused,
                },
            )?;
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
        Ok(Prepared {
            host: self,
            controller,
            attempt,
        })
    }
}

impl Prepared {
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
        let Ok(mut viewer) =
            Client::open_inline(&self.host.endpoint, Role::View, self.host.identity.clone())
        else {
            return Outcome::Uncertain;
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
                    return match completion {
                        Completion {
                            delivery: HostDelivery::Written,
                            reply: Reply::Submission(Submission::Submitted),
                        } => Outcome::Submitted,
                        Completion {
                            delivery: HostDelivery::Rejected,
                            ..
                        } => Outcome::Refused("host_rejected_input"),
                        _ => Outcome::Uncertain,
                    };
                }
                _ => break,
            }
        }
        Outcome::Uncertain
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
    if text.is_empty() || text.len() > 2 * 1024 + 224 || human_idle_ms > 60_000 {
        return None;
    }
    Some(InlineInput {
        attempt: token_bytes(token)?,
        text,
        settle_ms: remuda_core::DEFAULT_INPUT_SETTLE.as_millis() as u64,
        human_idle_ms,
    })
}
