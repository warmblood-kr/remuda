//! Every session on this node, addressable by name.
//!
//! # This is the local half of a cluster directory
//!
//! 정수님, 2026-09-10: a node started as a host prints an address and a join
//! token; other nodes join with it and a circle forms; **any** node — including
//! one that hosts nothing and is a pure remote terminal, possibly a browser —
//! can then attach a session living on any other node, and detach again.
//!
//! That does not change this type. A session's pty exists on exactly one
//! machine, which is a fact rather than something nodes must agree on, so the
//! cluster needs a *directory* ("session X is on node B") and not a consensus
//! protocol: no Raft, no etcd. A stale directory entry costs a failed connect
//! and a re-ask; it can never make two nodes run the same session. The remote
//! directory is this registry with a node address beside each name, so getting
//! this one right is the whole first step.
//!
//! What is deliberately absent: any notion of a node, an address, or a
//! transport. Adding those here would put a socket in the policy layer, which
//! `core/clippy.toml` denies outright.

use crate::session::agent::{
    AgentError, Cursor, ExitInfo, ProgramStatus, Result, ScreenSnapshot, Size, StyledCell,
};
use crate::session::input::{
    ExpectedInstanceInputError, InputBatch, InputDeduplicator, InputError, InputOutcome,
    InputRateLimiter, Step, MAX_INPUT_BYTES,
};
use crate::session::operations::{HostBuild, Lifecycle, SessionHandle};
use crate::session::{InputSubmitOutcome, Session};
use core::time::Duration;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Immutable process attribution captured from one registered session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionAttribution {
    pub name: String,
    pub instance_id: String,
}

/// Why a captured caller identity no longer names a live registry entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveInstanceError {
    NotRegistered,
    InstanceChanged,
    NotLive,
}

impl LiveInstanceError {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotRegistered => "session is no longer registered",
            Self::InstanceChanged => "session instance changed",
            Self::NotLive => "session is no longer live",
        }
    }
}

/// One live session process and the identity of the launch that owns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSessionProcess {
    pub attribution: SessionAttribution,
    pub pid: u32,
}

/// One session's state, copied out. Owned data, never a borrow into the
/// registry — the caller may be a viewer on another machine.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Stable identity for this daemon lifetime; unlike `name`, it is never reused.
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Unique to this particular start, even when a later process reuses its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// Increases for each processed PTY output chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_version: Option<u64>,
    pub alive: bool,
    /// Time since the last accepted input; unchanged by agent output.
    pub idle: Duration,
    /// Time since the agent last produced output. `None` from older daemons.
    #[serde(default)]
    pub output_idle: Option<Duration>,
    pub size: Size,
    /// Whether a human holds it right now. A fact about the terminal, not about
    /// the session's job — see the scope line in `docs/steps/012`.
    pub attached: bool,
    /// Time since an attached human last typed; `None` if none has (#136).
    /// Defaulted so a listing from an older daemon still parses.
    #[serde(default)]
    pub human_idle: Option<Duration>,
    /// Whether the child currently requests mouse input from its terminal.
    /// Defaulted for sessions listed by an older daemon.
    #[serde(default)]
    pub mouse_tracking: bool,
    /// A host-backed session (#713) whose host did not answer: still
    /// registered and not known to have exited, but every field above except
    /// its names is unknown. Omitted when false; older listings parse.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub unavailable: bool,
    /// Additive advisory state from OSC 7501. Omitted when the backend has no
    /// report or its instance was replaced; older readers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status: Option<ProgramStatus>,
    /// Bounded, control-free title that arrived with `program_status`.
    /// `serde(skip)` is the boundary: in-process Lua sees it, while peer,
    /// client and JSON listings cannot republish an agent's own words.
    #[serde(skip)]
    pub program_title: Option<String>,
    /// Monotonic age of `program_status` when it was copied out. A list,
    /// cache clone or relist must not reset this; staleness is a display
    /// decision, not a core TTL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status_age_ms: Option<u64>,
    /// Local-only policy: this exact instance refuses authenticated cluster
    /// input. Default false for older listings and new instances.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub remote_input_disabled: bool,
    /// Optional structured team metadata for non-TUI consumers. Additive:
    /// older daemons omit it and older readers ignore it. Display code must
    /// keep using the rendered view; this is never authority or routing data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<SessionTeam>,
}

/// The leader of a session's team, on the same daemon.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct TeamLeader {
    pub name: String,
    pub instance_id: String,
}

/// A cross-node affiliation claim. Catalogs must confirm this exact remote
/// node and team leader before display. This data grants no authority.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RemoteTeamLeader {
    pub node_fingerprint: String,
    #[serde(flatten)]
    pub leader: TeamLeader,
}

impl RemoteTeamLeader {
    pub fn validate(&self) -> core::result::Result<(), &'static str> {
        use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};

        let valid_node = self
            .node_fingerprint
            .strip_prefix("SHA256:")
            .filter(|encoded| encoded.len() == 43)
            .is_some_and(|encoded| STANDARD_NO_PAD.decode_slice(encoded, &mut [0; 33]) == Ok(32));
        if !valid_node {
            return Err("invalid team leader node fingerprint");
        }
        bounded_team_text(&self.leader.name, 256)?;
        bounded_team_text(&self.leader.instance_id, 256)
    }
}

/// Bounded, advisory team metadata. Unknown parts stay `None`.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionTeam {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader: Option<TeamLeader>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_leader: Option<RemoteTeamLeader>,
    #[serde(skip_serializing_if = "is_zero")]
    pub depth: u16,
}

fn is_zero(value: &u16) -> bool {
    *value == 0
}

impl SessionTeam {
    /// Reject malformed or oversized metadata as a whole.
    pub fn validate(&self) -> core::result::Result<(), &'static str> {
        if let Some(kind) = &self.agent_kind {
            bounded_team_text(kind, 32)?;
        }
        if let Some(model) = &self.model {
            bounded_team_text(model, 64)?;
        }
        if let Some(leader) = &self.leader {
            bounded_team_text(&leader.name, 256)?;
            bounded_team_text(&leader.instance_id, 256)?;
        }
        if let Some(leader) = &self.remote_leader {
            leader.validate()?;
        }
        if self.depth > 20 {
            return Err("team depth out of range");
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.agent_kind.is_none()
            && self.model.is_none()
            && self.leader.is_none()
            && self.remote_leader.is_none()
            && self.depth == 0
    }
}

fn bounded_team_text(value: &str, limit: usize) -> core::result::Result<(), &'static str> {
    if value.is_empty()
        || value.len() > limit
        || value.trim() != value
        || value
            .chars()
            .any(|ch| ch.is_control() || (ch.is_whitespace() && ch != ' '))
    {
        return Err("invalid team text");
    }
    Ok(())
}

/// A session name from a program's argv[0]: basename, lowercased, anything
/// outside `[a-z0-9_-]` folded to `-`. `"/usr/bin/zsh"` becomes `"zsh"`.
pub fn slug(command: &str) -> String {
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let folded: String = base
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = folded.trim_matches('-');
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed.to_string()
    }
}

const CLOSED_HOSTED_KEPT: usize = 256;

#[derive(Default)]
pub struct Registry {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Host-backed sessions (#713). One name space with `sessions`; lock
    /// order is always `sessions`, then `hosted`.
    hosted: Mutex<HashMap<String, Arc<SessionHandle>>>,
    /// Host-backed launches (by instance id) a close has started ending, so a
    /// reaper that sees the child die first still reports "closed".
    closing_hosted: Mutex<std::collections::HashSet<String>>,
    /// The latest host-backed launches a close ended, newest last and at most
    /// [`CLOSED_HOSTED_KEPT`], so a Sync that woke as the host stopped can
    /// tell a close from an exit after the handle is gone.
    closed_hosted: Mutex<std::collections::VecDeque<String>>,
    /// Sequenced-input state per host-backed launch, by instance id: the
    /// duplicate memory and rate budget an in-process Session keeps itself.
    /// Daemon memory only, so a daemon restart forgets it.
    hosted_input: Mutex<HashMap<String, Arc<HostedInput>>>,
    /// Local-only remote-input opt-out, keyed by exact session instance so a
    /// reused name never inherits it.
    remote_input_policy: Mutex<HashMap<String, bool>>,
    /// Optional team metadata, keyed by exact session instance. Advisory only;
    /// never consulted for input, routing or authority.
    team_metadata: Mutex<HashMap<String, SessionTeam>>,
}

#[derive(Default)]
struct HostedInput {
    dedup: Mutex<InputDeduplicator>,
    rate: Mutex<InputRateLimiter>,
}

impl Registry {
    pub fn apply_input_batch(
        &self,
        name: &str,
        batch: InputBatch<'_>,
    ) -> Option<core::result::Result<InputOutcome, InputError>> {
        self.get(name)
            .map(|session| session.apply_input_batch(batch))
    }

    pub fn apply_input_line_batch(
        &self,
        name: &str,
        batch: InputBatch<'_>,
    ) -> Option<core::result::Result<InputOutcome, InputError>> {
        self.get(name)
            .map(|session| session.apply_input_line_batch(batch))
    }

    /// The authenticated-cluster form of an input batch. The policy is keyed
    /// by the exact instance; off rejects new admissions, not a past write.
    pub fn apply_remote_input_batch(
        &self,
        name: &str,
        batch: InputBatch<'_>,
        line: bool,
    ) -> Option<core::result::Result<InputOutcome, InputError>> {
        let session = self.get(name)?;
        if session.instance_id() != batch.instance_id {
            return Some(Ok(InputOutcome::WrongInstance));
        }
        Some(if line {
            session.apply_input_line_batch(batch)
        } else {
            session.apply_input_batch(batch)
        })
    }

    /// Change the local remote-input policy for one exact session instance.
    /// `None` means the name/instance is not the current live/available one.
    pub fn set_remote_input_opt_out(
        &self,
        name: &str,
        instance_id: &str,
        opted_out: bool,
    ) -> Option<()> {
        self.set_remote_input_opt_out_result(name, instance_id, opted_out)?
            .ok()
    }

    /// Persist hosted changes without holding the global registry lock during I/O.
    pub fn set_remote_input_opt_out_result(
        &self,
        name: &str,
        instance_id: &str,
        opted_out: bool,
    ) -> Option<crate::session::operations::Result<()>> {
        let _ = opted_out;
        if let Some(session) = self.get(name) {
            return (session.instance_id() == instance_id
                && session.is_running()
                && !session.is_closing())
            .then_some(Ok(()));
        }
        let handle = self.hosted(name)?;
        if handle.identity().instance != instance_id {
            return None;
        }
        match handle.inspect() {
            Ok(observation)
                if observation.lifecycle == Lifecycle::Running && !observation.closing =>
            {
                Some(Ok(()))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        }
    }

    fn mutate_remote_input_policy(&self, instance_id: &str, opted_out: bool) -> Option<()> {
        let mut policy = self
            .remote_input_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if opted_out {
            policy.insert(instance_id.to_string(), true);
        } else {
            policy.remove(instance_id);
        }
        Some(())
    }

    fn forget_remote_input_policy(&self, instance_id: &str) {
        self.remote_input_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(instance_id);
    }

    /// Set advisory team metadata for one exact live instance. `None` means the
    /// name/instance is not current. Stale metadata is never stored.
    pub fn set_session_team(
        &self,
        name: &str,
        instance_id: &str,
        team: Option<SessionTeam>,
    ) -> Option<core::result::Result<(), &'static str>> {
        // Setting metadata is an act on a live incarnation. A registered but
        // exited instance is refused: otherwise a stale launch could publish a
        // leader relation for a process that no longer exists. The registry
        // forgets the entry when the instance is reaped or closed.
        let current = if let Some(session) = self.get(name) {
            session.instance_id() == instance_id && session.is_alive() && !session.is_closing()
        } else {
            let handle = self.hosted(name)?;
            if handle.identity().instance != instance_id {
                return Some(Err("stale session instance"));
            }
            matches!(
                handle.inspect(),
                Ok(observation)
                    if observation.lifecycle == Lifecycle::Running && !observation.closing
            )
        };
        if !current {
            return Some(Err("stale session instance"));
        }
        if let Some(team) = &team {
            if let Err(reason) = team.validate() {
                return Some(Err(reason));
            }
        }
        let mut teams = self
            .team_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match team {
            Some(team) if !team.is_empty() => {
                teams.insert(instance_id.to_owned(), team);
            }
            _ => {
                teams.remove(instance_id);
            }
        }
        Some(Ok(()))
    }

    fn forget_team(&self, instance_id: &str) {
        self.team_metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(instance_id);
    }

    pub fn remote_input_disabled(&self, _instance_id: &str) -> bool {
        false
    }

    /// `apply_input_batch` (or `apply_input_line_batch`) for a host-backed
    /// session (#713): in-process checks here, the write as one host act; a
    /// concurrent batch is told Busy. `None` when no hosted session has `name`.
    pub fn apply_hosted_input_batch(
        &self,
        name: &str,
        batch: InputBatch<'_>,
        line: bool,
        now: Duration,
    ) -> Option<core::result::Result<InputOutcome, InputError>> {
        let handle = self.hosted(name)?;
        Some(self.apply_hosted_batch(&handle, batch, line, now))
    }

    /// Admit remote input only after checking the durable policy for the
    /// exact hosted instance. Policy updates serialize with this admission.
    pub fn apply_hosted_remote_input_batch(
        &self,
        name: &str,
        batch: InputBatch<'_>,
        line: bool,
        now: Duration,
    ) -> Option<core::result::Result<InputOutcome, InputError>> {
        let handle = self.hosted(name)?;
        if handle.identity().instance != batch.instance_id {
            return Some(Ok(InputOutcome::WrongInstance));
        }
        let admission = handle.lock_policy_update();
        {
            let hosted = self.hosted_lock();
            let current = hosted.get(name)?;
            if !Arc::ptr_eq(current, &handle) || current.identity().instance != batch.instance_id {
                return Some(Ok(InputOutcome::WrongInstance));
            }
        }
        // A disable rejects subsequent admissions, not a batch already admitted.
        drop(admission);
        Some(self.apply_hosted_batch(&handle, batch, line, now))
    }

    /// Hosted paste requires an atomic hosted paste operation; never treat it
    /// as raw input while that operation is unavailable.
    pub fn refuse_hosted_remote_paste(
        &self,
        name: &str,
        instance_id: &str,
    ) -> Option<core::result::Result<InputOutcome, InputError>> {
        let handle = self.hosted(name)?;
        if handle.identity().instance != instance_id {
            return Some(Ok(InputOutcome::WrongInstance));
        }
        Some(Err(InputError::RemoteInputDisabled))
    }

    fn apply_hosted_batch(
        &self,
        handle: &SessionHandle,
        batch: InputBatch<'_>,
        line: bool,
        now: Duration,
    ) -> core::result::Result<InputOutcome, InputError> {
        let text = if line {
            let bytes = batch.bytes.strip_suffix(b"\r").unwrap_or(batch.bytes);
            Some(std::str::from_utf8(bytes).map_err(|_| InputError::Unavailable)?)
        } else {
            None
        };
        if batch.seq == 0 {
            return Err(InputError::InvalidSequence);
        }
        if batch.bytes.is_empty() || batch.bytes.len() > MAX_INPUT_BYTES {
            return Err(InputError::InvalidLength);
        }
        if batch.instance_id != handle.identity().instance {
            return Ok(InputOutcome::WrongInstance);
        }
        match handle.inspect() {
            Ok(observation) if observation.lifecycle == Lifecycle::Running => {}
            Ok(_) => return Ok(InputOutcome::Exited),
            Err(_) => return Err(InputError::Unavailable),
        }
        let state = Arc::clone(
            self.hosted_input
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(handle.identity().instance.clone())
                .or_default(),
        );
        let Ok(mut dedup) = state.dedup.try_lock() else {
            return Err(InputError::Busy);
        };
        if dedup.lookup(batch.client_id, batch.seq).is_none() {
            state
                .rate
                .lock()
                .map_err(|_| InputError::Unavailable)?
                .check_rate(now, batch.bytes.len())?;
        }
        Ok(dedup.apply(batch.client_id, batch.seq, || {
            let written = match text {
                Some(text) => {
                    handle
                        .type_text(text, Duration::ZERO)
                        .and_then(|outcome| match outcome {
                            crate::session::InputSubmitOutcome::Late => Err(
                                crate::session::operations::Error::Agent(AgentError::SubmitPending),
                            ),
                            _ => Ok(()),
                        })
                }
                None => handle.send(batch.bytes),
            };
            written.map_err(crate::session::operations::Error::into_agent)
        }))
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Take ownership of a session and hand back a shared handle. Caution: a
    /// name already in use is refused, and the session comes back in `Err`
    /// **unregistered** — replacing would strand a live pty.
    #[allow(
        clippy::result_large_err,
        reason = "the refused session is handed back whole"
    )]
    pub fn register(&self, session: Session) -> core::result::Result<Arc<Session>, Session> {
        self.register_with_remote_input_disabled(session, false)
    }

    /// Insert a session and its launch-time opt-out under one sessions lock, so
    /// no remote admission can observe the new instance before the policy does.
    #[allow(
        clippy::result_large_err,
        reason = "the refused handle is handed back whole, like register_hosted"
    )]
    pub fn register_with_remote_input_disabled(
        &self,
        session: Session,
        remote_input_disabled: bool,
    ) -> core::result::Result<Arc<Session>, Session> {
        let mut sessions = self.lock();
        if sessions.contains_key(session.name()) || self.hosted_lock().contains_key(session.name())
        {
            return Err(session);
        }
        let handle = Arc::new(session);
        sessions.insert(handle.name().to_string(), Arc::clone(&handle));
        if remote_input_disabled {
            // Keep the sessions guard held through the policy write: the
            // documented lock order is sessions -> policy, and releasing here
            // would let a remote admission observe the new instance first.
            self.mutate_remote_input_policy(handle.instance_id(), true);
        }
        Ok(handle)
    }

    /// `base`, or `base-2`, `base-3`… when it is taken. Caution: advisory — the
    /// lock is released before you build the session, so `register` is still
    /// the thing that decides, and it still refuses a collision.
    pub fn unique_name(&self, base: &str) -> String {
        let sessions = self.lock();
        let hosted = self.hosted_lock();
        let mut candidate = base.to_string();
        let mut n = 1u32;
        while sessions.contains_key(&candidate) || hosted.contains_key(&candidate) {
            n += 1;
            candidate = format!("{base}-{n}");
        }
        candidate
    }

    /// Track a checked host-backed handle under its own name. A name already
    /// used by either map is refused and the handle comes back unregistered.
    #[allow(
        clippy::result_large_err,
        reason = "the refused handle is handed back whole"
    )]
    pub fn register_hosted(
        &self,
        handle: SessionHandle,
    ) -> core::result::Result<Arc<SessionHandle>, SessionHandle> {
        self.register_hosted_with_remote_input_disabled(handle, false)
    }

    /// Track a checked host-backed handle and its launch-time remote-input
    /// opt-out under one critical section, so no remote admission can observe
    /// the new instance first. A refused name writes no policy.
    #[allow(
        clippy::result_large_err,
        reason = "the refused handle is handed back whole"
    )]
    pub fn register_hosted_with_remote_input_disabled(
        &self,
        handle: SessionHandle,
        remote_input_disabled: bool,
    ) -> core::result::Result<Arc<SessionHandle>, SessionHandle> {
        let sessions = self.lock();
        let mut hosted = self.hosted_lock();
        let name = handle.identity().name.clone();
        if sessions.contains_key(&name) || hosted.contains_key(&name) {
            return Err(handle);
        }
        let instance = handle.identity().instance.clone();
        let handle = Arc::new(handle);
        hosted.insert(name, Arc::clone(&handle));
        if remote_input_disabled {
            self.mutate_remote_input_policy(&instance, true);
        }
        Ok(handle)
    }

    /// A host-backed session by name. Legacy `get` never returns one.
    pub fn hosted(&self, name: &str) -> Option<Arc<SessionHandle>> {
        self.hosted_lock().get(name).map(Arc::clone)
    }

    /// Stop tracking a host-backed session; its host is not touched.
    pub fn remove_hosted(&self, name: &str) -> Option<Arc<SessionHandle>> {
        let removed = self.hosted_lock().remove(name);
        if let Some(handle) = &removed {
            self.forget_hosted_input(handle);
            self.forget_remote_input_policy(&handle.identity().instance);
            self.forget_team(&handle.identity().instance);
        }
        removed
    }

    /// Stop tracking only the confirmed session instance.
    pub fn remove_hosted_instance(&self, name: &str, instance: &str) -> Option<Arc<SessionHandle>> {
        let removed = {
            let mut hosted = self.hosted_lock();
            if !hosted
                .get(name)
                .is_some_and(|handle| handle.identity().instance == instance)
            {
                return None;
            }
            hosted.remove(name)
        };
        if let Some(handle) = &removed {
            self.forget_hosted_input(handle);
            self.forget_remote_input_policy(instance);
            self.forget_team(instance);
        }
        removed
    }

    fn forget_hosted_input(&self, handle: &SessionHandle) {
        self.hosted_input
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle.identity().instance);
    }

    /// A handle to a live session. Many callers may hold one at once: that is
    /// what lets a viewer attach while the core keeps driving.
    pub fn get(&self, name: &str) -> Option<Arc<Session>> {
        self.lock().get(name).map(Arc::clone)
    }

    /// Validate one caller launch atomically with removal and replacement.
    pub fn validate_live_instance(
        &self,
        name: &str,
        instance_id: &str,
    ) -> std::result::Result<(), LiveInstanceError> {
        if let Some(session) = self.lock().get(name) {
            if session.instance_id() != instance_id {
                return Err(LiveInstanceError::InstanceChanged);
            }
            if !session.is_alive() {
                return Err(LiveInstanceError::NotLive);
            }
            return Ok(());
        }
        let handle = self.hosted(name).ok_or(LiveInstanceError::NotRegistered)?;
        if handle.identity().instance != instance_id {
            return Err(LiveInstanceError::InstanceChanged);
        }
        match handle.inspect() {
            Ok(observation) if observation.lifecycle == Lifecycle::Running => Ok(()),
            _ => Err(LiveInstanceError::NotLive),
        }
    }

    /// The canonical launch directory of this exact, live session instance.
    /// This stays on the source node and is never part of session discovery.
    pub fn launch_workdir(&self, name: &str, instance_id: &str) -> Option<std::path::PathBuf> {
        if let Some(session) = self.lock().get(name) {
            if session.instance_id() != instance_id || !session.is_alive() {
                return None;
            }
            return session.launch_workdir().map(std::path::Path::to_path_buf);
        }
        let handle = self.hosted(name)?;
        if handle.identity().instance != instance_id {
            return None;
        }
        let workdir = handle.launch_workdir()?;
        if handle.inspect().ok()?.lifecycle != Lifecycle::Running {
            return None;
        }
        // Hosted inspection runs without the registry lock.
        let current = self.hosted_lock();
        current
            .get(name)
            .filter(|current| Arc::ptr_eq(current, &handle))
            .map(|_| workdir.to_path_buf())
    }

    /// Look up a tracked session identity, legacy or host-backed, without
    /// reaping exited sessions. A host-backed id survives a daemon restart.
    pub fn name_for_id(&self, id: &str) -> Option<String> {
        let legacy = self
            .lock()
            .values()
            .find(|session| session.id() == id)
            .map(|session| session.name().to_string());
        legacy.or_else(|| {
            self.hosted_lock()
                .values()
                .find(|handle| handle.identity().id == id)
                .map(|handle| handle.identity().name.clone())
        })
    }

    /// Each host-backed session's host build, by name; `None` if unreachable.
    pub fn hosted_builds(&self) -> Vec<HostBuild> {
        let mut builds: Vec<_> = self
            .hosted_handles()
            .iter()
            .map(|handle| HostBuild {
                name: handle.identity().name.clone(),
                build: handle.inspect().ok().and_then(|seen| seen.host_build),
            })
            .collect();
        builds.sort_by(|a, b| a.name.cmp(&b.name));
        builds
    }

    /// Every host-backed handle, copied out so callers can inspect each host
    /// without holding the registry lock.
    pub fn hosted_handles(&self) -> Vec<Arc<SessionHandle>> {
        self.hosted_lock().values().map(Arc::clone).collect()
    }

    /// Process IDs for the live session children. Exited sessions remain
    /// listed, but cannot identify an active caller.
    pub fn live_process_ids(&self) -> Vec<u32> {
        self.live_processes()
            .into_iter()
            .map(|(_, pid)| pid)
            .collect()
    }

    /// Names paired with the process IDs used to identify session ancestry.
    pub fn live_processes(&self) -> Vec<(String, u32)> {
        self.lock()
            .values()
            .filter_map(|session| {
                session
                    .process_id_if_alive()
                    .map(|pid| (session.name().to_string(), pid))
            })
            .collect()
    }

    /// Live process candidates with their launch identity, in-process and
    /// host-backed (#713, child pid asked after the lock; a host that cannot
    /// answer is left out). Carry this through ancestry resolution.
    pub fn live_processes_with_identity(&self) -> Vec<LiveSessionProcess> {
        let mut live: Vec<LiveSessionProcess> = self
            .lock()
            .values()
            .filter_map(|session| {
                session.process_id_if_alive().map(|pid| LiveSessionProcess {
                    attribution: SessionAttribution {
                        name: session.name().to_string(),
                        instance_id: session.instance_id().to_string(),
                    },
                    pid,
                })
            })
            .collect();
        live.extend(self.hosted_handles().iter().filter_map(|handle| {
            let observation = handle.inspect().ok()?;
            if observation.lifecycle != Lifecycle::Running {
                return None;
            }
            let identity = handle.identity();
            Some(LiveSessionProcess {
                attribution: SessionAttribution {
                    name: identity.name.clone(),
                    instance_id: identity.instance.clone(),
                },
                pid: observation.pid?,
            })
        }));
        live
    }

    /// The session whose backend holds `pid` as its own. Every listed session
    /// is asked, also one whose child has exited: its descendants may live on.
    pub fn session_owning(
        &self,
        pid: u32,
        process_handle: Option<usize>,
    ) -> std::io::Result<Option<String>> {
        let mut unknown = false;
        for session in self.lock().values() {
            match session.owns_process(pid, process_handle) {
                Ok(true) => return Ok(Some(session.name().to_string())),
                Ok(false) => {}
                Err(_) => unknown = true,
            }
        }
        if unknown {
            Err(std::io::Error::other(
                "session process membership unavailable",
            ))
        } else {
            Ok(None)
        }
    }

    /// The immutable launch identity whose backend owns `pid`, resolved while
    /// the registry entry is locked. This includes dead owners because Windows
    /// job membership can outlive the session's primary process.
    pub fn session_attribution_owning(
        &self,
        pid: u32,
        process_handle: Option<usize>,
    ) -> std::io::Result<Option<SessionAttribution>> {
        let mut unknown = false;
        for session in self.lock().values() {
            match session.owns_process(pid, process_handle) {
                Ok(true) => {
                    return Ok(Some(SessionAttribution {
                        name: session.name().to_string(),
                        instance_id: session.instance_id().to_string(),
                    }));
                }
                Ok(false) => {}
                Err(_) => unknown = true,
            }
        }
        if unknown {
            Err(std::io::Error::other(
                "session process membership unavailable",
            ))
        } else {
            Ok(None)
        }
    }

    /// A snapshot of every session, sorted by name so callers can diff two
    /// listings without sorting first.
    pub fn list(&self) -> Vec<SessionSummary> {
        let (mut out, _policy, teams): (Vec<_>, HashMap<_, _>, HashMap<_, _>) = {
            let sessions = self.lock();
            let policy = self
                .remote_input_policy
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let teams = self
                .team_metadata
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let out = sessions
                .values()
                .map(|s| {
                    let program = s.program_status();
                    SessionSummary {
                        id: s.id().to_string(),
                        name: s.name().to_string(),
                        instance_id: Some(s.instance_id().to_string()),
                        output_version: s.output_version(),
                        alive: s.is_alive(),
                        idle: s.idle_for(),
                        output_idle: Some(s.output_idle_for()),
                        size: s.size(),
                        attached: s.is_attached(),
                        human_idle: s.human_idle_for(),
                        mouse_tracking: s.mouse_tracking(),
                        unavailable: false,
                        program_status: program.as_ref().map(|o| o.status.clone()),
                        program_title: program.as_ref().and_then(|o| o.title.clone()),
                        program_status_age_ms: program
                            .map(|o| o.age.as_millis().try_into().unwrap_or(u64::MAX)),
                        remote_input_disabled: false,
                        team: teams.get(s.instance_id()).cloned(),
                    }
                })
                .collect();
            (out, policy, teams)
        };
        let hosted: Vec<_> = self.hosted_lock().values().map(Arc::clone).collect();
        for handle in hosted {
            let mut summary = hosted_summary(&handle);
            summary.remote_input_disabled = false;
            summary.team = teams.get(&handle.identity().instance).cloned();
            out.push(summary);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        drop_stale_leaders(&mut out);
        out
    }

    /// Stop tracking a session. The process is not killed — any handle already
    /// taken keeps working, which is what makes this safe to call on a viewer's
    /// behalf.
    pub fn remove(&self, name: &str) -> Option<Arc<Session>> {
        let removed = self.lock().remove(name);
        if let Some(session) = &removed {
            self.forget_remote_input_policy(session.instance_id());
            self.forget_team(session.instance_id());
        }
        removed
    }

    /// Drop every session whose process has exited, returning their names.
    pub fn reap(&self) -> Vec<String> {
        self.reap_with_exit_info()
            .into_iter()
            .map(|(name, _, _, _, _)| name)
            .collect()
    }

    /// Drop exited sessions and retain any status their backend observed.
    pub fn reap_with_exit_info(
        &self,
    ) -> Vec<(String, String, String, &'static str, Option<ExitInfo>)> {
        let mut sessions = self.lock();
        let dead: Vec<_> = sessions
            .iter()
            .filter(|(_, s)| !s.is_alive())
            .map(|(name, session)| {
                (
                    name.clone(),
                    session.id().to_string(),
                    session.instance_id().to_string(),
                    if session.is_closing() {
                        "closed"
                    } else {
                        "exited"
                    },
                    Arc::clone(session),
                )
            })
            .collect();
        for (name, _, _, _, _) in &dead {
            if let Some(session) = sessions.remove(name) {
                self.forget_remote_input_policy(session.instance_id());
                self.forget_team(session.instance_id());
            }
        }
        drop(sessions);
        dead.into_iter()
            .map(|(name, id, instance_id, reason, session)| {
                if let Err(error) = session.terminate_for_reap() {
                    eprintln!("remuda core: failed to terminate reaped session {name}: {error}");
                }
                (name, id, instance_id, reason, session.exit_info())
            })
            .collect()
    }

    /// Drop host-backed sessions (#713) whose child exited, with what the host
    /// saw. Hosts are asked outside the lock; only the handle asked is removed,
    /// so a concurrent close keeps its notice. An unreachable host is kept.
    pub fn reap_hosted_with_exit_info(
        &self,
    ) -> Vec<(String, String, String, &'static str, Option<ExitInfo>)> {
        let exited: Vec<_> = self
            .hosted_handles()
            .into_iter()
            .filter_map(|handle| {
                let observation = handle.inspect().ok()?;
                match observation.lifecycle {
                    Lifecycle::Exited(info) => Some((handle, observation.closing, info)),
                    Lifecycle::Running => None,
                }
            })
            .collect();
        let mut hosted = self.hosted_lock();
        let reaped: Vec<_> = exited
            .into_iter()
            .filter_map(|(handle, closing, info)| {
                let identity = handle.identity();
                let current = hosted
                    .get(&identity.name)
                    .is_some_and(|entry| Arc::ptr_eq(entry, &handle));
                if !current {
                    return None;
                }
                hosted.remove(&identity.name);
                self.forget_remote_input_policy(&identity.instance);
                self.forget_team(&identity.instance);
                let closed = self.closing_hosted_lock().remove(&identity.instance);
                let reason = if closing || closed {
                    "closed"
                } else {
                    "exited"
                };
                Some((handle, reason, info))
            })
            .collect();
        drop(hosted);
        reaped
            .into_iter()
            .map(|(handle, reason, info)| {
                // Its sequenced-input memory goes with it, as on close.
                self.forget_hosted_input(&handle);
                let identity = handle.identity();
                (
                    identity.name.clone(),
                    identity.id.clone(),
                    identity.instance.clone(),
                    reason,
                    info,
                )
            })
            .collect()
    }

    /// True once a close of the host-backed start `instance` has begun: from
    /// before its child is ended, and for a while after the close finished.
    pub fn hosted_closed(&self, instance: &str) -> bool {
        self.closing_hosted_lock().contains(instance)
            || self
                .closed_hosted
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|closed| closed == instance)
    }

    fn closing_hosted_lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        self.closing_hosted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// A panic under this lock cannot leave the map half-updated — an entry is
    /// either inserted or it is not — so the contents stay meaningful and
    /// recovering beats poisoning every later call.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Session>>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn hosted_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<SessionHandle>>> {
        self.hosted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Run `local` on a legacy session, else `hosted` on a host-backed one.
    fn route<T>(
        &self,
        name: &str,
        local: impl FnOnce(&Session) -> Result<T>,
        hosted: impl FnOnce(&SessionHandle) -> crate::session::operations::Result<T>,
    ) -> Option<Result<T>> {
        if let Some(session) = self.get(name) {
            return Some(local(&session));
        }
        let handle = self.hosted(name)?;
        Some(hosted(&handle).map_err(crate::session::operations::Error::into_agent))
    }
}

/// The pre-write checks a fenced input makes on a host-backed session: the
/// handle is bound to one launch, so its identity is the instance to match.
fn hosted_instance_ready(
    handle: &SessionHandle,
    expected_instance: &str,
) -> core::result::Result<(), ExpectedInstanceInputError> {
    if handle.identity().instance != expected_instance {
        return Err(ExpectedInstanceInputError::WrongInstance);
    }
    match handle.inspect() {
        Ok(observation) if observation.lifecycle == Lifecycle::Running => Ok(()),
        _ => Err(ExpectedInstanceInputError::NotStarted),
    }
}

/// A leader that is no longer listed (or was replaced) is stale metadata:
/// keep the rest of the team and drop the relation.
fn drop_stale_leaders(out: &mut [SessionSummary]) {
    let listed: std::collections::HashSet<(String, String)> = out
        .iter()
        .filter_map(|summary| Some((summary.name.clone(), summary.instance_id.clone()?)))
        .collect();
    for summary in out {
        if let Some(team) = &mut summary.team {
            if let Some(leader) = &team.leader {
                if !listed.contains(&(leader.name.clone(), leader.instance_id.clone())) {
                    team.leader = None;
                }
            }
        }
    }
}

/// One host Inspect cut. An unreachable host stays listed as not exited and
/// marked `unavailable`: the inventory says it is registered; its operations
/// answer Unavailable.
fn hosted_summary(handle: &SessionHandle) -> SessionSummary {
    let identity = handle.identity();
    let mut summary = SessionSummary {
        id: identity.id.clone(),
        name: identity.name.clone(),
        instance_id: Some(identity.instance.clone()),
        output_version: None,
        alive: true,
        idle: Duration::ZERO,
        output_idle: None,
        size: Size::new(0, 0),
        attached: false,
        human_idle: None,
        mouse_tracking: false,
        unavailable: false,
        program_status: None,
        program_title: None,
        program_status_age_ms: None,
        remote_input_disabled: false,
        team: None,
    };
    let Ok(observation) = handle.inspect() else {
        summary.unavailable = true;
        return summary;
    };
    summary.output_version = observation.output_version;
    summary.alive = observation.lifecycle == Lifecycle::Running;
    summary.idle = observation.idle;
    summary.output_idle = Some(observation.output_idle);
    summary.size = observation.size;
    summary.attached = observation.attached;
    summary.human_idle = observation.human_idle;
    summary.mouse_tracking = observation.mouse.mode != crate::session::agent::MouseMode::default();
    summary.program_status = observation.program_status;
    summary.program_title = observation.program_title;
    summary.program_status_age_ms = observation.program_status_age_ms;
    summary
}

/// Name-addressed sugar over `get` plus a session method — the shape a remote
/// call takes: name in, result out, no handle crossing the boundary.
impl Registry {
    pub fn send_line(&self, name: &str, text: &str) -> Option<Result<()>> {
        self.route(name, |s| s.send_line(text), |h| h.send_line(text))
    }

    pub fn send(&self, name: &str, bytes: &[u8]) -> Option<Result<()>> {
        self.route(name, |s| s.send(bytes), |h| h.send(bytes))
    }

    pub fn clear_input(&self, name: &str, key: &[u8]) -> Option<Result<Option<String>>> {
        self.route(
            name,
            |s| s.clear_input(key),
            // Checked here too, so a host-backed session refuses in the same words.
            |h| {
                crate::session::check_clear_key(key)?;
                h.clear_input(key)
            },
        )
    }

    pub fn feed(&self, name: &str, steps: &[Step]) -> Option<Result<()>> {
        self.route(name, |s| s.feed(steps), |h| h.feed(steps))
    }

    /// Deliver text as one burst (bracketed paste when the child enabled it).
    pub fn input_text(&self, name: &str, text: &str) -> Option<Result<()>> {
        self.route(name, |s| s.input_text(text), |h| h.input_text(text))
    }

    /// Submit visible composer text that ends with `expect`.
    pub fn submit(&self, name: &str, expect: &str) -> Option<Result<InputSubmitOutcome>> {
        self.route(name, |s| s.submit(expect), |h| h.submit(expect))
    }

    /// Type text, wait `settle`, then submit it, as one act.
    pub fn type_text(
        &self,
        name: &str,
        text: &str,
        settle: Duration,
    ) -> Option<Result<InputSubmitOutcome>> {
        self.route(
            name,
            |s| s.type_text(text, settle),
            |h| h.type_text(text, settle),
        )
    }

    /// `type_text` pinned to one launch; `None` when no session has `name`.
    pub fn type_text_if_instance(
        &self,
        name: &str,
        expected_instance: &str,
        text: &str,
        settle: Duration,
    ) -> Option<core::result::Result<InputSubmitOutcome, ExpectedInstanceInputError>> {
        if let Some(session) = self.get(name) {
            return Some(session.type_text_if_instance(expected_instance, text, settle));
        }
        let handle = self.hosted(name)?;
        Some(
            hosted_instance_ready(&handle, expected_instance).and_then(|()| {
                handle
                    .type_text(text, settle)
                    .map_err(|_| ExpectedInstanceInputError::OutcomeUncertain)
            }),
        )
    }

    /// Exactly these key bytes, pinned to one launch.
    pub fn send_key_if_instance(
        &self,
        name: &str,
        expected_instance: &str,
        bytes: &[u8],
    ) -> Option<core::result::Result<(), ExpectedInstanceInputError>> {
        if let Some(session) = self.get(name) {
            return Some(session.send_key_if_instance(expected_instance, bytes));
        }
        let handle = self.hosted(name)?;
        Some(
            hosted_instance_ready(&handle, expected_instance).and_then(|()| {
                handle
                    .send(bytes)
                    .map_err(|_| ExpectedInstanceInputError::OutcomeUncertain)
            }),
        )
    }

    pub fn resize_instance(
        &self,
        name: &str,
        instance_id: &str,
        size: Size,
    ) -> Option<Result<bool>> {
        self.route(
            name,
            |session| session.resize_instance(instance_id, size),
            |handle| {
                if handle.identity().instance != instance_id {
                    return Ok(false);
                }
                handle.resize(size).map(|()| true)
            },
        )
    }

    pub fn refresh_instance(&self, name: &str, instance_id: &str) -> Option<Result<bool>> {
        // These checks reject stale results without holding the registry across
        // a potentially slow host request. Removal can still race the resize.
        if let Some(session) = self.get(name) {
            let current = || {
                self.lock()
                    .get(name)
                    .is_some_and(|s| Arc::ptr_eq(s, &session))
            };
            if session.instance_id() != instance_id || !current() {
                return Some(Ok(false));
            }
            let result = session.refresh_instance(instance_id);
            return Some(if current() || result.is_err() {
                result
            } else {
                Ok(false)
            });
        }
        let handle = self.hosted(name)?;
        let current = || {
            self.hosted_lock()
                .get(name)
                .is_some_and(|h| Arc::ptr_eq(h, &handle))
        };
        if handle.identity().instance != instance_id || !current() {
            return Some(Ok(false));
        }
        let result = handle
            .refresh()
            .map(|()| true)
            .map_err(crate::session::operations::Error::into_agent);
        Some(if current() || result.is_err() {
            result
        } else {
            Ok(false)
        })
    }

    pub fn resize(&self, name: &str, size: Size) -> Option<Result<()>> {
        self.route(name, |s| s.resize(size), |h| h.resize(size))
    }

    pub fn screen_text(&self, name: &str) -> Option<Result<String>> {
        self.route(name, |s| s.screen_text(), |h| h.screen_text())
    }

    pub fn screen_cells(&self, name: &str) -> Option<Result<Vec<Vec<StyledCell>>>> {
        self.get(name).map(|s| s.screen_cells())
    }

    pub fn screen_cells_at(
        &self,
        name: &str,
        scrollback: usize,
    ) -> Option<Result<Vec<Vec<StyledCell>>>> {
        self.get(name).map(|s| s.screen_cells_at(scrollback))
    }

    pub fn scrollback_len(&self, name: &str) -> Option<usize> {
        self.get(name).map(|s| s.scrollback_len())
    }

    pub fn scrollback_total(&self, name: &str) -> Option<usize> {
        self.get(name).map(|s| s.scrollback_total())
    }

    pub fn row_wrapped_at(&self, name: &str, scrollback: usize) -> Option<Result<Vec<bool>>> {
        self.get(name).map(|s| s.row_wrapped_at(scrollback))
    }

    pub fn screen_snapshot_at(
        &self,
        name: &str,
        scrollback: usize,
    ) -> Option<Result<ScreenSnapshot>> {
        self.get(name).map(|s| s.screen_snapshot_at(scrollback))
    }

    /// A screen and its output generation read within one session-lock interval.
    pub fn screen_snapshot_version_at(
        &self,
        name: &str,
        scrollback: usize,
    ) -> Option<Result<crate::session::agent::VersionedSnapshot>> {
        self.route(
            name,
            |session| session.screen_snapshot_version_at(scrollback),
            |handle| handle.snapshot(scrollback),
        )
    }

    pub fn cursor(&self, name: &str) -> Option<Result<Cursor>> {
        self.get(name).map(|s| s.cursor())
    }

    /// End and stop tracking a session; an attached one refuses and stays.
    /// `Ok(false)`: a concurrent `reap` removed it first and owns the notice.
    pub fn close(&self, name: &str) -> Option<Result<bool>> {
        let session = {
            let sessions = self.lock();
            let Some(session) = sessions.get(name).map(Arc::clone) else {
                drop(sessions);
                return self.close_hosted(name, None);
            };
            session.mark_closing();
            session
        };
        Some(match session.terminate_for_close() {
            Ok(()) => {
                let removed = self.remove(name).is_some();
                session.wake_sync_waiters();
                Ok(removed)
            }
            Err(error) => {
                session.clear_closing();
                Err(error)
            }
        })
    }

    /// Close only the session start named by `instance_id`. The registry lock
    /// covers identity validation, termination, and removal so a same-name
    /// replacement can never be closed by a stale request.
    pub fn close_instance(&self, name: &str, instance_id: &str) -> Option<Result<bool>> {
        let mut sessions = self.lock();
        let Some(session) = sessions.get(name).cloned() else {
            drop(sessions);
            return self.close_hosted(name, Some(instance_id));
        };
        if session.instance_id() != instance_id {
            return Some(Err(AgentError::Io(
                "session restarted; close was refused".into(),
            )));
        }
        session.mark_closing();
        if let Err(error) = session.terminate() {
            session.clear_closing();
            return Some(Err(error));
        }
        let removed = sessions.remove(name);
        if let Some(session) = &removed {
            self.forget_remote_input_policy(session.instance_id());
            self.forget_team(session.instance_id());
        }
        Some(Ok(removed.is_some()))
    }

    /// End a host-backed child, then stop tracking that exact handle. Host
    /// teardown (Stop, inventory retirement) belongs to the native owner.
    fn close_hosted(&self, name: &str, instance_id: Option<&str>) -> Option<Result<bool>> {
        let handle = self.hosted(name)?;
        if instance_id.is_some_and(|id| handle.identity().instance != id) {
            return Some(Err(AgentError::Io(
                "session restarted; close was refused".into(),
            )));
        }
        self.closing_hosted_lock()
            .insert(handle.identity().instance.clone());
        if let Err(error) = handle.terminate() {
            self.closing_hosted_lock()
                .remove(&handle.identity().instance);
            return Some(Err(error.into_agent()));
        }
        {
            let mut closed = self.closed_hosted.lock().unwrap_or_else(|e| e.into_inner());
            if closed.len() == CLOSED_HOSTED_KEPT {
                closed.pop_front();
            }
            closed.push_back(handle.identity().instance.clone());
        }
        let mut hosted = self.hosted_lock();
        let removed = hosted
            .get(name)
            .is_some_and(|current| Arc::ptr_eq(current, &handle));
        if removed {
            hosted.remove(name);
            drop(hosted);
            self.forget_hosted_input(&handle);
            self.forget_remote_input_policy(&handle.identity().instance);
            self.forget_team(&handle.identity().instance);
        }
        // Lock order: `hosted`, then `closing_hosted`, as in the reaper.
        self.closing_hosted_lock()
            .remove(&handle.identity().instance);
        Some(Ok(removed))
    }
}

#[cfg(test)]
mod attribution_tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::session::agent::{AgentProcess, Cursor, ScriptedAgent, Size};
    use crate::session::Session;
    use std::sync::Arc;

    struct OwnershipAgent {
        owned: std::io::Result<bool>,
        alive: bool,
        pid: u32,
    }

    impl AgentProcess for OwnershipAgent {
        fn write(&mut self, _: &[u8]) -> crate::session::agent::Result<()> {
            Ok(())
        }
        fn screen_text(&mut self) -> crate::session::agent::Result<String> {
            Ok(String::new())
        }
        fn cursor(&mut self) -> crate::session::agent::Result<Cursor> {
            Ok(Cursor {
                row: 0,
                col: 0,
                visible: true,
            })
        }
        fn is_alive(&mut self) -> bool {
            self.alive
        }
        fn terminate(&mut self) -> crate::session::agent::Result<()> {
            self.alive = false;
            Ok(())
        }
        fn size(&self) -> Size {
            Size::default()
        }
        fn process_id(&self) -> Option<u32> {
            self.alive.then_some(self.pid)
        }
        fn owns_process(&self, _: u32, _: Option<usize>) -> std::io::Result<bool> {
            match &self.owned {
                Ok(value) => Ok(*value),
                Err(error) => Err(std::io::Error::new(error.kind(), error.to_string())),
            }
        }
    }

    fn registry_with(name: &str, agent: impl AgentProcess + 'static) -> (Registry, Arc<Session>) {
        let registry = Registry::new();
        let session = Session::new_with_id(
            name,
            format!("id-{name}"),
            Box::new(agent),
            Arc::new(ManualClock::new()),
        );
        let handle = registry.register(session).expect("register session");
        (registry, handle)
    }

    #[test]
    fn session_attribution_owning_returns_the_live_matched_launch() {
        let (registry, session) = registry_with(
            "work",
            OwnershipAgent {
                owned: Ok(true),
                alive: true,
                pid: 30,
            },
        );
        assert_eq!(
            registry.session_attribution_owning(40, Some(7)).unwrap(),
            Some(SessionAttribution {
                name: "work".into(),
                instance_id: session.instance_id().into(),
            })
        );
    }

    #[test]
    fn session_attribution_owning_retains_dead_owner_provenance() {
        let (registry, session) = registry_with(
            "work",
            OwnershipAgent {
                owned: Ok(true),
                alive: false,
                pid: 30,
            },
        );
        assert_eq!(
            registry.session_attribution_owning(40, Some(7)).unwrap(),
            Some(SessionAttribution {
                name: "work".into(),
                instance_id: session.instance_id().into(),
            })
        );
    }

    #[test]
    fn session_attribution_owning_propagates_query_errors() {
        let (registry, _) = registry_with(
            "work",
            OwnershipAgent {
                owned: Err(std::io::Error::other("ownership unavailable")),
                alive: true,
                pid: 30,
            },
        );
        assert!(registry.session_attribution_owning(40, Some(7)).is_err());
    }

    #[test]
    fn session_attribution_owning_returns_none_when_no_session_matches() {
        let (registry, _) = registry_with(
            "work",
            OwnershipAgent {
                owned: Ok(false),
                alive: true,
                pid: 30,
            },
        );
        assert_eq!(
            registry.session_attribution_owning(40, Some(7)).unwrap(),
            None
        );
    }

    #[test]
    fn session_attribution_owning_uses_the_matched_sessions_instance() {
        let registry = Registry::new();
        let first = Session::new_with_id(
            "first",
            "id-first",
            Box::new(OwnershipAgent {
                owned: Ok(false),
                alive: true,
                pid: 30,
            }),
            Arc::new(ManualClock::new()),
        );
        let second = Session::new_with_id(
            "second",
            "id-second",
            Box::new(ScriptedAgent::new(vec![]).owning(40)),
            Arc::new(ManualClock::new()),
        );
        registry.register(first).unwrap();
        let second = registry.register(second).unwrap();
        assert_eq!(
            registry
                .session_attribution_owning(40, None)
                .unwrap()
                .unwrap()
                .instance_id,
            second.instance_id()
        );
    }
}

#[cfg(test)]
mod launch_policy_tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::session::agent::{AgentProcess, Cursor, Result as AgentResult, Size};
    use crate::session::Session;
    use std::sync::Arc;

    struct Quiet;

    impl AgentProcess for Quiet {
        fn write(&mut self, _: &[u8]) -> AgentResult<()> {
            Ok(())
        }
        fn screen_text(&mut self) -> AgentResult<String> {
            Ok(String::new())
        }
        fn cursor(&mut self) -> AgentResult<Cursor> {
            Ok(Cursor {
                row: 0,
                col: 0,
                visible: true,
            })
        }
        fn size(&self) -> Size {
            Size::new(80, 24)
        }
        fn is_alive(&mut self) -> bool {
            true
        }
        fn terminate(&mut self) -> AgentResult<()> {
            Ok(())
        }
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // A deterministic pause behind a test-held lock.
    fn the_sessions_guard_is_held_through_launch_policy_insertion() {
        let registry = Arc::new(Registry::new());
        let policy = registry
            .remote_input_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let registrar = {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                let _ = registry.register_with_remote_input_disabled(
                    Session::new(
                        "launch-policy",
                        Box::new(Quiet),
                        Arc::new(ManualClock::new()),
                    ),
                    true,
                );
            })
        };
        // Let the registrar reach the policy insert. It either still holds the
        // sessions guard (fixed) or dropped it before blocking (old bug).
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            registry.sessions.try_lock().is_err(),
            "registration must hold the sessions guard while inserting policy; \
             releasing it first lets an admission observe an unprotected instance"
        );
        drop(policy);
        registrar.join().unwrap();
        let session = registry.get("launch-policy").expect("registered");
        assert!(!registry.remote_input_disabled(session.instance_id()));
    }
}

#[cfg(test)]
mod team_tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::session::agent::{AgentProcess, Cursor, Size};
    use crate::session::Session;
    use std::sync::Arc;

    struct Quiet;

    impl AgentProcess for Quiet {
        fn write(&mut self, _: &[u8]) -> crate::session::agent::Result<()> {
            Ok(())
        }
        fn screen_text(&mut self) -> crate::session::agent::Result<String> {
            Ok(String::new())
        }
        fn cursor(&mut self) -> crate::session::agent::Result<Cursor> {
            Ok(Cursor {
                row: 0,
                col: 0,
                visible: true,
            })
        }
        fn is_alive(&mut self) -> bool {
            true
        }
        fn terminate(&mut self) -> crate::session::agent::Result<()> {
            Ok(())
        }
        fn size(&self) -> Size {
            Size::new(80, 24)
        }
    }

    fn registry_with(name: &str) -> (Registry, String) {
        let registry = Registry::new();
        let session = Session::new(name, Box::new(Quiet), Arc::new(ManualClock::new()));
        let session = registry.register(session).expect("register");
        let instance = session.instance_id().to_string();
        (registry, instance)
    }

    #[test]
    fn team_is_optional_identity_bound_and_version_safe() {
        let (registry, instance) = registry_with("alpha");
        let team = SessionTeam {
            agent_kind: Some("codex".into()),
            model: Some("gpt-6.1".into()),
            leader: Some(TeamLeader {
                name: "lead".into(),
                instance_id: "lead-instance".into(),
            }),
            remote_leader: None,
            depth: 1,
        };
        assert_eq!(
            registry.set_session_team("alpha", &instance, Some(team.clone())),
            Some(Ok(()))
        );
        let listed = registry.list();
        let alpha = listed.iter().find(|row| row.name == "alpha").unwrap();
        // The leader is not listed, so the stale relation is dropped while the
        // rest of the team survives.
        let mut expected = team;
        expected.leader = None;
        assert_eq!(alpha.team, Some(expected));
        assert!(alpha
            .team
            .as_ref()
            .and_then(|team| team.leader.as_ref())
            .is_none());

        // Stale instance is refused and never overwrites current metadata.
        assert_eq!(
            registry.set_session_team("alpha", "stale-instance", Some(SessionTeam::default())),
            Some(Err("stale session instance"))
        );
        assert!(registry.list()[0].team.is_some());

        // Invalid bounds are rejected as a whole.
        assert!(registry
            .set_session_team(
                "alpha",
                &instance,
                Some(SessionTeam {
                    agent_kind: Some("x".repeat(33)),
                    ..SessionTeam::default()
                })
            )
            .unwrap()
            .is_err());
        assert!(registry
            .set_session_team(
                "alpha",
                &instance,
                Some(SessionTeam {
                    depth: 21,
                    ..SessionTeam::default()
                })
            )
            .unwrap()
            .is_err());

        // Clearing removes the optional field entirely.
        assert_eq!(
            registry.set_session_team("alpha", &instance, None),
            Some(Ok(()))
        );
        let listed = registry.list();
        let alpha = listed.iter().find(|row| row.name == "alpha").unwrap();
        assert!(alpha.team.is_none());
    }

    #[test]
    fn a_valid_leader_relation_survives_when_both_instances_are_listed() {
        let (registry, leader_instance) = registry_with("lead");
        let session = Session::new("member", Box::new(Quiet), Arc::new(ManualClock::new()));
        let member = registry.register(session).expect("register member");
        let member_instance = member.instance_id().to_string();
        assert_eq!(
            registry.set_session_team(
                "member",
                &member_instance,
                Some(SessionTeam {
                    agent_kind: Some("codex".into()),
                    leader: Some(TeamLeader {
                        name: "lead".into(),
                        instance_id: leader_instance,
                    }),
                    depth: 1,
                    ..SessionTeam::default()
                })
            ),
            Some(Ok(()))
        );
        let listed = registry.list();
        let member = listed.iter().find(|row| row.name == "member").unwrap();
        assert_eq!(
            member.team.as_ref().and_then(|team| team.leader.as_ref()),
            Some(&TeamLeader {
                name: "lead".into(),
                instance_id: listed
                    .iter()
                    .find(|row| row.name == "lead")
                    .unwrap()
                    .instance_id
                    .clone()
                    .unwrap(),
            })
        );
    }
}
