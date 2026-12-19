//! Launch the authenticated workspace publisher against the selected local node.

use remuda::mcp::workspace::{PublicationPolicy, PUBLICATION_POLICY_ENV};
use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

pub(super) fn mcp(
    server: &str,
    config: Option<&str>,
    adapter: Option<&str>,
    check: bool,
    allow_published_tools: bool,
    deny_tools: Option<&str>,
) -> ExitCode {
    let result = PublicationPolicy::new(allow_published_tools, deny_tools)
        .map_err(|error| error.to_string())
        .and_then(|policy| run(server, config, adapter, check, &policy));
    match result {
        Ok(status) => status,
        Err(error) => super::fail(format!("cluster publish mcp: {error}")),
    }
}

fn run(
    server: &str,
    config: Option<&str>,
    adapter: Option<&str>,
    check: bool,
    policy: &PublicationPolicy,
) -> Result<ExitCode, String> {
    let config = config
        .map(PathBuf::from)
        .or_else(remuda::mcp::workspace::publish_config_path)
        .ok_or("configure a publish manifest with --config FILE")?;
    let config = config
        .canonicalize()
        .map_err(|error| format!("cannot open {}: {error}", config.display()))?;
    let remuda = env::current_exe().map_err(|error| error.to_string())?;
    let executable = publisher(&remuda, adapter)?;
    let mut command = Command::new(executable);
    command
        .env(PUBLICATION_POLICY_ENV, policy.encode())
        .arg("--publish-config")
        .arg(&config)
        .arg("--remuda")
        .arg(&remuda)
        .arg("--daemon")
        .arg(server);
    if check {
        command.arg("--check");
    }
    launch(command).map_err(|error| format!(
        "cannot run remuda-butler-http: {error}. Install the Remuda Tunnel publisher or use --adapter FILE."
    ))
}

fn publisher(remuda: &Path, explicit: Option<&str>) -> Result<PathBuf, String> {
    if let Some(path) = explicit.map(PathBuf::from) {
        if !path.is_absolute() {
            return Err("--adapter must be an absolute path".into());
        }
        return Ok(path);
    }
    let name = format!("remuda-butler-http{}", env::consts::EXE_SUFFIX);
    match remuda.parent().map(|parent| parent.join(&name)) {
        Some(sibling) if sibling.is_file() => Ok(sibling),
        _ => Ok(PathBuf::from(name)),
    }
}

#[cfg(unix)]
fn launch(mut command: Command) -> io::Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    Err(command.exec())
}

#[cfg(not(unix))]
fn launch(mut command: Command) -> io::Result<ExitCode> {
    command.status().map(|status| {
        status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map(ExitCode::from)
            .unwrap_or(ExitCode::FAILURE)
    })
}
