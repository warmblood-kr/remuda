//! Terminal transport and preview lifetime configured when the workspace opens.

use crate::browser::FileLinkOrigin;
use crate::live_session::LiveSession;
use crate::preview::{self, ViewportPolicy};
use crate::workspace_catalog::CatalogState;
use crate::{Selection, SshWorkspace};
use std::io;
use std::time::{Duration, Instant};

enum Connection {
    Native,
    Ssh(SshWorkspace),
    #[cfg(target_os = "ios")]
    Paired,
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
                due: Instant::now(),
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

    #[cfg(target_os = "ios")]
    pub(super) fn paired() -> Self {
        Self::new(
            Connection::Paired,
            ViewportPolicy::Reflow,
            Some(PreviewRetry {
                delay: Duration::from_secs(2),
                keep_frame_for: Duration::from_secs(8),
            }),
        )
    }

    pub(super) fn primary_name<'a>(&'a self, _catalog: &'a CatalogState) -> &'a str {
        match &self.connection {
            Connection::Native => "This device",
            Connection::Ssh(connection) => connection.destination(),
            #[cfg(target_os = "ios")]
            Connection::Paired => _catalog
                .paired
                .as_ref()
                .map_or("Cluster", |workspace| workspace.issuer_label.as_str()),
        }
    }

    pub(super) fn primary_ready_label(&self) -> (&'static str, u32) {
        match &self.connection {
            Connection::Ssh(_) => ("Online", 0x7bdda8),
            _ => ("Local", 0x9bb0c6),
        }
    }

    pub(super) fn device_clipboard(&self, selection: Option<&Selection>) -> bool {
        !matches!(&self.connection, Connection::Ssh(_))
            && selection.is_none_or(|selection| selection.peer.is_none())
    }

    pub(super) fn input(
        &self,
        _catalog: &CatalogState,
        selection: &Selection,
        compose: bool,
    ) -> io::Result<LiveSession> {
        match &self.connection {
            Connection::Native => LiveSession::new(selection, compose),
            Connection::Ssh(connection) => LiveSession::ssh(connection.clone(), selection, compose),
            #[cfg(target_os = "ios")]
            Connection::Paired => {
                let transport = _catalog
                    .paired
                    .as_ref()
                    .ok_or_else(|| io::Error::other("Paired terminal route unavailable"))?
                    .terminal_transport(selection);
                LiveSession::paired(transport, selection, compose)
            }
        }
    }

    pub(super) fn preview_source(
        &self,
        _catalog: &CatalogState,
        _selection: &Selection,
    ) -> preview::Source {
        match &self.connection {
            Connection::Native => preview::Source::Worker,
            Connection::Ssh(connection) => preview::Source::Ssh(connection.clone()),
            #[cfg(target_os = "ios")]
            Connection::Paired => _catalog
                .paired
                .as_ref()
                .map_or(preview::Source::Unavailable, |workspace| {
                    preview::Source::Paired(workspace.terminal_transport(_selection))
                }),
        }
    }

    pub(super) fn file_link_origin(
        &self,
        _catalog: &CatalogState,
        selection: Option<&Selection>,
    ) -> FileLinkOrigin {
        let Some(selection) = selection else {
            return FileLinkOrigin::Unavailable;
        };
        match &self.connection {
            Connection::Native => selection
                .peer
                .as_ref()
                .map_or(FileLinkOrigin::Local, |peer| FileLinkOrigin::ClusterPeer {
                    peer: peer.clone(),
                    session: selection.name.clone(),
                    instance: selection.instance.clone(),
                }),
            Connection::Ssh(connection) => FileLinkOrigin::ssh_session(
                connection.clone(),
                selection.peer.as_deref(),
                &selection.name,
                &selection.instance,
            ),
            #[cfg(target_os = "ios")]
            Connection::Paired => _catalog
                .paired
                .as_ref()
                .map_or(FileLinkOrigin::Unavailable, |workspace| {
                    FileLinkOrigin::Paired(workspace.terminal_transport(selection))
                }),
        }
    }

    pub(super) fn start_preview(&mut self, now: Instant) {
        self.preview.due = now;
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
        if let Some(period) = live_period.filter(|_| now >= self.preview.due) {
            self.preview.due = now + period;
            return true;
        }
        false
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
    due: Instant,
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
