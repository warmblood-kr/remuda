use crate::theme::theme;
use gpui::{div, prelude::*, px, rgb, Div, MouseButton, MouseMoveEvent, Stateful};

const DIVIDER_WIDTH: f32 = if cfg!(target_os = "ios") { 20. } else { 8. };
const MIN_PANE_WIDTH: f32 = 180.;

pub(crate) struct DocumentSplit {
    terminal_fraction: f32,
    drag: Option<(f32, f32)>,
    #[cfg(target_os = "ios")]
    touch_drag: bool,
}

impl Default for DocumentSplit {
    fn default() -> Self {
        Self {
            terminal_fraction: 0.5,
            drag: None,
            #[cfg(target_os = "ios")]
            touch_drag: false,
        }
    }
}

impl DocumentSplit {
    pub(crate) fn widths(&self, available: f32) -> (f32, f32) {
        let content = (available - DIVIDER_WIDTH).max(0.);
        let min = MIN_PANE_WIDTH.min(content / 2.);
        let terminal = (content * self.terminal_fraction).clamp(min, content - min);
        (terminal, content - terminal)
    }

    pub(crate) fn start(&mut self, x: f32, available: f32) {
        self.drag = Some((x, self.widths(available).0));
    }

    pub(crate) fn mouse_move(&mut self, event: &MouseMoveEvent, available: f32) -> bool {
        let Some((origin, terminal)) = self.drag else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.stop();
        }
        self.set_terminal_width(terminal + f32::from(event.position.x) - origin, available)
    }

    fn set_terminal_width(&mut self, terminal: f32, available: f32) -> bool {
        let content = available - DIVIDER_WIDTH;
        if content <= 0. {
            return false;
        }
        let min = (MIN_PANE_WIDTH / content).min(0.5);
        let fraction = (terminal / content).clamp(min, 1. - min);
        let changed = fraction != self.terminal_fraction;
        self.terminal_fraction = fraction;
        changed
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn touch_move(
        &mut self,
        event: &gpui::ScrollEvent,
        bounds: gpui::Bounds<gpui::Pixels>,
        available: f32,
    ) -> bool {
        let phase = touch_phase(&mut self.touch_drag, event, bounds);
        match phase {
            DividerTouch::Started | DividerTouch::Finished => true,
            DividerTouch::Moved(dx) => {
                self.set_terminal_width(self.widths(available).0 + dx, available)
            }
            DividerTouch::Ignored => false,
        }
    }

    pub(crate) fn dragging(&self) -> bool {
        #[cfg(target_os = "ios")]
        if self.touch_drag {
            return true;
        }
        self.drag.is_some()
    }

    pub(crate) fn stop(&mut self) -> bool {
        let mouse = self.drag.take().is_some();
        #[cfg(target_os = "ios")]
        {
            mouse | std::mem::take(&mut self.touch_drag)
        }
        #[cfg(not(target_os = "ios"))]
        {
            mouse
        }
    }

    pub(crate) fn divider() -> Stateful<Div> {
        div()
            .id("document-split-divider")
            .debug_selector(|| "document-split-divider".into())
            .w(px(DIVIDER_WIDTH))
            .flex_none()
            .cursor_col_resize()
            .bg(rgb(theme().split))
            .when(cfg!(target_os = "ios"), |divider| {
                divider.relative().child(
                    div()
                        .absolute()
                        .left(px(9.))
                        .top(px(0.))
                        .bottom(px(0.))
                        .w(px(2.))
                        .bg(rgb(theme().handle)),
                )
            })
            .hover(|divider| divider.bg(rgb(theme().accent)))
    }
}

#[cfg(target_os = "ios")]
pub(crate) enum DividerTouch {
    Ignored,
    Started,
    Moved(f32),
    Finished,
}

#[cfg(target_os = "ios")]
pub(crate) fn touch_phase(
    active: &mut bool,
    event: &gpui::ScrollEvent,
    bounds: gpui::Bounds<gpui::Pixels>,
) -> DividerTouch {
    use gpui::{ScrollSource, TouchPhase};
    if event.source != ScrollSource::Touch {
        return DividerTouch::Ignored;
    }
    match event.touch_phase {
        TouchPhase::Started if bounds.contains(&event.position) => {
            *active = true;
            DividerTouch::Started
        }
        TouchPhase::Moved if *active => {
            let delta = f32::from(event.delta.pixel_delta(px(17.)).x);
            if delta == 0. {
                DividerTouch::Ignored
            } else {
                DividerTouch::Moved(delta)
            }
        }
        TouchPhase::Ended | TouchPhase::Cancelled if std::mem::take(active) => {
            DividerTouch::Finished
        }
        _ => DividerTouch::Ignored,
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn touch_handle(
    receive: impl Fn(gpui::Bounds<gpui::Pixels>, &gpui::ScrollEvent, &mut gpui::App) + 'static,
) -> impl IntoElement {
    gpui::canvas(
        |bounds, _, _| bounds,
        move |_, bounds, window, _| {
            window.on_mouse_event(move |event: &gpui::ScrollEvent, phase, _, cx| {
                if phase.capture() {
                    receive(bounds, event, cx);
                }
            });
        },
    )
    .absolute()
    .size_full()
}
