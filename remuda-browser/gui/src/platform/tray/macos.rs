use objc2::{
    define_class, msg_send, rc::Retained, runtime::AnyObject, sel, DefinedClass, MainThreadOnly,
};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSCellImagePosition,
    NSMenu, NSMenuItem, NSStatusBar, NSStatusBarButton, NSVariableStatusItemLength,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSObject, NSTimer};
use std::{
    cell::{Cell, RefCell},
    io,
};

#[derive(Default)]
struct TrayState {
    action: Cell<super::Action>,
    controls: RefCell<Option<(Retained<NSStatusBarButton>, Retained<NSMenuItem>)>>,
}

define_class!(
    // SAFETY: NSObject imposes no subclass requirements. AppKit calls this
    // target on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrayState]
    struct TrayActions;

    impl TrayActions {
        #[unsafe(method(openRemuda:))]
        fn open_remuda(&self, _sender: &AnyObject) {
            super::open_remuda();
        }

        #[unsafe(method(openRemudaBrowser:))]
        fn open_browser(&self, _sender: &AnyObject) {
            super::open_browser();
        }

        #[unsafe(method(inviteBrowser:))]
        fn invite_browser(&self, _sender: &AnyObject) {
            super::invite_browser();
        }

        #[unsafe(method(aboutRemuda:))]
        fn about(&self, _sender: &AnyObject) {
            super::about();
        }

        #[unsafe(method(openRemudaUpdates:))]
        fn updates(&self, _sender: &AnyObject) {
            super::open_updates();
        }

        #[unsafe(method(upgradeRemuda:))]
        fn upgrade(&self, _sender: &AnyObject) {
            self.ivars().action.set(super::Action::Upgrade);
            NSApplication::sharedApplication(self.mtm()).stop(None);
        }

        #[unsafe(method(refreshRemudaBadge:))]
        fn refresh_badge(&self, _timer: &NSTimer) {
            if let Some((button, updates)) = self.ivars().controls.borrow().as_ref() {
                let available = super::updates::available();
                let label = if available { ns_string!("Updates available…") } else { ns_string!("Updates…") };
                updates.setTitle(label);
                button.setToolTip(Some(label));
                if button.image().is_some() {
                    button.setTitle(if available { ns_string!("•") } else { ns_string!("") });
                } else {
                    button.setTitle(if available { ns_string!("Remuda •") } else { ns_string!("Remuda") });
                }
            }
        }

        #[unsafe(method(quitRemudaTray:))]
        fn quit_tray(&self, _sender: &AnyObject) {
            NSApplication::sharedApplication(self.mtm()).stop(None);
        }
    }
);

impl TrayActions {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Default::default());
        // SAFETY: The ivars are initialized and NSObject's init takes no arguments.
        unsafe { msg_send![super(this), init] }
    }
}

pub(super) fn run() -> io::Result<super::Action> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| io::Error::other("the tray requires the main thread"))?;
    let app = NSApplication::sharedApplication(mtm);
    if !app.setActivationPolicy(NSApplicationActivationPolicy::Accessory) {
        return Err(io::Error::other("cannot activate the macOS status menu"));
    }

    let target = TrayActions::new(mtm);
    let menu = NSMenu::new(mtm);
    // SAFETY: Each action is a selector implemented by the retained target
    // above and takes the sender supplied by AppKit.
    let updates = unsafe {
        let open = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Open Remuda"),
            Some(sel!(openRemuda:)),
            ns_string!(""),
        );
        open.setTarget(Some(&target));
        let browser = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Connect to another device…"),
            Some(sel!(openRemudaBrowser:)),
            ns_string!(""),
        );
        browser.setTarget(Some(&target));
        let invite = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Invite Remuda Browser…"),
            Some(sel!(inviteBrowser:)),
            ns_string!(""),
        );
        invite.setTarget(Some(&target));
        let updates = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Updates…"),
            Some(sel!(openRemudaUpdates:)),
            ns_string!(""),
        );
        updates.setTarget(Some(&target));
        let upgrade = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Update Browser"),
            Some(sel!(upgradeRemuda:)),
            ns_string!(""),
        );
        upgrade.setTarget(Some(&target));
        let about = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("About Remuda"),
            Some(sel!(aboutRemuda:)),
            ns_string!(""),
        );
        about.setTarget(Some(&target));
        let quit = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Quit Tray"),
            Some(sel!(quitRemudaTray:)),
            ns_string!(""),
        );
        quit.setTarget(Some(&target));
        updates
    };
    let status_bar = NSStatusBar::systemStatusBar();
    let item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
    let button = item
        .button(mtm)
        .ok_or_else(|| io::Error::other("cannot create the macOS status button"))?;
    if let Some(icon) = crate::platform::macos::icon::tray(mtm) {
        button.setImage(Some(&icon));
        button.setImagePosition(NSCellImagePosition::ImageLeft);
    } else {
        button.setTitle(ns_string!("Remuda"));
    }
    item.setMenu(Some(&menu));
    *target.ivars().controls.borrow_mut() = Some((button, updates));
    // SAFETY: The target implements the selector on the AppKit main thread.
    let timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
            5.0,
            &target,
            sel!(refreshRemudaBadge:),
            None,
            true,
        )
    };
    app.run();
    timer.invalidate();
    status_bar.removeStatusItem(&item);
    Ok(target.ivars().action.get())
}

pub(super) fn show_dialog(title: &str, message: &str, warning: bool) {
    if let Some(mtm) = MainThreadMarker::new() {
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&objc2_foundation::NSString::from_str(title));
        if warning {
            alert.setAlertStyle(NSAlertStyle::Warning);
        }
        alert.setInformativeText(&objc2_foundation::NSString::from_str(message));
        alert.runModal();
    }
}
