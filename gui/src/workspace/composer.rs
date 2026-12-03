//! Connect the terminal input editor to the owning workspace.
use super::LocalGui;
use crate::terminal::line_input::{
    KillLine, LineInput, LogicalEdit, LogicalEnd, LogicalHome, MOBILE_COMPOSER_BUTTON_HEIGHT,
};
use crate::theme::theme;
use gpui::{div, prelude::*, rgb, Context};
use gpui_kit::base::input::{Enter, Escape, MoveDown, MoveUp, Paste};

#[cfg(target_os = "ios")]
pub(super) mod dictation;
#[cfg(target_os = "ios")]
mod dictation_controls;

pub(super) fn view(
    input: &LineInput,
    #[cfg(target_os = "ios")] dictation: &dictation::Dictation,
    cx: &Context<LocalGui>,
) -> impl IntoElement {
    let submit_on_enter = input.submit_on_enter();
    div()
        .id("line-composer")
        .debug_selector(|| "line-composer".into())
        .w_full()
        .when(!submit_on_enter, |composer| composer.flex_none())
        .px_2()
        .py_1()
        .text_sm()
        .bg(rgb(theme().input))
        .capture_key_down(cx.listener(|gui, _, _, cx| gui.mark_terminal_input(cx)))
        .capture_action(cx.listener(move |gui, action: &Enter, window, cx| {
            if !submit_on_enter {
                return;
            }
            if action.secondary {
                cx.stop_propagation();
            } else if !action.shift {
                gui.submit_composer(window, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|gui, _: &Escape, window, cx| {
            gui.close_composer(window, cx);
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|gui, _: &Paste, window, cx| {
            gui.paste_composer(window, cx);
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|gui, _: &MoveUp, window, cx| {
            if gui
                .line_input
                .as_mut()
                .is_some_and(|input| input.history_key(true, window, cx))
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|gui, _: &MoveDown, window, cx| {
            if gui
                .line_input
                .as_mut()
                .is_some_and(|input| input.history_key(false, window, cx))
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(|gui, _: &LogicalHome, window, cx| {
            if let Some(input) = &gui.line_input {
                input.logical_edit(LogicalEdit::Home, window, cx);
            }
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|gui, _: &LogicalEnd, window, cx| {
            if let Some(input) = &gui.line_input {
                input.logical_edit(LogicalEdit::End, window, cx);
            }
            cx.stop_propagation();
        }))
        .capture_action(cx.listener(|gui, _: &KillLine, window, cx| {
            if let Some(input) = &gui.line_input {
                input.logical_edit(LogicalEdit::Kill, window, cx);
            }
            cx.stop_propagation();
        }))
        .when(!submit_on_enter, |composer| {
            let row = div()
                .flex()
                .items_end()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::widgets::editing::text_area(
                            &input.state,
                            !submit_on_enter,
                        )),
                );
            #[cfg(target_os = "ios")]
            let (notice, controls) = dictation::controls(dictation, cx);
            #[cfg(target_os = "ios")]
            let (composer, row) = (composer.children(notice), row.child(controls));
            composer.flex().flex_col().child(
                row.child(
                    div()
                        .id("send-terminal-line")
                        .aria_label("Send terminal input")
                        .debug_selector(|| "send-terminal-line".into())
                        .w(gpui::px(44.))
                        .h(gpui::px(MOBILE_COMPOSER_BUTTON_HEIGHT))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .bg(rgb(theme().primary))
                        .text_color(rgb(theme().on_primary))
                        .text_xl()
                        .child("↑")
                        .on_click(cx.listener(|gui, _, window, cx| {
                            #[cfg(target_os = "ios")]
                            if gui.dictation.active() {
                                return;
                            }
                            gui.submit_composer(window, cx);
                            if gui.line_input.is_some() {
                                gui.focus_terminal_input(window, cx);
                            }
                        })),
                ),
            )
        })
        .when(submit_on_enter, |composer| {
            composer.child(crate::widgets::editing::text_area(
                &input.state,
                !submit_on_enter,
            ))
        })
}
