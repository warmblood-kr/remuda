//! Content-addressed files shared in workspace conversations.

use super::{
    replication,
    store::{sha256_hex, VfsStore},
};
use remuda_core::drive::{VfsUri, ATTACHMENT_DIRECTORY};

pub const MAX_BYTES: usize = 16 * 1024 * 1024;

pub fn store(name: &str, bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Attachments can be at most 16 MiB.".into());
    }
    let store = VfsStore::open_default().map_err(|error| error.to_string())?;
    let (identity, _) = crate::cluster::membership::nodes::load()
        .map_err(|error| error.to_string())?
        .ok_or("Join a cluster to attach files.")?;
    let settings = store.settings().map_err(|error| error.to_string())?;
    let path = content_path(name, bytes);
    let entry = store
        .put(&path, bytes, settings.default_replicas, &identity.node_fp)
        .map_err(|error| error.to_string())?;
    replication::push_entries(&[entry]);
    Ok(VfsUri::format(&settings.cluster_name, &path))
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
    fn an_attachment_uri_cannot_be_rebound_to_other_bytes() {
        let mut test_id = [0; 16];
        getrandom::fill(&mut test_id).unwrap();
        let directory =
            std::env::temp_dir().join(format!("remuda-attachment-{}", sha256_hex(&test_id)));
        let store = VfsStore::open_at(&directory).unwrap();
        let path = content_path("sample.png", b"first");
        assert!(store.put(&path, b"first", 1, "source").is_ok());
        assert!(store.put(&path, b"changed", 1, "source").is_err());
        let mut entry = store.put(&path, b"first", 1, "source").unwrap();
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
