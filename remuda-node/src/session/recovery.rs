//! Durable authorization for one stop/resume of a managed session.

use super::host::RecoveryInventory;
use rusqlite::{params, Connection, OptionalExtension};
use std::io;
use std::path::Path;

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
    pub phase: Phase,
}

/// A separate durable store leaves older session hosts' shared inventory
/// readable. Only the node recovery controller may assert process outcomes.
pub(in crate::session) struct Journal(Connection);

impl Journal {
    pub(in crate::session) fn open(directory: &Path) -> io::Result<Self> {
        let connection = crate::platform::sqlite::open(directory, "agent-recovery.db")?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS recovery (
                   name TEXT PRIMARY KEY NOT NULL,
                   session TEXT NOT NULL UNIQUE,
                   instance TEXT NOT NULL,
                   host BLOB NOT NULL CHECK (length(host) = 16),
                   provider TEXT NOT NULL,
                   conversation TEXT NOT NULL,
                   phase TEXT NOT NULL CHECK (phase IN ('stopping', 'stopped', 'starting')),
                   replacement TEXT,
                   CHECK ((phase = 'starting') = (replacement IS NOT NULL))
                 ) STRICT;",
            )
            .map_err(io::Error::other)?;
        Ok(Self(connection))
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
                "INSERT INTO recovery (name,session,instance,host,provider,conversation,phase)
             VALUES (?1,?2,?3,?4,?5,?6,'stopping') ON CONFLICT DO NOTHING",
                params![
                    slot.name,
                    slot.session,
                    slot.instance,
                    &slot.host,
                    slot.provider,
                    slot.conversation
                ],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    pub(in crate::session) fn find(&self, name: &str) -> io::Result<Option<Slot>> {
        self.0
            .query_row(
                "SELECT name,session,instance,host,provider,conversation,phase,replacement
             FROM recovery WHERE name=?1",
                [name],
                |row| {
                    let state: String = row.get(6)?;
                    let phase = match state.as_str() {
                        "stopping" => Phase::Stopping,
                        "stopped" => Phase::Stopped,
                        "starting" => Phase::Starting(row.get(7)?),
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    };
                    Ok(Slot {
                        name: row.get(0)?,
                        session: row.get(1)?,
                        instance: row.get(2)?,
                        host: row.get(3)?,
                        provider: row.get(4)?,
                        conversation: row.get(5)?,
                        phase,
                    })
                },
            )
            .optional()
            .map_err(io::Error::other)
    }

    /// Promote only a retired host that reported exit of this exact execution.
    /// Absence from inventory (including an evicted tombstone) gives no proof.
    pub(in crate::session) fn reconcile_stop(
        &self,
        slot: &Slot,
        inventory: &RecoveryInventory,
    ) -> io::Result<bool> {
        if inventory.entries.contains_key(&slot.name)
            || !inventory.tombstones.iter().any(|done| {
                done.name == slot.name
                    && done.identity.session == slot.session
                    && done.identity.instance == slot.instance
                    && done.identity.host == slot.host
                    && done.generation != 0
            })
        {
            return Ok(false);
        }
        self.record_stop(slot)
    }

    fn record_stop(&self, slot: &Slot) -> io::Result<bool> {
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
    pub(in crate::session) fn claim(
        &self,
        name: &str,
        instance: &str,
        next: &str,
    ) -> io::Result<bool> {
        if next.is_empty() || next.len() > 256 || next.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid replacement instance",
            ));
        }
        self.0
            .execute(
                "UPDATE recovery SET phase='starting', replacement=?3
             WHERE name=?1 AND instance=?2 AND instance<>?3 AND phase='stopped'",
                [name, instance, next],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// The owning launcher may release its claim only after observing that
    /// the OS did not start the replacement. An uncertain launch stays claimed.
    pub(in crate::session) fn refused_launch(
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

    #[test]
    fn only_the_exact_old_execution_can_authorize_a_new_one() {
        let directory = tempfile::tempdir().unwrap();
        let scope = directory.path().join("node");
        let open = || Journal::open(&scope).unwrap();

        let original = Slot {
            name: "worker".into(),
            session: "logical".into(),
            instance: "execution-1".into(),
            host: [1; 16],
            provider: "codex".into(),
            conversation: "a99ea9e2-7cbb-4ee4-9837-3b0ac25ab239".into(),
            phase: Phase::Stopping,
        };
        assert!(open().begin(&original).unwrap());
        assert!(!open().begin(&original).unwrap());
        assert_eq!(open().find("worker").unwrap(), Some(original.clone()));
        assert!(!open()
            .claim("worker", "execution-1", "execution-2")
            .unwrap());

        let mut wrong = original.clone();
        wrong.instance = "wrong-execution".into();
        assert!(!open().record_stop(&wrong).unwrap());
        wrong.instance.clone_from(&original.instance);
        wrong.host = [2; 16];
        assert!(!open().record_stop(&wrong).unwrap());
        assert!(open().record_stop(&original).unwrap());
        assert!(!open()
            .claim("worker", "wrong-execution", "execution-2")
            .unwrap());
        assert!(!open()
            .claim("worker", "execution-1", "execution-1")
            .unwrap());
        assert!(open()
            .claim("worker", "execution-1", "execution-2")
            .unwrap());
        assert!(!open()
            .claim("worker", "execution-1", "execution-3")
            .unwrap());
        let record = open().find("worker").unwrap().unwrap();
        assert_eq!(record.session, original.session);
        assert_eq!(record.conversation, original.conversation);
        assert_eq!(record.phase, Phase::Starting("execution-2".into()));

        assert!(!open().finish("worker", "logical", "execution-3").unwrap());
        assert!(!open()
            .finish("worker", "different-logical", "execution-2")
            .unwrap());
        assert!(!open()
            .refused_launch("worker", "logical", "execution-3")
            .unwrap());
        assert!(open()
            .refused_launch("worker", "logical", "execution-2")
            .unwrap());
        assert_eq!(
            open().find("worker").unwrap().unwrap().phase,
            Phase::Stopped
        );
        assert!(open()
            .claim("worker", "execution-1", "execution-3")
            .unwrap());
        assert!(!open().finish("worker", "logical", "execution-2").unwrap());
        assert!(open().finish("worker", "logical", "execution-3").unwrap());
        assert_eq!(open().find("worker").unwrap(), None);
    }
}
