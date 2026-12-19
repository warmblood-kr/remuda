//! One ordered, persisted rollout from an operator-selected coordinator.
use super::{
    peer_request, request, PreparedUpdateOp, PreparedUpdateProgress, PreparedUpdateTarget, Store,
};
use crate::cluster::queries::{resolve, ResolvedCall};
use crate::fs_lock::{self, Outcome};
use remuda_core::protocol::{Request, Response};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

#[derive(Deserialize, Serialize)]
pub struct Rollout {
    paused: bool,
    #[serde(default)]
    follow_releases: bool,
    targets: Vec<Target>,
    next: usize,
    message: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Target {
    peer: String,
    job: String,
    candidate: PreparedUpdateTarget,
    sessions: Option<BTreeMap<String, String>>,
}

impl Rollout {
    fn complete(&self) -> bool {
        self.next >= self.targets.len()
    }
}

fn lock(store: &Store) -> Result<Option<File>, String> {
    match fs_lock::acquire(
        &store.0.join("controller.lock"),
        &fs_lock::info_line("rollout-sequence"),
    )
    .map_err(|error| error.to_string())?
    {
        Outcome::Acquired(file) => Ok(Some(file)),
        Outcome::Held(_) => Ok(None),
    }
}

fn load(path: &Path) -> Result<Option<Rollout>, String> {
    let file = match crate::platform::fs::open_regular_read(&path.join("controller.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let plan: Rollout =
        serde_json::from_reader(file.take(4 * 1024 * 1024)).map_err(|error| error.to_string())?;
    if plan.targets.is_empty()
        || plan.next > plan.targets.len()
        || plan
            .targets
            .iter()
            .any(|target| !super::valid_id(&target.job))
    {
        return Err("the stored rollout plan is invalid".into());
    }
    Ok(Some(plan))
}

fn save(store: &Store, rollout: &Rollout) -> Result<(), String> {
    let data = serde_json::to_vec(rollout).map_err(|error| error.to_string())?;
    crate::platform::fs::atomic::write_atomic_lua_private(&store.0.join("controller.json"), &data)
        .map_err(|error| error.to_string())
}

pub fn status() -> Result<Option<Rollout>, String> {
    load(&Store::path()?.0)
}

pub fn overview() -> Result<Option<crate::distribution::RolloutOverview>, String> {
    use crate::distribution::{RolloutOverview, RolloutTargetOverview};
    Ok(status()?.map(|rollout| RolloutOverview {
        paused: rollout.paused,
        follow_releases: rollout.follow_releases,
        verified: rollout.next,
        message: rollout.message,
        targets: rollout
            .targets
            .into_iter()
            .map(|target| RolloutTargetOverview {
                node: crate::cluster::addressing::node_label(&target.peer),
                daemon_build: target.candidate.node_build,
                butler_release: target.candidate.butler_release,
            })
            .collect(),
    }))
}

fn select(peers: &[&str]) -> Result<Vec<Target>, String> {
    if peers.is_empty() {
        return Err("choose at least one rollout target".into());
    }
    let mut seen = HashSet::new();
    let targets = peers
        .iter()
        .map(|peer| {
            let ResolvedCall::Remote { fingerprint, .. } = resolve(peer)? else {
                return Err("the coordinator must stay available outside the rollout".into());
            };
            if !seen.insert(fingerprint.clone()) {
                return Err("a node can occur only once in a rollout".into());
            }
            let candidate = match request(&fingerprint, PreparedUpdateOp::Prepared)? {
                Response::PreparedUpdateCandidate(Some(candidate)) => candidate,
                Response::Error(reason) => return Err(reason),
                _ => return Err(format!("{peer} has no applicable prepared selection")),
            };
            let mut nonce = [0; 16];
            getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
            Ok(Target {
                peer: fingerprint,
                job: format!("{:032x}", u128::from_be_bytes(nonce)),
                candidate,
                sessions: None,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let canary = &targets[0].candidate;
    if targets.iter().any(|target| {
        target.candidate.node_build != canary.node_build
            || target.candidate.butler_release != canary.butler_release
    }) {
        return Err("all targets must prepare the canary's exact Node and Butler releases".into());
    }
    Ok(targets)
}

pub fn plan(peers: &[&str], follow_releases: bool) -> Result<(), String> {
    let targets = select(peers)?;
    let rollout = Rollout {
        paused: true,
        follow_releases,
        targets,
        next: 0,
        message: None,
    };
    let store = Store::open()?;
    let _guard = lock(&store)?.ok_or("the rollout controller is busy")?;
    if load(&store.0)?.is_some_and(|previous| !previous.complete()) {
        return Err("the previous rollout still has an unverified target".into());
    }
    save(&store, &rollout)
}

pub fn pause(paused: bool) -> Result<(), String> {
    let store = Store::open()?;
    let _guard = lock(&store)?.ok_or("the controller is checking a target; try again")?;
    let mut rollout = load(&store.0)?.ok_or("there is no rollout plan")?;
    rollout.paused = paused;
    save(&store, &rollout)
}

pub(crate) fn start() {
    std::thread::spawn(|| loop {
        if let Err(error) = tick() {
            eprintln!(
                "remuda daemon: rollout controller: {}",
                super::safe_reason(&error)
            );
        }
        std::thread::sleep(Duration::from_secs(10));
    });
}

fn tick() -> Result<(), String> {
    let store = Store::path()?;
    let should_run = |rollout: &Rollout| {
        if rollout.paused {
            return rollout
                .targets
                .get(rollout.next)
                .is_some_and(|target| target.sessions.is_some());
        }
        !rollout.complete() || rollout.follow_releases
    };
    if load(&store.0)?
        .as_ref()
        .is_none_or(|rollout| !should_run(rollout))
    {
        return Ok(());
    }
    let Some(_lock) = lock(&store)? else {
        return Ok(());
    };
    let Some(mut rollout) = load(&store.0)?.filter(should_run) else {
        return Ok(());
    };
    if rollout.complete() {
        return select_next_release(&store, &mut rollout);
    }
    let current = rollout.next;
    let result = if rollout.paused {
        confirmed(&rollout.targets[current])
    } else {
        advance(&store, &mut rollout, current)
    };
    rollout.message = match result {
        Ok(true) => {
            rollout.next += 1;
            None
        }
        Ok(false) if rollout.paused => return Ok(()),
        Ok(false) => None,
        Err(reason) => Some(super::safe_reason(&reason)),
    };
    save(&store, &rollout)
}

fn select_next_release(store: &Store, rollout: &mut Rollout) -> Result<(), String> {
    let peers: Vec<_> = rollout
        .targets
        .iter()
        .map(|target| target.peer.as_str())
        .collect();
    let selected = match select(&peers) {
        Ok(selected) => selected,
        Err(error) => {
            let reason = Some(super::safe_reason(&error));
            if rollout.message != reason {
                rollout.message = reason;
                save(store, rollout)?;
            }
            return Ok(());
        }
    };
    if !later_pair(&rollout.targets[0].candidate, &selected[0].candidate) {
        if rollout.message.take().is_some() {
            save(store, rollout)?;
        }
        return Ok(());
    }
    rollout.targets = selected;
    rollout.next = 0;
    rollout.message = None;
    save(store, rollout)
}

fn later_pair(previous: &PreparedUpdateTarget, next: &PreparedUpdateTarget) -> bool {
    fn release(build: &str) -> &str {
        build.split_once('+').map_or(build, |(release, _)| release)
    }
    let previous_node = release(&previous.node_build);
    let next_node = release(&next.node_build);
    let node_newer = crate::distribution::is_newer(next_node, previous_node);
    let node_unchanged = previous.node_build == next.node_build;
    let butler_newer = match (&previous.butler_release, &next.butler_release) {
        (Some(previous), Some(next)) => crate::distribution::is_newer(next, previous),
        _ => false,
    };
    (node_newer || node_unchanged)
        && (butler_newer || previous.butler_release == next.butler_release)
        && (node_newer || butler_newer)
}

fn advance(store: &Store, rollout: &mut Rollout, current: usize) -> Result<bool, String> {
    if let Some(previous) = current.checked_sub(1) {
        if !confirmed(&rollout.targets[previous])? {
            return Err("the previous target's live verification is unavailable".into());
        }
    }
    if rollout.targets[current].sessions.is_none() {
        rollout.targets[current].sessions = Some(sessions(&rollout.targets[current].peer)?);
        // The same request ID and pre-update evidence survive controller loss.
        save(store, rollout)?;
    }
    let target = &rollout.targets[current];
    match request(
        &target.peer,
        PreparedUpdateOp::Start {
            id: target.job.clone(),
            target: target.candidate.clone(),
        },
    )? {
        Response::PreparedUpdateStatus {
            id,
            progress: PreparedUpdateProgress::Applied,
            ..
        } if id == target.job => confirmed(target),
        Response::PreparedUpdateStatus { id, reason, .. } if id == target.job => {
            Err(reason.unwrap_or_else(|| "awaiting verification of the current target".into()))
        }
        Response::Error(reason) => Err(reason),
        _ => Err("the target did not confirm the current update job".into()),
    }
}

fn confirmed(target: &Target) -> Result<bool, String> {
    match request(
        &target.peer,
        PreparedUpdateOp::Status {
            id: target.job.clone(),
        },
    )? {
        Response::PreparedUpdateStatus {
            id,
            progress: PreparedUpdateProgress::Applied,
            live_node,
            live_butler,
            ..
        } if id == target.job
            && live_node.as_deref() == Some(target.candidate.node_build.as_str())
            && target
                .candidate
                .butler_release
                .as_ref()
                .is_none_or(|expected| live_butler.as_ref() == Some(expected)) =>
        {
            let after = sessions(&target.peer)?;
            let before = target
                .sessions
                .as_ref()
                .ok_or("missing pre-update session evidence")?;
            if before
                .iter()
                .all(|(name, instance)| after.get(name) == Some(instance))
            {
                Ok(true)
            } else {
                Err("a session from before the update is missing or replaced".into())
            }
        }
        Response::Error(reason) => Err(reason),
        _ => Ok(false),
    }
}

fn sessions(peer: &str) -> Result<BTreeMap<String, String>, String> {
    let Response::Sessions(rows) = peer_request(peer, &Request::List)? else {
        return Err("the target's sessions could not be observed".into());
    };
    rows.into_iter()
        .filter(|row| row.alive && !row.unavailable)
        .map(|row| {
            let instance = row.instance_id.unwrap_or(row.id);
            if instance.is_empty() {
                return Err("a reachable session has no instance identity".into());
            }
            Ok((row.name, instance))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeating_rollout_accepts_a_later_pair_without_downgrading_either_component() {
        fn target(node: &str, butler: &str) -> PreparedUpdateTarget {
            PreparedUpdateTarget {
                candidate_id: "unused".into(),
                node_build: node.into(),
                butler_release: Some(butler.into()),
            }
        }
        let previous = target("0.2.1+build", "0.2.1");
        assert!(later_pair(&previous, &target("0.2.2+build", "0.2.1")));
        assert!(later_pair(&previous, &target("0.2.1+build", "0.2.2")));
        assert!(!later_pair(&previous, &target("0.2.2+build", "0.2.0")));
        assert!(!later_pair(&previous, &target("0.2.0+build", "0.2.2")));
        assert!(!later_pair(&previous, &previous));
        assert!(!later_pair(&previous, &target("0.2.1+repacked", "0.2.1")));
    }
}
