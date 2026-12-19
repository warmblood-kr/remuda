//! What `remuda upgrade` does with the running daemon once the new build is
//! installed (#713): reload it into that build, so its host-backed sessions
//! keep running. A daemon that cannot reload keeps serving, unchanged.
use remuda_core::protocol::{Request, Response};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq, Eq)]
pub enum AfterUpgrade {
    /// Nothing listens; the next command starts the installed build.
    NoDaemon,
    /// The daemon already runs the installed build.
    Current(String),
    /// The daemon now runs the installed build: the reload's report and the
    /// post-check's lines.
    Reloaded(String),
    /// The reload went through, but the new daemon failed the post-check (an
    /// `init.lua` it cannot load, a moved session missing): the lines say what.
    Unhealthy(String),
    /// The daemon kept the old build, and its sessions keep running: why.
    Kept(String),
    /// The reload failed and was rolled back, or the daemon did not answer.
    /// Every other refusal is `Kept`: it changed nothing.
    Failed(String),
}

/// The caller explicitly chooses whether the old daemon must enforce
/// the guarded admission boundary. Never downgrade a guarded request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Manual,
    WhenIdle,
}

impl Admission {
    pub(crate) fn request(self, binary: String, check: bool) -> Request {
        match self {
            Self::Manual => Request::Reload { binary, check },
            Self::WhenIdle => Request::ReloadQuiescent { binary, check },
        }
    }
}

/// Reload the daemon at `socket` into `installed`, unless it already runs it.
pub fn after_upgrade(socket: &Path, installed: &Path) -> AfterUpgrade {
    after_upgrade_with_admission(socket, installed, Admission::Manual)
}

pub(crate) fn after_upgrade_with_admission(
    socket: &Path,
    installed: &Path,
    admission: Admission,
) -> AfterUpgrade {
    if crate::connection::ipc::connect(socket).is_err() {
        return AfterUpgrade::NoDaemon;
    }
    let running = match crate::connection::local::request(socket, &Request::Version) {
        Ok(Response::Value(build)) => Some(build),
        _ => None,
    };
    if let (Some(running), Some(build)) = (running, build_of(installed)) {
        if running == build {
            return AfterUpgrade::Current(running);
        }
    }
    let request = admission.request(installed.to_string_lossy().into_owned(), false);
    let before = super::post_check::ReloadBaseline::capture(socket);
    match crate::connection::local::request(socket, &request) {
        Ok(Response::Value(report)) if report.starts_with("reloaded:") => {
            let checked = super::post_check::post_check(
                socket,
                &report,
                &before,
                super::post_check::CONFIG_DEADLINE,
            );
            let text = format!("{report}\n{}", checked.lines.join("\n"));
            if checked.ok && admission == Admission::WhenIdle {
                if let Err(error) = before.reconcile(socket) {
                    return AfterUpgrade::Unhealthy(format!(
                        "{text}\nGuarded activation unverified: {error}"
                    ));
                }
            }
            if checked.ok {
                AfterUpgrade::Reloaded(text)
            } else {
                AfterUpgrade::Unhealthy(text)
            }
        }
        // A check found blockers; nothing changed.
        Ok(Response::Value(report)) => AfterUpgrade::Kept(report),
        Ok(Response::Error(reason)) if reason.contains("unknown variant `Reload`") => {
            AfterUpgrade::Kept(
                "the running daemon predates `remuda reload`, so it cannot hand its \
                 sessions over"
                    .into(),
            )
        }
        Ok(Response::Error(reason)) if reason.contains("unknown variant `ReloadQuiescent`") => {
            AfterUpgrade::Kept("the running daemon does not support guarded activation".into())
        }
        // A build older than reload does not know the candidate verb.
        Ok(Response::Error(reason)) if reason.contains("candidate exited before its hello") => {
            AfterUpgrade::Kept(format!(
                "the installed build did not start as a reload candidate, as a build \
                 older than `remuda reload` cannot: {reason}"
            ))
        }
        // Only a rollback got as far as changing anything; every other
        // refusal (an older daemon, a handoff mismatch) left it as it was.
        Ok(Response::Error(reason)) if reason.contains("rolled back") => {
            AfterUpgrade::Failed(reason)
        }
        Ok(Response::Error(reason)) => AfterUpgrade::Kept(reason),
        Ok(other) => AfterUpgrade::Failed(format!("unexpected reply {other:?}")),
        Err(error) => AfterUpgrade::Failed(error.to_string()),
    }
}

/// The installed daemon beside this CLI, or the previous combined executable.
pub fn installed_binary() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let text = exe.to_string_lossy();
    let path = match text.strip_suffix(" (deleted)") {
        Some(path) => PathBuf::from(path),
        None => exe,
    };
    crate::daemon::executable::companion_or_legacy(path)?.canonicalize()
}

/// The build `binary --version` names, or `None` if it does not say.
fn build_of(binary: &Path) -> Option<String> {
    let output = Command::new(binary)
        .arg("--version")
        .env("REMUDA_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let build = text.lines().next()?.strip_prefix("remuda ")?;
    Some(build.trim().to_string())
}
