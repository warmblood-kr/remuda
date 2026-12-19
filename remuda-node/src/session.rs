//! Session identity, processes and operations on an executing node.

#[doc(hidden)]
pub mod host;
pub mod input;
pub mod jobs;
pub mod port;
pub mod preview;
pub mod program_status;
pub mod pty;
pub(crate) mod service;
pub(crate) mod workdir;

pub use remuda_core::session::identity;

#[cfg(all(test, unix))]
mod recovery;
