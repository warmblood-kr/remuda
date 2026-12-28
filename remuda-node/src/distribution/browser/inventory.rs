//! Read the installed Browser selection and its release index without launching it.

use super::{build_slot, bundled, read_index, read_selection, store, tray, tui, App, GUI};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub enum Installation {
    NotInstalled,
    Installed(String),
    Manual,
    Unreadable,
}

pub enum Latest {
    Published(String),
    NotPublished,
    Unavailable,
    Unsupported,
}

impl Latest {
    pub fn label(&self) -> &str {
        match self {
            Self::Published(version) => version,
            Self::NotPublished => "not published",
            Self::Unavailable => "unavailable",
            Self::Unsupported => "unsupported platform",
        }
    }
}

pub struct Entry {
    pub name: &'static str,
    pub installation: Installation,
    pub channel: String,
    pub stable: Latest,
    pub nightly: Latest,
}

impl Entry {
    pub fn preferred(&self) -> &Latest {
        if self.channel == "nightly" {
            &self.nightly
        } else {
            &self.stable
        }
    }
}

pub fn entries(cli: &Path) -> [Entry; 3] {
    std::thread::scope(|scope| {
        let gui = scope.spawn(|| entry(&GUI, "browser", cli, store(cli).ok()));
        let tui = scope.spawn(|| entry(&tui::TUI, "tui", cli, tui::store()));
        let tray = entry(&tray::TRAY, "tray", cli, tray::store());
        [
            gui.join().expect("Browser inventory worker"),
            tui.join().expect("TUI inventory worker"),
            tray,
        ]
    })
}

fn entry(app: &App, name: &'static str, cli: &Path, root: Option<PathBuf>) -> Entry {
    let selection = root
        .as_deref()
        .map_or(Ok(None), |root| read_selection(app, root));
    let channel = selection
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map(|state| state.active.channel.clone())
        .unwrap_or_else(crate::distribution::channel);
    let installation = match (&selection, root.as_deref()) {
        (Ok(Some(state)), Some(root))
            if matches!(
                build_slot(app, root, &state.active.release.build, false),
                Ok(Some(_))
            ) =>
        {
            Installation::Installed(state.active.release.version.clone())
        }
        _ if cli.with_file_name(app.executable).is_file() => Installation::Manual,
        (Ok(None), _) if name == "browser" => bundled_gui(cli),
        (Ok(None), _) => Installation::NotInstalled,
        _ => Installation::Unreadable,
    };
    let target = (app.target)();
    let (stable, nightly) = if target.is_empty() {
        (Latest::Unsupported, Latest::Unsupported)
    } else if let Ok(index) = read_index(app, Duration::from_secs(3)) {
        let latest = |channel| match index.release(channel, target) {
            Ok(Some(release)) => Latest::Published(release.version.clone()),
            Ok(None) => Latest::NotPublished,
            Err(_) => Latest::Unavailable,
        };
        (latest("stable"), latest("nightly"))
    } else {
        (Latest::Unavailable, Latest::Unavailable)
    };
    Entry {
        name,
        installation,
        channel,
        stable,
        nightly,
    }
}

fn bundled_gui(cli: &Path) -> Installation {
    match bundled(cli, crate::distribution::BUILD_VERSION) {
        Ok(Some(path)) => path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("build-"))
            .and_then(|build| build.split_once('+'))
            .map_or(Installation::Manual, |(version, _)| {
                Installation::Installed(version.to_owned())
            }),
        Ok(None) => Installation::NotInstalled,
        Err(_) => Installation::Unreadable,
    }
}
