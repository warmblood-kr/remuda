//! Shared allocation and presentation rules for captured terminal rows.

use remuda_core::protocol::{expand_runs, StyledRun};
use remuda_core::session::agent::{Size, StyledCell};

/// Allocation and cursor rules for the display consuming the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewOutput {
    Compact,
    Terminal,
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
            if let std::borrow::Cow::Owned(text) =
                crate::terminal::text::strip_terminal_controls(&cell.text)
            {
                cell.text = text;
            }
        }
    }
    Ok(cells)
}
