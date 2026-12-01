//! Terminal transport and preview lifetime configured when the workspace opens.

use crate::live_session::LiveSession;
use crate::preview::{self, ViewportPolicy};
use crate::theme::theme;
use crate::{ssh_workspace::SshWorkspace, workspace_session::Selection};
use remuda_core::workspace_refresh::RefreshCadence;
use std::borrow::Cow;
use std::io;
use std::time::{Duration, Instant};

enum Connection {
    Native,
    Ssh(SshWorkspace),
    Disconnected(String),
    #[cfg(target_os = "ios")]
    Paired(remuda_native::net::paired_workspace::PairedConnection),
}

pub(super) struct WorkspaceTerminal {
    connection: Connection,
    pub(super) viewport: ViewportPolicy,
    preview: PreviewSchedule,
}

impl WorkspaceTerminal {
    fn new(connection: Connection, viewport: ViewportPolicy, retry: Option<PreviewRetry>) -> Self {
        Self {
            connection,
            viewport,
            preview: PreviewSchedule {
                cadence: RefreshCadence::immediate(),
                retry,
                retry_due: None,
            },
        }
    }

    pub(super) fn native() -> Self {
        Self::new(Connection::Native, ViewportPolicy::ResizeSession, None)
    }

    pub(super) fn ssh(connection: SshWorkspace) -> Self {
        Self::new(
            Connection::Ssh(connection),
            ViewportPolicy::ResizeSession,
            None,
        )
    }

    pub(super) fn disconnected(destination: String) -> Self {
        Self::new(
            Connection::Disconnected(destination),
            ViewportPolicy::ResizeSession,
            None,
        )
    }

    #[cfg(target_os = "ios")]
    pub(super) fn paired(
        connection: remuda_native::net::paired_workspace::PairedConnection,
    ) -> Self {
        Self::new(
            Connection::Paired(connection),
            ViewportPolicy::Reflow,
            Some(PreviewRetry {
                delay: Duration::from_secs(2),
                keep_frame_for: Duration::from_secs(8),
            }),
        )
    }

    pub(super) fn primary_name(&self) -> Cow<'_, str> {
        match &self.connection {
            Connection::Native => "This device".into(),
            Connection::Ssh(connection) => connection.destination().into(),
            Connection::Disconnected(destination) => destination.as_str().into(),
            #[cfg(target_os = "ios")]
            Connection::Paired(connection) => connection
                .primary_label()
                .unwrap_or_else(|| "Cluster".into())
                .into(),
        }
    }

    pub(super) fn primary_ready_label(&self) -> (&'static str, u32) {
        match &self.connection {
            Connection::Ssh(_) => ("Online", theme().success),
            Connection::Disconnected(_) => ("Offline", theme().unavailable),
            _ => ("Local", theme().subtle),
        }
    }

    pub(super) fn device_clipboard(&self, selection: Option<&Selection>) -> bool {
        !matches!(
            &self.connection,
            Connection::Ssh(_) | Connection::Disconnected(_)
        ) && selection.is_none_or(|selection| selection.peer.is_none())
    }

    pub(super) fn input(&self, selection: &Selection, compose: bool) -> io::Result<LiveSession> {
        match &self.connection {
            Connection::Native => LiveSession::new(selection, compose),
            Connection::Ssh(connection) => LiveSession::ssh(connection.clone(), selection, compose),
            Connection::Disconnected(_) => Err(io::Error::other("Terminal route unavailable")),
            #[cfg(target_os = "ios")]
            Connection::Paired(connection) => {
                let transport = connection
                    .bind(
                        selection.peer.as_deref(),
                        &selection.name,
                        &selection.instance,
                    )
                    .ok_or_else(|| io::Error::other("Paired terminal route unavailable"))?;
                LiveSession::paired(transport, selection, compose)
            }
        }
    }

    pub(super) fn preview_source(&self, _selection: &Selection) -> preview::Source {
        match &self.connection {
            Connection::Native => preview::Source::Worker,
            Connection::Ssh(connection) => preview::Source::Ssh(connection.clone()),
            Connection::Disconnected(_) => preview::Source::Unavailable,
            #[cfg(target_os = "ios")]
            Connection::Paired(connection) => connection
                .bind(
                    _selection.peer.as_deref(),
                    &_selection.name,
                    &_selection.instance,
                )
                .map_or(preview::Source::Unavailable, preview::Source::Paired),
        }
    }

    pub(super) fn start_preview(&mut self) {
        self.preview.cadence.request_now();
    }

    pub(super) fn clear_preview_retry(&mut self) {
        self.preview.retry_due = None;
    }

    pub(super) fn preview_due(
        &mut self,
        now: Instant,
        busy: bool,
        live_period: Option<Duration>,
    ) -> bool {
        if busy {
            return false;
        }
        if let Some(retry_due) = self.preview.retry_due {
            if now < retry_due {
                return false;
            }
            self.preview.retry_due = None;
            return true;
        }
        live_period.is_some_and(|period| self.preview.cadence.take(now, period, false))
    }

    pub(super) fn preview_failed(
        &mut self,
        error: preview::Failure,
        received: Option<Instant>,
        now: Instant,
    ) -> PreviewFailure {
        use remuda_native::session_preview::CaptureFailure;

        let Some(retry) = &self.preview.retry else {
            return PreviewFailure::Unavailable;
        };
        if error == CaptureFailure::Replaced.into() {
            return PreviewFailure::ReplaceSelection;
        }
        if error.is_transient() {
            self.preview.retry_due = Some(now + retry.delay);
            if received.is_some_and(|at| now.saturating_duration_since(at) < retry.keep_frame_for) {
                return PreviewFailure::KeepRecentFrame;
            }
        }
        PreviewFailure::Unavailable
    }
}

struct PreviewSchedule {
    cadence: RefreshCadence<Instant>,
    retry: Option<PreviewRetry>,
    retry_due: Option<Instant>,
}

struct PreviewRetry {
    delay: Duration,
    keep_frame_for: Duration,
}

pub(super) enum PreviewFailure {
    ReplaceSelection,
    KeepRecentFrame,
    Unavailable,
}
