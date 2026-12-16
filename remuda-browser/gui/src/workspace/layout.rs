use crate::theme::theme;
use gpui::{div, prelude::*, px, rgb, Div, MouseButton, MouseMoveEvent, Stateful};

const MIN_PANE_WIDTH: f32 = 180.;

pub(crate) struct DocumentSplit {
    terminal_fraction: f32,
    user_sized: bool,
    drag: Option<(f32, f32)>,
    touch: bool,
    touch_drag: bool,
}

impl Default for DocumentSplit {
    fn default() -> Self {
        Self::new(crate::platform::WorkspacePlatform::current().touch_dividers)
    }
}

impl DocumentSplit {
    pub(crate) fn new(touch: bool) -> Self {
        Self {
            terminal_fraction: f32::from(
                remuda::workspace::presentation_policy::Policy::layout()
                    .terminal_percent(touch)
                    .unwrap_or(50),
            ) / 100.,
            user_sized: false,
            drag: None,
            touch,
            touch_drag: false,
        }
    }

    fn divider_width(&self) -> f32 {
        if self.touch {
            20.
        } else {
            8.
        }
    }

    pub(crate) fn widths(&self, available: f32) -> (f32, f32) {
        self.suggested_widths(available, None)
    }

    pub(crate) fn suggested_widths(&self, available: f32, percent: Option<u8>) -> (f32, f32) {
        let fraction = percent
            .filter(|_| !self.user_sized)
            .map_or(self.terminal_fraction, |p| f32::from(p) / 100.);
        let content = (available - self.divider_width()).max(0.);
        let min = MIN_PANE_WIDTH.min(content / 2.);
        let terminal = (content * fraction).clamp(min, content - min);
        (terminal, content - terminal)
    }

    pub(crate) fn start(&mut self, x: f32, available: f32) {
        self.start_at(x, self.widths(available).0);
    }

    pub(crate) fn start_at(&mut self, x: f32, terminal: f32) {
        self.drag = Some((x, terminal));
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
        let content = available - self.divider_width();
        if content <= 0. {
            return false;
        }
        let min = (MIN_PANE_WIDTH / content).min(0.5);
        let fraction = (terminal / content).clamp(min, 1. - min);
        let changed = fraction != self.terminal_fraction;
        self.user_sized = true;
        self.terminal_fraction = fraction;
        changed
    }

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
        self.touch_drag || self.drag.is_some()
    }

    pub(crate) fn stop(&mut self) -> bool {
        self.drag.take().is_some() | std::mem::take(&mut self.touch_drag)
    }

    pub(crate) fn divider(&self) -> Stateful<Div> {
        div()
            .id("document-split-divider")
            .debug_selector(|| "document-split-divider".into())
            .w(px(self.divider_width()))
            .flex_none()
            .cursor_col_resize()
            .bg(rgb(theme().split))
            .when(self.touch, |divider| {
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

pub(crate) enum DividerTouch {
    Ignored,
    Started,
    Moved(f32),
    Finished,
}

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
