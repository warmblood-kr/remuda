use super::{
    configured_or_provisioned_owner, provision_owner_mailbox_locked, read_grants, Grants,
    GRANTS_FILE, MAX_GRANTS_BYTES,
};
use crate::cluster::{
    configuration, identity,
    membership::{addressing, registry},
    storage,
};
use serde_json::{json, Map, Value};
use std::{io, path::Path};

pub(super) fn lock() -> io::Result<storage::StateLock> {
    let directory = storage::cluster_state_dir()?.join("cluster");
    storage::verify_directory(&directory)?;
    storage::StateLock::acquire_named(&directory, "operator-inbox.lock")
}

pub(crate) fn set_native_owner(node: &str, allow: bool) -> io::Result<()> {
    let directory = storage::cluster_state_dir()?.join("cluster");
    storage::verify_directory(&directory)?;
    let _grant = lock()?;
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
    change_grants(&directory.join(GRANTS_FILE), |grants| {
        if allow {
            let mailbox =
                configured_or_provisioned_owner(|| provision_owner_mailbox_locked(&directory))?;
            grant(grants, &peer.node_fp, mailbox)
        } else {
            revoke(grants, &peer.node_fp)
        }
    })
}

pub(crate) fn set_native_access(enabled: bool) -> io::Result<()> {
    let directory = storage::cluster_state_dir()?.join("cluster");
    storage::verify_directory(&directory)?;
    let _grant = lock()?;
    let _lock = storage::StateLock::acquire(&directory)?;
    change_grants(&directory.join(GRANTS_FILE), |grants| {
        if enabled {
            grants.remove("native_member_access");
        } else {
            grants.insert("native_member_access".into(), Value::Bool(false));
        }
        Ok(())
    })
}

fn grant(grants: &mut Map<String, Value>, peer: &str, mailbox: String) -> io::Result<()> {
    let owners = grants.entry("native_owners").or_insert_with(|| json!({}));
    let owners = owners.as_object_mut().ok_or_else(invalid_grants)?;
    match owners.get(peer) {
        Some(existing) if existing.as_str() != Some(&mailbox) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "peer is already granted access to a different inbox; revoke access first",
            ));
        }
        Some(_) => {}
        None => {
            owners.insert(peer.to_owned(), Value::String(mailbox));
        }
    }
    if let Some(denied) = grants
        .get_mut("native_denied")
        .and_then(Value::as_array_mut)
    {
        denied.retain(|node| node.as_str() != Some(peer));
        if denied.is_empty() {
            grants.remove("native_denied");
        }
    }
    Ok(())
}

fn revoke(grants: &mut Map<String, Value>, peer: &str) -> io::Result<()> {
    if let Some(owners) = grants
        .get_mut("native_owners")
        .and_then(Value::as_object_mut)
    {
        owners.remove(peer);
    }
    let denied = grants.entry("native_denied").or_insert_with(|| json!([]));
    let denied = denied.as_array_mut().ok_or_else(invalid_grants)?;
    if !denied.iter().any(|node| node.as_str() == Some(peer)) {
        denied.push(Value::String(peer.to_owned()));
    }
    Ok(())
}

fn change_grants(
    path: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> io::Result<()>,
) -> io::Result<()> {
    let original: Map<String, Value> = match read_grants(path) {
        Ok(bytes) => {
            serde_json::from_slice::<Grants>(&bytes).map_err(io::Error::other)?;
            serde_json::from_slice(&bytes).map_err(io::Error::other)?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error),
    };
    // Edit only the receiver policy, preserving optional and paired settings on disk.
    let mut grants = original.clone();
    change(&mut grants)?;
    if grants == original {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(&grants).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_GRANTS_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "operator inbox grants exceed the file limit",
        ));
    }
    storage::atomic_write(path, &bytes)
}

fn invalid_grants() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid operator inbox grants")
}
