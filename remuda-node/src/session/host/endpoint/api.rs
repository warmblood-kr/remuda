//! Experimental standalone-host RPC v1, separate from daemon/cluster APIs.
use crate::session::host::endpoint::wire::InputAct;
use crate::session::host::operations::result::Completion;
use crate::session::host::terminal::human::{Cut, GrantState, Raw, Retire};
pub(crate) use remuda_core::host_contract::*;
use serde::{Deserialize, Serialize};
pub(crate) const PAGE_BYTES: usize = 12 * 1024;
pub(crate) const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
/// Ledger reserves before effects; clients/watermarks never recycle or reset
/// within an immutable host incarnation. Forgotten can never become New.
pub(crate) const RETAINED_LEDGER: &str = "retained-input-ledger-v1";
pub(crate) const TYPED_VIEW: &str = "typed-terminal-view-v1";
pub(crate) const SCOPED_BIRTH: &str = "scoped-host-publisher-v1";
/// Human role is refused unless the client required this capability first.
pub(crate) const HUMAN_INPUT: &str = "human-input-v1";
/// Inspect carries Session activity; absent on older hosts, never read as zero.
pub(crate) const ACTIVITY: &str = "activity-v1";
pub(crate) const INLINE_ADMISSION: &str = "inline-admission-v1";
/// `ViewportDeep` is understood: a viewport reaching the host's full history
/// ([`crate::session::host::terminal::prepare::HISTORY_ROWS`]). A plain `Viewport` keeps answering
/// within [`crate::session::host::terminal::prepare::LEGACY_HISTORY_ROWS`], which older daemons check.
pub(crate) const DEEP_HISTORY: &str = "deep-history-v1";
/// `ViewportCompact` is understood: a deep viewport whose cells travel as
/// style runs ([`crate::session::host::terminal::viewport::Viewport::encode_compact`]), a few KB
/// instead of ~130 bytes per cell.
pub(crate) const COMPACT_VIEW: &str = "compact-view-v1";
pub(crate) const VIEW_LINKS: &str = "view-links-v1";
/// AcquireWriter is understood; the host refuses any writer older than one seen.
pub(crate) const WRITER_FENCE: &str = "writer-fence-v1";
pub(crate) const SCREEN_REFRESH: &str = "screen-refresh-v1";
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub(crate) enum Request {
    Inspect,
    Acquire,
    /// Only sent to a host advertising WRITER_FENCE; older hosts reject it.
    AcquireWriter {
        writer: Writer,
    },
    Release,
    Input {
        client: [u8; 16],
        sequence: u64,
        act: InputAct,
    },
    PrepareInline {
        input: InlineInput,
    },
    CommitInline {
        expires_ms: u64,
    },
    RecoverInline {
        attempt: [u8; 16],
    },
    Recover {
        client: [u8; 16],
        sequence: u64,
        act: InputAct,
    },
    Resize {
        rows: u16,
        cols: u16,
    },
    Refresh,
    Close,
    Snapshot,
    Viewport {
        scrollback: u16,
    },
    /// Only sent to a host advertising DEEP_HISTORY; older hosts reject it.
    ViewportDeep {
        scrollback: u16,
    },
    /// Only sent to a host advertising COMPACT_VIEW; older hosts reject it.
    ViewportCompact {
        scrollback: u16,
    },
    ViewportLinks {
        scrollback: u16,
    },
    AcknowledgeViewport {
        snapshot: u64,
        generation: u64,
    },
    WatchAfter {
        generation: u64,
        timeout_ms: u16,
    },
    Page {
        snapshot: u64,
        index: usize,
    },
    Acknowledge {
        snapshot: u64,
        generation: u64,
    },
    Stop,
    /// Checked human grant; only the secret's digest is retained.
    HumanGrant {
        request: [u8; 16],
        expected: u64,
        recovery_secret: [u8; 32],
    },
    RevokeHuman {
        grant: u64,
    },
    HumanInput {
        grant: u64,
        sequence: u64,
        bytes: Vec<u8>,
    },
    RecoverRaw {
        grant: u64,
        sequence: u64,
        bytes: Vec<u8>,
    },
    RawCut {
        last: u64,
    },
    AcknowledgeRaw {
        cut: Cut,
    },
    DiscardRaw {
        cut: Cut,
    },
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum OutcomeState {
    New,
    Pending,
    Complete,
    Forgotten,
    Conflict,
    OutOfOrder,
    ClientLimit,
    Busy,
}
impl From<crate::session::host::operations::ledger::Lookup> for OutcomeState {
    fn from(value: crate::session::host::operations::ledger::Lookup) -> Self {
        use crate::session::host::operations::ledger::Lookup;
        match value {
            Lookup::New => Self::New,
            Lookup::Pending => Self::Pending,
            Lookup::Complete(_) => Self::Complete,
            Lookup::Forgotten => Self::Forgotten,
            Lookup::Conflict => Self::Conflict,
            Lookup::OutOfOrder => Self::OutOfOrder,
            Lookup::ClientLimit => Self::ClientLimit,
            Lookup::Busy => Self::Busy,
        }
    }
}
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ViewState {
    Unchanged,
    ResyncRequired,
    Ended,
    Degraded,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result")]
pub(crate) enum Response {
    Opened {
        identity: Identity,
        minor: u16,
        capabilities: Vec<String>,
        max_payload: usize,
    },
    Info {
        /// Boxed so one large observation does not inflate every reply.
        info: Box<Info>,
    },
    Granted {
        epoch: u64,
    },
    Admitted,
    InlineRefused,
    Outcome {
        state: OutcomeState,
        completion: Option<Completion>,
    },
    Snapshot {
        snapshot: u64,
        generation: u64,
        bytes: usize,
        pages: usize,
        rows: u16,
        cols: u16,
    },
    Viewport {
        identity: Identity,
        snapshot: u64,
        generation: u64,
        bytes: usize,
        pages: usize,
        rows: u16,
        cols: u16,
    },
    ViewState {
        generation: u64,
        resync_required: bool,
        state: ViewState,
        output_end: OutputEnd,
        unsupported_osc: u64,
        query_overflow: u64,
    },
    Page {
        snapshot: u64,
        index: usize,
        base64: String,
    },
    HumanGranted {
        grant: u64,
        state: GrantState,
    },
    Revoked {
        revoked: bool,
    },
    RawOutcome {
        state: Raw,
    },
    RawCut {
        cut: Cut,
    },
    Retired {
        state: Retire,
    },
    Ok,
    Error {
        code: String,
    },
}
