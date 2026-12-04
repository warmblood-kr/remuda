use crate::theme::theme;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, App, Bounds, Context, Window,
    WindowBounds, WindowOptions,
};
use gpui_kit::base::Button;
use qrcodegen::{QrCode, QrCodeEcc};
use remuda::cluster::operator::pairing::PairedInvitation;
use std::{io, sync::Arc};

const TITLE: &str = "Invite Remuda Browser";

struct Invitation {
    code: Arc<QrCode>,
    fingerprint: String,
}

enum Stage {
    Loading,
    Ready(Invitation),
    Failed(String),
}

struct InviteWindow {
    stage: Stage,
}

pub(super) fn open() {
    gpui_kit::application().run(|app: &mut App| {
        let bounds = Bounds::centered(None, size(px(472.), px(560.)), app);
        let opened = app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                is_resizable: false,
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(TITLE);
                crate::workspace::apply_theme(window, cx);
                #[cfg(windows)]
                crate::platform::windows::icon::install(window);
                #[cfg(target_os = "macos")]
                crate::platform::macos::icon::install();
                cx.new(|cx| {
                    let mut view = InviteWindow {
                        stage: Stage::Loading,
                    };
                    view.start(cx);
                    view
                })
            },
        );
        if let Err(error) = opened {
            super::show_dialog(
                TITLE,
                &format!("Could not open the invitation window. {error}"),
                true,
            );
            app.quit();
            return;
        }
        app.on_window_closed(|app, _| app.quit()).detach();
        app.activate(true);
    });
}

fn mint() -> io::Result<Invitation> {
    let cli = super::installed_cli()?;
    let output = super::cli_command(&cli, &["cluster", "invite", "--owner"]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "Could not create a Browser invitation. Check that the cluster is initialized and the listener is reachable.",
        ));
    }
    let line = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    let invite = PairedInvitation::decode(line.trim_end())?;
    if !matches!(&invite, PairedInvitation::Client(_)) {
        return Err(io::Error::other(
            "Remuda returned an unexpected invitation type.",
        ));
    }
    let link = invite.browser_link()?;
    Ok(Invitation {
        fingerprint: invite.issuer().issuer_fingerprint.clone(),
        code: Arc::new(QrCode::encode_text(&link, QrCodeEcc::Medium).map_err(io::Error::other)?),
    })
}

impl InviteWindow {
    fn start(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Loading;
        cx.notify();
        let result = cx.background_executor().spawn(async move { mint() });
        cx.spawn(async move |view, cx| {
            let stage = match result.await {
                Ok(invite) => Stage::Ready(invite),
                Err(error) => Stage::Failed(error.to_string()),
            };
            let _ = view.update(cx, |view, cx| {
                view.stage = stage;
                cx.notify();
            });
        })
        .detach();
    }
}

fn control(id: impl Into<gpui::ElementId>, label: impl Into<gpui::SharedString>) -> Button {
    let colors = theme();
    Button::new(id)
        .py_2()
        .px_3()
        .rounded_md()
        .bg(rgb(colors.surface))
        .hover(|button| button.bg(rgb(colors.hover)))
        .focus_visible(|button| button.bg(rgb(colors.selected)))
        .child(label.into())
}

fn qr_picture(code: Arc<QrCode>) -> impl IntoElement {
    let modules = code.size() + 8;
    let step = (340 / modules).max(1);
    let edge = px((modules * step) as f32);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            window.paint_quad(fill(bounds, gpui::white()));
            for y in 0..code.size() {
                for x in 0..code.size() {
                    if code.get_module(x, y) {
                        let left = px(((x + 4) * step) as f32);
                        let top = px(((y + 4) * step) as f32);
                        let square = px(step as f32);
                        window.paint_quad(fill(
                            Bounds::new(bounds.origin + point(left, top), size(square, square)),
                            gpui::black(),
                        ));
                    }
                }
            }
        },
    )
    .size(edge)
}

impl Render for InviteWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme();
        let mut root = div()
            .id("invite-browser")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(rgb(colors.bg))
            .text_color(rgb(colors.fg))
            .child(div().text_xl().child(TITLE));
        match &self.stage {
            Stage::Loading => root = root.child("Creating invitation…"),
            Stage::Ready(invitation) => {
                root = root
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .child(qr_picture(invitation.code.clone())),
                    )
                    .child("Scan with your phone or tablet camera and compare the fingerprints.")
                    .child(div().text_xs().child(invitation.fingerprint.clone()))
                    .child(div().text_sm().text_color(rgb(colors.muted)).child(
                        "Read/write Terminal and Conversation · Single use · Expires after 10 minutes",
                    ));
            }
            Stage::Failed(error) => {
                root = root.child(error.clone()).child(
                    control("retry-invite", "Retry")
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                );
            }
        }
        root
    }
}
