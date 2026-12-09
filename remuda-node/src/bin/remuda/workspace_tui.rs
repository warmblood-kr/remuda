//! Launch the independently managed Browser TUI from the existing CLI routes.

use remuda::{distribution::browser::tui, workspace::tui::entry};
use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};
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
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return legacy();
    }
    let mut command = match installed().and_then(|path| {
        if path.is_some() {
            Ok(path)
        } else {
            offer_install()
        }
    }) {
        Ok(Some(path)) => Command::new(path),
        Ok(None) => return legacy(),
        Err(error) => return super::fail(format!("cannot locate the Browser TUI: {error}")),
    };
    let cli = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => return super::fail(format!("cannot locate the Remuda CLI: {error}")),
    };
    command
        .env(entry::CLI_ENV, cli)
        .arg("--workspace-entry-v1")
        .args(args)
        .args(extra);
    run(command)
}

fn installed() -> Result<Option<PathBuf>, String> {
    if let Some(path) = tui::selected()? {
        return Ok(Some(path));
    }
    let cli = std::env::current_exe().map_err(|error| error.to_string())?;
    let executable = cli.with_file_name(tui::EXECUTABLE);
    executable
        .try_exists()
        .map(|exists| exists.then_some(executable))
        .map_err(|error| error.to_string())
}

fn offer_install() -> Result<Option<PathBuf>, String> {
    if std::env::var_os("REMUDA_NO_TUI_INSTALL_PROMPT").is_some() || !tui::can_install() {
        return Ok(None);
    }
    eprint!("Install Remuda TUI and open it? [y/N] ");
    io::stderr().flush().map_err(|error| error.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|error| error.to_string())?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Ok(None);
    }
    match tui::install(None) {
        Ok(message) => eprintln!("{message}"),
        Err(error) => {
            eprintln!(
                "remuda: {error}\nUsing the bundled TUI. Retry with `remuda app tui install`."
            );
            return Ok(None);
        }
    }
    tui::selected()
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
