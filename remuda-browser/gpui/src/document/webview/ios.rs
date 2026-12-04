//! Wry's iOS child uses the parent frame at creation and does not implement set_bounds.
use gpui::{canvas, prelude::*, AnyElement, Entity};
use gpui_webview::WebView;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use std::{cell::Cell, rc::Rc};
use wry::WebViewExtIOS;

pub(super) fn element(view: Entity<WebView>, framed: Rc<Cell<bool>>) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, app| {
            let view = view.read(app);
            let frame = bounds.intersect(&window.content_mask().bounds);
            let show = view.visible() && !frame.is_empty();
            framed.set(show);
            let native = view.raw().webview();
            // The WebView is a child of GPUI's UIKit view and both share logical points.
            unsafe {
                let _: () = objc2::msg_send![&*native, setHidden: !show];
                if show {
                    let frame = CGRect::new(
                        CGPoint::new(f64::from(frame.origin.x), f64::from(frame.origin.y)),
                        CGSize::new(f64::from(frame.size.width), f64::from(frame.size.height)),
                    );
                    let _: () = objc2::msg_send![&*native, setFrame: frame];
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}
