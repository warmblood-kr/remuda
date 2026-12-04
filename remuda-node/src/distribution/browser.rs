//! Install and select verified Browser releases independently of the node.

use crate::platform::fs::{atomic, lock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const EXECUTABLE: &str = if cfg!(windows) {
    "remuda-gui.exe"
} else {
    "remuda-gui"
};

const INDEX: &str = "https://warmblood-kr.github.io/remuda/browser-latest.json";
const RELEASES: &str = "https://github.com/warmblood-kr/remuda/releases/download";
const SELECTION: &str = "browser-selection.json";
const LEGACY_BUILD: &str = "legacy-build";
const METADATA_LIMIT: u64 = 64 * 1024;
const ASSET_LIMIT: u64 = 256 * 1024 * 1024;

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

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
struct Installed {
    #[serde(flatten)]
    release: Release,
    channel: String,
}

#[derive(Deserialize, Serialize)]
struct Selection {
    active: Installed,
    previous: Option<Installed>,
}

pub fn selected(cli: &Path) -> Result<Option<PathBuf>, String> {
    let root = store(cli)?;
    read_selection(&root)?
        .map(|state| {
            build_slot(&root, &state.active.release.build, false)?
                .ok_or_else(|| "the selected Browser executable is missing".to_owned())
        })
        .transpose()
}

pub fn bundled(cli: &Path, build: &str) -> Result<Option<PathBuf>, String> {
    let root = store(cli)?;
    if let Some(path) = build_slot(&root, build, false)? {
        return Ok(Some(path));
    }
    let retained = root.join(LEGACY_BUILD);
    if !check_entry(&retained, false)? {
        return Ok(None);
    }
    let mut build = String::new();
    fs::File::open(retained)
        .and_then(|file| file.take(201).read_to_string(&mut build))
        .map_err(|error| format!("cannot read retained Browser build: {error}"))?;
    build_slot(&root, &build, false)
}

/// Preserve the previously installed CLI's known GUI slot before a CLI update.
pub fn retain_bundle(cli: &Path) -> Result<(), String> {
    let root = store(cli)?;
    if !check_entry(&root, true)? {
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
    if build_slot(&root, build, false)?.is_some() {
        atomic::write_atomic(&root.join(LEGACY_BUILD), build.as_bytes(), 0o600)
            .map_err(|error| format!("cannot retain the bundled Browser: {error}"))?;
    }
    Ok(())
}

pub fn install(cli: &Path, channel: Option<&str>) -> Result<String, String> {
    let root = store(cli)?;
    let _lock = update_lock(&root)?;
    let old = read_selection(&root)?;
    let channel = channel.map(str::to_owned).unwrap_or_else(|| {
        old.as_ref()
            .map(|state| state.active.channel.clone())
            .unwrap_or_else(super::channel)
    });
    let release = latest(&channel)?;
    let candidate = Installed { release, channel };
    if let Some(state) = &old {
        check_version(&state.active, &candidate)?;
    }
    install_slot(&root, &candidate)?;
    let message = format!(
        "Remuda Browser {} ({})",
        candidate.release.version, candidate.channel
    );
    if old.as_ref().is_some_and(|state| state.active == candidate) {
        return Ok(format!("{message} is already installed"));
    }
    write_selection(
        &root,
        &Selection {
            active: candidate,
            previous: old.map(|state| state.active),
        },
    )?;
    Ok(format!("Installed {message}"))
}

pub fn rollback(cli: &Path) -> Result<String, String> {
    let root = store(cli)?;
    let _lock = update_lock(&root)?;
    let Selection { active, previous } =
        read_selection(&root)?.ok_or("no independently installed Browser")?;
    let previous = previous.ok_or("no previous Browser release")?;
    let path = build_slot(&root, &previous.release.build, false)?
        .ok_or("the previous Browser executable is missing")?;
    verify_slot(&path, &previous.release)?;
    let version = previous.release.version.clone();
    write_selection(
        &root,
        &Selection {
            active: previous,
            previous: Some(active),
        },
    )?;
    Ok(format!("Rolled back Remuda Browser to {version}"))
}

fn store(cli: &Path) -> Result<PathBuf, String> {
    let parent = cli.parent().ok_or("CLI has no parent directory")?;
    Ok(parent
        .canonicalize()
        .map_err(|error| format!("cannot resolve CLI directory: {error}"))?
        .join(".remuda-gui"))
}

fn check_entry(path: &Path, directory: bool) -> Result<bool, String> {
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
                return Err(format!("invalid managed GUI entry: {}", path.display()));
            }
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => match check_entry(path, true)
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("directory disappeared: {}", path.display())),
            Err(error) => Err(error),
        },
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

fn build_slot(root: &Path, build: &str, create: bool) -> Result<Option<PathBuf>, String> {
    if !valid_build(build) {
        return Err("invalid build identifier".into());
    }
    let builds = root.join("builds");
    let slot = builds.join(format!("build-{build}"));
    for directory in [root, &builds, &slot] {
        if create {
            ensure_directory(directory)?;
        } else if !check_entry(directory, true)? {
            return Ok(None);
        }
    }
    let path = slot.join(EXECUTABLE);
    let exists = check_entry(&path, false)?;
    Ok((create || exists).then_some(path))
}

fn update_lock(root: &Path) -> Result<fs::File, String> {
    ensure_directory(root)?;
    match lock::acquire(
        &root.join("browser-update.lock"),
        &lock::info_line("browser"),
    )
    .map_err(|error| format!("cannot lock Browser installation: {error}"))?
    {
        lock::Outcome::Acquired(file) => Ok(file),
        lock::Outcome::Held(_) => Err("another Browser update is running; retry shortly".into()),
    }
}

fn read_selection(root: &Path) -> Result<Option<Selection>, String> {
    let path = root.join(SELECTION);
    if !check_entry(root, true)? || !check_entry(&path, false)? {
        return Ok(None);
    }
    let bytes = fs::File::open(path)
        .and_then(|file| {
            let mut bytes = Vec::new();
            file.take(METADATA_LIMIT + 1).read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .map_err(|error| format!("cannot read Browser selection: {error}"))?;
    let state: Selection = from_metadata(&bytes)?;
    for entry in [Some(&state.active), state.previous.as_ref()]
        .into_iter()
        .flatten()
    {
        if !super::is_channel(&entry.channel) || !valid_release(&entry.release) {
            return Err("invalid Browser selection".into());
        }
    }
    Ok(Some(state))
}

fn write_selection(root: &Path, selection: &Selection) -> Result<(), String> {
    let bytes = serde_json::to_vec(selection).map_err(|error| error.to_string())?;
    atomic::write_atomic(&root.join(SELECTION), &bytes, 0o600)
        .map_err(|error| format!("cannot select Browser release: {error}"))
}

fn from_metadata<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    if bytes.len() as u64 > METADATA_LIMIT {
        return Err("Browser release metadata exceeds its size limit".into());
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format!("invalid Browser release metadata: {error}"))
}

fn target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        _ => "",
    }
}

fn latest(channel: &str) -> Result<Release, String> {
    let target = target();
    if target.is_empty() {
        return Err("no Browser releases for this platform".into());
    }
    let index: Index = from_metadata(&download(INDEX, METADATA_LIMIT)?)?;
    if index.schema != 1 {
        return Err("unsupported Browser release index schema".into());
    }
    let releases = match channel {
        "stable" => index.stable,
        "nightly" => index.nightly,
        _ => return Err("unknown Browser channel; choose stable or nightly".into()),
    };
    let release = releases
        .get(target)
        .ok_or_else(|| format!("no {channel} Browser release for {target}"))?;
    if !valid_release(release) {
        return Err("invalid Browser release entry".into());
    }
    Ok(release.clone())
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
        return Err("Browser release index changed an existing version".into());
    }
    if current.channel == candidate.channel
        && super::is_newer(&current.release.version, &candidate.release.version)
    {
        return Err("the Browser release index is older than the installed release".into());
    }
    Ok(())
}

fn install_slot(root: &Path, candidate: &Installed) -> Result<(), String> {
    let release = &candidate.release;
    if let Some(path) = build_slot(root, &release.build, false)? {
        return verify_slot(&path, release);
    }
    let version = &release.version;
    let target = target();
    let suffix = std::env::consts::EXE_SUFFIX;
    let tag = if candidate.channel == "stable" {
        format!("browser-v{version}")
    } else {
        format!("browser-{version}")
    };
    let url = format!("{RELEASES}/{tag}/remuda-browser-{target}{suffix}");
    let bytes = download(&url, ASSET_LIMIT)?;
    verify_digest(Sha256::digest(&bytes), release)?;
    let path = build_slot(root, &release.build, true)?.expect("create yields a slot");
    if check_entry(&path, false)? {
        return verify_slot(&path, release);
    }
    atomic::write_atomic(&path, &bytes, 0o755)
        .map_err(|error| format!("cannot install Browser executable: {error}"))
}

fn verify_slot(path: &Path, release: &Release) -> Result<(), String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hash = Sha256::new();
    let size = io::copy(&mut file.take(ASSET_LIMIT + 1), &mut hash)
        .map_err(|error| format!("cannot verify Browser executable: {error}"))?;
    if size == 0 || size > ASSET_LIMIT {
        return Err("installed Browser executable has an invalid size".into());
    }
    verify_digest(hash.finalize(), release)
}

fn verify_digest(digest: impl std::fmt::LowerHex, release: &Release) -> Result<(), String> {
    if format!("{digest:x}") != release.sha256 {
        return Err("Browser executable checksum does not match its release".into());
    }
    Ok(())
}

fn download(url: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command
        .args([
            "-q",
            "-fsSL",
            "--max-time",
            "120",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run curl: {error}"))?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .expect("piped curl output")
        .take(max + 1)
        .read_to_end(&mut bytes);
    if !read.is_ok_and(|size| size as u64 <= max) {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Browser download failed or exceeded its size limit".into());
    }
    if !child.wait().is_ok_and(|status| status.success()) || bytes.is_empty() {
        return Err(format!("Browser download failed: {url}"));
    }
    Ok(bytes)
}
