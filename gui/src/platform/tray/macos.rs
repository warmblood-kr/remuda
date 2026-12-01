use objc2::{
    define_class, msg_send, rc::Retained, runtime::AnyObject, sel, DefinedClass, MainThreadOnly,
};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSCIImageRep, NSImage,
    NSImageView, NSMenu, NSStatusBar, NSVariableStatusItemLength,
};
use objc2_core_image::{CIColor, CIFilter, CIImage};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSData, NSObject, NSPoint, NSRect, NSSize, NSString,
};
use std::io;

define_class!(
    // SAFETY: NSObject imposes no subclass requirements. AppKit calls this
    // target on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = std::cell::Cell<super::Action>]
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

        #[unsafe(method(inviteIpad:))]
        fn invite_ipad(&self, _sender: &AnyObject) {
            if let Err(error) = show_client_invite(self.mtm()) {
                show_dialog("Could not create an iPad invitation", &error.to_string(), true);
            }
        }

        #[unsafe(method(aboutRemuda:))]
        fn about(&self, _sender: &AnyObject) {
            super::about();
        }

        #[unsafe(method(upgradeRemuda:))]
        fn upgrade(&self, _sender: &AnyObject) {
            self.ivars().set(super::Action::Upgrade);
            NSApplication::sharedApplication(self.mtm()).stop(None);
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
    unsafe {
        let open = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Open Remuda"),
            Some(sel!(openRemuda:)),
            ns_string!(""),
        );
        open.setTarget(Some(&target));
        let browser = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Open Browser…"),
            Some(sel!(openRemudaBrowser:)),
            ns_string!(""),
        );
        browser.setTarget(Some(&target));
        let invite = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Pair iPad…"),
            Some(sel!(inviteIpad:)),
            ns_string!(""),
        );
        invite.setTarget(Some(&target));
        let upgrade = menu.addItemWithTitle_action_keyEquivalent(
            ns_string!("Upgrade Remuda"),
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
    }
    let status_bar = NSStatusBar::systemStatusBar();
    let item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
    let button = item
        .button(mtm)
        .ok_or_else(|| io::Error::other("cannot create the macOS status button"))?;
    if let Some(icon) = crate::platform::macos::icon::tray(mtm) {
        button.setImage(Some(&icon));
    } else {
        button.setTitle(ns_string!("Remuda"));
    }
    item.setMenu(Some(&menu));
    app.run();
    status_bar.removeStatusItem(&item);
    Ok(target.ivars().get())
}

fn show_client_invite(mtm: MainThreadMarker) -> io::Result<()> {
    use remuda::cluster::membership::invitation::JoinLine;
    let cli = super::installed_cli()?;
    let result = super::cli_command(&cli, &["cluster", "invite", "--client"]).output()?;
    if !result.status.success() {
        return Err(io::Error::other(
            "The installed Remuda CLI could not create a client invitation.",
        ));
    }
    let line = std::str::from_utf8(&result.stdout)
        .map_err(io::Error::other)?
        .trim_end();
    let invite = JoinLine::decode_client(line)?;
    let url = format!(
        "remuda-ipad://pair?invite={}",
        percent_encoding::utf8_percent_encode(line, percent_encoding::NON_ALPHANUMERIC)
    );
    let message = NSData::with_bytes(url.as_bytes());
    // Core Image's QR generator implements setMessage:. Render with a white
    // four-module border so Camera can distinguish the code on any appearance.
    let qr = unsafe {
        let filter = CIFilter::QRCodeGenerator();
        let _: () = msg_send![&filter, setMessage: &*message];
        let image: Option<Retained<CIImage>> = msg_send![&filter, outputImage];
        let image =
            image.ok_or_else(|| io::Error::other("Core Image could not generate the QR code."))?;
        let extent = image.extent();
        let border = 4.;
        let padded = NSRect::new(
            NSPoint::new(extent.origin.x - border, extent.origin.y - border),
            NSSize::new(
                extent.size.width + 2. * border,
                extent.size.height + 2. * border,
            ),
        );
        let white = CIImage::imageWithColor(&CIColor::whiteColor()).imageByCroppingToRect(padded);
        image
            .imageByCompositingOverImage(&white)
            .imageBySamplingNearest()
    };
    let rep = NSCIImageRep::initWithCIImage(mtm.alloc(), &qr);
    let size = NSSize::new(320., 320.);
    let image = NSImage::initWithSize(mtm.alloc(), size);
    image.addRepresentation(&rep);
    let view = NSImageView::initWithFrame(mtm.alloc(), NSRect::new(NSPoint::new(0., 0.), size));
    view.setImage(Some(&image));
    let alert = NSAlert::new(mtm);
    alert.setMessageText(ns_string!("Pair iPad"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "Scan with iPad Camera. This invitation can be used once within 10 minutes.\n\nFingerprint: {}",
        invite.issuer_fingerprint
    )));
    alert.setAccessoryView(Some(&view));
    alert.runModal();
    Ok(())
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
