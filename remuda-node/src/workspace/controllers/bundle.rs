// Compile a single source so pending workflows can pin all domains together.
// Each file gets private locals and only the arguments passed by workspace.lua.
macro_rules! controller {
    ($file:literal) => {
        concat!("function(...)\n", include_str!($file), "\nend,\n")
    };
}

macro_rules! prefix {
    () => {
        concat!(
            "-- remuda-workspace:1\n-- controller:1\n",
            "return (function(...)\n",
            include_str!("workspace.lua"),
            "\nend)({\n",
            controller!("session.lua"),
            controller!("cluster.lua"),
            controller!("drive.lua"),
            controller!("document_browser.lua"),
            controller!("conversation.lua"),
            controller!("document_review.lua"),
        )
    };
}

pub(super) const BUNDLED: &str = concat!(prefix!(), "})\n");

#[cfg(test)]
pub(super) fn with_rules(rules: &str) -> String {
    // Append a test controller without rewriting the implementation of another.
    let body = prefix!();
    format!("{body}function(...)\nlocal _, transitions, move = ...\n{rules}\nend,\n}})\n")
}
