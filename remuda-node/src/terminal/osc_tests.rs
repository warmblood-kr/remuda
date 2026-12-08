use super::output::{render_styled_row, visible_width};

#[test]
fn osc_targets_follow_their_cells_through_overwrite_and_scrollback() {
    let uri = "remuda:///guide.md";
    let mut parser = vt100::Parser::new(2, 10, 3);
    parser.process(format!("\x1b]8;;{uri}\x1b\\AB\x1b]8;;\x1b\\C").as_bytes());
    assert_eq!(parser.screen().cell(0, 0).unwrap().hyperlink(), Some(uri));
    assert_eq!(parser.screen().cell(0, 2).unwrap().hyperlink(), None);
    parser.process(b"\rX\r\n\r\n");
    parser.screen_mut().set_scrollback(1);
    let overwritten = parser.screen().cell(0, 0).unwrap();
    assert_eq!(overwritten.contents(), "X");
    assert_eq!(overwritten.hyperlink(), None);
    assert_eq!(parser.screen().cell(0, 1).unwrap().hyperlink(), Some(uri));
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
