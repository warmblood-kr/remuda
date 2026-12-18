//! Shared behavior for the workspace views.

pub mod catalog;
#[cfg(any(target_os = "macos", windows))]
pub mod desktop_tray;
pub(crate) mod events;
pub mod inbox;
pub mod onboarding;
pub mod presentation_policy;
pub mod tui;
