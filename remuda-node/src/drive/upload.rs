//! Stage an authenticated upload and publish one complete VFS entry.

use super::{
    replication,
    store::{VfsErrorKind, VfsStore},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use remuda_core::drive::{Upload, UploadReply, MAX_BLOB_BYTES, UPLOAD_CHUNK_BYTES};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_ACTIVE: usize = 2;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) enum Uploader<'a> {
    Workspace,
    Paired(&'a str),
}

#[derive(Eq, Hash, PartialEq)]
struct UploadKey {
    peer: Option<String>,
    id: String,
}

struct Staged {
    path: String,
    size: u64,
    store: VfsStore,
    bytes: Vec<u8>,
    touched: Instant,
}

fn uploads() -> &'static Mutex<HashMap<UploadKey, Staged>> {
    static UPLOADS: OnceLock<Mutex<HashMap<UploadKey, Staged>>> = OnceLock::new();
    UPLOADS.get_or_init(Mutex::default)
}

fn expire_staged(uploads: &mut HashMap<UploadKey, Staged>) {
    uploads.retain(|_, file| file.touched.elapsed() < IDLE_TIMEOUT);
}

pub(crate) fn expire() {
    if let Ok(mut uploads) = uploads().try_lock() {
        expire_staged(&mut uploads);
    }
}

pub(crate) fn respond(uploader: Uploader<'_>, operation: Upload) -> UploadReply {
    let Ok(mut uploads) = uploads().lock() else {
        return UploadReply::Unavailable;
    };
    expire_staged(&mut uploads);
    let id = match &operation {
        Upload::Begin { id, .. }
        | Upload::Chunk { id, .. }
        | Upload::Finish { id }
        | Upload::Cancel { id } => id,
    };
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return UploadReply::Invalid;
    }
    let key = UploadKey {
        peer: match uploader {
            Uploader::Workspace => None,
            Uploader::Paired(peer) => Some(peer.to_owned()),
        },
        id: id.clone(),
    };
    match operation {
        Upload::Begin { uri, size, .. } => {
            if uploads.len() >= MAX_ACTIVE || uploads.contains_key(&key) {
                return UploadReply::Busy;
            }
            if size > MAX_BLOB_BYTES {
                return UploadReply::Invalid;
            }
            let Ok(store) = VfsStore::open_default() else {
                return UploadReply::Unavailable;
            };
            let Ok(uri) = store.parse_uri(&uri) else {
                return UploadReply::Invalid;
            };
            match store.live_entry(&uri.path) {
                Ok(Some(_)) => return UploadReply::Exists,
                Err(_) => return UploadReply::Unavailable,
                Ok(None) => {}
            }
            uploads.insert(
                key,
                Staged {
                    path: uri.path,
                    size,
                    store,
                    bytes: Vec::new(),
                    touched: Instant::now(),
                },
            );
            UploadReply::Accepted
        }
        Upload::Chunk { offset, data, .. } => match uploads.get_mut(&key) {
            Some(staged) => staged.append(offset, &data),
            None => UploadReply::Invalid,
        },
        Upload::Finish { .. } => match uploads.remove(&key) {
            Some(staged) if staged.bytes.len() as u64 == staged.size => staged.store(),
            _ => UploadReply::Invalid,
        },
        Upload::Cancel { .. } => {
            uploads.remove(&key);
            UploadReply::Accepted
        }
    }
}

impl Staged {
    fn append(&mut self, offset: u64, data: &str) -> UploadReply {
        if offset != self.bytes.len() as u64 || data.len() > UPLOAD_CHUNK_BYTES.div_ceil(3) * 4 {
            return UploadReply::Invalid;
        }
        let Ok(bytes) = STANDARD.decode(data) else {
            return UploadReply::Invalid;
        };
        let expected = (self.size - offset).min(UPLOAD_CHUNK_BYTES as u64);
        if expected == 0 || bytes.len() as u64 != expected {
            return UploadReply::Invalid;
        }
        if self.bytes.try_reserve(bytes.len()).is_err() {
            return UploadReply::Unavailable;
        }
        self.bytes.extend_from_slice(&bytes);
        self.touched = Instant::now();
        UploadReply::Accepted
    }

    fn store(self) -> UploadReply {
        let (Ok(members), Ok(settings)) = (replication::members(), self.store.settings()) else {
            return UploadReply::Unavailable;
        };
        match self.store.put_new(
            &self.path,
            &self.bytes,
            settings.default_replicas,
            &members.self_fp,
        ) {
            Ok(entry) => {
                replication::announce_upload(entry);
                UploadReply::Stored
            }
            Err(error) if error.kind == VfsErrorKind::Exists => UploadReply::Exists,
            Err(error) if error.kind == VfsErrorKind::BadUri => UploadReply::Invalid,
            Err(_) => UploadReply::Unavailable,
        }
    }
}
