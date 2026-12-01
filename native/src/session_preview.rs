//! Shared, read-only session previews. A preview never grants authority to act.
use crate::tui::SessionPort;
use remuda_core::agent::{Cursor, Size, StyledCell};
use remuda_core::protocol::{expand_runs, Response, StyledRun};

/// Compatibility applies the TUI's historical local/remote distinction.
/// Strict requires proof of the selected instance on every node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityPolicy {
    TuiCompatible,
    Strict,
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
    policy: IdentityPolicy,
) -> Result<PreviewFrame, String> {
    decode_capture(
        port.capture_instance(name, expected, scrollback),
        expected,
        policy,
        port.remote_node().is_some(),
    )
}

/// Decode and validate a capture from a remote adapter or SessionPort.
pub fn decode_capture(
    response: std::io::Result<Response>,
    expected: Option<&str>,
    policy: IdentityPolicy,
    remote: bool,
) -> Result<PreviewFrame, String> {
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
            let rejected = match policy {
                IdentityPolicy::TuiCompatible => {
                    remote && (expected.is_none() || instance_id.as_deref() != expected)
                }
                IdentityPolicy::Strict => expected
                    .filter(|id| !id.is_empty())
                    .is_none_or(|id| instance_id.as_deref() != Some(id)),
            };
            if rejected {
                return Err(if policy == IdentityPolicy::TuiCompatible {
                    "peer could not prove the selected preview instance"
                } else {
                    "could not prove the selected preview instance"
                }
                .into());
            }
            let cells = expand_preview_rows(&rows, &wrapped, policy, remote)?;
            Ok(PreviewFrame {
                cells,
                wrapped,
                // Strict previews are currently text-only. The wire cursor is
                // untrusted and its scrollback/display-column mapping has not
                // been established here, so do not pass it to GUI consumers.
                cursor: if policy == IdentityPolicy::Strict {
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
        Ok(Response::Error(reason)) if policy == IdentityPolicy::TuiCompatible => Err(reason),
        other if policy == IdentityPolicy::TuiCompatible => Err(format!("{other:?}")),
        _ => Err("Preview unavailable".into()),
    }
}

/// Bound the materialized cells before expanding any run. A hyperlink on
/// the wire is shared by its entire run but copied into every cell.
pub(crate) fn expand_preview_rows(
    rows: &[Vec<StyledRun>],
    wrapped: &[bool],
    policy: IdentityPolicy,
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

    let strict = policy == IdentityPolicy::Strict;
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
    fn strict(port: &Port) -> Result<PreviewFrame, String> {
        capture(port, "session", Some("one"), 0, IdentityPolicy::Strict)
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
                    IdentityPolicy::Strict,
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
    fn strict_hides_untrusted_error_text_and_tui_retains_it() {
        let port = Port {
            remote: false,
            response: Response::Error("unsafe\u{1b}[31m".into()),
        };
        assert!(matches!(strict(&port), Err(error) if error == "Preview unavailable"));
        assert!(
            matches!(capture(&port, "session", Some("one"), 0, IdentityPolicy::TuiCompatible), Err(error) if error == "unsafe\u{1b}[31m")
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
            IdentityPolicy::TuiCompatible,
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
        for policy in [IdentityPolicy::Strict, IdentityPolicy::TuiCompatible] {
            let check = |port| capture(port, "session", Some("one"), 0, policy);
            assert!(
                matches!(check(&oversized), Err(error) if error == "Preview exceeds display limits")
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
            matches!(strict(&plain(true, Some("one"), &"x".repeat(1_048_577))), Err(error) if error == "Preview exceeds display limits")
        );
    }
    #[test]
    fn tui_legacy_local_and_remote_rules_are_preserved() {
        assert!(capture(
            &plain(false, None, "local"),
            "session",
            Some("old"),
            0,
            IdentityPolicy::TuiCompatible
        )
        .is_ok());
        let remote = plain(true, Some("one"), "a\u{1b}b");
        assert!(capture(&remote, "session", None, 0, IdentityPolicy::TuiCompatible).is_err());
        assert!(capture(
            &remote,
            "session",
            Some("two"),
            0,
            IdentityPolicy::TuiCompatible
        )
        .is_err());
        let frame = capture(
            &remote,
            "session",
            Some("one"),
            0,
            IdentityPolicy::TuiCompatible,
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
