//! Node operations selected with the workspace connection.

use crate::{fetch_node_status, ssh_workspace::SshWorkspace};
use remuda_core::protocol::{NodeMetrics, Request, Response};
use remuda_native::node_status::Node;
use std::io;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum NodeTarget {
    Primary,
    Peer(String),
}

impl NodeTarget {
    pub(super) fn from_peer(peer: Option<&str>) -> Self {
        peer.map_or(Self::Primary, |fingerprint| Self::Peer(fingerprint.into()))
    }

    fn native(self) -> Node {
        match self {
            Self::Primary => Node::Local(remuda_native::daemon::socket_path("default")),
            Self::Peer(fingerprint) => Node::Peer(fingerprint),
        }
    }
}

pub(super) enum NodeOperation {
    Status,
    ForceClose { name: String, instance_id: String },
}

impl NodeOperation {
    pub(super) fn request(self) -> Request {
        match self {
            Self::Status => Request::NodeStatus,
            Self::ForceClose { name, instance_id } => Request::ForceClose {
                name,
                instance_id,
                confirm: true,
            },
        }
    }
}

pub(super) trait NodeOperations: Send + Sync {
    fn can_force_close(&self, target: &NodeTarget) -> bool;
    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>>;
    fn force_close(
        &self,
        target: NodeTarget,
        name: String,
        instance_id: String,
    ) -> io::Result<Response>;
}

pub(super) struct NativeNodeOperations {
    pub(super) local_force_close: bool,
}

impl NodeOperations for NativeNodeOperations {
    fn can_force_close(&self, target: &NodeTarget) -> bool {
        self.local_force_close || matches!(target, NodeTarget::Peer(_))
    }

    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>> {
        fetch_node_status(target.native())
    }

    fn force_close(
        &self,
        target: NodeTarget,
        name: String,
        instance_id: String,
    ) -> io::Result<Response> {
        target.native().force_close(name, instance_id)
    }
}

impl NodeOperations for SshWorkspace {
    fn can_force_close(&self, _target: &NodeTarget) -> bool {
        self.node_operations
    }

    fn status(&self, target: NodeTarget) -> io::Result<Option<NodeMetrics>> {
        match self.node_operations_request(target, NodeOperation::Status)? {
            Response::NodeStatus(sample) => Ok(sample),
            Response::Error(reason) => Err(io::Error::other(reason)),
            _ => Err(io::Error::other("node status unavailable")),
        }
    }

    fn force_close(
        &self,
        target: NodeTarget,
        name: String,
        instance_id: String,
    ) -> io::Result<Response> {
        self.node_operations_request(target, NodeOperation::ForceClose { name, instance_id })
    }
}
