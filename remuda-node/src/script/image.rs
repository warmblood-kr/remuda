//! The image: one Lua interpreter that lives as long as the daemon.
//!
//! # Why a thread and a channel, and not a mutex around `Lua`
//!
//! `mlua::Lua` is `!Send` without the `send` feature — a Lua state is
//! single-threaded, and no lock changes that. So the state is *pinned* to one
//! thread that owns it outright, and every other thread reaches it by posting a
//! job and waiting for the answer. A thread serving a queue is an event loop.
//!
//! Lua work is bounded by an instruction-count hook shared by the main state
//! and its coroutines. Rust calls and C-library functions run outside that
//! count; sessions remain Rust structs behind their own locks.
//!
//! ⚠ The corollary, named now so it is not discovered as a deadlock later: an
//! output pump may never *call into* Lua. If `on_output(session, fn)` is ever
//! added, the pump must post a job to this loop, not run the callback itself.

use crate::connection::reply_limit::MAX_REPLY_BYTES;
use crate::script::mcp::dispatch::{Dispatch, Trace, DISPATCH_BUDGET, NOT_DISPATCHED};
use crate::script::{self, inbox::ScopedInbox};
use crate::session::service::{ExitReason, SessionExit, SessionService};
use mlua::debug::Debug;
use mlua::{HookTriggers, Lua, Thread, VmState};
use remuda_core::workspace::inbox::InboxOp;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::c_void;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

#[cfg(any(test, unix))]
use std::sync::mpsc::Receiver;
/// Bounds every test barrier wait, so a regression fails instead of hanging (#651).
#[cfg(test)]
const TEST_BARRIER_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(unix)]
mod reload;
pub(crate) mod timers;

// `Response::Error` remains a plain string on the wire. This reserved control
// prefix carries typed failures to the CLI without changing ordinary errors.
const TYPED_FAILURE_PREFIX: &str = "\u{1e}REMUDA_FAIL:";
const LUA_HOOK_INTERVAL: u32 = 10_000;
const MAX_TIMER_CALLBACKS_PER_TURN: usize = 1;
// About 0.6 seconds at the measured 360M instructions/second in release builds.
const LUA_INSTRUCTION_LIMIT: u64 = 200_000_000;
const LUA_EXECUTION_LIMIT_MESSAGE: &str = "Lua execution limit exceeded";

#[derive(Clone, Default)]
struct LuaExecutionBudget {
    depth: Rc<Cell<usize>>,
    instructions: Rc<Cell<u64>>,
    expired: Rc<Cell<bool>>,
    coroutines: Rc<RefCell<Vec<Thread>>>,
    coroutine_pointers: Rc<RefCell<HashSet<usize>>>,
}

struct LuaExecutionGuard<'lua> {
    lua: &'lua Lua,
    depth: Rc<Cell<usize>>,
    instructions: Rc<Cell<u64>>,
    expired: Rc<Cell<bool>>,
    coroutines: Rc<RefCell<Vec<Thread>>>,
    coroutine_pointers: Rc<RefCell<HashSet<usize>>>,
}

impl Drop for LuaExecutionGuard<'_> {
    fn drop(&mut self) {
        let depth = self.depth.get().saturating_sub(1);
        self.depth.set(depth);
        if depth == 0 {
            self.lua.remove_hook();
            for thread in self.coroutines.borrow().iter() {
                thread.remove_hook();
            }
            self.coroutines.borrow_mut().clear();
            self.coroutine_pointers.borrow_mut().clear();
            self.instructions.set(0);
            self.expired.set(false);
        }
    }
}

impl LuaExecutionBudget {
    fn hook(&self) -> impl Fn(&Lua, &Debug) -> mlua::Result<VmState> + 'static {
        let instructions = Rc::clone(&self.instructions);
        let expired = Rc::clone(&self.expired);
        move |_, _| {
            advance_budget(&instructions, &expired, u64::from(LUA_HOOK_INTERVAL))?;
            Ok(VmState::Continue)
        }
    }

    fn install_thread(&self, thread: Thread) -> mlua::Result<()> {
        let pointer = thread.to_pointer() as usize;
        let mut pointers = self.coroutine_pointers.borrow_mut();
        if !pointers.insert(pointer) {
            return Ok(());
        }
        drop(pointers);
        if let Err(error) = thread.set_hook(
            HookTriggers::new().every_nth_instruction(LUA_HOOK_INTERVAL),
            self.hook(),
        ) {
            self.coroutine_pointers.borrow_mut().remove(&pointer);
            return Err(error);
        }
        self.coroutines.borrow_mut().push(thread);
        Ok(())
    }

    fn charge_coroutine(&self) -> mlua::Result<()> {
        advance_budget(
            &self.instructions,
            &self.expired,
            u64::from(LUA_HOOK_INTERVAL),
        )
    }

    /// One outer instruction budget covers nested execution and all coroutines.
    /// Its guard removes every hook after success, error, or unwinding.
    fn run<T, E: ToString>(
        &self,
        lua: &Lua,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, String> {
        let outermost = self.depth.get() == 0;
        if outermost {
            self.instructions.set(0);
            self.expired.set(false);
            let result = lua.set_hook(
                HookTriggers::new().every_nth_instruction(LUA_HOOK_INTERVAL),
                self.hook(),
            );
            if let Err(error) = result {
                return Err(error.to_string());
            }
        }
        self.depth.set(self.depth.get() + 1);
        let _guard = LuaExecutionGuard {
            lua,
            depth: Rc::clone(&self.depth),
            instructions: Rc::clone(&self.instructions),
            expired: Rc::clone(&self.expired),
            coroutines: Rc::clone(&self.coroutines),
            coroutine_pointers: Rc::clone(&self.coroutine_pointers),
        };
        let result = operation();
        if self.expired.get() {
            Err(LUA_EXECUTION_LIMIT_MESSAGE.into())
        } else {
            result.map_err(|error| error.to_string())
        }
    }
}

fn advance_budget(instructions: &Cell<u64>, expired: &Cell<bool>, amount: u64) -> mlua::Result<()> {
    let count = instructions.get().saturating_add(amount);
    instructions.set(count);
    if count >= LUA_INSTRUCTION_LIMIT {
        expired.set(true);
        Err(mlua::Error::RuntimeError(
            LUA_EXECUTION_LIMIT_MESSAGE.into(),
        ))
    } else {
        Ok(())
    }
}

/// A deliberate CLI failure raised by Lua code with `remuda.fail`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedFailure {
    pub message: String,
    pub code: u8,
}

impl TypedFailure {
    fn wire_message(&self) -> String {
        format!("{TYPED_FAILURE_PREFIX}{}\n{}", self.code, self.message)
    }
}

impl fmt::Display for TypedFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for TypedFailure {}

#[derive(Debug)]
struct CapturedPrintLimit {
    size: usize,
}

impl fmt::Display for CapturedPrintLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "captured print output exceeds the {} MiB output limit (at least {} bytes)",
            MAX_REPLY_BYTES / (1024 * 1024),
            self.size
        )
    }
}

impl Error for CapturedPrintLimit {}

/// Read a typed failure encoded by the image, if the response carries one.
pub fn typed_failure_message(value: &str) -> Option<(u8, &str)> {
    let value = value.strip_prefix(TYPED_FAILURE_PREFIX)?;
    let (code, message) = value.split_once('\n')?;
    let code = code.parse::<u8>().ok()?;
    (code != 0).then_some((code, message))
}

/// One unit of work for the image: source to evaluate, and where the answer
/// goes. The reply channel is per-job rather than shared, so two callers
/// waiting at once cannot receive each other's result.
struct Job {
    kind: JobKind,
    reply: Option<Sender<Result<String, String>>>,
}

enum InboxRequest {
    Workspace(script::workspace_inbox::Step),
    Operator {
        operation: InboxOp,
        scope: Option<ScopedInbox>,
    },
    Peer {
        envelope: crate::cluster::inbox::PeerEnvelope,
        source: String,
    },
}

enum JobKind {
    Eval {
        code: String,
        name: Option<String>,
        allow_pending: bool,
        caller: CallerContext,
        dispatch: Option<Arc<Dispatch>>,
    },
    Inbox {
        request: InboxRequest,
        caller: CallerContext,
        _permit: QueuePermit,
    },
    RenderSessionView {
        sessions: Vec<remuda_core::SessionSummary>,
        width: u16,
        _permit: RenderViewPermit,
    },
    StopModules,
    #[cfg(unix)]
    HoldForReload {
        decision: Receiver<Sender<()>>,
        result: Sender<Result<(), Vec<String>>>,
    },
    RunSchedules {
        now: f64,
    },
    HttpComplete {
        id: u64,
        result: Result<crate::connection::http::HttpResponse, String>,
        _permit: QueuePermit,
    },
    PeerCertificateComplete {
        id: u64,
        result: Result<crate::connection::http::PeerCertificate, String>,
        _permit: QueuePermit,
    },
    SessionOutput(SessionOutputNotifier),
    SessionOutputFlush(SessionOutputNotifier),
    #[cfg(test)]
    StopImage,
    #[cfg(test)]
    SeedCaller(CallerContext),
    #[cfg(test)]
    ReadCaller,
    #[cfg(test)]
    FireTimers,
    #[cfg(test)]
    InstallTestBarrier {
        entered: Sender<()>,
        release: Arc<Mutex<Receiver<()>>>,
    },
}

const MAX_INBOX_JOBS: usize = 32;

struct QueuePermit(Arc<AtomicUsize>);

impl QueuePermit {
    fn tracked(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(count))
    }
}

impl Drop for QueuePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

static RENDER_VIEW_BUSY: AtomicBool = AtomicBool::new(false);
struct RenderViewPermit;
impl Drop for RenderViewPermit {
    fn drop(&mut self) {
        RENDER_VIEW_BUSY.store(false, Ordering::Release);
    }
}

/// How much the daemon can say about the process that submitted this Eval.
#[derive(Clone, Debug)]
pub(crate) struct CallerContext {
    pub kind: CallerKind,
    pub session: Option<String>,
    pub instance_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum CallerKind {
    Session,
    Outside,
    PairedInbox,
    PeerInbox,
    Unknown,
}

impl Default for CallerContext {
    fn default() -> Self {
        Self {
            kind: CallerKind::Unknown,
            session: None,
            instance_id: None,
        }
    }
}

struct SessionOutputState {
    name: String,
    latest_version: AtomicU64,
    delivered_version: AtomicU64,
    queued: AtomicBool,
    accepting: AtomicBool,
    monitor_finished: Mutex<bool>,
    monitor_finished_cv: Condvar,
}

/// A coalescing wake for one session's output hook.
#[derive(Clone)]
pub struct SessionOutputNotifier {
    jobs: Sender<Job>,
    state: Arc<SessionOutputState>,
}

impl SessionOutputNotifier {
    pub fn notify(&self, version: u64) {
        if !self.state.accepting.load(Ordering::Acquire) {
            return;
        }
        self.state.latest_version.store(version, Ordering::Release);
        self.enqueue();
    }

    pub fn deactivate(&self) {
        self.state.accepting.store(false, Ordering::Release);
    }

    /// Queue the final generation before the monitor is marked finished. The
    /// caller may itself be a Lua request, so waiting here would deadlock the
    /// image worker; the exit notification is queued after this flush instead.
    pub fn flush(&self, version: u64) {
        self.state.latest_version.store(version, Ordering::Release);
        self.deactivate();
        let _ = self.jobs.send(Job {
            kind: JobKind::SessionOutputFlush(self.clone()),
            reply: None,
        });
    }

    pub fn finish_monitor(&self) {
        if let Ok(mut finished) = self.state.monitor_finished.lock() {
            *finished = true;
            self.state.monitor_finished_cv.notify_all();
        }
    }

    /// Bounded: ConPTY can hold a dead session's output pipe open, and the
    /// caller may be the image thread itself (`remuda.ls()` reaps there).
    fn wait_monitor(&self) {
        if let Ok(finished) = self.state.monitor_finished.lock() {
            let _ = self.state.monitor_finished_cv.wait_timeout_while(
                finished,
                crate::session::pty::PTY_WRITE_TIMEOUT,
                |finished| !*finished,
            );
        }
    }

    fn enqueue(&self) {
        if !self.state.accepting.load(Ordering::Acquire)
            || self
                .state
                .queued
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        if self
            .jobs
            .send(Job {
                kind: JobKind::SessionOutput(self.clone()),
                reply: None,
            })
            .is_err()
        {
            self.state.accepting.store(false, Ordering::Release);
            self.state.queued.store(false, Ordering::Release);
        }
    }

    fn finish(&self, delivered_version: u64) {
        self.state.queued.store(false, Ordering::Release);
        if self.state.accepting.load(Ordering::Acquire)
            && self.state.latest_version.load(Ordering::Acquire) != delivered_version
        {
            self.enqueue();
        }
    }
}

fn deliver_session_output(lua: &Lua, notifier: &SessionOutputNotifier, version: u64) {
    if version <= notifier.state.delivered_version.load(Ordering::Acquire) {
        return;
    }
    let code = format!(
        "remuda.emit('session_output', {}, {{version={version}}})",
        crate::script::mcp::lua_string(&notifier.state.name)
    );
    if let Err(error) = eval(lua, &code, None) {
        eprintln!("remuda session_output hook error: {error}");
    }
    notifier
        .state
        .delivered_version
        .store(version, Ordering::Release);
}

/// A handle to the daemon's Lua image. Cloneable and `Send`; the interpreter
/// itself never leaves its thread.
#[derive(Clone)]
pub struct Image {
    jobs: Sender<Job>,
    inbox_jobs: Arc<AtomicUsize>,
    http_callbacks: Arc<AtomicUsize>,
    #[cfg(unix)]
    reload_admission: Arc<Mutex<bool>>,
    pub(crate) workspace_events: crate::workspace::events::Feed,
    user_config: Arc<Mutex<Option<Result<(), String>>>>,
    pending: crate::daemon::pending::PendingReplies,
    http: crate::connection::http::HttpClient,
    session_outputs: Arc<Mutex<HashMap<String, SessionOutputNotifier>>>,
}

impl Image {
    /// Start the interpreter and return a handle to it. `socket` is the
    /// daemon's own, for bindings that act on a session by name (attach,
    /// capture, ...).
    // `registry` lets a read-only binding like `ls` answer in-process
    // instead of looping a request back over that same socket. `counters`
    // is the daemon's own named `Counters`, shared with `Ticker`.
    pub fn spawn(
        socket: &Path,
        registry: Arc<remuda_core::Registry>,
        counters: Arc<crate::script::tick::Counters>,
    ) -> Self {
        Self::spawn_with_sessions(
            socket,
            Arc::new(SessionService::for_socket(socket, registry)),
            counters,
        )
    }

    pub(crate) fn spawn_with_sessions(
        socket: &Path,
        sessions: Arc<SessionService>,
        counters: Arc<crate::script::tick::Counters>,
    ) -> Self {
        let (jobs, inbox) = channel::<Job>();
        let socket: PathBuf = socket.to_path_buf();
        let image = Self {
            jobs,
            inbox_jobs: Arc::new(AtomicUsize::new(0)),
            http_callbacks: Arc::new(AtomicUsize::new(0)),
            #[cfg(unix)]
            reload_admission: Arc::new(Mutex::new(false)),
            workspace_events: Default::default(),
            user_config: Arc::new(Mutex::new(None)),
            pending: crate::daemon::pending::PendingReplies::default(),
            http: crate::connection::http::HttpClient::default(),
            session_outputs: Arc::new(Mutex::new(HashMap::new())),
        };
        let handle = image.clone();

        std::thread::spawn(move || {
            let lua = Lua::new();
            let caller = Rc::new(RefCell::new(CallerContext::default()));
            let timers = Rc::new(RefCell::new(timers::TimerService::new()));
            let budget = LuaExecutionBudget::default();
            // Everything `print` writes during one job, so it can travel back
            // to whoever asked instead of vanishing. `Rc` rather than `Arc`
            // because this never leaves the thread — the whole reason the
            // interpreter is pinned here.
            let printed = Rc::new(RefCell::new(String::new()));

            // A failure here means no image at all, so every eval must say so
            // rather than the thread dying quietly and every caller hanging.
            let ready = budget
                .run(&lua, || {
                    script::bindings(
                        &lua,
                        &socket,
                        sessions,
                        counters,
                        handle.clone(),
                        Rc::clone(&caller),
                        Rc::clone(&timers),
                    )
                    .and_then(|table| {
                        let config = Arc::clone(&handle.user_config);
                        crate::terminal::keybindings::install(&lua, &table, move || {
                            let status = config.lock().unwrap();
                            (
                                status.is_some(),
                                status
                                    .as_ref()
                                    .and_then(|result| result.as_ref().err().cloned()),
                            )
                        })?;
                        lua.globals().set("remuda", table)
                    })
                    .and_then(|()| install_execution_guards(&lua, budget.clone()))
                    // The tool frame loads after bindings and guard helpers,
                    // before any caller can access it.
                    .and_then(|()| crate::script::install_tools(&lua))
                    .and_then(|()| remove_execution_guard_helpers(&lua))
                    .and_then(|()| script::hide_module_activator(&lua))
                    .and_then(|()| capture_print(&lua, Rc::clone(&printed)))
                })
                .map_err(|e| e.to_string());

            loop {
                let timeout = timers.borrow_mut().wait_timeout();
                let received = match timeout {
                    Some(timeout) => inbox.recv_timeout(timeout),
                    None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match received {
                    Ok(job) => {
                        printed.borrow_mut().clear();
                        #[cfg(unix)]
                        if let JobKind::HoldForReload { decision, result } = job.kind {
                            if reload::hold_for_reload(
                                &lua, &budget, &handle, &ready, decision, result,
                            ) {
                                break;
                            }
                            continue;
                        }
                        #[cfg(test)]
                        let stop_image = matches!(job.kind, JobKind::StopImage);
                        #[cfg(not(test))]
                        let stop_image = false;
                        let answer =
                            process_job(&lua, &budget, &handle, &printed, &ready, &job, &caller);
                        answer_job(&handle, job.reply, answer);
                        if !stop_image {
                            run_timers_after_job(&lua, &budget, &timers, &job.kind);
                        }
                        if stop_image {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        run_due_timers(&lua, &budget, &timers);
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        image
    }

    /// Send `code` without waiting for it to finish — `tick.rs` needs this so
    /// its own callback's duration never blocks it or the FIFO queue behind it.
    pub fn submit(
        &self,
        code: &str,
        name: Option<&str>,
    ) -> Result<std::sync::mpsc::Receiver<Result<String, String>>, String> {
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::Eval {
                    code: code.to_string(),
                    name: name.map(str::to_string),
                    allow_pending: false,
                    caller: CallerContext::default(),
                    dispatch: None,
                },
                reply: Some(reply),
            })
            .map_err(|_| "the image is not running".to_string())?;
        Ok(answer)
    }

    /// Queue a native ticker pass so each due schedule receives its own Lua
    /// instruction budget instead of sharing the entire tick's allowance.
    pub fn submit_due_schedules(
        &self,
        now: f64,
    ) -> Result<std::sync::mpsc::Receiver<Result<String, String>>, String> {
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::RunSchedules { now },
                reply: Some(reply),
            })
            .map_err(|_| "the image is not running".to_string())?;
        Ok(answer)
    }

    pub fn pending_replies(&self) -> crate::daemon::pending::PendingReplies {
        self.pending.clone()
    }

    #[cfg(test)]
    fn seed_caller_for_test(&self, caller: CallerContext) {
        self.jobs
            .send(Job {
                kind: JobKind::SeedCaller(caller),
                reply: None,
            })
            .unwrap();
    }

    #[cfg(test)]
    fn read_caller_for_test(&self) -> String {
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::ReadCaller,
                reply: Some(reply),
            })
            .unwrap();
        answer.recv().unwrap().unwrap()
    }

    #[cfg(test)]
    fn fire_timers_for_test(&self) {
        self.jobs
            .send(Job {
                kind: JobKind::FireTimers,
                reply: None,
            })
            .unwrap();
    }

    #[cfg(test)]
    fn install_test_barrier(&self) -> (Receiver<()>, Sender<()>) {
        let (entered, entered_rx) = channel();
        let (release_tx, release) = channel();
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::InstallTestBarrier {
                    entered,
                    release: Arc::new(Mutex::new(release)),
                },
                reply: Some(reply),
            })
            .unwrap();
        answer
            .recv_timeout(TEST_BARRIER_PATIENCE)
            .expect("test barrier installed")
            .unwrap();
        (entered_rx, release_tx)
    }

    pub fn session_output_notifier(&self, name: &str, id: &str) -> SessionOutputNotifier {
        let notifier = SessionOutputNotifier {
            jobs: self.jobs.clone(),
            state: Arc::new(SessionOutputState {
                name: name.to_string(),
                latest_version: AtomicU64::new(0),
                delivered_version: AtomicU64::new(0),
                queued: AtomicBool::new(false),
                accepting: AtomicBool::new(true),
                monitor_finished: Mutex::new(false),
                monitor_finished_cv: Condvar::new(),
            }),
        };
        if let Ok(mut outputs) = self.session_outputs.lock() {
            outputs.insert(id.to_string(), notifier.clone());
        }
        notifier
    }

    /// Wait for the output monitor to flush its final event before announcing
    /// that this session exited; FIFO submission then preserves event order.
    pub fn wait_session_output_monitor(&self, id: &str) {
        let notifier = self
            .session_outputs
            .lock()
            .ok()
            .and_then(|outputs| outputs.get(id).cloned());
        if let Some(notifier) = notifier {
            notifier.wait_monitor();
            if let Ok(mut outputs) = self.session_outputs.lock() {
                if outputs
                    .get(id)
                    .is_some_and(|current| Arc::ptr_eq(&current.state, &notifier.state))
                {
                    outputs.remove(id);
                }
            }
        }
    }

    /// Give the output monitor its bounded wait before queueing the Lua exit hook.
    pub(crate) fn publish_session_exit(&self, exit: SessionExit) {
        self.workspace_events
            .clear_attention(&exit.name, &exit.instance_id);
        self.wait_session_output_monitor(&exit.id);
        let reason = match exit.reason {
            ExitReason::Closed => "closed",
            ExitReason::Exited => "exited",
        };
        let mut fields = vec![format!("reason={}", script::mcp::lua_string(reason))];
        if let Some(info) = exit.exit_info {
            if let Some(exit_code) = info.exit_code {
                fields.push(format!("exit_code={exit_code}"));
            }
            if matches!(exit.reason, ExitReason::Exited) {
                if let Some(signal) = info.signal {
                    fields.push(format!("signal={signal}"));
                }
                if let Some(signal_name) = info.signal_name {
                    fields.push(format!(
                        "signal_name={}",
                        script::mcp::lua_string(&signal_name)
                    ));
                }
            }
        }
        fields.push(format!(
            "instance_id={}",
            script::mcp::lua_string(&exit.instance_id)
        ));
        let details = format!("{{{}}}", fields.join(", "));
        let _ = self.submit(
            &format!(
                "remuda.emit('session_exited', {}, {})",
                script::mcp::lua_string(&exit.name),
                details,
            ),
            None,
        );
    }

    pub fn discard_session_output_monitor(&self, id: &str, notifier: &SessionOutputNotifier) {
        notifier.deactivate();
        notifier.finish_monitor();
        if let Ok(mut outputs) = self.session_outputs.lock() {
            if outputs
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(&current.state, &notifier.state))
            {
                outputs.remove(id);
            }
        }
    }

    /// Notify every deferred caller before modules and the Lua runtime stop.
    pub fn shutdown_pending_replies(&self) {
        self.finish_pending_replies(false);
    }

    /// Fail every deferred reply still waiting, as a stop does; `reloaded`
    /// tells the caller a reload handed the socket over and to ask again.
    pub fn finish_pending_replies(&self, reloaded: bool) {
        if reloaded {
            self.pending.reloaded();
        } else {
            self.pending.shutdown();
        }
        const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
        if let Ok(answer) = self.submit("__remuda_pending_tick()", Some("@remuda/pending-shutdown"))
        {
            let _ = answer.recv_timeout(DRAIN_TIMEOUT);
        }
    }

    #[cfg(test)]
    pub(crate) fn stop_for_test(&self) {
        let (reply, answer) = channel();
        if self
            .jobs
            .send(Job {
                kind: JobKind::StopImage,
                reply: Some(reply),
            })
            .is_ok()
        {
            let _ = answer.recv_timeout(std::time::Duration::from_secs(2));
        }
    }

    pub fn start_http(
        &self,
        request: crate::connection::http::HttpRequest,
    ) -> crate::connection::http::HttpTask {
        let jobs = self.jobs.clone();
        let permit = QueuePermit::tracked(&self.http_callbacks);
        self.http.start(request, move |id, result| {
            let _ = jobs.send(Job {
                kind: JobKind::HttpComplete {
                    id,
                    result,
                    _permit: permit,
                },
                reply: None,
            });
        })
    }

    pub fn start_peer_certificate(
        &self,
        request: crate::connection::http::HttpRequest,
    ) -> crate::connection::http::HttpTask {
        let jobs = self.jobs.clone();
        let permit = QueuePermit::tracked(&self.http_callbacks);
        self.http
            .start_peer_certificate(request, move |id, result| {
                let _ = jobs.send(Job {
                    kind: JobKind::PeerCertificateComplete {
                        id,
                        result,
                        _permit: permit,
                    },
                    reply: None,
                });
            })
    }

    /// Publish config completion outside the Lua queue, so an early keymap
    /// request observes loading without blocking the interpreter or listener.
    pub(crate) fn finish_user_config(&self, result: Result<(), String>) {
        *self.user_config.lock().unwrap() = Some(result);
    }

    /// Evaluate `code` in the image and wait for the result. State persists
    /// between calls — a `-e`, a script and a REPL line are all doors into one
    /// interpreter, and a variable set by any of them outlives the call.
    pub fn eval(&self, code: &str, name: Option<&str>) -> Result<String, String> {
        let answer = {
            #[cfg(unix)]
            let _admission = self.admit_request()?;
            self.submit(code, name)?
        };
        answer
            .recv()
            .map_err(|_| "the image stopped without answering".to_string())?
    }

    pub(crate) fn eval_request(
        &self,
        code: &str,
        name: Option<&str>,
        caller: CallerContext,
    ) -> Result<String, String> {
        #[cfg(unix)]
        let admission = self.admit_request()?;
        let dispatch = Trace::from_chunk(name).map(|trace| {
            trace.event("lua_queued");
            Arc::new(Dispatch::new(trace, Instant::now() + DISPATCH_BUDGET))
        });
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::Eval {
                    code: code.to_string(),
                    name: name.map(str::to_string),
                    allow_pending: true,
                    caller,
                    dispatch: dispatch.clone(),
                },
                reply: Some(reply),
            })
            .map_err(|_| {
                if let Some(dispatch) = &dispatch {
                    dispatch.timeout().into()
                } else {
                    "the image is not running".to_string()
                }
            })?;
        #[cfg(unix)]
        drop(admission);
        if let Some(dispatch) = dispatch {
            return match answer.recv_timeout(dispatch.remaining()) {
                Ok(result) => result,
                Err(_) => Err(dispatch.timeout().to_string()),
            };
        }
        answer
            .recv()
            .map_err(|_| "the image stopped without answering".to_string())?
    }

    /// Use the same FIFO as existing Butler CLI and peer mail jobs.
    pub(crate) fn local_operator_inbox(
        &self,
        operation: InboxOp,
        caller: CallerContext,
    ) -> Result<String, String> {
        if !matches!(caller.kind, CallerKind::Outside) {
            return Err("workspace inbox requires the local operator".into());
        }
        if matches!(operation, InboxOp::ButlerTaskResult { .. }) {
            return Err("task results require the local Butler tunnel".into());
        }
        self.operator_inbox(operation, caller, None)
    }

    pub(crate) fn cluster_session_inbox(&self, operation: InboxOp) -> Result<String, String> {
        if !matches!(operation, InboxOp::SessionInbox { .. }) {
            return Err("invalid session inbox operation".into());
        }
        self.operator_inbox(
            operation,
            CallerContext {
                kind: CallerKind::PairedInbox,
                ..CallerContext::default()
            },
            None,
        )
    }

    pub(crate) fn paired_inbox(
        &self,
        operation: InboxOp,
        mailbox: String,
        request_id: Option<&str>,
    ) -> Result<String, String> {
        if matches!(
            operation,
            InboxOp::SessionInbox { .. } | InboxOp::ButlerTaskResult { .. }
        ) {
            return Err("operator inbox access denied".into());
        }
        script::inbox::validate_paired_id(&operation, request_id)?;
        let origin = if let Some(source) = operation.pinned_source() {
            let origin = crate::cluster::membership::nodes::load()
                .map_err(|error| error.to_string())?
                .map_or_else(
                    || remuda_core::workspace::cluster_inbox::STANDALONE_INBOX.to_owned(),
                    |(identity, _)| identity.node_fp,
                );
            if source != origin {
                return Err("operator inbox access denied".into());
            }
            Some(origin)
        } else {
            None
        };
        let caller = CallerContext {
            kind: CallerKind::PairedInbox,
            ..CallerContext::default()
        };
        self.operator_inbox(
            operation,
            caller,
            Some(ScopedInbox::Paired {
                mailbox,
                origin,
                request_id: request_id.map(str::to_owned),
            }),
        )
    }

    pub(crate) fn tunnel_inbox(
        &self,
        operation: InboxOp,
        mailbox: String,
        request_id: Option<String>,
    ) -> Result<String, String> {
        if !matches!(
            operation,
            InboxOp::Archive { .. }
                | InboxOp::History { .. }
                | InboxOp::ButlerTaskResult { .. }
                | InboxOp::Send { .. }
                | InboxOp::Reply { .. }
        ) {
            return Err("invalid Butler tunnel operation".into());
        }
        script::inbox::validate_paired_id(&operation, request_id.as_deref())?;
        self.operator_inbox(
            operation,
            CallerContext {
                kind: CallerKind::PairedInbox,
                ..CallerContext::default()
            },
            Some(ScopedInbox::ButlerTunnel {
                mailbox,
                request_id,
            }),
        )
    }

    fn operator_inbox(
        &self,
        operation: InboxOp,
        caller: CallerContext,
        scope: Option<ScopedInbox>,
    ) -> Result<String, String> {
        if matches!(
            &operation,
            InboxOp::GuardedGroupReply { .. }
                | InboxOp::GuardedThreadRemove { .. }
                | InboxOp::ScopedForward { .. }
                | InboxOp::ScopedCompose { .. }
        ) && !matches!(
            &scope,
            Some(ScopedInbox::Paired {
                origin: Some(_),
                ..
            })
        ) {
            return Err("operator inbox access denied".into());
        }
        script::inbox::validate(&operation)?;
        self.submit_inbox(InboxRequest::Operator { operation, scope }, caller)
    }

    pub(crate) fn peer_inbox(
        &self,
        envelope: crate::cluster::inbox::PeerEnvelope,
        source: String,
    ) -> Result<String, String> {
        let caller = CallerContext {
            kind: CallerKind::PeerInbox,
            ..CallerContext::default()
        };
        self.submit_inbox(InboxRequest::Peer { envelope, source }, caller)
    }

    pub(crate) fn workspace_inbox_step(
        &self,
        step: script::workspace_inbox::Step,
    ) -> Result<String, String> {
        // Composition itself has no local-operator capability. Only the
        // dispatch adapter holds the authenticated context for each call.
        self.submit_inbox(InboxRequest::Workspace(step), CallerContext::default())
    }

    fn submit_inbox(&self, request: InboxRequest, caller: CallerContext) -> Result<String, String> {
        #[cfg(unix)]
        let admission = self.admit_request()?;
        self.inbox_jobs
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_INBOX_JOBS).then_some(count + 1)
            })
            .map_err(|_| "workspace inbox is busy".to_owned())?;
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::Inbox {
                    request,
                    caller,
                    _permit: QueuePermit(Arc::clone(&self.inbox_jobs)),
                },
                reply: Some(reply),
            })
            .map_err(|_| "the image is not running".to_owned())?;
        #[cfg(unix)]
        drop(admission);
        answer
            .recv()
            .map_err(|_| "the image stopped without answering".to_owned())?
    }

    /// One bounded view job at a time, including jobs whose caller timed out.
    pub(crate) fn render_session_view(
        &self,
        sessions: Vec<remuda_core::SessionSummary>,
        width: u16,
    ) -> Result<String, String> {
        #[cfg(unix)]
        let admission = self.admit_request()?;
        RENDER_VIEW_BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| "session view renderer busy".to_owned())?;
        let permit = RenderViewPermit;
        let (reply, answer) = channel();
        self.jobs
            .send(Job {
                kind: JobKind::RenderSessionView {
                    sessions,
                    width,
                    _permit: permit,
                },
                reply: Some(reply),
            })
            .map_err(|_| "the image is not running".to_owned())?;
        #[cfg(unix)]
        drop(admission);
        answer
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| "session view renderer timed out".to_owned())?
    }

    /// Best-effort module cleanup for clean daemon shutdown. A stuck user
    /// callback must not hold shutdown indefinitely.
    pub fn stop_modules_bounded(&self) {
        const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
        let (reply, answer) = channel();
        if self
            .jobs
            .send(Job {
                kind: JobKind::StopModules,
                reply: Some(reply),
            })
            .is_ok()
        {
            let _ = answer.recv_timeout(STOP_TIMEOUT);
        }
    }
}

pub(crate) const REAP_PROCESSES: &str =
    "for _, id in ipairs(remuda.processes()) do remuda._process_killpg(id) end";

// The work may finish after its caller leaves. Keep no deferred reply that
// nobody will collect.
fn answer_job(
    image: &Image,
    reply: Option<Sender<Result<String, String>>>,
    answer: Result<String, String>,
) {
    if let Some(reply) = reply {
        if let Err(std::sync::mpsc::SendError(Ok(value))) = reply.send(answer) {
            if let Some(id) = image.pending.pending_id(&value) {
                image.pending.abandon(id);
            }
        }
    }
}

fn run_timers_after_job(
    lua: &Lua,
    budget: &LuaExecutionBudget,
    timers: &timers::SharedTimerService,
    _job: &JobKind,
) {
    #[cfg(test)]
    if matches!(_job, JobKind::FireTimers) {
        run_due_timers_at(
            lua,
            budget,
            timers,
            Instant::now() + std::time::Duration::from_secs(86_401),
        );
        return;
    }
    run_due_timers(lua, budget, timers);
}

#[allow(
    clippy::too_many_lines,
    reason = "test-only caller probes exercise reset order at each internal callback boundary"
)]
fn process_job(
    lua: &Lua,
    budget: &LuaExecutionBudget,
    handle: &Image,
    printed: &Rc<RefCell<String>>,
    ready: &Result<(), String>,
    job: &Job,
    caller: &Rc<RefCell<CallerContext>>,
) -> Result<String, String> {
    match ready {
        Err(why) => Err(format!("image failed to start: {why}")),
        Ok(()) => match &job.kind {
            JobKind::Eval {
                code,
                name,
                allow_pending,
                caller: request_caller,
                dispatch,
            } => {
                if dispatch.as_ref().is_some_and(|dispatch| !dispatch.begin()) {
                    return Err(NOT_DISPATCHED.into());
                }
                *caller.borrow_mut() = request_caller.clone();
                handle.pending.begin_eval();
                let answer = budget
                    .run(lua, || eval(lua, code, name.as_deref()))
                    .and_then(|value| {
                        if handle.pending.pending_id(&value).is_some() {
                            Ok(value)
                        } else {
                            join_output(&printed.borrow(), value)
                        }
                    });
                let pending_id = answer
                    .as_ref()
                    .ok()
                    .and_then(|value| handle.pending.pending_id(value));
                if let Some(dispatch) = dispatch {
                    dispatch.trace.event(if pending_id.is_some() {
                        "lua_deferred"
                    } else {
                        "lua_return"
                    });
                    if dispatch.remaining().is_zero() {
                        *caller.borrow_mut() = CallerContext::default();
                        handle.pending.finish_eval(None);
                        return Err(dispatch.timeout().into());
                    }
                }
                // Keep daemon-derived process identity scoped to this one Eval;
                // schedules, module lifecycle hooks, and native jobs stay unknown.
                *caller.borrow_mut() = CallerContext::default();
                if pending_id.is_some() && !allow_pending {
                    handle.pending.finish_eval(None);
                    Err("pending replies may only be returned from a daemon request".into())
                } else {
                    handle.pending.finish_eval(pending_id);
                    answer
                }
            }
            JobKind::Inbox {
                request,
                caller: request_caller,
                ..
            } => {
                *caller.borrow_mut() = request_caller.clone();
                let result = budget.run(lua, || match request {
                    InboxRequest::Workspace(step) => step.run(lua),
                    InboxRequest::Operator { operation, scope } => {
                        script::inbox::run(lua, operation, scope.as_ref())
                    }
                    InboxRequest::Peer { envelope, source } => {
                        script::inbox::receive_peer(lua, envelope.json(), source)
                    }
                });
                *caller.borrow_mut() = CallerContext::default();
                result
            }
            JobKind::RenderSessionView {
                sessions, width, ..
            } => {
                *caller.borrow_mut() = CallerContext::default();
                budget.run(lua, || render_session_view(lua, sessions, *width))
            }
            JobKind::StopModules => {
                *caller.borrow_mut() = CallerContext::default();
                budget.run(lua, || script::stop_modules(lua).map(|()| String::new()))
            }
            #[cfg(unix)]
            JobKind::HoldForReload { .. } => unreachable!("handled by the worker loop"),
            JobKind::RunSchedules { now } => {
                *caller.borrow_mut() = CallerContext::default();
                run_due_schedules(lua, budget, *now)
            }
            JobKind::HttpComplete { id, result, .. } => {
                *caller.borrow_mut() = CallerContext::default();
                if let Err(error) = budget.run(lua, || deliver_http(lua, *id, result.clone())) {
                    eprintln!("remuda: HTTP callback delivery failed: {error}");
                }
                Ok(String::new())
            }
            JobKind::PeerCertificateComplete { id, result, .. } => {
                *caller.borrow_mut() = CallerContext::default();
                if let Err(error) =
                    budget.run(lua, || deliver_peer_certificate(lua, *id, result.clone()))
                {
                    eprintln!("remuda: peer certificate callback delivery failed: {error}");
                }
                Ok(String::new())
            }
            JobKind::SessionOutput(notifier) => {
                *caller.borrow_mut() = CallerContext::default();
                let version = notifier.state.latest_version.load(Ordering::Acquire);
                let _ = budget.run(lua, || -> mlua::Result<()> {
                    deliver_session_output(lua, notifier, version);
                    Ok(())
                });
                notifier.finish(version);
                Ok(String::new())
            }
            JobKind::SessionOutputFlush(notifier) => {
                *caller.borrow_mut() = CallerContext::default();
                let version = notifier.state.latest_version.load(Ordering::Acquire);
                let _ = budget.run(lua, || -> mlua::Result<()> {
                    deliver_session_output(lua, notifier, version);
                    Ok(())
                });
                Ok(String::new())
            }
            #[cfg(test)]
            JobKind::StopImage => {
                *caller.borrow_mut() = CallerContext::default();
                Ok(String::new())
            }
            #[cfg(test)]
            JobKind::SeedCaller(seed) => {
                *caller.borrow_mut() = seed.clone();
                Ok(String::new())
            }
            #[cfg(test)]
            JobKind::ReadCaller => {
                let caller = caller.borrow();
                let kind = match &caller.kind {
                    CallerKind::Session => "session",
                    CallerKind::Outside => "outside",
                    CallerKind::PairedInbox => "paired_inbox",
                    CallerKind::PeerInbox => "peer_inbox",
                    CallerKind::Unknown => "unknown",
                };
                Ok(format!(
                    "{kind}:{}:{}",
                    caller.session.as_deref().unwrap_or("nil"),
                    caller.instance_id.as_deref().unwrap_or("nil")
                ))
            }
            #[cfg(test)]
            JobKind::FireTimers => Ok(String::new()),
            #[cfg(test)]
            JobKind::InstallTestBarrier { entered, release } => {
                *caller.borrow_mut() = CallerContext::default();
                let entered = entered.clone();
                let release = Arc::clone(release);
                let barrier = lua
                    .create_function(move |_, ()| {
                        entered.send(()).map_err(mlua::Error::external)?;
                        let release = release
                            .lock()
                            .map_err(|_| mlua::Error::runtime("test barrier mutex poisoned"))?;
                        release
                            .recv_timeout(TEST_BARRIER_PATIENCE)
                            .map_err(mlua::Error::external)?;
                        Ok(())
                    })
                    .map_err(|error| error.to_string())?;
                lua.globals()
                    .set("__remuda_test_barrier", barrier)
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        },
    }
}

fn run_due_schedules(lua: &Lua, budget: &LuaExecutionBudget, now: f64) -> Result<String, String> {
    let due = budget.run(lua, || {
        let remuda: mlua::Table = lua.globals().get("remuda")?;
        let take_due: mlua::Function = remuda.get("_take_due_schedules")?;
        take_due.call::<mlua::Table>(now)
    })?;
    for entry in due.sequence_values::<mlua::Table>() {
        let entry = entry.map_err(|error| error.to_string())?;
        let name: String = entry.get("name").map_err(|error| error.to_string())?;
        let handle: mlua::Table = entry.get("handle").map_err(|error| error.to_string())?;
        let callback_result = budget.run(lua, || {
            let remuda: mlua::Table = lua.globals().get("remuda")?;
            let run_schedule: mlua::Function = remuda.get("_run_schedule")?;
            run_schedule.call::<bool>(handle)
        });
        if let Err(error) = callback_result {
            eprintln!("remuda schedule error for {name}: {error}");
        }
    }
    Ok(String::new())
}

fn run_due_timers(lua: &Lua, budget: &LuaExecutionBudget, timers: &timers::SharedTimerService) {
    run_due_timers_at(lua, budget, timers, Instant::now());
}

fn run_due_timers_at(
    lua: &Lua,
    budget: &LuaExecutionBudget,
    timers: &timers::SharedTimerService,
    now: Instant,
) {
    // Return to the image inbox between callbacks so an overdue timer batch
    // cannot keep ordinary work queued behind every due callback.
    for _ in 0..MAX_TIMER_CALLBACKS_PER_TURN {
        let fire = match timers.borrow_mut().take_due(lua, now) {
            Ok(Some(fire)) => fire,
            Ok(None) => return,
            Err(error) => {
                eprintln!("remuda timer dequeue error: {error}");
                return;
            }
        };
        let callback_result = budget.run(lua, || fire.callback.call::<()>(()));
        if let Err(error) = callback_result {
            eprintln!("remuda timer callback error: {error}");
        }
        if fire.repeating {
            timers.borrow_mut().finish_fire(fire.id, Instant::now());
        }
    }
}

fn install_execution_guards(lua: &Lua, budget: LuaExecutionBudget) -> mlua::Result<()> {
    let expired = budget.clone();
    lua.globals().set(
        "__remuda_budget_expired",
        lua.create_function(move |_, ()| Ok(expired.expired.get()))?,
    )?;
    let coroutine_budget = budget.clone();
    lua.globals().set(
        "__remuda_install_coroutine_hook",
        lua.create_function(move |_, thread: Thread| coroutine_budget.install_thread(thread))?,
    )?;
    let charge_budget = budget.clone();
    lua.globals().set(
        "__remuda_charge_coroutine",
        lua.create_function(move |_, ()| charge_budget.charge_coroutine())?,
    )?;
    lua.load(include_str!("execution_guards.lua")).exec()?;
    Ok(())
}

fn remove_execution_guard_helpers(lua: &Lua) -> mlua::Result<()> {
    lua.globals()
        .set("__remuda_budget_expired", mlua::Value::Nil)?;
    lua.globals()
        .set("__remuda_install_coroutine_hook", mlua::Value::Nil)?;
    lua.globals()
        .set("__remuda_charge_coroutine", mlua::Value::Nil)?;
    Ok(())
}

fn deliver_peer_certificate(
    lua: &Lua,
    id: u64,
    result: Result<crate::connection::http::PeerCertificate, String>,
) -> mlua::Result<()> {
    let key = format!("remuda.http.callback.{id}");
    let callback: mlua::Function = lua.named_registry_value(&key)?;
    lua.set_named_registry_value(&key, mlua::Value::Nil)?;
    let value = lua.create_table()?;
    match result {
        Ok(peer) => {
            value.set("sha256", peer.sha256)?;
            value.set("spki_sha256", peer.spki_sha256)?;
            value.set("not_before", peer.not_before)?;
            value.set("not_after", peer.not_after)?;
            value.set("trusted", peer.trusted)?;
            if let Some(reason) = peer.reason {
                value.set("reason", reason)?;
            }
        }
        Err(error) => value.set("error", error)?,
    }
    callback.call::<()>(value)
}

fn deliver_http(
    lua: &Lua,
    id: u64,
    result: Result<crate::connection::http::HttpResponse, String>,
) -> mlua::Result<()> {
    let key = format!("remuda.http.callback.{id}");
    let callback: mlua::Function = lua.named_registry_value(&key)?;
    lua.set_named_registry_value(&key, mlua::Value::Nil)?;
    let value = lua.create_table()?;
    match result {
        Ok(response) => {
            value.set("status", response.status)?;
            let headers = lua.create_table()?;
            for (name, values) in response.headers {
                if values.len() == 1 {
                    headers.set(name, lua.create_string(&values[0])?)?;
                } else {
                    let array = lua.create_table()?;
                    for (i, entry) in values.iter().enumerate() {
                        array.set(i + 1, lua.create_string(entry)?)?;
                    }
                    headers.set(name, array)?;
                }
            }
            value.set("headers", headers)?;
            value.set("body", lua.create_string(&response.body)?)?;
            if let Some(peer) = response.peer_certificate {
                let certificate = lua.create_table()?;
                certificate.set("sha256", peer.sha256)?;
                certificate.set("spki_sha256", peer.spki_sha256)?;
                certificate.set("not_before", peer.not_before)?;
                certificate.set("not_after", peer.not_after)?;
                certificate.set("trusted", peer.trusted)?;
                value.set("peer_certificate", certificate)?;
            }
        }
        Err(error) => value.set("error", error)?,
    }
    callback.call::<()>(value)
}

fn render_session_view(
    lua: &Lua,
    sessions: &[remuda_core::SessionSummary],
    width: u16,
) -> Result<String, String> {
    let render =
        || -> mlua::Result<(usize, Vec<remuda_core::workspace::session_view::ViewEntry>)> {
            let remuda: mlua::Table = lua.globals().get("remuda")?;
            let function: mlua::Function = remuda.get("_render_sessions_snapshot")?;
            let rows = crate::script::session_rows(lua, sessions.to_vec())?;
            let result: mlua::Table = function.call((rows, width))?;
            let height: usize = result.get("height")?;
            let items: mlua::Table = result.get("entries")?;
            if items.raw_len() > 256 {
                return Err(mlua::Error::runtime("too many view rows"));
            }
            let mut entries = Vec::new();
            for entry in items.sequence_values::<mlua::Table>() {
                let entry = entry?;
                let lines: mlua::Table = entry.get("lines")?;
                if lines.raw_len() > 3 {
                    return Err(mlua::Error::runtime("too many view lines"));
                }
                entries.push(remuda_core::workspace::session_view::ViewEntry {
                    name: entry.get("name")?,
                    instance_id: entry.get("instance_id")?,
                    lines: lines
                        .sequence_values::<String>()
                        .collect::<mlua::Result<Vec<_>>>()?,
                });
            }
            Ok((height, entries))
        };
    let (height, entries) = render().map_err(|error| error.to_string())?;
    let view =
        remuda_core::workspace::session_view::SessionView::new(sessions.to_vec(), height, entries);
    view.validate().map_err(str::to_owned)?;
    let result = serde_json::to_string(&view).map_err(|error| error.to_string())?;
    if result.len() > 32768 {
        return Err("session view too large".into());
    }
    Ok(result)
}

/// Evaluate one chunk, expression-first: `return <code>` is tried before plain
/// `<code>` (the reference REPL's `addreturn` trick), so `-e "1+1"` prints `2`
/// and `-e "x = 1"` still works. Results are `tostring`ed and tab-joined.
fn eval(lua: &Lua, code: &str, name: Option<&str>) -> Result<String, String> {
    // Lua's own convention: `@` means "this is a filename", `=` means "use
    // this verbatim". A script keeps the path it came from so a traceback
    // names a file an editor can jump to; a `-e` or REPL line has no file, and
    // `(eval)` is what it should be called instead of a quoted copy of itself.
    let chunk = name.map_or_else(|| "=(eval)".to_string(), |n| format!("@{n}"));

    // Only a compile failure means "not an expression" — a runtime error in
    // an expression must not run the code a second time as statements (#128).
    let function = match lua
        .load(format!("return {code}"))
        .set_name(&chunk)
        .into_function()
    {
        Ok(function) => function,
        // Not an expression. Run it as statements, and report *that* error if
        // it fails — reporting the expression-parse error instead would name a
        // `return` the user never wrote, which is the single most confusing
        // thing this function could do.
        Err(_) => lua
            .load(code)
            .set_name(&chunk)
            .into_function()
            .map_err(|e| e.to_string())?,
    };
    let values = function.call::<mlua::MultiValue>(()).map_err(|error| {
        error
            .downcast_ref::<CapturedPrintLimit>()
            .map(ToString::to_string)
            .or_else(|| {
                error
                    .downcast_ref::<TypedFailure>()
                    .map(TypedFailure::wire_message)
            })
            .unwrap_or_else(|| error.to_string())
    })?;

    if values.len() == 1 {
        if let Some(value) = values.iter().next() {
            if let Some(marker) = pending_marker(value) {
                return Ok(marker);
            }
        }
    }

    let mut rendered = String::new();
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            ensure_reply_size(rendered.len().saturating_add(1))?;
            rendered.push('\t');
        }
        let remaining = MAX_REPLY_BYTES.saturating_sub(rendered.len());
        rendered.push_str(&render_for_reply(value, remaining)?);
    }
    Ok(rendered)
}

fn pending_marker(value: &mlua::Value) -> Option<String> {
    match value {
        mlua::Value::UserData(data) => data
            .borrow::<crate::daemon::pending::PendingHandle>()
            .ok()
            .map(|handle| handle.marker().to_string()),
        mlua::Value::Table(table) => {
            let handle = match table
                .raw_get::<mlua::Value>("__remuda_pending_handle")
                .ok()?
            {
                mlua::Value::UserData(data) => data,
                _ => return None,
            };
            handle
                .borrow::<crate::daemon::pending::PendingHandle>()
                .ok()
                .map(|handle| handle.marker().to_string())
        }
        _ => None,
    }
}

/// Point `print` at a buffer instead of the daemon's stdout, which is
/// `Stdio::null()` — without this a script's `print` vanishes and the caller
/// sees nothing. Lua semantics kept: `tostring`ed, tab-separated, newline.
fn capture_print(lua: &Lua, into: Rc<RefCell<String>>) -> mlua::Result<()> {
    let print = lua.create_function(move |_, values: mlua::MultiValue| {
        let mut buffer = into.borrow_mut();
        let mut line = String::new();
        for (index, value) in values.iter().enumerate() {
            if index != 0 {
                let next = buffer.len().saturating_add(line.len()).saturating_add(2);
                ensure_print_reply_size(next)?;
                line.push('\t');
            }
            let used = buffer.len().saturating_add(line.len()).saturating_add(1);
            let remaining = MAX_REPLY_BYTES.saturating_sub(used);
            match render_for_reply(value, remaining) {
                Ok(rendered) => line.push_str(&rendered),
                Err(_) => {
                    let value_len = match value {
                        mlua::Value::String(value) => value.to_string_lossy().len(),
                        _ => render(value).len(),
                    };
                    return Err(mlua::Error::external(CapturedPrintLimit {
                        size: buffer
                            .len()
                            .saturating_add(line.len())
                            .saturating_add(value_len)
                            .saturating_add(1),
                    }));
                }
            }
        }
        let next = buffer.len().saturating_add(line.len()).saturating_add(1);
        ensure_print_reply_size(next)?;
        buffer.push_str(&line);
        buffer.push('\n');
        Ok(())
    })?;
    lua.globals().set("print", print)
}

fn ensure_print_reply_size(size: usize) -> mlua::Result<()> {
    if size > MAX_REPLY_BYTES {
        Err(mlua::Error::external(CapturedPrintLimit { size }))
    } else {
        Ok(())
    }
}

/// What the caller sees: anything printed, then whatever the chunk came to.
/// Either half may be empty, and neither leaves a stray blank line behind.
fn join_output(printed: &str, value: String) -> Result<String, String> {
    match (printed.trim_end_matches('\n'), value) {
        ("", value) => Ok(value),
        (printed, value) if value.is_empty() => {
            ensure_reply_size(printed.len())?;
            Ok(printed.to_string())
        }
        (printed, value) => {
            let size = printed.len().saturating_add(value.len()).saturating_add(1);
            ensure_reply_size(size)?;
            Ok(format!("{printed}\n{value}"))
        }
    }
}

fn render_for_reply(value: &mlua::Value, remaining: usize) -> Result<String, String> {
    if let mlua::Value::String(string) = value {
        let bytes = string.as_bytes();
        ensure_reply_size(bytes.len())?;
        if bytes.len() > remaining {
            return Err(reply_limit_error(bytes.len()));
        }
        let rendered = string.to_string_lossy();
        ensure_reply_size(rendered.len())?;
        if rendered.len() > remaining {
            return Err(reply_limit_error(rendered.len()));
        }
        return Ok(rendered);
    }

    let rendered = render(value);
    ensure_reply_size(rendered.len())?;
    if rendered.len() > remaining {
        return Err(reply_limit_error(rendered.len()));
    }
    Ok(rendered)
}

fn ensure_reply_size(size: usize) -> Result<(), String> {
    if size > MAX_REPLY_BYTES {
        Err(reply_limit_error(size))
    } else {
        Ok(())
    }
}

fn reply_limit_error(size: usize) -> String {
    format!(
        "synchronous reply exceeds the {} MiB output limit (at least {size} bytes)",
        MAX_REPLY_BYTES / (1024 * 1024)
    )
}

/// Deliberately small: a table printed at a REPL is for reading, and anything
/// past this is a dump. Both caps elide with `…` rather than truncating
/// silently, so a short rendering never reads as a whole table.
const MAX_DEPTH: usize = 4;
const MAX_ITEMS: usize = 32;

/// One value as a Lua user expects to see it: `tostring` semantics, minus the
/// address on functions and threads — an address differs every run, so an
/// expected output could not be written down. Tables render their contents.
fn render(value: &mlua::Value) -> String {
    match value {
        mlua::Value::Nil => "nil".to_string(),
        mlua::Value::Boolean(b) => b.to_string(),
        mlua::Value::Integer(i) => i.to_string(),
        mlua::Value::Number(n) => n.to_string(),
        mlua::Value::String(s) => s.to_string_lossy().to_string(),
        mlua::Value::Table(t) => render_table(t, 0, &mut Vec::new()),
        other => format!("<{}>", other.type_name()),
    }
}

/// A value seen *inside* a table, where `1` and `"1"` must not look alike —
/// so strings are quoted here and bare at top level, keeping `tostring`
/// semantics for `print` and for `remuda -e "s"`.
fn element(value: &mlua::Value, depth: usize, seen: &mut Vec<*const c_void>) -> String {
    match value {
        mlua::Value::String(s) => format!("{:?}", s.to_string_lossy()),
        mlua::Value::Table(t) => render_table(t, depth, seen),
        other => render(other),
    }
}

/// A table by its contents. `seen` holds the tables on the path from the root,
/// so `t.self = t` renders `<cycle>` instead of recursing forever.
fn render_table(t: &mlua::Table, depth: usize, seen: &mut Vec<*const c_void>) -> String {
    let identity = t.to_pointer();
    if seen.contains(&identity) {
        return "<cycle>".to_string();
    }
    if depth >= MAX_DEPTH {
        return "{…}".to_string();
    }
    seen.push(identity);
    let body = table_body(t, depth, seen);
    seen.pop();
    body
}

/// Array part in index order, then every other key sorted — an address is not
/// the only thing that varies between runs, and Lua's hash order is the other.
fn table_body(t: &mlua::Table, depth: usize, seen: &mut Vec<*const c_void>) -> String {
    let len = t.raw_len();
    let mut items: Vec<String> = (1..=len)
        .take(MAX_ITEMS)
        .map(|i| element(&t.raw_get(i).unwrap_or(mlua::Value::Nil), depth + 1, seen))
        .collect();

    let mut keyed: Vec<(String, String, String)> = t
        .pairs::<mlua::Value, mlua::Value>()
        .flatten()
        .filter(|(k, _)| !in_array_part(k, len))
        .map(|(k, v)| {
            let sort_by = element(&k, depth + 1, seen);
            let shown = format!(
                "{} = {}",
                key(&k, depth, seen),
                element(&v, depth + 1, seen)
            );
            (k.type_name().to_string(), sort_by, shown)
        })
        .collect();
    keyed.sort();

    let elided = items.len() < len || items.len() + keyed.len() > MAX_ITEMS;
    items.extend(
        keyed
            .into_iter()
            .take(MAX_ITEMS.saturating_sub(items.len()))
            .map(|(_, _, shown)| shown),
    );
    if elided {
        items.push("…".to_string());
    }
    format!("{{{}}}", items.join(", "))
}

/// Whether `raw_len`'s array part already rendered this key.
fn in_array_part(k: &mlua::Value, len: usize) -> bool {
    matches!(k, mlua::Value::Integer(i) if *i >= 1 && (*i as usize) <= len)
}

/// `name = v` when the key is a bare Lua identifier, `["a b"] = v` otherwise —
/// both are what you would type to build the table back.
fn key(k: &mlua::Value, depth: usize, seen: &mut Vec<*const c_void>) -> String {
    if let mlua::Value::String(s) = k {
        let text = s.to_string_lossy();
        let identifier = !text.is_empty()
            && !text.starts_with(|c: char| c.is_ascii_digit())
            && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if identifier {
            return text.to_string();
        }
    }
    format!("[{}]", element(k, depth + 1, seen))
}

#[cfg(test)]
mod tests {
    use super::{capture_print, eval, render, CallerContext, CallerKind, Image};
    use mlua::Lua;
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::connection::reply_limit::MAX_REPLY_BYTES;

    fn lifecycle_lua() -> Lua {
        let lua = Lua::new();
        let remuda = lua.create_table().unwrap();
        remuda
            .set("_registry", lua.create_table().unwrap())
            .unwrap();
        lua.globals().set("remuda", remuda).unwrap();
        crate::script::install_tools(&lua).unwrap();
        lua
    }

    #[test]
    fn bundled_modules_load_without_a_package_loader_and_keep_source_names() {
        let lua = Lua::new();
        let globals = lua.globals();
        for name in ["require", "package", "dofile", "loadfile"] {
            globals.set(name, mlua::Value::Nil).unwrap();
        }
        let api = lua.create_table().unwrap();
        api.set("_registry", lua.create_table().unwrap()).unwrap();
        globals.set("remuda", api.clone()).unwrap();
        crate::script::install_tools(&lua).unwrap();

        for (word, source) in [
            ("expect", "@remuda/script/terminal/expect.lua"),
            ("input_line_empty", "@remuda/script/terminal/input.lua"),
            (
                "_render_sessions_snapshot",
                "@remuda/script/presentation/session_list.lua",
            ),
            ("_call", "@remuda/script/tools/mcp.lua"),
            ("tool", "@remuda/script/tools/registry.lua"),
            (
                "_registry_dump",
                "@remuda/script/tools/registry_formats.lua",
            ),
            ("pending", "@remuda/script/runtime/pending.lua"),
            ("schedule", "@remuda/script/runtime/schedules.lua"),
            ("after", "@remuda/script/runtime/timers.lua"),
            ("on", "@remuda/script/events/hooks.lua"),
            ("advise", "@remuda/script/events/advice.lua"),
            (
                "extension_command",
                "@remuda/script/cli/extension_commands.lua",
            ),
            ("contribute", "@remuda/script/mods/contributions.lua"),
            ("_module_readiness", "@remuda/script/mods/readiness.lua"),
            ("_module_set_field", "@remuda/script/mods/owner.lua"),
            ("_activate_module", "@remuda/script/mods/lifecycle.lua"),
        ] {
            let function: mlua::Function = api.get(word).unwrap();
            assert_eq!(function.info().source.as_deref(), Some(source));
        }
        for private in [
            "bundle",
            "registries",
            "prepare_manifest",
            "modules",
            "scope",
        ] {
            assert!(!globals.contains_key(private).unwrap(), "{private}");
            assert!(!api.contains_key(private).unwrap(), "{private}");
        }
    }

    #[test]
    fn session_snapshot_renderer_binds_decorated_rows_to_immutable_instances() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/session_snapshot_renderer_binds_decorated_rows_to_immutable_instances.lua"),
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn session_snapshot_renderer_recreated_name_does_not_inherit_selection() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/session_snapshot_renderer_recreated_name_does_not_inherit_selection.lua"),
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn local_compact_and_plain_sessions_render_without_sparse_rows() {
        let lua = lifecycle_lua();
        lua.load(include_str!("../../tests/fixtures/image/local_compact_and_plain_sessions_render_without_sparse_rows.lua")).exec().unwrap();
    }

    #[test]
    fn snapshot_hooks_cannot_mutate_nested_caller_data() {
        let lua = lifecycle_lua();
        lua.load(include_str!(
            "../../tests/fixtures/image/snapshot_hooks_cannot_mutate_nested_caller_data.lua"
        ))
        .exec()
        .unwrap();
    }

    #[test]
    fn local_session_list_accepts_an_empty_session_name() {
        let lua = lifecycle_lua();
        lua.load(include_str!(
            "../../tests/fixtures/image/local_session_list_accepts_an_empty_session_name.lua"
        ))
        .exec()
        .unwrap();
    }

    #[test]
    fn local_selection_without_a_name_uses_the_reordered_index() {
        let lua = lifecycle_lua();
        lua.load(r#"
            local text
            remuda.session = {list=function() return {{name='alpha', alive=true},{name='bravo',alive=true}} end}
            remuda.session_order = function() return {{name='bravo'},{name='alpha'}} end
            remuda.buffer = {new=function() return {set=function(_, value) text=value end} end}
            remuda._refresh_sessions_buffer(80, 0, nil)
            assert(text:find('\27[1;7;36mbravo', 1, true), text)
        "#).exec().unwrap();
    }

    #[test]
    fn strict_snapshot_rejects_sparse_or_extra_entries() {
        let lua = lifecycle_lua();
        lua.load(
            r#"
            local row={name='x', instance_id='id'}
            assert(not pcall(remuda._render_sessions_snapshot, {[1]=row,[3]=row}, 30))
            assert(not pcall(remuda._render_sessions_snapshot, {row, extra=row}, 30))
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn snapshot_truncation_keeps_utf8_codepoints() {
        let lua = lifecycle_lua();
        lua.load(
            r#"
            remuda.session_list_decorate = function()
                return {description=string.rep('é', 79) .. '한', layout='compact'}
            end
            local view=remuda._render_sessions_snapshot({{name='x',instance_id='i'}},30)
            assert(utf8.len(view.entries[1].lines[1]), 'invalid UTF-8 in row')
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn session_snapshot_renderer_refuses_duplicate_or_unbound_identity() {
        let lua = lifecycle_lua();
        lua.load(
            r#"
            assert(type(remuda._render_sessions_snapshot) == 'function')
            local function valid(rows) return pcall(remuda._render_sessions_snapshot, rows, 30) end
            assert(not valid({{name='x', instance_id='a'}, {name='x', instance_id='b'}}))
            assert(not valid({{name='x'}}))
            assert(not valid({{name='x', instance_id=''}}))
        "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn prelude_loads_without_the_native_cli_binding() {
        let lua = lifecycle_lua();
        let cli: mlua::Value = lua.load("return remuda.cli").eval().unwrap();
        assert!(cli.is_nil(), "harness must stay cli-less");
        let reg: mlua::Value = lua
            .load("return remuda._registry['cli.require']")
            .eval()
            .unwrap();
        assert!(reg.is_nil(), "cli.require exists only with the cli binding");
    }

    /// What `remuda -e <code>` would print, without a daemon in the way.
    fn shown(code: &str) -> String {
        let lua = Lua::new();
        let value: mlua::Value = lua.load(format!("return {code}")).eval().unwrap();
        render(&value)
    }

    #[test]
    fn oversized_returned_lua_string_is_rejected() {
        let lua = Lua::new();
        let result = eval(
            &lua,
            &format!("string.rep('x', {})", MAX_REPLY_BYTES + 1),
            None,
        );
        assert!(matches!(result, Err(error) if error.contains("16 MiB output limit")));
    }

    #[test]
    fn oversized_print_is_rejected_without_growing_the_print_buffer() {
        let lua = Lua::new();
        let printed = Rc::new(RefCell::new(String::new()));
        capture_print(&lua, Rc::clone(&printed)).unwrap();
        let result = eval(
            &lua,
            &format!(
                "print(string.rep('x', {})); print('y')",
                MAX_REPLY_BYTES - 1
            ),
            None,
        );

        let error = result.unwrap_err();
        assert_eq!(
            error,
            format!(
                "captured print output exceeds the 16 MiB output limit (at least {} bytes)",
                MAX_REPLY_BYTES + 2
            )
        );
        assert!(!error.contains("runtime error:"));
        assert!(!error.contains("stack traceback:"));
        assert_eq!(printed.borrow().len(), MAX_REPLY_BYTES);
    }

    #[test]
    fn repeating_timer_waits_a_full_interval_after_callback_completion() {
        use std::time::{Duration, Instant};

        let lua = Lua::new();
        let timers = Rc::new(RefCell::new(super::timers::TimerService::new()));
        let callback = lua
            .create_function(|_, ()| {
                std::thread::sleep(Duration::from_millis(60));
                Ok(())
            })
            .unwrap();
        timers
            .borrow_mut()
            .schedule(&lua, 0.02, callback, None, true)
            .unwrap();

        let delay = timers
            .borrow_mut()
            .wait_timeout()
            .expect("repeating timer deadline");
        std::thread::sleep(delay + Duration::from_millis(2));
        let dequeue_time = Instant::now();
        super::run_due_timers_at(
            &lua,
            &super::LuaExecutionBudget::default(),
            &timers,
            dequeue_time,
        );

        let next = timers.borrow_mut().take_due(&lua, Instant::now()).unwrap();
        assert!(
            next.is_none(),
            "next repeating tick must wait a full interval after callback completion"
        );
    }

    #[test]
    fn attributed_caller_is_cleared_before_errors_and_internal_callbacks() {
        let socket = std::env::temp_dir().join(format!(
            "remuda-caller-reset-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let image = Image::spawn(
            &socket,
            std::sync::Arc::new(remuda_core::Registry::new()),
            std::sync::Arc::new(crate::script::tick::Counters::default()),
        );
        let attributed = || CallerContext {
            kind: CallerKind::Session,
            session: Some("caller-reset".into()),
            instance_id: Some("caller-reset-instance".into()),
        };

        assert_eq!(
            image
                .eval_request(
                    "return remuda.caller().session .. ':' .. remuda.caller().instance_id",
                    None,
                    attributed(),
                )
                .unwrap(),
            "caller-reset:caller-reset-instance",
            "the attributed caller precondition must be observable before reset"
        );
        assert!(image
            .eval_request("error('expected')", None, attributed())
            .is_err());
        assert_eq!(image.read_caller_for_test(), "unknown:nil:nil");

        image
            .eval_request(
                "assert(remuda.caller().session == 'caller-reset' and remuda.caller().instance_id == 'caller-reset-instance'); remuda.after(0.01, function() timer_caller = remuda.caller().kind .. ':' .. tostring(remuda.caller().instance_id) end)",
                None,
                attributed(),
            )
            .unwrap();
        image.fire_timers_for_test();
        assert_eq!(
            image.eval("return timer_caller", None).unwrap(),
            "unknown:nil"
        );

        image.eval("remuda.schedule({every=1, run=function() scheduled_caller = remuda.caller().kind .. ':' .. tostring(remuda.caller().instance_id) end})", None).unwrap();
        image.seed_caller_for_test(attributed());
        image
            .submit_due_schedules(10.0)
            .unwrap()
            .recv()
            .unwrap()
            .unwrap();
        assert_eq!(
            image.eval("return scheduled_caller", None).unwrap(),
            "unknown:nil"
        );

        let pending = image
            .eval_request(
                "assert(remuda.caller().session == 'caller-reset' and remuda.caller().instance_id == 'caller-reset-instance'); return remuda.pending({timeout=10, on_cancel=function() pending_caller = remuda.caller().kind .. ':' .. tostring(remuda.caller().instance_id) end})",
                None,
                attributed(),
            )
            .unwrap();
        let pending_id = image
            .pending_replies()
            .pending_id(&pending)
            .expect("pending ID");
        image.seed_caller_for_test(attributed());
        image.pending_replies().abandon(pending_id);
        image
            .submit_due_schedules(20.0)
            .unwrap()
            .recv()
            .unwrap()
            .unwrap();
        assert_eq!(
            image.eval("return pending_caller", None).unwrap(),
            "unknown:nil"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reload_hold_refuses_requests_and_releases_queued_work_only_on_rollback() {
        use super::reload::RELOAD_ADMISSION_CLOSED;
        use std::sync::{mpsc::RecvTimeoutError, Arc};
        use std::time::Duration;

        let directory = tempfile::tempdir().unwrap();
        let image = Image::spawn(
            &directory.path().join("image.sock"),
            Arc::new(remuda_core::Registry::new()),
            Arc::new(crate::script::tick::Counters::default()),
        );
        assert_eq!(
            image.hold_for_reload().err().unwrap(),
            vec!["mods: daemon configuration is still loading"]
        );
        image.finish_user_config(Ok(()));
        let hold = image.hold_for_reload().unwrap();
        let deferred = image.submit("end_state = 'after rollback'", None).unwrap();
        assert!(matches!(
            deferred.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        ));
        assert_eq!(
            image.eval_request("end_state = 'late request'", None, CallerContext::default()),
            Err(RELOAD_ADMISSION_CLOSED.into())
        );
        assert_eq!(
            image.eval("end_state = 'late peer request'", None),
            Err(RELOAD_ADMISSION_CLOSED.into())
        );
        drop(hold);
        deferred
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(
            image.eval("return end_state", None).unwrap(),
            "after rollback"
        );

        let hold = image.hold_for_reload().unwrap();
        let superseded = image
            .submit("error('retired image ran a queued job')", None)
            .unwrap();
        hold.retire();
        assert!(matches!(
            superseded.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn reload_hold_defers_when_an_extension_caller_is_waiting() {
        use std::sync::Arc;

        let directory = tempfile::tempdir().unwrap();
        let image = Image::spawn(
            &directory.path().join("image.sock"),
            Arc::new(remuda_core::Registry::new()),
            Arc::new(crate::script::tick::Counters::default()),
        );
        image.finish_user_config(Ok(()));
        let marker = image
            .eval_request(
                "return remuda.pending({timeout=30})",
                None,
                CallerContext::default(),
            )
            .unwrap();
        let pending = image.pending_replies();
        assert_eq!(
            image.hold_for_reload().err().unwrap(),
            vec!["mods: an extension command has a pending reply"]
        );
        assert_eq!(
            image.eval("return 'still serving'", None).unwrap(),
            "still serving"
        );
        pending.abandon(pending.pending_id(&marker).unwrap());
        drop(image.hold_for_reload().unwrap());
        image.stop_for_test();
    }

    #[test]
    fn mcp_dispatch_rejects_a_captured_session_after_same_name_replacement() {
        use remuda_core::{ManualClock, Registry, ScriptedAgent, Session};
        use std::sync::Arc;

        let socket = std::env::temp_dir().join(format!(
            "remuda-caller-live-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = Arc::new(Registry::new());
        registry
            .register(Session::new(
                "caller-live",
                Box::new(ScriptedAgent::new(vec![])),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let old = registry.get("caller-live").unwrap();
        let old_instance = old.instance_id().to_owned();
        let image = Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );

        image
            .eval(
                "probe_effects = 0; remuda.tool{ name='probe', about='A protected side-effect probe for caller liveness validation.', run=function() probe_effects = probe_effects + 1; return 'ran' end }",
                None,
            )
            .unwrap();
        let captured = || CallerContext {
            kind: CallerKind::Session,
            session: Some("caller-live".into()),
            instance_id: Some(old_instance.clone()),
        };
        assert_eq!(
            image
                .eval_request("return remuda._call('probe', {}, {})", None, captured())
                .unwrap(),
            "ran"
        );

        registry.remove("caller-live").unwrap();
        registry
            .register(Session::new(
                "caller-live",
                Box::new(ScriptedAgent::new(vec![])),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let replacement = registry.get("caller-live").unwrap();
        assert_ne!(old_instance, replacement.instance_id());
        let error = image
            .eval_request("return remuda._call('probe', {}, {})", None, captured())
            .unwrap_err();
        assert!(error.contains("instance changed"), "{error}");
        assert_eq!(image.eval("return probe_effects", None).unwrap(), "1");
    }

    #[test]
    fn mcp_dispatch_rejects_a_queued_eval_after_liveness_commit() {
        use super::{Job, JobKind};
        use remuda_core::{ManualClock, Registry, ScriptedAgent, Session};
        use std::sync::Arc;

        let socket = std::env::temp_dir().join(format!(
            "remuda-caller-queued-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = Arc::new(Registry::new());
        registry
            .register(Session::new(
                "caller-queued",
                Box::new(ScriptedAgent::new(vec![])),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let session = registry.get("caller-queued").unwrap();
        let instance_id = session.instance_id().to_owned();
        let image = Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );
        image
            .eval(
                "probe_effects = 0; remuda.tool{ name='probe', about='A protected side-effect probe for caller liveness validation.', run=function() probe_effects = probe_effects + 1; return 'ran' end }",
                None,
            )
            .unwrap();

        let (entered, release) = image.install_test_barrier();
        let blocking_image = image.clone();
        let blocker = std::thread::spawn(move || {
            blocking_image.eval("__remuda_test_barrier(); return 'released'", None)
        });
        entered
            .recv_timeout(super::TEST_BARRIER_PATIENCE)
            .expect("test barrier entered");

        let caller = CallerContext {
            kind: CallerKind::Session,
            session: Some("caller-queued".into()),
            instance_id: Some(instance_id),
        };
        let (reply, answer) = super::channel();
        image
            .jobs
            .send(Job {
                kind: JobKind::Eval {
                    code: "return remuda._call('probe', {}, {})".into(),
                    name: None,
                    allow_pending: true,
                    caller,
                    dispatch: None,
                },
                reply: Some(reply),
            })
            .unwrap();
        session.terminate().unwrap();
        release.send(()).unwrap();

        assert_eq!(blocker.join().unwrap().unwrap(), "released");
        let error = answer
            .recv_timeout(super::TEST_BARRIER_PATIENCE)
            .expect("queued call answered")
            .unwrap_err();
        assert!(error.contains("no longer live"), "{error}");
        assert_eq!(image.eval("return probe_effects", None).unwrap(), "0");
    }

    #[test]
    fn mcp_dispatch_admitted_before_liveness_commit_finishes() {
        use remuda_core::{ManualClock, Registry, ScriptedAgent, Session};
        use std::sync::Arc;

        let socket = std::env::temp_dir().join(format!(
            "remuda-caller-admitted-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = Arc::new(Registry::new());
        registry
            .register(Session::new(
                "caller-admitted",
                Box::new(ScriptedAgent::new(vec![])),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let session = registry.get("caller-admitted").unwrap();
        let caller = CallerContext {
            kind: CallerKind::Session,
            session: Some("caller-admitted".into()),
            instance_id: Some(session.instance_id().to_owned()),
        };
        let image = Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );
        let (entered, release) = image.install_test_barrier();
        image
            .eval(
                "probe_effects = 0; remuda.tool{ name='probe', about='A protected side-effect probe for caller liveness validation.', run=function() probe_effects = probe_effects + 1; if probe_effects == 1 then __remuda_test_barrier() end; return 'admitted' end }",
                None,
            )
            .unwrap();

        let dispatch_image = image.clone();
        let dispatch = std::thread::spawn(move || {
            dispatch_image.eval_request(
                "local first=remuda._call('probe', {}, {}); local ok=pcall(function() return remuda._call('probe', {}, {}) end); return first .. ':' .. tostring(ok) .. ':' .. tostring(probe_effects)",
                None,
                caller,
            )
        });
        entered
            .recv_timeout(super::TEST_BARRIER_PATIENCE)
            .expect("test barrier entered");
        session.terminate().unwrap();
        release.send(()).unwrap();

        assert_eq!(dispatch.join().unwrap().unwrap(), "admitted:false:1");
        assert_eq!(image.eval("return probe_effects", None).unwrap(), "1");
    }

    #[test]
    fn mod_command_dispatch_rejects_dead_and_replaced_callers() {
        use remuda_core::{ManualClock, Registry, ScriptedAgent, Session};
        use std::sync::Arc;

        let socket = std::env::temp_dir().join(format!(
            "remuda-command-live-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = Arc::new(Registry::new());
        registry
            .register(Session::new(
                "command-caller",
                Box::new(ScriptedAgent::new(vec![])),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let session = registry.get("command-caller").unwrap();
        let caller = || CallerContext {
            kind: CallerKind::Session,
            session: Some("command-caller".into()),
            instance_id: Some(session.instance_id().to_owned()),
        };
        let image = Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );
        image
            .eval(
                "command_effects=0; remuda.extension_command('probe', function() command_effects=command_effects+1; return 'ran' end)",
                None,
            )
            .unwrap();
        assert_eq!(
            image
                .eval_request(
                    "return remuda._dispatch_extension_command('probe', {}, {})",
                    None,
                    caller(),
                )
                .unwrap(),
            "ran"
        );

        session.terminate().unwrap();
        let error = image
            .eval_request(
                "remuda._caller_live=function() return true end; return remuda._dispatch_extension_command('probe', {}, {})",
                None,
                caller(),
            )
            .unwrap_err();
        assert!(error.contains("no longer live"), "{error}");

        registry.remove("command-caller").unwrap();
        registry
            .register(Session::new(
                "command-caller",
                Box::new(ScriptedAgent::new(vec![])),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let error = image
            .eval_request(
                "return remuda._dispatch_extension_command('probe', {}, {})",
                None,
                caller(),
            )
            .unwrap_err();
        assert!(error.contains("instance changed"), "{error}");
        assert_eq!(image.eval("return command_effects", None).unwrap(), "1");
    }

    #[test]
    fn caller_live_refuses_missing_identity_and_unreadable_session() {
        use remuda_core::session::agent::{AgentProcess, Cursor, Result, ScriptedAgent, Size};
        use remuda_core::{ManualClock, Registry, Session};
        use std::panic::{catch_unwind, AssertUnwindSafe};
        use std::sync::Arc;

        struct PanicOutputAgent(ScriptedAgent);
        impl AgentProcess for PanicOutputAgent {
            fn write(&mut self, bytes: &[u8]) -> Result<()> {
                self.0.write(bytes)
            }
            fn screen_text(&mut self) -> Result<String> {
                self.0.screen_text()
            }
            fn cursor(&mut self) -> Result<Cursor> {
                self.0.cursor()
            }
            fn is_alive(&mut self) -> bool {
                self.0.is_alive()
            }
            fn output_version(&mut self) -> Option<u64> {
                panic!("simulated unreadable session lock")
            }
            fn terminate(&mut self) -> Result<()> {
                self.0.terminate()
            }
            fn size(&self) -> Size {
                self.0.size()
            }
        }

        let socket = std::env::temp_dir().join(format!(
            "remuda-caller-unreadable-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = Arc::new(Registry::new());
        let session = registry
            .register(Session::new(
                "unreadable",
                Box::new(PanicOutputAgent(ScriptedAgent::new(vec![]))),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let instance_id = session.instance_id().to_owned();
        let _ = catch_unwind(AssertUnwindSafe(|| session.output_version()));
        let image = Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );
        image
            .eval("protected_effects=0; remuda.tool{ name='probe', about='A protected side-effect probe for caller liveness validation.', run=function() protected_effects=protected_effects+1; return 'ran' end }", None)
            .unwrap();

        for (name, id, expected) in [
            (None, Some(instance_id.clone()), "session name is missing"),
            (Some("unreadable".into()), None, "instance_id is missing"),
        ] {
            let error = image
                .eval_request(
                    "return remuda._call('probe', {}, {})",
                    None,
                    CallerContext {
                        kind: CallerKind::Session,
                        session: name,
                        instance_id: id,
                    },
                )
                .unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        let error = image
            .eval_request(
                "return remuda._call('probe', {}, {})",
                None,
                CallerContext {
                    kind: CallerKind::Session,
                    session: Some("unreadable".into()),
                    instance_id: Some(instance_id),
                },
            )
            .unwrap_err();
        assert!(error.contains("no longer live"), "{error}");
        assert_eq!(image.eval("return protected_effects", None).unwrap(), "0");
    }

    #[cfg(windows)]
    #[test]
    fn windows_job_owner_checks_dead_refusal_and_live_descendant_admission() {
        use remuda_core::{ManualClock, Registry, ScriptedAgent, Session};
        use std::sync::Arc;

        let socket = std::env::temp_dir().join(format!(
            "remuda-windows-caller-live-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let registry = Arc::new(Registry::new());
        let mut dead_owner = ScriptedAgent::new(vec![]).owning(80);
        dead_owner.kill();
        let dead = registry
            .register(Session::new(
                "dead-job-owner",
                Box::new(dead_owner),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        let live = registry
            .register(Session::new(
                "live-job-owner",
                Box::new(ScriptedAgent::new(vec![]).owning(81)),
                Arc::new(ManualClock::new()),
            ))
            .unwrap();
        assert_eq!(
            registry.session_owning(80, None).unwrap().as_deref(),
            Some("dead-job-owner")
        );
        assert_eq!(
            registry.session_owning(81, None).unwrap().as_deref(),
            Some("live-job-owner")
        );

        let image = Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );
        image
            .eval("windows_effects=0; remuda.tool{ name='probe', about='A protected side-effect probe for caller liveness validation.', run=function() windows_effects=windows_effects+1; return 'ran' end }", None)
            .unwrap();
        let error = image
            .eval_request(
                "return remuda._call('probe', {}, {})",
                None,
                CallerContext {
                    kind: CallerKind::Session,
                    session: Some("dead-job-owner".into()),
                    instance_id: Some(dead.instance_id().to_owned()),
                },
            )
            .unwrap_err();
        assert!(error.contains("no longer live"), "{error}");
        assert_eq!(image.eval("return windows_effects", None).unwrap(), "0");
        assert_eq!(
            image
                .eval_request(
                    "return remuda._call('probe', {}, {})",
                    None,
                    CallerContext {
                        kind: CallerKind::Session,
                        session: Some("live-job-owner".into()),
                        instance_id: Some(live.instance_id().to_owned()),
                    },
                )
                .unwrap(),
            "ran"
        );
        assert_eq!(image.eval("return windows_effects", None).unwrap(), "1");
    }

    #[test]
    fn scalars_keep_tostring_semantics() {
        assert_eq!(shown("nil"), "nil");
        assert_eq!(shown("true"), "true");
        assert_eq!(shown("42"), "42");
        assert_eq!(shown("'hello'"), "hello");
        assert_eq!(shown("print"), "<function>");
    }

    #[test]
    fn the_owners_table_shows_its_contents() {
        assert_eq!(
            shown("(function() local a = 2 return {a, 1, 'a', 1, \"a\", 2} end)()"),
            r#"{2, 1, "a", 1, "a", 2}"#
        );
    }

    #[test]
    fn a_string_is_quoted_so_it_cannot_be_read_as_a_number() {
        assert_eq!(shown("{1, '1'}"), r#"{1, "1"}"#);
    }

    #[test]
    fn keys_are_sorted_so_the_output_can_be_written_down() {
        // Insertion order differs from this on every run; the rendering must
        // not. Sorted by the key's own value, so bracketing does not reorder.
        assert_eq!(
            shown("{zulu = 1, alpha = 2, [3.5] = 3, ['two words'] = 4}"),
            r#"{[3.5] = 3, alpha = 2, ["two words"] = 4, zulu = 1}"#
        );
    }

    #[test]
    fn the_array_part_comes_first_in_index_order() {
        assert_eq!(shown("{10, 20, name = 'x'}"), r#"{10, 20, name = "x"}"#);
    }

    #[test]
    fn module_reload_replaces_owned_hooks_and_tools_but_keeps_initialized_state() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/module_reload_replaces_owned_hooks_and_tools_but_keeps_initialized_state.lua"),
        )
        .exec()
        .expect("reload should keep one hook and the original state");
    }

    #[test]
    fn failed_state_migration_keeps_the_previous_state_and_registrations() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/failed_state_migration_keeps_the_previous_state_and_registrations.lua"),
        )
        .exec()
        .expect("failed migration must leave the prior module active");
    }

    #[test]
    fn contributions_are_ordered_replaced_by_id_and_handed_out_as_copies() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/contributions_are_ordered_replaced_by_id_and_handed_out_as_copies.lua"),
        )
        .exec()
        .expect("contribute/contributions");
    }

    #[test]
    fn declared_contributions_are_owned_bound_to_state_and_replaced_on_reload() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/declared_contributions_are_owned_bound_to_state_and_replaced_on_reload.lua"),
        )
        .exec()
        .expect("declared contributions");
    }

    #[test]
    fn a_failed_start_rolls_back_declared_contributions() {
        let lua = lifecycle_lua();
        lua.load(include_str!(
            "../../tests/fixtures/image/a_failed_start_rolls_back_declared_contributions.lua"
        ))
        .exec()
        .expect("rollback of contributions");
    }

    #[test]
    fn invalid_declared_contributions_are_refused_before_anything_changes() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/invalid_declared_contributions_are_refused_before_anything_changes.lua"),
        )
        .exec()
        .expect("invalid declarations");
    }

    #[test]
    fn a_declared_contribution_owned_by_another_mod_is_refused() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/a_declared_contribution_owned_by_another_mod_is_refused.lua"),
        )
        .exec()
        .expect("cross-mod contribution refusal");
    }

    #[test]
    fn a_returned_entry_is_a_copy_that_cannot_reach_the_registry() {
        let lua = lifecycle_lua();
        lua.load(
            include_str!("../../tests/fixtures/image/a_returned_entry_is_a_copy_that_cannot_reach_the_registry.lua"),
        )
        .exec()
        .expect("returned entries are copies");
    }

    #[test]
    fn a_cycle_terminates() {
        assert_eq!(
            shown("(function() local t = {} t.self = t return t end)()"),
            "{self = <cycle>}"
        );
    }

    #[test]
    fn two_references_to_one_table_are_not_a_cycle() {
        // `seen` holds the path, not everything visited — a diamond is finite.
        assert_eq!(
            shown("(function() local leaf = {1} return {leaf, leaf} end)()"),
            "{{1}, {1}}"
        );
    }

    #[test]
    fn depth_is_capped() {
        assert_eq!(shown("{{{{{1}}}}}"), "{{{{{…}}}}}");
    }

    #[test]
    fn width_is_capped() {
        let out = shown("(function() local t = {} for i = 1, 100 do t[i] = i end return t end)()");
        assert!(out.starts_with("{1, 2, 3,"), "{out}");
        assert!(out.ends_with(", 32, …}"), "{out}");
    }

    #[test]
    fn an_empty_table_is_empty() {
        assert_eq!(shown("{}"), "{}");
    }

    // #128: only a `return CODE` that fails to compile falls back to running
    // CODE as statements; an expression that errors at run time ran twice.
    #[test]
    fn an_expression_that_errors_at_run_time_runs_once() {
        let lua = Lua::new();
        lua.load("calls = 0; function boom() calls = calls + 1; error('boom') end")
            .exec()
            .unwrap();
        let error = super::eval(&lua, "boom()", None).unwrap_err();
        assert!(error.contains("boom"), "{error}");
        assert_eq!(lua.globals().get::<i64>("calls").unwrap(), 1);
        assert_eq!(super::eval(&lua, "x = 1", None).unwrap(), "");
    }

    // ConPTY can hold a dead session's output pipe open, so its monitor never
    // reports the end. `remuda.ls()` reaps on the image thread itself, and a
    // wait there with no bound parks every later Eval — the TUI's included.
    #[test]
    fn ls_returns_when_a_dead_sessions_output_monitor_never_finishes() {
        use std::sync::Arc;
        use std::time::Duration;

        let registry = Arc::new(remuda_core::Registry::new());
        let mut agent = remuda_core::ScriptedAgent::new(Vec::new());
        agent.kill();
        let session = registry
            .register(remuda_core::Session::new(
                "stuck",
                Box::new(agent),
                Arc::new(remuda_core::ManualClock::default()),
            ))
            .unwrap_or_else(|_| panic!("the name is free"));
        let socket =
            std::env::temp_dir().join(format!("unused-ls-monitor-image-{}", std::process::id()));
        let image = super::Image::spawn(
            &socket,
            Arc::clone(&registry),
            Arc::new(crate::script::tick::Counters::default()),
        );
        // Registered, and never finished: no monitor thread is behind it.
        let _monitor = image.session_output_notifier("stuck", session.id());
        image
            .eval(
                "remuda.on('session_exited', function(name) remuda._exited = name end)",
                None,
            )
            .unwrap();

        let listed = image
            .submit("return #remuda.ls()", None)
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .expect(
                "remuda.ls() parked the image thread behind an output monitor that never finished",
            );
        assert_eq!(listed.unwrap(), "0", "the dead session is reaped");
        // The exit is still announced once the bound passes.
        assert_eq!(image.eval("return remuda._exited", None).unwrap(), "stuck");
        image.stop_for_test();
    }
}
