//! Receiver-local read grants for authenticated operator clients.

use super::storage;
use remuda_core::WallClock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const LOCK_WAIT: Duration = Duration::from_secs(5);
const MAX_RECORD_BYTES: u64 = 1024;

/// Maximum lifetime of an operator read lease, enforced by its receiver.
pub const MAX_OPERATOR_READ_LEASE_SECONDS: u64 = 5 * 60;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorGrantUpdate {
    pub revision: u64,
    pub permission: OperatorGrantPermission,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OperatorGrantPermission {
    Read {
        issued_at: u64,
        expires_at: u64,
    },
    Terminal {
        issued_at: u64,
        expires_at: u64,
    },
    Documents {
        issued_at: u64,
        expires_at: u64,
        terminal: bool,
    },
    Revoked,
}

impl OperatorGrantPermission {
    pub(crate) fn allows_terminal_input(self) -> bool {
        matches!(
            self,
            Self::Terminal { .. } | Self::Documents { terminal: true, .. }
        )
    }

    pub(crate) fn allows_documents(self) -> bool {
        matches!(self, Self::Documents { .. })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    receiver: [u8; 32],
    writer: [u8; 32],
    client: [u8; 32],
    update: OperatorGrantUpdate,
}

/// Durable operator state beneath an initialized private cluster directory.
pub struct OperatorGrantStore {
    directory: PathBuf,
    receiver: [u8; 32],
    clock: Arc<dyn WallClock>,
}

impl OperatorGrantStore {
    pub fn open_at(
        cluster_directory: &Path,
        receiver: [u8; 32],
        clock: Arc<dyn WallClock>,
    ) -> io::Result<Self> {
        storage::verify_directory(cluster_directory)?;
        Ok(Self {
            directory: cluster_directory.join("operator_grants"),
            receiver,
            clock,
        })
    }

    /// Apply a provision or revocation from a currently authorized grant writer.
    ///
    /// Callers must authenticate and authorize the writer for this receiver before
    /// calling. Both identities are Noise static public keys. Revisions are scoped
    /// to their pair and survive gateway restart, including revoked records.
    pub fn apply_authenticated(
        &self,
        writer: &[u8; 32],
        client: &[u8; 32],
        update: OperatorGrantUpdate,
    ) -> io::Result<()> {
        Self::validate_update(update)?;
        storage::private_directory(&self.directory)?;
        let _lock = storage::lock_with_deadline(&self.directory, LOCK_WAIT)?;
        if update.permission != OperatorGrantPermission::Revoked
            && !self.is_current(update.permission)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "operator grant must already be valid and unexpired",
            ));
        }
        if let Some(previous) = self.load(writer, client)? {
            if update == previous {
                return Ok(());
            }
            if update.revision <= previous.revision {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stale or conflicting operator grant revision",
                ));
            }
        }
        let record = Record {
            receiver: self.receiver,
            writer: *writer,
            client: *client,
            update,
        };
        storage::atomic_write(
            &self.record_path(writer, client),
            &serde_json::to_vec(&record)?,
        )
    }

    /// Check the persisted read lease for the authenticated client and trusted
    /// writer. Callers still enforce current writer trust and operation policy.
    /// Lease times rely on the receiver's trusted wall clock.
    pub fn permits_read(&self, writer: &[u8; 32], client: &[u8; 32]) -> io::Result<bool> {
        self.permits(writer, client, |_| true)
    }

    pub fn permits_terminal_input(&self, writer: &[u8; 32], client: &[u8; 32]) -> io::Result<bool> {
        self.permits(
            writer,
            client,
            OperatorGrantPermission::allows_terminal_input,
        )
    }

    pub fn permits_documents(&self, writer: &[u8; 32], client: &[u8; 32]) -> io::Result<bool> {
        self.permits(writer, client, OperatorGrantPermission::allows_documents)
    }

    fn permits(
        &self,
        writer: &[u8; 32],
        client: &[u8; 32],
        allows: impl FnOnce(OperatorGrantPermission) -> bool,
    ) -> io::Result<bool> {
        match storage::verify_existing_directory(&self.directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }

        Ok(self
            .load(writer, client)?
            .is_some_and(|update| self.is_current(update.permission) && allows(update.permission)))
    }

    fn load(
        &self,
        writer: &[u8; 32],
        client: &[u8; 32],
    ) -> io::Result<Option<OperatorGrantUpdate>> {
        let path = self.record_path(writer, client);
        match storage::check_existing_private_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_RECORD_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "operator grant record exceeds its size limit",
            ));
        }
        let record: Record = serde_json::from_slice(&bytes)?;
        if record.receiver != self.receiver || &record.writer != writer || &record.client != client
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "operator grant record is bound to different keys",
            ));
        }
        Self::validate_update(record.update)?;
        Ok(Some(record.update))
    }

    fn record_path(&self, writer: &[u8; 32], client: &[u8; 32]) -> PathBuf {
        let mut digest = Sha256::new();
        digest.update(self.receiver);
        digest.update(writer);
        digest.update(client);
        self.directory.join(format!("{:x}.json", digest.finalize()))
    }

    fn validate_update(update: OperatorGrantUpdate) -> io::Result<()> {
        let valid_permission = match update.permission {
            OperatorGrantPermission::Read {
                issued_at,
                expires_at,
            }
            | OperatorGrantPermission::Terminal {
                issued_at,
                expires_at,
            }
            | OperatorGrantPermission::Documents {
                issued_at,
                expires_at,
                ..
            } => {
                issued_at < expires_at && expires_at - issued_at <= MAX_OPERATOR_READ_LEASE_SECONDS
            }
            OperatorGrantPermission::Revoked => true,
        };
        if update.revision == 0 || !valid_permission {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "operator grant revision or lease is invalid",
            ));
        }
        Ok(())
    }

    fn is_current(&self, permission: OperatorGrantPermission) -> bool {
        let now = self.clock.unix_seconds();
        match permission {
            OperatorGrantPermission::Read {
                issued_at,
                expires_at,
            }
            | OperatorGrantPermission::Terminal {
                issued_at,
                expires_at,
            }
            | OperatorGrantPermission::Documents {
                issued_at,
                expires_at,
                ..
            } => issued_at <= now && now < expires_at,
            OperatorGrantPermission::Revoked => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remuda_core::ManualWallClock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const WRITER: &[u8; 32] = &[1; 32];
    const CLIENT: &[u8; 32] = &[2; 32];
    const OTHER: &[u8; 32] = &[3; 32];

    static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "remuda-operator-grants-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            storage::private_directory(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn read(revision: u64, issued_at: u64, expires_at: u64) -> OperatorGrantUpdate {
        OperatorGrantUpdate {
            revision,
            permission: OperatorGrantPermission::Read {
                issued_at,
                expires_at,
            },
        }
    }

    fn revoke(revision: u64) -> OperatorGrantUpdate {
        OperatorGrantUpdate {
            revision,
            permission: OperatorGrantPermission::Revoked,
        }
    }

    #[test]
    fn terminal_input_requires_a_current_explicit_terminal_grant() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();
        store
            .apply_authenticated(WRITER, CLIENT, read(1, 100, 130))
            .unwrap();
        assert!(store.permits_read(WRITER, CLIENT).unwrap());
        assert!(!store.permits_terminal_input(WRITER, CLIENT).unwrap());

        let terminal = OperatorGrantUpdate {
            revision: 2,
            permission: OperatorGrantPermission::Terminal {
                issued_at: 100,
                expires_at: 130,
            },
        };
        store.apply_authenticated(WRITER, CLIENT, terminal).unwrap();
        assert!(store.permits_read(WRITER, CLIENT).unwrap());
        assert!(store.permits_terminal_input(WRITER, CLIENT).unwrap());
        assert!(!store.permits_terminal_input(OTHER, CLIENT).unwrap());
        assert!(!store.permits_terminal_input(WRITER, OTHER).unwrap());

        clock.set_unix_seconds(130);
        assert!(!store.permits_terminal_input(WRITER, CLIENT).unwrap());
        assert!(store.apply_authenticated(WRITER, CLIENT, terminal).is_err());
        store
            .apply_authenticated(WRITER, CLIENT, revoke(3))
            .unwrap();
        clock.set_unix_seconds(100);
        assert!(store.apply_authenticated(WRITER, CLIENT, terminal).is_err());
        assert!(!store.permits_terminal_input(WRITER, CLIENT).unwrap());
    }

    #[test]
    fn documents_and_terminal_can_be_granted_independently() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();

        store
            .apply_authenticated(WRITER, CLIENT, read(1, 100, 130))
            .unwrap();
        assert!(!store.permits_documents(WRITER, CLIENT).unwrap());

        let terminal = OperatorGrantUpdate {
            revision: 2,
            permission: OperatorGrantPermission::Terminal {
                issued_at: 100,
                expires_at: 130,
            },
        };
        store.apply_authenticated(WRITER, CLIENT, terminal).unwrap();
        assert!(store.permits_terminal_input(WRITER, CLIENT).unwrap());
        assert!(!store.permits_documents(WRITER, CLIENT).unwrap());

        let documents = |revision, terminal| OperatorGrantUpdate {
            revision,
            permission: OperatorGrantPermission::Documents {
                issued_at: 100,
                expires_at: 130,
                terminal,
            },
        };
        store
            .apply_authenticated(WRITER, CLIENT, documents(3, false))
            .unwrap();
        assert!(store.permits_read(WRITER, CLIENT).unwrap());
        assert!(store.permits_documents(WRITER, CLIENT).unwrap());
        assert!(!store.permits_terminal_input(WRITER, CLIENT).unwrap());
        assert!(!store.permits_documents(OTHER, CLIENT).unwrap());
        assert!(!store.permits_documents(WRITER, OTHER).unwrap());

        store
            .apply_authenticated(WRITER, CLIENT, documents(4, true))
            .unwrap();
        assert!(store.permits_documents(WRITER, CLIENT).unwrap());
        assert!(store.permits_terminal_input(WRITER, CLIENT).unwrap());
        clock.set_unix_seconds(130);
        assert!(!store.permits_documents(WRITER, CLIENT).unwrap());

        store
            .apply_authenticated(WRITER, CLIENT, revoke(5))
            .unwrap();
        clock.set_unix_seconds(100);
        assert!(store
            .apply_authenticated(WRITER, CLIENT, documents(4, true))
            .is_err());
        assert!(!store.permits_documents(WRITER, CLIENT).unwrap());
    }

    #[test]
    fn lease_is_persistent_bound_to_both_keys_and_expires() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();
        assert!(!store.permits_read(WRITER, CLIENT).unwrap());
        store
            .apply_authenticated(WRITER, CLIENT, read(1, 100, 130))
            .unwrap();
        drop(store);

        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();
        assert!(store.permits_read(WRITER, CLIENT).unwrap());
        assert!(!store.permits_read(OTHER, CLIENT).unwrap());
        assert!(!store.permits_read(WRITER, OTHER).unwrap());
        clock.set_unix_seconds(99);
        assert!(!store.permits_read(WRITER, CLIENT).unwrap());
        clock.set_unix_seconds(130);
        assert!(!store.permits_read(WRITER, CLIENT).unwrap());
        assert!(store
            .apply_authenticated(WRITER, CLIENT, read(1, 100, 130))
            .is_err());
    }

    #[test]
    fn revocation_survives_restart_and_replays_cannot_resurrect_it() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();
        let first = read(1, 100, 130);
        store.apply_authenticated(WRITER, CLIENT, first).unwrap();
        store.apply_authenticated(WRITER, CLIENT, first).unwrap();
        assert!(store
            .apply_authenticated(WRITER, CLIENT, read(1, 100, 131))
            .is_err());
        store
            .apply_authenticated(WRITER, CLIENT, revoke(2))
            .unwrap();
        drop(store);

        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();
        assert!(store.apply_authenticated(WRITER, CLIENT, first).is_err());
        assert!(store
            .apply_authenticated(WRITER, CLIENT, read(2, 100, 130))
            .is_err());
        store
            .apply_authenticated(WRITER, CLIENT, revoke(2))
            .unwrap();
        assert!(!store.permits_read(WRITER, CLIENT).unwrap());

        store
            .apply_authenticated(WRITER, CLIENT, read(3, 100, 130))
            .unwrap();
        assert!(store.permits_read(WRITER, CLIENT).unwrap());
    }

    #[test]
    fn invalid_or_corrupt_state_cannot_create_a_lease() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(100));
        let store = OperatorGrantStore::open_at(&directory.0, [1; 32], clock).unwrap();
        for invalid in [
            read(0, 100, 130),
            read(1, 99, 100),
            read(1, 101, 130),
            read(1, 100, 101 + MAX_OPERATOR_READ_LEASE_SECONDS),
            read(1, 100, 90),
        ] {
            assert!(store.apply_authenticated(WRITER, CLIENT, invalid).is_err());
        }
        store
            .apply_authenticated(WRITER, CLIENT, read(1, 100, 130))
            .unwrap();
        std::fs::write(store.record_path(WRITER, CLIENT), b"invalid").unwrap();
        assert!(store.permits_read(WRITER, CLIENT).is_err());
        assert!(store
            .apply_authenticated(WRITER, CLIENT, read(2, 100, 130))
            .is_err());
    }

    #[test]
    fn concurrent_updates_leave_only_the_newest_revision() {
        let directory = TestDirectory::new();
        let clock = Arc::new(ManualWallClock::new(100));
        let first = OperatorGrantStore::open_at(&directory.0, [1; 32], clock.clone()).unwrap();
        let second = OperatorGrantStore::open_at(&directory.0, [1; 32], clock).unwrap();
        std::thread::scope(|thread| {
            let install =
                thread.spawn(|| first.apply_authenticated(WRITER, CLIENT, read(1, 100, 130)));
            second
                .apply_authenticated(WRITER, CLIENT, revoke(2))
                .unwrap();
            if let Err(error) = install.join().unwrap() {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            }
        });
        assert!(!first.permits_read(WRITER, CLIENT).unwrap());
    }
}
