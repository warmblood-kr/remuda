//! Directory entries and continuation pages shared by Drive clients and wire adapters.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DriveEntry {
    pub name: String,
    pub uri: String,
    pub is_directory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Unix seconds from the winning Drive revision. Unknown on older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u64>,
}

impl DriveEntry {
    /// A selected file uploads into its parent; a selected folder is the destination.
    pub fn upload_directory(&self) -> Option<&str> {
        if self.is_directory {
            return Some(&self.uri);
        }
        let (parent, _) = self.uri.rsplit_once('/')?;
        remuda_core::drive::VfsUri::parse(parent)
            .ok()
            .map(|_| parent)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DriveListing {
    pub directory: Option<String>,
    pub entries: Vec<DriveEntry>,
    pub complete: bool,
    pub next: Option<String>,
}

impl DriveListing {
    pub fn append_page(&mut self, next: Self) {
        self.entries.extend(next.entries);
        self.complete = next.complete;
        self.next = next.next;
    }
}
