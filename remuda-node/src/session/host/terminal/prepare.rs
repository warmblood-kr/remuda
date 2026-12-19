//! Host-only terminal preparation; not yet wired into PtyAgent.
use crate::session::host::terminal::strings::Strings;
use crate::session::host::terminal::viewport::{Modes, RenderingProfile, Viewport};
use crate::session::program_status::Tracker;
use crate::session::pty::{trace_terminal, Recovery};
use remuda_core::session::agent::{
    Cursor, MouseEncoding, MouseMode, MouseState, VersionedSnapshot,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
const PARSE_BUDGET: usize = 4096;
const MAX_CELLS: usize = 65_536;
/// Scrollback a host keeps, as an in-process session does.
pub(crate) const HISTORY_ROWS: usize = 10_000;
/// The history older daemons accept in a viewport; a plain `Viewport` is
/// clamped to it so they keep working against a newer host.
pub(crate) const LEGACY_HISTORY_ROWS: u16 = 1000;
const MAX_HISTORY_CELLS: usize = HISTORY_ROWS * 1000;
const MAX_QUERIES: usize = 32;
#[derive(Default)]
struct Queries {
    replies: VecDeque<Vec<u8>>,
    overflow: u64,
    status: Tracker,
    recovery: Recovery,
}
impl vt100::Callbacks for Queries {
    fn reset(&mut self, _: &mut vt100::Screen) {
        self.recovery.reset();
        self.status = Tracker::default();
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if params == [b"7501".as_slice(), b"?".as_slice()] {
            self.push_reply(b"\x1b]7501;?\x1b\\".to_vec());
        }
        self.status.observe(params);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if i1.is_none()
            && i2.is_none()
            && c == 'c'
            && (params.is_empty() || params == [&[0_u16][..]])
        {
            self.push_reply(b"\x1b[?1;2c".to_vec());
        }
        if i1.is_none() && i2.is_none() && c == 'n' && params == [&[6_u16][..]] {
            let (row, col) = screen.cursor_position();
            self.push_reply(
                format!("\x1b[{};{}R", row + 1, col.min(screen.size().1 - 1) + 1).into_bytes(),
            );
        }
    }
}
impl Queries {
    fn push_reply(&mut self, reply: Vec<u8>) {
        if self.replies.len() == MAX_QUERIES {
            self.overflow = self.overflow.saturating_add(1);
        } else {
            self.replies.push_back(reply);
        }
    }
}
pub(crate) struct Terminal {
    parser: vt100::Parser<Queries>,
    strings: Strings,
    history: usize,
    generation: u64,
    scrollback_total: AtomicUsize,
}
impl Terminal {
    pub fn validate_geometry(rows: u16, cols: u16, history: usize) -> Result<(), &'static str> {
        geometry(rows, cols, history)
    }
    pub fn new(rows: u16, cols: u16, history: usize) -> Result<Self, &'static str> {
        geometry(rows, cols, history)?;
        Ok(Self {
            parser: vt100::Parser::new_with_callbacks(rows, cols, history, Queries::default()),
            strings: Strings::default(),
            history,
            generation: 0,
            scrollback_total: AtomicUsize::new(0),
        })
    }
    /// Consume at most one budget; caller must release its lock/yield before
    /// continuing. This is a work limit, not a measured latency guarantee.
    pub fn process(&mut self, bytes: &[u8]) -> Result<usize, &'static str> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let next = self
            .generation
            .checked_add(1)
            .ok_or("terminal generation exhausted")?;
        let count = bytes.len().min(PARSE_BUDGET);
        let (rows, cols) = self.parser.screen().size();
        let was_degraded = self.needs_redraw();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.strings.feed(&bytes[..count], |bytes| {
                crate::session::pty::process_output(
                    &mut self.parser,
                    bytes,
                    &self.scrollback_total,
                );
            });
            if self
                .parser
                .callbacks()
                .recovery
                .restored(self.parser.screen())
            {
                self.parser.callbacks_mut().recovery = Recovery::Ready;
            }
        }));
        if result.is_err() {
            eprintln!("remuda session host: parser reset during output grid={cols}x{rows} generation={next}");
            self.invalidate(rows, cols);
        } else if was_degraded && !self.needs_redraw() {
            trace_terminal("host_parser_recovered_from_ris", (rows, cols), next);
        }
        self.generation = next;
        Ok(count)
    }
    pub fn prepare_resize(&self, rows: u16, cols: u16) -> Result<u64, &'static str> {
        geometry(rows, cols, self.history)?;
        self.generation
            .checked_add(1)
            .ok_or("terminal generation exhausted")
    }
    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<(), &'static str> {
        let next = self.prepare_resize(rows, cols)?;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.parser.screen_mut().set_size(rows, cols);
        }))
        .is_err()
        {
            eprintln!("remuda session host: parser reset during resize grid={cols}x{rows} generation={next}");
            self.invalidate(rows, cols);
        }
        self.generation = next;
        trace_terminal("host_resize_committed", (rows, cols), next);
        Ok(())
    }
    fn invalidate(&mut self, rows: u16, cols: u16) {
        self.parser = vt100::Parser::new_with_callbacks(
            rows,
            cols,
            self.history,
            Queries {
                recovery: Recovery::Lost,
                ..Queries::default()
            },
        );
        self.strings = Strings::default();
        self.scrollback_total.store(0, Ordering::Relaxed);
    }
    pub fn needs_redraw(&self) -> bool {
        self.parser.callbacks().recovery.pending()
    }
    pub fn snapshot(&mut self, scrollback: usize) -> VersionedSnapshot {
        let viewport = self.viewport(scrollback);
        let generation = viewport.generation;
        VersionedSnapshot {
            snapshot: viewport.into_screen(),
            output_version: Some(generation),
            instance_id: None,
            modes: None,
        }
    }
    pub fn viewport(&mut self, scrollback: usize) -> Viewport {
        let (rows, cols) = self.parser.screen().size();
        let screen = self.parser.screen_mut();
        let previous = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let history_len = screen.scrollback() as u16;
        screen.set_scrollback(previous);
        let (cells, wrapped, cursor, offset, modes) =
            crate::session::pty::with_scrollback(screen, scrollback, |screen| {
                let (row, col) = crate::session::pty::display_cursor(screen);
                (
                    crate::session::pty::styled_cells_in(screen, rows, cols),
                    (0..rows).map(|row| screen.row_wrapped(row)).collect(),
                    Cursor {
                        row,
                        col,
                        visible: screen.scrollback() == 0 && !screen.hide_cursor(),
                    },
                    screen.scrollback() as u16,
                    modes(screen),
                )
            });
        Viewport {
            schema: 1,
            rendering_profile: RenderingProfile::Vt100Fixed22,
            generation: self.generation,
            rows,
            cols,
            offset,
            history_len,
            history_total: self.scrollback_total.load(Ordering::Relaxed) as u64,
            cells,
            wrapped,
            cursor,
            modes,
        }
    }
    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    #[cfg(test)]
    pub fn invalidate_fixture(&mut self) {
        let (rows, cols) = self.screen().size();
        self.invalidate(rows, cols);
        self.generation += 1;
    }
    #[cfg(test)]
    pub fn generation_fixture(&mut self, generation: u64) {
        self.generation = generation;
    }
    pub fn take_control_reply(&mut self) -> Option<Vec<u8>> {
        self.parser.callbacks_mut().replies.pop_front()
    }
    pub fn program_status(&self) -> Option<remuda_core::session::agent::ProgramStatusObservation> {
        self.parser.callbacks().status.observation()
    }
    /// Runtime must expose these explicit unsupported/degraded counters;
    /// overflowing terminal replies cannot be reported as a healthy session.
    pub fn health(&self) -> (u64, u64) {
        (self.strings.unsupported, self.parser.callbacks().overflow)
    }
}
fn modes(screen: &vt100::Screen) -> Modes {
    Modes {
        mouse: MouseState {
            mode: match screen.mouse_protocol_mode() {
                vt100::MouseProtocolMode::None => MouseMode::None,
                vt100::MouseProtocolMode::Press => MouseMode::Press,
                vt100::MouseProtocolMode::PressRelease => MouseMode::PressRelease,
                vt100::MouseProtocolMode::ButtonMotion => MouseMode::ButtonMotion,
                vt100::MouseProtocolMode::AnyMotion => MouseMode::AnyMotion,
            },
            encoding: match screen.mouse_protocol_encoding() {
                vt100::MouseProtocolEncoding::Default => MouseEncoding::Default,
                vt100::MouseProtocolEncoding::Utf8 => MouseEncoding::Utf8,
                vt100::MouseProtocolEncoding::Sgr => MouseEncoding::Sgr,
            },
            bracketed_paste: screen.bracketed_paste(),
        },
        application_cursor: screen.application_cursor(),
        application_keypad: screen.application_keypad(),
        alternate_screen: screen.alternate_screen(),
    }
}

fn geometry(rows: u16, cols: u16, history: usize) -> Result<(), &'static str> {
    if rows == 0
        || cols == 0
        || rows > 500
        || cols > 1000
        || usize::from(rows) * usize::from(cols) > MAX_CELLS
        || history > HISTORY_ROWS
        || history
            .checked_mul(usize::from(cols))
            .is_none_or(|cells| cells > MAX_HISTORY_CELLS)
    {
        return Err("host terminal geometry budget exceeded");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn feed(terminal: &mut Terminal, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let count = terminal.process(bytes).unwrap();
            bytes = &bytes[count..];
        }
    }
    #[test]
    fn fixed_width_bottom_row_replacement_and_reattach() {
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        feed(
            &mut terminal,
            b"primary\x1b[?1049h\x1b[1;1Hsentinel\x1b[?2004h",
        );
        let lines = ["X".repeat(79), format!("{}界", "X".repeat(78))];
        for line in lines.iter().cycle().take(6) {
            feed(&mut terminal, b"\x1b[24;1H\x1b[2K");
            feed(&mut terminal, line.as_bytes());
            assert_eq!(
                terminal.screen().contents().lines().next(),
                Some("sentinel")
            );
            let viewport = terminal.viewport(0);
            let mut attached = vt100::Parser::new(24, 80, 0);
            attached.process(&terminal.screen().state_formatted());
            assert_eq!(attached.screen().contents(), terminal.screen().contents());
            assert_eq!(
                attached.screen().cursor_position(),
                terminal.screen().cursor_position()
            );
            assert_eq!(
                attached.screen().bracketed_paste(),
                viewport.modes.mouse.bracketed_paste
            );
            feed(&mut terminal, b"\r\x1b[2Kshort");
            assert_eq!(terminal.screen().contents().lines().last(), Some("short"));
            assert_eq!(terminal.screen().cursor_position(), (23, 5));
        }
        // An 81st column really does wrap and scroll. A subsequent absolute
        // rewrite must clear pending wrap and remain on the bottom row.
        feed(&mut terminal, b"\x1b[24;1H");
        feed(&mut terminal, &[b'A'; 81]);
        assert_eq!(terminal.screen().cursor_position(), (23, 1));
        feed(&mut terminal, b"\x1b[24;1H\x1b[2Kshort");
        assert_eq!(terminal.screen().cursor_position(), (23, 5));
        assert_eq!(
            terminal.screen().rows(0, 80).last().as_deref(),
            Some("short")
        );
        feed(&mut terminal, b"\x1b[?1049l");
        assert_eq!(terminal.screen().contents(), "primary");
        assert_eq!(terminal.screen().cursor_position(), (0, 7));
    }

    #[test]
    fn fixed_width_no_wrap_bottom_row_overwrites_the_margin() {
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        feed(&mut terminal, b"\x1b[?1049h\x1b[1;1Hsentinel\x1b[?7l");
        for suffix in ["7", "89", "abc"] {
            feed(&mut terminal, b"\x1b[24;1H\x1b[2K");
            feed(&mut terminal, "X".repeat(78).as_bytes());
            feed(&mut terminal, suffix.as_bytes());
            assert_eq!(
                terminal.screen().contents().lines().next(),
                Some("sentinel"),
                "suffix {suffix}"
            );
            assert_eq!(
                terminal
                    .screen()
                    .contents()
                    .lines()
                    .last()
                    .unwrap()
                    .chars()
                    .last(),
                suffix.chars().last()
            );
            let mut attached = vt100::Parser::new(24, 80, 0);
            attached.process(&terminal.screen().state_formatted());
            feed(&mut terminal, b"z");
            attached.process(b"z");
            assert_eq!(
                terminal.screen().contents().lines().next(),
                Some("sentinel")
            );
            assert_eq!(attached.screen().contents(), terminal.screen().contents());
            feed(&mut terminal, b"\r\x1b[2Kshort");
            assert_eq!(terminal.screen().contents().lines().last(), Some("short"));
        }
    }

    #[test]
    fn cutting_an_edge_glyph_on_resize_keeps_the_rest_of_the_grid() {
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        feed(&mut terminal, "before\x1b[?2004h\x1b[1;79H가".as_bytes());
        terminal.resize(24, 79).unwrap();
        assert!(!terminal.screen().cell(0, 78).unwrap().is_wide());
        feed(&mut terminal, b"\x1b[1;79Hx");
        assert_eq!(terminal.screen().cell(0, 78).unwrap().contents(), "x");
        assert!(terminal.screen().contents().starts_with("before"));
        assert!(terminal.screen().bracketed_paste());
        assert!(!terminal.needs_redraw());
    }

    #[test]
    fn partial_repaint_and_resize_do_not_certify_a_lost_baseline() {
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        feed(&mut terminal, b"previous\x1b[?2004h");
        terminal.invalidate(24, 80);
        feed(&mut terminal, b"\x1b[2J\x1b[Hpartial");
        assert!(terminal.needs_redraw());
        terminal.resize(24, 79).unwrap();
        assert!(terminal.needs_redraw());
        // RIS is recognized by the parser, not by scanning bytes in an OSC.
        feed(&mut terminal, b"\x1b]52;c;data\x18");
        assert!(terminal.needs_redraw());
        feed(&mut terminal, b"\x1b");
        assert!(terminal.needs_redraw());
        feed(&mut terminal, b"c");
        assert!(terminal.needs_redraw());
        feed(&mut terminal, b"\x1b[?2004h\x1b[24;72H");
        assert!(terminal.needs_redraw());
        feed(&mut terminal, b"restored");
        assert!(!terminal.needs_redraw());
        let frame = terminal.viewport(0);
        assert_eq!(frame.cells[23][71].text, "r");
        assert_eq!((frame.cursor.row, frame.cursor.col), (23, 78));
        assert!(frame.modes.mouse.bracketed_paste);
    }

    #[test]
    fn program_status_query_reply_precedes_device_attributes_at_all_splits() {
        let bytes = b"\x1b]7501;?\x1b\\\x1b[c";
        for split in 0..=bytes.len() {
            let mut terminal = Terminal::new(24, 80, 10).unwrap();
            feed(&mut terminal, &bytes[..split]);
            feed(&mut terminal, &bytes[split..]);
            assert_eq!(
                terminal.take_control_reply(),
                Some(b"\x1b]7501;?\x1b\\".to_vec())
            );
            assert_eq!(terminal.take_control_reply(), Some(b"\x1b[?1;2c".to_vec()));
        }
    }

    #[test]
    fn mixed_terminal_queries_preserve_source_order() {
        let input = b"\x1b[6n\x1b]7501;?\x1b\\\x1b[c\x1b[6n";
        for split in 0..=input.len() {
            let mut terminal = Terminal::new(24, 80, 10).unwrap();
            feed(&mut terminal, &input[..split]);
            feed(&mut terminal, &input[split..]);
            let mut bytes = Vec::new();
            while let Some(reply) = terminal.take_control_reply() {
                bytes.extend(reply);
            }
            assert_eq!(bytes, b"\x1b[1;1R\x1b]7501;?\x1b\\\x1b[?1;2c\x1b[1;1R");
        }
    }

    #[test]
    fn mixed_query_overflow_is_reported() {
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        feed(&mut terminal, &b"\x1b]7501;?\x07".repeat(MAX_QUERIES));
        feed(&mut terminal, b"\x1b[c\x1b[6n");
        assert_eq!(terminal.health(), (0, 2));
    }

    #[test]
    fn query_positions_and_modes_survive_every_byte_split() {
        let bytes =
            "abc\x1b[6ndef\x1b[6n\r\n\u{754c}e\u{301}\x1b[?2004h\x1b[?1049halt\x1b[?1049l\x1b[?25l"
                .as_bytes();
        let mut reference = vt100::Parser::new(24, 80, 10);
        reference.process(bytes);
        for split in 0..=bytes.len() {
            let mut terminal = Terminal::new(24, 80, 10).unwrap();
            feed(&mut terminal, &bytes[..split]);
            feed(&mut terminal, &bytes[split..]);
            assert_eq!(terminal.take_control_reply(), Some(b"\x1b[1;4R".to_vec()));
            assert_eq!(terminal.take_control_reply(), Some(b"\x1b[1;7R".to_vec()));
            assert_eq!(terminal.take_control_reply(), None);
            assert_eq!(
                terminal.screen().state_formatted(),
                reference.screen().state_formatted()
            );
            assert_eq!(terminal.health(), (0, 0));
        }
    }
    #[test]
    fn program_status_is_recorded_and_a_query_preserves_it() {
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        feed(&mut terminal, b"\x1b]7501;?\x1b\\\x1b]7501;?\x07");
        assert!(terminal.program_status().is_none());

        feed(
            &mut terminal,
            b"\x1b]7501;state=blocked:app=claude-code:kind=question\x1b\\",
        );
        let observed = terminal.program_status().expect("blocked status");
        assert_eq!(
            observed.status.state,
            remuda_core::session::agent::ProgramState::Blocked
        );
        assert_eq!(
            observed.status.kind,
            Some(remuda_core::session::agent::ProgramBlockKind::Question)
        );
        feed(&mut terminal, b"\x1b]7501;state=bogus\x1b\\");
        assert_eq!(
            terminal.program_status().unwrap().status.state,
            remuda_core::session::agent::ProgramState::Blocked,
            "malformed records keep the last status"
        );
        feed(&mut terminal, b"\x1b]7501;state=clear\x07");
        assert!(terminal.program_status().is_none());
    }

    #[test]
    fn work_geometry_reply_limits_and_generation_are_explicit() {
        assert!(Terminal::new(u16::MAX, 80, 10).is_err());
        assert!(Terminal::new(500, 1000, 1000).is_err());
        let mut terminal = Terminal::new(24, 80, 10).unwrap();
        assert_eq!(
            terminal.process(&vec![b'x'; PARSE_BUDGET + 1]).unwrap(),
            PARSE_BUDGET
        );
        assert_eq!(terminal.generation(), 1);
        assert!(terminal.resize(0, 0).is_err());
        terminal.resize(25, 81).unwrap();
        assert_eq!(terminal.generation(), 2);
        feed(&mut terminal, &b"\x1b[6n".repeat(MAX_QUERIES + 1));
        assert_eq!(terminal.health(), (0, 1));
        assert_eq!(terminal.parser.callbacks().replies.len(), MAX_QUERIES);
        terminal.generation = u64::MAX;
        assert!(terminal.process(b"no").is_err());
    }
}
