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
pub use workspace::tui::local as tui;
pub use workspace::tui::permissions as permission_overlay;

pub use platform::clock::{SystemClock, SystemWallClock};
pub use session::input::BUSY_RETRY_MESSAGE;
pub use terminal::terminal_size;

/// Fixtures for tests of the separate Browser client.
#[doc(hidden)]
#[cfg(feature = "workspace-client-test-support")]
pub mod workspace_client_test_support {
    pub fn keymap(overrides: &str) -> crate::terminal::keybindings::Snapshot {
        crate::terminal::keybindings::bundled_snapshot(overrides).unwrap()
    }

    pub fn install_tools(lua: &mlua::Lua) -> mlua::Result<()> {
        crate::script::install_tools(lua)
    }

    pub fn daemon_is_definitively_gone(path: &std::path::Path, error: &std::io::Error) -> bool {
        crate::session::port::daemon_is_definitively_gone(path, error)
    }

    pub fn display_cursor(screen: &vt100::Screen) -> (u16, u16) {
        crate::session::pty::display_cursor(screen)
    }
}
