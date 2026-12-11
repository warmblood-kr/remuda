//! Gives the independently installed Browser an identity in Notification Center.

use super::{check_entry, ensure_directory, App};
use crate::platform::fs::atomic;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.remuda.browser</string>
<key>CFBundleName</key><string>Remuda Browser</string>
<key>CFBundleDisplayName</key><string>Remuda Browser</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleExecutable</key><string>remuda-gui</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
"#;

fn directories(executable: &Path) -> [PathBuf; 3] {
    let app = executable.with_file_name("Remuda Browser.app");
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    [app, contents, macos]
}

pub(super) fn prepare(app: &App, executable: &Path) -> Result<(), String> {
    let directories = directories(executable);
    for directory in &directories {
        ensure_directory(app, directory)?;
    }
    let plist = directories[1].join("Info.plist");
    if !check_entry(app, &plist, false)? {
        atomic::write_atomic(&plist, PLIST, 0o644)
            .map_err(|error| format!("cannot create Browser bundle metadata: {error}"))?;
    }
    let entry = directories[2].join(app.executable);
    match fs::hard_link(executable, &entry) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("cannot link the Browser executable: {error}")),
    }
    if launch_path(app, executable)?.is_none() {
        return Err("Browser bundle is incomplete".into());
    }
    Ok(())
}

pub(super) fn launch_path(app: &App, executable: &Path) -> Result<Option<PathBuf>, String> {
    let directories = directories(executable);
    for directory in &directories {
        if !check_entry(app, directory, true)? {
            return Ok(None);
        }
    }
    let entry = directories[2].join(app.executable);
    let plist = directories[1].join("Info.plist");
    if !check_entry(app, &entry, false)? || !check_entry(app, &plist, false)? {
        return Ok(None);
    }
    let metadata = |path| fs::metadata(path).map_err(|error| error.to_string());
    let bundled = metadata(entry.as_path())?;
    let flat = metadata(executable)?;
    if (bundled.dev(), bundled.ino()) != (flat.dev(), flat.ino()) {
        return Err("Browser bundle executable does not match the verified slot".into());
    }
    if fs::read(plist).map_err(|error| error.to_string())? != PLIST {
        return Err("Browser bundle metadata changed".into());
    }
    Ok(Some(entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distribution::browser::GUI;

    #[test]
    fn verified_browser_slot_gets_an_app_identity_without_copying_the_binary() {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).unwrap();
        let temporary = std::env::temp_dir().join(format!(
            "remuda-app-bundle-{:032x}",
            u128::from_le_bytes(bytes)
        ));
        fs::create_dir(&temporary).unwrap();
        let executable = temporary.join(GUI.executable);
        fs::write(&executable, b"verified release").unwrap();
        assert!(launch_path(&GUI, &executable).unwrap().is_none());
        prepare(&GUI, &executable).unwrap();
        let launch = launch_path(&GUI, &executable).unwrap().unwrap();
        assert_eq!(
            fs::metadata(launch).unwrap().ino(),
            fs::metadata(executable).unwrap().ino()
        );
        fs::remove_dir_all(temporary).unwrap();
    }
}
