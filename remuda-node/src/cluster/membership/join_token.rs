//! Hash-only, single-use join tokens with persistent expiry.

use crate::cluster::identity::encoding;
use crate::cluster::operator::grant::{
    OperatorGrantPermission, OperatorGrantUpdate, MAX_OPERATOR_READ_LEASE_SECONDS,
};
use crate::cluster::storage;
use remuda_core::WallClock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use zeroize::Zeroizing;

const TOKEN_FILE: &str = "join_tokens.json";
pub(super) const PAIRING_RECEIPTS_FILE: &str = "browser_pairing_receipts.json";
const MAX_PAIRING_RECEIPTS: usize = 40;
const TOKEN_LIFETIME_SECONDS: u64 = 10 * 60;
const MAX_OUTSTANDING_TOKENS: usize = 16;
const MAX_TOKEN_FILE_SIZE: usize = 8 * 1024;
const JOIN_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const TERMINAL_INPUT_GRANT: u8 = 1;
const OWNER_WORKSPACE_GRANT: u8 = 2;
const REVOKED_OWNER: u8 = 3;
const NOISE_PATTERN: &str = "Noise_NN_25519_ChaChaPoly_SHA256";
const MAX_OPERATOR_ENROLLMENT_SIZE: u64 = 512;
const OPERATOR_RENEWAL_AGE_SECONDS: u64 = MAX_OPERATOR_READ_LEASE_SECONDS / 2;

/// A newly minted bearer token. Keep `token` secret; the state file stores only its hash.
pub struct MintedJoinToken {
    pub token: Zeroizing<String>,
    pub expires_at_unix_seconds: u64,
}

/// Persistent token state rooted in the local cluster directory.
pub struct JoinTokenStore {
    directory: PathBuf,
    clock: Arc<dyn WallClock>,
    cache: Mutex<TokenCache>,
}

/// Local observation of one owner invitation without retaining its bearer token.
#[derive(Clone)]
pub struct BrowserPairingReceipt {
    directory: PathBuf,
    hash: String,
}

impl BrowserPairingReceipt {
    pub fn open(token: &str) -> io::Result<Self> {
        Self::at(storage::cluster_state_dir()?.join("cluster"), token)
    }

    fn at(directory: PathBuf, token: &str) -> io::Result<Self> {
        Ok(Self {
            directory,
            hash: owner_token_hash(token)?,
        })
    }

    pub fn accepted(&self) -> io::Result<bool> {
        let now = crate::SystemWallClock::new().unix_seconds();
        self.accepted_at(now)
    }

    fn accepted_at(&self, now: u64) -> io::Result<bool> {
        Ok(load_pairing_receipts(&self.directory)?
            .iter()
            .any(|record| {
                record.expires_at_unix_seconds > now && hashes_equal(&record.hash, &self.hash)
            }))
    }
}

#[derive(Default)]
struct TokenCache {
    expires_at: HashMap<String, u64>,
    last_observed_unix_seconds: u64,
    file_stamp: Option<TokenFileStamp>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TokenFileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TokenState {
    version: u8,
    last_observed_unix_seconds: u64,
    tokens: Vec<TokenRecord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TokenRecord {
    hash: String,
    expires_at_unix_seconds: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OperatorEnrollment {
    client_key: [u8; 32],
    standby_fingerprint: String,
    #[serde(default)]
    grant: Option<OperatorGrantUpdate>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    terminal: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    documents: bool,
}

impl JoinTokenStore {
    /// Open token state in the local initialized cluster directory.
    pub fn open(clock: Arc<dyn WallClock>) -> io::Result<Self> {
        Self::open_at(&storage::cluster_state_dir()?.join("cluster"), clock)
    }

    /// Open token state in an existing private cluster directory.
    pub fn open_at(directory: &Path, clock: Arc<dyn WallClock>) -> io::Result<Self> {
        {
            storage::verify_directory(directory)?;
            Ok(Self {
                directory: directory.to_path_buf(),
                clock,
                cache: Mutex::new(TokenCache::default()),
            })
        }
    }

    /// Mint a 256-bit token, storing only its SHA-256 digest and 10-minute expiry.
    pub fn mint(&self) -> io::Result<MintedJoinToken> {
        self.mint_with_hash(token_hash)
    }

    pub(crate) fn mint_client(&self) -> io::Result<MintedJoinToken> {
        self.mint_with_hash(client_terminal_token_hash)
    }

    pub(crate) fn mint_owner(&self) -> io::Result<MintedJoinToken> {
        crate::cluster::operator::inbox::provision_owner_mailbox(&self.directory)?;
        self.mint_with_hash(owner_token_hash)
    }

    /// Mint a single-use operator invitation bound to the selected standby.
    pub fn mint_operator(&self, standby_fingerprint: &str) -> io::Result<MintedJoinToken> {
        validate_standby_fingerprint(standby_fingerprint)?;
        self.mint_with_hash(|token| operator_token_hash(token, standby_fingerprint, false, false))
    }

    pub fn mint_terminal_operator(&self, standby_fingerprint: &str) -> io::Result<MintedJoinToken> {
        validate_standby_fingerprint(standby_fingerprint)?;
        self.mint_with_hash(|token| operator_token_hash(token, standby_fingerprint, true, false))
    }

    pub fn mint_documents_operator(
        &self,
        standby_fingerprint: &str,
        terminal: bool,
    ) -> io::Result<MintedJoinToken> {
        validate_standby_fingerprint(standby_fingerprint)?;
        self.mint_with_hash(|token| operator_token_hash(token, standby_fingerprint, terminal, true))
    }

    fn mint_with_hash(
        &self,
        hash_token: impl FnOnce(&str) -> io::Result<String>,
    ) -> io::Result<MintedJoinToken> {
        {
            let _guard = storage::StateLock::acquire(&self.directory)?;
            let now = self.clock.unix_seconds();
            let mut state = load_state(&self.directory, now)?;
            state.observe(now);
            save_state(&self.directory, &state)?;
            self.refresh_cache(&state);
            if state.tokens.len() >= MAX_OUTSTANDING_TOKENS {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "cannot mint join token: 16 outstanding tokens is the limit",
                ));
            }
            let expires_at_unix_seconds = now
                .checked_add(TOKEN_LIFETIME_SECONDS)
                .ok_or_else(|| io::Error::other("join token expiry is out of range"))?;
            let token = random_token()?;
            let hash = hash_token(&token)?;
            state.tokens.push(TokenRecord {
                hash,
                expires_at_unix_seconds,
            });
            save_state(&self.directory, &state)?;
            self.refresh_cache(&state);
            Ok(MintedJoinToken {
                token,
                expires_at_unix_seconds,
            })
        }
    }

    /// Verify and durably consume a token; all later uses are refused.
    pub fn verify_and_consume(&self, token: &str) -> io::Result<()> {
        self.verify_consume_with(token, || Ok(()))
    }

    /// Persist token consumption before admission while holding the state lock.
    /// If admission refuses, restore the token before releasing the lock.
    pub fn verify_consume_with<T>(
        &self,
        token: &str,
        admit: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        self.consume_hash(token_hash(token)?, admit)
    }

    pub(crate) fn consume_client_with<T>(
        &self,
        token: &str,
        admit: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        self.consume_hash(client_terminal_token_hash(token)?, admit)
    }

    /// Bind a redeemed invitation and its issuer-selected permissions to the authenticated key.
    pub(crate) fn pair_client(&self, token: &str, peer_key: &[u8]) -> io::Result<()> {
        if peer_key.len() != 32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid client public key",
            ));
        }
        let owner_hash = owner_token_hash(token)?;
        let owner = self.consume_hash(owner_hash.clone(), || {
            self.write_client_grant(peer_key, Some(OWNER_WORKSPACE_GRANT))?;
            if let Err(error) = self.record_browser_pairing(owner_hash) {
                // The grant and token consumption are already committed.
                eprintln!("remuda: could not record Browser pairing confirmation: {error}");
            }
            Ok(())
        });
        let terminal = match owner {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => self
                .consume_client_with(token, || {
                    self.write_client_grant(peer_key, Some(TERMINAL_INPUT_GRANT))
                }),
            result => return result,
        };
        match terminal {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => self
                .consume_hash(client_token_hash(token)?, || {
                    self.write_client_grant(peer_key, None)
                }),
            result => result,
        }
    }

    // Called within the same cluster state lock as grant admission.
    fn record_browser_pairing(&self, hash: String) -> io::Result<()> {
        let now = self.clock.unix_seconds();
        let mut receipts = load_pairing_receipts(&self.directory)?;
        receipts.retain(|record| record.expires_at_unix_seconds > now);
        if receipts.len() == MAX_PAIRING_RECEIPTS {
            receipts.remove(0);
        }
        receipts.push(TokenRecord {
            hash,
            expires_at_unix_seconds: now.saturating_add(TOKEN_LIFETIME_SECONDS),
        });
        let data = serde_json::to_vec(&receipts).map_err(io::Error::other)?;
        storage::atomic_write(&self.directory.join(PAIRING_RECEIPTS_FILE), &data)
    }

    pub(crate) fn client_is_paired(&self, peer_key: &[u8]) -> bool {
        matches!(
            self.client_grant(peer_key),
            Some(0 | TERMINAL_INPUT_GRANT | OWNER_WORKSPACE_GRANT)
        )
    }

    pub(crate) fn client_may_send_terminal_input(&self, peer_key: &[u8]) -> bool {
        matches!(
            self.client_grant(peer_key),
            Some(TERMINAL_INPUT_GRANT | OWNER_WORKSPACE_GRANT)
        )
    }

    pub(in crate::cluster) fn client_owns_workspace(&self, peer_key: &[u8]) -> bool {
        self.client_grant(peer_key) == Some(OWNER_WORKSPACE_GRANT)
    }

    pub(in crate::cluster) fn revoke_owner(&self, peer_key: &[u8]) -> io::Result<bool> {
        let _guard = storage::StateLock::acquire(&self.directory)?;
        match self.client_grant(peer_key) {
            Some(REVOKED_OWNER) => Ok(true),
            Some(OWNER_WORKSPACE_GRANT) => {
                let mut record = peer_key.to_vec();
                record.push(REVOKED_OWNER);
                storage::atomic_write(&self.client_path(peer_key)?, &record)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Enroll an authenticated client for operator read access. This does not
    /// change legacy pairing and does not install a grant on the standby.
    pub fn pair_operator(
        &self,
        token: &str,
        standby_fingerprint: &str,
        peer_key: &[u8],
    ) -> io::Result<()> {
        let client_key = operator_client_key(peer_key)?;
        let enroll = |hash, terminal, documents| {
            self.consume_hash(hash, || {
                let mut record = self.operator_enrollment(peer_key)?.unwrap_or_else(|| OperatorEnrollment {
                    client_key,
                    standby_fingerprint: standby_fingerprint.to_owned(),
                    grant: None,
                    terminal,
                    documents,
                });
                if matches!(record.grant, Some(update) if update.permission == OperatorGrantPermission::Revoked) {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "operator key was revoked"));
                }
                if record.standby_fingerprint != standby_fingerprint {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "operator is already enrolled with a different standby",
                    ));
                }
                if (record.terminal && !terminal) || (record.documents && !documents) {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "operator invitation omits an existing permission"));
                }
                record.terminal = terminal;
                record.documents = documents;
                self.save_operator_enrollment(peer_key, &record)
            })
        };
        // Preserve the original reader and terminal invitation domains.
        for (terminal, documents) in [(false, false), (true, false), (false, true), (true, true)] {
            let hash = operator_token_hash(token, standby_fingerprint, terminal, documents)?;
            if self.may_hold(&hash)? {
                return enroll(hash, terminal, documents);
            }
        }
        Err(refused_token())
    }

    pub(crate) fn operator_may_send_terminal_input(&self, peer_key: &[u8]) -> bool {
        self.operator_permissions(peer_key, |record| record.terminal)
    }

    pub(crate) fn operator_may_read_documents(&self, peer_key: &[u8]) -> bool {
        self.operator_permissions(peer_key, |record| record.documents)
    }

    fn operator_permissions(
        &self,
        peer_key: &[u8],
        permits: impl FnOnce(OperatorEnrollment) -> bool,
    ) -> bool {
        self.operator_enrollment(peer_key).ok().flatten().is_some_and(|record| {
            !matches!(record.grant, Some(update) if update.permission == OperatorGrantPermission::Revoked)
                && permits(record)
        })
    }

    /// Recover the standby for this authenticated key after a lost pairing
    /// reply. The record identifies the enrollment and implies no standby ACK.
    pub fn operator_standby(&self, peer_key: &[u8]) -> io::Result<Option<String>> {
        Ok(self.operator_enrollment(peer_key)?.and_then(|record| {
            (!matches!(record.grant, Some(update) if update.permission == OperatorGrantPermission::Revoked))
                .then_some(record.standby_fingerprint)
        }))
    }

    /// Persist a read grant before returning it to the caller for network delivery.
    /// During the first half of the lease, retries reuse the exact update and revision.
    pub fn prepare_operator_read_grant(
        &self,
        peer_key: &[u8],
    ) -> io::Result<Option<(String, OperatorGrantUpdate)>> {
        let _guard = storage::lock_with_deadline(&self.directory, JOIN_LOCK_WAIT)?;
        let Some(mut record) = self.operator_enrollment(peer_key)? else {
            return Ok(None);
        };
        let now = self.clock.unix_seconds();
        if let Some(update) = record.grant {
            match update.permission {
                OperatorGrantPermission::Revoked => return Ok(None),
                OperatorGrantPermission::Read { issued_at, .. }
                | OperatorGrantPermission::Terminal { issued_at, .. }
                | OperatorGrantPermission::Documents { issued_at, .. } => {
                    let age = now.checked_sub(issued_at).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "operator grant clock moved backwards",
                        )
                    })?;
                    if age < OPERATOR_RENEWAL_AGE_SECONDS
                        && record.terminal == update.permission.allows_terminal_input()
                        && record.documents == update.permission.allows_documents()
                    {
                        return Ok(Some((record.standby_fingerprint, update)));
                    }
                }
            }
        }
        let expires_at = now
            .checked_add(MAX_OPERATOR_READ_LEASE_SECONDS)
            .ok_or_else(|| io::Error::other("operator grant expiry is out of range"))?;
        let permission = if record.documents {
            OperatorGrantPermission::Documents {
                issued_at: now,
                expires_at,
                terminal: record.terminal,
            }
        } else if record.terminal {
            OperatorGrantPermission::Terminal {
                issued_at: now,
                expires_at,
            }
        } else {
            OperatorGrantPermission::Read {
                issued_at: now,
                expires_at,
            }
        };
        let update = OperatorGrantUpdate {
            revision: next_operator_revision(record.grant)?,
            permission,
        };
        record.grant = Some(update);
        self.save_operator_enrollment(peer_key, &record)?;
        Ok(Some((record.standby_fingerprint, update)))
    }

    /// Persist a tombstone before returning it for delivery to the standby.
    /// Repeated revocations return the same tombstone.
    pub fn revoke_operator(
        &self,
        peer_key: &[u8],
    ) -> io::Result<Option<(String, OperatorGrantUpdate)>> {
        let _guard = storage::lock_with_deadline(&self.directory, JOIN_LOCK_WAIT)?;
        let Some(mut record) = self.operator_enrollment(peer_key)? else {
            return Ok(None);
        };
        if let Some(update) = record.grant {
            if update.permission == OperatorGrantPermission::Revoked {
                return Ok(Some((record.standby_fingerprint, update)));
            }
        }
        let update = OperatorGrantUpdate {
            revision: next_operator_revision(record.grant)?,
            permission: OperatorGrantPermission::Revoked,
        };
        record.grant = Some(update);
        self.save_operator_enrollment(peer_key, &record)?;
        Ok(Some((record.standby_fingerprint, update)))
    }

    fn operator_enrollment(&self, peer_key: &[u8]) -> io::Result<Option<OperatorEnrollment>> {
        let client_key = operator_client_key(peer_key)?;
        let path = self.operator_path(peer_key)?;
        match storage::check_existing_private_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = std::fs::File::open(&path)?;
        storage::check_private_file(&file, "operator enrollment", &path)?;
        let mut bytes = Vec::new();
        file.take(MAX_OPERATOR_ENROLLMENT_SIZE + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_OPERATOR_ENROLLMENT_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "operator enrollment exceeds its size limit",
            ));
        }
        let record: OperatorEnrollment =
            serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if record.client_key != client_key {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "operator enrollment belongs to a different key",
            ));
        }
        validate_standby_fingerprint(&record.standby_fingerprint)?;
        Ok(Some(record))
    }

    fn save_operator_enrollment(
        &self,
        peer_key: &[u8],
        record: &OperatorEnrollment,
    ) -> io::Result<()> {
        storage::atomic_write(&self.operator_path(peer_key)?, &serde_json::to_vec(record)?)
    }

    fn operator_path(&self, peer_key: &[u8]) -> io::Result<PathBuf> {
        Ok(self.client_path(peer_key)?.with_extension("operator"))
    }

    fn write_client_grant(&self, peer_key: &[u8], permission: Option<u8>) -> io::Result<()> {
        let previous = self.client_grant(peer_key).unwrap_or_default();
        if previous == REVOKED_OWNER {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "owner device was revoked",
            ));
        }
        if previous > permission.unwrap_or_default() {
            return Ok(());
        }
        let mut record = peer_key.to_vec();
        record.extend(permission);
        storage::atomic_write(&self.client_path(peer_key)?, &record)
    }

    fn client_grant(&self, peer_key: &[u8]) -> Option<u8> {
        let key = self
            .client_path(peer_key)
            .and_then(|path| {
                storage::check_existing_private_file(&path)?;
                let mut key = Vec::new();
                std::fs::File::open(path)?.take(34).read_to_end(&mut key)?;
                Ok(key)
            })
            .ok()?;
        if peer_key.len() != 32 || !key.starts_with(peer_key) {
            return None;
        }
        match &key[32..] {
            [] => Some(0),
            [permission @ (TERMINAL_INPUT_GRANT | OWNER_WORKSPACE_GRANT | REVOKED_OWNER)] => {
                Some(*permission)
            }
            _ => None,
        }
    }

    fn client_path(&self, peer_key: &[u8]) -> io::Result<PathBuf> {
        let issuer = crate::cluster::identity::load_identity_at(&self.directory)?;
        let key_hash = hash_bytes(encoding::encode_base64(peer_key).as_bytes())?
            .replace('/', "_")
            .replace('+', "-");
        let issuer_hash = hash_bytes(&issuer.static_pubkey)?
            .replace('/', "_")
            .replace('+', "-");
        Ok(self
            .directory
            .join(format!("client-{issuer_hash}-{key_hash}.key")))
    }

    fn consume_hash<T>(
        &self,
        hash: String,
        admit: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        if !self.may_hold(&hash)? {
            return Err(refused_token());
        }
        let _guard = storage::lock_with_deadline(&self.directory, JOIN_LOCK_WAIT)?;
        let now = self.clock.unix_seconds();
        let mut state = load_state(&self.directory, now)?;
        state.observe(now);
        self.refresh_cache(&state);
        let position = state.tokens.iter().position(|record| {
            record.expires_at_unix_seconds > now && hashes_equal(&record.hash, &hash)
        });
        let Some(position) = position else {
            // Do not let invalid-token traffic rewrite the persistent file.
            return Err(refused_token());
        };
        let consumed = state.tokens.remove(position);
        save_state(&self.directory, &state)?;
        self.refresh_cache(&state);
        match admit() {
            Ok(result) => Ok(result),
            Err(admission_error) => {
                state.tokens.push(consumed);
                if let Err(restore_error) = save_state(&self.directory, &state) {
                    return Err(io::Error::other(format!(
                        "join admission failed ({}); token restoration failed ({restore_error})",
                        admission_error
                    )));
                }
                self.refresh_cache(&state);
                Err(admission_error)
            }
        }
    }

    /// Persist a periodic wall-clock observation so serving closes token expiry
    /// state promptly after a system clock rollback.
    pub fn observe(&self) -> io::Result<()> {
        let _guard = storage::StateLock::acquire(&self.directory)?;
        let now = self.clock.unix_seconds();
        let mut state = load_state(&self.directory, now)?;
        state.observe(now);
        save_state(&self.directory, &state)?;
        self.refresh_cache(&state);
        Ok(())
    }

    /// Check the in-memory token copy before waiting for durable state access.
    /// A cache miss refreshes from the atomic token file without taking the lock.
    pub fn may_hold(&self, hash: &str) -> io::Result<bool> {
        let now = self.clock.unix_seconds();
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| io::Error::other("join token cache is unavailable"))?;
        observe_cache(&mut cache, now);
        if cache.expires_at.contains_key(hash) {
            return Ok(true);
        }

        for _ in 0..3 {
            let before = token_file_stamp(&self.directory)?;
            if cache.file_stamp == before {
                return Ok(false);
            }
            let mut state = load_state(&self.directory, now)?;
            state.observe(now);
            let after = token_file_stamp(&self.directory)?;
            if before != after {
                continue;
            }
            cache.replace(&state, after);
            return Ok(cache.expires_at.contains_key(hash));
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "join token state changed while refreshing",
        ))
    }

    fn refresh_cache(&self, state: &TokenState) {
        let stamp = token_file_stamp(&self.directory).ok().flatten();
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.replace(state, stamp);
    }
}

impl TokenCache {
    fn replace(&mut self, state: &TokenState, stamp: Option<TokenFileStamp>) {
        self.expires_at = state
            .tokens
            .iter()
            .map(|record| (record.hash.clone(), record.expires_at_unix_seconds))
            .collect();
        self.last_observed_unix_seconds = state.last_observed_unix_seconds;
        self.file_stamp = stamp;
    }
}

fn observe_cache(cache: &mut TokenCache, now: u64) {
    if now < cache.last_observed_unix_seconds {
        cache.expires_at.clear();
    } else {
        cache.expires_at.retain(|_, expires_at| *expires_at > now);
    }
    cache.last_observed_unix_seconds = now;
}

/// Remove all outstanding invite tokens while the caller holds the cluster lock.
pub(in crate::cluster) fn clear_at(directory: &Path) -> io::Result<()> {
    use std::fs;

    storage::verify_directory(directory)?;
    let path = directory.join(TOKEN_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is a symlink; refusing", path.display()),
        )),
        Ok(metadata) if metadata.file_type().is_file() => fs::remove_file(path),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "join token state must be a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

impl TokenState {
    fn new(now: u64) -> Self {
        Self {
            version: 1,
            last_observed_unix_seconds: now,
            tokens: Vec::new(),
        }
    }

    fn observe(&mut self, now: u64) {
        if now < self.last_observed_unix_seconds {
            self.tokens.clear();
        } else {
            self.tokens
                .retain(|record| record.expires_at_unix_seconds > now);
        }
        self.last_observed_unix_seconds = now;
    }
}

fn load_pairing_receipts(directory: &Path) -> io::Result<Vec<TokenRecord>> {
    let file = directory.join(PAIRING_RECEIPTS_FILE);
    let bytes = match crate::cluster::identity::sealed::read_private_file(
        &file,
        "Browser pairing receipts",
        MAX_TOKEN_FILE_SIZE,
    ) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let records: Vec<TokenRecord> = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if records.len() > MAX_PAIRING_RECEIPTS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many Browser pairing receipts",
        ));
    }
    Ok(records)
}

fn load_state(directory: &Path, now: u64) -> io::Result<TokenState> {
    use std::fs;
    let path = directory.join(TOKEN_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is a symlink; refusing", path.display()),
            ))
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "join token state must be a regular file",
            ))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(TokenState::new(now)),
        Err(error) => return Err(error),
    }
    #[cfg(not(windows))]
    let mut file = {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        options.open(&path)?
    };
    #[cfg(windows)]
    let mut file = crate::cluster::storage::windows::open_for_read(&path)?;
    storage::check_private_file(&file, "join token state", &path)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_TOKEN_FILE_SIZE + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_TOKEN_FILE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "join token state exceeds its size limit",
        ));
    }
    let state: TokenState = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    validate_state(&state)?;
    Ok(state)
}

fn token_file_stamp(directory: &Path) -> io::Result<Option<TokenFileStamp>> {
    let path = directory.join(TOKEN_FILE);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    let (device, inode) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    Ok(Some(TokenFileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        #[cfg(unix)]
        device,
        #[cfg(unix)]
        inode,
    }))
}

fn save_state(directory: &Path, state: &TokenState) -> io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;
    storage::atomic_write(&directory.join(TOKEN_FILE), &bytes)
}

fn validate_state(state: &TokenState) -> io::Result<()> {
    if state.version != 1 || state.tokens.len() > MAX_OUTSTANDING_TOKENS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid join token state version or token count",
        ));
    }
    for record in &state.tokens {
        if decode_hash(&record.hash).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid hash in join token state",
            ));
        }
    }
    Ok(())
}

fn random_token() -> io::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *bytes).map_err(|error| {
        io::Error::other(format!("secure token randomness unavailable: {error}"))
    })?;
    Ok(Zeroizing::new(encoding::encode_base64(&bytes[..])))
}

fn token_hash(token: &str) -> io::Result<String> {
    let bytes = Zeroizing::new(encoding::decode_base64(token).map_err(|_| refused_token())?);
    if bytes.len() != 32 || encoding::encode_base64(&bytes) != token {
        return Err(refused_token());
    }
    hash_bytes(&bytes)
}

fn client_token_hash(token: &str) -> io::Result<String> {
    let digest = token_hash(token)?;
    hash_bytes(format!("remuda-client-invite-v1:{digest}").as_bytes())
}

fn client_terminal_token_hash(token: &str) -> io::Result<String> {
    let digest = token_hash(token)?;
    hash_bytes(format!("remuda-client-terminal-invite-v1:{digest}").as_bytes())
}

fn owner_token_hash(token: &str) -> io::Result<String> {
    let digest = token_hash(token)?;
    hash_bytes(format!("remuda-owner-workspace-invite-v1:{digest}").as_bytes())
}

fn operator_token_hash(
    token: &str,
    standby_fingerprint: &str,
    terminal: bool,
    documents: bool,
) -> io::Result<String> {
    validate_standby_fingerprint(standby_fingerprint)?;
    let digest = token_hash(token)?;
    let scope = match (terminal, documents) {
        (false, false) => "remuda-operator-invite-v1",
        (true, false) => "remuda-operator-terminal-invite-v1",
        (false, true) => "remuda-operator-documents-invite-v1",
        (true, true) => "remuda-operator-terminal-documents-invite-v1",
    };
    hash_bytes(format!("{scope}:{standby_fingerprint}:{digest}").as_bytes())
}

fn validate_standby_fingerprint(fingerprint: &str) -> io::Result<()> {
    if let Some(digest) = fingerprint.strip_prefix("SHA256:") {
        if digest.len() == 43 && decode_hash(&format!("{digest}=")).is_ok() {
            return Ok(());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid operator standby fingerprint",
    ))
}

fn operator_client_key(peer_key: &[u8]) -> io::Result<[u8; 32]> {
    peer_key
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid operator client key"))
}

fn hash_bytes(bytes: &[u8]) -> io::Result<String> {
    use snow::resolvers::CryptoResolver;
    let params: snow::params::NoiseParams = NOISE_PATTERN
        .parse()
        .map_err(|error: snow::Error| io::Error::other(error))?;
    let resolver = snow::resolvers::RingResolver;
    let mut hash = resolver
        .resolve_hash(&params.hash)
        .ok_or_else(|| io::Error::other("Snow SHA-256 provider is unavailable"))?;
    hash.input(bytes);
    let mut digest = vec![0; hash.hash_len()];
    hash.result(&mut digest);
    Ok(encoding::encode_base64(&digest))
}

fn decode_hash(value: &str) -> io::Result<Vec<u8>> {
    let decoded = encoding::decode_base64(value)?;
    if decoded.len() != 32 || encoding::encode_base64(&decoded) != value {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid join token hash",
        ));
    }
    Ok(decoded)
}

fn hashes_equal(first: &str, second: &str) -> bool {
    match (decode_hash(first), decode_hash(second)) {
        (Ok(first), Ok(second)) if first.len() == second.len() => {
            first
                .iter()
                .zip(second)
                .fold(0u8, |difference, (left, right)| difference | (left ^ right))
                == 0
        }
        _ => false,
    }
}

fn next_operator_revision(previous: Option<OperatorGrantUpdate>) -> io::Result<u64> {
    // Older issuer builds sent a non-persistent revision 1.
    previous
        .map_or(1, |update| update.revision)
        .checked_add(1)
        .ok_or_else(|| io::Error::other("operator grant revision exhausted"))
}

fn refused_token() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "join token is expired, unknown, or already used",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::ManualWallClock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn client_tokens_are_single_use_and_do_not_admit_nodes() {
        let dir = TestDirectory::new();
        let store = JoinTokenStore::open_at(&dir.0, Arc::new(ManualWallClock::new(100))).unwrap();
        let client = store.mint_client().unwrap();
        let node = store.mint().unwrap();

        assert!(store.verify_and_consume(&client.token).is_err());
        assert!(store.consume_client_with(&node.token, || Ok(())).is_err());
        store.consume_client_with(&client.token, || Ok(())).unwrap();
        assert!(store.consume_client_with(&client.token, || Ok(())).is_err());
        store.verify_and_consume(&node.token).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn terminal_operator_scope_requires_an_explicit_invite_and_survives_renewal() {
        let directory = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&directory.0).unwrap();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = JoinTokenStore::open_at(&directory.0, clock.clone()).unwrap();
        let standby = crate::cluster::identity::encoding::fingerprint(&[4; 32]);
        let client = [7; 32];

        let read = store.mint_operator(&standby).unwrap();
        store.pair_operator(&read.token, &standby, &client).unwrap();
        let (_, read) = store.prepare_operator_read_grant(&client).unwrap().unwrap();
        assert!(!store.operator_may_send_terminal_input(&client));

        let terminal = store.mint_terminal_operator(&standby).unwrap();
        assert!(store.pair_client(&terminal.token, &client).is_err());
        store
            .pair_operator(&terminal.token, &standby, &client)
            .unwrap();
        let (_, terminal) = store.prepare_operator_read_grant(&client).unwrap().unwrap();
        assert!(terminal.revision > read.revision);
        assert!(matches!(
            terminal.permission,
            OperatorGrantPermission::Terminal { .. }
        ));
        assert!(store.operator_may_send_terminal_input(&client));
        assert!(!store.client_may_send_terminal_input(&client));
        assert!(!store.operator_may_send_terminal_input(&[8; 32]));

        let read_only = store.mint_operator(&standby).unwrap();
        assert!(store
            .pair_operator(&read_only.token, &standby, &client)
            .is_err());
        assert_eq!(
            store
                .prepare_operator_read_grant(&client)
                .unwrap()
                .unwrap()
                .1,
            terminal
        );

        clock.set_unix_seconds(500);
        let (_, renewed) = store.prepare_operator_read_grant(&client).unwrap().unwrap();
        assert!(renewed.revision > terminal.revision);
        assert!(matches!(
            renewed.permission,
            OperatorGrantPermission::Terminal { .. }
        ));
        let (_, revoked) = store.revoke_operator(&client).unwrap().unwrap();
        assert!(revoked.revision > renewed.revision);
        assert!(!store.operator_may_send_terminal_input(&client));
    }

    #[cfg(unix)]
    #[test]
    fn documents_operator_invitation_does_not_imply_terminal_access() {
        let directory = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&directory.0).unwrap();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = JoinTokenStore::open_at(&directory.0, clock.clone()).unwrap();
        let standby = encoding::fingerprint(&[4; 32]);
        let client = [7; 32];

        let documents = store.mint_documents_operator(&standby, false).unwrap();
        assert!(store.pair_client(&documents.token, &client).is_err());
        store
            .pair_operator(&documents.token, &standby, &client)
            .unwrap();
        let (_, original) = store.prepare_operator_read_grant(&client).unwrap().unwrap();
        assert!(original.permission.allows_documents());
        assert!(!original.permission.allows_terminal_input());
        assert!(store.operator_may_read_documents(&client));
        assert!(!store.operator_may_send_terminal_input(&client));

        let terminal = store.mint_terminal_operator(&standby).unwrap();
        assert!(store
            .pair_operator(&terminal.token, &standby, &client)
            .is_err());

        let both = store.mint_documents_operator(&standby, true).unwrap();
        store.pair_operator(&both.token, &standby, &client).unwrap();
        let (_, upgraded) = store.prepare_operator_read_grant(&client).unwrap().unwrap();
        assert!(upgraded.revision > original.revision);
        assert!(upgraded.permission.allows_documents());
        assert!(upgraded.permission.allows_terminal_input());

        clock.set_unix_seconds(500);
        let (_, renewed) = store.prepare_operator_read_grant(&client).unwrap().unwrap();
        assert!(renewed.permission.allows_documents());
        assert!(renewed.permission.allows_terminal_input());
        store.revoke_operator(&client).unwrap().unwrap();
        assert!(!store.operator_may_read_documents(&client));
    }

    #[cfg(unix)]
    #[test]
    fn operator_invite_is_bound_to_its_standby_and_survives_reopen() {
        let directory = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&directory.0).unwrap();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = JoinTokenStore::open_at(&directory.0, clock.clone()).unwrap();
        let standby = encoding::fingerprint(&[9; 32]);
        let other_standby = encoding::fingerprint(&[10; 32]);
        let peer = [7; 32];
        assert!(store.mint_operator("invalid").is_err());
        let invite = store.mint_operator(&standby).unwrap();
        let client = store.mint_client().unwrap();
        assert!(store.verify_and_consume(&invite.token).is_err());
        assert!(store.pair_client(&invite.token, &peer).is_err());
        assert!(store.pair_operator(&client.token, &standby, &peer).is_err());
        assert!(store
            .pair_operator(&invite.token, &other_standby, &peer)
            .is_err());
        assert_eq!(store.operator_standby(&peer).unwrap(), None);
        store.pair_operator(&invite.token, &standby, &peer).unwrap();
        assert!(store
            .pair_operator(&invite.token, &standby, &[8; 32])
            .is_err());

        let reopened = JoinTokenStore::open_at(&directory.0, clock).unwrap();
        assert_eq!(
            reopened.operator_standby(&peer).unwrap(),
            Some(standby.clone())
        );
        assert_eq!(reopened.operator_standby(&[8; 32]).unwrap(), None);
        assert!(!reopened.client_is_paired(&peer));
        assert!(!reopened.client_may_send_terminal_input(&peer));
        reopened.pair_client(&client.token, &peer).unwrap();
        assert!(reopened.client_may_send_terminal_input(&peer));

        let replacement = reopened.mint_operator(&other_standby).unwrap();
        assert!(reopened
            .pair_operator(&replacement.token, &other_standby, &peer)
            .is_err());
        assert_eq!(reopened.operator_standby(&peer).unwrap(), Some(standby));
        reopened
            .pair_operator(&replacement.token, &other_standby, &[8; 32])
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn operator_renewal_retries_and_revocation_survive_restart() {
        use crate::cluster::operator::grant::OperatorGrantStore;

        let issuer = TestDirectory::new();
        let receiver = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&issuer.0).unwrap();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = JoinTokenStore::open_at(&issuer.0, clock.clone()).unwrap();
        let writer = [6; 32];
        let peer = [7; 32];
        let standby_key = [9; 32];
        let standby = encoding::fingerprint(&standby_key);
        let destination =
            OperatorGrantStore::open_at(&receiver.0, standby_key, clock.clone()).unwrap();

        assert_eq!(store.prepare_operator_read_grant(&peer).unwrap(), None);
        let invite = store.mint_operator(&standby).unwrap();
        store.pair_operator(&invite.token, &standby, &peer).unwrap();
        let (issuer_standby, first) = store.prepare_operator_read_grant(&peer).unwrap().unwrap();
        assert_eq!(issuer_standby, standby);
        assert_eq!(first.revision, 2);
        destination
            .apply_authenticated(&writer, &peer, first)
            .unwrap();

        let store = JoinTokenStore::open_at(&issuer.0, clock.clone()).unwrap();
        clock.set_unix_seconds(100 + OPERATOR_RENEWAL_AGE_SECONDS - 1);
        assert_eq!(
            store.prepare_operator_read_grant(&peer).unwrap(),
            Some((standby.clone(), first))
        );
        clock.set_unix_seconds(99);
        assert!(store.prepare_operator_read_grant(&peer).is_err());
        clock.set_unix_seconds(100 + MAX_OPERATOR_READ_LEASE_SECONDS);
        assert!(!destination.permits_read(&writer, &peer).unwrap());
        let (_, renewed) = store.prepare_operator_read_grant(&peer).unwrap().unwrap();
        assert_eq!(renewed.revision, first.revision + 1);
        destination
            .apply_authenticated(&writer, &peer, renewed)
            .unwrap();
        assert!(destination.permits_read(&writer, &peer).unwrap());

        let (_, tombstone) = store.revoke_operator(&peer).unwrap().unwrap();
        destination
            .apply_authenticated(&writer, &peer, tombstone)
            .unwrap();
        assert!(destination
            .apply_authenticated(&writer, &peer, renewed)
            .is_err());
        assert!(!destination.permits_read(&writer, &peer).unwrap());
        let store = JoinTokenStore::open_at(&issuer.0, clock).unwrap();
        assert_eq!(
            store.revoke_operator(&peer).unwrap(),
            Some((standby.clone(), tombstone))
        );
        assert_eq!(store.operator_standby(&peer).unwrap(), None);
        assert_eq!(store.prepare_operator_read_grant(&peer).unwrap(), None);
        let fresh_invite = store.mint_operator(&standby).unwrap();
        assert!(store
            .pair_operator(&fresh_invite.token, &standby, &peer)
            .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn client_connection_requires_the_paired_public_key() {
        let dir = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&dir.0).unwrap();
        let store = JoinTokenStore::open_at(&dir.0, Arc::new(ManualWallClock::new(100))).unwrap();
        let token = store.mint_client().unwrap();
        let peer = [7; 32];
        assert!(!store.client_is_paired(&peer));
        store.pair_client(&token.token, &peer).unwrap();
        assert!(store.client_is_paired(&peer));
        assert!(!store.client_is_paired(&[9; 32]));
        std::fs::remove_file(store.client_path(&peer).unwrap()).unwrap();
        assert!(!store.client_is_paired(&peer));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_input_requires_a_new_client_invitation() {
        let dir = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&dir.0).unwrap();
        let store = JoinTokenStore::open_at(&dir.0, Arc::new(ManualWallClock::new(100))).unwrap();
        let peer = [7; 32];
        let old = store.mint_with_hash(client_token_hash).unwrap();
        let new = store.mint_client().unwrap();

        store.pair_client(&old.token, &peer).unwrap();
        assert!(store.client_is_paired(&peer));
        assert!(!store.client_may_send_terminal_input(&peer));
        assert!(store.verify_and_consume(&new.token).is_err());
        store.pair_client(&new.token, &peer).unwrap();
        assert!(store.client_may_send_terminal_input(&peer));
        assert!(!store.client_may_send_terminal_input(&[8; 32]));
        assert!(store.pair_client(&new.token, &[8; 32]).is_err());
        std::fs::remove_file(store.client_path(&peer).unwrap()).unwrap();
        assert!(!store.client_may_send_terminal_input(&peer));
    }

    #[cfg(unix)]
    #[test]
    fn previous_tray_enrollment_is_recognized_without_redeeming_again() {
        let directory = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&directory.0).unwrap();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = JoinTokenStore::open_at(&directory.0, clock.clone()).unwrap();
        let device = [7; 32];
        let mut existing_grant = device.to_vec();
        // Workspace enrollments written by the earlier local Node end in byte 2.
        existing_grant.push(2);
        storage::atomic_write(&store.client_path(&device).unwrap(), &existing_grant).unwrap();
        drop(store);

        let reopened = JoinTokenStore::open_at(&directory.0, clock).unwrap();
        assert!(reopened.client_is_paired(&device));
        assert!(reopened.client_may_send_terminal_input(&device));
        assert!(reopened.client_owns_workspace(&device));
        assert!(!reopened.client_is_paired(&[8; 32]));
    }

    #[cfg(unix)]
    #[test]
    fn owner_invitation_is_single_use_and_bound_to_one_device() {
        let directory = TestDirectory::new();
        crate::cluster::identity::init_identity_at(&directory.0).unwrap();
        let store =
            JoinTokenStore::open_at(&directory.0, Arc::new(ManualWallClock::new(100))).unwrap();
        let owner = store.mint_owner().unwrap();
        let device = [7; 32];
        let other = [8; 32];

        let receipt = BrowserPairingReceipt::at(directory.0.clone(), &owner.token).unwrap();
        let other_invite = store.mint_owner().unwrap();
        let other_receipt =
            BrowserPairingReceipt::at(directory.0.clone(), &other_invite.token).unwrap();
        assert!(store.verify_and_consume(&owner.token).is_err());
        assert!(!receipt.accepted_at(100).unwrap());
        store.pair_client(&owner.token, &device).unwrap();
        assert!(receipt.accepted_at(100).unwrap());
        assert!(!other_receipt.accepted_at(100).unwrap());
        assert!(!receipt.accepted_at(100 + TOKEN_LIFETIME_SECONDS).unwrap());
        assert!(store.client_owns_workspace(&device));
        assert!(store.client_may_send_terminal_input(&device));
        assert!(store.pair_client(&owner.token, &other).is_err());
        assert!(!store.client_owns_workspace(&other));

        let ordinary = store.mint_client().unwrap();
        store.pair_client(&ordinary.token, &device).unwrap();
        assert!(store.client_owns_workspace(&device));
        assert!(store.revoke_owner(&device).unwrap());
        let fresh = store.mint_owner().unwrap();
        let fresh_receipt = BrowserPairingReceipt::at(directory.0.clone(), &fresh.token).unwrap();
        assert!(store.pair_client(&fresh.token, &device).is_err());
        assert!(!fresh_receipt.accepted_at(100).unwrap());
        assert!(!store.client_is_paired(&device));
        store.pair_client(&fresh.token, &other).unwrap();
        assert!(fresh_receipt.accepted_at(100).unwrap());
        assert!(store.client_owns_workspace(&other));
    }

    static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct TestDirectory(PathBuf, PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "remuda-join-token-test-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            storage::create_private_directory(&path).unwrap();
            let cluster = path.join("cluster");
            storage::create_private_directory(&cluster).unwrap();
            Self(cluster, path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    #[test]
    fn cache_stays_consistent_after_mint_consume_and_expiry() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(1_700_000_000));
        let store = JoinTokenStore::open_at(&directory.0, clock.clone()).unwrap();

        let restored = store.mint().unwrap();
        let restored_hash = token_hash(&restored.token).unwrap();
        assert!(store.may_hold(&restored_hash).unwrap());
        assert!(store
            .verify_consume_with(&restored.token, || {
                Err::<(), _>(io::Error::other("test refusal"))
            })
            .is_err());
        assert!(store.may_hold(&restored_hash).unwrap());
        store.verify_and_consume(&restored.token).unwrap();
        assert!(!store.may_hold(&restored_hash).unwrap());

        let expiring = store.mint().unwrap();
        let expiring_hash = token_hash(&expiring.token).unwrap();
        assert!(store.may_hold(&expiring_hash).unwrap());
        clock.advance(std::time::Duration::from_secs(TOKEN_LIFETIME_SECONDS + 1));
        assert!(!store.may_hold(&expiring_hash).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn lock_with_deadline_returns_busy_instead_of_waiting_forever() {
        let directory = TestDirectory::new();
        let _holder = storage::StateLock::acquire(&directory.0).unwrap();
        let started = std::time::Instant::now();
        let result = storage::lock_with_deadline(&directory.0, JOIN_LOCK_WAIT);
        let error = match result {
            Ok(_) => panic!("lock unexpectedly succeeded"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() >= JOIN_LOCK_WAIT);
        assert!(started.elapsed() < JOIN_LOCK_WAIT + std::time::Duration::from_secs(2));
    }
}
