//! Launch the authenticated workspace publisher against the selected local node.

use remuda::mcp::workspace::{PublicationPolicy, PUBLICATION_POLICY_ENV};
use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Options {
    pub(super) config: Option<String>,
    pub(super) adapter: Option<String>,
    pub(super) check: bool,
    pub(super) allow_published_tools: bool,
    pub(super) deny_tools: Option<String>,
}

pub(super) fn parse(
    values: &serde_json::Map<String, serde_json::Value>,
) -> Result<Options, String> {
    if super::cluster_value(values, "INTERFACE") != Some("mcp") {
        return Err("expected the mcp publication interface".into());
    }
    Ok(Options {
        config: super::cluster_value(values, "config").map(str::to_owned),
        adapter: super::cluster_value(values, "adapter").map(str::to_owned),
        check: super::cli_flag(values, "check"),
        allow_published_tools: super::cli_flag(values, "allow-published-tools"),
        deny_tools: super::cluster_value(values, "deny-tools").map(str::to_owned),
    })
}

pub(super) fn mcp(server: &str, options: Options) -> ExitCode {
    let result =
        PublicationPolicy::new(options.allow_published_tools, options.deny_tools.as_deref())
            .map_err(|error| error.to_string())
            .and_then(|policy| {
                run(
                    server,
                    options.config.as_deref(),
                    options.adapter.as_deref(),
                    options.check,
                    &policy,
                )
            });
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
