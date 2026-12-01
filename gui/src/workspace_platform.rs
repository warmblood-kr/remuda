//! Native window and input capabilities selected when a workspace is opened.
use gpui::{Bounds, Pixels, Window};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerControls {
    Keyboard,
    SendButton,
}

impl ComposerControls {
    pub(crate) fn submit_on_enter(self) -> bool {
        self == Self::Keyboard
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
    pub(crate) composer: ComposerControls,
    pub(crate) touch_dividers: bool,
    pub(crate) sidebar_toolbar: bool,
    pub(crate) font_family: Option<&'static str>,
    pub(crate) local_force_close: bool,
}

impl WorkspacePlatform {
    pub(crate) fn current() -> Self {
        #[cfg(target_os = "ios")]
        let platform = Self::touch(crate::ios_viewport::usable_bounds);
        #[cfg(not(target_os = "ios"))]
        let platform = Self::desktop();
        platform
    }

    #[cfg(not(target_os = "ios"))]
    fn desktop() -> Self {
        Self {
            viewport: |window| Bounds {
                origin: gpui::Point::default(),
                size: window.viewport_size(),
            },
            inset_workspace: false,
            composer: ComposerControls::Keyboard,
            touch_dividers: false,
            sidebar_toolbar: true,
            font_family: cfg!(target_os = "macos").then_some("Menlo"),
            local_force_close: cfg!(target_os = "macos"),
        }
    }

    #[cfg(any(target_os = "ios", test))]
    pub(crate) fn touch(viewport: fn(&Window) -> Bounds<Pixels>) -> Self {
        Self {
            viewport,
            inset_workspace: true,
            composer: ComposerControls::SendButton,
            touch_dividers: true,
            sidebar_toolbar: false,
            font_family: None,
            local_force_close: false,
        }
    }

    pub(crate) fn viewport(self, window: &Window) -> Bounds<Pixels> {
        (self.viewport)(window)
    }

    pub(crate) fn request_keyboard(self, window: &mut Window) {
        if self.composer == ComposerControls::SendButton {
            window.request_virtual_keyboard();
        }
    }
}
