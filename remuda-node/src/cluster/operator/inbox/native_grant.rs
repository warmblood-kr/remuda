use super::{configured_owner_mailbox, read_grants, Grants, GRANTS_FILE, MAX_GRANTS_BYTES};
use crate::cluster::{
    configuration, identity,
    membership::{addressing, registry},
    storage,
};
use serde_json::{json, Value};
use std::{io, path::Path};

pub(crate) fn set_native_owner(node: &str, allow: bool) -> io::Result<()> {
    let directory = storage::cluster_state_dir()?.join("cluster");
    storage::verify_directory(&directory)?;
    let _lock = storage::StateLock::acquire(&directory)?;
    let local = identity::load_identity_at(&directory)?;
    let registry = registry::load_registry_at(&directory)?;
    let aliases = configuration::node_aliases_with(&registry)?;
    let peer = addressing::resolve_user_target(&registry.authorized_nodes, &aliases, node)?;
    if peer.node_fp == local.node_fp {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the local node already owns this inbox",
        ));
    }
    if allow && peer.state != registry::NodeState::Admitted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "peer node is revoked",
        ));
    }
    let mailbox = allow.then(configured_owner_mailbox).transpose()?;
    update_grants(&directory.join(GRANTS_FILE), &peer.node_fp, mailbox)
}

fn update_grants(path: &Path, peer: &str, mailbox: Option<String>) -> io::Result<()> {
    let mut config: Value = match read_grants(path) {
        Ok(bytes) => {
            serde_json::from_slice::<Grants>(&bytes).map_err(io::Error::other)?;
            serde_json::from_slice(&bytes).map_err(io::Error::other)?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && mailbox.is_some() => json!({}),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if mailbox.is_none() && config.get("native_owners").is_none() {
        return Ok(());
    }
    // Change only the receiver-owned mapping, preserving optional route policy.
    let owners = config
        .as_object_mut()
        .and_then(|object| {
            object
                .entry("native_owners")
                .or_insert_with(|| json!({}))
                .as_object_mut()
        })
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid operator inbox grants")
        })?;
    let changed = match mailbox {
        Some(id) => match owners.get(peer) {
            Some(existing) if existing.as_str() == Some(id.as_str()) => false,
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "peer is already granted access to a different inbox; revoke access first",
                ))
            }
            None => {
                owners.insert(peer.to_owned(), Value::String(id));
                true
            }
        },
        None => owners.remove(peer).is_some(),
    };
    if !changed {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(&config).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_GRANTS_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "operator inbox grants exceed the file limit",
        ));
    }
    storage::atomic_write(path, &bytes)
}
