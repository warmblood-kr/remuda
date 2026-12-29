//! Install and select verified Browser releases independently of the node.

use crate::platform::fs::{atomic, lock};

pub mod inventory;
#[cfg(target_os = "macos")]
mod macos;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const EXECUTABLE: &str = if cfg!(windows) {
    "remuda-gui.exe"
} else {
    "remuda-gui"
};

const LEGACY_INDEX_ROOT: &str = "https://warmblood-kr.github.io/remuda";
const LEGACY_RELEASES: &str = "https://github.com/warmblood-kr/remuda/releases/download";
const BROWSER_RELEASES: &str = "https://github.com/warmblood-kr/remuda-browser/releases/download";
const BROWSER_INDEX_ROOT: &str =
    "https://github.com/warmblood-kr/remuda-browser/releases/download/browser-index";
const LEGACY_BUILD: &str = "legacy-build";
const METADATA_LIMIT: u64 = 64 * 1024;
const ASSET_LIMIT: u64 = 256 * 1024 * 1024;

struct App {
    label: &'static str,
    entry_kind: &'static str,
    index: &'static str,
    asset: &'static str,
    executable: &'static str,
    selection: &'static str,
    lock: &'static str,
    tag: &'static str,
    target: fn() -> &'static str,
    legacy_feed: bool,
}

const GUI: App = App {
    label: "Remuda Browser",
    entry_kind: "GUI",
    index: "browser-latest.json",
    asset: "remuda-browser",
    executable: EXECUTABLE,
    selection: "browser-selection.json",
    lock: "browser-update.lock",
    tag: "browser",
    target,
    legacy_feed: true,
};

pub mod tui {
    use super::*;

    pub const EXECUTABLE: &str = if cfg!(windows) {
        "remuda-tui.exe"
    } else {
        "remuda-tui"
    };

    pub(super) const TUI: App = App {
        label: "Remuda TUI",
        entry_kind: "TUI",
        index: "tui-latest.json",
        asset: "remuda-tui",
        executable: EXECUTABLE,
        selection: "tui-selection.json",
        lock: "tui-update.lock",
        tag: "browser-tui",
        target,
        legacy_feed: true,
    };

    pub fn can_install() -> bool {
        !target().is_empty() && store().is_some()
    }

    pub fn selected() -> Result<Option<PathBuf>, String> {
        match store() {
            Some(root) => super::select(&TUI, &root),
            None => Ok(None),
        }
    }

    pub fn install(channel: Option<&str>) -> Result<String, String> {
        let root = store().ok_or("cannot find the user data directory for Remuda TUI")?;
        fs::create_dir_all(root.parent().expect("TUI store has a parent"))
            .map_err(|error| format!("cannot create the Remuda app directory: {error}"))?;
        super::install_app(&TUI, &root, channel)
    }

    pub fn rollback() -> Result<String, String> {
        let root = store().ok_or("cannot find the user data directory for Remuda TUI")?;
        super::rollback_app(&TUI, &root)
    }

    pub(super) fn store() -> Option<PathBuf> {
        super::super::data_home().map(|base| base.join("remuda/apps/tui"))
    }

    fn target() -> &'static str {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
            ("android", "aarch64") => "aarch64-linux-android",
            _ => super::target(),
        }
    }
}

pub mod tray {
    use super::*;

    pub const EXECUTABLE: &str = if cfg!(windows) {
        "remuda-tray.exe"
    } else {
        "remuda-tray"
    };

    pub(super) const TRAY: App = App {
        label: "Remuda Tray",
        entry_kind: "Tray",
        index: "tray-latest.json",
        asset: "remuda-tray",
        executable: EXECUTABLE,
        selection: "tray-selection.json",
        lock: "tray-update.lock",
        tag: "browser-tray",
        target,
        legacy_feed: false,
    };

    pub fn launch_path(cli: &Path) -> Result<Option<PathBuf>, String> {
        if let Some(root) = store() {
            if let Some(path) = super::select(&TRAY, &root)? {
                return Ok(Some(path));
            }
        }
        let sibling = cli.with_file_name(EXECUTABLE);
        check_entry(&TRAY, &sibling, false).map(|present| present.then_some(sibling))
    }

    pub fn install(channel: Option<&str>) -> Result<String, String> {
        let root = store().ok_or("cannot find the user data directory for Remuda Tray")?;
        fs::create_dir_all(root.parent().expect("Tray store has a parent"))
            .map_err(|error| format!("cannot create the Remuda app directory: {error}"))?;
        super::install_app(&TRAY, &root, channel)
    }

    pub fn rollback() -> Result<String, String> {
        let root = store().ok_or("cannot find the user data directory for Remuda Tray")?;
        super::rollback_app(&TRAY, &root)
    }

    pub(super) fn store() -> Option<PathBuf> {
        super::super::data_home().map(|base| base.join("remuda/apps/tray"))
    }
}

#[derive(Deserialize)]
struct Index {
    schema: u8,
    #[serde(default)]
    stable: BTreeMap<String, Release>,
    #[serde(default)]
    nightly: BTreeMap<String, Release>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Release {
    version: String,
    build: String,
    sha256: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Publisher {
    #[default]
    Legacy,
    Browser,
}

impl Publisher {
    fn index_root(self) -> &'static str {
        match self {
            Self::Legacy => LEGACY_INDEX_ROOT,
            Self::Browser => BROWSER_INDEX_ROOT,
        }
    }

    fn releases(self) -> &'static str {
        match self {
            Self::Legacy => LEGACY_RELEASES,
            Self::Browser => BROWSER_RELEASES,
        }
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
struct Installed {
    #[serde(flatten)]
    release: Release,
    channel: String,
    #[serde(default)]
    publisher: Publisher,
}

#[derive(Deserialize, Serialize)]
struct Selection {
    active: Installed,
    previous: Option<Installed>,
}

/// Resolve managed, manually installed, and legacy bundled Browser executables.
pub fn launch_path(exe: &Path, build: &str) -> Result<Option<PathBuf>, String> {
    match selected(exe) {
        Ok(Some(path)) => Ok(Some(path)),
        selection => match manual(exe)? {
            Some(path) => Ok(Some(path)),
            None => {
                selection?;
                bundled(exe, build)
            }
        },
    }
}

fn manual(exe: &Path) -> Result<Option<PathBuf>, String> {
    let sibling = exe.with_file_name(EXECUTABLE);
    match std::fs::symlink_metadata(&sibling) {
        Ok(_) => Ok(Some(sibling)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot inspect {}: {e}", sibling.display())),
    }
}

pub fn selected(cli: &Path) -> Result<Option<PathBuf>, String> {
    let selected = select(&GUI, &store(cli)?)?;
    #[cfg(target_os = "macos")]
    if let Some(path) = &selected {
        if let Some(bundled) = macos::launch_path(&GUI, path)? {
            return Ok(Some(bundled));
        }
    }
    Ok(selected)
}

fn select(app: &App, root: &Path) -> Result<Option<PathBuf>, String> {
    read_selection(app, root)?
        .map(|state| {
            build_slot(app, root, &state.active.release.build, false)?
                .ok_or_else(|| format!("the selected {} executable is missing", app.label))
        })
        .transpose()
}

pub fn bundled(cli: &Path, build: &str) -> Result<Option<PathBuf>, String> {
    let root = store(cli)?;
    if let Some(path) = build_slot(&GUI, &root, build, false)? {
        return Ok(Some(path));
    }
    let retained = root.join(LEGACY_BUILD);
    if !check_entry(&GUI, &retained, false)? {
        return Ok(None);
    }
    let mut build = String::new();
    fs::File::open(retained)
        .and_then(|file| file.take(201).read_to_string(&mut build))
        .map_err(|error| format!("cannot read retained Browser build: {error}"))?;
    build_slot(&GUI, &root, &build, false)
}

/// Preserve the previously installed CLI's known GUI slot before a CLI update.
pub fn retain_bundle(cli: &Path) -> Result<(), String> {
    let root = store(cli)?;
    if !check_entry(&GUI, &root, true)? {
        return Ok(());
    }
    let output = crate::platform::process::run_sync(
        vec![cli.to_string_lossy().into_owned(), "--version".into()],
        None,
        2.0,
        None,
        None,
    )
    .map_err(|error| error.to_string())?;
    if output.code != 0 || output.timed_out {
        return Err("cannot read the installed CLI build".into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let build = stdout
        .trim()
        .strip_prefix("remuda ")
        .ok_or("invalid installed CLI version")?;
    if build_slot(&GUI, &root, build, false)?.is_some() {
        atomic::write_atomic(&root.join(LEGACY_BUILD), build.as_bytes(), 0o600)
            .map_err(|error| format!("cannot retain the bundled Browser: {error}"))?;
    }
    Ok(())
}

pub fn install(cli: &Path, channel: Option<&str>) -> Result<String, String> {
    install_app(&GUI, &store(cli)?, channel)
}

fn install_app(app: &App, root: &Path, channel: Option<&str>) -> Result<String, String> {
    let _lock = update_lock(app, root)?;
    let old = read_selection(app, root)?;
    let channel = channel.map(str::to_owned).unwrap_or_else(|| {
        old.as_ref()
            .map(|state| state.active.channel.clone())
            .unwrap_or_else(super::channel)
    });
    let active_publisher = old
        .as_ref()
        .map_or(Publisher::Legacy, |state| state.active.publisher);
    let (release, publisher) = latest(app, &channel, active_publisher)?;
    let candidate = Installed {
        release,
        channel,
        publisher,
    };
    if let Some(state) = &old {
        check_version(&state.active, &candidate)?;
    }
    install_slot(app, root, &candidate)?;
    super::update_progress::report("installing");
    #[cfg(target_os = "macos")]
    if app.tag == GUI.tag {
        let path = build_slot(app, root, &candidate.release.build, false)?
            .ok_or("the installed Browser executable is missing")?;
        macos::prepare(app, &path)?;
    }
    let message = format!(
        "{} {} ({})",
        app.label, candidate.release.version, candidate.channel
    );
    if old.as_ref().is_some_and(|state| state.active == candidate) {
        return Ok(format!("{message} is already installed"));
    }
    write_selection(
        app,
        root,
        &Selection {
            active: candidate,
            previous: old.map(|state| state.active),
        },
    )?;
    Ok(format!("Installed {message}"))
}

pub fn rollback(cli: &Path) -> Result<String, String> {
    rollback_app(&GUI, &store(cli)?)
}

fn rollback_app(app: &App, root: &Path) -> Result<String, String> {
    if !check_entry(app, root, true)? {
        return Err(format!("no independently installed {}", app.label));
    }
    let _lock = update_lock(app, root)?;
    let Selection { active, previous } = read_selection(app, root)?
        .ok_or_else(|| format!("no independently installed {}", app.label))?;
    let previous = previous.ok_or_else(|| format!("no previous {} release", app.label))?;
    let path = build_slot(app, root, &previous.release.build, false)?
        .ok_or_else(|| format!("the previous {} executable is missing", app.label))?;
    verify_slot(app, &path, &previous.release)?;
    let version = previous.release.version.clone();
    write_selection(
        app,
        root,
        &Selection {
            active: previous,
            previous: Some(active),
        },
    )?;
    Ok(format!("Rolled back {} to {version}", app.label))
}

fn store(cli: &Path) -> Result<PathBuf, String> {
    let parent = cli.parent().ok_or("CLI has no parent directory")?;
    Ok(parent
        .canonicalize()
        .map_err(|error| format!("cannot resolve CLI directory: {error}"))?
        .join(".remuda-gui"))
}

fn check_entry(app: &App, path: &Path, directory: bool) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let kind = metadata.file_type();
            #[cfg(windows)]
            let linked = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let linked = kind.is_symlink();
            if linked
                || (if directory {
                    !kind.is_dir()
                } else {
                    !kind.is_file()
                })
            {
                return Err(format!(
                    "invalid managed {} entry: {}",
                    app.entry_kind,
                    path.display()
                ));
            }
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

fn ensure_directory(app: &App, path: &Path) -> Result<(), String> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            match check_entry(app, path, true) {
                Ok(true) => Ok(()),
                Ok(false) => Err(format!("directory disappeared: {}", path.display())),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(format!("cannot create {}: {error}", path.display())),
    }
}

fn valid_build(build: &str) -> bool {
    !build.is_empty()
        && build.len() <= 200
        && build
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn build_slot(
    app: &App,
    root: &Path,
    build: &str,
    create: bool,
) -> Result<Option<PathBuf>, String> {
    if !valid_build(build) {
        return Err("invalid build identifier".into());
    }
    let builds = root.join("builds");
    let slot = builds.join(format!("build-{build}"));
    for directory in [root, &builds, &slot] {
        if create {
            ensure_directory(app, directory)?;
        } else if !check_entry(app, directory, true)? {
            return Ok(None);
        }
    }
    let path = slot.join(app.executable);
    let exists = check_entry(app, &path, false)?;
    Ok((create || exists).then_some(path))
}

fn update_lock(app: &App, root: &Path) -> Result<fs::File, String> {
    ensure_directory(app, root)?;
    match lock::acquire(&root.join(app.lock), &lock::info_line(app.tag))
        .map_err(|error| format!("cannot lock app installation: {error}"))?
    {
        lock::Outcome::Acquired(file) => Ok(file),
        lock::Outcome::Held(_) => Err("another app update is running; retry shortly".into()),
    }
}

fn read_selection(app: &App, root: &Path) -> Result<Option<Selection>, String> {
    let path = root.join(app.selection);
    if !check_entry(app, root, true)? || !check_entry(app, &path, false)? {
        return Ok(None);
    }
    let bytes = fs::File::open(path)
        .and_then(|file| {
            let mut bytes = Vec::new();
            file.take(METADATA_LIMIT + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .map_err(|error| format!("cannot read app selection: {error}"))?;
    let state: Selection = from_metadata(&bytes)?;
    for entry in [Some(&state.active), state.previous.as_ref()]
        .into_iter()
        .flatten()
    {
        if !super::is_channel(&entry.channel) || !valid_release(&entry.release) {
            return Err("invalid app selection".into());
        }
    }
    Ok(Some(state))
}

fn write_selection(app: &App, root: &Path, selection: &Selection) -> Result<(), String> {
    let bytes = serde_json::to_vec(selection).map_err(|error| error.to_string())?;
    atomic::write_atomic(&root.join(app.selection), &bytes, 0o600)
        .map_err(|error| format!("cannot select Browser release: {error}"))
}

fn from_metadata<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    if bytes.len() as u64 > METADATA_LIMIT {
        return Err("app release metadata exceeds its size limit".into());
    }
    serde_json::from_slice(bytes).map_err(|error| format!("invalid app release metadata: {error}"))
}

fn target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        _ => "",
    }
}

fn latest(app: &App, channel: &str, active: Publisher) -> Result<(Release, Publisher), String> {
    let target = (app.target)();
    if target.is_empty() {
        return Err(format!("no {} releases for this platform", app.label));
    }
    let allow_legacy = app.legacy_feed && active == Publisher::Legacy;
    let wait = if allow_legacy { 8 } else { 120 };
    match download_index(app, Publisher::Browser, Duration::from_secs(wait)) {
        Ok(bytes) => {
            let index = decode_index(&bytes)?;
            if let Some(release) = index.release(channel, target)? {
                return Ok((release.clone(), Publisher::Browser));
            }
        }
        Err(error) if !allow_legacy => return Err(error),
        Err(_) => {}
    }
    // Existing installations can stay on the retained feed until Browser
    // publishes this target. An adopted Browser slot stays on that publisher.
    if allow_legacy {
        let bytes = download_index(app, Publisher::Legacy, Duration::from_secs(112))?;
        let index = decode_index(&bytes)?;
        if let Some(release) = index.release(channel, target)? {
            return Ok((release.clone(), Publisher::Legacy));
        }
    }
    Err(format!("no {channel} {} release for {target}", app.label))
}

fn download_index(app: &App, publisher: Publisher, timeout: Duration) -> Result<Vec<u8>, String> {
    let index_url = format!("{}/{}", publisher.index_root(), app.index);
    super::download::https(&index_url, METADATA_LIMIT, timeout, None)
}

fn decode_index(bytes: &[u8]) -> Result<Index, String> {
    let index: Index = from_metadata(bytes)?;
    if index.schema != 1 {
        return Err("unsupported app release index schema".into());
    }
    Ok(index)
}

fn read_index(app: &App, timeout: Duration) -> Result<Index, String> {
    if !app.legacy_feed {
        return decode_index(&download_index(app, Publisher::Browser, timeout)?);
    }
    let modern = download_index(app, Publisher::Browser, timeout / 2);
    let legacy = || download_index(app, Publisher::Legacy, timeout / 2);
    match modern {
        Ok(bytes) => {
            let mut index = decode_index(&bytes)?;
            // Inventory can show both channels during the transition. The
            // installer still selects one publisher for index and asset.
            if let Ok(old) = legacy().and_then(|bytes| decode_index(&bytes)) {
                for (target, entry) in old.stable {
                    index.stable.entry(target).or_insert(entry);
                }
                for (target, entry) in old.nightly {
                    index.nightly.entry(target).or_insert(entry);
                }
            }
            Ok(index)
        }
        Err(_) => decode_index(&legacy()?),
    }
}

impl Index {
    fn release(&self, channel: &str, target: &str) -> Result<Option<&Release>, String> {
        let releases = match channel {
            "stable" => &self.stable,
            "nightly" => &self.nightly,
            _ => return Err("unknown app channel; choose stable or nightly".into()),
        };
        let release = releases.get(target);
        if release.is_some_and(|release| !valid_release(release)) {
            return Err("invalid app release entry".into());
        }
        Ok(release)
    }
}

fn valid_release(release: &Release) -> bool {
    let mut version = release.version.splitn(2, '-');
    let mut base = version.next().unwrap_or_default().split('.');
    let triple = (0..3).all(|_| {
        base.next().is_some_and(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u64>().is_ok()
        })
    }) && base.next().is_none();
    let prerelease = version.next().is_none_or(|suffix| {
        !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    });
    triple
        && prerelease
        && valid_build(&release.build)
        && release
            .build
            .strip_prefix(&release.version)
            .is_some_and(|suffix| suffix.starts_with('+') && suffix.len() > 1)
        && release.sha256.len() == 64
        && release
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check_version(current: &Installed, candidate: &Installed) -> Result<(), String> {
    if candidate.release.version == current.release.version && candidate.release != current.release
    {
        return Err("app release index changed an existing version".into());
    }
    if current.channel == candidate.channel
        && super::is_newer(&current.release.version, &candidate.release.version)
    {
        return Err("the app release index is older than the installed release".into());
    }
    Ok(())
}

fn install_slot(app: &App, root: &Path, candidate: &Installed) -> Result<(), String> {
    let release = &candidate.release;
    if let Some(path) = build_slot(app, root, &release.build, false)? {
        super::update_progress::report("verifying");
        return verify_slot(app, &path, release);
    }
    let version = &release.version;
    let target = (app.target)();
    let suffix = std::env::consts::EXE_SUFFIX;
    let tag = if candidate.channel == "stable" {
        format!("{}-v{version}", app.tag)
    } else {
        format!("{}-{version}", app.tag)
    };
    let releases = candidate.publisher.releases();
    let url = format!("{releases}/{tag}/{}-{target}{suffix}", app.asset);
    let bytes = super::download::package(&url, ASSET_LIMIT, Duration::from_secs(120), None)?;
    super::update_progress::report("verifying");
    verify_digest(app, Sha256::digest(&bytes), release)?;
    let path = build_slot(app, root, &release.build, true)?.expect("create yields a slot");
    if check_entry(app, &path, false)? {
        return verify_slot(app, &path, release);
    }
    super::update_progress::report("installing");
    atomic::write_atomic(&path, &bytes, 0o755)
        .map_err(|error| format!("cannot install app executable: {error}"))
}

fn verify_slot(app: &App, path: &Path, release: &Release) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hash = Sha256::new();
    let size = io::copy(&mut file.take(ASSET_LIMIT + 1), &mut hash)
        .map_err(|error| format!("cannot verify app executable: {error}"))?;
    if size == 0 || size > ASSET_LIMIT {
        return Err("installed app executable has an invalid size".into());
    }
    verify_digest(app, hash.finalize(), release)
}

fn verify_digest(
    app: &App,
    digest: impl std::fmt::LowerHex,
    release: &Release,
) -> Result<(), String> {
    if format!("{digest:x}") != release.sha256 {
        return Err(format!(
            "{} executable checksum does not match its release",
            app.label
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod launch_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn matching_build_rollback_and_invalid_keys() {
        let root =
            std::env::temp_dir().join(format!("remuda-managed-select-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let exe = root.join("remuda");
        let path = |build| {
            root.join(".remuda-gui/builds")
                .join(format!("build-{build}/remuda-gui"))
        };
        for build in ["one", "two"] {
            let file = path(build);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, build).unwrap();
        }
        for build in ["one", "two", "one"] {
            assert_eq!(
                launch_path(&exe, build).unwrap().unwrap(),
                path(build).canonicalize().unwrap()
            );
        }
        assert!(launch_path(&exe, "missing").unwrap().is_none());
        for invalid in ["", "../escape", "/absolute", "white space", "é"] {
            assert!(launch_path(&exe, invalid).is_err());
        }
        assert!(launch_path(&exe, &"a".repeat(201)).is_err());
        let sibling = root.join("remuda-gui");
        symlink(root.join("not-installed"), &sibling).unwrap();
        assert_eq!(launch_path(&exe, "../escape").unwrap(), Some(sibling));
        std::fs::remove_dir_all(root).unwrap();
    }
}
