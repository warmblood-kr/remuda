//! Target-owned durable jobs for guarded updates requested by a cluster peer.
use super::candidate::{self, activate};
use crate::cluster;
use crate::daemon::reload::{post_check::ReloadBaseline, upgrade::Admission};
use crate::fs_lock::{self, Outcome};
use remuda_core::protocol::{
    PreparedUpdateOp, PreparedUpdateProgress, PreparedUpdateTarget, Request, Response,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub mod controller;

#[derive(Deserialize, Serialize)]
enum Phase {
    Accepted {
        reason: Option<String>,
    },
    Applying {
        before: ReloadBaseline,
    },
    Applied,
    Attention {
        before: ReloadBaseline,
        reason: String,
    },
}

#[derive(Deserialize, Serialize)]
struct Job {
    id: String,
    issuer: String,
    socket: PathBuf,
    target: PreparedUpdateTarget,
    archive_sha256: String,
    butler_artifact: Option<(String, String)>,
    phase: Phase,
}

impl Job {
    fn response(&self) -> Response {
        use PreparedUpdateProgress::{Accepted, Applied, Applying, Attention};
        let (progress, reason) = match &self.phase {
            Phase::Accepted { reason } => (Accepted, reason.clone()),
            Phase::Applying { .. } => (Applying, None),
            Phase::Applied => (Applied, None),
            Phase::Attention { reason, .. } => (Attention, Some(reason.clone())),
        };
        Response::PreparedUpdateStatus {
            id: self.id.clone(),
            progress,
            reason,
            live_node: None,
            live_butler: None,
        }
    }
}

struct Store(PathBuf);

impl Store {
    fn path() -> Result<Self, String> {
        Ok(Self(
            super::data_home()
                .ok_or("could not locate Remuda data directory")?
                .join("remuda/update-candidates/rollout"),
        ))
    }

    fn open() -> Result<Self, String> {
        let store = Self::path()?;
        cluster::storage::create_private_directory(&store.0).map_err(|error| error.to_string())?;
        cluster::storage::verify_directory(&store.0).map_err(|error| error.to_string())?;
        Ok(store)
    }

    fn lock(&self) -> Result<Outcome, String> {
        fs_lock::acquire(
            &self.0.join("jobs.lock"),
            &fs_lock::info_line("prepared-update"),
        )
        .map_err(|error| error.to_string())
    }

    fn grant(&self) -> Option<String> {
        let mut result = String::new();
        crate::platform::fs::open_regular_read(&self.0.join("coordinator"))
            .and_then(|file| file.take(128).read_to_string(&mut result))
            .ok()?;
        Some(result)
    }

    fn current(&self) -> Result<Option<Job>, String> {
        read_job(&self.0.join("current.json"))
    }

    fn history(&self, id: &str) -> Result<Option<Job>, String> {
        read_job(&self.0.join(format!("job-{id}.json")))
    }

    fn record(&self, job: &Job, permanent: bool) -> Result<(), String> {
        let path = if permanent {
            self.0.join(format!("job-{}.json", job.id))
        } else {
            self.0.join("current.json")
        };
        let bytes = serde_json::to_vec(job).map_err(|error| error.to_string())?;
        crate::platform::fs::atomic::write_atomic_lua_private(&path, &bytes)
            .map_err(|error| error.to_string())
    }
}

fn read_job(path: &Path) -> Result<Option<Job>, String> {
    let file = match crate::platform::fs::open_regular_read(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let job: Job =
        serde_json::from_reader(file.take(2 * 1024 * 1024)).map_err(|error| error.to_string())?;
    if !valid_id(&job.id) {
        return Err("the stored update job ID is invalid".into());
    }
    Ok(Some(job))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

pub fn grant(peer: Option<&str>) -> Result<(), String> {
    let manager = Store::open()?;
    let Outcome::Acquired(_lock) = manager.lock()? else {
        return Err("the update job store is busy".into());
    };
    let path = manager.0.join("coordinator");
    let Some(peer) = peer else {
        return fs::remove_file(path)
            .or_else(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(error)
                }
            })
            .map_err(|error| error.to_string());
    };
    let fingerprint = match cluster::queries::resolve(peer)? {
        cluster::queries::ResolvedCall::Remote { fingerprint, .. } => fingerprint,
        cluster::queries::ResolvedCall::Local => {
            return Err("choose a coordinator on another node".into())
        }
    };
    crate::platform::fs::atomic::write_atomic_lua_private(&path, fingerprint.as_bytes())
        .map_err(|error| error.to_string())
}

pub fn request(peer: &str, operation: PreparedUpdateOp) -> Result<Response, String> {
    peer_request(peer, &Request::ClusterPreparedUpdate(operation))
}

fn peer_request(peer: &str, request: &Request) -> Result<Response, String> {
    let cluster::queries::ResolvedCall::Remote {
        address,
        pinned_static_key,
        ..
    } = cluster::queries::resolve(peer)?
    else {
        return Err("choose a target on another node".into());
    };
    let identity =
        cluster::identity::load_static_private_key().map_err(|error| error.to_string())?;
    cluster::remote::ClusterClient::system()
        .request(address, &pinned_static_key, &identity, request)
        .map_err(|error| error.to_string())
}

pub(crate) fn receive(
    socket: &Path,
    peer: &str,
    operation: PreparedUpdateOp,
) -> Result<Response, String> {
    let store = Store::path()?;
    if store.grant().as_deref() != Some(peer) {
        return Err("this node has not granted the peer prepared update authority".into());
    }
    cluster::storage::verify_directory(&store.0).map_err(|error| error.to_string())?;
    match operation {
        PreparedUpdateOp::Prepared => {
            let selected = super::prepare_schedule::status()?
                .selection
                .filter(|item| item.can_apply);
            Ok(Response::PreparedUpdateCandidate(selected.map(|item| {
                PreparedUpdateTarget {
                    candidate_id: item.id,
                    node_build: item.node_build,
                    butler_release: item.butler_release,
                }
            })))
        }
        PreparedUpdateOp::Start { id, target } => {
            if !valid_id(&id) {
                return Err("update job ID must be 32 lowercase hexadecimal characters".into());
            }
            let response = accept(&store, socket, peer, &id, target)?;
            if matches!(
                &response,
                Response::PreparedUpdateStatus {
                    progress: PreparedUpdateProgress::Accepted
                        | PreparedUpdateProgress::Applying
                        | PreparedUpdateProgress::Attention,
                    ..
                }
            ) {
                spawn_worker(&id)?;
            }
            Ok(response)
        }
        PreparedUpdateOp::Status { id } => {
            if !valid_id(&id) {
                return Err("invalid update job ID".into());
            }
            let found = match store.current()? {
                Some(current) if current.id == id => Some(current),
                _ => store.history(&id)?,
            };
            match found {
                Some(job) if job.issuer == peer && job.socket == socket => {
                    let mut response = job.response();
                    if let Response::PreparedUpdateStatus {
                        progress: PreparedUpdateProgress::Applied,
                        live_node,
                        live_butler,
                        ..
                    } = &mut response
                    {
                        *live_node = Some(super::BUILD_VERSION.into());
                        *live_butler = crate::script::running_butler_release(socket);
                    }
                    Ok(response)
                }
                _ => Err("update job not found".into()),
            }
        }
    }
}

fn accept(
    store: &Store,
    socket: &Path,
    peer: &str,
    id: &str,
    target: PreparedUpdateTarget,
) -> Result<Response, String> {
    let Outcome::Acquired(_lock) = store.lock()? else {
        return Err("the update job store is busy; query the same job ID".into());
    };
    if store.grant().as_deref() != Some(peer) {
        return Err("this node has not granted the peer prepared update authority".into());
    }
    let current = store.current()?;
    let same = current.as_ref().filter(|job| job.id == id);
    let archived = store.history(id)?;
    if let Some(job) = same.or(archived.as_ref()) {
        return if job.issuer == peer && job.socket == socket && job.target == target {
            Ok(job.response())
        } else {
            Err("update job ID already has a different binding".into())
        };
    }
    if let Some(job) = current {
        if !matches!(job.phase, Phase::Applied) {
            return Err("the target still has a pending or unverified update job".into());
        }
        store.record(&job, true)?;
    }
    let staged = candidate::load(&target.candidate_id)?;
    if !matches_target(&staged, &target) {
        return Err("the local candidate does not match the requested build pair".into());
    }
    let job = Job {
        id: id.into(),
        issuer: peer.into(),
        socket: socket.into(),
        target,
        butler_artifact: butler_artifact(&staged),
        archive_sha256: staged.archive_sha256,
        phase: Phase::Accepted { reason: None },
    };
    store.record(&job, false)?;
    Ok(job.response())
}

fn matches_target(staged: &candidate::PreparedNode, planned: &PreparedUpdateTarget) -> bool {
    staged.build == planned.node_build
        && staged.butler.as_ref().map(|item| item.version.as_str())
            == planned.butler_release.as_deref()
}

fn butler_artifact(staged: &candidate::PreparedNode) -> Option<(String, String)> {
    staged
        .butler
        .as_ref()
        .map(|package| (package.commit.clone(), package.archive_sha256.clone()))
}

fn spawn_worker(id: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let daemon = crate::daemon::executable::companion(&exe)
        .map_err(|error| error.to_string())?
        .ok_or("accepted job needs the installed dedicated daemon to start its worker")?;
    let mut child = Command::new(daemon)
        .args(["_run-prepared-update-job", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            "update job was accepted but the local worker did not start; query before retrying"
        })?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn run_worker(id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err("invalid update job ID".into());
    }
    let store = Store::open()?;
    let Outcome::Acquired(_worker) = fs_lock::acquire(
        &store.0.join("worker.lock"),
        &fs_lock::info_line("apply-update"),
    )
    .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    let Outcome::Acquired(state_lock) = store.lock()? else {
        return Err("update job store is busy".into());
    };
    let mut job = store
        .current()?
        .filter(|job| job.id == id)
        .ok_or("update job is not current")?;
    let staged = candidate::load(&job.target.candidate_id)?;
    if !matches_target(&staged, &job.target)
        || staged.archive_sha256 != job.archive_sha256
        || butler_artifact(&staged) != job.butler_artifact
    {
        return Err("the accepted candidate changed".into());
    }
    let current_executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let installed = crate::daemon::executable::companion(&current_executable)
        .map_err(|error| error.to_string())?
        .ok_or("the update worker cannot locate the installed daemon")?;
    match &job.phase {
        Phase::Accepted { .. } => {
            confirm_coordinator(&store, &job.issuer)?;
            drop(state_lock);
            let preflight = check_capability(&staged)
                .and_then(|()| activate::preflight(&job.socket, &staged, Admission::WhenIdle));
            let Outcome::Acquired(state_lock) = store.lock()? else {
                return Err("the update job store is busy".into());
            };
            confirm_coordinator(&store, &job.issuer)?;
            if let Err(error) = preflight {
                job.phase = Phase::Accepted {
                    reason: Some(safe_reason(&error)),
                };
                store.record(&job, false)?;
                return Ok(());
            }
            job.phase = Phase::Applying {
                before: ReloadBaseline::capture(&job.socket),
            };
            store.record(&job, false)?;
            drop(state_lock);
            let result = activate::apply(
                &job.socket,
                &job.target.candidate_id,
                true,
                Admission::WhenIdle,
            );
            verify_result(&store, job, &installed, &staged, result.err().as_deref())
        }
        Phase::Applying { .. } | Phase::Attention { .. } => {
            drop(state_lock);
            verify_result(&store, job, &installed, &staged, None)
        }
        Phase::Applied => Ok(()),
    }
}

fn confirm_coordinator(store: &Store, issuer: &str) -> Result<(), String> {
    let registry = cluster::load_registry().map_err(|error| error.to_string())?;
    if store.grant().as_deref() != Some(issuer)
        || !registry
            .authorized_nodes
            .iter()
            .any(|member| member.node_fp == issuer && member.state == cluster::NodeState::Admitted)
    {
        return Err("the update coordinator is no longer authorized".into());
    }
    Ok(())
}

fn check_capability(staged: &candidate::PreparedNode) -> Result<(), String> {
    let outcome = crate::platform::process::run_sync(
        vec![
            staged.daemon.to_string_lossy().into_owned(),
            "_prepared-update-protocol".into(),
        ],
        None,
        2.0,
        None,
        None,
    )?;
    if outcome.code == 0 && outcome.stdout == b"1\n" {
        Ok(())
    } else {
        Err("the prepared daemon cannot report the rollout result after takeover".into())
    }
}

fn verify_result(
    store: &Store,
    mut job: Job,
    installed: &Path,
    staged: &candidate::PreparedNode,
    apply_error: Option<&str>,
) -> Result<(), String> {
    let before = match job.phase {
        Phase::Applying { before } | Phase::Attention { before, .. } => before,
        _ => return Ok(()),
    };
    let verification =
        activate::verify_live_installation(&job.socket, installed, staged).and_then(|()| match job
            .target
            .butler_release
            .as_deref()
        {
            Some(expected) => {
                let package = staged
                    .butler
                    .as_ref()
                    .ok_or("the prepared Butler identity is missing")?;
                crate::packages::verify_prepared_butler_installation(package)?;
                before.reconcile_with_butler(&job.socket, Some(expected))
            }
            None => before.reconcile(&job.socket),
        });
    let Outcome::Acquired(_state) = store.lock()? else {
        return Err("update job verification awaits a free state lock".into());
    };
    job.phase = match verification {
        Ok(()) => Phase::Applied,
        Err(error) => Phase::Attention {
            before,
            reason: safe_reason(apply_error.unwrap_or(&error)),
        },
    };
    store.record(&job, false)
}

fn safe_reason(error: &str) -> String {
    crate::terminal::text::strip_terminal_controls(error)
        .chars()
        .take(400)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_job_replays_its_receipt_without_rebinding_or_admitting_another() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store(temp.path().to_owned());
        let socket = temp.path().join("default.sock");
        let issuer = "coordinator";
        fs::write(store.0.join("coordinator"), issuer).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let target = PreparedUpdateTarget {
            candidate_id: "node-selected".into(),
            node_build: "0.2.1+exact".into(),
            butler_release: Some("0.2.1".into()),
        };
        let job = Job {
            id: id.into(),
            issuer: issuer.into(),
            socket: socket.clone(),
            target: target.clone(),
            archive_sha256: "fixture".into(),
            butler_artifact: None,
            phase: Phase::Accepted { reason: None },
        };
        store.record(&job, false).unwrap();

        let reopened = Store(temp.path().to_owned());
        assert_eq!(
            accept(&reopened, &socket, issuer, id, target.clone()).unwrap(),
            job.response()
        );
        let mut changed = target.clone();
        changed.node_build = "0.2.2+other".into();
        assert!(accept(&reopened, &socket, issuer, id, changed)
            .unwrap_err()
            .contains("different binding"));
        assert!(
            accept(&reopened, &socket, issuer, &"1".repeat(32), target.clone())
                .unwrap_err()
                .contains("pending or unverified")
        );
        assert!(accept(&reopened, &socket, "other-peer", id, target)
            .unwrap_err()
            .contains("not granted"));
    }
}
