//! Shared, read-only session previews. A preview never grants authority to act.
use crate::tui::SessionPort;
use remuda_core::agent::{Cursor, Size, StyledCell};
use remuda_core::protocol::{expand_runs, Response, StyledRun};
use std::{fmt, io, sync::Arc};

/// The proof a connector requires for a read-only capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureIdentity {
    Exact,
    TrustedLocalLegacy,
}

/// Allocation and cursor rules for the display consuming the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewOutput {
    Compact,
    Terminal,
}

/// Bounded reasons shared by capture adapters and GUI workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum CaptureFailure {
    Replaced,
    UnverifiedInstance,
    Missing,
    Busy,
    Refused,
    TooLarge,
    TimedOut,
    Incompatible,
    Unavailable,
}

impl CaptureFailure {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Replaced => "This session restarted. Refresh Sessions and open it again.",
            Self::UnverifiedInstance => {
                "Could not verify this session instance. Refresh Sessions and open it again."
            }
            Self::Missing => "The session is no longer listed. Refresh Sessions.",
            Self::Busy => "The terminal is busy. Try again.",
            Self::Refused => "This connection does not have permission to read the terminal.",
            Self::TooLarge => "Preview exceeds display limits",
            Self::TimedOut => "The terminal preview request timed out. Try again.",
            Self::Incompatible => "The peer did not return a compatible terminal preview.",
            Self::Unavailable => "Preview unavailable",
        }
    }

    pub const fn is_transient(self) -> bool {
        matches!(self, Self::Busy | Self::TimedOut | Self::Unavailable)
    }

    pub fn from_io(error: &io::Error) -> Self {
        use crate::net::cluster_client::ClientError;
        let source = error.get_ref();
        if let Some(error) = source.and_then(|error| error.downcast_ref::<Arc<io::Error>>()) {
            return Self::from_io(error);
        }
        if let Some(failure) = source.and_then(|error| error.downcast_ref::<Self>()) {
            return *failure;
        }
        if let Some(client_error) = source.and_then(|error| error.downcast_ref::<ClientError>()) {
            return match client_error {
                ClientError::Timeout => Self::TimedOut,
                ClientError::Refused(401 | 403) => Self::Refused,
                ClientError::Refused(429 | 503) => Self::Busy,
                ClientError::BadResponse | ClientError::PeerTooNew => Self::Incompatible,
                _ => Self::Unavailable,
            };
        }
        match error.kind() {
            io::ErrorKind::PermissionDenied => Self::Refused,
            io::ErrorKind::TimedOut => Self::TimedOut,
            io::ErrorKind::WouldBlock => Self::Busy,
            io::ErrorKind::InvalidData => {
                let detail = error.to_string();
                if detail.starts_with("daemon reply exceeds the ") {
                    Self::TooLarge
                } else {
                    Self::Incompatible
                }
            }
            _ => Self::Unavailable,
        }
    }

    fn from_reply(response: &Response) -> Self {
        match response {
            Response::WrongInstance => Self::Replaced,
            Response::Busy | Response::RateLimited | Response::SyncAtCapacity => Self::Busy,
            Response::RemoteControlDisabled => Self::Refused,
            Response::Uncertain => Self::Unavailable,
            // These older daemons and relays use text for the same bounded
            // failures. Recognize their protocol messages without displaying them.
            Response::Error(detail) => match detail.as_str() {
                "Pair with a new invitation to open terminals."
                | "terminal access was revoked"
                | "the selected node is not admitted"
                | "cluster peer refused request (403)" => Self::Refused,
                "cluster peer refused request (429)" | "cluster peer refused request (503)" => {
                    Self::Busy
                }
                "cluster request timed out" => Self::TimedOut,
                detail if detail.starts_with("no such session: ") => Self::Missing,
                detail if detail.starts_with("cluster response exceeds ") => Self::TooLarge,
                _ => Self::Unavailable,
            },
            _ => Self::Incompatible,
        }
    }
}

impl fmt::Display for CaptureFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CaptureFailure {}

#[derive(Debug)]
pub struct CaptureError {
    pub failure: CaptureFailure,
    /// Terminal consumers retain their historical diagnostics. Compact consumers display the
    /// bounded failure category and never forward these strings to workers.
    terminal_detail: Option<String>,
}

impl CaptureError {
    fn detail(failure: CaptureFailure, detail: String) -> Self {
        Self {
            failure,
            terminal_detail: Some(detail),
        }
    }
}

impl From<CaptureFailure> for CaptureError {
    fn from(failure: CaptureFailure) -> Self {
        Self {
            failure,
            terminal_detail: None,
        }
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            self.terminal_detail
                .as_deref()
                .unwrap_or(self.failure.message()),
        )
    }
}

pub struct PreviewFrame {
    pub cells: Vec<Vec<StyledCell>>,
    pub wrapped: Vec<bool>,
    pub cursor: Cursor,
    pub scrollback_len: usize,
    pub scrollback_total: usize,
    pub instance_id: Option<String>,
    pub output_version: Option<u64>,
}

/// Capture a frame from the same local or authenticated peer port as the TUI.
/// Use a background worker: the port may wait for I/O. Identity verification
/// describes this frame only and does not authorize later input or attachment.
pub fn capture<P: SessionPort + ?Sized>(
    port: &P,
    name: &str,
    expected: Option<&str>,
    scrollback: usize,
    identity: CaptureIdentity,
    output: PreviewOutput,
) -> Result<PreviewFrame, CaptureError> {
    decode_capture(
        port.capture_instance(name, expected, scrollback),
        expected,
        identity,
        output,
        port.remote_node().is_some(),
    )
}

/// Decode and validate a capture from a remote adapter or SessionPort.
pub fn decode_capture(
    response: std::io::Result<Response>,
    expected: Option<&str>,
    identity: CaptureIdentity,
    output: PreviewOutput,
    remote: bool,
) -> Result<PreviewFrame, CaptureError> {
    match response {
        Ok(Response::StyledScreen {
            rows,
            wrapped,
            cursor,
            scrollback_len,
            scrollback_total,
            instance_id,
            output_version,
        }) => {
            verify_identity(expected, instance_id.as_deref(), identity, remote)?;
            let cells = expand_preview_rows(&rows, &wrapped, output, remote)
                .map_err(|_| CaptureFailure::TooLarge)?;
            Ok(PreviewFrame {
                cells,
                wrapped,
                // Compact frames do not preserve the terminal's cursor layout.
                cursor: if output == PreviewOutput::Compact {
                    Cursor {
                        row: 0,
                        col: 0,
                        visible: false,
                    }
                } else {
                    cursor
                },
                scrollback_len,
                scrollback_total,
                instance_id,
                output_version,
            })
        }
        Ok(response) => {
            let failure = CaptureFailure::from_reply(&response);
            Err(match (output, response) {
                (PreviewOutput::Terminal, Response::Error(reason)) => {
                    CaptureError::detail(failure, reason)
                }
                (PreviewOutput::Terminal, other) => {
                    CaptureError::detail(failure, format!("Ok({other:?})"))
                }
                (PreviewOutput::Compact, _) => failure.into(),
            })
        }
        Err(error) => {
            let failure = CaptureFailure::from_io(&error);
            Err(match (output, failure) {
                (
                    PreviewOutput::Terminal,
                    CaptureFailure::Replaced | CaptureFailure::UnverifiedInstance,
                ) => failure.into(),
                (PreviewOutput::Terminal, _) => {
                    CaptureError::detail(failure, format!("Err({error:?})"))
                }
                (PreviewOutput::Compact, _) => failure.into(),
            })
        }
    }
}

fn verify_identity(
    expected: Option<&str>,
    actual: Option<&str>,
    identity: CaptureIdentity,
    remote: bool,
) -> Result<(), CaptureFailure> {
    let expected = expected.filter(|id| !id.is_empty());
    let actual = actual.filter(|id| !id.is_empty());
    match (expected, actual) {
        (Some(expected), Some(actual)) if expected == actual => Ok(()),
        (Some(_), Some(_)) => Err(CaptureFailure::Replaced),
        _ if !remote && identity == CaptureIdentity::TrustedLocalLegacy => Ok(()),
        _ => Err(CaptureFailure::UnverifiedInstance),
    }
}

/// Bound the materialized cells before expanding any run. A hyperlink on
/// the wire is shared by its entire run but copied into every cell.
pub(crate) fn expand_preview_rows(
    rows: &[Vec<StyledRun>],
    wrapped: &[bool],
    output: PreviewOutput,
    remote: bool,
) -> Result<Vec<Vec<StyledCell>>, &'static str> {
    const LIMIT_ERROR: &str = "Preview exceeds display limits";
    const MAX_CELLS: usize = Size::MAX_RESIZE_COLS as usize * Size::MAX_RESIZE_ROWS as usize;
    const MAX_HYPERLINK_BYTES: usize = 8 * 1024 * 1024;
    const STRICT_MAX_ROWS: usize = 512;
    const STRICT_MAX_COLUMNS: usize = 512;
    const STRICT_MAX_CELLS: usize = 65_536;
    const STRICT_MAX_RUNS: usize = 65_536;
    const STRICT_MAX_TEXT_BYTES: usize = 262_144;

    let strict = output == PreviewOutput::Compact;
    if rows.len() > usize::from(u16::MAX)
        || (strict
            && (rows.len() > STRICT_MAX_ROWS
                || (!wrapped.is_empty() && wrapped.len() != rows.len())))
    {
        return Err(LIMIT_ERROR);
    }
    let cell_limit = if strict { STRICT_MAX_CELLS } else { MAX_CELLS };
    let mut cells = 0usize;
    let mut hyperlink_bytes = 0usize;
    let mut runs = 0usize;
    let mut bytes = 0usize;
    for row in rows {
        runs = runs.saturating_add(row.len());
        let mut columns = 0usize;
        for run in row {
            let count = run.text.chars().count();
            cells = cells.saturating_add(count);
            if let Some(link) = &run.hyperlink {
                hyperlink_bytes = hyperlink_bytes.saturating_add(count.saturating_mul(link.len()));
            }
            if cells > cell_limit || hyperlink_bytes > MAX_HYPERLINK_BYTES {
                return Err(LIMIT_ERROR);
            }
            if strict {
                bytes = bytes.saturating_add(run.text.len());
                for ch in run.text.chars() {
                    let width = unicode_width::UnicodeWidthChar::width(ch)
                        .unwrap_or(1)
                        .max(if run.wide { 2 } else { 1 });
                    columns = columns.saturating_add(width);
                }
                if columns > STRICT_MAX_COLUMNS {
                    return Err(LIMIT_ERROR);
                }
            }
        }
        if strict && (runs > STRICT_MAX_RUNS || bytes > STRICT_MAX_TEXT_BYTES) {
            return Err(LIMIT_ERROR);
        }
    }
    let mut cells: Vec<Vec<StyledCell>> = rows.iter().map(|row| expand_runs(row)).collect();
    if remote || strict {
        for cell in cells.iter_mut().flatten() {
            if let std::borrow::Cow::Owned(text) = crate::text::strip_terminal_controls(&cell.text)
            {
                cell.text = text;
            }
        }
    }
    Ok(cells)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::KeyStream;
    use remuda_core::protocol::{collapse_runs, Request, StyledRun};
    use std::io;

    struct Keys;
    impl KeyStream for Keys {
        fn keys(&self, _: &[u8]) -> io::Result<()> {
            Ok(())
        }
    }
    struct Port {
        remote: bool,
        response: Response,
    }
    impl SessionPort for Port {
        type Keys = Keys;
        fn request(&self, _: &Request) -> io::Result<Response> {
            Ok(self.response.clone())
        }
        fn hold(&self, _: &str) -> io::Result<Keys> {
            unreachable!()
        }
        fn probe(&self) -> io::Result<()> {
            Ok(())
        }
        fn probe_verdict(&self, _: &io::Error) -> (bool, bool) {
            (false, false)
        }
        fn label(&self) -> String {
            "test".into()
        }
        fn remote_node(&self) -> Option<String> {
            self.remote.then(|| "peer".into())
        }
    }
    fn run(text: &str, wide: bool) -> StyledRun {
        let mut run = collapse_runs(&[StyledCell {
            text: "x".into(),
            ..Default::default()
        }])
        .remove(0);
        run.text = text.into();
        run.wide = wide;
        run
    }
    fn frame(
        remote: bool,
        instance: Option<&str>,
        rows: Vec<Vec<StyledRun>>,
        wrapped: Vec<bool>,
        cursor: Cursor,
    ) -> Port {
        Port {
            remote,
            response: Response::StyledScreen {
                rows,
                wrapped,
                cursor,
                scrollback_len: 0,
                scrollback_total: 0,
                instance_id: instance.map(str::to_owned),
                output_version: Some(5),
            },
        }
    }
    fn plain(remote: bool, instance: Option<&str>, text: &str) -> Port {
        frame(
            remote,
            instance,
            vec![vec![run(text, false)]],
            vec![false],
            Cursor {
                row: 0,
                col: 0,
                visible: false,
            },
        )
    }
    fn strict(port: &Port) -> Result<PreviewFrame, CaptureError> {
        capture(
            port,
            "session",
            Some("one"),
            0,
            CaptureIdentity::Exact,
            PreviewOutput::Compact,
        )
    }
    #[test]
    fn strict_requires_nonempty_matching_instance_on_either_node() {
        for remote in [false, true] {
            for (expected, actual, allowed) in [
                (Some("one"), Some("one"), true),
                (Some("one"), Some("two"), false),
                (Some("one"), None, false),
                (None, Some("one"), false),
                (Some(""), Some(""), false),
            ] {
                let result = capture(
                    &plain(remote, actual, "frame"),
                    "session",
                    expected,
                    0,
                    CaptureIdentity::Exact,
                    PreviewOutput::Compact,
                );
                assert_eq!(
                    result.is_ok(),
                    allowed,
                    "remote={remote}, expected={expected:?}, actual={actual:?}"
                );
                if let Ok(frame) = result {
                    assert_eq!(frame.instance_id.as_deref(), expected);
                    assert_eq!(frame.output_version, Some(5));
                }
            }
        }
    }
    #[test]
    fn strict_preserves_busy_and_restarted_capture_failures() {
        for (response, expected) in [
            (Response::Busy, CaptureFailure::Busy),
            (Response::WrongInstance, CaptureFailure::Replaced),
        ] {
            let port = Port {
                remote: true,
                response,
            };
            assert!(matches!(strict(&port), Err(error) if error.failure == expected));
        }
    }

    #[test]
    fn cached_transport_failures_keep_their_kind() {
        use crate::net::cluster_client::ClientError;

        for (cause, expected) in [
            (ClientError::Timeout, CaptureFailure::TimedOut),
            (ClientError::Refused(403), CaptureFailure::Refused),
            (ClientError::Refused(429), CaptureFailure::Busy),
        ] {
            let source = Arc::new(io::Error::other(cause));
            let error = io::Error::new(source.kind(), source);
            assert_eq!(CaptureFailure::from_io(&error), expected);
        }
    }

    #[test]
    fn strict_hides_untrusted_error_text_and_tui_retains_it() {
        let port = Port {
            remote: false,
            response: Response::Error("unsafe\u{1b}[31m".into()),
        };
        assert!(
            matches!(strict(&port), Err(error) if error.failure == CaptureFailure::Unavailable)
        );
        assert!(
            matches!(capture(&port, "session", Some("one"), 0, CaptureIdentity::TrustedLocalLegacy, PreviewOutput::Terminal), Err(error) if error.terminal_detail.as_deref() == Some("unsafe\u{1b}[31m"))
        );
    }
    #[test]
    fn strict_frame_limits_and_wrapped_shape() {
        let cursor = Cursor {
            row: u16::MAX,
            col: u16::MAX,
            visible: true,
        };
        let f = |rows, wrapped| frame(false, Some("one"), rows, wrapped, cursor);
        let fit = f(vec![vec![run(&"x".repeat(512), false)]], vec![false]);
        let result = strict(&fit).unwrap();
        assert_eq!(result.cells[0].len(), 512);
        assert!(!result.cursor.visible);
        assert_eq!((result.cursor.row, result.cursor.col), (0, 0));
        assert!(strict(&f(vec![vec![run("x", false)]], vec![])).is_ok());
        for bad in [
            f(vec![vec![run(&"x".repeat(513), false)]], vec![false]),
            f(vec![vec![run(&"x".repeat(257), true)]], vec![false]),
            f(vec![vec![run(&"界".repeat(257), false)]], vec![false]),
            f(vec![vec![run("x", false)]], vec![false, false]),
            f(vec![vec![run(&"x".repeat(512), false)]; 129], vec![]),
            f(vec![vec![]; 513], vec![]),
        ] {
            assert!(strict(&bad).is_err());
        }
        let compat = capture(
            &fit,
            "session",
            Some("one"),
            0,
            CaptureIdentity::TrustedLocalLegacy,
            PreviewOutput::Terminal,
        )
        .unwrap();
        assert_eq!(
            (compat.cursor.row, compat.cursor.col, compat.cursor.visible),
            (u16::MAX, u16::MAX, true)
        );
    }
    #[test]
    fn strict_accepts_collapsed_wide_cells_at_column_boundary() {
        let wide = StyledCell {
            text: "界".into(),
            wide: true,
            ..Default::default()
        };
        let continuation = StyledCell {
            text: String::new(),
            ..Default::default()
        };
        let cells: Vec<_> = (0..256)
            .flat_map(|_| [wide.clone(), continuation.clone()])
            .collect();
        let rows = vec![collapse_runs(&cells)];
        let frame = frame(
            false,
            Some("one"),
            rows,
            vec![],
            Cursor {
                row: 0,
                col: 0,
                visible: false,
            },
        );
        let result = strict(&frame).unwrap();
        assert_eq!(result.cells[0].len(), 256);
        assert!(result.cells[0]
            .iter()
            .all(|cell| cell.text == "界" && cell.wide));
    }
    #[test]
    fn every_preview_policy_bounds_expanded_hyperlink_metadata() {
        let mut linked = run(&"x".repeat(256), false);
        linked.hyperlink = Some(format!("https://example.com/{}", "x".repeat(16 * 1024)));
        let cursor = Cursor {
            row: 0,
            col: 0,
            visible: false,
        };
        let oversized = frame(
            true,
            Some("one"),
            vec![vec![linked.clone()], vec![linked.clone()]],
            vec![],
            cursor,
        );
        assert!(serde_json::to_vec(&oversized.response).unwrap().len() < 64 * 1024);
        let normal_url = "https://example.com/project";
        linked.hyperlink = Some(normal_url.into());
        let normal = frame(true, Some("one"), vec![vec![linked]], vec![], cursor);
        for output in [PreviewOutput::Compact, PreviewOutput::Terminal] {
            let check = |port| {
                capture(
                    port,
                    "session",
                    Some("one"),
                    0,
                    CaptureIdentity::Exact,
                    output,
                )
            };
            assert!(
                matches!(check(&oversized), Err(error) if error.failure == CaptureFailure::TooLarge)
            );
            let cells = check(&normal).unwrap().cells;
            assert_eq!(cells[0].len(), 256);
            assert!(cells[0]
                .iter()
                .all(|cell| cell.hyperlink.as_deref() == Some(normal_url)));
        }
    }

    #[test]
    fn strict_filters_local_controls_and_rejects_oversize() {
        let frame = strict(&plain(false, Some("one"), "a\u{1b}b")).unwrap();
        assert_eq!(
            frame.cells[0]
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>(),
            "ab"
        );
        assert!(
            matches!(strict(&plain(true, Some("one"), &"x".repeat(1_048_577))), Err(error) if error.failure == CaptureFailure::TooLarge)
        );
    }
    #[test]
    fn tui_legacy_local_and_remote_rules_are_preserved() {
        assert!(capture(
            &plain(false, Some("replacement"), "wrong session"),
            "session",
            Some("old"),
            0,
            CaptureIdentity::TrustedLocalLegacy,
            PreviewOutput::Terminal,
        )
        .is_err());
        assert!(capture(
            &plain(false, None, "local"),
            "session",
            Some("old"),
            0,
            CaptureIdentity::TrustedLocalLegacy,
            PreviewOutput::Terminal
        )
        .is_ok());
        let remote = plain(true, Some("one"), "a\u{1b}b");
        assert!(capture(
            &remote,
            "session",
            None,
            0,
            CaptureIdentity::TrustedLocalLegacy,
            PreviewOutput::Terminal
        )
        .is_err());
        assert!(capture(
            &remote,
            "session",
            Some("two"),
            0,
            CaptureIdentity::TrustedLocalLegacy,
            PreviewOutput::Terminal
        )
        .is_err());
        let frame = capture(
            &remote,
            "session",
            Some("one"),
            0,
            CaptureIdentity::TrustedLocalLegacy,
            PreviewOutput::Terminal,
        )
        .unwrap();
        assert_eq!(
            frame.cells[0]
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>(),
            "ab"
        );
    }
}
