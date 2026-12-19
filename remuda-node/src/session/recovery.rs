//! Durable authorization for one stop/resume of a managed session.

use rusqlite::{params, Connection, OptionalExtension};
use std::io;
use std::path::Path;

const FILE: &str = "agent-recovery.db";

#[derive(Debug, PartialEq, Eq, Clone)]
pub(in crate::session) enum Phase {
    Stopping,
    Stopped,
    Starting(String),
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(in crate::session) struct Slot {
    pub name: String,
    pub session: String,
    pub instance: String,
    pub host: [u8; 16],
    pub provider: String,
    pub conversation: String,
    pub remote_input_disabled: bool,
    pub phase: Phase,
}

/// A separate durable store leaves older session hosts' shared inventory
/// readable. Only the node recovery controller may assert process outcomes.
pub(in crate::session) struct Journal(Connection);

impl Journal {
    pub(in crate::session) fn open(directory: &Path) -> io::Result<Self> {
        let connection = crate::platform::sqlite::open(directory, FILE)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS recovery (
                   name TEXT PRIMARY KEY NOT NULL,
                   session TEXT NOT NULL UNIQUE,
                   instance TEXT NOT NULL,
                   host BLOB NOT NULL CHECK (length(host) = 16),
                   provider TEXT NOT NULL,
                   conversation TEXT NOT NULL,
                   remote_input_disabled INTEGER NOT NULL CHECK (remote_input_disabled IN (0, 1)),
                   phase TEXT NOT NULL CHECK (phase IN ('stopping', 'stopped', 'starting')),
                   replacement TEXT,
                   CHECK ((phase = 'starting') = (replacement IS NOT NULL))
                 ) STRICT;",
            )
            .map_err(io::Error::other)?;
        Ok(Self(connection))
    }

    pub(in crate::session) fn open_existing(directory: &Path) -> io::Result<Option<Self>> {
        match std::fs::symlink_metadata(directory.join(FILE)) {
            Ok(_) => crate::platform::sqlite::open_existing(directory, FILE)
                .map(Self)
                .map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// A regular launch cannot take a name held by recovery. A replacement
    /// must carry exactly the logical and execution identities already claimed.
    pub(in crate::session) fn admits_launch(
        &self,
        name: &str,
        session: &str,
        replacement: Option<&str>,
    ) -> io::Result<bool> {
        Ok(match (self.find(name)?, replacement) {
            (None, None) => true,
            (Some(slot), Some(next)) if slot.session == session => {
                matches!(slot.phase, Phase::Starting(instance) if instance == next)
            }
            _ => false,
        })
    }

    pub(in crate::session) fn begin(&self, slot: &Slot) -> io::Result<bool> {
        if slot.phase != Phase::Stopping
            || [
                &slot.name,
                &slot.session,
                &slot.instance,
                &slot.provider,
                &slot.conversation,
            ]
            .iter()
            .any(|value| {
                value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid agent recovery slot",
            ));
        }
        self.0
            .execute(
                "INSERT INTO recovery (name,session,instance,host,provider,conversation,remote_input_disabled,phase)
             VALUES (?1,?2,?3,?4,?5,?6,?7,'stopping') ON CONFLICT DO NOTHING",
                params![
                    slot.name,
                    slot.session,
                    slot.instance,
                    &slot.host,
                    slot.provider,
                    slot.conversation,
                    slot.remote_input_disabled
                ],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    pub(in crate::session) fn active(&self) -> io::Result<Vec<Slot>> {
        let mut statement = self
            .0
            .prepare(
                "SELECT name,session,instance,host,provider,conversation,remote_input_disabled,phase,replacement
             FROM recovery ORDER BY name",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], Self::decode)
            .map_err(io::Error::other)?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(io::Error::other)
    }

    pub(in crate::session) fn find(&self, name: &str) -> io::Result<Option<Slot>> {
        self.0
            .query_row(
                "SELECT name,session,instance,host,provider,conversation,remote_input_disabled,phase,replacement
                 FROM recovery WHERE name=?1",
                [name],
                Self::decode,
            )
            .optional()
            .map_err(io::Error::other)
    }

    fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Slot> {
        let state: String = row.get(7)?;
        let phase = match state.as_str() {
            "stopping" => Phase::Stopping,
            "stopped" => Phase::Stopped,
            "starting" => Phase::Starting(row.get(8)?),
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        Ok(Slot {
            name: row.get(0)?,
            session: row.get(1)?,
            instance: row.get(2)?,
            host: row.get(3)?,
            provider: row.get(4)?,
            conversation: row.get(5)?,
            remote_input_disabled: row.get(6)?,
            phase,
        })
    }

    /// Record retirement of the exact slot checked by the owning host service.
    pub(in crate::session) fn record_stop(&self, slot: &Slot) -> io::Result<bool> {
        self.0
            .execute(
                "UPDATE recovery SET phase='stopped'
                 WHERE name=?1 AND session=?2 AND instance=?3 AND host=?4 AND phase='stopping'",
                params![slot.name, slot.session, slot.instance, &slot.host],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// Allocate the replacement instance before the host can receive a launch.
    pub(in crate::session) fn claim(&self, slot: &Slot, next: &str) -> io::Result<bool> {
        if next.is_empty() || next.len() > 256 || next.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid replacement instance",
            ));
        }
        self.0
            .execute(
                "UPDATE recovery SET phase='starting', replacement=?5
                 WHERE name=?1 AND session=?2 AND instance=?3 AND host=?4
                   AND instance<>?5 AND phase='stopped'",
                params![slot.name, slot.session, slot.instance, &slot.host, next],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// The owner proved either that the OS did not start the replacement
    /// or that the exact replacement subsequently retired. Uncertainty
    /// retains the claim.
    pub(in crate::session) fn release_launch(
        &self,
        name: &str,
        session: &str,
        next: &str,
    ) -> io::Result<bool> {
        self.0
            .execute(
                "UPDATE recovery SET phase='stopped', replacement=NULL
             WHERE name=?1 AND session=?2 AND replacement=?3 AND phase='starting'",
                [name, session, next],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// Finish only after observing the declared replacement on this node.
    pub(in crate::session) fn finish(
        &self,
        name: &str,
        session: &str,
        next: &str,
    ) -> io::Result<bool> {
        self.0
            .execute(
                "DELETE FROM recovery
             WHERE name=?1 AND session=?2 AND replacement=?3 AND phase='starting'",
                [name, session, next],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn original_slot() -> Slot {
        Slot {
            name: "worker".into(),
            session: "logical".into(),
            instance: "execution-1".into(),
            host: [1; 16],
            provider: "codex".into(),
            conversation: "a99ea9e2-7cbb-4ee4-9837-3b0ac25ab239".into(),
            remote_input_disabled: true,
            phase: Phase::Stopping,
        }
    }

    #[test]
    fn only_the_exact_old_execution_can_authorize_a_new_one() {
        let directory = tempfile::tempdir().unwrap();
        let scope = directory.path().join("node");
        let open = || Journal::open(&scope).unwrap();

        let original = original_slot();
        assert!(open().begin(&original).unwrap());
        assert!(!open().begin(&original).unwrap());
        assert_eq!(open().find("worker").unwrap(), Some(original.clone()));
        assert!(!open().admits_launch("worker", "fresh-id", None).unwrap());
        assert!(!open()
            .admits_launch("worker", "logical", Some("execution-2"))
            .unwrap());
        assert!(open().admits_launch("unrelated", "fresh-id", None).unwrap());
        assert!(!open().claim(&original, "execution-2").unwrap());

        let mut wrong = original.clone();
        wrong.instance = "wrong-execution".into();
        assert!(!open().record_stop(&wrong).unwrap());
        wrong.instance.clone_from(&original.instance);
        wrong.host = [2; 16];
        assert!(!open().record_stop(&wrong).unwrap());
        assert!(open().record_stop(&original).unwrap());
        assert!(!open().claim(&wrong, "execution-2").unwrap());
        assert!(!open().claim(&original, "execution-1").unwrap());
        assert!(open().claim(&original, "execution-2").unwrap());
        assert!(!open().claim(&original, "execution-3").unwrap());
        let record = open().find("worker").unwrap().unwrap();
        assert_eq!(record.session, original.session);
        assert_eq!(record.conversation, original.conversation);
        assert_eq!(record.phase, Phase::Starting("execution-2".into()));
        assert!(open()
            .admits_launch("worker", "logical", Some("execution-2"))
            .unwrap());
        assert!(!open()
            .admits_launch("worker", "logical", Some("wrong-execution"))
            .unwrap());
        assert!(!open()
            .admits_launch("worker", "wrong-logical", Some("execution-2"))
            .unwrap());
        assert!(!open().admits_launch("worker", "logical", None).unwrap());
    }

    #[test]
    fn only_the_claimed_replacement_can_complete_or_release_the_slot() {
        let directory = tempfile::tempdir().unwrap();
        let scope = directory.path().join("node");
        let open = || Journal::open(&scope).unwrap();
        let original = original_slot();
        assert!(open().begin(&original).unwrap());
        assert!(open().record_stop(&original).unwrap());
        assert!(open().claim(&original, "execution-2").unwrap());
        assert!(!open().finish("worker", "logical", "execution-3").unwrap());
        assert!(!open()
            .finish("worker", "different-logical", "execution-2")
            .unwrap());
        assert!(!open()
            .release_launch("worker", "logical", "execution-3")
            .unwrap());
        assert!(open()
            .release_launch("worker", "logical", "execution-2")
            .unwrap());
        assert_eq!(
            open().find("worker").unwrap().unwrap().phase,
            Phase::Stopped
        );
        assert!(open().claim(&original, "execution-3").unwrap());
        assert!(!open().finish("worker", "logical", "execution-2").unwrap());
        assert!(open().finish("worker", "logical", "execution-3").unwrap());
        assert_eq!(open().find("worker").unwrap(), None);
    }
}
