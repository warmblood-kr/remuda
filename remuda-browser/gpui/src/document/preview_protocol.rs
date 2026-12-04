//! Resource policy shared by native document surfaces.

use remuda::document::web::{Origin, Page};
use remuda::drive::store::MAX_BLOB_BYTES;
use std::sync::Arc;

pub(crate) type ReadAsset = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

pub(crate) fn enabled() -> bool {
    !std::env::var("REMUDA_NATIVE_DOCUMENT_WEBVIEW")
        .is_ok_and(|value| value == "false" || value == "0")
}

pub(crate) fn read(
    origin: &Origin,
    url: &str,
    page: &Page,
    asset: &ReadAsset,
) -> Option<(&'static str, Vec<u8>)> {
    if origin.is_page(url) {
        let (mime, bytes) = page.response(url);
        return Some((mime, bytes.to_vec()));
    }
    let (mime, uri) = origin.asset(url)?;
    let bytes = asset(&uri)?;
    (bytes.len() as u64 <= MAX_BLOB_BYTES).then_some((mime, bytes))
}
