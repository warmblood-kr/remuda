//! A real agent: a process on a real pty, with its screen kept as a grid.
//!
//! # Why a terminal emulator is not optional here
//!
//! A coding agent redraws its screen. Accumulating raw pty bytes gives you the
//! *history of the drawing*, not the picture — and `Cursor` is unobtainable
//! from raw bytes at all. Ghost/autocomplete text is told from real typed input
//! **by cursor column**, so ⚠ cursor queryability is a hard requirement on
//! whatever parses the stream, not a nice-to-have.
//!
//! # Why `vt100` and not `termwiz`
//!
//! `vt100` offers exactly the three things [`AgentProcess`] asks for — feed
//! bytes, read the grid, read the cursor — in one crate, whereas termwiz's
//! equivalent read path is documented as existing *"primarily for testing"*. A
//! pty hands over bytes, so there is no compatibility surface between the two
//! crates to keep aligned. Reversible on purpose: the choice sits behind
//! [`AgentProcess`], the seam built so the vendor can change without touching
//! a line of policy.

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use remuda_core::session::agent::{
    AgentError, AgentProcess, AgentWriter, ChainOutcome, Color, Cursor, ExitInfo, MouseEncoding,
    MouseMode, MouseState, OutputSignal, OutputWakeup, ProgramStatusObservation, Result,
    ScreenSnapshot, Size, StyledCell, VersionedSnapshot,
};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use crate::session::program_status::Tracker;

/// Live viewers of one pty's output. Shared with the reader thread, which is
/// the only producer; every consumer holds the other end of a channel.
enum Watcher {
    Bytes(Sender<Vec<u8>>),
    Wake(OutputSignal),
}

type Watchers = Arc<Mutex<Vec<Watcher>>>;

/// The pty's input end. Shared, because the reader thread must answer the
/// terminal's own questions — see the cursor query handler.
pub(crate) type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

pub const PTY_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const PTY_LATE_SUBMIT_BOUND: Duration = Duration::from_secs(30);
const PTY_ABANDONED_FLAG_EXPIRY: Duration = Duration::from_secs(10 * 60);

struct WriteTask {
    sequence: u64,
    bytes: Vec<u8>,
    on_start: Arc<dyn Fn() + Send + Sync>,
    result: Sender<Result<()>>,
}

#[derive(Default)]
struct WriterState {
    next_sequence: u64,
    active_sequence: Option<u64>,
    stalled_sequence: Option<u64>,
    active_since: Option<Instant>,
    follow_up: Option<(Vec<u8>, Duration)>,
    follow_up_open: bool,
    late_submit_abandoned_at: Option<Duration>,
}

/// One bounded worker owns blocking PTY writes. It accepts only one task at a
/// time and never holds the process or screen lock while its write blocks.
pub(crate) struct PtyInputWriter {
    sender: SyncSender<WriteTask>,
    state: Arc<Mutex<WriterState>>,
    clock: Arc<Mutex<Arc<dyn remuda_core::Clock>>>,
    timeout: Duration,
    late_submit_bound: Duration,
}

impl PtyInputWriter {
    pub(crate) fn spawn(
        writer: SharedWriter,
        timeout: Duration,
        late_submit_bound: Duration,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = sync_channel::<WriteTask>(1);
        let state = Arc::new(Mutex::new(WriterState::default()));
        let clock: Arc<Mutex<Arc<dyn remuda_core::Clock>>> = Arc::new(Mutex::new(Arc::new(
            crate::platform::clock::SystemClock::new(),
        )));
        let worker_state = Arc::clone(&state);
        let worker_clock = Arc::clone(&clock);
        std::thread::Builder::new()
            .name("remuda-pty-writer".into())
            .spawn(move || {
                run_writer(
                    receiver,
                    writer,
                    worker_state,
                    worker_clock,
                    late_submit_bound,
                )
            })?;
        Ok(Self {
            sender,
            state,
            clock,
            timeout,
            late_submit_bound,
        })
    }

    fn submit_bounded(&self, bytes: &[u8]) -> Result<(u64, Receiver<Result<()>>)> {
        self.submit_inner(bytes, true, Arc::new(|| {}))
    }

    fn submit_inner(
        &self,
        bytes: &[u8],
        report_completed_abandonment: bool,
        on_start: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(u64, Receiver<Result<()>>)> {
        let sequence = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.active_since.is_some() {
                return Err(AgentError::Busy);
            }
            if report_completed_abandonment {
                // Keep this at 10 minutes so a manual caller still gets one refusal while
                // old text may sit in the composer.
                let expired = state.late_submit_abandoned_at.is_some_and(|abandoned_at| {
                    self.clock_now().saturating_sub(abandoned_at) >= PTY_ABANDONED_FLAG_EXPIRY
                });
                if expired {
                    state.late_submit_abandoned_at = None;
                }
                if state.late_submit_abandoned_at.take().is_some() {
                    return Err(AgentError::LateSubmitAbandoned {
                        bound: self.late_submit_bound,
                    });
                }
            }
            state.next_sequence = state.next_sequence.wrapping_add(1);
            let sequence = state.next_sequence;
            state.active_sequence = Some(sequence);
            state.active_since = Some(Instant::now());
            state.follow_up = None;
            state.follow_up_open = true;
            sequence
        };
        let (result, receiver) = channel();
        let task = WriteTask {
            sequence,
            bytes: bytes.to_vec(),
            on_start,
            result,
        };
        match self.sender.try_send(task) {
            Ok(()) => Ok((sequence, receiver)),
            Err(TrySendError::Full(_)) => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.active_sequence = None;
                state.active_since = None;
                state.follow_up = None;
                state.follow_up_open = false;
                Err(AgentError::Busy)
            }
            Err(TrySendError::Disconnected(_)) => {
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.active_sequence = None;
                state.active_since = None;
                state.follow_up = None;
                state.follow_up_open = false;
                Err(AgentError::Io("pty writer worker stopped".into()))
            }
        }
    }

    fn record_stalled_sequence(&self, sequence: u64) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.stalled_sequence = Some(sequence);
    }

    fn note_late_submit_abandoned(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let past_bound = state
            .active_since
            .is_some_and(|started| started.elapsed() >= self.late_submit_bound);
        if past_bound && state.follow_up.is_some() {
            state.follow_up = None;
            state.follow_up_open = false;
            state.late_submit_abandoned_at = Some(self.clock_now());
        }
        state.active_since.is_some() && state.late_submit_abandoned_at.is_some()
    }

    fn clock_now(&self) -> Duration {
        self.clock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .now()
    }

    fn clear_late_submit_abandoned(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .late_submit_abandoned_at = None;
    }
}

fn run_writer(
    receiver: Receiver<WriteTask>,
    writer: SharedWriter,
    state: Arc<Mutex<WriterState>>,
    clock: Arc<Mutex<Arc<dyn remuda_core::Clock>>>,
    late_submit_bound: Duration,
) {
    while let Ok(task) = receiver.recv() {
        let reset_busy = BusyReset(&state);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let result = match writer.lock() {
                Ok(mut writer) => {
                    (task.on_start)();
                    writer
                        .write_all(&task.bytes)
                        .and_then(|()| writer.flush())
                        .map_err(io)
                }
                Err(_) => Err(io("pty writer lock poisoned")),
            };
            let follow_up = {
                let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
                state.follow_up_open = false;
                let too_late = state
                    .active_since
                    .is_some_and(|started| started.elapsed() >= late_submit_bound);
                if result.is_ok() && state.active_sequence == Some(task.sequence) && !too_late {
                    state.follow_up.take()
                } else {
                    if result.is_ok()
                        && state.active_sequence == Some(task.sequence)
                        && too_late
                        && (state.follow_up.is_some() || state.late_submit_abandoned_at.is_some())
                    {
                        state.late_submit_abandoned_at = Some(
                            clock
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .now(),
                        );
                    }
                    state.follow_up = None;
                    None
                }
            };
            if let Some(follow_up) = follow_up {
                let (bytes, settle) = follow_up;
                if !settle.is_zero() {
                    std::thread::sleep(settle);
                }
                match writer.lock() {
                    Ok(mut writer) => writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .map_err(io)?,
                    Err(_) => return Err(io("pty writer lock poisoned")),
                }
            }
            result
        }))
        .unwrap_or_else(|_| Err(io("pty writer panicked")));
        if result.is_err() {
            let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
            if state.stalled_sequence == Some(task.sequence) {
                state.late_submit_abandoned_at = Some(
                    clock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .now(),
                );
            }
        }
        drop(reset_busy);
        let _ = task.result.send(result);
    }
}

struct BusyReset<'a>(&'a Mutex<WriterState>);

impl Drop for BusyReset<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        state.active_sequence = None;
        state.active_since = None;
        state.follow_up = None;
        state.follow_up_open = false;
    }
}

impl AgentWriter for PtyInputWriter {
    fn set_clock(&self, clock: Arc<dyn remuda_core::Clock>) {
        *self
            .clock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = clock;
    }

    fn chain_after_stalled(&self, follow_up: &[u8], settle: Duration) -> ChainOutcome {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(active_sequence) = state.active_sequence else {
            return ChainOutcome::Landed;
        };
        if Some(active_sequence) != state.stalled_sequence || !state.follow_up_open {
            return ChainOutcome::Landed;
        }
        let too_late = state
            .active_since
            .is_some_and(|started| started.elapsed() >= self.late_submit_bound);
        if too_late {
            state.follow_up = None;
            state.follow_up_open = false;
            state.late_submit_abandoned_at = Some(self.clock_now());
            return ChainOutcome::Unsupported;
        }
        state.follow_up = Some((follow_up.to_vec(), settle));
        ChainOutcome::Chained
    }

    fn write_bounded(&self, bytes: &[u8]) -> Result<()> {
        let (sequence, receiver) = loop {
            match self.submit_bounded(bytes) {
                Ok(submission) => break submission,
                Err(AgentError::Busy) if self.note_late_submit_abandoned() => {
                    return Err(AgentError::LateSubmitAbandoned {
                        bound: self.late_submit_bound,
                    });
                }
                Err(AgentError::Busy) if self.is_timed_out() => {
                    // This request never reached the PTY worker. Leave it
                    // retryable; only a timeout of our submitted receiver is
                    // ambiguous to the caller.
                    return Err(AgentError::Busy);
                }
                Err(AgentError::Busy) => std::thread::sleep(Duration::from_millis(10)),
                Err(error) => return Err(error),
            }
        };
        match receiver.recv_timeout(self.timeout) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.record_stalled_sequence(sequence);
                Err(AgentError::WriteTimeout {
                    timeout: self.timeout,
                })
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err(AgentError::Io("pty writer worker stopped".into()))
            }
        }
    }

    fn write_bounded_if_idle(&self, bytes: &[u8]) -> Result<()> {
        // `submit_bounded` reserves the worker's single-flight slot under its
        // state lock and refuses an active write without waiting or queuing.
        let (sequence, receiver) = self.submit_bounded(bytes)?;
        match receiver.recv_timeout(self.timeout) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.record_stalled_sequence(sequence);
                Err(AgentError::WriteTimeout {
                    timeout: self.timeout,
                })
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err(AgentError::Io("pty writer worker stopped".into()))
            }
        }
    }

    fn write_to_completion(&self, bytes: &[u8]) -> Result<()> {
        self.write_to_completion_while(bytes, &|| false)
    }

    fn write_to_completion_while(&self, bytes: &[u8], cancelled: &dyn Fn() -> bool) -> Result<()> {
        self.write_to_completion_while_started(bytes, cancelled, Arc::new(|| {}))
    }

    fn write_to_completion_while_started(
        &self,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
        on_start: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<()> {
        loop {
            if cancelled() {
                return Err(AgentError::Attached);
            }
            match self.submit_inner(bytes, false, Arc::clone(&on_start)) {
                Ok((_, receiver)) => loop {
                    if cancelled() {
                        return Err(AgentError::Attached);
                    }
                    match receiver.recv_timeout(Duration::from_millis(10)) {
                        Ok(result) => {
                            if result.is_ok() {
                                self.clear_late_submit_abandoned();
                            }
                            return result;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(AgentError::Io("pty writer worker stopped".into()));
                        }
                    }
                },
                Err(AgentError::Busy) if self.is_timed_out() => return Err(AgentError::Busy),
                Err(AgentError::Busy) => std::thread::sleep(Duration::from_millis(10)),
                Err(error) => return Err(error),
            }
        }
    }

    fn is_busy(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active_since
            .is_some()
    }

    fn is_timed_out(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active_since
            .is_some_and(|started| started.elapsed() >= self.timeout)
    }
}

/// "Where is the cursor?" — a query the terminal must answer. ⚠ ConPTY asks it
/// BEFORE emitting anything and waits: unanswered, the child is alive and the
/// screen is blank forever. Measured on a windows-latest runner; see docs/steps/010.
#[cfg(test)]
const DSR_CURSOR: &[u8] = b"\x1b[6n";
// A 500 ms cap covers ConPTY's startup query before user input while avoiding
// a cursor reply arriving late between a user's write body and follow-up.
const DSR_REPLY_RETRY_LIMIT: usize = 50;
const DSR_REPLY_RETRY_DELAY: Duration = Duration::from_millis(10);
const SCROLLBACK_ROWS: usize = 10_000;
const SCROLLBACK_PROBE_CHUNK: usize = 512;
pub(crate) use remuda_core::session::agent::SCREEN_NEEDS_REDRAW;

pub(crate) fn trace_terminal(phase: &str, (rows, cols): (u16, u16), generation: u64) {
    if std::env::var_os("REMUDA_PTY_TRACE").is_some() {
        eprintln!("remuda pty: {phase} grid={cols}x{rows} generation={generation}");
    }
}

pub(crate) fn require_screen(needs_redraw: bool) -> Result<()> {
    if needs_redraw {
        return Err(io(SCREEN_NEEDS_REDRAW));
    }
    Ok(())
}
/// A child-issued RIS establishes the state of every cell and mode, but a
/// blank reset alone gives an operator no evidence of a repaint.
#[derive(Default, PartialEq)]
pub(crate) enum Recovery {
    #[default]
    Ready,
    Lost,
    AwaitingPaint,
}
impl Recovery {
    pub(crate) fn reset(&mut self) {
        if self.pending() {
            *self = Self::AwaitingPaint;
        }
    }
    pub(crate) fn pending(&self) -> bool {
        *self != Self::Ready
    }
    pub(crate) fn restored(&self, screen: &vt100::Screen) -> bool {
        *self == Self::AwaitingPaint && !screen.contents().trim().is_empty()
    }
}

/// vt100 callbacks that retain only the bounded typed status.
#[derive(Default)]
struct StatusCallbacks {
    tracker: Tracker,
    recovery: Recovery,
    replies: std::collections::VecDeque<Vec<u8>>,
}

impl vt100::Callbacks for StatusCallbacks {
    fn reset(&mut self, _: &mut vt100::Screen) {
        self.recovery.reset();
        self.tracker = Tracker::default();
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if params == [b"7501".as_slice(), b"?".as_slice()] {
            self.push_reply(b"\x1b]7501;?\x1b\\".to_vec());
        }
        self.tracker.observe(params);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if i1.is_none() && i2.is_none() && c == 'n' && params == [&[6_u16][..]] {
            let (row, col) = screen.cursor_position();
            let col = col.min(screen.size().1.saturating_sub(1));
            self.push_reply(format!("\x1b[{};{}R", row + 1, col + 1).into_bytes());
        }
        if i1.is_none()
            && i2.is_none()
            && c == 'c'
            && (params.is_empty() || params == [&[0_u16][..]])
        {
            self.push_reply(b"\x1b[?1;2c".to_vec());
        }
    }
}
impl StatusCallbacks {
    fn push_reply(&mut self, reply: Vec<u8>) {
        if self.replies.len() < 32 {
            self.replies.push_back(reply);
        } else {
            eprintln!("remuda pty: dropping terminal reply because the pending queue is full");
        }
    }
    fn take_control_reply(&mut self) -> Option<Vec<u8>> {
        self.replies.pop_front()
    }
}

fn io<E: std::fmt::Display>(e: E) -> AgentError {
    AgentError::Io(e.to_string())
}

/// Temporarily selects a history viewport while guaranteeing the parser's
/// live viewport is restored, including while unwinding from a panic.
pub(crate) fn with_scrollback<T>(
    screen: &mut vt100::Screen,
    scrollback: usize,
    read: impl FnOnce(&vt100::Screen) -> T,
) -> T {
    let previous = screen.scrollback();
    screen.set_scrollback(scrollback);
    let restore = ScrollbackRestore { screen, previous };
    read(&*restore.screen)
}

struct ScrollbackRestore<'a> {
    screen: &'a mut vt100::Screen,
    previous: usize,
}

impl Drop for ScrollbackRestore<'_> {
    fn drop(&mut self) {
        self.screen.set_scrollback(self.previous);
    }
}

/// `vt100::Color` and [`Color`] are shaped identically on purpose; this is
/// the one place that fact is spent.
fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Default,
        vt100::Color::Idx(n) => Color::Idx(n),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// A child process attached to a pty, with its screen parsed into a grid.
pub struct PtyAgent {
    size: Size,
    screen: Arc<Mutex<vt100::Parser<StatusCallbacks>>>,
    input_writer: Arc<PtyInputWriter>,
    child: Box<dyn Child + Send + Sync>,
    watchers: Watchers,
    reader_closed: Arc<AtomicBool>,
    scrollback_total: Arc<AtomicUsize>,
    output_version: Arc<AtomicU64>,
    exit_info: Option<ExitInfo>,
    master: Option<Box<dyn MasterPty + Send>>,
    end_job: Box<dyn Fn() -> Result<()> + Send + Sync>,
    job_ended: bool,
    #[cfg(windows)]
    job: Arc<crate::session::jobs::SessionJob>,
}

/// Windows: the session's job, holding the child. If the child cannot be
/// assigned, it is killed and the session is refused.
#[cfg(windows)]
fn session_job_for(
    child: &mut (dyn Child + Send + Sync),
) -> Result<crate::session::jobs::SessionJob> {
    use crate::session::jobs::{set_up, SessionJob};
    let handle = child.as_raw_handle();
    let assign = |job: &SessionJob| {
        let Some(handle) = handle else {
            return Err(std::io::Error::other("the child has no process handle"));
        };
        job.assign(handle)
    };
    let kill = || {
        let _ = child.kill();
    };
    set_up(SessionJob::new(), assign, kill).map_err(AgentError::Io)
}

impl PtyAgent {
    /// Spawn `command` on a new pty of `size`.
    pub fn spawn(command: CommandBuilder, size: Size) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: size.rows(),
                cols: size.cols(),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io)?;

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut child = pair.slave.spawn_command(command).map_err(io)?;
        #[cfg(windows)]
        let (job, end_job): (
            Arc<crate::session::jobs::SessionJob>,
            Box<dyn Fn() -> Result<()> + Send + Sync>,
        ) = {
            let job = Arc::new(session_job_for(child.as_mut())?);
            let ending = Arc::clone(&job);
            let end_job = Box::new(move || ending.end().map_err(io));
            (job, end_job)
        };
        #[cfg(not(windows))]
        let end_job: Box<dyn Fn() -> Result<()> + Send + Sync> = Box::new(|| Ok(()));
        // No child_guard here on purpose — this child already dies with the
        // daemon by kernel accident (the master fd closes on any daemon
        // exit, SIGHUP-ing this session leader). See child_guard.rs and
        // remuda-node/tests/pty_survives_daemon_death.rs, which pins it. On Windows
        // the session's job ends its assigned child and descendants started
        // after assignment.
        crate::platform::process::child_guard::documented_pty_hangup_accident();
        drop(pair.slave); // Or the master never sees EOF when the child exits.

        let writer: SharedWriter = Arc::new(Mutex::new(pair.master.take_writer().map_err(io)?));
        let input_writer = Arc::new(
            PtyInputWriter::spawn(
                Arc::clone(&writer),
                PTY_WRITE_TIMEOUT,
                PTY_LATE_SUBMIT_BOUND,
            )
            .map_err(io)?,
        );
        let reader = pair.master.try_clone_reader().map_err(io)?;
        let screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
            size.rows(),
            size.cols(),
            SCROLLBACK_ROWS,
            StatusCallbacks::default(),
        )));
        let watchers: Watchers = Arc::new(Mutex::new(Vec::new()));
        let reader_closed = Arc::new(AtomicBool::new(false));
        let pending_cursor_replies =
            spawn_reply_worker(Arc::clone(&writer), Arc::clone(&reader_closed), "cursor");
        let scrollback_total = Arc::new(AtomicUsize::new(0));
        let output_version = Arc::new(AtomicU64::new(0));
        spawn_reader(
            reader,
            Arc::clone(&screen),
            Arc::clone(&watchers),
            Arc::clone(&reader_closed),
            Arc::clone(&scrollback_total),
            Arc::clone(&output_version),
            pending_cursor_replies,
        );

        Ok(Self {
            size,
            screen,
            input_writer,
            child,
            watchers,
            reader_closed,
            scrollback_total,
            output_version,
            exit_info: None,
            master: Some(pair.master),
            end_job,
            job_ended: false,
            #[cfg(windows)]
            job,
        })
    }
}

/// Drain the pty into the grid until EOF, on its own thread, tee-ing every chunk
/// to live watchers — a machine polls the grid, a human needs bytes as they
/// come. A hung-up subscriber is dropped on its next failed send.
fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    screen: Arc<Mutex<vt100::Parser<StatusCallbacks>>>,
    watchers: Watchers,
    reader_closed: Arc<AtomicBool>,
    scrollback_total: Arc<AtomicUsize>,
    output_version: Arc<AtomicU64>,
    pending_cursor_replies: SyncSender<Vec<u8>>,
) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            if !process_reader_chunk(
                &buf[..n],
                &screen,
                &scrollback_total,
                &output_version,
                &pending_cursor_replies,
            ) {
                break;
            }
            if let Ok(mut watchers) = watchers.lock() {
                watchers.retain(|watcher| match watcher {
                    Watcher::Bytes(sender) => sender.send(buf[..n].to_vec()).is_ok(),
                    Watcher::Wake(signal) => signal.wake(),
                });
            }
        }
        // EOF: drop every sender so each attached viewer's recv() ends instead
        // of blocking forever on a process that is gone.
        if let Ok(mut watchers) = watchers.lock() {
            watchers.clear();
            reader_closed.store(true, Ordering::Release);
        } else {
            reader_closed.store(true, Ordering::Release);
        }
    });
}

/// Process one PTY read and answer a cursor query found there or in its carry-over.
/// Query matching is deliberately kept at this seam so reader chunk behavior
/// can be exercised without a platform pty.
fn process_reader_chunk(
    bytes: &[u8],
    screen: &Arc<Mutex<vt100::Parser<StatusCallbacks>>>,
    scrollback_total: &AtomicUsize,
    output_version: &AtomicU64,
    pending_cursor_replies: &SyncSender<Vec<u8>>,
) -> bool {
    match screen.lock() {
        Ok(mut parser) => {
            let size = parser.screen().size();
            let was_degraded = parser.callbacks().recovery.pending();
            if !guard_parser(&mut parser, "output", size, |parser| {
                process_output(parser, bytes, scrollback_total);
                if parser.callbacks().recovery.restored(parser.screen()) {
                    parser.callbacks_mut().recovery = Recovery::Ready;
                }
            }) {
                scrollback_total.store(0, Ordering::Relaxed);
            }
            let mut replies = Vec::new();
            while let Some(reply) = parser.callbacks_mut().take_control_reply() {
                replies.extend_from_slice(&reply);
            }
            if !replies.is_empty() {
                enqueue_reply(pending_cursor_replies, replies, "terminal control");
            }
            let generation = output_version
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1);
            if was_degraded && !parser.callbacks().recovery.pending() {
                trace_terminal("parser_recovered_from_ris", size, generation);
            }
        }
        // Poisoned: the grid can no longer be trusted.
        Err(_) => return false,
    };
    true
}

/// Parse and resize share this boundary. A redraw produced by the resize
/// ioctl cannot enter the old grid. The kernel does not tag queued PTY bytes
/// with a size; read chunks admitted after this boundary use the new grid.
fn resize_pty_and_screen(
    screen: &Mutex<vt100::Parser<StatusCallbacks>>,
    size: Size,
    scrollback_total: &AtomicUsize,
    output_version: &AtomicU64,
    resize_pty: impl FnOnce(PtySize) -> Result<()>,
) -> Result<()> {
    let mut parser = screen.lock().map_err(|_| io("screen lock poisoned"))?;
    let (rows, cols) = (size.rows(), size.cols());
    if let Err(error) = resize_pty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        trace_terminal(
            "resize_refused",
            (rows, cols),
            output_version.load(Ordering::SeqCst),
        );
        return Err(error);
    }
    if !guard_parser(&mut parser, "resize", (rows, cols), |parser| {
        parser.screen_mut().set_size(rows, cols);
    }) {
        scrollback_total.store(0, Ordering::Relaxed);
    }
    let generation = output_version
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1);
    trace_terminal("resize_committed", (rows, cols), generation);
    Ok(())
}

/// A damaged parser is still usable for ingest and terminal control replies,
/// but only a child-issued RIS defines a fresh screen and mode baseline.
fn guard_parser(
    parser: &mut vt100::Parser<StatusCallbacks>,
    what: &str,
    (rows, cols): (u16, u16),
    run: impl FnOnce(&mut vt100::Parser<StatusCallbacks>),
) -> bool {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(parser))).is_ok() {
        return true;
    }
    eprintln!("remuda pty: terminal parser reset during {what} at {cols}x{rows}");
    *parser = vt100::Parser::new_with_callbacks(
        rows,
        cols,
        SCROLLBACK_ROWS,
        StatusCallbacks {
            recovery: Recovery::Lost,
            ..StatusCallbacks::default()
        },
    );
    false
}

/// Process bounded chunks while a temporary nonzero scroll offset counts
/// every full-screen row pushed into history, even when the retained buffer is full.
pub(crate) fn process_output<CB: vt100::Callbacks>(
    parser: &mut vt100::Parser<CB>,
    bytes: &[u8],
    scrollback_total: &AtomicUsize,
) -> (u16, u16) {
    for chunk in bytes.chunks(SCROLLBACK_PROBE_CHUNK) {
        let screen = parser.screen_mut();
        let previous = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let before_len = screen.scrollback();
        screen.set_scrollback(1);
        let probe_start = screen.scrollback();

        parser.process(chunk);

        let screen = parser.screen_mut();
        let probe_end = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let after_len = screen.scrollback();
        screen.set_scrollback(previous);

        let scrolled = if probe_start == 0 {
            after_len.saturating_sub(before_len)
        } else {
            probe_end.saturating_sub(probe_start)
        };
        let _ = scrollback_total.try_update(Ordering::Relaxed, Ordering::Relaxed, |total| {
            Some(total.saturating_add(scrolled))
        });
    }
    let (row, col) = display_cursor(parser.screen());
    (row + 1, col + 1)
}

/// Start the bounded worker that writes cursor replies away from the reader.
/// A bounded queue keeps terminal responses ordered without blocking PTY output.
fn spawn_reply_worker(
    writer: SharedWriter,
    reader_closed: Arc<AtomicBool>,
    what: &'static str,
) -> SyncSender<Vec<u8>> {
    let (pending, replies) = sync_channel::<Vec<u8>>(32);
    std::thread::spawn(move || {
        while let Ok(reply) = replies.recv() {
            let mut sent = false;
            for _ in 0..DSR_REPLY_RETRY_LIMIT {
                if reader_closed.load(Ordering::Acquire) {
                    eprintln!(
                        "remuda pty: dropping pending {what} reply because the session closed"
                    );
                    break;
                }
                match writer.try_lock() {
                    Ok(mut writer) => {
                        sent = writer
                            .write_all(&reply)
                            .and_then(|()| writer.flush())
                            .is_ok();
                        if !sent {
                            eprintln!("remuda pty: {what} reply write failed");
                        }
                        break;
                    }
                    Err(TryLockError::WouldBlock) => {
                        std::thread::sleep(DSR_REPLY_RETRY_DELAY);
                    }
                    Err(TryLockError::Poisoned(_)) => {
                        eprintln!(
                            "remuda pty: dropping {what} reply because the writer lock is poisoned"
                        );
                        break;
                    }
                }
            }
            if !sent && !reader_closed.load(Ordering::Acquire) {
                eprintln!("remuda pty: dropping {what} reply after the retry limit");
            }
        }
    });
    pending
}

/// Enqueue one cursor reply without blocking the PTY reader thread.
fn enqueue_reply(pending: &SyncSender<Vec<u8>>, reply: Vec<u8>, what: &'static str) {
    match pending.try_send(reply) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            eprintln!("remuda pty: dropping {what} reply because the pending slot is full");
        }
        Err(TrySendError::Disconnected(_)) => {
            eprintln!("remuda pty: dropping {what} reply because the session is closed");
        }
    }
}

/// The cursor as a terminal shows and reports it: vt100 leaves it one past the
/// last column in DECAWM pending wrap, where xterm/iTerm/tmux draw and report
/// (DSR 6n) the last column, so clamp to `cols - 1`.
pub(crate) fn display_cursor(screen: &vt100::Screen) -> (u16, u16) {
    let (row, col) = screen.cursor_position();
    (row, col.min(screen.size().1.saturating_sub(1)))
}

pub(crate) fn styled_cells(screen: &vt100::Screen, size: Size) -> Vec<Vec<StyledCell>> {
    styled_cells_in(screen, size.rows(), size.cols())
}

/// Exact parser geometry, including small synthetic terminal fixtures.
pub(crate) fn styled_cells_in(
    screen: &vt100::Screen,
    rows: u16,
    cols: u16,
) -> Vec<Vec<StyledCell>> {
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| {
                    let cell = screen.cell(row, col);
                    let continuation = cell.is_some_and(|c| c.is_wide_continuation());
                    let text = if continuation {
                        String::new()
                    } else {
                        let t = cell.map_or("", |c| c.contents());
                        (if t.is_empty() { " " } else { t }).to_string()
                    };
                    StyledCell {
                        text,
                        hyperlink: cell
                            .and_then(vt100::Cell::hyperlink)
                            .filter(|uri| crate::terminal::links::Target::parse(uri).is_some())
                            .map(str::to_owned),
                        wide: cell.is_some_and(|c| c.is_wide()),
                        fg: color(cell.map_or(vt100::Color::Default, |c| c.fgcolor())),
                        bg: color(cell.map_or(vt100::Color::Default, |c| c.bgcolor())),
                        bold: cell.is_some_and(|c| c.bold()),
                        dim: cell.is_some_and(|c| c.dim()),
                        italic: cell.is_some_and(|c| c.italic()),
                        underline: cell.is_some_and(|c| c.underline()),
                        inverse: cell.is_some_and(|c| c.inverse()),
                    }
                })
                .collect()
        })
        .collect()
}

impl PtyAgent {
    fn end_job(&mut self) -> Result<()> {
        if self.job_ended {
            return Ok(());
        }
        (self.end_job)()?;
        self.job_ended = true;
        Ok(())
    }
}

impl AgentProcess for PtyAgent {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if !self.is_alive() {
            return Err(AgentError::Exited);
        }
        self.input_writer.write_bounded(bytes)
    }

    fn input_writer(&mut self) -> Option<Arc<dyn AgentWriter>> {
        Some(Arc::clone(&self.input_writer) as Arc<dyn AgentWriter>)
    }

    fn screen_text(&mut self) -> Result<String> {
        let parser = self.screen.lock().map_err(|_| io("screen lock poisoned"))?;
        require_screen(parser.callbacks().recovery.pending())?;
        Ok(parser.screen().contents())
    }

    /// The screen and input modes as terminal bytes, cursor included.
    /// `state_formatted` emits a full repaint plus mouse, paste, and keypad
    /// modes, which a just-attached terminal needs even if the child is idle.
    fn screen_bytes(&mut self) -> Result<Vec<u8>> {
        let parser = self.screen.lock().map_err(|_| io("screen lock poisoned"))?;
        require_screen(parser.callbacks().recovery.pending())?;
        Ok(parser.screen().state_formatted())
    }

    fn mouse_tracking(&mut self) -> bool {
        self.screen
            .lock()
            .map(|parser| parser.screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None)
            .unwrap_or(false)
    }

    fn program_status(&mut self) -> Option<ProgramStatusObservation> {
        self.screen
            .lock()
            .ok()
            .and_then(|parser| parser.callbacks().tracker.observation())
    }

    fn mouse_state(&mut self) -> MouseState {
        self.screen
            .lock()
            .map(|parser| {
                let screen = parser.screen();
                MouseState {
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
                }
            })
            .unwrap_or_default()
    }

    /// Styled cells off `vt100`'s own grid, including its wide/continuation
    /// judgment (`is_wide`/`is_wide_continuation`) rather than re-deriving
    /// it — this is the path that actually keeps colour. See docs/steps/020, 023.
    fn screen_cells(&mut self) -> Result<Vec<Vec<StyledCell>>> {
        let parser = self.screen.lock().map_err(|_| io("screen lock poisoned"))?;
        require_screen(parser.callbacks().recovery.pending())?;
        Ok(styled_cells(parser.screen(), self.size))
    }

    fn screen_cells_at(&mut self, scrollback: usize) -> Result<Vec<Vec<StyledCell>>> {
        let mut parser = self.screen.lock().map_err(|_| io("screen lock poisoned"))?;
        require_screen(parser.callbacks().recovery.pending())?;
        Ok(with_scrollback(parser.screen_mut(), scrollback, |screen| {
            styled_cells(screen, self.size)
        }))
    }

    fn scrollback_len(&mut self) -> usize {
        let Ok(mut parser) = self.screen.lock() else {
            return 0;
        };
        let screen = parser.screen_mut();
        let previous = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let length = screen.scrollback();
        screen.set_scrollback(previous);
        length
    }

    fn scrollback_total(&mut self) -> usize {
        self.scrollback_total.load(Ordering::Relaxed)
    }

    fn row_wrapped_at(&mut self, scrollback: usize) -> Result<Vec<bool>> {
        let mut parser = self.screen.lock().map_err(|_| io("screen lock poisoned"))?;
        require_screen(parser.callbacks().recovery.pending())?;
        Ok(with_scrollback(parser.screen_mut(), scrollback, |screen| {
            (0..self.size.rows())
                .map(|row| screen.row_wrapped(row))
                .collect()
        }))
    }

    fn screen_snapshot_at(&mut self, scrollback: usize) -> Result<VersionedSnapshot> {
        capture_snapshot(
            &self.screen,
            self.size,
            &self.scrollback_total,
            &self.output_version,
            scrollback,
        )
    }

    fn output_version(&mut self) -> Option<u64> {
        Some(self.output_version.load(Ordering::SeqCst))
    }

    fn subscribe(&mut self) -> Option<Receiver<Vec<u8>>> {
        let (tx, rx) = channel();
        let mut watchers = self.watchers.lock().ok()?;
        if !self.reader_closed.load(Ordering::Acquire) {
            watchers.push(Watcher::Bytes(tx));
        }
        Some(rx)
    }

    fn subscribe_output_wakeup(&mut self) -> Option<OutputWakeup> {
        let (signal, wakeup) = OutputWakeup::pair(Arc::clone(&self.output_version));
        let mut watchers = self.watchers.lock().ok()?;
        if !self.reader_closed.load(Ordering::Acquire) {
            watchers.push(Watcher::Wake(signal));
        }
        Some(wakeup)
    }

    fn cursor(&mut self) -> Result<Cursor> {
        let parser = self.screen.lock().map_err(|_| io("screen lock poisoned"))?;
        require_screen(parser.callbacks().recovery.pending())?;
        let screen = parser.screen();
        let (row, col) = display_cursor(screen);
        Ok(Cursor {
            row,
            col,
            visible: !screen.hide_cursor(),
        })
    }

    fn is_alive(&mut self) -> bool {
        let alive = match self.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                self.record_exit_status(status);
                false
            }
            Err(_) => false,
        };
        if !alive {
            // ConPTY keeps its output pipe open after the child exits until
            // ClosePseudoConsole runs. Release the master so the reader thread
            // sees EOF and attached clients receive the ordinary end-of-stream.
            self.master.take();
        }
        alive
    }

    fn exit_info(&mut self) -> Option<ExitInfo> {
        self.exit_info.clone()
    }

    /// Caution: `is_alive` calls `try_wait`, which *reaps* the child on unix, so
    /// `kill()` afterwards fails with ESRCH. The trait's idempotence is
    /// therefore explicit here — an already-gone process is nothing to signal.
    fn terminate(&mut self) -> Result<()> {
        let child_result = if self.is_alive() {
            self.child.kill().map_err(io).and_then(|()| {
                self.child.wait().map_err(io).map(|status| {
                    self.record_exit_status(status);
                    // ConPTY can keep the output reader alive after the child
                    // exits until ClosePseudoConsole runs. Close the master
                    // so output monitors can flush before final notification.
                    self.master.take();
                })
            })
        } else {
            Ok(())
        };
        let job_result = self.end_job();
        child_result.and(job_result)
    }

    fn resize(&mut self, size: Size) -> Result<()> {
        let master = self.master.as_ref().ok_or(AgentError::Exited)?;
        resize_pty_and_screen(
            &self.screen,
            size,
            &self.scrollback_total,
            &self.output_version,
            |geometry| master.resize(geometry).map_err(io),
        )?;
        self.size = size;
        if let Ok(mut watchers) = self.watchers.lock() {
            watchers.retain(|watcher| match watcher {
                Watcher::Bytes(_) => true,
                Watcher::Wake(signal) => signal.wake(),
            });
        }
        Ok(())
    }

    fn size(&self) -> Size {
        self.size
    }

    fn process_id(&self) -> Option<u32> {
        self.child.process_id()
    }

    #[cfg(windows)]
    fn owns_process(&self, pid: u32, process_handle: Option<usize>) -> std::io::Result<bool> {
        match process_handle {
            Some(handle) => self.job.holds(handle as _),
            None => self.job.contains(pid),
        }
    }
}

#[cfg(test)]
mod input_writer_tests {
    use super::*;
    use remuda_core::Clock;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    struct StalledWrite {
        started: Mutex<Option<Sender<()>>>,
        release: Mutex<Receiver<()>>,
        finished: Sender<()>,
        first: AtomicBool,
        captured: Arc<Mutex<Vec<u8>>>,
    }

    struct SequentialStallWrite {
        started: Sender<Vec<u8>>,
        release: Mutex<Receiver<()>>,
        captured: Arc<Mutex<Vec<u8>>>,
    }

    struct DelayedFailureWrite {
        fail_on_write: usize,
        write_count: AtomicUsize,
        started: Sender<usize>,
        release: Mutex<Receiver<()>>,
        captured: Arc<Mutex<Vec<u8>>>,
    }

    struct PanickingWrite;

    impl Write for PanickingWrite {
        fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
            panic!("injected PTY writer panic");
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct CaptureWrites(Arc<Mutex<Vec<u8>>>);

    struct StartCheckedWrite(Arc<AtomicBool>);

    impl Write for CaptureWrites {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Write for StartCheckedWrite {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            assert!(self.0.load(Ordering::SeqCst));
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_writer(
        captured: &Arc<Mutex<Vec<u8>>>,
        clock: Arc<remuda_core::ManualClock>,
        late_submit_bound: Duration,
    ) -> Arc<PtyInputWriter> {
        let shared: SharedWriter =
            Arc::new(Mutex::new(Box::new(CaptureWrites(Arc::clone(captured)))));
        let writer = Arc::new(
            PtyInputWriter::spawn(shared, Duration::from_secs(1), late_submit_bound).unwrap(),
        );
        writer.set_clock(clock);
        writer
    }

    fn mark_late_submit_abandoned(writer: &PtyInputWriter, clock: &remuda_core::ManualClock) {
        writer.state.lock().unwrap().late_submit_abandoned_at = Some(clock.now());
    }

    #[test]
    fn write_start_callback_runs_before_the_pty_write_attempt() {
        let started = Arc::new(AtomicBool::new(false));
        let shared: SharedWriter = Arc::new(Mutex::new(Box::new(StartCheckedWrite(Arc::clone(
            &started,
        )))));
        let writer =
            PtyInputWriter::spawn(shared, Duration::from_secs(1), PTY_LATE_SUBMIT_BOUND).unwrap();
        let callback_started = Arc::clone(&started);
        let on_start: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            callback_started.store(true, Ordering::SeqCst);
        });

        writer
            .write_to_completion_while_started(b"input", &|| false, on_start)
            .unwrap();
        assert!(started.load(Ordering::SeqCst));
    }

    #[test]
    fn expired_abandonment_flag_does_not_refuse_a_bounded_write() {
        let clock = Arc::new(remuda_core::ManualClock::new());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = capture_writer(&captured, Arc::clone(&clock), PTY_LATE_SUBMIT_BOUND);
        mark_late_submit_abandoned(&writer, &clock);
        clock.advance(PTY_ABANDONED_FLAG_EXPIRY);

        writer.write_bounded(b"fresh input").unwrap();

        assert_eq!(*captured.lock().unwrap(), b"fresh input");
    }

    #[test]
    fn abandonment_flag_still_refuses_a_write_one_millisecond_before_expiry() {
        let clock = Arc::new(remuda_core::ManualClock::new());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = capture_writer(&captured, Arc::clone(&clock), PTY_LATE_SUBMIT_BOUND);
        mark_late_submit_abandoned(&writer, &clock);
        clock.advance(PTY_ABANDONED_FLAG_EXPIRY - Duration::from_millis(1));

        assert!(matches!(
            writer.write_bounded(b"too early"),
            Err(AgentError::LateSubmitAbandoned { bound }) if bound == PTY_LATE_SUBMIT_BOUND
        ));
        assert!(captured.lock().unwrap().is_empty());
    }

    #[test]
    fn attached_human_write_clears_the_abandonment_flag() {
        let late_submit_bound = Duration::from_secs(30);
        let clock = Arc::new(remuda_core::ManualClock::new());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = capture_writer(&captured, Arc::clone(&clock), late_submit_bound);
        mark_late_submit_abandoned(&writer, &clock);

        writer
            .write_to_completion_while(b"human cleanup", &|| false)
            .unwrap();
        writer.write_bounded(b"automated input").unwrap();

        assert_eq!(*captured.lock().unwrap(), b"human cleanupautomated input");
    }

    #[test]
    fn too_late_chain_is_unsupported_and_marks_the_abandonment() {
        let late_submit_bound = Duration::from_secs(30);
        let clock = Arc::new(remuda_core::ManualClock::new());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = capture_writer(&captured, Arc::clone(&clock), late_submit_bound);
        {
            let mut state = writer.state.lock().unwrap();
            state.active_sequence = Some(1);
            state.stalled_sequence = Some(1);
            state.active_since =
                Instant::now().checked_sub(late_submit_bound + Duration::from_millis(1));
            state.follow_up_open = true;
        }

        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Unsupported
        );

        let state = writer.state.lock().unwrap();
        assert!(state.follow_up.is_none());
        assert_eq!(state.late_submit_abandoned_at, Some(clock.now()));
        assert!(captured.lock().unwrap().is_empty());
    }

    #[test]
    fn idle_abandonment_is_reported_once_before_a_retry() {
        let late_submit_bound = Duration::from_secs(30);
        let clock = Arc::new(remuda_core::ManualClock::new());
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = capture_writer(&captured, Arc::clone(&clock), late_submit_bound);
        mark_late_submit_abandoned(&writer, &clock);

        assert!(matches!(
            writer.write_bounded(b"first retry"),
            Err(AgentError::LateSubmitAbandoned { bound }) if bound == late_submit_bound
        ));
        assert!(captured.lock().unwrap().is_empty());
        writer.write_bounded(b"second retry").unwrap();
        assert_eq!(*captured.lock().unwrap(), b"second retry");
    }

    impl Write for StalledWrite {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if !self.first.swap(true, Ordering::AcqRel) {
                self.started
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send(())
                    .unwrap();
                self.release.lock().unwrap().recv().unwrap();
                self.finished.send(()).unwrap();
            }
            self.captured.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Write for SequentialStallWrite {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.started.send(bytes.to_vec()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            self.captured.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Write for DelayedFailureWrite {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let write_number = self.write_count.fetch_add(1, Ordering::AcqRel) + 1;
            if write_number <= self.fail_on_write {
                self.started.send(write_number).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                if write_number == self.fail_on_write {
                    return Err(std::io::Error::other("injected late PTY write failure"));
                }
            }
            self.captured.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn timed_out_worker_keeps_one_busy_write_then_recovers() {
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let (finished_tx, finished_rx) = channel();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(StalledWrite {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
            finished: finished_tx,
            first: AtomicBool::new(false),
            captured,
        })));
        let writer = Arc::new(
            PtyInputWriter::spawn(writer, Duration::from_millis(100), PTY_LATE_SUBMIT_BOUND)
                .unwrap(),
        );
        let first_writer = Arc::clone(&writer);
        let first = std::thread::spawn(move || first_writer.write_bounded(b"first"));
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        assert!(matches!(
            first.join().unwrap(),
            Err(AgentError::WriteTimeout { .. })
        ));
        assert!(writer.is_busy());
        assert!(matches!(
            writer.write_bounded(b"not submitted"),
            Err(AgentError::Busy)
        ));
        assert!(matches!(
            writer.write_bounded_if_idle(b"clear must not queue"),
            Err(AgentError::Busy)
        ));

        release_tx.send(()).unwrap();
        finished_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while writer.is_busy() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(!writer.is_busy());
        writer
            .write_bounded(b"retried after no-submit Busy")
            .unwrap();
    }

    #[test]
    fn timed_out_worker_chains_follow_up_before_accepting_another_write() {
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let (finished_tx, finished_rx) = channel();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(StalledWrite {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
            finished: finished_tx,
            first: AtomicBool::new(false),
            captured: Arc::clone(&captured),
        })));
        let writer = Arc::new(
            PtyInputWriter::spawn(writer, Duration::from_millis(100), PTY_LATE_SUBMIT_BOUND)
                .unwrap(),
        );

        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Landed
        );
        let first_writer = Arc::clone(&writer);
        let first = std::thread::spawn(move || first_writer.write_bounded(b"text"));
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            first.join().unwrap(),
            Err(AgentError::WriteTimeout { .. })
        ));

        let settle = Duration::from_millis(25);
        assert_eq!(
            writer.chain_after_stalled(b"\r", settle),
            ChainOutcome::Chained
        );
        assert!(matches!(
            writer.write_bounded(b"second sender"),
            Err(AgentError::Busy)
        ));

        release_tx.send(()).unwrap();
        finished_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while writer.is_busy() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(*captured.lock().unwrap(), b"text\r");
        assert!(!writer.is_busy());
        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Landed
        );
    }

    #[test]
    fn chain_after_stalled_does_not_follow_a_later_write() {
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(SequentialStallWrite {
            started: started_tx,
            release: Mutex::new(release_rx),
            captured: Arc::clone(&captured),
        })));
        let writer = Arc::new(
            PtyInputWriter::spawn(writer, Duration::from_millis(100), PTY_LATE_SUBMIT_BOUND)
                .unwrap(),
        );

        let first_writer = Arc::clone(&writer);
        let first = std::thread::spawn(move || first_writer.write_bounded(b"text"));
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            b"text"
        );
        assert!(matches!(
            first.join().unwrap(),
            Err(AgentError::WriteTimeout { .. })
        ));

        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while writer.is_busy() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(*captured.lock().unwrap(), b"text");

        let second_writer = Arc::clone(&writer);
        let second = std::thread::spawn(move || {
            second_writer.write_to_completion_while(b"human key", &|| false)
        });
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            b"human key"
        );
        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Landed
        );

        release_tx.send(()).unwrap();
        second.join().unwrap().unwrap();
        assert_eq!(*captured.lock().unwrap(), b"texthuman key");
    }

    #[test]
    fn late_stalled_write_abandons_return_and_reports_distinct_error() {
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let (finished_tx, finished_rx) = channel();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(StalledWrite {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
            finished: finished_tx,
            first: AtomicBool::new(false),
            captured: Arc::clone(&captured),
        })));
        let late_submit_bound = Duration::from_millis(1500);
        let writer = Arc::new(
            PtyInputWriter::spawn(writer, Duration::from_millis(50), late_submit_bound).unwrap(),
        );
        let first_writer = Arc::clone(&writer);
        let first = std::thread::spawn(move || first_writer.write_bounded(b"text"));
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            first.join().unwrap(),
            Err(AgentError::WriteTimeout { .. })
        ));
        std::thread::sleep(late_submit_bound + Duration::from_millis(100));
        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Unsupported
        );
        assert!(matches!(
            writer.write_bounded(b"second sender"),
            Err(AgentError::LateSubmitAbandoned { bound }) if bound == late_submit_bound
        ));
        assert!(matches!(
            writer.write_to_completion_while(b"attach key", &|| false),
            Err(AgentError::Busy)
        ));

        release_tx.send(()).unwrap();
        finished_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while writer.is_busy() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(*captured.lock().unwrap(), b"text");
        assert!(!writer.is_busy());
        assert!(matches!(
            writer.write_bounded(b"first after late write"),
            Err(AgentError::LateSubmitAbandoned { bound }) if bound == late_submit_bound
        ));
        assert_eq!(*captured.lock().unwrap(), b"text");
        writer.write_bounded(b"second after late write").unwrap();
        assert_eq!(*captured.lock().unwrap(), b"textsecond after late write");
    }

    #[test]
    fn late_completion_refreshes_a_too_late_chain_abandonment() {
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let (finished_tx, finished_rx) = channel();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(StalledWrite {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
            finished: finished_tx,
            first: AtomicBool::new(false),
            captured: Arc::clone(&captured),
        })));
        let late_submit_bound = PTY_LATE_SUBMIT_BOUND;
        let clock = Arc::new(remuda_core::ManualClock::new());
        let writer = Arc::new(
            PtyInputWriter::spawn(writer, Duration::from_millis(50), late_submit_bound).unwrap(),
        );
        writer.set_clock(clock.clone());

        let first_writer = Arc::clone(&writer);
        let first = std::thread::spawn(move || first_writer.write_bounded(b"text"));
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            first.join().unwrap(),
            Err(AgentError::WriteTimeout { .. })
        ));
        {
            let mut state = writer.state.lock().unwrap();
            state.active_since =
                Instant::now().checked_sub(late_submit_bound + Duration::from_millis(1));
        }
        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Unsupported
        );
        clock.advance(PTY_ABANDONED_FLAG_EXPIRY + Duration::from_millis(1));

        release_tx.send(()).unwrap();
        finished_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while writer.is_busy() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(!writer.is_busy());
        assert!(matches!(
            writer.write_bounded(b"first after late completion"),
            Err(AgentError::LateSubmitAbandoned { bound }) if bound == late_submit_bound
        ));
        writer
            .write_bounded(b"second after late completion")
            .unwrap();
        assert_eq!(
            *captured.lock().unwrap(),
            b"textsecond after late completion"
        );
    }

    fn assert_late_write_error_is_reported(fail_on_write: usize, captured_before_retry: &[u8]) {
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(DelayedFailureWrite {
            fail_on_write,
            write_count: AtomicUsize::new(0),
            started: started_tx,
            release: Mutex::new(release_rx),
            captured: Arc::clone(&captured),
        })));
        let clock = Arc::new(remuda_core::ManualClock::new());
        let writer = Arc::new(
            PtyInputWriter::spawn(writer, Duration::from_millis(50), PTY_LATE_SUBMIT_BOUND)
                .unwrap(),
        );
        writer.set_clock(clock.clone());

        let first_writer = Arc::clone(&writer);
        let first = std::thread::spawn(move || first_writer.write_bounded(b"text"));
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
        assert!(matches!(
            first.join().unwrap(),
            Err(AgentError::WriteTimeout { .. })
        ));
        assert_eq!(
            writer.chain_after_stalled(b"\r", Duration::ZERO),
            ChainOutcome::Chained
        );
        let expected_abandonment_at = clock.now();

        release_tx.send(()).unwrap();
        if fail_on_write == 2 {
            assert_eq!(started_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 2);
            release_tx.send(()).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while writer.is_busy() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(!writer.is_busy());
        assert_eq!(*captured.lock().unwrap(), captured_before_retry);
        assert_eq!(
            writer.state.lock().unwrap().late_submit_abandoned_at,
            Some(expected_abandonment_at)
        );

        clock.advance(PTY_LATE_SUBMIT_BOUND + Duration::from_millis(1));
        assert!(matches!(
            writer.write_bounded(b"later input"),
            Err(AgentError::LateSubmitAbandoned { bound }) if bound == PTY_LATE_SUBMIT_BOUND
        ));
        writer.write_bounded(b"later input").unwrap();
        let mut expected = captured_before_retry.to_vec();
        expected.extend_from_slice(b"later input");
        assert_eq!(*captured.lock().unwrap(), expected);
    }

    #[test]
    fn late_text_write_error_is_reported_to_the_next_sender() {
        assert_late_write_error_is_reported(1, b"");
    }

    #[test]
    fn late_chained_return_error_is_reported_to_the_next_sender() {
        assert_late_write_error_is_reported(2, b"text");
    }

    #[test]
    fn worker_panic_resets_busy_instead_of_sticking_the_session() {
        let writer: SharedWriter = Arc::new(Mutex::new(Box::new(PanickingWrite)));
        let writer =
            PtyInputWriter::spawn(writer, Duration::from_millis(100), PTY_LATE_SUBMIT_BOUND)
                .unwrap();

        assert!(matches!(
            writer.write_bounded(b"panic"),
            Err(AgentError::Io(_))
        ));
        assert!(!writer.is_busy());
        assert!(matches!(
            writer.write_bounded(b"still available"),
            Err(AgentError::Io(_))
        ));
        assert!(!writer.is_busy());
    }

    #[test]
    fn resize_orders_output_and_leaves_the_grid_unchanged_on_ioctl_failure() {
        let old = Size::for_pane(80, 24);
        let narrow = Size::for_pane(79, 24);
        let screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
            old.rows(),
            old.cols(),
            SCROLLBACK_ROWS,
            StatusCallbacks::default(),
        )));
        let version = AtomicU64::new(0);
        let total = AtomicUsize::new(0);
        let (reply, _replies) = sync_channel(1);
        assert!(process_reader_chunk(
            "\x1b[?1049h\x1b[24;79H界".as_bytes(),
            &screen,
            &total,
            &version,
            &reply
        ));
        let before = version.load(Ordering::SeqCst);
        assert!(
            resize_pty_and_screen(&screen, narrow, &total, &version, |_| Err(io("test ioctl")))
                .is_err()
        );
        assert_eq!(version.load(Ordering::SeqCst), before);
        assert!(screen
            .lock()
            .unwrap()
            .screen()
            .cell(23, 79)
            .unwrap()
            .is_wide_continuation());

        std::thread::scope(|scope| {
            let (child_sized, redraw) = sync_channel(0);
            let (reader_arrived, wait) = sync_channel(0);
            let screen = &screen;
            let total = &total;
            let version = &version;
            let reply = &reply;
            let reader = scope.spawn(move || {
                redraw.recv().unwrap();
                assert!(matches!(
                    screen.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                ));
                reader_arrived.send(()).unwrap();
                // Old columns may already be queued ahead of the child's
                // width-dependent redraw. The last explicit repaint wins.
                assert!(process_reader_chunk(
                    "\x1b[24;80Ho\x1b[24;1H\x1b[2K\x1b[24;78H界".as_bytes(),
                    screen,
                    total,
                    version,
                    reply
                ));
            });
            resize_pty_and_screen(screen, narrow, total, version, |size| {
                assert_eq!(size.cols, 79);
                child_sized.send(()).unwrap();
                wait.recv().unwrap();
                Ok(())
            })
            .unwrap();
            reader.join().unwrap();
        });
        let snapshot = capture_snapshot(&screen, narrow, &total, &version, 0).unwrap();
        assert_eq!(snapshot.output_version, Some(before + 2));
        assert_eq!(snapshot.snapshot.cells[23][77].text, "界");
        assert!(snapshot.snapshot.cells[23][78].text.is_empty());
        assert_eq!(
            (snapshot.snapshot.cursor.row, snapshot.snapshot.cursor.col),
            (23, 78)
        );

        resize_pty_and_screen(&screen, old, &total, &version, |_| Ok(())).unwrap();
        assert!(process_reader_chunk(
            "\x1b[24;1H\x1b[2K\x1b[24;79H界\x1b[?1049l".as_bytes(),
            &screen,
            &total,
            &version,
            &reply
        ));
        let snapshot = capture_snapshot(&screen, old, &total, &version, 0).unwrap();
        assert_eq!(snapshot.snapshot.cells[23].len(), 80);
        assert_eq!(snapshot.snapshot.cells[23][78].text, " ");
        assert_eq!(
            (snapshot.snapshot.cursor.row, snapshot.snapshot.cursor.col),
            (0, 0)
        );
    }

    #[test]
    fn parser_panic_refuses_partial_screen_until_child_resets_terminal() {
        let (pending, _replies) = sync_channel(1);
        let size = Size::for_pane(80, 24);
        let screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
            size.rows(),
            size.cols(),
            SCROLLBACK_ROWS,
            StatusCallbacks::default(),
        )));
        let total = AtomicUsize::new(0);
        let version = AtomicU64::new(0);
        let capture = || capture_snapshot(&screen, size, &total, &version, 0);
        let feed = |bytes: &[u8]| {
            assert!(process_reader_chunk(
                bytes, &screen, &total, &version, &pending
            ));
        };
        feed(b"before");
        assert!(capture().is_ok());
        let mut parser = screen.lock().unwrap();
        assert!(!guard_parser(&mut parser, "test", (24, 80), |_| panic!(
            "injected parser fault"
        )));
        drop(parser);
        feed(b"\x1b[2J\x1b[Hpartial");
        assert!(
            matches!(capture(), Err(AgentError::Io(message)) if message == SCREEN_NEEDS_REDRAW)
        );
        feed(b"\x1b");
        assert!(capture().is_err());
        feed(b"c");
        assert!(capture().is_err());
        feed(b"\x1b[?2004h\x1b[24;78H");
        assert!(capture().is_err());
        feed(b"ok");
        let snapshot = capture().unwrap().snapshot;
        assert_eq!(snapshot.cells[23][77].text, "o");
        assert_eq!((snapshot.cursor.row, snapshot.cursor.col), (23, 79));
    }

    #[test]
    fn cursor_reply_does_not_block_reader_and_retries_when_writer_is_busy() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter =
            Arc::new(Mutex::new(Box::new(CaptureWrites(Arc::clone(&captured)))));
        let reader_closed = Arc::new(AtomicBool::new(false));
        let pending = spawn_reply_worker(Arc::clone(&writer), reader_closed, "cursor");
        let screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
            24,
            80,
            SCROLLBACK_ROWS,
            StatusCallbacks::default(),
        )));
        let scrollback_total = AtomicUsize::new(0);
        let output_version = AtomicU64::new(0);
        let guard = writer.lock().unwrap();
        let started = std::time::Instant::now();
        assert!(process_reader_chunk(
            DSR_CURSOR,
            &screen,
            &scrollback_total,
            &output_version,
            &pending.clone(),
        ));
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(captured.lock().unwrap().is_empty());
        assert!(process_reader_chunk(
            b"x",
            &screen,
            &scrollback_total,
            &output_version,
            &pending.clone(),
        ));
        assert_eq!(output_version.load(Ordering::SeqCst), 2);
        drop(guard);
        wait_for_captured(&captured, b"\x1b[1;1R");
    }

    #[test]
    fn cursor_query_reply_survives_split_reads() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: SharedWriter =
            Arc::new(Mutex::new(Box::new(CaptureWrites(Arc::clone(&captured)))));
        let screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
            24,
            80,
            SCROLLBACK_ROWS,
            StatusCallbacks::default(),
        )));
        let scrollback_total = AtomicUsize::new(0);
        let output_version = AtomicU64::new(0);
        let reader_closed = Arc::new(AtomicBool::new(false));
        let pending = spawn_reply_worker(Arc::clone(&writer), reader_closed, "cursor");

        for chunk in [b"\x1b[".as_slice(), b"6n"] {
            assert!(process_reader_chunk(
                chunk,
                &screen,
                &scrollback_total,
                &output_version,
                &pending.clone(),
            ));
        }
        wait_for_captured(&captured, b"\x1b[1;1R");
    }

    #[test]
    #[cfg(unix)]
    fn pty_answers_mixed_queries_in_order() {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "stty raw -echo; printf '\\033[6n\\033]7501;?\\007\\033[c'; dd bs=1 count=23 2>/dev/null | od -An -tx1; sleep 2"]);
        let mut agent = PtyAgent::spawn(command, Size::new(80, 24)).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let screen = agent.screen_text().unwrap();
            let bytes = screen.split_whitespace().collect::<Vec<_>>().join(" ");
            if bytes
                .contains("1b 5b 31 3b 31 52 1b 5d 37 35 30 31 3b 3f 1b 5c 1b 5b 3f 31 3b 32 63")
            {
                break;
            }
            assert!(Instant::now() < until, "screen: {screen:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        agent.terminate().unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn pty_answers_program_status_query_before_da1() {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "stty raw -echo; printf '\\033]7501;?\\033\\\\\\033[c'; dd bs=1 count=17 2>/dev/null | od -An -tx1; sleep 2"]);
        let mut agent = PtyAgent::spawn(command, Size::new(80, 24)).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let screen = agent.screen_text().unwrap();
            let bytes = screen.split_whitespace().collect::<Vec<_>>().join(" ");
            if bytes.contains("1b 5d 37 35 30 31 3b 3f 1b 5c 1b 5b 3f 31 3b 32") {
                break;
            }
            assert!(Instant::now() < until, "screen: {screen:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        agent.terminate().unwrap();
    }

    #[test]
    fn mixed_terminal_queries_preserve_source_order() {
        let input = b"\x1b[6n\x1b]7501;?\x1b\\\x1b[c\x1b[6n";
        for split in 0..=input.len() {
            let (pending, replies) = sync_channel(32);
            let screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
                24,
                80,
                0,
                StatusCallbacks::default(),
            )));
            let count = AtomicUsize::new(0);
            let version = AtomicU64::new(0);
            for chunk in [&input[..split], &input[split..]] {
                assert!(process_reader_chunk(
                    chunk, &screen, &count, &version, &pending
                ));
            }
            let mut bytes = Vec::new();
            while let Ok(reply) = replies.try_recv() {
                bytes.extend(reply);
            }
            assert_eq!(bytes, b"\x1b[1;1R\x1b]7501;?\x1b\\\x1b[?1;2c\x1b[1;1R");
        }
    }

    #[test]
    fn program_status_query_reply_precedes_device_attributes() {
        let mut parser =
            vt100::Parser::new_with_callbacks(24, 80, SCROLLBACK_ROWS, StatusCallbacks::default());
        parser.process(b"\x1b]7501;?\x1b\\\x1b[c");
        assert_eq!(
            parser.callbacks_mut().take_control_reply(),
            Some(b"\x1b]7501;?\x1b\\".to_vec())
        );
        assert_eq!(
            parser.callbacks_mut().take_control_reply(),
            Some(b"\x1b[?1;2c".to_vec())
        );
    }

    #[test]
    fn program_status_is_typed_and_a_query_preserves_it() {
        let mut parser =
            vt100::Parser::new_with_callbacks(24, 80, SCROLLBACK_ROWS, StatusCallbacks::default());
        let scrollback_total = AtomicUsize::new(0);
        process_output(
            &mut parser,
            b"\x1b]7501;state=working:app=codex:msg=c2VjcmV0\x1b\\",
            &scrollback_total,
        );
        let observed = parser
            .callbacks()
            .tracker
            .observation()
            .expect("working status");
        assert_eq!(
            observed.status.state,
            remuda_core::session::agent::ProgramState::Working
        );
        assert_eq!(observed.status.app.as_deref(), Some("codex"));
        // A feature query does not overwrite the typed status.
        process_output(&mut parser, b"\x1b]7501;?\x07", &scrollback_total);
        let observed = parser
            .callbacks()
            .tracker
            .observation()
            .expect("query leaves the last report");
        assert_eq!(
            observed.status.state,
            remuda_core::session::agent::ProgramState::Working
        );
    }

    fn wait_for_captured(captured: &Arc<Mutex<Vec<u8>>>, expected: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let current = captured.lock().unwrap().clone();
            if current == expected {
                return;
            }
            assert!(Instant::now() < deadline, "captured reply: {current:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl PtyAgent {
    fn record_exit_status(&mut self, status: portable_pty::ExitStatus) {
        let signal = status.signal().and_then(signal_number);
        self.exit_info = Some(ExitInfo {
            exit_code: if signal.is_none() {
                Some(status.exit_code())
            } else {
                None
            },
            signal,
            signal_name: signal_name(signal.unwrap_or_default()),
        });
    }
}

#[cfg(unix)]
struct Signal {
    number: i32,
    name: &'static str,
    descriptions: &'static [&'static str],
}

#[cfg(unix)]
macro_rules! signal {
    ($name:ident, $($description:literal),+) => {
        Signal {
            number: libc::$name,
            name: stringify!($name),
            descriptions: &[$($description),+],
        }
    };
}

#[cfg(unix)]
const SIGNALS: &[Signal] = &[
    signal!(SIGHUP, "hangup", "hangup (terminal line hangup)"),
    signal!(SIGINT, "interrupt", "interrupt (user)"),
    signal!(SIGQUIT, "quit", "quit (core dumped)"),
    signal!(
        SIGILL,
        "illegal instruction",
        "illegal instruction (core dumped)"
    ),
    signal!(SIGTRAP, "trace/bpt trap", "trace/breakpoint trap"),
    signal!(SIGABRT, "abort trap", "aborted", "abort trap (core dumped)"),
    signal!(SIGBUS, "bus error", "bus error (core dumped)"),
    signal!(SIGFPE, "floating point exception", "arithmetic exception"),
    signal!(SIGKILL, "killed", "killed (no core)"),
    signal!(SIGUSR1, "user defined signal 1"),
    signal!(SIGUSR2, "user defined signal 2"),
    signal!(
        SIGSEGV,
        "segmentation fault",
        "segmentation fault (core dumped)"
    ),
    signal!(SIGPIPE, "broken pipe"),
    signal!(SIGALRM, "alarm clock"),
    signal!(SIGTERM, "terminated", "termination"),
];

pub(crate) fn signal_number(description: &str) -> Option<i32> {
    if let Some(number) = description
        .rsplit_once(':')
        .and_then(|(_, number)| number.trim().parse().ok())
    {
        return Some(number);
    }

    #[cfg(unix)]
    {
        let description = description
            .split_once(':')
            .map_or(description, |(name, _)| name)
            .trim()
            .to_ascii_lowercase();
        SIGNALS
            .iter()
            .find(|signal| signal.descriptions.contains(&description.as_str()))
            .map(|signal| signal.number)
    }
    #[cfg(not(unix))]
    {
        let _ = description;
        None
    }
}

#[cfg(unix)]
pub(crate) fn signal_name(signal: i32) -> Option<String> {
    SIGNALS
        .iter()
        .find(|entry| entry.number == signal)
        .map(|entry| entry.name.to_owned())
}

#[cfg(not(unix))]
pub(crate) fn signal_name(_: i32) -> Option<String> {
    None
}

fn capture_snapshot(
    screen: &Mutex<vt100::Parser<StatusCallbacks>>,
    size: Size,
    scrollback_total: &AtomicUsize,
    output_version: &AtomicU64,
    scrollback: usize,
) -> Result<VersionedSnapshot> {
    let mut parser = screen.lock().map_err(|_| io("screen lock poisoned"))?;
    require_screen(parser.callbacks().recovery.pending())?;
    let screen = parser.screen_mut();
    let previous = screen.scrollback();
    screen.set_scrollback(usize::MAX);
    let scrollback_len = screen.scrollback();
    screen.set_scrollback(previous);
    let (cells, wrapped, cursor) = with_scrollback(screen, scrollback, |screen| {
        let cursor = if scrollback == 0 {
            let (row, col) = display_cursor(screen);
            Cursor {
                row,
                col,
                visible: !screen.hide_cursor(),
            }
        } else {
            Cursor {
                row: 0,
                col: 0,
                visible: false,
            }
        };
        (
            styled_cells(screen, size),
            (0..size.rows())
                .map(|row| screen.row_wrapped(row))
                .collect(),
            cursor,
        )
    });
    let version = output_version.load(Ordering::SeqCst);
    Ok(VersionedSnapshot {
        snapshot: ScreenSnapshot {
            cells,
            wrapped,
            cursor,
            scrollback_len,
            scrollback_total: scrollback_total.load(Ordering::Relaxed),
        },
        output_version: Some(version),
        modes: None,
        instance_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[cfg(unix)]
    #[derive(Debug)]
    struct WaitErrorChild;

    #[cfg(unix)]
    impl portable_pty::ChildKiller for WaitErrorChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(Self)
        }
    }

    #[cfg(unix)]
    impl portable_pty::Child for WaitErrorChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("wait failed"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    #[cfg(unix)]
    #[test]
    fn terminate_ends_its_job_once_even_when_the_session_is_already_dead() {
        let mut command = CommandBuilder::new("printf");
        command.arg("done");
        let mut agent = PtyAgent::spawn(command, Size::new(80, 24)).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let ended = Arc::clone(&calls);
        agent.end_job = Box::new(move || {
            ended.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        agent.terminate().unwrap();
        agent.terminate().unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_ends_its_job_when_wait_fails() {
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", "exit 0"]);
        let mut agent = PtyAgent::spawn(command, Size::new(80, 24)).unwrap();
        agent.child.kill().unwrap();
        let _ = agent.child.wait();
        agent.child = Box::new(WaitErrorChild);
        let calls = Arc::new(AtomicUsize::new(0));
        let ended = Arc::clone(&calls);
        agent.end_job = Box::new(move || {
            ended.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        assert!(agent.terminate().is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[test]
    fn signal_catalog_round_trips_descriptions_and_prioritizes_numbers() {
        for signal in super::SIGNALS {
            for description in signal.descriptions {
                assert_eq!(signal_number(description), Some(signal.number));
            }
            assert_eq!(
                super::signal_name(signal.number).as_deref(),
                Some(signal.name)
            );
        }
        assert_eq!(signal_number("Terminated: 42"), Some(42));
        assert_eq!(signal_number("unknown"), None);
        assert_eq!(super::signal_name(0), None);
    }

    #[cfg(unix)]
    #[test]
    fn portable_pty_signal_descriptions_map_without_numeric_suffixes() {
        assert_eq!(signal_number("Terminated"), Some(libc::SIGTERM));
        assert_eq!(signal_number("Killed"), Some(libc::SIGKILL));
        assert_eq!(signal_number("Hangup"), Some(libc::SIGHUP));
        assert_eq!(signal_number("Interrupt"), Some(libc::SIGINT));
        assert_eq!(signal_number("Terminated: 15"), Some(libc::SIGTERM));
    }

    #[test]
    fn temporary_scrollback_view_restores_after_panic() {
        let mut parser = vt100::Parser::new(2, 5, 4);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour\r\n");
        parser.screen_mut().set_scrollback(1);
        let original = parser.screen().scrollback();

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_scrollback(parser.screen_mut(), 0, |_| panic!("exercise unwind"));
        }));

        assert!(panic.is_err());
        assert_eq!(parser.screen().scrollback(), original);
    }

    #[test]
    fn monotonic_scrollback_counter_advances_after_retained_history_is_full() {
        let mut parser =
            vt100::Parser::new_with_callbacks(24, 80, SCROLLBACK_ROWS, StatusCallbacks::default());
        let total = AtomicUsize::new(0);
        let fill: String = (0..SCROLLBACK_ROWS + 100)
            .map(|row| format!("row-{row:05}\r\n"))
            .collect();
        process_output(&mut parser, fill.as_bytes(), &total);
        assert_eq!(retained_history_len(&mut parser), SCROLLBACK_ROWS);
        assert!(total.load(Ordering::Relaxed) >= SCROLLBACK_ROWS);

        let before = total.load(Ordering::Relaxed);
        process_output(&mut parser, b"tail\r\ntail\r\ntail\r\n", &total);
        assert_eq!(retained_history_len(&mut parser), SCROLLBACK_ROWS);
        assert_eq!(total.load(Ordering::Relaxed) - before, 3);
    }

    #[test]
    fn scrollback_counter_is_exact_when_crlf_is_split_across_output_chunks() {
        let mut parser = vt100::Parser::new(2, 10, 20);
        let total = AtomicUsize::new(0);
        for part in [b"a\r".as_slice(), b"\n", b"b\r", b"\n", b"c\r", b"\n"] {
            process_output(&mut parser, part, &total);
        }
        assert_eq!(total.load(Ordering::Relaxed), 2);
        assert_eq!(retained_history_len(&mut parser), 2);
    }

    fn retained_history_len<CB: vt100::Callbacks>(parser: &mut vt100::Parser<CB>) -> usize {
        let screen = parser.screen_mut();
        let previous = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let len = screen.scrollback();
        screen.set_scrollback(previous);
        len
    }

    fn wait_for(agent: &mut PtyAgent, needle: &str) {
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if agent.screen_text().unwrap().contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {needle:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// [MEASURED, Linux] Reproduces "no colour in the TUI pane": `screen_text`
    /// (what `Capture` serves) discards SGR that `screen_bytes` (what `attach`
    /// uses) keeps. See docs/steps/018.
    #[test]
    fn screen_text_strips_colour_that_screen_bytes_keeps() {
        let mut cmd = CommandBuilder::new("printf");
        cmd.arg("\x1b[31mred\x1b[0m");
        let mut agent = PtyAgent::spawn(cmd, Size::new(80, 24)).unwrap();
        wait_for(&mut agent, "red");

        let text = agent.screen_text().unwrap();
        let bytes = agent.screen_bytes().unwrap();

        assert!(
            !text.contains('\x1b'),
            "screen_text (Capture, what the TUI pane reads) must be plain: {text:?}"
        );
        assert!(
            bytes.windows(2).any(|w| w == b"\x1b["),
            "screen_bytes (attach's initial repaint) must carry SGR: {bytes:?}"
        );
    }

    /// [MEASURED, Linux] `screen_cells` reads `vt100`'s own wide/continuation
    /// judgment for real Hangul, what `PtyAgent` actually hands the pane.
    /// See docs/steps/023.
    #[test]
    fn screen_cells_marks_a_wide_hangul_cell_and_its_empty_continuation() {
        let mut cmd = CommandBuilder::new("printf");
        cmd.arg("안녕!");
        let mut agent = PtyAgent::spawn(cmd, Size::new(80, 24)).unwrap();
        wait_for(&mut agent, "안녕!");

        let cells = agent.screen_cells().unwrap();
        let row0 = &cells[0];
        assert_eq!(row0[0].text, "안");
        assert!(row0[0].wide, "안 is East-Asian Wide: {:?}", row0[0]);
        assert_eq!(
            row0[1].text, "",
            "a wide cell's continuation carries no text of its own: {:?}",
            row0[1]
        );
        assert!(!row0[1].wide);
        assert_eq!(row0[2].text, "녕");
        assert!(row0[2].wide);
        assert_eq!(row0[3].text, "");
        assert!(!row0[3].wide);
        assert_eq!(row0[4].text, "!");
        assert!(!row0[4].wide);
        assert_eq!(
            row0[5].text, " ",
            "a genuinely blank ordinary cell still claims 1 column: {:?}",
            row0[5]
        );
    }

    /// [MEASURED, Linux] `screen_cells` is the styled readout `screen_text`
    /// cannot be: the cells under "red" carry the colour, and a cell the
    /// child never touched stays `Color::Default`. See docs/steps/020.
    #[test]
    fn screen_cells_carries_colour_that_screen_text_discards() {
        let mut cmd = CommandBuilder::new("printf");
        cmd.arg("\x1b[31mred\x1b[0m");
        let mut agent = PtyAgent::spawn(cmd, Size::new(80, 24)).unwrap();
        wait_for(&mut agent, "red");

        let cells = agent.screen_cells().unwrap();
        let row0 = &cells[0];
        assert_eq!(row0[0].text, "r");
        assert_eq!(row0[1].text, "e");
        assert_eq!(row0[2].text, "d");
        for c in &row0[0..3] {
            assert_eq!(c.fg, Color::Idx(1), "SGR 31 (red) is vt100 Idx(1): {c:?}");
        }
        assert_eq!(
            row0[3].fg,
            Color::Default,
            "a cell after the \\x1b[0m reset, never itself painted, stays default: {:?}",
            row0[3]
        );
    }

    /// [MEASURED, Linux] `vt100::Screen::hide_cursor` is `mode(MODE_HIDE_CURSOR)`
    /// under the hood — it tracks the child's own DECTCEM request rather than
    /// this process inferring it from raw bytes. See docs/steps/027.
    #[test]
    fn cursor_reports_the_childs_own_hide_request() {
        let mut cmd = CommandBuilder::new("printf");
        cmd.arg("before\x1b[?25lhidden");
        let mut agent = PtyAgent::spawn(cmd, Size::new(80, 24)).unwrap();
        wait_for(&mut agent, "hidden");

        let cursor = agent.cursor().unwrap();
        assert!(
            !cursor.visible,
            "the child asked for \\x1b[?25l — the pane must not paint a caret: {cursor:?}"
        );
    }
}
