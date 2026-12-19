//! Managed agent recovery bindings for the owning operator's Lua job.

use super::image::{CallerContext, Image};
use crate::session::service::SessionService;
use mlua::{Lua, Table};
use std::{cell::RefCell, rc::Rc, sync::Arc};

pub(super) fn install(
    lua: &Lua,
    table: &Table,
    sessions: Arc<SessionService>,
    image: Image,
    caller: Rc<RefCell<CallerContext>>,
) -> mlua::Result<()> {
    let snapshot = Arc::clone(&sessions);
    table.set(
        "_agent_recovery_snapshot",
        lua.create_function(move |lua, ()| {
            use remuda_core::workspace::agent_recovery::Phase;
            let slots = snapshot
                .agent_recovery_snapshot()
                .map_err(mlua::Error::external)?;
            let entries = lua.create_table_with_capacity(slots.len(), 0)?;
            for (index, slot) in slots.into_iter().enumerate() {
                let row = lua.create_table()?;
                let phase = match slot.phase {
                    Phase::Stopping => "stopping",
                    Phase::Stopped => "stopped",
                    Phase::Starting => "starting",
                };
                row.set("name", slot.name)?;
                row.set("id", slot.id)?;
                row.set("instance_id", slot.instance_id)?;
                row.set("phase", phase)?;
                row.set("replacement", slot.replacement)?;
                entries.set(index + 1, row)?;
            }
            Ok(entries)
        })?,
    )?;
    #[cfg(unix)]
    operator::install(lua, table, sessions, image, caller)?;
    #[cfg(not(unix))]
    let _ = (image, caller);
    Ok(())
}

#[cfg(unix)]
mod operator {
    use super::*;
    use crate::script::image::CallerKind;
    use crate::session::service::RecoveryTarget;
    use remuda_core::workspace::agent_recovery::Target;

    #[derive(Clone)]
    struct Job {
        sessions: Arc<SessionService>,
        image: Image,
        caller: Rc<RefCell<CallerContext>>,
    }

    impl Job {
        fn authorize(&self) -> mlua::Result<()> {
            if matches!(self.caller.borrow().kind, CallerKind::Outside) {
                Ok(())
            } else {
                Err(mlua::Error::runtime(
                    "agent recovery requires the local operator",
                ))
            }
        }

        fn stop(
            &self,
            name: &str,
            id: &str,
            instance: &str,
            provider: &str,
            conversation: &str,
        ) -> mlua::Result<bool> {
            self.authorize()?;
            self.sessions
                .stop_agent(name, id, instance, provider, conversation, |exit| {
                    self.image.publish_session_exit(exit)
                })
                .map_err(mlua::Error::external)
        }

        fn start(
            &self,
            lua: &Lua,
            target: Table,
            argv: Vec<String>,
            cwd: String,
            env: Table,
        ) -> mlua::Result<(String, String, mlua::Function)> {
            self.authorize()?;
            let target = read_target(&target)?;
            let started = self
                .sessions
                .start_agent_replacement(
                    reference(&target),
                    argv,
                    &cwd,
                    crate::script::lua_env_to_wire(env)?,
                )
                .map_err(mlua::Error::runtime)?;
            if let Some(handle) = self.sessions.registry().hosted(&started.name) {
                if handle.identity() == &started {
                    crate::daemon::watch_hosted_output(&self.image, &handle);
                }
            }
            let sessions = Arc::clone(&self.sessions);
            let replacement = Target {
                name: started.name.clone(),
                id: started.id,
                instance_id: started.instance.clone(),
            };
            // The chooser observes provider readiness from a later job.
            let complete = lua.create_function(move |_, verified: String| {
                sessions
                    .finish_agent_replacement(reference(&replacement), &verified)
                    .map_err(mlua::Error::external)
            })?;
            Ok((started.name, started.instance, complete))
        }
    }

    fn read_target(table: &Table) -> mlua::Result<Target> {
        Ok(Target {
            name: table.get("name")?,
            id: table.get("id")?,
            instance_id: table.get("instance_id")?,
        })
    }

    fn reference(target: &Target) -> RecoveryTarget<'_> {
        RecoveryTarget {
            name: &target.name,
            id: &target.id,
            instance: &target.instance_id,
        }
    }

    fn optional_pair(value: Option<(String, String)>) -> (Option<String>, Option<String>) {
        value.map_or((None, None), |(first, second)| (Some(first), Some(second)))
    }

    pub(super) fn install(
        lua: &Lua,
        table: &Table,
        sessions: Arc<SessionService>,
        image: Image,
        caller: Rc<RefCell<CallerContext>>,
    ) -> mlua::Result<()> {
        let job = Job {
            sessions,
            image,
            caller,
        };
        let stop = job.clone();
        table.set(
            "_agent_recovery_stop",
            lua.create_function(
                move |_,
                      (name, id, instance, provider, conversation): (
                    String,
                    String,
                    String,
                    String,
                    String,
                )| stop.stop(&name, &id, &instance, &provider, &conversation),
            )?,
        )?;
        let start = job.clone();
        table.set(
            "_agent_recovery_start",
            lua.create_function(
                move |lua, (target, argv, cwd, env): (Table, Vec<String>, String, Table)| {
                    start.start(lua, target, argv, cwd, env)
                },
            )?,
        )?;
        let locator = job.clone();
        table.set(
            "_agent_recovery_owned_binding",
            lua.create_function(move |_, (target, provider): (Table, String)| {
                locator.authorize()?;
                locator
                    .sessions
                    .owned_agent_binding(reference(&read_target(&target)?), &provider)
                    .map(optional_pair)
                    .map_err(mlua::Error::external)
            })?,
        )?;
        table.set(
            "_agent_recovery_saved",
            lua.create_function(move |_, target: Table| {
                job.authorize()?;
                job.sessions
                    .saved_agent_conversation(reference(&read_target(&target)?))
                    .map(optional_pair)
                    .map_err(mlua::Error::external)
            })?,
        )
    }
}
