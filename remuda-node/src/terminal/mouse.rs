//! Parsing for the SGR mouse reports emitted by terminals during direct attach.

use remuda_core::session::agent::{MouseEncoding, MouseMode, MouseState};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SgrMouse {
    pub button: u16,
    pub x: u16,
    pub y: u16,
    pub release: bool,
}

pub fn wheel_delta(event: SgrMouse) -> Option<isize> {
    if event.button & 0x40 == 0 {
        None
    } else if event.button & 1 == 0 {
        Some(3)
    } else {
        Some(-3)
    }
}

pub fn scroll_offset(current: usize, delta: isize, limit: usize) -> usize {
    if delta >= 0 {
        current.saturating_add(delta as usize).min(limit)
    } else {
        current.saturating_sub(delta.unsigned_abs())
    }
}

/// Keep a scrolled offset attached to the same absolute history rows as output
/// grows, or pinned to the oldest row once retained history is full.
pub(crate) fn anchor_offset_to_new_history(
    offset: usize,
    previous_total: usize,
    current_total: usize,
    current_rows: usize,
) -> usize {
    if offset == 0 {
        0
    } else {
        offset
            .saturating_add(current_total.saturating_sub(previous_total))
            .min(current_rows)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MouseAction {
    Forward(Vec<u8>),
    Scroll(usize),
    Ignore,
}

pub fn route_mouse_event(
    event: SgrMouse,
    state: MouseState,
    mouse_on: bool,
    current_offset: usize,
) -> MouseAction {
    if !mouse_on {
        return MouseAction::Forward(
            format!(
                "\x1b[<{};{};{}{term}",
                event.button,
                event.x,
                event.y,
                term = if event.release { 'm' } else { 'M' }
            )
            .into_bytes(),
        );
    }
    if state.mode == MouseMode::None {
        return match wheel_delta(event) {
            Some(delta) => {
                let next = scroll_offset(current_offset, delta, 10_000);
                if next == current_offset {
                    MouseAction::Ignore
                } else {
                    MouseAction::Scroll(next)
                }
            }
            None => MouseAction::Ignore,
        };
    }
    encode_for_child(event, state).map_or(MouseAction::Ignore, MouseAction::Forward)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputToken {
    Bytes(Vec<u8>),
    Mouse(SgrMouse),
    /// A bracketed paste, markers included; it bypasses mouse parsing and
    /// hotkeys. An embedded end marker closes the child's paste early, as
    /// it does in a regular terminal.
    Paste(PasteChunk),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PasteChunk {
    pub bytes: Vec<u8>,
    /// True when this token contains the opening marker.
    pub starts: bool,
    /// True when this token contains the parser-recognized closing marker.
    pub ends: bool,
}

const PASTE_START: &[u8] = b"\x1b[200~";
pub(crate) const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Default)]
pub struct SgrParser {
    pending: Vec<u8>,
    pending_since: Option<std::time::Instant>,
    paste_last_input_at: Option<std::time::Instant>,
    paste_scan_offset: usize,
    in_paste: bool,
    paste_token_started: bool,
}

const ESC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(25);
const PASTE_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);
const PASTE_HARD_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const PASTE_BUFFER_LIMIT: usize = 1024 * 1024;

/// Translate a host SGR event into the live child terminal's selected wire
/// format. Unsupported release or motion reports are omitted.
pub fn encode_for_child(event: SgrMouse, state: MouseState) -> Option<Vec<u8>> {
    if state.mode == MouseMode::None || (event.release && state.mode == MouseMode::Press) {
        return None;
    }
    let motion = event.button & 32 != 0;
    if motion && matches!(state.mode, MouseMode::Press | MouseMode::PressRelease) {
        return None;
    }
    if motion && state.mode == MouseMode::ButtonMotion && event.button & 3 == 3 {
        return None;
    }
    let xterm = if event.release {
        (event.button & !3) | 3
    } else {
        event.button
    };
    let (x, y) = (event.x, event.y);
    Some(match state.encoding {
        MouseEncoding::Sgr => format!(
            "\x1b[<{xterm};{x};{}{term}",
            y,
            term = if event.release { 'm' } else { 'M' }
        )
        .into_bytes(),
        MouseEncoding::Default => {
            let coords = [x.saturating_add(32), y.saturating_add(32)];
            if x > 223 || y > 223 || xterm > 223 {
                return None;
            }
            vec![
                0x1b,
                b'[',
                b'M',
                (xterm + 32) as u8,
                coords[0] as u8,
                coords[1] as u8,
            ]
        }
        MouseEncoding::Utf8 => {
            let mut bytes = b"\x1b[M".to_vec();
            for value in [xterm + 32, x + 32, y + 32] {
                let ch = char::from_u32(value as u32)?;
                let mut encoded = [0; 4];
                bytes.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
            }
            bytes
        }
    })
}

impl SgrParser {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<InputToken> {
        let now = std::time::Instant::now();
        if self.in_paste {
            self.pending_since = Some(now);
            self.paste_last_input_at = Some(now);
        } else if self.pending.is_empty() && bytes.contains(&0x1b) {
            self.pending_since = Some(now);
        }
        self.pending.extend_from_slice(bytes);
        let tokens = self.parse(false);
        if self.in_paste {
            self.paste_last_input_at = Some(now);
        }
        if self.pending.is_empty() {
            self.pending_since = None;
        }
        tokens
    }

    pub fn finish(&mut self) -> Vec<InputToken> {
        let tokens = self.parse(true);
        self.pending_since = None;
        self.paste_last_input_at = None;
        self.in_paste = false;
        self.paste_token_started = false;
        tokens
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn paste_open(&self) -> bool {
        self.in_paste
    }

    pub fn paste_idle_at_least(&self, duration: std::time::Duration) -> bool {
        self.in_paste
            && self
                .paste_last_input_at
                .is_some_and(|since| since.elapsed() >= duration)
    }

    /// Find a hotkey byte outside bracketed paste spans, accounting for a
    /// marker prefix buffered by the previous read.
    pub fn first_byte_outside_paste(&self, bytes: &[u8], target: u8) -> Option<usize> {
        let prefix_len = self.pending.len().min(PASTE_START.len() - 1);
        let mut scan = self.pending[self.pending.len() - prefix_len..].to_vec();
        scan.extend_from_slice(bytes);
        let mut in_paste = self.in_paste;
        let mut at = 0;
        while at < scan.len() {
            if in_paste && scan[at..].starts_with(PASTE_END) {
                in_paste = false;
                at += PASTE_END.len();
            } else if !in_paste && scan[at..].starts_with(PASTE_START) {
                in_paste = true;
                at += PASTE_START.len();
            } else {
                if !in_paste && scan[at] == target && at >= prefix_len {
                    return Some(at - prefix_len);
                }
                at += 1;
            }
        }
        None
    }

    pub fn timeout_remaining(&self) -> Option<std::time::Duration> {
        let timeout = if self.in_paste {
            PASTE_IDLE_TIMEOUT
        } else {
            ESC_TIMEOUT
        };
        let pending = self
            .pending_since
            .map(|since| timeout.saturating_sub(since.elapsed()));
        let hard = self.in_paste.then(|| {
            self.paste_last_input_at
                .map(|since| PASTE_HARD_IDLE_TIMEOUT.saturating_sub(since.elapsed()))
                .unwrap_or(PASTE_HARD_IDLE_TIMEOUT)
        });
        match (pending, hard) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    pub fn flush_expired(&mut self) -> Vec<InputToken> {
        let timeout = if self.in_paste {
            PASTE_IDLE_TIMEOUT
        } else {
            ESC_TIMEOUT
        };
        if self.in_paste
            && self
                .paste_last_input_at
                .is_some_and(|since| since.elapsed() >= PASTE_HARD_IDLE_TIMEOUT)
        {
            self.in_paste = false;
            self.pending_since = None;
            self.paste_last_input_at = None;
            self.paste_scan_offset = 0;
            let pending = std::mem::take(&mut self.pending);
            let tokens = self.close_paste(pending);
            self.in_paste = false;
            tokens
        } else if self
            .pending_since
            .is_some_and(|since| since.elapsed() >= timeout)
        {
            if self.in_paste {
                let held = longest_suffix_prefix(&self.pending, PASTE_END);
                let safe_len = self.pending.len().saturating_sub(held);
                let chunk = self.drain_paste_prefix(safe_len);
                self.pending_since = (!self.pending.is_empty()).then(std::time::Instant::now);
                if chunk.is_empty() {
                    Vec::new()
                } else {
                    vec![self.paste_chunk(chunk, false)]
                }
            } else {
                self.finish()
            }
        } else {
            Vec::new()
        }
    }

    fn parse(&mut self, finishing: bool) -> Vec<InputToken> {
        let mut out = Vec::new();
        loop {
            if self.in_paste {
                if self.parse_paste(&mut out, finishing) {
                    continue;
                }
                break;
            }
            let Some(at) = self.pending.iter().position(|&b| b == 0x1b) else {
                if !self.pending.is_empty() {
                    out.push(InputToken::Bytes(std::mem::take(&mut self.pending)));
                }
                break;
            };
            if at > 0 {
                out.push(InputToken::Bytes(self.pending.drain(..at).collect()));
            }
            if self.pending.starts_with(PASTE_START) {
                self.in_paste = true;
                self.paste_token_started = false;
                self.paste_last_input_at = Some(std::time::Instant::now());
                self.paste_scan_offset = 0;
                continue;
            }
            if PASTE_START.starts_with(&self.pending) {
                if finishing {
                    out.push(InputToken::Bytes(std::mem::take(&mut self.pending)));
                }
                break;
            }
            if self.pending.len() == 1 {
                if finishing {
                    out.push(InputToken::Bytes(std::mem::take(&mut self.pending)));
                }
                break;
            }
            if self.pending[1] != b'[' {
                out.push(InputToken::Bytes(std::mem::take(&mut self.pending)));
                continue;
            }
            if self.pending.len() == 2 {
                if finishing {
                    out.push(InputToken::Bytes(std::mem::take(&mut self.pending)));
                }
                break;
            }
            if self.pending[2] != b'<' {
                if let Some(end) = self.pending[2..]
                    .iter()
                    .position(|b| (0x40..=0x7e).contains(b))
                {
                    let len = end + 3;
                    out.push(InputToken::Bytes(self.pending.drain(..len).collect()));
                    continue;
                }
                // Once the third byte is not `<`, this cannot become an SGR
                // mouse report. Preserve it now; the input loop must not wait.
                out.push(InputToken::Bytes(std::mem::take(&mut self.pending)));
                continue;
            }
            match parse_sgr(&self.pending) {
                Parse::Incomplete if !finishing => break,
                Parse::Incomplete | Parse::Invalid => {
                    out.push(InputToken::Bytes(vec![self.pending.remove(0)]));
                }
                Parse::Mouse(mouse, len) => {
                    self.pending.drain(..len);
                    out.push(InputToken::Mouse(mouse));
                }
            }
        }
        let mut merged = Vec::with_capacity(out.len());
        for token in out {
            match token {
                InputToken::Bytes(bytes)
                    if matches!(merged.last_mut(), Some(InputToken::Bytes(_))) =>
                {
                    if let Some(InputToken::Bytes(previous)) = merged.last_mut() {
                        previous.extend(bytes);
                    }
                }
                other => merged.push(other),
            }
        }
        merged
    }

    /// Consume available paste input; return whether parsing can continue.
    fn parse_paste(&mut self, out: &mut Vec<InputToken>, finishing: bool) -> bool {
        let search_from = self.paste_scan_offset.min(self.pending.len());
        let end = self.pending[search_from..]
            .windows(PASTE_END.len())
            .position(|window| window == PASTE_END)
            .map(|offset| search_from + offset);
        if let Some(end) = end {
            let len = end + PASTE_END.len();
            if len <= PASTE_BUFFER_LIMIT {
                let bytes = self.pending.drain(..len).collect();
                out.push(self.paste_chunk(bytes, true));
                self.in_paste = false;
                self.paste_last_input_at = None;
                self.paste_scan_offset = 0;
            } else {
                let bytes = self.drain_paste_prefix(end.min(PASTE_BUFFER_LIMIT));
                out.push(self.paste_chunk(bytes, false));
            }
            return true;
        }
        self.paste_scan_offset = self.pending.len().saturating_sub(PASTE_END.len() - 1);
        if self.pending.len() > PASTE_BUFFER_LIMIT {
            let held = longest_suffix_prefix(&self.pending, PASTE_END);
            let safe_len = self.pending.len().saturating_sub(held);
            let chunk = safe_len.min(PASTE_BUFFER_LIMIT);
            if chunk > 0 {
                let bytes = self.drain_paste_prefix(chunk);
                out.push(self.paste_chunk(bytes, false));
                return true;
            }
        }
        if finishing {
            let pending = std::mem::take(&mut self.pending);
            out.extend(self.close_paste(pending));
            self.in_paste = false;
            self.paste_scan_offset = 0;
            return true;
        }
        false
    }

    fn drain_paste_prefix(&mut self, len: usize) -> Vec<u8> {
        let chunk = self.pending.drain(..len).collect();
        self.paste_scan_offset = self.paste_scan_offset.saturating_sub(len);
        chunk
    }

    fn paste_chunk(&mut self, bytes: Vec<u8>, ends: bool) -> InputToken {
        let chunk = PasteChunk {
            bytes,
            starts: !self.paste_token_started,
            ends,
        };
        self.paste_token_started = !ends;
        InputToken::Paste(chunk)
    }

    fn close_paste(&mut self, mut bytes: Vec<u8>) -> Vec<InputToken> {
        let mut tokens = Vec::new();
        let final_chunk_limit = PASTE_BUFFER_LIMIT - PASTE_END.len();
        while bytes.len() > final_chunk_limit {
            let chunk_len = (bytes.len() - final_chunk_limit).min(PASTE_BUFFER_LIMIT);
            tokens.push(self.paste_chunk(bytes.drain(..chunk_len).collect(), false));
        }
        bytes.extend_from_slice(PASTE_END);
        tokens.push(self.paste_chunk(bytes, true));
        tokens
    }
}

fn longest_suffix_prefix(bytes: &[u8], prefix: &[u8]) -> usize {
    (1..=bytes.len().min(prefix.len()))
        .rev()
        .find(|&len| bytes[bytes.len() - len..] == prefix[..len])
        .unwrap_or(0)
}

enum Parse {
    Incomplete,
    Invalid,
    Mouse(SgrMouse, usize),
}

fn parse_sgr(bytes: &[u8]) -> Parse {
    let mut values = [0u16; 3];
    let mut field = 0;
    let mut digits = 0;
    for (i, &byte) in bytes.iter().enumerate().skip(3) {
        match byte {
            b'0'..=b'9' => {
                digits += 1;
                let Some(value) = values[field]
                    .checked_mul(10)
                    .and_then(|v| v.checked_add((byte - b'0') as u16))
                else {
                    return Parse::Invalid;
                };
                values[field] = value;
            }
            b';' if field < 2 && digits > 0 => {
                field += 1;
                digits = 0;
            }
            b'M' | b'm' if field == 2 && digits > 0 => {
                if values[1] == 0 || values[2] == 0 {
                    return Parse::Invalid;
                }
                return Parse::Mouse(
                    SgrMouse {
                        button: values[0],
                        x: values[1],
                        y: values[2],
                        release: byte == b'm',
                    },
                    i + 1,
                );
            }
            _ => return Parse::Invalid,
        }
    }
    Parse::Incomplete
}

#[cfg(test)]
mod tests {
    use super::{
        anchor_offset_to_new_history, encode_for_child, route_mouse_event, scroll_offset,
        wheel_delta, InputToken, MouseAction, SgrMouse, SgrParser, PASTE_END,
    };
    use remuda_core::session::agent::{MouseEncoding, MouseMode, MouseState};

    fn paste_token(bytes: &[u8], starts: bool, ends: bool) -> InputToken {
        InputToken::Paste(super::PasteChunk {
            bytes: bytes.to_vec(),
            starts,
            ends,
        })
    }

    #[test]
    fn parses_a_fragmented_wheel_report_without_changing_surrounding_keys() {
        let mut parser = SgrParser::default();
        assert_eq!(
            parser.feed(b"j\x1b[<64;"),
            vec![InputToken::Bytes(b"j".to_vec())]
        );
        assert_eq!(
            parser.feed(b"12;9M"),
            vec![InputToken::Mouse(SgrMouse {
                button: 64,
                x: 12,
                y: 9,
                release: false
            })]
        );
        assert_eq!(
            parser.feed(b"\x1b[A"),
            vec![InputToken::Bytes(b"\x1b[A".to_vec())]
        );
    }

    #[test]
    fn malformed_mouse_like_input_is_preserved_byte_for_byte() {
        let mut parser = SgrParser::default();
        let input = b"\x1b[<nopeM";
        assert_eq!(parser.feed(input), vec![InputToken::Bytes(input.to_vec())]);
    }

    #[test]
    fn esc_deadline_and_alt_key_disambiguation() {
        let mut parser = SgrParser::default();
        assert!(parser.feed(b"\x1b").is_empty());
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(
            parser.flush_expired(),
            vec![InputToken::Bytes(b"\x1b".to_vec())]
        );
        assert_eq!(parser.feed(b"x"), vec![InputToken::Bytes(b"x".to_vec())]);
        let mut parser = SgrParser::default();
        assert_eq!(
            parser.feed(b"\x1bx"),
            vec![InputToken::Bytes(b"\x1bx".to_vec())]
        );
    }

    #[test]
    fn split_bracketed_paste_preserves_sgr_and_hotkey_bytes() {
        let mut parser = SgrParser::default();
        assert!(parser.feed(b"\x1b[20").is_empty());
        assert!(parser.feed(b"0~\x1b[<64;1;2M\x1d\x1b[20").is_empty());
        assert_eq!(
            parser.feed(b"1~\x1b[<64;2;3M"),
            vec![
                paste_token(b"\x1b[200~\x1b[<64;1;2M\x1d\x1b[201~", true, true),
                InputToken::Mouse(SgrMouse {
                    button: 64,
                    x: 2,
                    y: 3,
                    release: false
                })
            ]
        );
    }

    #[test]
    fn bracketed_paste_is_one_intact_token() {
        let mut parser = SgrParser::default();
        assert_eq!(
            parser.feed(b"\x1b[200~first line\nsecond line\x1b[201~"),
            vec![paste_token(
                b"\x1b[200~first line\nsecond line\x1b[201~",
                true,
                true
            )]
        );
    }

    #[test]
    fn stalled_paste_flushes_chunk_but_keeps_late_tail_in_paste() {
        let mut parser = SgrParser::default();
        let initial = b"\x1b[200~unfinished paste";
        assert!(parser.feed(initial).is_empty());

        parser.pending_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        assert_eq!(
            parser.flush_expired(),
            vec![paste_token(b"\x1b[200~unfinished paste", true, false)]
        );
        assert!(parser.paste_open());
        assert!(parser.feed(b"tail\n").is_empty());
        parser.pending_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        parser.paste_last_input_at = parser.pending_since;
        assert_eq!(
            parser.flush_expired(),
            vec![paste_token(b"tail\n", false, false)]
        );
        assert!(parser.paste_open());
        parser.pending_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(11));
        parser.paste_last_input_at = parser.pending_since;
        assert_eq!(
            parser.flush_expired(),
            vec![paste_token(b"\x1b[201~", false, true)]
        );
        assert!(!parser.paste_open());
        assert_eq!(
            parser.feed(b"typed\n"),
            vec![InputToken::Bytes(b"typed\n".to_vec())]
        );
    }

    #[test]
    fn idle_flush_keeps_a_partial_paste_end_marker_buffered() {
        let mut parser = SgrParser::default();
        assert!(parser.feed(b"\x1b[200~body\x1b[20").is_empty());
        parser.pending_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
        assert_eq!(
            parser.flush_expired(),
            vec![paste_token(b"\x1b[200~body", true, false)]
        );
        assert!(parser.paste_open());
        assert_eq!(
            parser.feed(b"1~"),
            vec![paste_token(b"\x1b[201~", false, true)]
        );
        assert!(!parser.paste_open());
    }

    #[test]
    fn finishing_unterminated_paste_closes_child_paste_mode() {
        let mut parser = SgrParser::default();
        assert!(parser.feed(b"\x1b[200~unfinished").is_empty());

        assert_eq!(
            parser.finish(),
            vec![paste_token(b"\x1b[200~unfinished\x1b[201~", true, true)]
        );
    }

    #[test]
    fn unterminated_paste_flushes_at_the_buffer_limit() {
        let mut parser = SgrParser::default();
        let limit = 1024 * 1024;
        let mut paste = b"\x1b[200~".to_vec();
        paste.resize(limit + b"\x1b[200~".len(), b'x');

        let tokens = parser.feed(&paste);

        assert!(
            tokens
                .iter()
                .any(|token| matches!(token, InputToken::Paste(_))),
            "the parser must forward a bounded chunk before the end marker"
        );
        assert!(
            parser.pending.len() <= limit,
            "pending paste buffer exceeds its cap: {}",
            parser.pending.len()
        );
    }

    #[test]
    fn two_megabyte_paste_is_bounded_across_eight_kib_reads() {
        let mut parser = SgrParser::default();
        let mut output = Vec::new();
        let mut input = b"\x1b[200~".to_vec();
        input.resize(2 * 1024 * 1024, b'x');
        for chunk in input.chunks(8 * 1024) {
            output.extend(parser.feed(chunk));
            assert!(parser.pending.len() <= 1024 * 1024);
        }
        assert!(parser.paste_open());
        assert!(output.iter().all(|t| matches!(t, InputToken::Paste(_))));
        assert!(
            output
                .iter()
                .map(|t| match t {
                    InputToken::Paste(b) => b.bytes.len(),
                    _ => 0,
                })
                .sum::<usize>()
                > 0
        );
        let end_tokens = parser.feed(b"\x1b[201~");
        assert!(
            matches!(end_tokens.last(), Some(InputToken::Paste(chunk)) if chunk.ends && chunk.bytes.ends_with(PASTE_END))
        );
        assert!(!parser.paste_open());
    }

    #[test]
    fn encodes_events_in_the_child_encoding_and_omits_unrequested_releases() {
        let event = SgrMouse {
            button: 0,
            x: 12,
            y: 9,
            release: true,
        };
        assert_eq!(
            encode_for_child(
                event,
                MouseState {
                    mode: MouseMode::Press,
                    encoding: MouseEncoding::Sgr,
                    bracketed_paste: false,
                }
            ),
            None
        );
        assert_eq!(
            encode_for_child(
                event,
                MouseState {
                    mode: MouseMode::PressRelease,
                    encoding: MouseEncoding::Sgr,
                    bracketed_paste: false,
                }
            )
            .unwrap(),
            b"\x1b[<3;12;9m"
        );
        assert_eq!(
            encode_for_child(
                SgrMouse {
                    release: false,
                    ..event
                },
                MouseState {
                    mode: MouseMode::Press,
                    encoding: MouseEncoding::Default,
                    bracketed_paste: false,
                }
            )
            .unwrap(),
            b"\x1b[M \x2c\x29"
        );
        assert_eq!(
            encode_for_child(
                SgrMouse {
                    button: 32,
                    release: false,
                    ..event
                },
                MouseState {
                    mode: MouseMode::PressRelease,
                    encoding: MouseEncoding::Sgr,
                    bracketed_paste: false,
                }
            ),
            None
        );
    }

    #[test]
    fn wheel_events_move_through_the_history_in_three_row_steps() {
        let up = SgrMouse {
            button: 64,
            x: 1,
            y: 1,
            release: false,
        };
        let down = SgrMouse { button: 65, ..up };
        assert_eq!(wheel_delta(up), Some(3));
        assert_eq!(wheel_delta(down), Some(-3));
        assert_eq!(wheel_delta(SgrMouse { button: 0, ..up }), None);
        assert_eq!(scroll_offset(0, 3, 10_000), 3);
        assert_eq!(scroll_offset(3, -3, 10_000), 0);
        assert_eq!(scroll_offset(9_999, 3, 10_000), 10_000);
    }

    #[test]
    fn history_anchor_tracks_new_rows_clamps_at_oldest_and_follows_at_bottom() {
        assert_eq!(anchor_offset_to_new_history(6, 40, 43, 100), 9);
        assert_eq!(anchor_offset_to_new_history(0, 40, 43, 100), 0);
        assert_eq!(
            anchor_offset_to_new_history(9_998, 10_000, 10_010, 10_000),
            10_000
        );
    }

    #[test]
    fn fake_attach_routes_wheel_by_child_mode_and_respects_the_mouse_knob() {
        let wheel = SgrMouse {
            button: 64,
            x: 12,
            y: 9,
            release: false,
        };
        assert_eq!(
            route_mouse_event(wheel, MouseState::default(), true, 0),
            MouseAction::Scroll(3)
        );
        assert_eq!(
            route_mouse_event(
                wheel,
                MouseState {
                    mode: MouseMode::Press,
                    encoding: MouseEncoding::Sgr,
                    bracketed_paste: false,
                },
                true,
                0,
            ),
            MouseAction::Forward(b"\x1b[<64;12;9M".to_vec())
        );
        assert_eq!(
            route_mouse_event(wheel, MouseState::default(), false, 0),
            MouseAction::Forward(b"\x1b[<64;12;9M".to_vec())
        );
    }
}
