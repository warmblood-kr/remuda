//! Historical network paths for callers of the cluster and connection modules.

pub use crate::cluster::membership::join;
pub use crate::cluster::operator::{browser, pairing as paired_workspace};
pub use crate::cluster::remote as cluster_client;
pub(crate) use crate::cluster::transport::peer_link;
pub use crate::cluster::transport::{advertise_addr, frame, listener, replay};
pub use crate::connection::http as http_client;
pub use crate::document::delivery::wire as workspace_documents;

pub use crate::cluster::membership::replication::{
    REGISTRY_REPLICATION_PAGE_ENTRIES, REGISTRY_REPLICATION_PAGE_MAX_BYTES,
};

pub use http_client::{HttpClient, HttpRequest, HttpResponse, HttpTask};

#[cfg(any(test, feature = "http-test-support"))]
pub use crate::connection::testing;
