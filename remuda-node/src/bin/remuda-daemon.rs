//! Dedicated foreground daemon for independent node deployments.

use remuda::{daemon, dist};
use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str =
    "Usage: remuda-daemon [-s NAME | --server NAME]\n       remuda-daemon --version";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(unix)]
    if let Some(exit) = reload_handoff(&args) {
        return exit;
    }
    match args.as_slice() {
        #[cfg(unix)]
        [verb] if verb == "_prepared-update-protocol" => {
            println!("1");
            return ExitCode::SUCCESS;
        }
        #[cfg(unix)]
        [verb, id] if verb == "_run-prepared-update-job" => {
            return match id
                .to_str()
                .ok_or("invalid update job ID".into())
                .and_then(dist::rollout::run_worker)
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(error),
            };
        }
        [flag] if flag == "--version" || flag == "-V" => {
            // Existing CLI upgrade probes read this prefix.
            println!("remuda {}", dist::BUILD_VERSION);
            return ExitCode::SUCCESS;
        }
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let Some(server) = server_name(&args) else {
        return fail(USAGE);
    };
    let runtime = daemon::runtime_dir();
    let socket = daemon::socket_path_in(&runtime, server);
    match daemon::serve_with_runtime(&socket, &runtime) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(error),
    }
}

fn server_name(args: &[OsString]) -> Option<&str> {
    // The CLI used this trailing role argument before the process split.
    let args = match args {
        [role] if role == "daemon" => &[],
        [_, _, role] if role == "daemon" => &args[..2],
        _ => args,
    };
    match args {
        [] => Some("default"),
        [flag, value] if flag == "-s" || flag == "--server" => {
            value.to_str().filter(|name| !name.trim().is_empty())
        }
        _ => None,
    }
}

#[cfg(unix)]
fn reload_handoff(args: &[OsString]) -> Option<ExitCode> {
    use remuda::reload;
    use std::path::Path;

    let socket = std::env::var_os(reload::CANDIDATE_ENV);
    // Clear the handoff marker before starting any daemon threads.
    if socket.is_some() {
        std::env::remove_var(reload::CANDIDATE_ENV);
    }
    let socket = match (socket.as_deref(), args) {
        (Some(socket), _) if reload::handoff_fd_is_socket() => Path::new(socket),
        (_, [verb, socket]) if verb == reload::CANDIDATE_VERB => {
            if !reload::handoff_fd_is_socket() {
                return Some(fail("reload candidate requires the daemon handoff socket"));
            }
            let socket = Path::new(socket);
            let error = reload::reexec_as_daemon(socket);
            eprintln!("remuda-daemon: reload candidate keeps its verb name: {error}");
            socket
        }
        _ => return None,
    };
    Some(match reload::candidate(socket) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(format!("reload candidate: {error}")),
    })
}

fn fail(error: impl std::fmt::Display) -> ExitCode {
    eprintln!("remuda-daemon: {error}");
    ExitCode::FAILURE
}
