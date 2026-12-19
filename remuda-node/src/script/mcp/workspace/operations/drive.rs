use super::Workspace;
use remuda_client_core::{
    document::wire::{self, Reply},
    drive_upload,
};
use remuda_core::{
    drive::VfsUri,
    protocol::{Request, WorkspaceDocumentOp},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;

const MAX_TEXT_BYTES: u64 = 32 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::script::mcp::workspace) struct DriveList {
    directory: Option<String>,
    after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::script::mcp::workspace) struct DriveRead {
    uri: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::script::mcp::workspace) struct DriveWrite {
    uri: String,
    text: String,
}

impl Workspace<'_> {
    pub(in crate::script::mcp::workspace) fn list_drive(
        &self,
        args: DriveList,
    ) -> Result<Value, String> {
        let directory = self.profile.drive_uri(args.directory.as_deref(), true)?;
        let response = self
            .document(WorkspaceDocumentOp::List {
                directory: Some(directory.clone()),
                after: args.after,
            })
            .map_err(|error| error.to_string())?;
        let Reply::Directory(mut listing) = response else {
            return Err("Drive directory is unavailable".into());
        };
        listing.directory = Some(directory);
        for entry in &mut listing.entries {
            let path = VfsUri::parse(&entry.uri)
                .map_err(|error| error.to_string())?
                .path;
            entry.uri = VfsUri::format("", &path);
        }
        serde_json::to_value(listing).map_err(|error| error.to_string())
    }

    pub(in crate::script::mcp::workspace) fn read_drive(
        &self,
        args: DriveRead,
    ) -> Result<Value, String> {
        let uri = self.profile.drive_uri(Some(&args.uri), false)?;
        let bytes = wire::read_workspace(&uri, MAX_TEXT_BYTES, |request| self.document(request))
            .map_err(|error| error.to_string())?;
        let text = String::from_utf8(bytes).map_err(|_| "Drive document is not UTF-8 text")?;
        Ok(json!({"uri": uri, "text": text}))
    }

    pub(in crate::script::mcp::workspace) fn write_drive(
        &self,
        args: DriveWrite,
    ) -> Result<Value, String> {
        let uri = self.profile.drive_uri(Some(&args.uri), false)?;
        if args.text.len() as u64 > MAX_TEXT_BYTES {
            return Err("Drive text exceeds 32 KiB".into());
        }
        drive_upload::upload_bytes(args.text.as_bytes(), &uri, |upload| {
            self.document(WorkspaceDocumentOp::Upload(upload))
        })?;
        Ok(json!({"uri": uri, "stored": true}))
    }

    fn document(&self, operation: WorkspaceDocumentOp) -> io::Result<Reply> {
        self.request(None, &Request::WorkspaceDocument(operation))
            .map_err(io::Error::other)
            .and_then(wire::decode_reply)
    }
}
