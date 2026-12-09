//! Opt-in Windows host. The controller is a short-lived named-pipe client.
use crate::platform::windows::security::{create_private_root, verify_private_root};
use crate::session::host::endpoint::{windows as pipe, wire};
use crate::session::pty::PtyAgent;
use portable_pty::CommandBuilder;
use remuda_core::session::agent::{AgentProcess, Size};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(250);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    argv: Vec<String>,
    cwd: PathBuf,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Inspect,
    Capture,
    Send(String),
    Stop,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Pid(u32),
    Screen(String),
    Ok,
    Error(String),
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn private_path(path: &Path) -> io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| invalid("absolute LOCALAPPDATA required"))?;
    let root = base.join("remuda-session-hosts");
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            (1..=64).contains(&name.len())
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .ok_or_else(|| invalid("invalid Windows session host ID"))?;
    if path != root.join(id) {
        return Err(invalid(
            "expected LOCALAPPDATA/remuda-session-hosts/HOST-ID",
        ));
    }
    Ok(root)
}

pub(crate) fn execute(operation: &str, path: &Path) -> io::Result<()> {
    let root = private_path(path)?;
    if operation == "run" {
        return run(&root, path);
    }
    verify_private_root(&root)?;
    let request = match operation {
        "inspect" => Request::Inspect,
        "capture" => Request::Capture,
        "send" => {
            let mut input = String::new();
            io::stdin()
                .take((wire::MAX_INPUT + 1) as u64)
                .read_to_string(&mut input)?;
            if input.is_empty() || input.len() > wire::MAX_INPUT {
                return Err(invalid("invalid host input size"));
            }
            Request::Send(input)
        }
        "stop" | "close" => Request::Stop,
        _ => return Err(invalid("unknown Windows session host operation")),
    };
    let capability = pipe::read_capability(path)?;
    let mut stream = pipe::connect(path, &capability, TIMEOUT)?;
    pipe::write_frame(&mut stream, &serde_json::to_vec(&request)?)?;
    let reply = serde_json::from_slice(&pipe::read_frame(&mut stream)?)?;
    let mut output = io::stdout().lock();
    match reply {
        Reply::Pid(pid) => writeln!(output, "{pid}"),
        Reply::Screen(screen) => output.write_all(screen.as_bytes()),
        Reply::Ok => Ok(()),
        Reply::Error(error) => Err(io::Error::other(error)),
    }
}

fn run(root: &Path, path: &Path) -> io::Result<()> {
    let launch: Launch = serde_json::from_slice(&wire::read_bootstrap(&mut io::stdin().lock())?)?;
    let Some((program, args)) = launch.argv.split_first() else {
        return Err(invalid("Windows host command required"));
    };
    if !Path::new(program).is_absolute()
        || !launch.cwd.is_absolute()
        || !(1..=120).contains(&launch.cols)
        || !(1..=48).contains(&launch.rows)
    {
        return Err(invalid(
            "expected absolute program and cwd, and a viewport of at most 120x48",
        ));
    }
    match create_private_root(root) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            verify_private_root(root)?;
        }
        Err(error) => return Err(error),
    }
    let endpoint = pipe::Endpoint::bind(path)?;
    let result = (|| {
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.cwd(launch.cwd);
        let child = PtyAgent::spawn(command, Size::for_viewport(launch.cols, launch.rows))
            .map_err(|error| io::Error::other(error.to_string()))?;
        serve(&endpoint, child)
    })();
    drop(endpoint);
    if let Ok(directory) = verify_private_root(path) {
        let _ = directory.delete_file(pipe::CAPABILITY);
    }
    let _ = std::fs::remove_dir(path);
    result
}

fn serve(endpoint: &pipe::Endpoint, mut child: PtyAgent) -> io::Result<()> {
    while child.is_alive() {
        let mut stream = match endpoint.accept(POLL) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotConnected => return Err(error),
            // A rejected or disconnected client does not own the PTY.
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let Ok(frame) = pipe::read_frame(&mut stream) else {
            continue;
        };
        let Ok(request) = serde_json::from_slice(&frame) else {
            continue;
        };
        let stop = matches!(request, Request::Stop);
        let reply = match request {
            Request::Inspect => child
                .process_id()
                .map(Reply::Pid)
                .unwrap_or_else(|| Reply::Error("host child has no process ID".into())),
            Request::Capture => match child.screen_text() {
                Ok(screen) => Reply::Screen(screen),
                Err(error) => Reply::Error(error.to_string()),
            },
            Request::Send(input) if !input.is_empty() && input.len() <= wire::MAX_INPUT => {
                match child.write(input.as_bytes()) {
                    Ok(()) => Reply::Ok,
                    Err(error) => Reply::Error(error.to_string()),
                }
            }
            Request::Send(_) => Reply::Error("invalid host input size".into()),
            Request::Stop => match child.terminate() {
                Ok(()) => Reply::Ok,
                Err(error) => Reply::Error(error.to_string()),
            },
        };
        let _ = pipe::write_frame(&mut stream, &serde_json::to_vec(&reply)?);
        if stop && matches!(reply, Reply::Ok) {
            return Ok(());
        }
    }
    child
        .terminate()
        .map_err(|error| io::Error::other(error.to_string()))
}
