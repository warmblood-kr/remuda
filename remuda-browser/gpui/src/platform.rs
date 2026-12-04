//! Native window and input capabilities selected when a workspace is opened.

#[cfg(target_os = "ios")]
pub(crate) mod ios;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) mod mobile_font;
#[cfg(any(target_os = "macos", windows))]
pub(crate) mod tray;
#[cfg(windows)]
pub(crate) mod windows;

use gpui::{Bounds, Pixels, Window};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerControls {
    Keyboard,
    SendButton,
}

impl ComposerControls {
    pub(crate) fn submit_on_enter(self) -> bool {
        self == Self::Keyboard
    }

    pub(crate) fn drafts_without_connection(self) -> bool {
        self == Self::SendButton
    }

    pub(crate) fn detach_when_unfocused(self) -> bool {
        self == Self::Keyboard
    }

    pub(crate) fn preview_period(self, attached: bool, editor_open: bool) -> Option<Duration> {
        match self {
            Self::Keyboard if attached => Some(Duration::from_millis(400)),
            Self::SendButton if attached || editor_open => Some(Duration::from_millis(750)),
            _ => None,
        }
    }

    pub(crate) fn placeholder(self) -> &'static str {
        match self {
            Self::Keyboard => "Type locally · Enter sends · Esc closes",
            Self::SendButton => "Type terminal input",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct WorkspacePlatform {
    viewport: fn(&Window) -> Bounds<Pixels>,
    pub(crate) inset_workspace: bool,
    pub(crate) mobile: bool,
    pub(crate) composer: ComposerControls,
    pub(crate) touch_dividers: bool,
    pub(crate) sidebar_toolbar: bool,
    pub(crate) font_family: Option<&'static str>,
}

impl WorkspacePlatform {
    pub(crate) fn current() -> Self {
        #[cfg(target_os = "ios")]
        let platform = Self::touch(crate::platform::ios::viewport::usable_bounds);
        #[cfg(target_os = "android")]
        let platform = Self::touch(window_bounds);
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let platform = Self::desktop();
        platform
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn desktop() -> Self {
        Self {
            viewport: window_bounds,
            inset_workspace: false,
            mobile: false,
            composer: ComposerControls::Keyboard,
            touch_dividers: false,
            sidebar_toolbar: true,
            font_family: cfg!(target_os = "macos").then_some("Menlo"),
        }
    }

    #[cfg(any(target_os = "ios", target_os = "android", test))]
    pub(crate) fn touch(viewport: fn(&Window) -> Bounds<Pixels>) -> Self {
        Self {
            viewport,
            inset_workspace: true,
            mobile: true,
            composer: ComposerControls::SendButton,
            touch_dividers: true,
            sidebar_toolbar: false,
            font_family: None,
        }
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn without_keyboard_inset(mut self) -> Self {
        self.viewport = crate::platform::ios::viewport::safe_bounds;
        self
    }

    #[cfg(target_os = "android")]
    pub(crate) fn without_keyboard_inset(mut self) -> Self {
        // The pairing window already positions the Android workspace inside the system bars.
        self.inset_workspace = false;
        self
    }

    pub(crate) fn viewport(self, window: &Window) -> Bounds<Pixels> {
        (self.viewport)(window)
    }

    pub(crate) fn editor_keyboard_inset(self, window: &Window, visible: Bounds<Pixels>) -> Pixels {
        #[cfg(target_os = "ios")]
        if self.mobile {
            let docked = crate::platform::ios::viewport::usable_bounds(window);
            return (visible.bottom() - docked.bottom()).max(gpui::px(0.));
        }
        let _ = (self, window, visible);
        gpui::px(0.)
    }

    pub(crate) fn defaults_to_conversation(self, window: &Window) -> bool {
        let size = window.viewport_size();
        self.mobile && size.width.min(size.height) <= gpui::px(480.)
    }

    pub(crate) fn request_keyboard(self, window: &mut Window) {
        if self.composer == ComposerControls::SendButton {
            window.request_virtual_keyboard();
        }
    }
}

#[cfg(not(target_os = "ios"))]
fn window_bounds(window: &Window) -> Bounds<Pixels> {
    Bounds {
        origin: gpui::Point::default(),
        size: window.viewport_size(),
    }
}
