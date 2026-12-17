//! Metadata-only tracing and admission for MCP Eval on the shared Lua queue.
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PREFIX: &str = "=remuda MCP ";
const QUEUED: u8 = 0;
const DISPATCHED: u8 = 1;
const CANCELLED: u8 = 2;
pub(crate) const DISPATCH_BUDGET: Duration = Duration::from_secs(8);
pub(crate) const NOT_DISPATCHED: &str = "MCP request not dispatched";
pub(crate) const OUTCOME_UNKNOWN: &str = "MCP request dispatched, outcome unknown";

#[derive(Clone, Copy)]
pub(crate) struct Trace {
    bridge: u32,
    sequence: u64,
}

impl Trace {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            bridge: std::process::id(),
            sequence: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    pub fn chunk(self) -> String {
        format!("{PREFIX}{}-{}", self.bridge, self.sequence)
    }

    pub fn from_chunk(name: Option<&str>) -> Option<Self> {
        let (bridge, sequence) = name?.strip_prefix(PREFIX)?.split_once('-')?;
        Some(Self {
            bridge: bridge.parse().ok()?,
            sequence: sequence.parse().ok()?,
        })
    }

    pub fn event(self, phase: &str) {
        if std::env::var_os("REMUDA_MCP_TRACE").is_none() {
            return;
        }
        let clock = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        eprintln!(
            "remuda mcp: request={}-{} process={} at_ms={} phase={phase}",
            self.bridge,
            self.sequence,
            std::process::id(),
            clock.as_millis()
        );
    }
}

pub(crate) struct Dispatch {
    pub trace: Trace,
    deadline: Instant,
    state: AtomicU8,
}

impl Dispatch {
    pub fn new(trace: Trace, deadline: Instant) -> Self {
        Self {
            trace,
            deadline,
            state: AtomicU8::new(QUEUED),
        }
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn begin(&self) -> bool {
        if self.remaining().is_zero() {
            return false; // The waiting caller settles its admission deadline.
        }
        let accepted = self
            .state
            .compare_exchange(QUEUED, DISPATCHED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if accepted {
            self.trace.event("lua_dispatch");
        }
        accepted
    }

    /// Cancellation only wins before dispatch. The running Lua job cannot be
    /// interrupted safely when inside a native or C library function.
    pub fn timeout(&self) -> &'static str {
        let state =
            self.state
                .compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
        if matches!(state, Err(DISPATCHED)) {
            self.trace.event("lua_outcome_unknown");
            OUTCOME_UNKNOWN
        } else {
            self.trace.event("lua_not_dispatched");
            NOT_DISPATCHED
        }
    }
}
