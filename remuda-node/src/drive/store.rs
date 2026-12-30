//! Local half of the cluster virtual file store (#742): content-addressed
//! blobs and the replicated name index on this node. The rules (URIs, paths,
//! placement, merge) are in `remuda_core::drive`; peer transport is in
//! `crate::drive::replication`. See docs/design-742-cluster-vfs.md.

pub(crate) mod index;
pub mod release;

use crate::cluster::storage;
use remuda_core::drive::{self as rules, VfsEntry, VfsUri};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

enum WriteMode {
    Replace,
    Create,
}

pub use remuda_core::drive::MAX_BLOB_BYTES;
/// Live paths (files) the store holds. Tombstones do not count.
pub const MAX_ENTRIES: usize = 10_000;
/// Index entries, live and tombstone. Tombstones are never removed yet, so
/// they get their own room past `MAX_ENTRIES` instead of taking file slots.
pub const MAX_INDEX_ENTRIES: usize = 30_000;
pub const DEFAULT_CLUSTER_NAME: &str = "default";
pub const GC_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// A failure a caller may want to tell apart (Lua reason codes use these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VfsErrorKind {
    NoCluster,
    NotFound,
    Exists,
    NotLocal,
    BadUri,
    WrongCluster,
    Unreachable,
    TimedOut,
    Corrupt,
    TooLarge,
    /// A newer daemon took over this socket's index (`remuda reload`).
    Superseded,
    Io,
}

impl VfsErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoCluster => "no_cluster",
            Self::NotFound => "not_found",
            Self::Exists => "exists",
            Self::NotLocal => "not_local",
            Self::BadUri => "bad_uri",
            Self::WrongCluster => "wrong_cluster",
            Self::Unreachable => "unreachable",
            Self::TimedOut => "timed_out",
            Self::Corrupt => "corrupt",
            Self::TooLarge => "too_large",
            Self::Superseded => "superseded",
            Self::Io => "io",
        }
    }
}

#[derive(Debug)]
pub struct VfsError {
    pub kind: VfsErrorKind,
    pub detail: String,
}

impl VfsError {
    pub fn new(kind: VfsErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    /// `code: detail`, the form Lua callers receive.
    pub fn reason(&self) -> String {
        format!("{}: {}", self.kind.code(), self.detail)
    }
}

impl std::fmt::Display for VfsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for VfsError {}

impl From<io::Error> for VfsError {
    fn from(error: io::Error) -> Self {
        Self::new(VfsErrorKind::Io, error.to_string())
    }
}

pub type VfsResult<T> = Result<T, VfsError>;

/// Local settings. Not replicated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfsSettings {
    #[serde(default = "default_cluster_name")]
    pub cluster_name: String,
    #[serde(default = "default_replicas")]
    pub default_replicas: u8,
    /// A tombstone every member has pulled is removed after this many days.
    #[serde(default = "default_tombstone_days")]
    pub tombstone_days: u32,
    /// A member that has not pulled from here for this long stops holding
    /// tombstones back, and must rebuild its index when it returns.
    #[serde(default = "default_stale_days")]
    pub stale_days: u32,
}

pub const DEFAULT_TOMBSTONE_DAYS: u32 = 7;

/// See `VfsStore::index_status`; `pulls` follows the peers asked about.
pub struct IndexStatus {
    pub counts: IndexCounts,
    pub conflict_paths: usize,
    pub pulls: Vec<(Option<u64>, usize)>,
}
pub const DEFAULT_STALE_DAYS: u32 = 30;

fn default_stale_days() -> u32 {
    DEFAULT_STALE_DAYS
}

fn default_tombstone_days() -> u32 {
    DEFAULT_TOMBSTONE_DAYS
}

fn default_cluster_name() -> String {
    DEFAULT_CLUSTER_NAME.into()
}

fn default_replicas() -> u8 {
    rules::DEFAULT_REPLICAS
}

impl Default for VfsSettings {
    fn default() -> Self {
        Self {
            cluster_name: default_cluster_name(),
            default_replicas: default_replicas(),
            tombstone_days: default_tombstone_days(),
            stale_days: default_stale_days(),
        }
    }
}

/// The name index: one entry per path, live or tombstone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VfsIndex {
    pub entries: BTreeMap<String, VfsEntry>,
}

impl VfsIndex {
    pub fn live(&self, path: &str) -> Option<&VfsEntry> {
        self.entries.get(path).filter(|entry| !entry.deleted)
    }

    pub fn next_version(&self) -> u64 {
        self.entries
            .values()
            .map(|entry| entry.version)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Stable digest of the whole index; equal digests mean equal indexes.
    /// Vectors and conflicts are left out, so it matches older nodes'.
    pub fn digest(&self) -> String {
        let entries: Vec<VfsEntry> = self
            .entries
            .values()
            .map(|entry| VfsEntry {
                vv: Default::default(),
                conflicts: Vec::new(),
                ..entry.clone()
            })
            .collect();
        let canonical = serde_json::to_vec(&entries).unwrap_or_default();
        hex(&Sha256::digest(&canonical))
    }

    /// Merge one entry; returns true if it changed the index.
    pub fn merge(&mut self, incoming: VfsEntry) -> bool {
        match merge_result(self.entries.get(&incoming.path), incoming) {
            Some(next) => {
                self.entries.insert(next.path.clone(), next);
                true
            }
            None => false,
        }
    }

    pub fn counts(&self) -> IndexCounts {
        let live = self.entries.values().filter(|entry| !entry.deleted).count();
        IndexCounts {
            live,
            total: self.entries.len(),
        }
    }

    /// Merge one entry within the caps, keeping `counts` current. A tombstone
    /// replacing a live entry, or any entry replacing one of its own kind, is
    /// always accepted: it adds nothing.
    pub fn merge_capped(&mut self, incoming: VfsEntry, counts: &mut IndexCounts) -> CappedMerge {
        let current = self.entries.get(&incoming.path);
        let Some(incoming) = merge_result(current, incoming) else {
            return CappedMerge::Unchanged;
        };
        let was_live = current.map(|current| !current.deleted);
        let is_new = was_live.is_none();
        let becomes_live = !incoming.deleted && was_live != Some(true);
        if (becomes_live && counts.live >= MAX_ENTRIES)
            || (is_new && counts.total >= MAX_INDEX_ENTRIES)
        {
            return CappedMerge::Full;
        }
        if becomes_live {
            counts.live += 1;
        } else if incoming.deleted && was_live == Some(true) {
            counts.live -= 1;
        }
        if is_new {
            counts.total += 1;
        }
        self.entries.insert(incoming.path.clone(), incoming);
        CappedMerge::Changed
    }

    /// Live entries whose path starts with `prefix`.
    pub fn list(&self, prefix: &str) -> Vec<&VfsEntry> {
        self.entries
            .range(prefix.to_owned()..)
            .take_while(|(path, _)| path.starts_with(prefix))
            .map(|(_, entry)| entry)
            .filter(|entry| !entry.deleted)
            .collect()
    }

    /// Immediate children of a directory prefix, which ends in `/` or is empty.
    pub fn children(&self, prefix: &str) -> Children<'_> {
        let mut out = Children::default();
        let scan = self
            .entries
            .range(prefix.to_owned()..)
            .take_while(|(path, _)| path.starts_with(prefix));
        for (path, entry) in scan {
            match child_of(prefix, path, entry) {
                Some(Child::Dir(dir)) => push_dir(&mut out.dirs, dir),
                Some(Child::File(entry)) => out.files.push(entry),
                None => {}
            }
        }
        sort_children(&mut out);
        out
    }

    /// Entries at or below `prefix` that kept a concurrent write.
    pub fn conflicts(&self, prefix: &str) -> Vec<&VfsEntry> {
        self.entries
            .range(prefix.to_owned()..)
            .take_while(|(path, _)| path.starts_with(prefix))
            .map(|(_, entry)| entry)
            .filter(|entry| under(prefix, &entry.path) && !entry.conflicts.is_empty())
            .collect()
    }
}

/// One row of a one-level listing.
#[derive(Debug, PartialEq)]
pub enum Child<'a> {
    Dir(&'a str),
    File(&'a VfsEntry),
}

/// A directory's immediate children: subdirectory names, then files.
#[derive(Debug, Default)]
pub struct Children<'a> {
    pub dirs: Vec<String>,
    pub files: Vec<&'a VfsEntry>,
}

/// Where `path` sits when only `prefix`'s children are listed.
pub fn child_of<'a>(prefix: &str, path: &'a str, entry: &'a VfsEntry) -> Option<Child<'a>> {
    if entry.deleted || (!prefix.is_empty() && !prefix.ends_with('/')) {
        return None;
    }
    let rest = path.strip_prefix(prefix)?;
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        Some((dir, _)) => Some(Child::Dir(dir)),
        None => Some(Child::File(entry)),
    }
}

/// True when `path` is `prefix` itself or lies below it across a `/`.
/// A prefix written as a directory (`a/`) matches descendants only, never
/// the file `a`.
pub fn under(prefix: &str, path: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    let directory = prefix.ends_with('/');
    let prefix = prefix.trim_end_matches('/');
    if path == prefix {
        return !directory;
    }
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn sort_children(children: &mut Children<'_>) {
    children.dirs.sort();
    children
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
}

fn push_dir(dirs: &mut Vec<String>, dir: &str) {
    if !dirs.iter().any(|known| known == dir) {
        dirs.push(dir.to_owned());
    }
}

/// `VfsEntry::merged`, or `incoming` itself for a new path.
fn merge_result(current: Option<&VfsEntry>, mut incoming: VfsEntry) -> Option<VfsEntry> {
    match current {
        Some(current) => VfsEntry::merged(current, incoming),
        None => {
            incoming.normalize_conflicts();
            Some(incoming)
        }
    }
}

/// How many live paths and index entries an index holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexCounts {
    pub live: usize,
    pub total: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CappedMerge {
    Changed,
    Unchanged,
    /// Refused: it would pass `MAX_ENTRIES` or `MAX_INDEX_ENTRIES`.
    Full,
}

/// What a peer merge did.
#[derive(Debug, Default)]
pub struct MergeReport {
    pub changed: Vec<VfsEntry>,
    /// Newer entries refused because the index is full.
    pub skipped_full: usize,
    pub counts: IndexCounts,
}

/// Daemon start: this process serves `socket`. Its index writes are refused
/// once a later daemon on the same socket claims (`claim_writer`, #778).
pub fn start_writer(socket: &Path) -> io::Result<()> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| io::Error::other("randomness unavailable"))?;
    index::set_writer(&socket.to_string_lossy(), &hex(&random));
    Ok(())
}

/// Claim the index for this daemon, if this node has a cluster store.
pub fn claim_writer() -> VfsResult<()> {
    index::mark_serving();
    match VfsStore::open_default() {
        Ok(store) => store.claim_writer(),
        Err(error) if error.kind == VfsErrorKind::NoCluster => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0xf)] as char);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// The store directory of one node.
#[derive(Clone, Debug)]
pub struct VfsStore {
    root: PathBuf,
    /// The folder's identity at open; `still_here` compares it.
    opened: Option<(u64, u64)>,
}

/// (device, inode) on unix; elsewhere the folder's creation time.
fn folder_id(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let born = meta.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some((born.as_secs(), u64::from(born.subsec_nanos())))
    }
}

impl VfsStore {
    /// The store of this node's cluster, or `NoCluster` when the node has no
    /// cluster identity.
    pub fn open_default() -> VfsResult<Self> {
        let cluster_dir = storage::cluster_state_dir()?.join("cluster");
        match fs::symlink_metadata(cluster_dir.join("identity.key")) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(VfsError::new(
                    VfsErrorKind::NoCluster,
                    "this node has no cluster; run `remuda cluster init` or `remuda cluster join`",
                ))
            }
            Err(error) => return Err(error.into()),
        }
        storage::verify_directory(&cluster_dir)?;
        Self::open_at(&cluster_dir.join("vfs"))
    }

    /// Open (creating if needed) a store rooted at `root`.
    pub fn open_at(root: &Path) -> VfsResult<Self> {
        storage::create_private_directory(root)?;
        storage::verify_directory(root)?;
        let blobs = root.join("blobs");
        storage::create_private_directory(&blobs)?;
        Ok(Self {
            root: root.to_path_buf(),
            opened: folder_id(root),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock(&self) -> io::Result<storage::StateLock> {
        storage::StateLock::acquire(&self.root)
    }

    pub fn settings(&self) -> VfsResult<VfsSettings> {
        match fs::read(self.root.join("vfs.json")) {
            Ok(bytes) => {
                let settings: VfsSettings = serde_json::from_slice(&bytes).map_err(|error| {
                    VfsError::new(VfsErrorKind::Corrupt, format!("vfs.json: {error}"))
                })?;
                rules::validate_cluster_name(&settings.cluster_name)
                    .map_err(|error| VfsError::new(VfsErrorKind::Corrupt, error.0))?;
                rules::validate_replicas(settings.default_replicas)
                    .map_err(|error| VfsError::new(VfsErrorKind::Corrupt, error.0))?;
                Ok(settings)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(VfsSettings::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn save_settings(&self, settings: &VfsSettings) -> VfsResult<()> {
        rules::validate_cluster_name(&settings.cluster_name)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        rules::validate_replicas(settings.default_replicas)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        let _guard = self.lock()?;
        self.still_here()?;
        let bytes = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
        storage::atomic_write(&self.root.join("vfs.json"), &bytes)?;
        Ok(())
    }

    /// Parse a URI and check it names this node's cluster.
    pub fn parse_uri(&self, text: &str) -> VfsResult<VfsUri> {
        let uri =
            VfsUri::parse(text).map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        uri.check_cluster(&self.settings()?.cluster_name)
            .map_err(|error| VfsError::new(VfsErrorKind::WrongCluster, error.0))?;
        Ok(uri)
    }

    /// Make this daemon the index writer for its socket (`start_writer`).
    pub fn claim_writer(&self) -> VfsResult<()> {
        let _guard = self.lock()?;
        index::claim(&mut self.index_db()?)
    }

    /// False once a daemon that replaced this one claimed the index.
    pub fn writes_here(&self) -> bool {
        self.index_db()
            .and_then(|conn| index::may_write(&conn))
            .unwrap_or(true)
    }

    /// Open the index database.
    fn index_db(&self) -> VfsResult<rusqlite::Connection> {
        self.still_here()?;
        index::open(&self.root)
    }

    /// Refuse once `cluster leave` or `init --new-identity` moved the store
    /// away, even if a new store now sits at the same path.
    fn still_here(&self) -> VfsResult<()> {
        if self.root.is_dir() && (self.opened.is_none() || folder_id(&self.root) == self.opened) {
            return Ok(());
        }
        Err(VfsError::new(
            VfsErrorKind::NoCluster,
            "this node left its cluster; run `remuda cluster init` or `remuda cluster join`",
        ))
    }

    pub(crate) fn live_entry(&self, path: &str) -> VfsResult<Option<VfsEntry>> {
        Ok(index::get(&self.index_db()?, path)?.filter(|entry| !entry.deleted))
    }

    pub fn load_index(&self) -> VfsResult<VfsIndex> {
        index::load(&self.index_db()?)
    }

    /// Write `index.json` from the database for an older remuda (downgrade).
    /// Returns how many entries it wrote.
    pub fn export_legacy_index(&self) -> VfsResult<usize> {
        let _guard = self.lock()?;
        index::export_json(&self.index_db()?, &self.root)
    }

    /// Merge peer entries under the index lock and return those that changed
    /// it. Invalid entries are skipped; entries past the caps are skipped and
    /// logged, since this node's index then differs from its peers.
    pub fn merge_entries(&self, incoming: Vec<VfsEntry>) -> VfsResult<Vec<VfsEntry>> {
        let report = self.merge_entries_report(incoming)?;
        if report.skipped_full > 0 && full_log_due(unix_now()) {
            eprintln!("remuda: {}", full_index_message(&report));
        }
        Ok(report.changed)
    }

    /// `merge_entries` without the log line.
    pub fn merge_entries_report(&self, incoming: Vec<VfsEntry>) -> VfsResult<MergeReport> {
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::write_tx(&mut conn)?;
        let report = merge_into(&tx, incoming)?;
        tx.commit()?;
        Ok(report)
    }

    /// Step `index.db` back to schema `to` with its stored down SQL, after a
    /// backup. Without `run`, only say what it would undo. Afterwards this
    /// daemon stops using the index, so it cannot upgrade it again.
    pub fn index_downgrade(&self, to: u32, run: bool) -> VfsResult<String> {
        use crate::platform::sqlite::migrate;
        let _guard = self.lock()?;
        let corrupt = |error: String| VfsError::new(VfsErrorKind::Corrupt, error);
        let mut conn = crate::platform::sqlite::open(&self.root, index::DB_FILE)?;
        let from = migrate::version(&conn).map_err(corrupt)?;
        if to >= from {
            return Err(corrupt(format!(
                "index.db is at schema {from}; nothing to undo down to {to}"
            )));
        }
        let plan = migrate::planned_downs(&conn, to).map_err(corrupt)?;
        if let Some((number, name, _)) = plan.iter().find(|(_, _, down)| down.is_none()) {
            return Err(corrupt(format!(
                "index.db step {number} ({name}) cannot be undone; use `remuda drive export-index` for a remuda older than index.db"
            )));
        }
        let steps: Vec<String> = plan
            .iter()
            .map(|(n, name, _)| format!("{n} ({name})"))
            .collect();
        if !run {
            return Ok(format!(
                "Would back up index.db, then undo schema steps {}. Run again with --yes.",
                steps.join(", ")
            ));
        }
        let copy =
            migrate::backup(&conn, &self.root.join(index::DB_FILE), from).map_err(corrupt)?;
        migrate::downgrade(&mut conn, "index.db", to).map_err(corrupt)?;
        index::hold_schema();
        Ok(format!(
            "Backed up to {}.\nindex.db is now at schema {to} (was {from}). This daemon no longer uses the VFS: stop it and start the older remuda.",
            copy.display()
        ))
    }

    /// Rows changed after `since`, for a peer's `ClusterVfsChanges`.
    pub fn changes(
        &self,
        known_id: Option<&str>,
        since: u64,
        limit: usize,
    ) -> VfsResult<index::ChangesPage> {
        index::changes(&self.index_db()?, known_id, since, limit)
    }

    pub fn index_id(&self) -> VfsResult<String> {
        index::index_id(&self.index_db()?)
    }

    /// This node's cursor into `peer`: its index id and the last seq merged.
    pub fn cursor(&self, peer: &str) -> VfsResult<(Option<String>, u64)> {
        index::cursor(&self.index_db()?, peer)
    }

    /// Merge one page from `peer` and move the cursor in the same
    /// transaction, so a crash never skips a row.
    pub fn merge_page(&self, peer: &str, page: &index::ChangesPage) -> VfsResult<MergeReport> {
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::write_tx(&mut conn)?;
        let report = merge_into(&tx, page.entries.clone())?;
        index::set_cursor(&tx, peer, Some(&page.index_id), page.last_seq)?;
        tx.commit()?;
        Ok(report)
    }

    /// Forget this node's cursor into `peer` (its index was replaced).
    pub fn reset_cursor(&self, peer: &str) -> VfsResult<()> {
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::write_tx(&mut conn)?;
        index::set_cursor(&tx, peer, None, 0)?;
        tx.commit()?;
        Ok(())
    }

    /// Record that `peer` holds our changes up to `seq`. Best effort.
    pub fn record_ack(&self, peer: &str, seq: u64) {
        if let Ok(conn) = self.index_db() {
            if index::may_write(&conn).unwrap_or(false) {
                let _ = index::set_acked(&conn, peer, seq);
            }
        }
    }

    /// Record that a peer index was merged at `now`.
    pub fn mark_synced(&self, now: u64) -> VfsResult<()> {
        self.still_here()?;
        storage::atomic_write(&self.root.join("synced_at"), now.to_string().as_bytes())?;
        Ok(())
    }

    pub fn synced_at(&self) -> Option<u64> {
        fs::read_to_string(self.root.join("synced_at"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
    }

    /// Store content and name it at `path`. Returns the new entry.
    pub fn put(&self, path: &str, bytes: &[u8], replicas: u8, writer: &str) -> VfsResult<VfsEntry> {
        self.put_file(path, bytes, replicas, writer, WriteMode::Replace)
    }

    pub(super) fn put_new(
        &self,
        path: &str,
        bytes: &[u8],
        replicas: u8,
        writer: &str,
    ) -> VfsResult<VfsEntry> {
        self.put_file(path, bytes, replicas, writer, WriteMode::Create)
    }

    fn put_file(
        &self,
        path: &str,
        bytes: &[u8],
        replicas: u8,
        writer: &str,
        mode: WriteMode,
    ) -> VfsResult<VfsEntry> {
        rules::validate_path(path).map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        rules::validate_replicas(replicas)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        let sha256 = self.put_blob(bytes)?;
        rules::validate_attachment_identity(path, &sha256)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        self.write_entry(path, mode, |version, current| VfsEntry {
            path: path.to_owned(),
            sha256,
            size: bytes.len() as u64,
            replicas,
            version,
            writer: writer.to_owned(),
            deleted: false,
            mtime: unix_now(),
            vv: VfsEntry::next_vv(current, writer),
            conflicts: Vec::new(),
        })
    }

    /// Write a tombstone for a live path.
    pub fn delete(&self, path: &str, writer: &str) -> VfsResult<VfsEntry> {
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::write_tx(&mut conn)?;
        let current = index::get(&tx, path)?
            .filter(|entry| !entry.deleted)
            .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, format!("no file at {path}")))?;
        let entry = VfsEntry {
            deleted: true,
            version: index::next_version(&tx)?,
            writer: writer.to_owned(),
            mtime: unix_now(),
            vv: VfsEntry::next_vv(Some(&current), writer),
            conflicts: Vec::new(),
            ..current
        };
        index::upsert(&tx, &entry)?;
        tx.commit()?;
        Ok(entry)
    }

    /// Write one side of a conflicted path again, which settles every
    /// conflict on it. `keep` is a conflict's version, or `None` for the winner.
    pub fn settle_conflict(
        &self,
        path: &str,
        keep: Option<u64>,
        writer: &str,
    ) -> VfsResult<VfsEntry> {
        let index = self.load_index()?;
        let current = index
            .entries
            .get(path)
            .filter(|entry| !entry.conflicts.is_empty())
            .ok_or_else(|| {
                VfsError::new(VfsErrorKind::NotFound, format!("no conflict at {path}"))
            })?;
        let chosen = match keep {
            None => current.as_conflict(),
            Some(version) => {
                let mut matching = current.conflicts.iter().filter(|c| c.version == version);
                match (matching.next(), matching.next()) {
                    (Some(chosen), None) => chosen.clone(),
                    (None, _) => {
                        return Err(VfsError::new(
                            VfsErrorKind::NotFound,
                            format!("{path} has no conflict with version {version}"),
                        ))
                    }
                    (Some(_), Some(_)) => {
                        return Err(VfsError::new(
                            VfsErrorKind::BadUri,
                            format!("several conflicts on {path} have version {version}; put the content you want instead"),
                        ))
                    }
                }
            }
        };
        if !chosen.deleted && !self.has_blob(&chosen.sha256, chosen.size) {
            return Err(VfsError::new(
                VfsErrorKind::NotLocal,
                format!("version {} of {path} is not on this node", chosen.version),
            ));
        }
        self.write_entry(path, WriteMode::Replace, |version, current| VfsEntry {
            version,
            writer: writer.to_owned(),
            mtime: unix_now(),
            vv: VfsEntry::next_vv(current, writer),
            ..chosen.entry(path)
        })
    }

    fn write_entry(
        &self,
        path: &str,
        mode: WriteMode,
        make: impl FnOnce(u64, Option<&VfsEntry>) -> VfsEntry,
    ) -> VfsResult<VfsEntry> {
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::write_tx(&mut conn)?;
        let current = index::get(&tx, path)?;
        if matches!(mode, WriteMode::Create) && current.as_ref().is_some_and(|entry| !entry.deleted)
        {
            return Err(VfsError::new(
                VfsErrorKind::Exists,
                "a file already exists at this path",
            ));
        }
        let entry = make(index::next_version(&tx)?, current.as_ref());
        let mut counts = index::counts(&tx)?;
        if merge_row(&tx, entry.clone(), &mut counts)?.0 == CappedMerge::Full {
            return Err(VfsError::new(
                VfsErrorKind::TooLarge,
                if counts.live >= MAX_ENTRIES {
                    format!("the store already holds {MAX_ENTRIES} files")
                } else {
                    format!(
                        "the store index already holds {MAX_INDEX_ENTRIES} entries, most of them deleted files"
                    )
                },
            ));
        }
        tx.commit()?;
        Ok(entry)
    }

    pub fn blob_path(&self, sha256: &str) -> VfsResult<PathBuf> {
        rules::validate_sha256(sha256)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        Ok(self.root.join("blobs").join(&sha256[..2]).join(sha256))
    }

    /// True when a blob file of exactly `size` bytes is here. A file of the
    /// wrong size (a torn copy, say) counts as missing so repair fetches it
    /// again. The content hash is checked when the blob is read or served.
    pub fn has_blob(&self, sha256: &str, size: u64) -> bool {
        self.blob_path(sha256)
            .and_then(|path| Ok(fs::metadata(path)?))
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == size)
    }

    /// True when a blob file exists, whatever its size. Only for peers asking
    /// by hash alone (`ClusterVfsBlobStat` carries no size).
    pub fn blob_present(&self, sha256: &str) -> bool {
        self.blob_path(sha256)
            .map(|path| path.is_file())
            .unwrap_or(false)
    }

    pub fn blob_len(&self, sha256: &str) -> VfsResult<u64> {
        let path = self.blob_path(sha256)?;
        match fs::metadata(&path) {
            Ok(metadata) => Ok(metadata.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(VfsError::new(
                VfsErrorKind::NotLocal,
                format!("blob {sha256} is not on this node"),
            )),
            Err(error) => Err(error.into()),
        }
    }

    /// Store content addressed by its sha256. Idempotent.
    pub fn put_blob(&self, bytes: &[u8]) -> VfsResult<String> {
        if bytes.len() as u64 > MAX_BLOB_BYTES {
            return Err(VfsError::new(
                VfsErrorKind::TooLarge,
                format!("files are limited to {MAX_BLOB_BYTES} bytes"),
            ));
        }
        let sha256 = sha256_hex(bytes);
        let path = self.blob_path(&sha256)?;
        let intact = fs::metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == bytes.len() as u64);
        if !intact {
            self.still_here()?;
            if let Some(parent) = path.parent() {
                storage::create_private_directory(parent)?;
            }
            storage::atomic_write(&path, bytes)?;
        }
        Ok(sha256)
    }

    /// Store content received from a peer only if it matches `expected`.
    pub fn import_blob(&self, expected: &str, bytes: &[u8]) -> VfsResult<()> {
        rules::validate_sha256(expected)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        if sha256_hex(bytes) != expected {
            return Err(VfsError::new(
                VfsErrorKind::Corrupt,
                format!("received content does not match {expected}"),
            ));
        }
        self.put_blob(bytes).map(|_| ())
    }

    /// Read and verify a whole local blob.
    pub fn read_blob(&self, sha256: &str) -> VfsResult<Vec<u8>> {
        let path = self.blob_path(sha256)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(VfsError::new(
                    VfsErrorKind::NotLocal,
                    format!("blob {sha256} is not on this node"),
                ))
            }
            Err(error) => return Err(error.into()),
        };
        if sha256_hex(&bytes) != sha256 {
            // Never serve damaged content; drop it so repair can fetch again.
            let _ = fs::remove_file(&path);
            return Err(VfsError::new(
                VfsErrorKind::Corrupt,
                format!("local copy of {sha256} was damaged and has been removed"),
            ));
        }
        Ok(bytes)
    }

    /// Hash a local blob without loading it whole. A damaged copy is removed
    /// (so repair fetches it again) and reported as `Corrupt`.
    pub fn verify_blob(&self, sha256: &str) -> VfsResult<()> {
        let path = self.blob_path(sha256)?;
        let mut file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(VfsError::new(
                    VfsErrorKind::NotLocal,
                    format!("blob {sha256} is not on this node"),
                ))
            }
            Err(error) => return Err(error.into()),
        };
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        drop(file);
        if hex(&hasher.finalize()) != sha256 {
            let _ = fs::remove_file(&path);
            return Err(VfsError::new(
                VfsErrorKind::Corrupt,
                format!("local copy of {sha256} was damaged and has been removed"),
            ));
        }
        Ok(())
    }

    /// Read up to `max` bytes of a local blob from `offset` (no hash check:
    /// callers verify, see `verify_blob`, and the receiver checks the whole
    /// blob).
    pub fn read_blob_range(&self, sha256: &str, offset: u64, max: usize) -> VfsResult<Vec<u8>> {
        use std::io::{Seek, SeekFrom};
        let path = self.blob_path(sha256)?;
        let mut file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(VfsError::new(
                    VfsErrorKind::NotLocal,
                    format!("blob {sha256} is not on this node"),
                ))
            }
            Err(error) => return Err(error.into()),
        };
        file.seek(SeekFrom::Start(offset))?;
        let mut out = Vec::with_capacity(max.min(1 << 20));
        file.take(max as u64).read_to_end(&mut out)?;
        Ok(out)
    }

    /// Hashes of every local blob.
    pub fn local_blobs(&self) -> VfsResult<Vec<String>> {
        let mut out = Vec::new();
        let blobs = self.root.join("blobs");
        for shard in fs::read_dir(&blobs)? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for blob in fs::read_dir(shard.path())? {
                let name = blob?.file_name();
                if let Some(name) = name.to_str() {
                    if rules::validate_sha256(name).is_ok() {
                        out.push(name.to_owned());
                    }
                }
            }
        }
        out.sort();
        Ok(out)
    }

    fn kept_path(&self, sha256: &str) -> VfsResult<PathBuf> {
        rules::validate_sha256(sha256)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        Ok(self.root.join("kept").join(sha256))
    }

    fn stand_in_path(&self, sha256: &str) -> VfsResult<PathBuf> {
        rules::validate_sha256(sha256)
            .map_err(|error| VfsError::new(VfsErrorKind::BadUri, error.0))?;
        Ok(self.root.join("stand-ins").join(sha256))
    }

    /// Mark a copy the repair pass fetched: only such copies are trimmed
    /// once this node leaves their placement (design step 6).
    pub fn mark_stand_in(&self, sha256: &str) -> VfsResult<()> {
        let path = self.stand_in_path(sha256)?;
        self.still_here()?;
        fs::create_dir_all(self.root.join("stand-ins"))?;
        fs::write(path, b"")?;
        Ok(())
    }

    /// Keep this copy for good: `resolve` handed its path to a tool.
    /// A kept copy: `resolve` handed its path to a tool, so release and trim
    /// must leave it alone until someone says otherwise.
    pub fn keep_blob(&self, sha256: &str) -> VfsResult<()> {
        let _guard = self.lock()?;
        self.still_here()?;
        match fs::remove_file(self.stand_in_path(sha256)?) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        fs::create_dir_all(self.root.join("kept"))?;
        fs::write(self.kept_path(sha256)?, b"")?;
        Ok(())
    }

    /// Drop the kept mark, so a later `release` may give the copy back.
    pub fn unkeep_blob(&self, sha256: &str) -> VfsResult<bool> {
        let _guard = self.lock()?;
        self.still_here()?;
        match fs::remove_file(self.kept_path(sha256)?) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn is_kept(&self, sha256: &str) -> bool {
        self.kept_path(sha256)
            .map(|path| path.is_file())
            .unwrap_or(false)
    }

    /// Hashes of the copies marked as stand-ins.
    pub fn stand_ins(&self) -> VfsResult<Vec<String>> {
        let entries = match fs::read_dir(self.root.join("stand-ins")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            if let Some(name) = entry?.file_name().to_str() {
                if rules::validate_sha256(name).is_ok() {
                    out.push(name.to_owned());
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Delete a stand-in copy if it is still marked. The caller has seen
    /// every placement node confirm a copy, so this is never the last one.
    pub fn trim_stand_in(&self, sha256: &str) -> VfsResult<bool> {
        let _guard = self.lock()?;
        self.still_here()?;
        let marker = self.stand_in_path(sha256)?;
        if !marker.is_file() {
            return Ok(false);
        }
        let removed = match fs::remove_file(self.blob_path(sha256)?) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let _ = fs::remove_file(self.stand_in_path(sha256)?);
        Ok(removed)
    }

    /// Delete a copy this node does not owe, after re-checking under the index
    /// lock that nothing since the caller's scan pinned it (#887).
    pub fn release_blob_if_unneeded(&self, sha256: &str, self_fp: &str) -> VfsResult<bool> {
        let _guard = self.lock()?;
        self.still_here()?;
        let index = self.load_index()?;
        let members = crate::drive::replication::members()?;
        // Any entry may reference this content, as its winner or as a kept
        // conflict, so scan all of them under the lock: a conflict added since
        // the caller's scan must still pin the blob.
        let placed = index
            .entries
            .values()
            .filter(|entry| entry.sha256 == sha256)
            .any(|entry| {
                crate::drive::replication::live_placement(entry, &members)
                    .contains(&self_fp.to_owned())
            });
        if still_owed(&index, sha256, self_fp, placed, self.is_kept(sha256)) {
            return Ok(false);
        }
        let removed = match fs::remove_file(self.blob_path(sha256)?) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let _ = fs::remove_file(self.stand_in_path(sha256)?);
        Ok(removed)
    }

    /// Remove local blobs that no live entry references and that are older
    /// than `GC_GRACE`. The grace covers a put that wrote its blob but not yet
    /// its entry, and a pull that lands before the index merge.
    pub fn collect_garbage(&self) -> VfsResult<usize> {
        self.collect_garbage_older_than(GC_GRACE)
    }

    /// Index figures for `remuda drive status`: counts, conflicted paths, and
    /// per peer its last pull and the tombstones it has not pulled.
    pub fn index_status(&self, peers: &[String]) -> VfsResult<IndexStatus> {
        let conn = self.index_db()?;
        let counts = index::counts(&conn)?;
        let mut pulls = Vec::with_capacity(peers.len());
        for peer in peers {
            pulls.push(index::peer_pull(&conn, peer)?);
        }
        Ok(IndexStatus {
            counts,
            conflict_paths: index::conflict_paths(&conn)?,
            pulls,
        })
    }

    /// Remove tombstones older than `tombstone_days` that every other member
    /// in `others` has pulled from here (design step 5).
    pub fn collect_tombstones(&self, others: &[String], now: u64) -> VfsResult<usize> {
        let settings = self.settings()?;
        let days = u64::from(settings.tombstone_days);
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::immediate(&mut conn)?;
        if !index::may_write(&tx)? {
            return Ok(0);
        }
        let removed = index::collect_tombstones(
            &tx,
            others,
            now.saturating_sub(days * 86_400),
            self.stale_before(&settings, now),
        )?;
        tx.commit()?;
        Ok(removed)
    }

    fn stale_before(&self, settings: &VfsSettings, now: u64) -> u64 {
        now.saturating_sub(u64::from(settings.stale_days) * 86_400)
    }

    /// Answer for a pull by `peer` from `since`: `Some((seen_seq,
    /// seen_index_id))` when it was stale and must rejoin. Notes the pull.
    pub fn check_puller(
        &self,
        peer: &str,
        since: u64,
        now: u64,
    ) -> VfsResult<Option<(u64, Option<String>)>> {
        let settings = self.settings()?;
        let conn = self.index_db()?;
        if !index::may_write(&conn)? {
            return Ok(None);
        }
        let stale = index::is_stale(&conn, peer, since, self.stale_before(&settings, now))?;
        index::set_seen(&conn, peer, now)?;
        if !stale {
            return Ok(None);
        }
        let (index_id, seq) = index::cursor(&conn, peer)?;
        Ok(Some((seq, index_id)))
    }

    /// A peer said this node was away too long: keep only our own writes
    /// it has not seen and pull everything else again. Returns rows dropped.
    pub fn rejoin(&self, me: &str, seen_seq: u64, seen_index_id: Option<&str>) -> VfsResult<usize> {
        let _guard = self.lock()?;
        let mut conn = self.index_db()?;
        let tx = index::write_tx(&mut conn)?;
        let ours = index::index_id(&tx)?;
        let keep_after = if seen_index_id == Some(ours.as_str()) {
            seen_seq
        } else {
            0
        };
        let dropped = index::rejoin(&tx, me, keep_after)?;
        tx.commit()?;
        Ok(dropped)
    }

    pub fn collect_garbage_older_than(&self, grace: std::time::Duration) -> VfsResult<usize> {
        let _guard = self.lock()?;
        let conn = self.index_db()?;
        if !index::may_write(&conn)? {
            return Ok(0);
        }
        let referenced = index::live_hashes(&conn)?;
        let mut removed = 0;
        for hash in self.local_blobs()? {
            if referenced.contains(hash.as_str()) {
                continue;
            }
            let path = self.blob_path(&hash)?;
            let old_enough = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= grace);
            if old_enough
                && drop_blob_and_markers(
                    &path,
                    &self.stand_in_path(&hash)?,
                    &self.kept_path(&hash)?,
                )
            {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Whether the locked snapshot says this node still owes the copy: another
/// entry pins it, placement names this node, or `resolve` kept it. Pure, so the
/// rule is tested without a cluster or a lock.
fn still_owed(index: &VfsIndex, sha256: &str, self_fp: &str, placed: bool, kept: bool) -> bool {
    // Unreferenced content belongs to garbage collection, pinned content to its
    // writer or a kept conflict. `placed` is the placement snapshot taken by
    // the caller under the lock.
    custody(index, sha256, self_fp) != Custody::Free || placed || kept
}

/// Delete a blob and the markers that describe it. The markers go only with
/// the blob, so a failed unlink cannot leave a copy without its pin.
fn drop_blob_and_markers(blob: &Path, stand_in: &Path, kept: &Path) -> bool {
    if fs::remove_file(blob).is_err() {
        return false;
    }
    let _ = fs::remove_file(stand_in);
    let _ = fs::remove_file(kept);
    true
}

/// Whether the index still owes this content. Pure over one snapshot, so the
/// conflict and writer rules are tested without a cluster.
#[derive(Debug, PartialEq, Eq)]
enum Custody {
    Unreferenced,
    Pinned,
    Free,
}

fn custody(index: &VfsIndex, sha256: &str, self_fp: &str) -> Custody {
    let mut referenced = false;
    let mut pinned = false;
    for entry in index.entries.values() {
        if entry.sha256 == sha256 {
            referenced = true;
            if entry.writer == self_fp {
                pinned = true;
            }
        }
        if entry
            .conflicts
            .iter()
            .any(|conflict| !conflict.deleted && conflict.sha256 == sha256)
        {
            referenced = true;
            pinned = true;
        }
    }
    match (referenced, pinned) {
        (false, _) => Custody::Unreferenced,
        (true, true) => Custody::Pinned,
        (true, false) => Custody::Free,
    }
}

/// `VfsIndex::merge_capped` on one stored row: the cap rules stay in one place,
/// and only the row that changed is written.
fn merge_into(tx: &rusqlite::Transaction<'_>, incoming: Vec<VfsEntry>) -> VfsResult<MergeReport> {
    let mut report = MergeReport {
        counts: index::counts(tx)?,
        ..MergeReport::default()
    };
    for entry in incoming {
        if entry.validate().is_err() {
            continue;
        }
        match merge_row(tx, entry, &mut report.counts)? {
            (CappedMerge::Changed, Some(stored)) => report.changed.push(stored),
            (CappedMerge::Full, _) => report.skipped_full += 1,
            _ => {}
        }
    }
    Ok(report)
}

fn merge_row(
    tx: &rusqlite::Transaction<'_>,
    incoming: VfsEntry,
    counts: &mut IndexCounts,
) -> VfsResult<(CappedMerge, Option<VfsEntry>)> {
    let mut one = VfsIndex::default();
    if let Some(current) = index::get(tx, &incoming.path)? {
        one.entries.insert(current.path.clone(), current);
    }
    let path = incoming.path.clone();
    let outcome = one.merge_capped(incoming, counts);
    if outcome != CappedMerge::Changed {
        return Ok((outcome, None));
    }
    let stored = one.entries.remove(&path);
    if let Some(stored) = &stored {
        index::upsert(tx, stored)?;
    }
    Ok((outcome, stored))
}

/// A full index stays full, and every peer pull hits it again, so the line
/// is written at most once per `FULL_LOG_INTERVAL_SECS`.
const FULL_LOG_INTERVAL_SECS: u64 = 600;

fn full_log_due(now: u64) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Ordering::Relaxed);
    (last == 0 || now.saturating_sub(last) >= FULL_LOG_INTERVAL_SECS)
        && LAST
            .compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

fn full_index_message(report: &MergeReport) -> String {
    format!(
        "vfs index is full ({} of {MAX_ENTRIES} files, {} of {MAX_INDEX_ENTRIES} entries); skipped {} newer peer entries, so this node's index now differs from its peers",
        report.counts.live, report.counts.total, report.skipped_full
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive::provider::contract::{
        mock::{actor, Fake},
        read, Failure, Local, Provider,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "remuda-vfs-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }

        fn store(&self) -> VfsStore {
            VfsStore::open_at(&self.0.join("vfs")).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(path: &str, sha: &str, writer: &str) -> VfsEntry {
        VfsEntry {
            path: path.to_owned(),
            sha256: sha.to_owned(),
            size: 1,
            replicas: 1,
            version: 1,
            writer: writer.to_owned(),
            deleted: false,
            mtime: 0,
            vv: Default::default(),
            conflicts: Vec::new(),
        }
    }

    #[test]
    fn custody_pins_what_this_node_wrote_and_freeises_what_it_only_holds() {
        let mut index = VfsIndex::default();
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        index
            .entries
            .insert("a".into(), entry("a", &a, "SHA256:me"));
        index
            .entries
            .insert("b".into(), entry("b", &b, "SHA256:them"));
        assert_eq!(custody(&index, &a, "SHA256:me"), Custody::Pinned);
        assert_eq!(custody(&index, &b, "SHA256:me"), Custody::Free);
        assert_eq!(
            custody(&index, &"c".repeat(64), "SHA256:me"),
            Custody::Unreferenced
        );
    }

    #[test]
    fn custody_pins_a_conflicts_content_even_under_another_winner() {
        let mut index = VfsIndex::default();
        let mut winner = entry("a", &"a".repeat(64), "SHA256:them");
        winner.conflicts.push(remuda_core::drive::VfsConflict {
            sha256: "c".repeat(64),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "SHA256:them".into(),
            deleted: false,
            vv: Default::default(),
            mtime: 0,
        });
        index.entries.insert("a".into(), winner);
        assert_eq!(
            custody(&index, &"c".repeat(64), "SHA256:me"),
            Custody::Pinned
        );
    }

    #[test]
    fn the_locked_snapshot_owes_a_copy_only_for_a_real_reason() {
        let sha = "a".repeat(64);
        let phash = "b".repeat(64);
        let me = "SHA256:me";

        let mut index = VfsIndex::default();
        assert!(still_owed(&index, &sha, me, false, false), "GC owns it");

        index.entries.insert("a".into(), entry("a", &sha, me));
        assert!(still_owed(&index, &sha, me, false, false), "own write");

        let mut theirs = entry("a", &sha, "SHA256:them");
        theirs.conflicts.push(remuda_core::drive::VfsConflict {
            sha256: phash.clone(),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "SHA256:them".into(),
            deleted: false,
            vv: Default::default(),
            mtime: 0,
        });
        index.entries.insert("a".into(), theirs);
        assert!(
            still_owed(&index, &phash, me, false, false),
            "kept conflict content"
        );
        assert!(
            !still_owed(&index, &sha, me, false, false),
            "a peer's copy this node does not hold is free"
        );
        assert!(
            still_owed(&index, &sha, me, false, true),
            "resolve pinned it"
        );
        assert!(
            still_owed(&index, &sha, me, true, false),
            "placement still names this node"
        );
    }

    #[test]
    fn keeping_a_copy_is_idempotent_and_unkeeping_reports_what_it_found() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let sha = store.put_blob(b"keep me").unwrap();
        store.mark_stand_in(&sha).unwrap();
        assert!(store.stand_ins().unwrap().contains(&sha));
        assert!(!store.is_kept(&sha));
        store.keep_blob(&sha).unwrap();
        store.keep_blob(&sha).unwrap();
        assert!(store.is_kept(&sha));
        assert!(
            !store.stand_ins().unwrap().contains(&sha),
            "a kept copy is no longer a stand-in"
        );
        assert!(store.unkeep_blob(&sha).unwrap());
        assert!(!store.is_kept(&sha));
        assert!(!store.unkeep_blob(&sha).unwrap());
    }

    #[test]
    fn garbage_collection_takes_the_markers_with_the_blob() {
        let scratch = Scratch::new();
        let root = scratch.0.join("vfs");
        fs::create_dir_all(root.join("blobs")).unwrap();
        fs::create_dir_all(root.join("kept")).unwrap();
        fs::create_dir_all(root.join("stand-ins")).unwrap();
        let blob = root.join("blobs").join("a");
        let kept = root.join("kept").join("a");
        let stand_in = root.join("stand-ins").join("a");
        for path in [&blob, &kept, &stand_in] {
            fs::write(path, b"").unwrap();
        }
        assert!(drop_blob_and_markers(&blob, &stand_in, &kept));
        assert!(!blob.exists() && !kept.exists() && !stand_in.exists());

        // A blob that is already gone reports failure and keeps its markers:
        // the caller did not free this content, so its pin must survive.
        fs::write(&kept, b"").unwrap();
        assert!(!drop_blob_and_markers(&blob, &stand_in, &kept));
        assert!(kept.exists());
    }

    #[test]
    fn a_kept_mark_refuses_a_hash_that_is_not_one() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(
            store.keep_blob("../x").unwrap_err().kind,
            VfsErrorKind::BadUri
        );
        assert!(!store.is_kept("../x"));
    }

    #[test]
    fn builtin_repairs_missing_or_corrupt_content_only_when_allowed() {
        use crate::drive::provider::{Builtin, ReadProvider};
        let scratch = Scratch::new();
        let store = scratch.store();
        let entry = store.put("a.txt", b"approved", 2, "fixture").unwrap();
        let path = store.blob_path(&entry.sha256).unwrap();
        let cluster = Builtin::with_repair(&store, |store, entry| {
            assert_eq!(entry.path, "a.txt");
            store.import_blob(&entry.sha256, b"approved")?;
            store.read_blob(&entry.sha256)
        });
        let local = Builtin::local(&store);
        fs::remove_file(&path).unwrap();
        assert_eq!(
            local.read("a.txt").unwrap_err().kind,
            VfsErrorKind::NotLocal
        );
        assert_eq!(
            cluster.read("a.txt").unwrap(),
            (entry.clone(), b"approved".to_vec())
        );
        fs::write(&path, b"wrong").unwrap();
        assert_eq!(cluster.read("a.txt").unwrap().1, b"approved");
        assert_eq!(local.read("a.txt").unwrap().1, b"approved");
        assert_eq!(
            cluster.read("missing").unwrap_err().kind,
            VfsErrorKind::NotFound
        );
        let unavailable = Builtin::with_repair(&store, |_, _| {
            Err(VfsError::new(VfsErrorKind::TimedOut, "offline"))
        });
        assert_eq!(unavailable.read("a.txt").unwrap().1, b"approved");
        fs::remove_file(&path).unwrap();
        assert_eq!(
            unavailable.read("a.txt").unwrap_err().kind,
            VfsErrorKind::TimedOut
        );
    }

    #[test]
    fn default_drive_baseline_is_local_and_preserves_conflicts() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let settings = store.settings().unwrap();
        assert_eq!(settings, VfsSettings::default());
        let path = store.parse_uri("remuda:///work/status.md").unwrap().path;
        assert_eq!(path, "work/status.md");
        assert_eq!(
            store
                .parse_uri("remuda://other/work/status.md")
                .unwrap_err()
                .kind,
            VfsErrorKind::WrongCluster
        );
        assert_eq!(
            store
                .parse_uri("remuda:///work/../status.md")
                .unwrap_err()
                .kind,
            VfsErrorKind::BadUri
        );
        assert!(store.live_entry(&path).unwrap().is_none());
        let entry = store
            .put(&path, b"v1", settings.default_replicas, "SHA256:a")
            .unwrap();
        assert_eq!(entry.replicas, 3);
        assert_eq!(store.read_blob(&entry.sha256).unwrap(), b"v1");
        assert_eq!(
            store.put_new(&path, b"v2", 1, "SHA256:a").unwrap_err().kind,
            VfsErrorKind::Exists
        );
        let merged = concurrent(&store);
        assert_eq!(merged.conflicts.len(), 1);
        assert_eq!(store.read_blob(&merged.sha256).unwrap(), b"theirs");
        assert_eq!(
            store.read_blob(&merged.conflicts[0].sha256).unwrap(),
            b"mine"
        );
    }

    #[test]
    fn default_provider_uses_store_grant_and_native_errors() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let merged = concurrent(&store);
        let local = Local {
            store: &store,
            grant: |_, _| true,
        };
        let denied = Local {
            store: &store,
            grant: |_, _| false,
        };
        let who = actor('A');
        let uri = "remuda:///same.txt";
        let pin = local.lookup(&who, uri, None).unwrap();
        assert_eq!(store.live_entry("same.txt").unwrap().unwrap(), merged);
        let mut cache = None;
        assert_eq!(
            read(&local, None, &who, uri, None, &mut cache).unwrap(),
            b"theirs"
        );
        assert!(cache.is_none());
        assert_eq!(
            read(&denied, None, &who, uri, None, &mut cache),
            Err(Failure::Denied)
        );
        for (bad, expected) in [
            ("remuda://foreign/same.txt", VfsErrorKind::WrongCluster),
            ("remuda:///../same.txt", VfsErrorKind::BadUri),
            ("remuda:///missing", VfsErrorKind::NotFound),
        ] {
            assert_eq!(
                read(&local, None, &who, bad, None, &mut cache),
                Err(Failure::Backend(expected.code()))
            );
        }
        assert_eq!(
            read(&local, None, &who, uri, Some(&pin), &mut cache),
            Err(Failure::VersionUnavailable)
        );
    }

    #[test]
    fn one_reader_switches_between_store_and_mock_without_fallback() {
        let scratch = Scratch::new();
        let store = scratch.store();
        store
            .put("work/status.md", b"cluster", 3, "SHA256:a")
            .unwrap();
        store
            .put("work/local.md", b"local only", 3, "SHA256:a")
            .unwrap();
        let local = Local {
            store: &store,
            grant: |who, _| who.node == 'A',
        };
        let remote = Fake::new("D");
        let who = actor('A');
        let uri = "remuda:///work/status.md";
        let mut cache = None;
        assert_eq!(
            read(&local, None, &who, uri, None, &mut cache).unwrap(),
            b"cluster"
        );
        assert_eq!(
            read(&local, Some(&remote), &who, uri, None, &mut cache).unwrap(),
            b"first"
        );
        let pin = remote.lookup(&who, uri, None).unwrap();
        assert_eq!(
            read(&local, None, &who, uri, Some(&pin), &mut cache),
            Err(Failure::VersionUnavailable)
        );
        assert_eq!(
            read(
                &local,
                Some(&remote),
                &who,
                "remuda:///work/local.md",
                None,
                &mut cache
            ),
            Err(Failure::Denied)
        );
        assert_eq!(
            read(&local, None, &who, uri, None, &mut cache).unwrap(),
            b"cluster"
        );
    }

    #[test]
    fn put_then_read_round_trips_and_versions_increase() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let first = store.put("notes/a.md", b"hello", 3, "SHA256:me").unwrap();
        let second = store.put("notes/a.md", b"world", 3, "SHA256:me").unwrap();
        assert!(second.version > first.version);
        let index = store.load_index().unwrap();
        let live = index.live("notes/a.md").unwrap();
        assert_eq!(live.sha256, sha256_hex(b"world"));
        assert_eq!(store.read_blob(&live.sha256).unwrap(), b"world");
        assert!(store.has_blob(&first.sha256, first.size));
    }

    #[test]
    fn a_handle_to_a_moved_store_never_writes_the_new_one() {
        let scratch = Scratch::new();
        let old = scratch.store();
        let kept = old.put("kept", b"x", 1, "SHA256:me").unwrap();
        fs::rename(scratch.0.join("vfs"), scratch.0.join("aside")).unwrap();
        let fresh = scratch.store();
        let refused = old.merge_entries(vec![kept]).unwrap_err();
        assert_eq!(refused.kind, VfsErrorKind::NoCluster);
        assert!(old.put("late", b"y", 1, "SHA256:me").is_err());
        assert!(fresh.load_index().unwrap().entries.is_empty());
        let settings = VfsSettings::default();
        assert!(old.save_settings(&settings).is_err());
        assert!(!scratch.0.join("vfs/vfs.json").exists());
        assert!(old.mark_synced(1).is_err());
        assert_eq!(fresh.synced_at(), None);
        let blob = fresh.put_blob(b"z").unwrap();
        fresh.mark_stand_in(&blob).unwrap();
        assert!(old.trim_stand_in(&blob).is_err());
        assert!(fresh.blob_present(&blob));
    }

    #[test]
    fn delete_writes_a_tombstone_that_old_copies_cannot_undo() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let written = store.put("a", b"x", 1, "SHA256:me").unwrap();
        store.delete("a", "SHA256:me").unwrap();
        assert!(store.load_index().unwrap().live("a").is_none());
        let changed = store.merge_entries(vec![written]).unwrap();
        assert!(changed.is_empty());
        assert!(store.load_index().unwrap().live("a").is_none());
        assert_eq!(
            store.delete("a", "SHA256:me").unwrap_err().kind,
            VfsErrorKind::NotFound
        );
    }

    #[test]
    fn merge_skips_invalid_peer_entries() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let good = VfsEntry {
            path: "ok".into(),
            sha256: "a".repeat(64),
            size: 1,
            replicas: 2,
            version: 5,
            writer: "SHA256:peer".into(),
            deleted: false,
            mtime: 0,
            vv: Default::default(),
            conflicts: Vec::new(),
        };
        let mut bad = good.clone();
        bad.path = "../escape".into();
        let changed = store.merge_entries(vec![bad, good.clone()]).unwrap();
        assert_eq!(changed, vec![good]);
        // A later local write must outrank the merged peer version.
        let local = store.put("other", b"y", 1, "SHA256:me").unwrap();
        assert_eq!(local.version, 6);
    }

    #[test]
    fn import_refuses_content_that_does_not_match_its_hash() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let expected = sha256_hex(b"right");
        assert_eq!(
            store.import_blob(&expected, b"wrong").unwrap_err().kind,
            VfsErrorKind::Corrupt
        );
        assert!(!store.has_blob(&expected, 5));
        store.import_blob(&expected, b"right").unwrap();
        assert!(store.has_blob(&expected, 5));
    }

    #[test]
    fn damaged_local_copy_is_never_served() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let hash = store.put_blob(b"payload").unwrap();
        fs::write(store.blob_path(&hash).unwrap(), b"tampered").unwrap();
        assert_eq!(
            store.read_blob(&hash).unwrap_err().kind,
            VfsErrorKind::Corrupt
        );
        assert!(!store.blob_present(&hash));
    }

    #[test]
    fn verify_blob_streams_the_hash_and_drops_a_damaged_copy() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let data: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        let hash = store.put_blob(&data).unwrap();
        store.verify_blob(&hash).unwrap();
        fs::write(store.blob_path(&hash).unwrap(), &data[1..]).unwrap();
        assert_eq!(
            store.verify_blob(&hash).unwrap_err().kind,
            VfsErrorKind::Corrupt
        );
        assert!(!store.blob_present(&hash));
        assert_eq!(
            store.verify_blob(&hash).unwrap_err().kind,
            VfsErrorKind::NotLocal
        );
    }

    #[test]
    fn children_are_one_level_and_a_prefix_does_not_reach_a_longer_name() {
        let mut index = VfsIndex::default();
        let sha = "a".repeat(64);
        for path in ["a/hello.txt", "a/sub/two.md", "a2/other.md"] {
            index
                .entries
                .insert(path.into(), entry(path, &sha, "SHA256:me"));
        }
        let children = index.children("a/");
        assert_eq!(children.dirs, vec!["sub"]);
        let files: Vec<&str> = children.files.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(files, vec!["a/hello.txt"]);
        assert!(index.children("a").dirs.is_empty(), "a is not a directory");
        assert!(index.children("a").files.is_empty());
    }

    #[test]
    fn a_tombstone_is_not_a_child_and_still_counts_for_conflicts() {
        let mut index = VfsIndex::default();
        let sha = "b".repeat(64);
        let mut gone = entry("a/gone", &sha, "SHA256:me");
        gone.deleted = true;
        gone.conflicts.push(rules::VfsConflict {
            sha256: sha.clone(),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "SHA256:them".into(),
            deleted: false,
            mtime: 0,
            vv: Default::default(),
        });
        index.entries.insert("a/gone".into(), gone);
        assert!(index.children("a/").files.is_empty());
        let conflicts: Vec<&str> = index
            .conflicts("a")
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(conflicts, vec!["a/gone"]);
    }

    #[test]
    fn under_stops_at_components_and_accepts_the_prefix_itself() {
        assert!(under("", "anything"));
        assert!(under("a", "a"));
        assert!(under("a", "a/x"));
        assert!(under("a/", "a/x"));
        assert!(under("a/", "a/sub/x"));
        assert!(!under("a", "a2/x"));
        assert!(!under("a/", "a2/x"));
        assert!(!under("a/", "a"), "a/ names the directory, not the file a");
    }

    #[test]
    fn children_sort_and_name_each_directory_once() {
        let mut index = VfsIndex::default();
        let sha = "c".repeat(64);
        for path in ["a/zeta.txt", "a/alpha.txt", "a/two/b", "a/one/c", "a/two/d"] {
            index
                .entries
                .insert(path.into(), entry(path, &sha, "SHA256:me"));
        }
        let children = index.children("a/");
        assert_eq!(children.dirs, vec!["one", "two"]);
        let files: Vec<&str> = children.files.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(files, vec!["a/alpha.txt", "a/zeta.txt"]);
    }

    #[test]
    fn sorting_and_deduplication_are_their_own_rules() {
        let (last, first) = (
            entry("x/z", &"d".repeat(64), "SHA256:me"),
            entry("x/a", &"e".repeat(64), "SHA256:me"),
        );
        let mut children = Children {
            dirs: vec!["z".into(), "a".into()],
            files: vec![&last, &first],
        };
        sort_children(&mut children);
        assert_eq!(children.dirs, vec!["a", "z"]);
        assert_eq!(
            children
                .files
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["x/a", "x/z"]
        );
        let mut dirs = Vec::new();
        push_dir(&mut dirs, "a");
        push_dir(&mut dirs, "a");
        assert_eq!(dirs, vec!["a"]);
    }

    #[test]
    fn range_reads_and_listing() {
        let scratch = Scratch::new();
        let store = scratch.store();
        store.put("d/one", b"0123456789", 1, "SHA256:me").unwrap();
        store.put("d/two", b"2", 1, "SHA256:me").unwrap();
        store.put("e/three", b"3", 1, "SHA256:me").unwrap();
        let index = store.load_index().unwrap();
        let listed: Vec<&str> = index.list("d/").iter().map(|e| e.path.as_str()).collect();
        assert_eq!(listed, vec!["d/one", "d/two"]);
        let hash = &index.live("d/one").unwrap().sha256;
        assert_eq!(store.read_blob_range(hash, 3, 4).unwrap(), b"3456");
        assert_eq!(store.read_blob_range(hash, 20, 4).unwrap(), b"");
    }

    #[test]
    fn garbage_collection_keeps_referenced_blobs() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let old = store.put("a", b"old", 1, "SHA256:me").unwrap();
        let new = store.put("a", b"new", 1, "SHA256:me").unwrap();
        assert_eq!(store.collect_garbage().unwrap(), 0, "fresh blobs are kept");
        assert!(store.has_blob(&old.sha256, old.size));
        assert_eq!(
            store
                .collect_garbage_older_than(std::time::Duration::ZERO)
                .unwrap(),
            1
        );
        assert!(!store.blob_present(&old.sha256));
        assert!(store.has_blob(&new.sha256, new.size));
    }

    #[test]
    fn only_marked_stand_ins_are_trimmed_and_resolve_unmarks() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let cached = store.put_blob(b"read cache").unwrap();
        assert!(!store.trim_stand_in(&cached).unwrap());
        assert!(store.blob_present(&cached));

        let stand_in = store.put_blob(b"repair copy").unwrap();
        store.mark_stand_in(&stand_in).unwrap();
        assert_eq!(store.stand_ins().unwrap(), vec![stand_in.clone()]);
        store.keep_blob(&stand_in).unwrap();
        assert!(store.stand_ins().unwrap().is_empty());
        assert!(!store.trim_stand_in(&stand_in).unwrap());

        store.mark_stand_in(&stand_in).unwrap();
        assert!(store.trim_stand_in(&stand_in).unwrap());
        assert!(!store.blob_present(&stand_in));
        assert!(store.stand_ins().unwrap().is_empty());

        // Blob GC drops the mark with the blob.
        let garbage = store.put_blob(b"unreferenced").unwrap();
        store.mark_stand_in(&garbage).unwrap();
        store
            .collect_garbage_older_than(std::time::Duration::ZERO)
            .unwrap();
        assert!(store.stand_ins().unwrap().is_empty());
    }

    #[test]
    fn settings_default_and_uri_cluster_check() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(store.settings().unwrap(), VfsSettings::default());
        store
            .save_settings(&VfsSettings {
                cluster_name: "home".into(),
                default_replicas: 2,
                tombstone_days: 7,
                stale_days: 30,
            })
            .unwrap();
        assert!(store.parse_uri("remuda://home/a").is_ok());
        assert!(store.parse_uri("remuda:///a").is_ok());
        assert_eq!(
            store.parse_uri("remuda://work/a").unwrap_err().kind,
            VfsErrorKind::WrongCluster
        );
        assert_eq!(
            store.parse_uri("/tmp/a").unwrap_err().kind,
            VfsErrorKind::BadUri
        );
    }

    #[test]
    fn digest_tracks_content() {
        let mut left = VfsIndex::default();
        let mut right = VfsIndex::default();
        assert_eq!(left.digest(), right.digest());
        let entry = VfsEntry {
            path: "p".into(),
            sha256: "b".repeat(64),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "w".into(),
            deleted: false,
            mtime: 0,
            vv: Default::default(),
            conflicts: Vec::new(),
        };
        left.merge(entry.clone());
        assert_ne!(left.digest(), right.digest());
        right.merge(entry);
        assert_eq!(left.digest(), right.digest());
    }

    #[test]
    fn a_copy_of_the_wrong_size_is_not_a_copy_and_repair_replaces_it() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let entry = store.put("a", b"whole content", 1, "SHA256:me").unwrap();
        assert!(store.has_blob(&entry.sha256, entry.size));
        assert!(!store.has_blob(&entry.sha256, entry.size + 1));
        let path = store.blob_path(&entry.sha256).unwrap();
        fs::write(&path, b"whole").unwrap();
        assert!(store.blob_present(&entry.sha256));
        assert!(!store.has_blob(&entry.sha256, entry.size));
        // The pulled copy replaces the torn file instead of being skipped.
        store.import_blob(&entry.sha256, b"whole content").unwrap();
        assert!(store.has_blob(&entry.sha256, entry.size));
        assert_eq!(store.read_blob(&entry.sha256).unwrap(), b"whole content");
    }

    fn peer_entry(path: String, deleted: bool) -> VfsEntry {
        VfsEntry {
            path,
            sha256: "a".repeat(64),
            size: 1,
            replicas: 1,
            version: 1,
            writer: "SHA256:peer".into(),
            deleted,
            mtime: 0,
            vv: Default::default(),
            conflicts: Vec::new(),
        }
    }

    #[test]
    fn tombstones_do_not_take_file_slots() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let files: Vec<VfsEntry> = (0..MAX_ENTRIES)
            .map(|n| peer_entry(format!("f/{n}"), false))
            .collect();
        assert_eq!(store.merge_entries(files).unwrap().len(), MAX_ENTRIES);
        assert_eq!(
            store.put("new", b"x", 1, "SHA256:me").unwrap_err().kind,
            VfsErrorKind::TooLarge
        );
        // A peer's tombstone for a path we never saw still merges.
        let tomb = peer_entry("gone/elsewhere".into(), true);
        assert_eq!(store.merge_entries(vec![tomb]).unwrap().len(), 1);
        // Deleting a file frees its file slot even though the tombstone stays.
        store.delete("f/0", "SHA256:me").unwrap();
        store.put("new", b"x", 1, "SHA256:me").unwrap();
        let counts = store.load_index().unwrap().counts();
        assert_eq!(
            counts,
            IndexCounts {
                live: MAX_ENTRIES,
                total: MAX_ENTRIES + 2
            }
        );
        // Bringing back a deleted path needs a file slot again.
        assert_eq!(
            store.put("f/0", b"y", 1, "SHA256:me").unwrap_err().kind,
            VfsErrorKind::TooLarge
        );
    }

    #[test]
    fn the_whole_index_is_still_bounded() {
        let mut index = VfsIndex::default();
        let mut counts = IndexCounts {
            live: 0,
            total: MAX_INDEX_ENTRIES,
        };
        assert_eq!(
            index.merge_capped(peer_entry("t".into(), true), &mut counts),
            CappedMerge::Full
        );
        // Replacing an existing entry adds nothing, so it is always allowed.
        index
            .entries
            .insert("old".into(), peer_entry("old".into(), false));
        counts.live = 1;
        let mut newer = peer_entry("old".into(), true);
        newer.version = 2;
        assert_eq!(index.merge_capped(newer, &mut counts), CappedMerge::Changed);
        assert_eq!(counts.live, 0);
    }

    #[test]
    fn a_full_index_reports_what_it_skipped() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let files: Vec<VfsEntry> = (0..MAX_ENTRIES)
            .map(|n| peer_entry(format!("f/{n}"), false))
            .collect();
        store.merge_entries(files).unwrap();
        let mut update = peer_entry("f/1".into(), false);
        update.version = 9;
        let report = store
            .merge_entries_report(vec![
                peer_entry("late/a".into(), false),
                update.clone(),
                peer_entry("late/b".into(), false),
            ])
            .unwrap();
        assert_eq!(report.changed, vec![update]);
        assert_eq!(report.skipped_full, 2);
        let message = full_index_message(&report);
        assert!(
            message.contains("skipped 2 newer peer entries"),
            "{message}"
        );
        assert!(message.contains("10000 of 10000 files"), "{message}");
        assert!(full_log_due(1_000_000));
        assert!(!full_log_due(1_000_000 + FULL_LOG_INTERVAL_SECS - 1));
        assert!(full_log_due(1_000_000 + FULL_LOG_INTERVAL_SECS));
        // An entry this node already has is not a skip.
        let report = store
            .merge_entries_report(vec![peer_entry("f/2".into(), false)])
            .unwrap();
        assert_eq!(report.skipped_full, 0);
    }

    #[test]
    fn oversized_content_is_refused() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let big = vec![0u8; MAX_BLOB_BYTES as usize + 1];
        assert_eq!(
            store.put("big", &big, 1, "SHA256:me").unwrap_err().kind,
            VfsErrorKind::TooLarge
        );
    }

    fn concurrent(store: &VfsStore) -> VfsEntry {
        store.put("same.txt", b"base", 1, "SHA256:a").unwrap();
        let base = store.load_index().unwrap().entries["same.txt"].clone();
        let other = VfsEntry {
            sha256: store.put_blob(b"theirs").unwrap(),
            size: 6,
            version: base.version + 5,
            writer: "SHA256:b".into(),
            vv: VfsEntry::next_vv(Some(&base), "SHA256:b"),
            ..base.clone()
        };
        store.put("same.txt", b"mine", 1, "SHA256:a").unwrap();
        store.merge_entries(vec![other]).unwrap();
        store.load_index().unwrap().entries["same.txt"].clone()
    }

    #[test]
    fn a_kept_conflict_keeps_its_blob_until_a_later_write_resolves_it() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let merged = concurrent(&store);
        assert_eq!(merged.writer, "SHA256:b");
        assert_eq!(merged.conflicts.len(), 1);
        let mine = merged.conflicts[0].sha256.clone();
        assert_eq!(store.read_blob(&mine).unwrap(), b"mine");
        store
            .collect_garbage_older_than(std::time::Duration::ZERO)
            .unwrap();
        assert!(store.blob_present(&mine), "GC removed a conflict's content");
        store.put("same.txt", b"settled", 1, "SHA256:a").unwrap();
        assert!(store.load_index().unwrap().entries["same.txt"]
            .conflicts
            .is_empty());
        store
            .collect_garbage_older_than(std::time::Duration::ZERO)
            .unwrap();
        assert!(!store.blob_present(&mine));
    }

    #[test]
    fn vectors_and_conflicts_leave_the_digest_as_older_nodes_compute_it() {
        let scratch = Scratch::new();
        let store = scratch.store();
        concurrent(&store);
        let index = store.load_index().unwrap();
        let mut older = index.clone();
        for entry in older.entries.values_mut() {
            entry.vv.clear();
            entry.conflicts.clear();
        }
        assert_eq!(index.digest(), older.digest());
    }

    #[test]
    fn entries_without_conflicts_keep_the_older_wire_shape() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let plain = peer_entry("plain".into(), false);
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("vv").is_none() && json.get("conflicts").is_none());
        // An older node reads a newer entry and drops what it does not know.
        #[derive(serde::Deserialize)]
        struct Older {
            version: u64,
        }
        let merged = concurrent(&store);
        let newer = serde_json::to_string(&merged).unwrap();
        assert!(newer.contains("\"conflicts\""));
        let older: Older = serde_json::from_str(&newer).unwrap();
        assert_eq!(older.version, merged.version);
    }
    #[test]
    fn settling_a_conflict_writes_the_kept_side_again_and_clears_the_rest() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let merged = concurrent(&store);
        let lost = merged.conflicts[0].clone();
        assert_eq!(
            store
                .settle_conflict("same.txt", Some(lost.version + 100), "SHA256:a")
                .unwrap_err()
                .kind,
            VfsErrorKind::NotFound
        );
        let kept = store
            .settle_conflict("same.txt", Some(lost.version), "SHA256:a")
            .unwrap();
        assert_eq!(
            (kept.sha256.as_str(), kept.writer.as_str()),
            (lost.sha256.as_str(), "SHA256:a")
        );
        assert!(kept.version > merged.version);
        let stored = store.load_index().unwrap().entries["same.txt"].clone();
        assert!(stored.conflicts.is_empty());
        assert_eq!(store.read_blob(&stored.sha256).unwrap(), b"mine");
        assert_eq!(
            store
                .settle_conflict("same.txt", None, "SHA256:a")
                .unwrap_err()
                .kind,
            VfsErrorKind::NotFound,
            "nothing left to settle"
        );
    }

    #[test]
    fn keeping_the_winner_keeps_its_content() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let merged = concurrent(&store);
        let kept = store.settle_conflict("same.txt", None, "SHA256:a").unwrap();
        assert_eq!(kept.sha256, merged.sha256);
        assert!(store.load_index().unwrap().entries["same.txt"]
            .conflicts
            .is_empty());
    }
}
