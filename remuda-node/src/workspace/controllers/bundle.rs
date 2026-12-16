// One recipe for both include_str! and development snapshots read from disk.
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

        #[cfg(test)]
        pub(super) fn external(dir: &std::path::Path) -> String {
            use std::io::Read;
            let read = |name: &str| {
                let path = dir.join(name);
                let file = std::fs::File::open(&path)
                    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert!(file.metadata().unwrap().is_file());
                let mut body = String::new();
                file.take(super::MAX_SOURCE_BYTES + 1).read_to_string(&mut body).unwrap();
                body
            };
            let mut body = String::from("-- remuda-workspace:1\n-- controller:1\nreturn (function(...)\n");
            body.push_str(&read($root));
            body.push_str("\nend)({\n");
            for file in [$($file),+] {
                body.push_str("function(...)\n");
                body.push_str(&read(file));
                body.push_str("\nend,\n");
            }
            body.push_str("})\n");
            assert!(body.len() as u64 <= super::MAX_SOURCE_BYTES, "workspace exceeds 16 KiB");
            body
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
