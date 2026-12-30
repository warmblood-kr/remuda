//! Reads within one already authorized binding. Callers retain their own URI
//! parsing, grants, limits and response formats. A miss never selects a new root.
use super::{
    replication,
    store::{VfsError, VfsErrorKind, VfsResult, VfsStore},
};
use remuda_core::drive::VfsEntry;

pub(crate) trait ReadProvider<Request> {
    type Entry;
    type Error;
    fn resolve(&self, request: Request) -> Result<Self::Entry, Self::Error>;
    fn load(&self, entry: &Self::Entry) -> Result<Vec<u8>, Self::Error>;

    fn read(&self, request: Request) -> Result<(Self::Entry, Vec<u8>), Self::Error> {
        let entry = self.resolve(request)?;
        let bytes = self.load(&entry)?;
        Ok((entry, bytes))
    }
}

type Repair = fn(&VfsStore, &VfsEntry) -> VfsResult<Vec<u8>>;

pub(crate) struct Builtin<'a> {
    store: &'a VfsStore,
    repair: Option<Repair>,
}

impl<'a> Builtin<'a> {
    pub(crate) fn local(store: &'a VfsStore) -> Self {
        Self {
            store,
            repair: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_repair(store: &'a VfsStore, repair: Repair) -> Self {
        Self {
            store,
            repair: Some(repair),
        }
    }

    pub(crate) fn cluster(store: &'a VfsStore) -> Self {
        Self {
            store,
            repair: Some(replication::fetch_blob),
        }
    }

    pub(crate) fn document(store: &'a VfsStore) -> Self {
        Self {
            store,
            repair: Some(replication::fetch_document_blob),
        }
    }
}

impl ReadProvider<&str> for Builtin<'_> {
    type Entry = VfsEntry;
    type Error = VfsError;

    fn resolve(&self, path: &str) -> VfsResult<VfsEntry> {
        self.store
            .load_index()?
            .live(path)
            .cloned()
            .ok_or_else(|| VfsError::new(VfsErrorKind::NotFound, format!("no file at {path}")))
    }

    fn load(&self, entry: &VfsEntry) -> VfsResult<Vec<u8>> {
        match (self.store.read_blob(&entry.sha256), self.repair) {
            (Err(error), Some(fetch))
                if matches!(error.kind, VfsErrorKind::NotLocal | VfsErrorKind::Corrupt) =>
            {
                fetch(self.store, entry)
            }
            (result, _) => result,
        }
    }
}

#[cfg(test)]
pub(super) mod contract;
