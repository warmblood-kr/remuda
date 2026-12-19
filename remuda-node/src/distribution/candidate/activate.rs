//! Explicit activation of a prepared Node candidate on a running Unix daemon.

use super::{load, PreparedNode, INSTALLER};
use crate::daemon::reload::post_check::ReloadBaseline;
use crate::daemon::reload::upgrade::{self, Admission, AfterUpgrade};
use crate::distribution::{daemon_channel, node_installation_guard};
use remuda_core::protocol::{Request, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ApplyState {
    #[default]
    Ready,
    Installing {
        socket: std::path::PathBuf,
        before: ReloadBaseline,
    },
    Verified,
}

pub fn apply(
    socket: &Path,
    id: &str,
    include_butler: bool,
    admission: Admission,
) -> Result<String, String> {
    let candidate = load(id)?;
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let directory = executable
        .parent()
        .ok_or("could not locate the Node installation")?;
    let _guard = node_installation_guard(directory)?;
    let node = apply_node(socket, &candidate, &executable, directory, admission)?;
    let Some(butler) = candidate.butler.as_ref().filter(|_| include_butler) else {
        return Ok(node);
    };
    let code = format!(
        "return remuda._apply_prepared_butler({})",
        crate::mcp::lua_string(id)
    );
    let request = Request::Eval { code, name: None };
    match crate::connection::local::request(socket, &request) {
        Ok(Response::Value(version)) if version == butler.version => {
            Ok(format!("{node}\nButler running {version}"))
        }
        Ok(Response::Error(error)) => Err(format!("{node}\nButler activation pending: {error}")),
        response => Err(format!(
            "{node}\nButler activation unverified: {response:?}"
        )),
    }
}

fn apply_node(
    socket: &Path,
    candidate: &PreparedNode,
    executable: &Path,
    directory: &Path,
    admission: Admission,
) -> Result<String, String> {
    let installed = crate::daemon::executable::companion(executable)
        .map_err(|error| error.to_string())?
        .ok_or("prepared activation requires an installed dedicated Node daemon")?;
    let state = read_state(candidate)?;
    if daemon_channel() != candidate.channel {
        return Err("the installed channel has changed since preparation".into());
    }
    let running = running_build(socket)?;
    let is_current = running == candidate.build;
    let installed_matches = verify_installed(&installed, candidate).is_ok();
    if let ApplyState::Installing {
        socket: started_on,
        before,
    } = state
    {
        if socket != started_on || !is_current || !installed_matches {
            return Err("the previous activation outcome is unresolved; inspect the running and installed builds before retrying".into());
        }
        before
            .reconcile(socket)
            .map_err(|error| format!("activation outcome unresolved: {error}"))?;
        write_state(candidate, ApplyState::Verified)?;
        return Ok(format!(
            "Daemon running {running}; recovered the verified activation"
        ));
    }
    if is_current && installed_matches {
        return Ok(format!("Daemon running {running}"));
    }
    if matches!(state, ApplyState::Verified) {
        return Err("the running or installed daemon changed since this activation".into());
    }
    if !is_current {
        preflight(socket, candidate, admission)?;
    }
    if !installed_matches {
        check_archive(candidate)?;
    }
    let state = ApplyState::Installing {
        socket: socket.to_owned(),
        before: ReloadBaseline::capture(socket),
    };
    write_state(candidate, state)?;
    if !installed_matches {
        install(candidate, directory)
            .map_err(|error| format!("could not install the prepared Node: {error}"))?;
        verify_installed(&installed, candidate)?;
    }
    match upgrade::after_upgrade_with_admission(socket, &installed, admission) {
        AfterUpgrade::Reloaded(report) => {
            verify_running(socket, candidate)?;
            write_state(candidate, ApplyState::Verified)?;
            Ok(report)
        }
        AfterUpgrade::Current(build) => {
            verify_running(socket, candidate)?;
            write_state(candidate, ApplyState::Verified)?;
            Ok(format!("Daemon running {build}"))
        }
        AfterUpgrade::Kept(reason) => {
            write_state(candidate, ApplyState::Ready)?;
            Err(format!("installed build awaits activation: {reason}"))
        }
        AfterUpgrade::Unhealthy(reason) | AfterUpgrade::Failed(reason) => Err(reason),
        AfterUpgrade::NoDaemon => Err("daemon disappeared during prepared update".into()),
    }
}

pub(in crate::distribution) fn verify_live_installation(
    socket: &Path,
    installed: &Path,
    candidate: &PreparedNode,
) -> Result<(), String> {
    verify_installed(installed, candidate)?;
    verify_running(socket, candidate)
}

fn verify_installed(path: &Path, candidate: &PreparedNode) -> Result<(), String> {
    let probe = crate::platform::process::run_version_probe(path)?;
    let build = std::str::from_utf8(&probe.stdout)
        .ok()
        .and_then(|text| text.trim().strip_prefix("remuda "));
    if probe.code != 0 || build != Some(candidate.build.as_str()) {
        return Err(format!(
            "installed daemon does not match {}",
            candidate.build
        ));
    }
    let host = path.with_file_name("remuda-session-host");
    let probe = crate::platform::process::run_sync(
        vec![host.to_string_lossy().into_owned(), "version".into()],
        None,
        2.0,
        None,
        None,
    )?;
    if probe.code != 0 || std::str::from_utf8(&probe.stdout).ok().map(str::trim) != build {
        return Err(format!(
            "installed session host does not match {}",
            candidate.build
        ));
    }
    Ok(())
}

fn check_archive(candidate: &PreparedNode) -> Result<(), String> {
    let mut archive =
        crate::platform::fs::open_regular_read(&candidate.directory.join("node.tar.gz"))
            .map_err(|error| format!("candidate archive unavailable, prepare again: {error}"))?;
    let mut digest = Sha256::new();
    io::copy(&mut archive, &mut digest).map_err(|error| error.to_string())?;
    if format!("{:x}", digest.finalize()) != candidate.archive_sha256 {
        return Err("prepared Node archive checksum mismatch".into());
    }
    Ok(())
}

pub(in crate::distribution) fn preflight(
    socket: &Path,
    candidate: &PreparedNode,
    admission: Admission,
) -> Result<(), String> {
    let binary = candidate
        .daemon
        .to_str()
        .ok_or("invalid candidate executable path")?;
    match crate::connection::local::request(socket, &admission.request(binary.into(), true)) {
        Ok(Response::Value(report)) if report.starts_with("ready: ") => Ok(()),
        Ok(Response::Value(reason) | Response::Error(reason)) => Err(reason),
        other => Err(format!("prepared Node preflight unverified: {other:?}")),
    }
}

fn running_build(socket: &Path) -> Result<String, String> {
    match crate::connection::local::request(socket, &Request::Version) {
        Ok(Response::Value(build)) => Ok(build),
        other => Err(format!("running Node build unverified: {other:?}")),
    }
}

fn verify_running(socket: &Path, candidate: &PreparedNode) -> Result<(), String> {
    let running = running_build(socket)?;
    if running != candidate.build {
        return Err(format!(
            "expected daemon {}, observed {running}",
            candidate.build
        ));
    }
    Ok(())
}

fn install(candidate: &PreparedNode, directory: &Path) -> Result<(), String> {
    let output = Command::new("sh")
        .args(["-c", INSTALLER])
        .env("REMUDA_INSTALL_COMPONENT", "daemon")
        .env("REMUDA_INSTALL_VERSION", &candidate.version)
        .env("REMUDA_INSTALL_DIR", directory)
        .env("REMUDA_CHANNEL", &candidate.channel)
        .env(
            "REMUDA_APPLY_NODE_ARCHIVE",
            candidate.directory.join("node.tar.gz"),
        )
        .env("REMUDA_EXPECTED_NODE_SHA256", &candidate.archive_sha256)
        .env_remove("REMUDA_STAGE_DAEMON")
        .env_remove("REMUDA_INSTALL_BUTLER")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().into());
    }
    Ok(())
}

pub(crate) fn verification_pending(candidate: &PreparedNode) -> bool {
    !matches!(
        read_state(candidate),
        Ok(ApplyState::Ready | ApplyState::Verified)
    )
}

fn read_state(candidate: &PreparedNode) -> Result<ApplyState, String> {
    let path = candidate.directory.join("apply-node.json");
    let file = match crate::platform::fs::open_regular_read(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ApplyState::Ready),
        Err(error) => return Err(error.to_string()),
    };
    serde_json::from_reader(file.take(2 * 1024 * 1024)).map_err(|error| error.to_string())
}

fn write_state(candidate: &PreparedNode, state: ApplyState) -> Result<(), String> {
    let bytes = serde_json::to_vec(&state).map_err(|error| error.to_string())?;
    crate::platform::fs::atomic::write_atomic_lua_private(
        &candidate.directory.join("apply-node.json"),
        &bytes,
    )
    .map_err(|error| format!("cannot record Node activation: {error}"))
}
