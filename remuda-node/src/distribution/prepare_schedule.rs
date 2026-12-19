//! Opt-in release preparation in a running, headless Node. This service has
//! no activation path and never talks to a peer.

use super::{candidate, daemon_channel, data_home, is_newer, published_cli_version, VERSION};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PERIOD: Duration = Duration::from_secs(6 * 60 * 60);
const RECOVERY_PERIOD: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_secs(60);
const POLICY: &str = "scheduled-prepare";
const STATE: &str = "scheduled-prepare.json";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Targets {
    node: String,
    butler: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Observation {
    checked_at: u64,
    targets: Option<Targets>,
    candidate: Option<PathBuf>,
    result: Option<String>,
    #[serde(default)]
    in_progress: bool,
}

impl Observation {
    fn due_at(&self, now: u64) -> bool {
        let interval = if self.in_progress {
            RECOVERY_PERIOD
        } else {
            PERIOD
        };
        self.checked_at == 0 || now < self.checked_at || now - self.checked_at >= interval.as_secs()
    }

    fn covers(&self, targets: &Targets) -> bool {
        self.targets.as_ref() == Some(targets)
            && self
                .candidate
                .as_ref()
                .is_some_and(|path| path.join("candidate.json").is_file())
    }
}

#[derive(Deserialize, Serialize)]
pub struct PreparedSelection {
    pub id: String,
    pub node_build: String,
    pub butler_release: Option<String>,
    pub can_apply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default)]
    pub verification_pending: bool,
}

fn selection(path: &Path) -> Option<PreparedSelection> {
    let id = path.file_name()?.to_str()?;
    let staged = candidate::load(id).ok()?;
    #[cfg(unix)]
    let verification_pending = candidate::activate::verification_pending(&staged);
    #[cfg(not(unix))]
    let verification_pending = false;
    Some(PreparedSelection {
        id: id.into(),
        node_build: staged.build,
        butler_release: staged.butler.map(|package| package.version),
        can_apply: cfg!(unix)
            && (verification_pending || staged.directory.join("node.tar.gz").is_file()),
        active: None,
        verification_pending,
    })
}

#[derive(Deserialize, Serialize)]
pub struct PrepareStatus {
    pub enabled: bool,
    pub last_checked: Option<u64>,
    pub candidate: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<PreparedSelection>,
    pub result: Option<String>,
}

fn storage() -> Result<PathBuf, String> {
    Ok(data_home()
        .ok_or("could not locate Remuda data directory")?
        .join("remuda/update-candidates"))
}

pub fn configure(enabled: bool) -> Result<(), String> {
    let root = storage()?;
    if !enabled {
        return match fs::remove_file(root.join(POLICY)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        };
    }
    fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    crate::platform::fs::atomic::write_atomic_lua_private(&root.join(POLICY), b"enabled\n")
        .map_err(|error| error.to_string())
}

fn enabled(root: &Path) -> bool {
    crate::platform::fs::open_regular_read(&root.join(POLICY))
        .and_then(|file| {
            let mut policy = String::new();
            file.take(16).read_to_string(&mut policy)?;
            Ok(policy == "enabled\n")
        })
        .unwrap_or(false)
}

fn load(root: &Path) -> Result<Observation, String> {
    let file = match crate::platform::fs::open_regular_read(&root.join(STATE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Observation::default()),
        Err(error) => return Err(error.to_string()),
    };
    serde_json::from_reader(file.take(16 * 1024)).map_err(|error| error.to_string())
}

fn save(root: &Path, state: &Observation) -> Result<(), String> {
    let bytes = serde_json::to_vec(state).map_err(|error| error.to_string())?;
    crate::platform::fs::atomic::write_atomic_lua_private(&root.join(STATE), &bytes)
        .map_err(|error| error.to_string())
}

pub fn status() -> Result<PrepareStatus, String> {
    let root = storage()?;
    let state = load(&root)?;
    let candidate = state
        .candidate
        .filter(|path| path.join("candidate.json").is_file());
    let selection = candidate.as_deref().and_then(selection);
    Ok(PrepareStatus {
        enabled: enabled(&root),
        last_checked: (state.checked_at > 0).then_some(state.checked_at),
        candidate,
        selection,
        result: state.result,
    })
}

pub(crate) fn start() {
    let Ok(root) = storage() else { return };
    std::thread::spawn(move || loop {
        if enabled(&root) {
            if let Err(error) = tick(&root) {
                eprintln!("remuda daemon: scheduled update preparation: {error}");
            }
        }
        std::thread::sleep(POLL);
    });
}

fn tick(root: &Path) -> Result<(), String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_secs();
    if !load(root)?.due_at(now) {
        return Ok(());
    }
    // Multiple daemon profiles can share this installation.
    let crate::fs_lock::Outcome::Acquired(_guard) = crate::fs_lock::acquire(
        &root.join(".scheduled-prepare.lock"),
        &crate::fs_lock::info_line("scheduled-prepare"),
    )
    .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    let mut state = load(root)?;
    if !enabled(root) || !state.due_at(now) {
        return Ok(());
    }
    state.checked_at = now;
    state.in_progress = true;
    state.result = Some("checking published releases".into());
    save(root, &state)?;
    match prepare_if_updated(&mut state) {
        Ok(result) => state.result = Some(result.into()),
        Err(error) => state.result = Some(error.chars().take(512).collect()),
    }
    state.in_progress = false;
    save(root, &state)
}

fn prepare_if_updated(state: &mut Observation) -> Result<&'static str, String> {
    let node = published_cli_version(&daemon_channel())?
        .ok_or("no Node release for the installed channel")?;
    if is_newer(VERSION, &node) {
        return Ok("running Node is newer than its published channel");
    }
    let butler = crate::packages::published_butler_update()?;
    if node == VERSION && !butler.as_ref().is_some_and(|(_, newer)| *newer) {
        return Ok("no update found");
    }
    let targets = Targets {
        node,
        butler: butler.map(|(version, _)| version),
    };
    if state.covers(&targets) {
        return Ok("the selected update is already prepared");
    }
    let prepared = candidate::prepare_node(Some(&targets.node), targets.butler.as_deref())?;
    state.targets = Some(Targets {
        node: prepared.version,
        butler: prepared.butler.map(|package| package.version),
    });
    state.candidate = Some(prepared.directory);
    Ok("update prepared")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_preserves_the_next_preparation_window() {
        let before = Observation {
            checked_at: 1_000,
            ..Observation::default()
        };
        let saved = serde_json::to_vec(&before).unwrap();
        let restarted: Observation = serde_json::from_slice(&saved).unwrap();
        assert!(!restarted.due_at(1_000 + PERIOD.as_secs() - 1));
        assert!(restarted.due_at(1_000 + PERIOD.as_secs()));
        assert!(restarted.due_at(900));
        let interrupted = Observation {
            in_progress: true,
            ..restarted
        };
        assert!(interrupted.due_at(1_000 + RECOVERY_PERIOD.as_secs()));
    }

    #[test]
    fn an_existing_candidate_covers_only_the_exact_prepared_pair() {
        let root = tempfile::tempdir().unwrap();
        let candidate = root.path().join("node-fixture");
        std::fs::create_dir(&candidate).unwrap();
        std::fs::write(candidate.join("candidate.json"), "{}").unwrap();
        let targets = Targets {
            node: "1.2.3".into(),
            butler: Some("2.0.0".into()),
        };
        let saved = Observation {
            targets: Some(targets.clone()),
            candidate: Some(candidate.clone()),
            ..Observation::default()
        };
        assert!(saved.covers(&targets));
        assert!(!saved.covers(&Targets {
            node: targets.node.clone(),
            butler: Some("2.0.1".into())
        }));
        std::fs::remove_dir_all(candidate).unwrap();
        assert!(!saved.covers(&targets));
    }
}
