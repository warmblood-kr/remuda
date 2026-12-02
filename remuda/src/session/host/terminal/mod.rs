//! Host terminal preparation, input attachment, and screen views.

#[cfg(unix)]
pub(super) mod attachment;
pub(super) mod human;
#[cfg(unix)]
pub(super) mod latest;
pub(super) mod prepare;
pub(super) mod strings;
pub(super) mod subscription;
pub(super) mod view_budget;
pub(super) mod view_frames;
pub(super) mod viewport;
