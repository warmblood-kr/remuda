//! Opt-in stderr events for the desktop updater. Exit status remains authoritative.

use std::io::{self, Write};

pub(crate) fn enabled() -> bool {
    std::env::var("REMUDA_UPDATE_PROGRESS").as_deref() == Ok("1")
}

pub(crate) fn report(event: &str) {
    if enabled() {
        // Progress is observational. An exited client must not abort installation.
        let _ = writeln!(io::stderr().lock(), "remuda-update-v1 {event}");
    }
}
