//! The native desktop tray is a client of the local Node and the installed Browser.
//! The launcher lives in the CLI so Node-only desktop installations can use it.
use crate::cluster::operator::pairing::PairedInvitation;
use crate::daemon;
use crate::distribution::{self, browser, BUILD_VERSION, TRAY_CLI_ENV};
use crate::platform::fs::lock::{self, Outcome};
use crate::workspace::onboarding::{self, LocalNode, UpdateStatus};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, Once,
};
use std::time::Duration;

pub use crate::distribution::tray_login as login;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
use macos as native;
#[cfg(windows)]
use windows as native;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Action {
    Open = 1,
    Connect,
    Status,
    Start,
    Stop,
    Invite,
    UpgradeNode,
    Updates,
    UpgradeBrowser,
    EnableLogin,
    DisableLogin,
    About,
    Quit,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open Remuda",
            Self::Connect => "Connect to another device…",
            Self::Status => "Node status…",
            Self::Start => "Start Node",
            Self::Stop => "Stop Node…",
            Self::Invite => "Invite Remuda Browser…",
            Self::UpgradeNode => "Update Node…",
            Self::Updates if updates_available() => "Updates available…",
            Self::Updates => "Updates…",
            Self::UpgradeBrowser => "Update Browser",
            Self::EnableLogin => "Start tray at login",
            Self::DisableLogin => "Remove tray login registration",
            Self::About => "About Remuda",
            Self::Quit => "Quit Tray",
        }
    }

    #[cfg(windows)]
    fn from_id(id: usize) -> Option<Self> {
        ACTIONS
            .iter()
            .copied()
            .find(|action| *action as usize == id)
    }
}

const ACTIONS: &[Action] = &[
    Action::Open,
    Action::Connect,
    Action::Status,
    Action::Start,
    Action::Stop,
    Action::Invite,
    Action::UpgradeNode,
    Action::Updates,
    Action::UpgradeBrowser,
    Action::EnableLogin,
    Action::DisableLogin,
    Action::About,
    Action::Quit,
];

#[derive(Clone, Copy, Default)]
struct Components {
    browser: bool,
    managed: bool,
    node: bool,
    running: bool,
    can_start: bool,
    login: Option<bool>,
}

impl Components {
    fn shows(self, action: Action) -> bool {
        match action {
            Action::Open | Action::Connect => self.browser,
            Action::Updates | Action::UpgradeBrowser => self.browser && self.managed,
            Action::Status | Action::UpgradeNode => self.node,
            Action::Start => self.can_start,
            Action::Stop | Action::Invite => self.running,
            Action::EnableLogin => self.login == Some(false),
            Action::DisableLogin => self.login == Some(true),
            Action::About | Action::Quit => true,
        }
    }
}

#[derive(Clone)]
struct Installation {
    cli: Option<PathBuf>,
    standalone_browser: Option<PathBuf>,
}

impl Installation {
    fn browser(&self) -> Option<PathBuf> {
        self.cli
            .as_deref()
            .and_then(|cli| browser::launch_path(cli, BUILD_VERSION).ok().flatten())
            .filter(|path| path.is_file())
            .or_else(|| self.standalone_browser.clone())
    }

    fn components(&self) -> Components {
        let cli = self.cli.as_deref();
        let installed = cli.is_some_and(|cli| {
            daemon::executable::companion(cli).is_ok_and(|path| path.is_some())
                || cli
                    .with_file_name(if cfg!(windows) {
                        "remuda-session-host.exe"
                    } else {
                        "remuda-session-host"
                    })
                    .is_file()
        });
        let status = onboarding::local_node(&daemon::socket_path("default"), cli);
        let running = cli.is_some() && matches!(status, LocalNode::Running(_));
        Components {
            browser: self.browser().is_some(),
            managed: cli.is_some(),
            node: installed || running,
            running,
            can_start: installed && matches!(status, LocalNode::Stopped),
            login: cli.and_then(|cli| login::status(cli).ok()),
        }
    }

    fn open_browser(&self, args: &[&str]) -> Result<(), String> {
        let gui = self
            .browser()
            .ok_or("The Remuda Browser is not installed.")?;
        let mut command = background_command(&gui);
        command.args(args);
        if let Some(cli) = &self.cli {
            command.env(TRAY_CLI_ENV, cli);
        }
        launch(command)
    }

    fn cli(&self) -> Result<&Path, String> {
        self.cli
            .as_deref()
            .ok_or_else(|| "The Remuda CLI is not installed.".into())
    }

    fn command(&self, args: &[&str]) -> Result<std::process::Output, String> {
        let cli = self.cli()?;
        let mut command = background_command(cli);
        command.args(args);
        if let Some(directory) = cli.parent() {
            command.env("REMUDA_INSTALL_DIR", directory);
        }
        let output = command.output().map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(output)
        } else {
            let details = output_text(&output);
            Err(if details.is_empty() {
                format!("Remuda exited with {}", output.status)
            } else {
                details
            })
        }
    }
}

struct Notice {
    title: &'static str,
    text: String,
    warning: bool,
    copy: Option<String>,
}

struct Tray {
    installation: Installation,
    components: Arc<Mutex<Components>>,
    notices: mpsc::Receiver<Notice>,
    sender: mpsc::Sender<Notice>,
    busy: Arc<AtomicBool>,
}

impl Tray {
    fn new(installation: Installation) -> Self {
        let components = Arc::new(Mutex::new(installation.components()));
        let reader = installation.clone();
        let state = Arc::clone(&components);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            let snapshot = reader.components();
            *state.lock().expect("tray component state") = snapshot;
        });
        if let Some(cli) = installation.cli.as_deref() {
            watch_updates(cli);
        }
        let (sender, notices) = mpsc::channel();
        Self {
            installation,
            components,
            notices,
            sender,
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    fn components(&self) -> Components {
        *self.components.lock().expect("tray component state")
    }

    fn show_notices(&self) {
        while let Ok(notice) = self.notices.try_recv() {
            native::show_notice(&notice);
        }
    }

    fn dispatch(&self, action: Action) {
        if !self.components().shows(action) {
            return;
        }
        if action == Action::Stop
            && !native::confirm_stop("Stop the local Node? This ends its running sessions.")
        {
            return;
        }
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let busy = Arc::clone(&self.busy);
        let installation = self.installation.clone();
        let state = Arc::clone(&self.components);
        let notices = self.sender.clone();
        std::thread::spawn(move || {
            let notice = perform(&installation, action).unwrap_or_else(|text| {
                Some(Notice {
                    title: "Remuda",
                    text,
                    warning: true,
                    copy: None,
                })
            });
            if let Some(notice) = notice {
                let _ = notices.send(notice);
            }
            let snapshot = installation.components();
            *state.lock().expect("tray component state") = snapshot;
            busy.store(false, Ordering::Release);
        });
    }
}

fn perform(installation: &Installation, action: Action) -> Result<Option<Notice>, String> {
    let (title, text) = match action {
        Action::Open => return installation.open_browser(&[]).map(|()| None),
        Action::Connect => {
            return installation
                .open_browser(&["--browser-picker"])
                .map(|()| None)
        }
        Action::Updates => return installation.open_browser(&["--updates"]).map(|()| None),
        Action::Start => (
            "Start Node",
            output_text(&installation.command(&["daemon", "start"])?),
        ),
        Action::Stop => (
            "Stop Node",
            output_text(&installation.command(&["stop", "--force"])?),
        ),
        Action::UpgradeNode => (
            "Update Node",
            output_text(&installation.command(&["daemon", "upgrade"])?),
        ),
        Action::UpgradeBrowser => {
            let output = installation.command(&["app", "browser", "upgrade"])?;
            installation.open_browser(&[])?;
            ("Update Browser", output_text(&output))
        }
        Action::Status => (
            "Node status",
            output_text(&installation.command(&["doctor"])?),
        ),
        Action::Invite if installation.browser().is_some() => {
            return installation
                .open_browser(&["--browser-invite"])
                .map(|()| None)
        }
        Action::Invite => {
            let output = installation.command(&["cluster", "invite", "--owner"])?;
            let encoded = std::str::from_utf8(&output.stdout)
                .map_err(|_| "The Node returned an invalid invitation.")?;
            let invitation = PairedInvitation::decode(encoded.trim())
                .map_err(|_| "The Node returned an invalid invitation.")?;
            let link = invitation
                .browser_link()
                .map_err(|error| error.to_string())?;
            return Ok(Some(Notice {
                title: "Invite Remuda Browser",
                text: "Copy the pairing link and open it on the device you want to pair.".into(),
                warning: false,
                copy: Some(link.as_str().into()),
            }));
        }
        Action::EnableLogin | Action::DisableLogin => {
            login::set(installation.cli()?, action == Action::EnableLogin)
                .map_err(|error| error.to_string())?;
            return Ok(None);
        }
        Action::About => {
            let status = onboarding::local_node(
                &daemon::socket_path("default"),
                installation.cli.as_deref(),
            );
            let cli = installation
                .command(&["--version"])
                .ok()
                .map(|output| output_text(&output))
                .unwrap_or_else(|| "Unavailable".into());
            let details = format!(
                "Running tray: {BUILD_VERSION}\nInstalled CLI: {cli}\nRunning daemon (default): {}\nUpdate channel: {}",
                status.description(), distribution::channel(),
            );
            if installation.browser().is_some() {
                return installation
                    .open_browser(&["--tray-about", &details])
                    .map(|()| None);
            }
            ("About Remuda", details)
        }
        Action::Quit => return Ok(None),
    };
    let text = if text.is_empty() {
        "Completed.".into()
    } else {
        text
    };
    Ok(Some(Notice {
        title,
        copy: Some(text.clone()),
        text,
        warning: false,
    }))
}

fn output_text(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

static UPDATE_AVAILABLE: AtomicBool = AtomicBool::new(false);

pub fn watch_updates(cli: &Path) {
    static WATCH: Once = Once::new();
    let installation = Installation {
        cli: Some(cli.into()),
        standalone_browser: None,
    };
    WATCH.call_once(|| {
        std::thread::spawn(move || loop {
            let available = installation
                .command(&["upgrade", "--status-json"])
                .ok()
                .and_then(|output| serde_json::from_slice::<UpdateStatus>(&output.stdout).ok())
                .is_some_and(|status| {
                    status
                        .components
                        .iter()
                        .any(|row| row.upgrade_args().is_some())
                });
            UPDATE_AVAILABLE.store(available, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(30 * 60));
        });
    });
}

pub fn updates_available() -> bool {
    UPDATE_AVAILABLE.load(Ordering::Relaxed)
}

/// Report a desktop error when a Browser window could not be opened.
pub fn show_error(title: &'static str, message: String) {
    native::show_notice(&Notice {
        title,
        text: message,
        warning: true,
        copy: None,
    });
}

/// Run on the desktop main thread. An older CLI may still invoke Browser --tray.
pub fn run(cli: Option<&Path>, standalone_browser: Option<PathBuf>) -> io::Result<()> {
    let runtime = lock_directory()?;
    std::fs::create_dir_all(&runtime)?;
    let _lock = match lock::acquire(&runtime.join("remuda-tray.lock"), &lock::info_line("tray"))? {
        Outcome::Acquired(lock) => lock,
        Outcome::Held(_) => return Ok(()),
    };
    native::run(Tray::new(Installation {
        cli: cli.map(Path::to_path_buf),
        standalone_browser,
    }))
}

/// Start the same tray for every desktop installation, without a Browser process.
pub fn spawn(cli: &Path) -> Result<(), String> {
    let mut process = background_command(cli);
    process
        .args(["tray", "--foreground"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and takes no references.
        unsafe {
            process.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    process
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn background_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn launch(mut command: Command) -> Result<(), String> {
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(target_os = "macos")]
fn lock_directory() -> io::Result<PathBuf> {
    Ok(crate::connection::ipc::runtime_dir())
}

#[cfg(windows)]
fn lock_directory() -> io::Result<PathBuf> {
    // Match the legacy Browser tray lock, including on CLI/Browser version skew.
    let absolute = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_DATA_HOME")
        .or_else(|| absolute("LOCALAPPDATA"))
        .or_else(|| absolute("USERPROFILE").map(|profile| profile.join("AppData/Local")))
        .map(|base| base.join("remuda/tray"))
        .ok_or_else(|| io::Error::other("cannot find the Windows user data directory"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_tray_exposes_only_the_installed_roles() {
        let node = Components {
            node: true,
            running: true,
            ..Components::default()
        };
        assert!(node.shows(Action::Status));
        assert!(node.shows(Action::Invite));
        assert!(node.shows(Action::UpgradeNode));
        assert!(!node.shows(Action::Open));
        assert!(!node.shows(Action::UpgradeBrowser));
        assert!(!node.shows(Action::Start));
        assert!(node.shows(Action::Stop));

        let browser = Components {
            browser: true,
            managed: true,
            ..Components::default()
        };
        assert!(browser.shows(Action::Open));
        assert!(browser.shows(Action::Connect));
        assert!(browser.shows(Action::UpgradeBrowser));
        assert!(!browser.shows(Action::Status));
        assert!(!browser.shows(Action::Stop));
        let portable = Components {
            managed: false,
            ..browser
        };
        assert!(portable.shows(Action::Connect));
        assert!(!portable.shows(Action::UpgradeBrowser));

        let desktop = Components {
            browser: true,
            node: true,
            can_start: true,
            ..Components::default()
        };
        assert!(desktop.shows(Action::Start));
        assert!(desktop.shows(Action::Connect));
        assert!(!desktop.shows(Action::Invite));
        assert!(desktop.shows(Action::Quit));
    }
}
