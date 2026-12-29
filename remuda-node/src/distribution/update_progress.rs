//! Opt-in stderr events for the desktop updater. Exit status remains authoritative.

pub(crate) fn enabled() -> bool {
    std::env::var("REMUDA_UPDATE_PROGRESS").as_deref() == Ok("1")
}

pub(crate) fn report(event: &str) {
    if enabled() {
        eprintln!("remuda-update-v1 {event}");
    }
}
