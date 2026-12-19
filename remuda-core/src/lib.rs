//! remuda's policy layer — session orchestration with no operating system in it.
//!
//! ```text
//!   remuda-core     policy / orchestration.  no host deps. builds for wasm32.
//!   ------------------------ AgentProcess ---------------------------------
//!   remuda   pty, processes, terminal emulation.  depends on core.
//! ```
//!
//! Two mechanisms hold that line, not one: the **crate boundary** (no host
//! dependency is listed, so none can be named — arithmetic cargo performs) and
//! **`clippy.toml`**, which denies `Command`, `fs` and `Instant` by name.
//!
//! ⚠ Neither is redundant. The wasm target does *not* reject those paths on its
//! own — it ships std stubs that compile and fail only at runtime — so dropping
//! `clippy.toml` silently reopens the axis (`PRINCIPLES.md` §1).
//!
//! ```sh
//! cargo check -p remuda-core --target wasm32-unknown-unknown
//! cargo clippy --workspace --all-targets -- -D warnings
//! ```

pub mod clock;
pub mod drive;
pub mod host_contract;
pub mod host_wire;
pub mod protocol;
pub mod session;
pub mod terminal;
pub mod workspace;

pub use clock::{Clock, ManualClock, ManualWallClock, WallClock};
pub use drive as vfs;
pub use session::agent;
pub use session::agent::{AgentError, AgentProcess, Cursor, ExitInfo, ScriptedAgent, Size};
pub use session::identity as session_identity;
pub use session::input;
pub use session::operations as session_operations;
pub use session::registry;
pub use session::registry::{Registry, SessionSummary};
pub use session::screen_sync as sync;
pub use session::{InputSubmitOutcome, Session, DEFAULT_INPUT_SETTLE};
pub use terminal::keys;
pub use workspace::catalog as workspace_catalog;
pub use workspace::line_submission;
pub use workspace::refresh as workspace_refresh;
pub use workspace::session_view;
