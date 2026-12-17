// One recipe for standalone binaries, installed resources and development snapshots.
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

fn read_module(dir: &Path, name: &str) -> io::Result<String> {
    let path = dir.join(name);
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, name.to_owned()));
    }
    let mut body = String::new();
    fs::File::open(path)?
        .take(super::MAX_SOURCE_BYTES + 1)
        .read_to_string(&mut body)?;
    Ok(body)
}

macro_rules! workspace {
    ($root:literal, $($file:literal),+ $(,)?) => {
        macro_rules! prefix {
            () => {
                concat!(
                    "-- remuda-workspace:1\n-- controller:1\nreturn (function(...)\n",
                    include_str!($root),
                    "\nend)({\n",
                    $("function(...)\n", include_str!($file), "\nend,\n",)+
                )
            };
        }

        pub(super) const BUNDLED: &str = concat!(prefix!(), "})\n");

        pub(super) fn external(dir: &Path) -> io::Result<String> {
            let mut body = String::from("-- remuda-workspace:1\n-- controller:1\nreturn (function(...)\n");
            body.push_str(&read_module(dir, $root)?);
            body.push_str("\nend)({\n");
            for file in [$($file),+] {
                body.push_str("function(...)\n");
                body.push_str(&read_module(dir, file)?);
                body.push_str("\nend,\n");
            }
            body.push_str("})\n");
            if body.len() as u64 > super::MAX_SOURCE_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "workspace exceeds 16 KiB"));
            }
            Ok(body)
        }
    };
}

workspace!(
    "workspace.lua",
    "session.lua",
    "cluster.lua",
    "drive.lua",
    "document_browser.lua",
    "conversation.lua",
    "document_review.lua",
);

#[cfg(test)]
pub(super) fn with_rules(rules: &str) -> String {
    let body = prefix!();
    format!("{body}function(...)\nlocal _, transitions, move = ...\n{rules}\nend,\n}})\n")
}
