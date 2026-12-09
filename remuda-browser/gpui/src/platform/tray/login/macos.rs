use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const LABEL: &str = "org.warmblood.remuda.tray";

pub(in crate::platform::tray) fn status(cli: &Path) -> io::Result<bool> {
    registered(&path()?, &plist(cli)?)
}

pub(in crate::platform::tray) fn set(cli: &Path, enabled: bool) -> io::Result<()> {
    set_at(&path()?, &plist(cli)?, enabled)
}

fn path() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| {
            home.join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist"))
        })
        .ok_or_else(|| io::Error::other("Cannot locate your home directory"))
}

fn plist(cli: &Path) -> io::Result<String> {
    let cli = cli
        .to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(|| {
            io::Error::other("The installation path cannot be stored in a login item")
        })?;
    let cli = cli
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{LABEL}</string>\n\
         <key>ProgramArguments</key><array><string>{cli}</string><string>tray</string></array>\n\
         <key>LimitLoadToSessionType</key><string>Aqua</string>\n\
         <key>RunAtLoad</key><true/>\n\
         </dict></plist>\n"
    ))
}

fn registered(path: &Path, expected: &str) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file()
                && metadata.len() == expected.len() as u64
                && fs::read(path)? == expected.as_bytes() =>
        {
            Ok(true)
        }
        Ok(_) => Err(io::Error::other(
            "A different Remuda login entry already exists",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn set_at(path: &Path, expected: &str, enabled: bool) -> io::Result<()> {
    match (registered(path, expected)?, enabled) {
        (true, false) => fs::remove_file(path),
        (false, true) => {
            let directory = path
                .parent()
                .ok_or_else(|| io::Error::other("Missing LaunchAgents directory"))?;
            fs::create_dir_all(directory)?;
            let mut staged = tempfile::NamedTempFile::new_in(directory)?;
            staged.write_all(expected.as_bytes())?;
            staged.persist_noclobber(path)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[test]
fn edits_only_the_expected_installation_login_item() {
    let root = tempfile::tempdir().unwrap();
    let item = root.path().join("LaunchAgents/test.plist");
    let first = plist(Path::new("/User Install/A&B/remuda")).unwrap();
    assert!(first.contains("A&amp;B"));
    assert!(!registered(&item, &first).unwrap());
    set_at(&item, &first, true).unwrap();
    set_at(&item, &first, true).unwrap();
    assert!(registered(&item, &first).unwrap());
    let check = std::process::Command::new("/usr/bin/plutil")
        .args(["-lint", "--"])
        .arg(&item)
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    let another = plist(Path::new("/Second Installation/remuda")).unwrap();
    assert!(set_at(&item, &another, false).is_err());
    assert!(registered(&item, &first).unwrap());
    set_at(&item, &first, false).unwrap();
    assert!(!item.exists());
}
