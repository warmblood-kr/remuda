//! Compose document window delivery with the daemon's peer and Drive access.

use crate::cluster::operator::browser::{self, Operation};
use crate::document::delivery::{
    wire::{self, Reply},
    WorkspaceDelivery,
};
use remuda_core::protocol::{Response, WorkspaceDocumentOp};

pub(super) fn respond_local(
    delivery: &WorkspaceDelivery,
    operation: WorkspaceDocumentOp,
) -> Response {
    let answer = match operation {
        WorkspaceDocumentOp::Upload(operation) => Reply::Upload(crate::drive::upload::respond(
            crate::drive::upload::Uploader::Workspace,
            operation,
        )),
        WorkspaceDocumentOp::Peers => {
            let peers = crate::cluster::membership::nodes::load()
                .ok()
                .flatten()
                .map_or_else(Vec::new, |(local, registry)| {
                    registry
                        .authorized_nodes
                        .into_iter()
                        .filter(|peer| {
                            peer.node_fp != local.node_fp
                                && peer.endpoint.is_some()
                                && peer.state
                                    == crate::cluster::membership::registry::NodeState::Admitted
                        })
                        .take(16)
                        .map(|peer| peer.node_fp)
                        .collect()
                });
            Reply::WorkspacePeers(peers)
        }
        WorkspaceDocumentOp::List { directory, after } => {
            match browser::list_local_drive(directory.as_deref(), after.as_deref()) {
                Ok(listing) => Reply::Directory(listing),
                Err(_) => Reply::ReadFailed,
            }
        }
        WorkspaceDocumentOp::ReadChunk {
            uri,
            offset,
            revision,
        } => browser::workspace_document_read(&uri, offset, revision.as_deref()),
        operation => return wire::respond_local(delivery, operation),
    };
    wire::encode_reply(answer)
}

pub(super) fn respond_operator(
    delivery: &WorkspaceDelivery,
    operator_key: &[u8; 32],
    operation: WorkspaceDocumentOp,
) -> Response {
    match operation {
        WorkspaceDocumentOp::ReadChunk {
            uri,
            offset,
            revision,
        } => wire::encode_reply(browser::relay_published_document(Operation::ReadChunk {
            uri,
            offset,
            revision,
        })),
        operation => wire::respond_operator(delivery, operator_key, operation),
    }
}
