//! Apply a staged Butler release inside the active daemon's Lua transaction.

use super::*;
use crate::distribution::{candidate::PreparedNode, is_newer, BUILD_VERSION};
use crate::platform::fs::rename::exchange;
use mlua::{Function, Lua, Table};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;

const NAME: &str = artifact::NAME;

pub(crate) fn apply(lua: &Lua, candidate_id: &str) -> mlua::Result<String> {
    let choice = choice(candidate_id).map_err(mlua::Error::runtime)?;
    let packages = lua.globals().get::<Table>("remuda")?;
    let running: Function = packages.get("_module_running_version")?;
    let actual: String = running.call(NAME)?;
    let expected = choice
        .butler
        .as_ref()
        .expect("candidate Butler")
        .version
        .as_str();
    let storage = mods_dir().map_err(mlua::Error::runtime)?;
    let _guard = butler_installation_guard(&storage, NAME).map_err(mlua::Error::runtime)?;
    let installed = storage.join(NAME);
    let installed_version = read_manifest(&installed.join("extension.toml"))
        .map_err(mlua::Error::runtime)?
        .version;
    if actual == expected && installed_version == expected {
        return Ok(actual);
    }
    if actual != installed_version || !is_newer(expected, &actual) {
        return Err(mlua::Error::runtime(
            "Butler must be running its installed release before applying a newer one",
        ));
    }
    let ready: Function = lua.named_registry_value("remuda.lifecycle.source_refresh_check")?;
    ready.call::<()>(NAME)?;
    let swap = ready_to_exchange(&storage, &choice).map_err(mlua::Error::runtime)?;
    swap.exchange().map_err(mlua::Error::external)?;
    if let Err(error) = super::super::execute_package(lua, NAME, true, false) {
        return Err(match swap.exchange() {
            Ok(()) => error,
            Err(rollback) => mlua::Error::runtime(format!(
                "Butler activation failed: {error}. Could not restore the installed package: {rollback}"
            )),
        });
    }
    let activated: String = running.call(NAME)?;
    if activated != expected {
        return Err(mlua::Error::runtime(
            "the applied Butler release is unverified",
        ));
    }
    Ok(activated)
}

fn choice(id: &str) -> Result<PreparedNode, String> {
    let valid = id.strip_prefix("node-").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 64
            && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    if !valid {
        return Err("invalid update candidate ID".into());
    }
    let root = crate::distribution::data_home()
        .ok_or("could not locate Remuda data directory")?
        .join("remuda/update-candidates")
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let path = root.join(id);
    if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err("update candidate is not a local directory".into());
    }
    let record = read_bounded_file(
        &path.join("candidate.json"),
        MAX_MANIFEST_BYTES,
        "candidate record",
    )?;
    let mut candidate: PreparedNode = serde_json::from_slice(&record)
        .map_err(|error| format!("invalid candidate record: {error}"))?;
    if candidate.build != BUILD_VERSION {
        return Err(format!(
            "prepared pair expects daemon {}, current daemon is {BUILD_VERSION}",
            candidate.build
        ));
    }
    if candidate.butler.is_none() {
        return Err("this update candidate does not contain Butler".into());
    }
    candidate.directory = path;
    Ok(candidate)
}

struct CandidateExchange {
    storage: File,
    candidate: File,
}

impl CandidateExchange {
    fn exchange(&self) -> std::io::Result<()> {
        exchange(&self.storage, NAME.as_ref(), &self.candidate, NAME.as_ref())
    }
}

fn ready_to_exchange(storage: &Path, choice: &PreparedNode) -> Result<CandidateExchange, String> {
    let expected = choice.butler.as_ref().expect("candidate Butler");
    let installed = storage.join(NAME);
    let staged = choice.directory.join(NAME);
    for directory in [&installed, &staged] {
        if !fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir()) {
            return Err("installed and prepared Butler must be real package directories".into());
        }
    }

    let current_spec = read_manifest(&installed.join("extension.toml"))?;
    let staged_spec = read_manifest(&staged.join("extension.toml"))?;
    let current_source = read_source_metadata(&installed.join("source"))?;
    let staged_source = read_source_metadata(&staged.join("source"))?;
    let channel = artifact::update_channel(&current_source, NAME, None)?
        .ok_or("Butler is pinned or uses another repository")?;
    if channel.name() != expected.channel
        || staged_source.channel != Some(channel)
        || staged_source.commit.as_deref() != Some(expected.commit.as_str())
        || current_spec.name != NAME
        || staged_spec.name != NAME
        || staged_spec.version != expected.version
        || staged_spec.lifecycle.is_none()
    {
        return Err(
            "prepared Butler no longer matches the installed source and approved release".into(),
        );
    }
    let installed_migrations = installed.join("packages/butler/migrations");
    let staged_migrations = staged.join("packages/butler/migrations");
    if migrations(&installed_migrations)? != migrations(&staged_migrations)? {
        return Err("Butler database migrations changed; verify data compatibility before applying this package".into());
    }
    let entry = staged.join(safe_relative_path(&staged_spec.entry, "entry")?);
    let package_root = entry.parent().ok_or("package has no entry directory")?;
    validate_package(package_root, &staged, &staged_spec)?;

    Ok(CandidateExchange {
        storage: File::open(storage).map_err(|error| error.to_string())?,
        candidate: File::open(&choice.directory).map_err(|error| error.to_string())?,
    })
}

fn migrations(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
    let mut pending = vec![root.to_owned()];
    let mut files = BTreeMap::new();
    let mut seen = 0;
    while let Some(path) = pending.pop() {
        match fs::symlink_metadata(&path) {
            Err(error) if path == root && error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(metadata) if metadata.is_dir() => {
                for item in fs::read_dir(&path).map_err(|error| error.to_string())? {
                    seen += 1;
                    if seen > MAX_ASSETS {
                        return Err("too many Butler migration entries".into());
                    }
                    pending.push(item.map_err(|error| error.to_string())?.path());
                }
            }
            Ok(metadata) if metadata.is_file() => {
                let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
                let bytes = read_bounded_file(&path, MAX_ASSET_BYTES, "Butler migration")?;
                files.insert(relative.to_owned(), bytes);
            }
            _ => return Err("could not inspect the Butler migrations safely".into()),
        }
    }
    Ok(files)
}

fn read_bounded_file(path: &Path, limit: u64, description: &str) -> Result<Vec<u8>, String> {
    let mut contents = Vec::new();
    crate::platform::fs::open_regular_read(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut contents))
        .map_err(|error| format!("cannot read {description}: {error}"))?;
    if contents.len() as u64 > limit {
        return Err(format!("{description} exceeds its size limit"));
    }
    Ok(contents)
}
