//! Remuda session, workspace, document and cluster operations.
//!
//! Host adapters implement the policy contracts in `remuda-core`, including
//! [`remuda_core::AgentProcess`] for actual processes and terminal I/O.

pub mod agent;
pub mod cli;
pub mod cluster;
pub mod connection;
pub mod daemon;
pub mod distribution;
pub mod document;
pub mod drive;
pub mod platform;
pub mod script;
pub mod session;
pub mod terminal;
pub mod workspace;

// Compatibility for callers of the original flat module paths.
pub mod cluster_remote;
pub mod net;
pub use cluster::queries as cluster_api;
#[doc(hidden)]
pub use cluster::transport::noise;
pub use connection::ssh as ssh_workspace;

/// Path used to persist command history for the REPL binary.
#[doc(hidden)]
pub fn repl_history_path() -> Option<std::path::PathBuf> {
    storage::user_file_path_for(
        storage::Kind::State,
        "repl-history",
        cfg!(windows),
        &|name| std::env::var_os(name),
    )
}

#[doc(hidden)]
pub use agent::codex::observer as codex_observer;
pub use agent::opencode::permissions as native_permissions;
pub use cli::arguments as cmd_arguments;
pub use cli::db as db_cli;
pub use cli::parse as cli_parse;
pub use cli::spec as cli_spec_check;
pub use connection::gateway as remote_front;
pub use connection::ipc;
pub use connection::local as client;
pub use connection::reply_limit;
pub use daemon::pending;
#[cfg(unix)]
pub use daemon::reload;
pub use daemon::status as node_status;
pub use distribution as dist;
pub use document::{
    delivery as document_delivery, html as document_html, markdown as document_markdown,
};
pub use drive::{
    commands as vfs_cli, directory_sync as vfs_sync_files, http as vfs_serve,
    publish as vfs_publish,
};
pub use platform::fs::lock as fs_lock;
pub use platform::hostname;
pub use platform::process;
pub use platform::process::child_guard;
pub use platform::process::find_command;
pub use platform::sqlite;
pub(crate) use platform::storage;
pub use portable_pty::CommandBuilder;
pub use script::image;
pub use script::json;
pub use script::mcp;
pub use script::packages;
pub use script::tick;
#[doc(hidden)]
pub use session::host as session_host;
pub use session::input as strict_input;
pub use session::jobs as session_job;
pub use session::port as session_port;
pub use session::preview as session_preview;
pub use session::program_status;
pub use session::pty;
pub use session::pty::PtyAgent;
pub use terminal::keybindings;
pub use terminal::links as terminal_link;
pub use terminal::mouse;
pub use terminal::text;
pub use workspace::catalog as catalog_observation;
pub use workspace::tui as tui_workspace;
pub use workspace::tui::cluster as cluster_tui;
pub(crate) use workspace::tui::documents as tui_documents;
pub use workspace::tui::local as tui;
pub use workspace::tui::permissions as permission_overlay;

/// Shared guidance for input writes refused because the session is busy.
pub const BUSY_RETRY_MESSAGE: &str = "session input is busy; nothing was written, retry\nNext: wait for the previous write to finish (see it with remuda capture NAME), then run the command again.";

use remuda_core::{Clock, Size, WallClock};
use std::time::{Duration, Instant};

/// The host implementation of persistent Unix wall time.
pub struct SystemWallClock;

impl SystemWallClock {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SystemWallClock {
    fn default() -> Self {
        Self::new()
    }
}

impl WallClock for SystemWallClock {
    fn unix_seconds(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

/// This terminal's size, or the floor if it cannot be determined (no tty, a
/// pipe, a cron job). `Size::new` clamps anyway, so the worst case is a session
/// smaller than its window, never one that drops keystrokes.
pub fn terminal_size() -> Size {
    // This was a hand-written TIOCGWINSZ ioctl, and the only `unsafe` in the
    // crate. crossterm asks the console host on Windows and the same ioctl on
    // unix, so the one call covers both and the block goes away.
    match crossterm::terminal::size() {
        Ok((cols, rows)) if cols > 0 => Size::new(cols, rows),
        _ => Size::default(),
    }
}

/// The real clock. It lives here, not in `remuda-core`, because `Instant` is a
/// host facility and the policy layer receives a clock rather than reading one.
pub struct SystemClock {
    origin: Instant,
    instance_id_seed: u128,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
            instance_id_seed: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                ^ ((std::process::id() as u128) << 64),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn instance_id_seed(&self) -> u128 {
        self.instance_id_seed
    }
}

/// Held by every lib test that swaps process-global env (HOME, XDG_STATE_HOME):
/// one lock, or tests guarded by different ones see each other's directories.
#[cfg(all(test, unix))]
pub(crate) static PROCESS_ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_clock_moves_forward_on_its_own() {
        let clock = SystemClock::new();
        let first = clock.now();
        // Busy-wait rather than sleep: this asserts monotonicity, not duration.
        while clock.now() == first {}
        assert!(clock.now() > first);
    }
}
