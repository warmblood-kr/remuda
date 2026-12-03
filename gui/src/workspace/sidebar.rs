//! The same navigation panel can overlay the workspace or share its width.

use gpui::FocusHandle;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarPlacement {
    Full,
    Overlay,
    Docked,
}

impl SidebarPlacement {
    pub(super) fn for_width(width: f32) -> Self {
        if width < 600. {
            Self::Full
        } else if width < 800. {
            Self::Overlay
        } else {
            Self::Docked
        }
    }
}

#[derive(Default)]
pub(super) struct SidebarNavigation {
    open: Option<bool>,
    pub(super) restore_focus: Option<FocusHandle>,
}

impl SidebarNavigation {
    pub(super) fn visible(&self, placement: SidebarPlacement, mobile: bool) -> bool {
        self.open
            .unwrap_or(!mobile && placement == SidebarPlacement::Docked)
    }

    pub(super) fn set_open(&mut self, open: bool) {
        self.open = Some(open);
    }
}
