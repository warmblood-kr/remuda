//! After `remuda reload` reports `reloaded:`, the CLI checks the new daemon
//! (#713): it runs the target build, every host the reload moved is listed
//! and alive, and its `init.lua` loaded. The old daemon is gone by then, so
//! a failed check cannot roll back; it says what is wrong.
use remuda_core::protocol::{Request, Response};
use remuda_core::session::registry::SessionSummary;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long `init.lua` may take to load in the new daemon.
pub const CONFIG_DEADLINE: Duration = Duration::from_secs(10);

/// Lines for the CLI, and whether every check passed.
#[derive(Debug, PartialEq, Eq)]
pub struct PostCheck {
    pub lines: Vec<String>,
    pub ok: bool,
}

/// Observation taken before the handoff can replace the running process.
#[derive(Deserialize, Serialize)]
pub struct ReloadBaseline {
    config_error: Option<String>,
    butler: Option<String>,
    sessions: Option<SessionBaseline>,
}

impl ReloadBaseline {
    pub fn capture(socket: &Path) -> Self {
        let config_error = match config_status(socket, Duration::ZERO) {
            Config::Failed(error) => Some(error),
            _ => None,
        };
        let sessions = match crate::connection::local::request(socket, &Request::List) {
            Ok(Response::Sessions(sessions)) => Some(SessionBaseline::from_sessions(&sessions)),
            _ => None,
        };
        Self {
            config_error,
            sessions,
            butler: crate::script::running_butler_release(socket),
        }
    }

    /// Reconcile a local activation whose reload acknowledgement was lost.
    /// The report is gone, so all previously reachable sessions must agree.
    #[cfg(unix)]
    pub(crate) fn reconcile(&self, socket: &Path) -> Result<(), String> {
        self.reconcile_with_butler(socket, self.butler.as_deref())
    }

    #[cfg(unix)]
    pub(crate) fn reconcile_with_butler(
        &self,
        socket: &Path,
        expected_butler: Option<&str>,
    ) -> Result<(), String> {
        let before = self
            .sessions
            .as_ref()
            .ok_or("original sessions were unverified")?;
        let sessions = match crate::connection::local::request(socket, &Request::List) {
            Ok(Response::Sessions(sessions)) => sessions,
            _ => return Err("current sessions are unverified".into()),
        };
        let after = SessionBaseline::from_sessions(&sessions);
        if !before
            .0
            .iter()
            .all(|(name, identity)| after.0.get(name) == Some(identity))
        {
            return Err("a previously reachable session is missing or has been replaced".into());
        }
        if !matches!(config_status(socket, CONFIG_DEADLINE), Config::Loaded) {
            return Err("the current daemon has not confirmed its startup configuration".into());
        }
        let expected = expected_butler.ok_or("original Butler release was unverified")?;
        if crate::script::running_butler_release(socket).as_deref() != Some(expected) {
            return Err(
                "the current Butler release disagrees with the pre-activation observation".into(),
            );
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
enum SessionIdentity {
    Instance(String),
    Registry(String),
}

impl SessionIdentity {
    fn observe(session: &SessionSummary) -> Option<Self> {
        if let Some(id) = session.instance_id.as_ref().filter(|id| !id.is_empty()) {
            return Some(Self::Instance(id.clone()));
        }
        if session.id.is_empty() {
            return None;
        }
        Some(Self::Registry(session.id.clone()))
    }

    fn matches(&self, session: &SessionSummary) -> bool {
        match self {
            Self::Instance(id) => session.instance_id.as_ref() == Some(id),
            Self::Registry(id) => &session.id == id,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct SessionBaseline(BTreeMap<String, SessionIdentity>);

impl SessionBaseline {
    fn from_sessions(sessions: &[SessionSummary]) -> Self {
        Self(
            sessions
                .iter()
                .filter(|session| reachable(session))
                .filter_map(|session| {
                    SessionIdentity::observe(session)
                        .map(|identity| (session.name.clone(), identity))
                })
                .collect(),
        )
    }

    fn replaced<'a>(&self, moved: &[&'a str], after: &[SessionSummary]) -> Vec<&'a str> {
        let after: BTreeMap<_, _> = after
            .iter()
            .filter(|session| reachable(session))
            .map(|session| (session.name.as_str(), session))
            .collect();
        moved
            .iter()
            .copied()
            .filter(|name| {
                self.0
                    .get(*name)
                    .zip(after.get(*name))
                    .is_some_and(|(before, after)| !before.matches(after))
            })
            .collect()
    }
}

fn reachable(session: &SessionSummary) -> bool {
    session.alive && !session.unavailable
}

/// Check the new daemon and the hosts named by its handoff report.
pub fn post_check(
    socket: &Path,
    report: &str,
    before: &ReloadBaseline,
    config_deadline: Duration,
) -> PostCheck {
    let mut lines = Vec::new();
    let mut ok = true;
    let target = report
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("reloaded: "))
        .and_then(|line| line.strip_suffix(" now serves this socket"));
    match crate::connection::local::request(socket, &Request::Version) {
        Ok(Response::Value(build)) if Some(build.as_str()) == target || target.is_none() => {
            lines.push(format!("daemon now {build}"));
        }
        Ok(Response::Value(build)) => {
            ok = false;
            lines.push(format!(
                "daemon now {build}, not {}: another daemon answers",
                target.unwrap_or("?")
            ));
        }
        other => {
            return PostCheck {
                lines: vec![format!(
                    "after the reload the daemon did not answer: {other:?}"
                )],
                ok: false,
            }
        }
    }
    ok &= check_sessions(socket, report, before.sessions.as_ref(), &mut lines);
    match config_status(socket, config_deadline) {
        Config::Loaded => lines.push("init.lua: loaded".into()),
        Config::Failed(error) if before.config_error.as_deref() == Some(error.as_str()) => {
            lines.push(format!(
                "init.lua failed, as it did before the reload: {error}"
            ));
        }
        Config::Failed(error) => {
            ok = false;
            lines.push(format!("init.lua failed in the new daemon: {error}"));
        }
        Config::Loading => {
            lines.push(format!(
                "init.lua: still loading after {} s",
                config_deadline.as_secs()
            ));
        }
        Config::Unknown(why) => lines.push(format!("init.lua: status unknown ({why})")),
    }
    if let Some(before) = before
        .butler
        .as_deref()
        .filter(|release| !release.is_empty())
    {
        match crate::script::running_butler_release(socket) {
            Some(current) if !current.is_empty() => {
                if current == before {
                    lines.push(format!("Butler: running {current}"));
                } else {
                    lines.push(format!("Butler: running {current}, previously {before}"));
                }
            }
            current => {
                ok = false;
                let state = if current.is_some() {
                    "inactive"
                } else {
                    "unverified"
                };
                lines.push(format!(
                    "Butler was running {before} before reload and is now {state}"
                ));
            }
        }
    }
    PostCheck { lines, ok }
}

fn check_sessions(
    socket: &Path,
    report: &str,
    before: Option<&SessionBaseline>,
    lines: &mut Vec<String>,
) -> bool {
    // `host NAME: now BUILD; candidate sees BUILD`, or `now unreachable`
    // for a host that was already gone before the reload.
    let moved: Vec<(&str, bool)> = report
        .lines()
        .filter_map(|line| line.strip_prefix("host "))
        .filter_map(|line| line.split_once(": "))
        .map(|(name, rest)| (name, rest.starts_with("now unreachable")))
        .collect();
    match crate::connection::local::request(socket, &Request::List) {
        Ok(Response::Sessions(sessions)) => {
            let is_reachable = |name: &str| sessions.iter().any(|s| s.name == name && reachable(s));
            let (gone_before, missing): (Vec<&str>, Vec<&str>) =
                moved.iter().filter(|(name, _)| !is_reachable(name)).fold(
                    (Vec::new(), Vec::new()),
                    |(mut before, mut missing), &(name, unreachable)| {
                        if unreachable {
                            before.push(name);
                        } else {
                            missing.push(name);
                        }
                        (before, missing)
                    },
                );
            let moved_names: Vec<_> = moved
                .iter()
                .filter_map(|(name, unreachable)| (!unreachable).then_some(*name))
                .collect();
            let replaced = before.map_or_else(Vec::new, |baseline| {
                baseline.replaced(&moved_names, &sessions)
            });
            if !replaced.is_empty() {
                lines.push(format!(
                    "sessions replaced during reload: {}",
                    replaced.join(", ")
                ));
            }
            if !missing.is_empty() {
                lines.push(format!("sessions missing or dead: {}", missing.join(", ")));
            } else if replaced.is_empty() {
                if gone_before.is_empty() {
                    lines.push(format!("sessions: all {} host-backed listed", moved.len()));
                } else {
                    lines.push(format!(
                        "sessions: {} of {} host-backed reachable; unreachable before the reload too: {}",
                        moved.len() - gone_before.len(),
                        moved.len(),
                        gone_before.join(", ")
                    ));
                }
            }
            missing.is_empty() && replaced.is_empty()
        }
        other => {
            lines.push(format!("sessions: the daemon answered {other:?}"));
            false
        }
    }
}

enum Config {
    Loaded,
    Failed(String),
    Loading,
    Unknown(String),
}

/// Poll the daemon's own record of its `init.lua` load.
fn config_status(socket: &Path, deadline: Duration) -> Config {
    // `keymap_snapshot` carries the daemon's own record of the load.
    const ASK: &str = "local s = remuda.keymap_snapshot() \
                       return (s.ready and 'done' or 'loading') .. '\\t' .. (s.diagnostic or '')";
    let until = Instant::now() + deadline;
    loop {
        let answer = crate::connection::local::request(
            socket,
            &Request::Eval {
                code: ASK.into(),
                name: Some("@remuda/reload-post-check".into()),
            },
        );
        match answer {
            Ok(Response::Value(text)) => match text.split_once('\t') {
                Some(("done", "")) => return Config::Loaded,
                Some(("done", error)) => return Config::Failed(error.into()),
                Some(("loading", _)) if Instant::now() < until => {}
                Some(("loading", _)) => return Config::Loading,
                _ => return Config::Unknown(text),
            },
            other => return Config::Unknown(format!("{other:?}")),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, id: &str, instance_id: Option<&str>, alive: bool) -> SessionSummary {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "id": id,
            "instance_id": instance_id,
            "alive": alive,
            "idle": { "secs": 0, "nanos": 0 },
            "size": { "cols": 80, "rows": 24 },
            "attached": false,
        }))
        .unwrap()
    }

    #[test]
    fn a_replacement_with_the_same_name_is_not_a_continued_session() {
        let before = SessionBaseline::from_sessions(&[
            entry("worker", "daemon-1", Some("original"), true),
            entry("legacy", "daemon-2", None, true),
        ]);
        let after = [
            entry("worker", "daemon-1", Some("replacement"), true),
            entry("legacy", "daemon-3", None, true),
        ];
        assert_eq!(
            before.replaced(&["worker", "legacy"], &after),
            vec!["worker", "legacy"]
        );
    }

    #[test]
    fn a_preserved_instance_and_legacy_id_pass_the_check() {
        let before = SessionBaseline::from_sessions(&[
            entry("worker", "daemon-1", Some("original"), true),
            entry("legacy", "daemon-2", None, true),
            entry("already-dead", "daemon-3", Some("old"), false),
        ]);
        let after = [
            entry("worker", "daemon-4", Some("original"), true),
            entry("legacy", "daemon-2", Some("new-field-on-upgrade"), true),
            entry("already-dead", "daemon-5", Some("new"), true),
        ];
        assert!(before
            .replaced(&["worker", "legacy", "already-dead"], &after)
            .is_empty());
    }
}
