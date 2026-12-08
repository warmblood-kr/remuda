//! Drive, document display and native previews.
pub(crate) mod browser;
mod media;
pub(crate) mod web;
#[cfg(any(target_os = "macos", windows, target_os = "ios", target_os = "android"))]
mod preview_protocol;
#[cfg(any(target_os = "macos", windows, target_os = "ios"))]
pub(crate) mod webview;
#[cfg(target_os = "android")]
#[path = "document/webview_android.rs"]
pub(crate) mod webview;
