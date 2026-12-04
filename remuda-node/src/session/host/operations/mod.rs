//! Admission, sequencing, and completion of host operations.

pub(super) mod control;
pub(super) mod coordinator;
#[cfg(unix)]
pub(super) mod gate;
pub(super) mod ledger;
pub(super) mod result;
