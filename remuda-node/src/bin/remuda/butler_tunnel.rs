//! Configure the official outbound tunnel client around the restricted stdio adapter.

use std::path::Path;
use std::process::{Command, ExitCode};

const HELP: &str = "Connect this Remuda node's Butler to a private ChatGPT MCP tunnel.

Usage:
  remuda butler tunnel init TUNNEL_ID
  remuda butler tunnel doctor
  remuda butler tunnel run

Install the official tunnel-client on PATH and create a private tunnel in the
OpenAI Platform. Doctor and run use CONTROL_PLANE_API_KEY from the environment.
Run the tunnel in the foreground and select its ID in ChatGPT Plugins.
";

pub(super) fn run(server: &str, socket: &Path, args: &[&str]) -> ExitCode {
    match args {
        [] | ["--help" | "-h" | "help"] => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        _ => execute(server, socket, args).unwrap_or_else(super::fail),
    }
}

fn execute(server: &str, socket: &Path, args: &[&str]) -> Result<ExitCode, String> {
    let profile = if server == "default" {
        "remuda-butler".to_owned()
    } else {
        format!("remuda-butler-{server}")
    };
    let mut client = Command::new("tunnel-client");
    match args {
        ["init", tunnel_id] if valid_tunnel_id(tunnel_id) => {
            let command = stdio_command(server)?;
            client.args([
                "init",
                "--sample",
                "sample_mcp_stdio_local",
                "--profile",
                &profile,
                "--tunnel-id",
                tunnel_id,
                "--mcp-command",
                &command,
                "--health-listen-addr",
                "127.0.0.1:0",
            ]);
        }
        [verb @ ("doctor" | "run")] => {
            let status = remuda::mcp::butler::Connector::new(socket).status()?;
            if *verb == "doctor" {
                println!(
                    "Local Butler: {} · operator inbox: {}",
                    status["butler"], status["operator_inbox"]
                );
            }
            if status["butler"] != "available" || status["operator_inbox"] != "ready" {
                return Err("start Butler on this cluster node and make sure its local operator inbox is configured".into());
            }
            if std::env::var_os("CONTROL_PLANE_API_KEY").is_none_or(|value| value.is_empty()) {
                return Err("set CONTROL_PLANE_API_KEY locally for the tunnel runtime".into());
            }
            client.args([verb, "--profile", &profile]);
            if *verb == "doctor" {
                client.arg("--explain");
            }
        }
        ["init", _] => return Err("provide the tunnel_… ID from OpenAI Platform".into()),
        _ => return Err("usage: remuda butler tunnel init TUNNEL_ID | doctor | run".into()),
    }
    let status = client.status().map_err(|error| {
        format!("cannot run the official tunnel-client: {error}. Download it from https://github.com/openai/tunnel-client/releases/latest")
    })?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn valid_tunnel_id(value: &str) -> bool {
    value.strip_prefix("tunnel_").is_some_and(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn stdio_command(server: &str) -> Result<String, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let executable = executable
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or("the Remuda executable path must be valid UTF-8 without control characters")?;
    // The official client parses a quoted command into argv and launches it directly.
    Ok(format!(
        "{} -s {} mcp --butler",
        serde_json::to_string(executable).expect("string serializes"),
        serde_json::to_string(server).expect("string serializes")
    ))
}
