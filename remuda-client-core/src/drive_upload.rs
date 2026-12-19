//! One uploader for workspace clients, independent of the file picker and transport.

use crate::document::wire::Reply;
use base64::{engine::general_purpose::STANDARD, Engine};
use remuda_core::drive::{
    validate_path, Upload, UploadReply, VfsUri, MAX_BLOB_BYTES, UPLOAD_CHUNK_BYTES,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    path::Path,
    time::Duration,
};

fn destination(directory: Option<&str>, path: &Path) -> Result<String, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("This file does not have a supported name.")?;
    validate_path(name).map_err(|error| error.to_string())?;
    match directory {
        None => Ok(VfsUri::format("", name)),
        Some(directory) => {
            let folder = VfsUri::parse(directory).map_err(|error| error.to_string())?;
            let path = format!("{}/{name}", folder.path);
            validate_path(&path).map_err(|error| error.to_string())?;
            Ok(VfsUri::format(
                folder.cluster.as_deref().unwrap_or_default(),
                &path,
            ))
        }
    }
}

pub fn upload_file(
    path: &Path,
    directory: Option<&str>,
    send: impl FnMut(Upload) -> io::Result<Reply>,
) -> Result<String, String> {
    let uri = destination(directory, path)?;
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err("Choose a regular local file to upload.".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("Choose a regular local file to upload.".into());
    }
    upload(file, metadata.len(), &uri, send)?;
    Ok(uri)
}

/// Send a caller's in-memory content without granting access to local files.
pub fn upload_bytes(
    bytes: &[u8],
    uri: &str,
    send: impl FnMut(Upload) -> io::Result<Reply>,
) -> Result<(), String> {
    VfsUri::parse(uri).map_err(|error| error.to_string())?;
    upload(bytes, bytes.len() as u64, uri, send)
}

fn upload(
    mut source: impl Read,
    size: u64,
    uri: &str,
    mut send: impl FnMut(Upload) -> io::Result<Reply>,
) -> Result<(), String> {
    if size > MAX_BLOB_BYTES {
        return Err(format!(
            "Drive uploads can be at most {} MiB.",
            MAX_BLOB_BYTES >> 20
        ));
    }
    let id = crate::new_request_id().map_err(|error| error.to_string())?;
    let transfer = (|| {
        expect(
            &mut send,
            Upload::Begin {
                id: id.clone(),
                uri: uri.to_owned(),
                size,
            },
            UploadReply::Accepted,
        )?;
        let mut buffer = vec![0; UPLOAD_CHUNK_BYTES];
        let mut offset = 0;
        while offset < size {
            let len = (size - offset).min(buffer.len() as u64) as usize;
            source
                .read_exact(&mut buffer[..len])
                .map_err(|error| format!("Could not read local file: {error}"))?;
            expect(
                &mut send,
                Upload::Chunk {
                    id: id.clone(),
                    offset,
                    data: STANDARD.encode(&buffer[..len]),
                },
                UploadReply::Accepted,
            )?;
            offset += len as u64;
        }
        if source
            .read(&mut buffer[..1])
            .map_err(|error| error.to_string())?
            != 0
        {
            return Err("The local file grew during upload. Try again.".into());
        }
        expect(
            &mut send,
            Upload::Finish { id: id.clone() },
            UploadReply::Stored,
        )
    })();
    if transfer.is_err() {
        let _ = send(Upload::Cancel { id });
    }
    transfer
}

fn expect(
    send: &mut impl FnMut(Upload) -> io::Result<Reply>,
    operation: Upload,
    expected: UploadReply,
) -> Result<(), String> {
    // Only retry an explicit admission refusal. A lost commit reply is ambiguous.
    for attempt in 0..=4 {
        match send(operation.clone()) {
            Ok(Reply::Upload(reply)) if reply == expected => return Ok(()),
            Ok(Reply::Upload(UploadReply::Busy)) if attempt < 4 => {
                std::thread::sleep(Duration::from_millis(50 << attempt));
            }
            Ok(Reply::Upload(UploadReply::Busy)) => return Err("Drive is busy. Try again.".into()),
            Ok(Reply::Upload(UploadReply::Exists)) => {
                return Err("A file with that name already exists in this folder.".into())
            }
            Ok(Reply::Denied) => return Err("Drive requires terminal input permission.".into()),
            Ok(Reply::Upload(UploadReply::Invalid)) => {
                return Err("Drive refused this upload. Check the file name and try again.".into())
            }
            Ok(Reply::Upload(UploadReply::Unavailable)) => {
                return Err("Drive could not store the file.".into())
            }
            Ok(_) => return Err("The connected node did not accept the Drive upload.".into()),
            Err(error) if matches!(operation, Upload::Finish { .. }) => {
                return Err(format!("Upload unconfirmed. Refresh Drive to check whether the file was stored. {error}"));
            }
            Err(error) => return Err(format!("Could not upload to Drive: {error}")),
        }
    }
    unreachable!("the final attempt always returns")
}
