//! Resolve the active Browser and both historical desktop install paths.
use remuda::distribution::browser;
use std::path::{Path, PathBuf};

pub(super) use browser::EXECUTABLE;

pub(super) fn choose(exe: &Path, build: &str) -> Result<Option<PathBuf>, String> {
    match browser::selected(exe) {
        Ok(Some(path)) => Ok(Some(path)),
        selection => match manual(exe)? {
            Some(path) => Ok(Some(path)),
            None => {
                selection?;
                browser::bundled(exe, build)
            }
        },
    }
}

pub(super) fn choose_tray(exe: &Path, build: &str) -> Result<Option<PathBuf>, String> {
    if let Some(path) = browser::selected(exe)? {
        return Ok(Some(path));
    }
    match browser::bundled(exe, build)? {
        Some(path) => Ok(Some(path)),
        None => manual(exe),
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

#[cfg(all(test, unix))]
mod tests {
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
                choose(&exe, build).unwrap().unwrap(),
                path(build).canonicalize().unwrap()
            );
        }
        assert!(choose(&exe, "missing").unwrap().is_none());
        for invalid in ["", "../escape", "/absolute", "white space", "é"] {
            assert!(choose(&exe, invalid).is_err());
        }
        assert!(choose(&exe, &"a".repeat(201)).is_err());
        let sibling = root.join("remuda-gui");
        symlink(root.join("not-installed"), &sibling).unwrap();
        assert_eq!(choose(&exe, "../escape").unwrap(), Some(sibling));
        std::fs::remove_dir_all(root).unwrap();
    }
}
