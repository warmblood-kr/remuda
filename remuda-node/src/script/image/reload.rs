//! Admission and retirement of the Lua image during a guarded daemon handover.
use super::{eval, Image, Job, JobKind, LuaExecutionBudget, REAP_PROCESSES};
use crate::script;
use mlua::Lua;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

impl Image {
    pub(crate) fn hold_for_reload(&self) -> Result<ReloadHold, Vec<String>> {
        let mut admission = self
            .reload_admission
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *admission {
            return Err(vec![RELOAD_ADMISSION_CLOSED.into()]);
        }
        let (resume, decision) = channel();
        let (result, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::HoldForReload { decision, result },
                reply: None,
            })
            .map_err(|_| vec!["mods: the Lua image is not running".into()])?;
        // A request that passes admission has enqueued its job before this
        // marker. Later requests cannot enter the retiring image.
        *admission = true;
        drop(admission);
        let hold = ReloadHold {
            resume: Some(resume),
            admission: Arc::clone(&self.reload_admission),
        };
        answer
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| {
                vec!["mods: the Lua image did not answer the guarded check within 2 s".into()]
            })??;
        Ok(hold)
    }

    pub(super) fn admit_request(&self) -> Result<std::sync::MutexGuard<'_, bool>, String> {
        let admission = self
            .reload_admission
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *admission {
            return Err(RELOAD_ADMISSION_CLOSED.into());
        }
        Ok(admission)
    }
}

pub(super) const RELOAD_ADMISSION_CLOSED: &str =
    "daemon reload in progress; Lua request was not admitted";

pub(crate) struct ReloadHold {
    resume: Option<Sender<Sender<()>>>,
    admission: Arc<Mutex<bool>>,
}

impl ReloadHold {
    /// Ownership already moved. Finish the old image without running its queued work.
    pub(crate) fn retire(mut self) {
        let (done, result) = channel();
        let Some(resume) = self.resume.take() else {
            return;
        };
        if resume.send(done).is_ok() {
            let _ = result.recv_timeout(std::time::Duration::from_secs(6));
        }
    }
}

impl Drop for ReloadHold {
    fn drop(&mut self) {
        if self.resume.take().is_some() {
            *self.admission.lock().unwrap_or_else(|p| p.into_inner()) = false;
        }
    }
}

pub(super) fn hold_for_reload(
    lua: &Lua,
    budget: &LuaExecutionBudget,
    image: &Image,
    ready: &Result<(), String>,
    decision: Receiver<Sender<()>>,
    result: Sender<Result<(), Vec<String>>>,
) -> bool {
    let config_problem = match &*image.user_config.lock().unwrap_or_else(|p| p.into_inner()) {
        Some(Ok(())) => None,
        Some(Err(error)) => Some(format!("mods: daemon configuration failed: {error}")),
        None => Some("mods: daemon configuration is still loading".into()),
    };
    if let Some(problem) = config_problem {
        let _ = result.send(Err(vec![problem]));
        return false;
    }
    let blockers = ready.as_ref().map_err(Clone::clone).and_then(|()| {
        budget.run(lua, || {
            eval(
                lua,
                "return remuda._daemon_reload_check(true)",
                Some("@remuda/reload-guard"),
            )
        })
    });
    let mut blockers: Vec<String> = match blockers {
        Ok(lines) => lines.lines().map(str::to_owned).collect(),
        Err(error) => vec![format!("mods: the guarded check failed: {error}")],
    };
    if image.pending.has_pending() {
        blockers.push("mods: an extension command has a pending reply".into());
    }
    if image.http_callbacks.load(Ordering::Acquire) != 0 {
        blockers.push("mods: an HTTP callback is pending".into());
    }
    if !blockers.is_empty() {
        let _ = result.send(Err(blockers));
        return false;
    }
    if result.send(Ok(())).is_err() {
        return false;
    }
    // This is the same worker turn as readiness. Timers, schedules,
    // completions and session hooks stay in the old queue until a rollback.
    let Ok(done) = decision.recv() else {
        return false;
    };
    image.pending.reloaded();
    let _ = budget.run(lua, || {
        eval(
            lua,
            "__remuda_pending_tick()",
            Some("@remuda/pending-shutdown"),
        )
    });
    let _ = budget.run(lua, || {
        eval(lua, REAP_PROCESSES, Some("@remuda/shutdown-reap"))
    });
    let _ = budget.run(lua, || {
        script::stop_modules(lua).map_err(|error| error.to_string())
    });
    let _ = done.send(());
    true
}
