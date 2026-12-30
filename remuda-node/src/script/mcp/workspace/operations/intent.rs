//! A workspace tool process can die after dispatch. Commit before IPC and
//! never reclaim an ambiguous intent, even after the daemon's dedup ring expires.
use super::Selection;
use crate::cluster::storage;
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) enum Claim {
    New(Connection),
    Duplicate,
}

pub(super) fn reserve(target: &Selection, id: &str, text: &str) -> Result<Claim, String> {
    let dir = storage::cluster_state_dir()
        .map_err(|_| "input state unavailable")?
        .join("workspace-input");
    storage::private_directory(&dir).map_err(|_| "input directory unavailable")?;
    let path = dir.join("intents.sqlite3");
    storage::private_file(&path).map_err(|_| "input ledger unavailable")?;
    let fingerprint = serde_json::to_vec(&(&target.peer, &target.name, &target.instance, text))
        .map_err(|_| "invalid input identity")?;
    claim(&path, id, &Sha256::digest(fingerprint))
}

fn claim(path: &Path, id: &str, digest: &[u8]) -> Result<Claim, String> {
    let db = Connection::open(path).map_err(|_| "input ledger unavailable")?;
    db.execute_batch(
        "PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS intents(
           id TEXT PRIMARY KEY,
           fingerprint BLOB NOT NULL,
           ack INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|_| "input ledger unavailable")?;
    let inserted = db
        .execute(
            "INSERT INTO intents(id,fingerprint) VALUES(?1,?2) ON CONFLICT(id) DO NOTHING",
            params![id, digest],
        )
        .map_err(|_| "input reservation failed")?;
    if inserted == 1 {
        return Ok(Claim::New(db));
    }
    let (same, ack): (bool, bool) = db
        .query_row(
            "SELECT fingerprint=?2,ack FROM intents WHERE id=?1",
            params![id, digest],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| "input ledger unavailable")?;
    match (same, ack) {
        (false, _) => Err("request_id already bound to different input or target".into()),
        (true, false) => Err(format!(
            "Input {id} already reserved, outcome unknown. Inspect the session before taking further action."
        )),
        (true, true) => Ok(Claim::Duplicate),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lost_reply_and_restart_cannot_reopen_an_intent() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("input.db");
        let Claim::New(db) = claim(&p, "a", b"one").unwrap() else {
            panic!()
        };
        assert!(claim(&p, "a", b"one").is_err());
        drop(db);
        assert!(claim(&p, "a", b"one").is_err());
        assert!(claim(&p, "a", b"two").is_err());
    }
}
