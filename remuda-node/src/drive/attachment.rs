//! Content-addressed files shared in workspace conversations.

use super::{
    replication,
    store::{sha256_hex, VfsError, VfsStore},
};
use crate::document::delivery::wire::{decode_reply, Reply};
use remuda_client_core::inbox::AttachmentPublication;
use remuda_core::{
    drive::{VfsEntry, VfsUri, ATTACHMENT_DIRECTORY},
    protocol::{Request, WorkspaceDocumentOp},
};
use std::time::{Duration, Instant};

pub const MAX_BYTES: usize = 16 * 1024 * 1024;
const SHARE_TIMEOUT: Duration = Duration::from_secs(20);

pub fn store(name: &str, bytes: &[u8]) -> Result<String, String> {
    match prepare(name, bytes)? {
        AttachmentPublication::Ready(uri) => Ok(uri),
        AttachmentPublication::Local { .. } => Err(UNCONFIRMED.into()),
    }
}

const UNCONFIRMED: &str = "No other Drive node confirmed a copy. Saved locally, no link attached. Retry when another node can read from this device.";

pub fn prepare(name: &str, bytes: &[u8]) -> Result<AttachmentPublication, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Attachments can be at most 16 MiB.".into());
    }
    let store = VfsStore::open_default().map_err(|error| error.to_string())?;
    let members = replication::members().map_err(|error| error.to_string())?;
    let settings = store.settings().map_err(|error| error.to_string())?;
    let minimum_copies = if members.admitted.len() > 1 { 2 } else { 1 };
    let (entry, uri) = persist(
        &store,
        name,
        bytes,
        settings.default_replicas.max(minimum_copies),
        &members.self_fp,
    )
    .map_err(|error| error.to_string())?;
    let notified = replication::push_entries(std::slice::from_ref(&entry));
    if minimum_copies > 1 && !confirm_shared_copy(&entry, &uri, &notified) {
        let link = uri.clone();
        let retry = Box::new(move || {
            let current = replication::members().map_err(|error| error.to_string())?;
            retry_share(
                &store,
                &current.self_fp,
                &settings.cluster_name,
                &entry,
                || {
                    let notified = replication::push_entries(std::slice::from_ref(&entry));
                    confirm_shared_copy(&entry, &link, &notified)
                },
            )
        });
        return Ok(AttachmentPublication::Local { uri, retry });
    }
    Ok(AttachmentPublication::Ready(uri))
}

// Reannounce only the exact locally verified entry. Never recreate a deleted
// attachment or accept a changed node, root, or revision on retry.
fn retry_share(
    store: &VfsStore,
    writer: &str,
    root: &str,
    entry: &VfsEntry,
    confirm: impl FnOnce() -> bool,
) -> Result<(), String> {
    let current = || {
        writer == entry.writer
            && store
                .settings()
                .is_ok_and(|settings| settings.cluster_name == root)
            && store
                .live_entry(&entry.path)
                .is_ok_and(|live| live.as_ref() == Some(entry))
    };
    let changed = "Attachment or Drive changed. Remove it and attach again.";
    if !current() {
        return Err(changed.into());
    }
    store
        .verify_blob(&entry.sha256)
        .map_err(|_| changed.to_owned())?;
    if !confirm() {
        return Err(UNCONFIRMED.into());
    }
    if !current() {
        return Err(changed.into());
    }
    Ok(())
}

/// Read the first chunk on another node. A cold read fetches and verifies the
/// full blob there before returning, independently of background replication.
fn confirm_shared_copy(entry: &VfsEntry, uri: &str, notified: &[replication::PushResult]) -> bool {
    let deadline = Instant::now() + SHARE_TIMEOUT;
    let request = Request::WorkspaceDocument(WorkspaceDocumentOp::ReadChunk {
        uri: uri.to_owned(),
        offset: 0,
        revision: Some(entry.sha256.clone()),
    });
    let placement = replication::placement_for(entry);
    let mut peers: Vec<_> = notified.iter().filter(|peer| peer.reached).collect();
    peers.sort_by_key(|peer| !placement.contains(&peer.peer_fp));
    let count = peers.len();
    peers.into_iter().enumerate().any(|(i, peer)| {
        let now = Instant::now();
        let Some(until) = peer_deadline(now, deadline, count - i) else {
            return false;
        };
        matches!(
            replication::request_peer_until(&peer.peer_fp, &request, Some(until))
                .ok()
                .and_then(|response| decode_reply(response).ok()),
            Some(Reply::Chunk(chunk)) if chunk.revision == entry.sha256 && chunk.size == entry.size
        )
    })
}

// A stalled first peer must not consume the entire confirmation budget.
// Keep at least half the remaining time for each attempted cold read.
fn peer_deadline(now: Instant, deadline: Instant, remaining: usize) -> Option<Instant> {
    let budget = deadline.checked_duration_since(now)?;
    if budget.is_zero() {
        return None;
    }
    Some(if remaining > 1 {
        now + budget / 2
    } else {
        deadline
    })
}

fn persist(
    store: &VfsStore,
    name: &str,
    bytes: &[u8],
    replicas: u8,
    writer: &str,
) -> Result<(VfsEntry, String), VfsError> {
    let path = content_path(name, bytes);
    let entry = store.put(&path, bytes, replicas, writer)?;
    Ok((entry, VfsUri::format("", &path)))
}

fn content_path(name: &str, bytes: &[u8]) -> String {
    let digest = sha256_hex(bytes);
    let safe: String = name
        .chars()
        .take(100)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim_matches('.');
    let safe = if safe.is_empty() { "attachment" } else { safe };
    format!("{ATTACHMENT_DIRECTORY}/{digest}/{safe}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_reserves_time_for_another_peer() {
        let start = Instant::now();
        let end = start + SHARE_TIMEOUT;
        let first = peer_deadline(start, end, 2).unwrap();
        assert!(start < first && first < end);
        assert_eq!(peer_deadline(first, end, 1), Some(end));
        assert_eq!(peer_deadline(end, end, 1), None);
        assert_eq!(peer_deadline(start, end, 1), Some(end));
    }

    #[test]
    fn retry_confirms_the_original_revision_without_rewriting_or_resurrecting_it() {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let dir = std::env::temp_dir().join(format!("remuda-retry-{}", sha256_hex(&id)));
        let store = VfsStore::open_at(&dir).unwrap();
        let root = store.settings().unwrap().cluster_name;
        let (entry, _) = persist(&store, "a.txt", b"fixture", 2, "source").unwrap();
        let retry = |ok| retry_share(&store, "source", &root, &entry, || ok);
        assert!(retry_share(&store, "other", &root, &entry, || panic!()).is_err());
        assert!(retry_share(&store, "source", "wrong", &entry, || panic!()).is_err());
        assert_eq!(retry(false).unwrap_err(), UNCONFIRMED);
        retry(true).unwrap();
        assert_eq!(
            store.live_entry(&entry.path).unwrap().as_ref(),
            Some(&entry)
        );
        assert!(retry_share(&store, "source", &root, &entry, || {
            store.delete(&entry.path, "source").unwrap();
            true
        })
        .is_err());
        assert!(retry(true).is_err());
        assert!(store.live_entry(&entry.path).unwrap().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_attachment_uri_cannot_be_rebound_to_other_bytes() {
        let mut test_id = [0; 16];
        getrandom::fill(&mut test_id).unwrap();
        let directory =
            std::env::temp_dir().join(format!("remuda-attachment-{}", sha256_hex(&test_id)));
        let store = VfsStore::open_at(&directory).unwrap();
        let (mut entry, uri) = persist(&store, "sample.png", b"first", 1, "source").unwrap();
        let parsed = VfsUri::parse(&uri).unwrap();
        assert!(
            parsed.cluster.is_none(),
            "workspace readers use local cluster URIs"
        );
        assert_eq!(entry.path, parsed.path);
        assert_eq!(store.read_blob(&entry.sha256).unwrap(), b"first");
        assert!(store.put(&parsed.path, b"changed", 1, "source").is_err());
        entry.sha256 = sha256_hex(b"changed");
        assert!(entry.validate().is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn attachments_use_content_identity_and_a_safe_file_name() {
        let path = content_path("../Image (one).png", b"first");
        assert!(path.ends_with("/_Image__one_.png"));
        assert!(remuda_core::drive::validate_path(&path).is_ok());
        assert_eq!(path, content_path("../Image (one).png", b"first"));
        assert_ne!(path, content_path("../Image (one).png", b"other"));
        assert_ne!(content_path("left.png", b"first"), path);
    }
}
