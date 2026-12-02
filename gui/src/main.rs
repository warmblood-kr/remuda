mod connection;
mod document;
mod platform;
mod terminal;
mod theme;
mod widgets;
mod workspace;

fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some("--internal-font-check") {
        gpui_kit::platform::headless().run(|app| {
            let has_fonts = !app.text_system().all_font_names().is_empty();
            if !has_fonts {
                eprintln!("GPUI macOS text backend did not enumerate any fonts");
            }
            std::process::exit(i32::from(!has_fonts));
        });
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args().nth(1).as_deref() == Some("--browser-auto") {
        use remuda_core::protocol::{Request, Response};
        let local = remuda::connection::local::request_with_timeout(
            &remuda::daemon::socket_path("default"),
            &Request::Version,
            std::time::Duration::from_secs(1),
        );
        if !matches!(local, Ok(Response::Value(_))) {
            platform::tray::pick_browser();
            return;
        }
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--browser-picker")) {
        platform::tray::pick_browser();
        return;
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--browser-invite")) {
        platform::tray::invite_window();
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--tray")) {
        #[cfg(any(target_os = "macos", windows))]
        std::process::exit(platform::tray::main());
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            eprintln!("The Remuda tray is available on macOS and Windows");
            std::process::exit(2);
        }
    }
    if std::env::args().nth(1).as_deref() == Some("--internal-build-id") {
        use std::io::Write;
        if std::env::args().len() != 2 {
            std::process::exit(2);
        }
        let status = writeln!(
            std::io::stdout().lock(),
            "{}",
            remuda::distribution::BUILD_VERSION
        );
        std::process::exit(i32::from(status.is_err()));
    }
    workspace::run();
}
