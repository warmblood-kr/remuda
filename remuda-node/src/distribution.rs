//! Version string, release channel, and the once-a-day update notice.
//!
//! Nothing here opens a socket. `upgrade` re-runs the published install script,
//! so install and upgrade are one tested code path and this binary carries no
//! HTTP client. The update check is a *detached* `curl` that writes a cache file
//! for a later run to read, so a notice can arrive one run late. Component
//! inventory and installation fetch their own metadata on demand.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub mod browser;
pub mod candidate;
pub(crate) mod download;
pub mod prepare_schedule;
#[cfg(unix)]
pub mod rollout;
#[cfg(any(target_os = "macos", windows))]
pub mod tray_login;
pub(crate) mod update_progress;

#[derive(serde::Deserialize, serde::Serialize)]
pub struct RolloutOverview {
    pub paused: bool,
    #[serde(default)]
    pub follow_releases: bool,
    pub verified: usize,
    pub targets: Vec<RolloutTargetOverview>,
    pub message: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct RolloutTargetOverview {
    pub node: String,
    pub daemon_build: String,
    pub butler_release: Option<String>,
}

/// CI injects the full version (including a nightly suffix); a local `cargo
/// build` falls back to the manifest.
pub const VERSION: &str = match option_env!("REMUDA_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// `VERSION` determines update ordering; this identifies the exact build.
pub const BUILD: &str = env!("REMUDA_BUILD");
pub const BUILD_VERSION: &str = env!("REMUDA_BUILD_VERSION");

pub const INDEX_URL: &str = "https://warmblood-kr.github.io/remuda/latest.json";

/// The installer this binary re-runs to upgrade itself. Two scripts, one
/// behaviour — see `docs/install.ps1`, which mirrors `docs/install.sh`.
pub const INSTALL_URL: &str = if cfg!(windows) {
    "https://warmblood-kr.github.io/remuda/install.ps1"
} else {
    "https://warmblood-kr.github.io/remuda/install.sh"
};

const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The channel this install follows, as written by the install script.
pub fn channel() -> String {
    std::fs::read_to_string(channel_path())
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| is_channel(s))
        .unwrap_or_else(|| "stable".into())
}

pub fn is_channel(name: &str) -> bool {
    matches!(name, "stable" | "nightly")
}

/// Absolute path of the CLI that started the installed desktop tray.
pub const TRAY_CLI_ENV: &str = "REMUDA_TRAY_CLI";

pub fn cli_only() -> bool {
    std::env::current_exe()
        .ok()
        .as_deref()
        .is_some_and(crate::daemon::executable::explicit_start_required)
}

/// Re-run the published install script with the channel pinned. It replaces the
/// binary by rename, so upgrading from a running `remuda` is safe.
pub fn upgrade(channel: Option<&str>) -> Result<(), String> {
    let channel = channel.map(str::to_string).unwrap_or_else(self::channel);
    let component = cli_only().then_some("cli");
    install_component(&channel, component)
}

pub fn daemon_channel() -> String {
    std::fs::read_to_string(channel_path().with_file_name("daemon-channel"))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| is_channel(value))
        .unwrap_or_else(channel)
}

pub fn install_daemon(channel: Option<&str>) -> Result<(), String> {
    let channel = channel.map(str::to_owned).unwrap_or_else(daemon_channel);
    install_component(&channel, Some("daemon"))
}

fn install_component(channel: &str, component: Option<&str>) -> Result<(), String> {
    if !is_channel(channel) {
        return Err(format!("unknown channel {channel:?} — stable or nightly"));
    }
    let mut installer = installer_command(channel);
    let _guard;
    if let Some(component) = component {
        let cli = std::env::current_exe().map_err(|error| error.to_string())?;
        let install_dir = cli.parent().ok_or("cannot locate the CLI installation")?;
        _guard = (component == "daemon")
            .then(|| node_installation_guard(install_dir))
            .transpose()?;
        installer
            .env("REMUDA_INSTALL_DIR", install_dir)
            .env("REMUDA_INSTALL_COMPONENT", component);
    }
    let product = component.unwrap_or("node");
    eprintln!("remuda: installing {product} on the {channel} channel…");
    update_progress::report("download 0 ?");
    let status = installer
        .status()
        .map_err(|e| format!("cannot run the installer: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the installer exited with {status}"))
    }
}

fn node_installation_guard(directory: &Path) -> Result<std::fs::File, String> {
    let path = directory.join(".remuda-node-update.lock");
    let info = crate::fs_lock::info_line("node-update");
    match crate::fs_lock::acquire(&path, &info)
        .map_err(|error| format!("Node update lock: {error}"))?
    {
        crate::fs_lock::Outcome::Acquired(lock) => Ok(lock),
        crate::fs_lock::Outcome::Held(_) => {
            Err("a Node installation is already in progress".into())
        }
    }
}

/// Fetch the installer to a file and run it from there. Deliberately NOT
/// `curl … | sh`: a pipeline reports the *last* status, so a 404 fed an empty
/// script to a shell that exited 0 — a failed upgrade that looked finished.
#[cfg(unix)]
fn installer_command(channel: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(format!(
        "set -e; t=$(mktemp); trap 'rm -f \"$t\"' EXIT; \
         curl -fsSL --max-time 120 -o \"$t\" {INSTALL_URL}; \
         if [ -n \"${{REMUDA_INSTALL_COMPONENT:-}}\" ] && ! grep -Fxq '# remuda-install-components-v1' \"$t\"; then \
             echo 'The published installer does not support component installs yet.' >&2; exit 1; \
         fi; sh \"$t\""
    ));
    command
        .env("REMUDA_CHANNEL", channel)
        .env_remove("REMUDA_APPLY_NODE_ARCHIVE")
        .env_remove("REMUDA_EXPECTED_NODE_SHA256")
        .env_remove("REMUDA_STAGE_DAEMON")
        .env_remove("REMUDA_INSTALL_VERSION")
        .env_remove("REMUDA_INSTALL_COMPONENT")
        .env_remove("REMUDA_INSTALL_BUTLER");
    command
}

/// The same two rules in PowerShell: land the script, then run it. `-Stop` is
/// what makes `Invoke-WebRequest` raise on a 404 instead of returning an error
/// page for the next line to execute.
#[cfg(windows)]
fn installer_command(channel: &str) -> Command {
    let mut command = Command::new("powershell");
    command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"]);
    command.arg(format!(
        "$ErrorActionPreference='Stop'; \
         $t = Join-Path ([IO.Path]::GetTempPath()) ('remuda-install-' + [guid]::NewGuid() + '.ps1'); \
         try {{ Invoke-WebRequest -UseBasicParsing -Uri '{INSTALL_URL}' -OutFile $t; \
         if ($env:REMUDA_INSTALL_COMPONENT -and -not (Select-String -LiteralPath $t -Pattern '^# remuda-install-components-v1$' -Quiet)) \
         {{ throw 'The published installer does not support component installs yet.' }}; \
         & powershell -NoProfile -ExecutionPolicy Bypass -File $t; exit $LASTEXITCODE }} \
         finally {{ Remove-Item -Force -ErrorAction SilentlyContinue $t }}"
    ));
    command
        .env("REMUDA_CHANNEL", channel)
        .env_remove("REMUDA_APPLY_NODE_ARCHIVE")
        .env_remove("REMUDA_EXPECTED_NODE_SHA256")
        .env_remove("REMUDA_STAGE_DAEMON")
        .env_remove("REMUDA_INSTALL_VERSION")
        .env_remove("REMUDA_INSTALL_COMPONENT")
        .env_remove("REMUDA_INSTALL_BUTLER");
    command
}

/// One line for stderr when a newer version is published, or `None`. Reads only
/// the cache; refreshing it happens in a detached child.
pub fn update_notice() -> Option<String> {
    if std::env::var_os("REMUDA_NO_UPDATE_CHECK").is_some() {
        return None;
    }
    let cache = cache_path();
    if is_stale(&cache) {
        refresh(&cache);
    }
    let text = std::fs::read_to_string(&cache).ok()?;
    let index: serde_json::Value = serde_json::from_str(&text).ok()?;
    let channel = channel();
    let latest = index.get(&channel)?.as_str()?;
    is_newer(latest, VERSION).then(|| {
        format!(
            "remuda: {latest} is out on the {channel} channel (you have {VERSION}) \
             — `remuda upgrade`, or REMUDA_NO_UPDATE_CHECK=1 to silence this"
        )
    })
}

/// Missing or older than the interval. An unreadable mtime counts as stale.
fn is_stale(cache: &Path) -> bool {
    std::fs::metadata(cache)
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().map(|d| d > CHECK_INTERVAL).unwrap_or(true))
        .unwrap_or(true)
}

/// Pure display policy, kept separate from the cache and environment reads.
pub fn should_show_update_notice(
    stderr_is_terminal: bool,
    agent_id_set: bool,
    no_update_check_env: bool,
    last_shown: Option<SystemTime>,
    now: SystemTime,
) -> bool {
    if !stderr_is_terminal || agent_id_set || no_update_check_env {
        return false;
    }
    match last_shown {
        Some(last) => now
            .duration_since(last)
            .map(|elapsed| elapsed >= CHECK_INTERVAL)
            .unwrap_or(false),
        None => true,
    }
}

fn notice_stamp_path(cache: &Path) -> PathBuf {
    cache.with_file_name("update-notice-stamp")
}

/// The timestamp file sits next to the update index. Its contents are Unix
/// seconds in decimal, followed by a newline; any read or parse error is silent.
pub fn update_notice_last_shown() -> Option<SystemTime> {
    read_notice_stamp(&notice_stamp_path(&cache_path()))
}

fn read_notice_stamp(path: &Path) -> Option<SystemTime> {
    let text = std::fs::read_to_string(path).ok()?;
    let seconds = text.trim().parse::<u64>().ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// Persist a successfully displayed notice. Errors are intentionally silent.
pub fn record_update_notice_shown(now: SystemTime) {
    write_notice_stamp(&notice_stamp_path(&cache_path()), now);
}

fn write_notice_stamp(path: &Path, now: SystemTime) {
    let Ok(elapsed) = now.duration_since(UNIX_EPOCH) else {
        return;
    };
    let _ = std::fs::write(path, format!("{}\n", elapsed.as_secs()));
}

/// Fetch the index in the background and never wait for it. The trailing stamp
/// is what stops an offline machine from spawning a fetch per command: a failed
/// fetch still touches the cache, so the next attempt is a day away.
fn refresh(cache: &Path) {
    let Some(dir) = cache.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = cache.with_extension("tmp");
    let mut command = fetch_index_command(&tmp, cache);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = command.spawn();
}

#[cfg(unix)]
fn fetch_index_command(tmp: &Path, cache: &Path) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(format!(
        "curl -fsSL --max-time 10 -o {tmp} {INDEX_URL} && mv -f {tmp} {cache}; touch {cache}",
        tmp = shell_quote(tmp),
        cache = shell_quote(cache),
    ));
    command
}

/// Paths travel as environment variables rather than inside the script text, so
/// there is no PowerShell quoting to get wrong. `CREATE_NO_WINDOW` keeps this
/// from flashing a console on every single command.
#[cfg(windows)]
fn fetch_index_command(tmp: &Path, cache: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new("powershell");
    command
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"])
        .arg(format!(
            "try {{ Invoke-WebRequest -UseBasicParsing -Uri '{INDEX_URL}' \
             -OutFile $env:REMUDA_TMP -ErrorAction Stop; \
             Move-Item -Force $env:REMUDA_TMP $env:REMUDA_CACHE }} catch {{}}; \
             if (Test-Path $env:REMUDA_CACHE) \
             {{ (Get-Item $env:REMUDA_CACHE).LastWriteTime = Get-Date }} \
             else {{ New-Item -ItemType File -Force $env:REMUDA_CACHE | Out-Null }}"
        ))
        .env("REMUDA_TMP", tmp)
        .env("REMUDA_CACHE", cache)
        .creation_flags(0x0800_0000);
    command
}

#[cfg(unix)]
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// Targets published by the Node release workflow and understood by its installers.
pub fn cli_release_supported() -> bool {
    matches!(
        (std::env::consts::OS, std::env::consts::ARCH),
        ("macos" | "android", "aarch64") | ("windows" | "linux", "x86_64")
    )
}

/// Read the current CLI channel's release without touching the update cache.
pub fn published_cli_version(channel: &str) -> Result<Option<String>, String> {
    let bytes = download::https(INDEX_URL, 64 * 1024, Duration::from_secs(3), None)?;
    let index: serde_json::Value = serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
    Ok(index
        .get(channel)
        .and_then(serde_json::Value::as_str)
        .filter(|version| !matches!(*version, "" | "0.0.0"))
        .map(str::to_owned))
}

/// Semver-ish ordering: the numeric triple first, then a release outranks any
/// prerelease, then prerelease strings compare lexically — which is why the
/// nightly suffix is `YYYYMMDD.<sha>` and not `<sha>`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    rank(candidate) > rank(current)
}

fn rank(version: &str) -> ([u64; 3], bool, String) {
    let (triple, pre) = version.split_once('-').unwrap_or((version, ""));
    let mut numbers = [0u64; 3];
    for (slot, field) in numbers.iter_mut().zip(triple.split('.')) {
        *slot = field.parse().unwrap_or(0);
    }
    (numbers, pre.is_empty(), pre.to_string())
}

fn channel_path() -> PathBuf {
    data_home()
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("remuda")
        .join("channel")
}

fn cache_path() -> PathBuf {
    cache_path_for(cfg!(windows), &|name| std::env::var_os(name))
}

/// Data base directory, parent of `remuda/`: an absolute `$XDG_DATA_HOME`,
/// else `%LOCALAPPDATA%` (or `%USERPROFILE%/AppData/Local`) on Windows or
/// `$HOME/.local/share`; relative XDG values are ignored. `None` if unknown.
pub(crate) fn data_home() -> Option<PathBuf> {
    data_home_for(cfg!(windows), &|name| std::env::var_os(name))
}

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

fn set(env: Env, name: &str) -> Option<PathBuf> {
    env(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

// Platform and environment are arguments so every arm runs on any host.
fn data_home_for(windows: bool, env: Env) -> Option<PathBuf> {
    crate::platform::storage::base_dir_for(crate::platform::storage::Kind::Data, windows, env).ok()
}

fn cache_path_for(windows: bool, env: Env) -> PathBuf {
    let dir = match set(env, "XDG_CACHE_HOME") {
        Some(dir) => dir.join("remuda"),
        None if windows => home_dir_for(true, env, "")
            .unwrap_or_default()
            .join("remuda")
            .join("cache"),
        None => home_dir_for(false, env, ".cache")
            .unwrap_or_else(|| PathBuf::from(".cache"))
            .join("remuda"),
    };
    dir.join("update-check.json")
}

/// Windows keeps app data in `%LOCALAPPDATA%`; elsewhere `$HOME` (or
/// `%USERPROFILE%`) plus the XDG layout `unix_sub`.
fn home_dir_for(windows: bool, env: Env, unix_sub: &str) -> Option<PathBuf> {
    if windows {
        return set(env, "LOCALAPPDATA")
            .or_else(|| set(env, "USERPROFILE").map(|home| home.join("AppData").join("Local")));
    }
    env("HOME")
        .or_else(|| env("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(unix_sub))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_notice_policy() {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(2 * 24 * 60 * 60);
        let cases = [
            ("first terminal notice", true, false, false, None, true),
            (
                "shown less than a day ago",
                true,
                false,
                false,
                Some(now - Duration::from_secs(24 * 60 * 60 - 1)),
                false,
            ),
            (
                "shown a day ago",
                true,
                false,
                false,
                Some(now - Duration::from_secs(24 * 60 * 60)),
                true,
            ),
            ("stderr is not a terminal", false, false, false, None, false),
            ("managed agent", true, true, false, None, false),
            ("opted out", true, false, true, None, false),
        ];
        for (name, tty, agent, disabled, last_shown, expected) in cases {
            assert_eq!(
                should_show_update_notice(tty, agent, disabled, last_shown, now),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn update_notice_stamp_uses_epoch_seconds_and_ignores_io_errors() {
        let root = std::env::temp_dir().join(format!(
            "remuda-update-stamp-{}-{}",
            std::process::id(),
            UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let stamp = root.join("update-notice-stamp");
        let now = UNIX_EPOCH + Duration::from_secs(123_456);
        write_notice_stamp(&stamp, now);
        assert_eq!(std::fs::read_to_string(&stamp).unwrap(), "123456\n");
        assert_eq!(read_notice_stamp(&stamp), Some(now));

        let bad_stamp = root.join("directory");
        std::fs::create_dir(&bad_stamp).unwrap();
        write_notice_stamp(&bad_stamp, now);
        assert_eq!(read_notice_stamp(&bad_stamp), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_release_outranks_its_own_nightlies_and_the_triple_wins_first() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.0"), "0.10 must not lose to 0.9");
        assert!(is_newer("0.1.0", "0.1.0-nightly.20260910.abc1234"));
        assert!(is_newer(
            "0.2.0-nightly.20260911.def5678",
            "0.2.0-nightly.20260910.abc1234"
        ));
        // Two nightlies of ONE day. This used to rank by sha — which has no
        // order — and the binary really did announce `…ce56928` as newer than
        // the `…396eb78` already installed. Hence a stamp to the second.
        assert!(is_newer(
            "0.1.0-nightly.20260910143022.396eb78",
            "0.1.0-nightly.20260910052043.ce56928"
        ));
        assert!(!is_newer(
            "0.1.0-nightly.20260910052043.ce56928",
            "0.1.0-nightly.20260910143022.396eb78"
        ));
        // The stamp got longer mid-flight: whoever installed under the old
        // day-only scheme must still be offered the new one, never the reverse.
        assert!(is_newer(
            "0.1.0-nightly.20260910143022.396eb78",
            "0.1.0-nightly.20260910.396eb78"
        ));
        // Not newer: equal, older, and a nightly of the version you already run.
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("0.1.0-nightly.20260910.abc1234", "0.1.0"));
    }

    // Unix-only because the FUNCTION is: Windows passes paths as environment
    // variables and never quotes them into a script. Not a test skipped to make
    // a suite green — there is nothing on the other platform to call.
    #[cfg(unix)]
    #[test]
    fn shell_quoting_survives_a_quote_in_the_path() {
        assert_eq!(shell_quote(Path::new("/tmp/a b")), "'/tmp/a b'");
        assert_eq!(shell_quote(Path::new("/tmp/it's")), r"'/tmp/it'\''s'");
    }

    #[test]
    fn the_version_is_never_empty() {
        assert!(!VERSION.is_empty());
    }

    #[test]
    fn upgrade_installer_does_not_inherit_butler_install_opt_in() {
        // `Command` inherits parent variables unless it explicitly removes
        // them. Inspect the builder instead of running its network installer.
        let command = installer_command("nightly");
        assert!(
            command.get_envs().any(|(name, value)| {
                name == std::ffi::OsStr::new("REMUDA_INSTALL_BUTLER") && value.is_none()
            }),
            "upgrade installer must remove REMUDA_INSTALL_BUTLER from its child environment"
        );
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    const HANGUL: &str = r"C:\Users\박 정수\AppData\Local";

    #[test]
    fn windows_data_home_is_localappdata_and_the_cache_nests_under_it() {
        let env = env_of(&[("LOCALAPPDATA", HANGUL), ("HOME", "/ignored")]);
        assert_eq!(data_home_for(true, &env), Some(PathBuf::from(HANGUL)));
        assert_eq!(
            cache_path_for(true, &env),
            PathBuf::from(HANGUL)
                .join("remuda")
                .join("cache")
                .join("update-check.json")
        );
    }

    #[test]
    fn windows_xdg_wins_and_localappdata_falls_back_to_the_profile() {
        let env = env_of(&[
            ("XDG_DATA_HOME", r"C:\xdg\data"),
            ("XDG_CACHE_HOME", "/c"),
            ("LOCALAPPDATA", r"C:\Users\user\AppData\Local"),
        ]);
        assert_eq!(
            data_home_for(true, &env),
            Some(PathBuf::from(r"C:\xdg\data"))
        );
        assert_eq!(
            cache_path_for(true, &env),
            PathBuf::from("/c/remuda/update-check.json")
        );
        for env in [
            env_of(&[("USERPROFILE", r"C:\Users\user")]),
            env_of(&[("LOCALAPPDATA", ""), ("USERPROFILE", r"C:\Users\user")]),
        ] {
            assert_eq!(
                data_home_for(true, &env),
                Some(
                    PathBuf::from(r"C:\Users\user")
                        .join("AppData")
                        .join("Local")
                )
            );
        }
        assert_eq!(data_home_for(true, &env_of(&[("HOME", "/h")])), None);
    }

    #[test]
    fn unix_rule_is_unchanged() {
        let env = env_of(&[("HOME", "/h"), ("USERPROFILE", "/p"), ("LOCALAPPDATA", "L")]);
        assert_eq!(
            data_home_for(false, &env),
            Some(PathBuf::from("/h/.local/share"))
        );
        assert_eq!(
            cache_path_for(false, &env),
            PathBuf::from("/h/.cache/remuda/update-check.json")
        );
        let env = env_of(&[("USERPROFILE", "/p")]);
        assert_eq!(data_home_for(false, &env), None);
        assert_eq!(
            data_home_for(false, &env_of(&[("XDG_DATA_HOME", "")])),
            None
        );
        assert_eq!(
            data_home_for(
                false,
                &env_of(&[("XDG_DATA_HOME", "relative"), ("HOME", "/h")]),
            ),
            Some(PathBuf::from("/h/.local/share"))
        );
        assert_eq!(
            data_home_for(false, &env_of(&[("XDG_DATA_HOME", "/x")])),
            Some(PathBuf::from("/x"))
        );
        assert_eq!(
            cache_path_for(false, &env_of(&[])),
            PathBuf::from(".cache/remuda/update-check.json")
        );
    }
}
