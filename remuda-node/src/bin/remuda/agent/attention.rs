//! Session-owned agent helpers may report a wait without opening another daemon.

use remuda_core::{
    protocol::{Request, Response},
    workspace::events::{AttentionReason, AttentionUpdate},
};
use std::{path::PathBuf, time::Duration};

pub(super) struct Reporter {
    endpoint: PathBuf,
    pending: [bool; 3],
}

impl Reporter {
    pub(super) fn from_session() -> Option<Self> {
        let endpoint = PathBuf::from(std::env::var_os("REMUDA_ATTENTION_SOCKET")?);
        endpoint.is_absolute().then_some(Self {
            endpoint,
            pending: [false; 3],
        })
    }

    pub(super) fn observe(&mut self, reason: AttentionReason, waiting: bool) {
        let slot = match reason {
            AttentionReason::Permission => &mut self.pending[0],
            AttentionReason::Question => &mut self.pending[1],
            AttentionReason::CodexSignIn => &mut self.pending[2],
        };
        if *slot == waiting {
            return;
        }
        let update = if waiting {
            AttentionUpdate::Waiting(reason)
        } else {
            AttentionUpdate::Resolved(reason)
        };
        if report(&self.endpoint, update) {
            *slot = waiting;
        }
    }

    #[cfg(unix)]
    pub(super) fn review_denied(&self, review_id: String) {
        let update = AttentionUpdate::AutoReviewDenied { review_id };
        if !report(&self.endpoint, update.clone()) {
            // The daemon deduplicates by live instance and review ID, so a
            // missed reply is safe to retry.
            report(&self.endpoint, update);
        }
    }

    pub(super) fn clear(mut self) {
        self.observe(AttentionReason::Permission, false);
        self.observe(AttentionReason::Question, false);
    }
}

fn report(endpoint: &std::path::Path, update: AttentionUpdate) -> bool {
    matches!(
        remuda::connection::local::request_with_timeout(
            endpoint,
            &Request::ReportWorkspaceAttention(update),
            Duration::from_millis(250),
        ),
        Ok(Response::Ok)
    )
}
