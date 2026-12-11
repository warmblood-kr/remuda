//! OS notification presentation is independent of workspace event delivery.

#[derive(Clone, Copy)]
pub struct NotificationHooks {
    pub enable: fn(),
    pub show: fn(&str, &str),
}

impl Default for NotificationHooks {
    fn default() -> Self {
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        return Self {
            enable: apple::enable,
            show: apple::show,
        };
        #[cfg(target_os = "windows")]
        return Self {
            enable: super::windows::notifications::enable,
            show: super::windows::notifications::show,
        };
        #[cfg(not(any(target_os = "ios", target_os = "macos", target_os = "windows")))]
        Self {
            enable: || {},
            show: |_, _| {},
        }
    }
}

pub(super) fn present(hooks: NotificationHooks, event: &remuda_core::workspace::events::Event) {
    use std::{collections::VecDeque, sync::Mutex};
    static DELIVERED: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
    {
        let mut delivered = DELIVERED.lock().unwrap_or_else(|error| error.into_inner());
        if delivered.contains(&event.id) {
            return;
        }
        delivered.push_back(event.id.clone());
        if delivered.len() > 256 {
            delivered.pop_front();
        }
    }
    (hooks.show)(&event.id, crate::workspace::events::title(&event.kind));
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple {
    use std::ffi::{c_char, CString};

    extern "C" {
        fn remuda_notifications_enable();
        fn remuda_notifications_show(id: *const c_char, title: *const c_char);
    }

    pub(super) fn enable() {
        unsafe { remuda_notifications_enable() };
    }

    pub(super) fn show(id: &str, title: &str) {
        if let (Ok(id), Ok(title)) = (CString::new(id), CString::new(title)) {
            unsafe { remuda_notifications_show(id.as_ptr(), title.as_ptr()) };
        }
    }
}
