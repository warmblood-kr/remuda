//! Workspace document subscriptions and acknowledgements.

mod subscription;
pub mod wire;

pub use remuda_core::protocol::{
    BrowserDocumentOutcome as Outcome, BrowserDocumentRequest as DocumentRequest,
};
use std::time::Duration;
pub use subscription::{subscribe, trace_request, DocumentSource, Receipt};

// Allow the pinned read budget plus time for the native view to present.
pub const DELIVERY_TTL: Duration = Duration::from_secs(210);
