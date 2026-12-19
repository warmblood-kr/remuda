//! Materialize an exact Node release away from the installed executables.

use super::{daemon_channel, data_home, published_cli_version};
use serde::{Deserialize, Serialize};
use std::fs;
#[cfg(unix)]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(unix)]
const INSTALLER: &str = include_str!("../../../docs/install.sh");
#[cfg(windows)]
const INSTALLER: &str = include_str!("../../../docs/install.ps1");

#[derive(Deserialize, Serialize)]
pub struct PreparedNode {
    pub directory: PathBuf,
    pub daemon: PathBuf,
    pub channel: String,
    pub version: String,
    pub build: String,
    pub archive_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) butler: Option<crate::packages::PreparedButler>,
}

#[cfg(unix)]
pub mod activate;

/// Load a candidate by ID from this installation's private data directory.
#[cfg(unix)]
pub(crate) fn load(id: &str) -> Result<PreparedNode, String> {
    let valid = id.strip_prefix("node-").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 64
            && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    if !valid {
        return Err("invalid update candidate ID".into());
    }
    let path = data_home()
        .ok_or("could not locate Remuda data directory")?
        .join("remuda/update-candidates")
        .canonicalize()
        .map_err(|error| error.to_string())?
        .join(id);
    if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err("update candidate is not a local directory".into());
    }
    let record = crate::platform::fs::open_regular_read(&path.join("candidate.json"))
        .map_err(|error| format!("cannot read candidate record: {error}"))?;
    let mut candidate: PreparedNode = serde_json::from_reader(record.take(16 * 1024))
        .map_err(|error| format!("invalid candidate record: {error}"))?;
    candidate.daemon = path.join(if cfg!(windows) {
        "remuda-daemon.exe"
    } else {
        "remuda-daemon"
    });
    candidate.directory = path;
    Ok(candidate)
}

/// The saved candidate is suitable for `reload --check --binary`. Neither
/// the installer nor this command selects it for a regular daemon start.
pub fn prepare_node(version: Option<&str>, butler: Option<&str>) -> Result<PreparedNode, String> {
    let channel = daemon_channel();
    let version = match version {
        Some(version) => version.to_owned(),
        None => {
            published_cli_version(&channel)?.ok_or("no Node release for the installed channel")?
        }
    };
    let data = data_home().ok_or("could not locate Remuda data directory")?;
    let root = data.join("remuda/update-candidates");
    fs::create_dir_all(&root).map_err(|error| format!("create candidate storage: {error}"))?;
    let candidate = tempfile::Builder::new()
        .prefix("node-")
        .tempdir_in(root)
        .map_err(|error| format!("create candidate directory: {error}"))?;
    let mut result = prepare(candidate.path(), channel, version)?;
    result.butler = crate::packages::prepare_butler(&data, candidate.path(), butler)?;
    let serialized =
        serde_json::to_vec_pretty(&result).map_err(|error| format!("encode candidate: {error}"))?;
    crate::platform::fs::atomic::write_atomic_lua_private(
        &candidate.path().join("candidate.json"),
        &serialized,
    )
    .map_err(|error| format!("record prepared update: {error}"))?;
    let _ = candidate.keep();
    Ok(result)
}

fn prepare(directory: &Path, channel: String, version: String) -> Result<PreparedNode, String> {
    #[cfg(unix)]
    let mut installer = Command::new("sh");
    #[cfg(windows)]
    let mut installer = {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]);
        command
    };
    #[cfg(unix)]
    let suffix = ".sh";
    #[cfg(windows)]
    let suffix = ".ps1";

    let script = tempfile::Builder::new()
        .suffix(suffix)
        .tempfile()
        .map_err(|error| format!("create candidate installer: {error}"))?;
    fs::write(script.path(), INSTALLER)
        .map_err(|error| format!("write candidate installer: {error}"))?;
    let output = installer
        .arg(script.path())
        .env("REMUDA_STAGE_DAEMON", "1")
        .env("REMUDA_INSTALL_COMPONENT", "daemon")
        .env("REMUDA_INSTALL_VERSION", &version)
        .env("REMUDA_INSTALL_DIR", directory)
        .env("REMUDA_CHANNEL", &channel)
        .env_remove("REMUDA_APPLY_NODE_ARCHIVE")
        .env_remove("REMUDA_EXPECTED_NODE_SHA256")
        .env_remove("REMUDA_INSTALL_BUTLER")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("run candidate installer: {error}"))?;
    if !output.status.success() {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Node candidate preparation failed: {}",
            diagnostic.trim()
        ));
    }

    let daemon = directory.join(if cfg!(windows) {
        "remuda-daemon.exe"
    } else {
        "remuda-daemon"
    });
    let probe = crate::platform::process::run_version_probe(&daemon)
        .map_err(|error| format!("read candidate build: {error}"))?;
    let build = std::str::from_utf8(&probe.stdout)
        .ok()
        .and_then(|text| text.trim().strip_prefix("remuda "))
        .filter(|build| {
            probe.code == 0
                && build
                    .split_once('+')
                    .is_some_and(|(release, _)| release == version)
        })
        .ok_or("candidate build does not match the requested release")?;
    let checksum = fs::read_to_string(directory.join("SHA256"))
        .map_err(|error| format!("read candidate checksum: {error}"))?;
    let checksum = checksum.trim();
    if checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid candidate checksum".into());
    }
    Ok(PreparedNode {
        directory: directory.to_owned(),
        daemon,
        channel,
        version,
        build: build.into(),
        archive_sha256: checksum.to_ascii_lowercase(),
        butler: None,
    })
}
