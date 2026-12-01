use gpui::{point, px, Bounds, Pixels, Window};
use objc2_ui_kit::UIView;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(super) fn usable_bounds(window: &Window) -> Bounds<Pixels> {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return window.fully_visible_bounds();
    };
    let RawWindowHandle::UiKit(handle) = handle.as_raw() else {
        return window.fully_visible_bounds();
    };
    // GPUI supplies its live UIView for this handle. Rendering and UIKit
    // layout queries both run on the main thread.
    let view = unsafe { handle.ui_view.cast::<UIView>().as_ref() };
    let safe = view.safeAreaInsets();
    let bounds = view.bounds();
    let guide = view.keyboardLayoutGuide();
    // UIKit's default guide tracks a docked keyboard and falls back to the
    // safe area when the keyboard floats over the content.
    let frame = guide.layoutFrame();
    let viewport = window.viewport_size();
    let top = px(safe.top as f32).max(px(0.)).min(viewport.height);
    let left = px(safe.left as f32).max(px(0.)).min(viewport.width);
    let right = (viewport.width - px(safe.right as f32)).max(left);
    let safe_bottom = (viewport.height - px(safe.bottom as f32)).max(top);
    let bottom = if frame.size.width > 0. {
        px((frame.origin.y - bounds.origin.y) as f32).clamp(top, safe_bottom)
    } else {
        safe_bottom
    };
    Bounds::from_corners(point(left, top), point(right, bottom))
}
