//! Owner-script bridge for a two-phase automatic PTY input attempt.
use crate::session::service::SessionService;
use mlua::{Lua, Table};
use std::sync::Arc;

pub(super) fn install(
    lua: &Lua,
    table: &Table,
    sessions: &Arc<SessionService>,
) -> mlua::Result<()> {
    #[cfg(unix)]
    return hosted::install(lua, table, sessions.hosts().clone());
    #[cfg(not(unix))]
    {
        let _ = (lua, table, sessions);
        Ok(())
    }
}

#[cfg(unix)]
mod hosted {
    use super::*;
    use crate::script::work::Capacity;
    use crate::session::host::inline::{input, token_bytes};
    use crate::session::host::{
        hosted::Hosting,
        inline::{Guarded, Outcome, Prepared},
    };
    use mlua::{UserData, UserDataMethods};
    use std::mem;
    use std::sync::mpsc::{self, Receiver, TryRecvError};

    static PREPARATION: Capacity = Capacity::new(4);
    static OBSERVATION: Capacity = Capacity::new(4);

    struct Ticket(Phase);

    type Preparation = std::result::Result<Prepared, &'static str>;

    enum Phase {
        Preparing(Receiver<Preparation>),
        Ready(Box<Prepared>),
        Awaiting(Receiver<Outcome>),
        Done(Outcome),
    }

    type Status = (&'static str, Option<&'static str>);

    impl Ticket {
        fn update(&mut self) {
            match &self.0 {
                Phase::Preparing(receive) => match receive.try_recv() {
                    Ok(Ok(prepared)) => self.0 = Phase::Ready(Box::new(prepared)),
                    Ok(Err(reason)) => self.0 = Phase::Done(Outcome::Refused(reason)),
                    Err(TryRecvError::Disconnected) => {
                        self.0 = Phase::Done(Outcome::Refused("host_prepare_refused"));
                    }
                    Err(TryRecvError::Empty) => (),
                },
                Phase::Awaiting(receive) => match receive.try_recv() {
                    Ok(outcome) => self.0 = Phase::Done(outcome),
                    Err(TryRecvError::Disconnected) => self.0 = Phase::Done(Outcome::Uncertain),
                    Err(TryRecvError::Empty) => (),
                },
                _ => (),
            }
        }

        fn status(&self) -> Status {
            match self.0 {
                Phase::Preparing(_) => ("preparing", None),
                Phase::Ready(_) => ("ready", None),
                Phase::Awaiting(_) => ("awaiting", None),
                Phase::Done(Outcome::Submitted) => ("submitted", None),
                Phase::Done(Outcome::Refused(reason)) => ("definitely_not_written", Some(reason)),
                Phase::Done(Outcome::Uncertain) => ("uncertain", Some("pty_unconfirmed")),
            }
        }

        fn commit(&mut self) -> Status {
            if !matches!(self.0, Phase::Ready(_)) {
                return self.status();
            }
            let Phase::Ready(prepared) = mem::replace(&mut self.0, Phase::Done(Outcome::Uncertain))
            else {
                unreachable!("ready phase checked above");
            };
            self.0 = commit(*prepared);
            self.status()
        }

        fn cancel(&mut self) -> Status {
            self.0 = Phase::Done(match self.0 {
                Phase::Preparing(_) | Phase::Ready(_) => Outcome::Refused("cancelled"),
                Phase::Awaiting(_) => Outcome::Uncertain,
                Phase::Done(outcome) => outcome,
            });
            self.status()
        }
    }

    fn commit(prepared: Prepared) -> Phase {
        match prepared {
            Prepared::Guarded(guarded) => commit_guarded(guarded),
            Prepared::Legacy(legacy) => {
                match OBSERVATION.run("inline-input-legacy", move || legacy.submit()) {
                    Ok(result) => Phase::Awaiting(result),
                    Err(_) => Phase::Done(Outcome::Refused("input_observer_busy")),
                }
            }
        }
    }

    fn commit_guarded(prepared: Guarded) -> Phase {
        let observer = prepared.observer();
        let (start, signal) = mpsc::channel();
        let Ok(result) = OBSERVATION.run("inline-input-observer", move || {
            if signal.recv().is_ok() {
                observer.wait()
            } else {
                Outcome::Uncertain
            }
        }) else {
            return Phase::Done(Outcome::Refused("input_observer_busy"));
        };
        match prepared.commit() {
            Ok(()) => {
                let _ = start.send(());
                Phase::Awaiting(result)
            }
            Err(outcome) => Phase::Done(outcome),
        }
    }

    impl UserData for Ticket {
        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_method_mut("poll", |_, ticket, ()| {
                ticket.update();
                Ok(ticket.status())
            });
            methods.add_method_mut("commit", |_, ticket, ()| Ok(ticket.commit()));
            methods.add_method_mut("cancel", |_, ticket, ()| Ok(ticket.cancel()));
        }
    }

    pub(super) fn install(lua: &Lua, table: &Table, hosting: Arc<Hosting>) -> mlua::Result<()> {
        let prepare_hosting = hosting.clone();
        table.set(
            "_inline_input_prepare",
            lua.create_function(
                move |_,
                      (name, instance, attempt, text, idle_ms): (
                    String,
                    String,
                    String,
                    String,
                    u64,
                )| {
                    let input = input(&attempt, text, idle_ms)
                        .ok_or_else(|| mlua::Error::runtime("invalid automatic input"))?;
                    let hosting = prepare_hosting.clone();
                    let receive = PREPARATION
                        .run("inline-input-prepare", move || {
                            hosting
                                .inline_host(&name, &instance)
                                .ok_or("host_prepare_refused")?
                                .prepare_inline(input)
                        })
                        .map_err(mlua::Error::runtime)?;
                    Ok(Ticket(Phase::Preparing(receive)))
                },
            )?,
        )?;
        table.set(
            "_inline_input_recover",
            lua.create_function(
                move |_, (name, instance, token): (String, String, String)| {
                    let attempt = token_bytes(&token)
                        .ok_or_else(|| mlua::Error::runtime("invalid inline attempt token"))?;
                    let hosting = hosting.clone();
                    let receive = OBSERVATION
                        .run("inline-input-recover", move || {
                            match hosting.inline_host(&name, &instance) {
                                Some(host) => host.inline_observer(attempt).wait(),
                                None => Outcome::Uncertain,
                            }
                        })
                        .map_err(mlua::Error::runtime)?;
                    Ok(Ticket(Phase::Awaiting(receive)))
                },
            )?,
        )
    }
}
