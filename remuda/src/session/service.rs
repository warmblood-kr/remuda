//! Session state for one execution node.

use remuda_core::Registry;
use std::path::Path;
use std::sync::Arc;

#[cfg(unix)]
use super::host::hosted::Hosting;

pub(crate) struct SessionService {
    registry: Arc<Registry>,
    #[cfg(unix)]
    hosts: Arc<Hosting>,
}

impl SessionService {
    pub(crate) fn for_socket(socket: &Path, registry: Arc<Registry>) -> Self {
        #[cfg(not(unix))]
        let _ = socket;
        Self {
            registry,
            #[cfg(unix)]
            hosts: Arc::new(Hosting::for_socket(socket)),
        }
    }

    pub(crate) fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    #[cfg(unix)]
    pub(crate) fn hosts(&self) -> &Arc<Hosting> {
        &self.hosts
    }
}
