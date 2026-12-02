//! Collapsible navigation for a paired workspace in a phone-sized viewport.

use gpui::{px, Window};

const PHONE_SHORT_EDGE: f32 = 480.;

#[derive(Default)]
pub(super) struct PhoneNavigation {
    enabled: bool,
    open: bool,
}

impl PhoneNavigation {
    #[cfg(any(target_os = "ios", test))]
    pub(super) fn paired() -> Self {
        Self {
            enabled: true,
            open: true,
        }
    }

    pub(super) fn compact(&self, window: &Window) -> bool {
        let viewport = window.viewport_size();
        self.enabled && viewport.width.min(viewport.height) <= px(PHONE_SHORT_EDGE)
    }

    pub(super) fn visible(&self, compact: bool) -> bool {
        !compact || self.open
    }

    pub(super) fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    pub(super) fn close(&mut self) {
        self.open = false;
    }
}
