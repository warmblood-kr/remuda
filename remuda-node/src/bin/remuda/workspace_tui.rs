//! Delegate workspace entry to a separately installed TUI when present.

use remuda::workspace::tui::entry;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub(super) fn open_local(server: &str, socket: &Path, notice: Option<String>) -> ExitCode {
    let args = [OsStr::new("local"), OsStr::new(server), socket.as_os_str()];
    launch(&args, notice.as_deref(), || {
        entry::open_local(server, socket, notice.clone())
    })
}

pub(super) fn open_cluster(server: &str, socket: &Path, target: Option<&str>) -> ExitCode {
    let args = [
        OsStr::new("cluster"),
        OsStr::new(server),
        socket.as_os_str(),
    ];
    launch(&args, target, || {
        entry::open_cluster(server, socket, target)
    })
}

pub(super) fn open_ssh(destination: &str) -> ExitCode {
    let args = [OsStr::new("ssh"), OsStr::new(destination)];
    launch(&args, None, || entry::open_ssh(destination))
}

fn launch(args: &[&OsStr], extra: Option<&str>, legacy: impl FnOnce() -> ExitCode) -> ExitCode {
    let mut command = match companion() {
        Ok(Some(path)) => Command::new(path),
        Ok(None) => return legacy(),
        Err(error) => return super::fail(format!("cannot locate the Browser TUI: {error}")),
    };
    command.arg("--workspace-entry-v1").args(args).args(extra);
    run(command)
}

fn companion() -> std::io::Result<Option<PathBuf>> {
    let cli = std::env::current_exe()?;
    let executable = cli.with_file_name(format!("remuda-tui{}", std::env::consts::EXE_SUFFIX));
    executable
        .try_exists()
        .map(|exists| exists.then_some(executable))
}

#[cfg(unix)]
fn run(mut command: Command) -> ExitCode {
    use std::os::unix::process::CommandExt;
    super::fail(format!("cannot launch the Browser TUI: {}", command.exec()))
}

#[cfg(windows)]
fn run(mut command: Command) -> ExitCode {
    match command.status() {
        Ok(status) => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(error) => super::fail(format!("cannot launch the Browser TUI: {error}")),
    }
}
