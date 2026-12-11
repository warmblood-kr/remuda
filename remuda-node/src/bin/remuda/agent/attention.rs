//! Session-owned agent helpers may report a wait without opening another daemon.

use remuda_core::{
    protocol::{Request, Response},
    workspace::events::{AttentionReason, AttentionUpdate},
};
use std::{path::PathBuf, time::Duration};

pub(super) struct Reporter {
    endpoint: PathBuf,
    pending: [bool; 2],
}

impl Reporter {
    pub(super) fn from_session() -> Option<Self> {
        let endpoint = PathBuf::from(std::env::var_os("REMUDA_ATTENTION_SOCKET")?);
        endpoint.is_absolute().then_some(Self {
            endpoint,
            pending: [false; 2],
        })
    }

    pub(super) fn observe(&mut self, reason: AttentionReason, waiting: bool) {
        let slot = match reason {
            AttentionReason::Permission => &mut self.pending[0],
            AttentionReason::Question => &mut self.pending[1],
        };
        if *slot == waiting {
            return;
        }
        let update = if waiting {
            AttentionUpdate::Waiting(reason)
        } else {
            AttentionUpdate::Resolved(reason)
        };
        let result = remuda::connection::local::request_with_timeout(
            &self.endpoint,
            &Request::ReportWorkspaceAttention(update),
            Duration::from_millis(250),
        );
        if matches!(result, Ok(Response::Ok)) {
            *slot = waiting;
        }
    }

    pub(super) fn clear(mut self) {
        self.observe(AttentionReason::Permission, false);
        self.observe(AttentionReason::Question, false);
    }
}
