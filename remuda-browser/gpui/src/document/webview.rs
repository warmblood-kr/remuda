//! Native HTML preview backed by a document-scoped, read-only Drive origin.

#[cfg(not(target_os = "ios"))]
use gpui::IntoElement;
use gpui::{AnyElement, App, AppContext, Entity, Window};
#[cfg(target_os = "ios")]
mod ios;
use gpui_webview::WebView;
use remuda::document::web::{Navigation, Origin, Page};
use remuda::drive::store::MAX_BLOB_BYTES;
use std::{
    borrow::Cow,
    sync::{
        atomic::{AtomicU8, Ordering},
        mpsc, Arc,
    },
};
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;
use wry::{
    http::{Method, Response, StatusCode},
    NewWindowResponse, PageLoadEvent, RequestAsyncResponder, WebViewBuilder,
};

const SCHEME: &str = "remuda-preview";
const QUEUE_DEPTH: usize = 16;

pub(crate) fn enabled() -> bool {
    !std::env::var("REMUDA_NATIVE_DOCUMENT_WEBVIEW")
        .is_ok_and(|value| value == "false" || value == "0")
}

#[cfg(windows)]
pub(crate) fn configure_platform() {
    if enabled() {
        // GPUI's DirectComposition target can cover the child WebView2 HWND.
        // Configure GPUI before creating the platform and any of its windows.
        std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1");
    }
}

pub(crate) type ReadAsset = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

fn read(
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

fn navigation(origin: &Origin, url: &str, links: &mpsc::SyncSender<Navigation>) -> bool {
    match origin.resolve(url) {
        Navigation::Page => true,
        intent @ (Navigation::Drive(_) | Navigation::External(_)) => {
            let _ = links.try_send(intent);
            false
        }
        Navigation::Deny => false,
    }
}

type Reply = Response<Cow<'static, [u8]>>;

fn error(status: StatusCode) -> Reply {
    Response::builder()
        .status(status)
        .body(Cow::Borrowed(&[][..]))
        .unwrap()
}

pub(crate) struct Preview {
    view: Entity<WebView>,
    loaded: std::rc::Rc<std::cell::Cell<bool>>,
    observation: Arc<AtomicU8>,
    links: mpsc::Receiver<Navigation>,
    image_zoom: Option<std::cell::Cell<f32>>,
    #[cfg(target_os = "ios")]
    framed: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Preview {
    pub(crate) fn open(
        window: &mut Window,
        cx: &mut App,
        uri: &str,
        page: Arc<Page>,
        asset: ReadAsset,
    ) -> Result<Self, String> {
        let origin =
            Arc::new(Origin::new(uri, SCHEME, cfg!(windows)).ok_or("Invalid Drive document URI")?);
        let (send, receive) =
            mpsc::sync_channel::<(String, bool, RequestAsyncResponder)>(QUEUE_DEPTH);
        let worker_origin = origin.clone();
        let image_zoom = page.is_image().then(|| std::cell::Cell::new(1.));
        std::thread::Builder::new()
            .name("remuda-webview-assets".into())
            .spawn(move || {
                let policy = worker_origin.policy(page.script);
                while let Ok((url, head, responder)) = receive.recv() {
                    let reply = match read(&worker_origin, &url, &page, &asset) {
                        Some((mime, bytes)) => Response::builder()
                            .header("Content-Type", mime)
                            .header("Content-Security-Policy", &policy)
                            .header("X-Content-Type-Options", "nosniff")
                            .header("Cache-Control", "no-store")
                            .header("X-DNS-Prefetch-Control", "off")
                            .body(Cow::Owned(if head { Vec::new() } else { bytes }))
                            .unwrap(),
                        None => error(StatusCode::NOT_FOUND),
                    };
                    responder.respond(reply);
                }
            })
            .map_err(|err| err.to_string())?;
        let (send_link, links) = mpsc::sync_channel(4);
        let navigation_origin = origin.clone();
        let popup_origin = origin.clone();
        let new_window = send_link.clone();
        let original = origin.clone();
        let loaded = std::rc::Rc::new(std::cell::Cell::new(false));
        let page_load = loaded.clone();
        let builder = WebViewBuilder::new()
            .with_incognito(true)
            .with_focused(false)
            .with_navigation_handler(move |url| navigation(&navigation_origin, &url, &send_link))
            .with_on_page_load_handler(move |event, url| {
                page_load.set(matches!(event, PageLoadEvent::Finished) && original.is_page(&url));
            })
            .with_new_window_req_handler(move |url, _| {
                navigation(&popup_origin, &url, &new_window);
                NewWindowResponse::Deny
            })
            .with_download_started_handler(|_, _| false)
            .with_asynchronous_custom_protocol(SCHEME.to_owned(), move |_, request, response| {
                let head = request.method() == Method::HEAD;
                if !head && request.method() != Method::GET {
                    return response.respond(error(StatusCode::METHOD_NOT_ALLOWED));
                }
                if let Err(err) = send.try_send((request.uri().to_string(), head, response)) {
                    let (mpsc::TrySendError::Full((_, _, responder))
                    | mpsc::TrySendError::Disconnected((_, _, responder))) = err;
                    responder.respond(error(StatusCode::SERVICE_UNAVAILABLE));
                }
            })
            .with_url(origin.url().as_str());
        #[cfg(windows)]
        let builder = builder.with_https_scheme(true);
        let view = WebView::build(builder, window, cx).map_err(|err| err.to_string())?;
        #[cfg(target_os = "ios")]
        let _ = view.set_visible(false);
        let view = cx.new(|_| view);
        Ok(Self {
            view,
            loaded,
            observation: Arc::new(AtomicU8::new(0)),
            links,
            image_zoom,
            #[cfg(target_os = "ios")]
            framed: Default::default(),
        })
    }

    pub(crate) fn take_navigation(&self) -> Option<Navigation> {
        self.links.try_recv().ok()
    }

    /// Called after the Document canvas was painted with a visible child.
    /// WebView2's completion event can also represent a navigation error, so
    /// require a live, visible DOM before reporting completion to the bus.
    pub(crate) fn observe_presentation(&self, cx: &App) -> bool {
        let view = self.view.read(cx);
        #[cfg(target_os = "ios")]
        let framed = self.framed.get();
        #[cfg(not(target_os = "ios"))]
        let framed = !view.bounds().is_empty();
        if !view.visible() || !framed || !self.loaded.get() {
            return false;
        }
        match self.observation.load(Ordering::Acquire) {
            2 => return true,
            1 => return false,
            _ => {}
        }
        let observation = self.observation.clone();
        observation.store(1, Ordering::Release);
        if view.raw().evaluate_script_with_callback(
            "document.readyState === 'complete' && document.visibilityState === 'visible' && document.body !== null",
            move |result| { observation.store(if result.trim() == "true" { 2 } else { 0 }, Ordering::Release); },
        ).is_err() {
            self.observation.store(0, Ordering::Release);
        }
        false
    }

    pub(crate) fn element(&self, cx: &App, zoom: f32) -> AnyElement {
        let view = self.view.read(cx);
        if !view.visible() {
            let _ = view.set_visible(true);
        }
        if let Some(applied_zoom) = &self.image_zoom {
            if self.loaded.get()
                && applied_zoom.get() != zoom
                && view
                    .raw()
                    .evaluate_script(&format!("window.remudaImageZoom({zoom})"))
                    .is_ok()
            {
                applied_zoom.set(zoom);
            }
        }
        #[cfg(not(target_os = "ios"))]
        return self.view.clone().into_any_element();
        #[cfg(target_os = "ios")]
        ios::element(self.view.clone(), self.framed.clone())
    }

    pub(crate) fn hide(&mut self, cx: &App) {
        let view = self.view.read(cx);
        while self.links.try_recv().is_ok() {}
        #[cfg(target_os = "ios")]
        self.framed.set(false);
        if view.visible() {
            let _ = view.set_visible(false);
            // Discard any callback started before the view was hidden.
            self.observation = Arc::new(AtomicU8::new(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_same_directory_drive_resources_are_passed_to_the_granted_reader() {
        let origin = Origin::new(
            "remuda://cluster/reports/한 글/index.html",
            SCHEME,
            cfg!(windows),
        )
        .unwrap();
        let mut url = origin.url().clone();
        let page = remuda::document::web::prepare("index.html", b"<html>").unwrap();
        let read: ReadAsset = Arc::new(|uri| {
            assert_eq!(uri, "remuda://cluster/reports/한 글/app.js");
            Some(b"console.log('ready')".to_vec())
        });
        assert_eq!(
            super::read(&origin, url.as_str(), &page, &read).unwrap().1,
            b"<html>"
        );
        url = url.join("app.js?revision=3").unwrap();
        assert_eq!(
            super::read(&origin, url.as_str(), &page, &read).unwrap().0,
            "text/javascript; charset=utf-8"
        );
        for invalid in [
            url.join("../secret.js").unwrap(),
            url.join("a%2Fb.js").unwrap(),
            url.join("nested.html").unwrap(),
            url::Url::parse("https://example.invalid/app.js").unwrap(),
        ] {
            assert!(super::read(&origin, invalid.as_str(), &page, &read).is_none());
        }
    }
}
