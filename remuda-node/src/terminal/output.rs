//! ANSI encoding and display width for styled terminal rows.

use remuda_core::session::agent::{Color, StyledCell};

/// True when a cell carries no colour or attribute at all — the case that
/// must emit no SGR, so an all-default grid renders byte-identical to `crop`.
fn is_plain(c: &StyledCell) -> bool {
    c.fg == Color::Default
        && c.bg == Color::Default
        && !c.bold
        && !c.dim
        && !c.italic
        && !c.underline
        && !c.inverse
}

/// Every non-default attribute of `cell`, regenerated from scratch. Simpler
/// and correct: a style change resets first, so no per-attribute "turn this
/// back off" code is ever needed.
fn sgr_codes(cell: &StyledCell) -> String {
    let mut out = String::new();
    if cell.bold {
        out.push_str("\x1b[1m");
    }
    if cell.dim {
        out.push_str("\x1b[2m");
    }
    if cell.italic {
        out.push_str("\x1b[3m");
    }
    if cell.underline {
        out.push_str("\x1b[4m");
    }
    if cell.inverse {
        out.push_str("\x1b[7m");
    }
    push_color(&mut out, cell.fg, true);
    push_color(&mut out, cell.bg, false);
    out
}

/// One half (fg or bg) of a cell's colour, in the convention this codebase
/// already writes raw escapes in — see docs/steps/020 for why not `crossterm::style`.
fn push_color(out: &mut String, color: Color, fg: bool) {
    match color {
        Color::Default => {}
        Color::Idx(n) if n < 8 => out.push_str(&format!("\x1b[{}{n}m", if fg { 3 } else { 4 })),
        Color::Idx(n) if n < 16 => {
            out.push_str(&format!("\x1b[{}{}m", if fg { 9 } else { 10 }, n - 8))
        }
        Color::Idx(n) => out.push_str(&format!("\x1b[{};5;{n}m", if fg { 38 } else { 48 })),
        Color::Rgb(r, g, b) => {
            out.push_str(&format!("\x1b[{};2;{r};{g};{b}m", if fg { 38 } else { 48 }))
        }
    }
}

/// One row of styled cells as text plus minimal SGR — see docs/steps/020 for the
/// shape this has to satisfy (byte-identity when plain; minimal when not).
pub(crate) fn render_styled_row(cells: &[StyledCell]) -> String {
    render_preview_row(cells, false)
}

/// File targets may travel inside a Remuda frame, where Remuda can resolve the
/// originating node. Do not emit them back out as host-terminal hyperlinks.
pub(crate) fn render_preview_row(cells: &[StyledCell], file_links: bool) -> String {
    let mut out = String::new();
    let mut current: Option<&StyledCell> = None;
    let mut styled_at_all = false;
    let mut link = None;
    for cell in cells {
        if !cell.text.is_empty() {
            let candidate = cell.hyperlink.as_deref();
            if candidate != link {
                let next = candidate.filter(|uri| {
                    use crate::terminal::links::Target;
                    match Target::parse(uri) {
                        Some(Target::Drive(_) | Target::Web(_)) => true,
                        Some(Target::File(_)) => file_links,
                        None => false,
                    }
                });
                if link.is_some() {
                    out.push_str("\x1b]8;;\x1b\\");
                }
                if let Some(uri) = next {
                    out.push_str("\x1b]8;;");
                    out.push_str(uri);
                    out.push_str("\x1b\\");
                }
                link = next;
            }
        }

        let changed = match current {
            None => !is_plain(cell),
            Some(prev) => !same_style(prev, cell),
        };
        if changed {
            out.push_str("\x1b[0m");
            out.push_str(&sgr_codes(cell));
            styled_at_all |= !is_plain(cell);
        }
        out.push_str(&cell.text);
        current = Some(cell);
    }
    if link.is_some() {
        out.push_str("\x1b]8;;\x1b\\");
    }
    if styled_at_all {
        out.push_str("\x1b[0m");
    }
    out
}

/// Whether two cells would emit the same SGR — everything but `text`.
fn same_style(a: &StyledCell, b: &StyledCell) -> bool {
    a.fg == b.fg
        && a.bg == b.bg
        && a.bold == b.bold
        && a.dim == b.dim
        && a.italic == b.italic
        && a.underline == b.underline
        && a.inverse == b.inverse
}

/// The one text-width rule the list renderer uses. Ambiguous-width
/// characters (East Asian Width A, e.g. the status dot) count as narrow.
fn char_width(c: char) -> usize {
    // Ambiguous-width is treated as narrow by owner choice.
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1)
}

/// A styled row's display width, ignoring the SGR bytes riding along with
/// it, and counting a wide (CJK) character as the 2 columns it actually
/// draws — `fit`'s plain char count would under-count it by 1. See docs/steps/023.
pub(crate) fn visible_width(s: &str) -> usize {
    let mut width = 0;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&']') {
            chars.next();
            while let Some(skip) = chars.next() {
                if skip == '\x07' || (skip == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
        } else if c == '\x1b' {
            for skip in chars.by_ref() {
                if skip == 'm' {
                    break;
                }
            }
        } else {
            width += char_width(c);
        }
    }
    width
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two style groups must emit exactly two style-change points, not one
    /// per cell — and a trailing reset only because the row used colour.
    #[test]
    fn render_styled_row_only_emits_sgr_on_a_style_change() {
        let red = StyledCell {
            text: "r".into(),
            fg: Color::Idx(1),
            ..Default::default()
        };
        let blue = StyledCell {
            text: "b".into(),
            fg: Color::Idx(4),
            ..Default::default()
        };
        let row = [
            StyledCell {
                text: "a".into(),
                ..red.clone()
            },
            StyledCell {
                text: "b".into(),
                ..red.clone()
            },
            StyledCell {
                text: "c".into(),
                ..red.clone()
            },
            StyledCell {
                text: "d".into(),
                ..blue.clone()
            },
            StyledCell {
                text: "e".into(),
                ..blue.clone()
            },
            StyledCell {
                text: "f".into(),
                ..blue.clone()
            },
        ];
        let out = render_styled_row(&row);
        assert_eq!(
            out.matches("\x1b[0m").count(),
            3,
            "one reset before each of the 2 style changes, plus the trailing \
                 reset — not one per cell: {out:?}"
        );
        assert!(
            out.ends_with("\x1b[0m"),
            "row used colour, so it must reset at the end: {out:?}"
        );

        let plain_row = [
            StyledCell {
                text: "x".into(),
                ..Default::default()
            },
            StyledCell {
                text: "y".into(),
                ..Default::default()
            },
        ];
        let out = render_styled_row(&plain_row);
        assert_eq!(out, "xy", "no style used, no SGR at all");
    }

    #[test]
    fn indexed_256_colors_use_the_extended_sgr_form() {
        let mut foreground = String::new();
        push_color(&mut foreground, Color::Idx(208), true);
        assert_eq!(foreground, "\x1b[38;5;208m");

        let mut background = String::new();
        push_color(&mut background, Color::Idx(208), false);
        assert_eq!(background, "\x1b[48;5;208m");

        let mut bright = String::new();
        push_color(&mut bright, Color::Idx(9), true);
        assert_eq!(bright, "\x1b[91m");
    }

    #[test]
    fn parsed_links_pass_through_styled_wire_and_render_with_the_same_width() {
        use remuda_core::{
            protocol::{collapse_runs, expand_runs, StyledRun},
            session::agent::Size,
        };
        let uri = "https://github.com/org/repo";
        let mut parser = vt100::Parser::new(2, 5, 0);
        parser.process(format!("\x1b]8;;{uri}\x07Hi\x1b]8;;\x07!").as_bytes());
        let cells = crate::session::pty::styled_cells(parser.screen(), Size::new(5, 2));
        let serialized = serde_json::to_string(&collapse_runs(&cells[0][..3])).unwrap();
        let runs: Vec<StyledRun> = serde_json::from_str(&serialized).unwrap();
        let rendered = render_styled_row(&expand_runs(&runs));
        assert_eq!(rendered, format!("\x1b]8;;{uri}\x1b\\Hi\x1b]8;;\x1b\\!"));
        assert_eq!(visible_width(&rendered), 3);
    }
}
