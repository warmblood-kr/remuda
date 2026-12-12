//! The responsive notification list and its settings.

use super::{title, Destination, Event, Kind, LocalGui};
use crate::{
    theme::theme,
    workspace::{browser, session_tree},
};
use gpui::{div, prelude::*, px, rgb, AnyElement, Context};
use gpui_kit::assets::IconName;

impl LocalGui {
    pub(in crate::workspace) fn notification_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.notifications.connection.as_ref()?;
        let count = self.notifications.badge_count();
        let label = if count == 0 {
            "Notifications".into()
        } else {
            format!("Notifications, {count} pending or unread")
        };
        Some(
            div()
                .flex()
                .items_center()
                .child(
                    browser::icon_button(
                        "workspace-notifications",
                        IconName::Bell,
                        "Notifications",
                    )
                    .accessibility_label(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.notifications.open = !this.notifications.open;
                        cx.notify();
                    })),
                )
                .when(count > 0, |button| {
                    button.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme().subtle))
                            .child(count.to_string()),
                    )
                })
                .into_any_element(),
        )
    }

    pub(in crate::workspace) fn notification_center(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.notifications.open {
            return None;
        }
        let narrow = matches!(
            super::super::sidebar::SidebarPlacement::for_width(width),
            super::super::sidebar::SidebarPlacement::Full
        );
        let mut groups = [Vec::new(), Vec::new(), Vec::new()];
        let mut events: Vec<_> = self.notifications.history.iter().collect();
        events.sort_by_key(|(_, event)| std::cmp::Reverse(event.unix_seconds));
        for (source, event) in events {
            let pending = self.notifications.is_pending(source, &event.id);
            let group = match (source, pending) {
                (Destination::Session(_), true) => 0,
                (Destination::Chat(_), true) => 1,
                _ => 2,
            };
            groups[group].push(self.notification_row(source, event, pending, cx));
        }
        let content = ["Response needed", "New replies", "Recent"]
            .into_iter()
            .zip(groups)
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(label, rows)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(rgb(theme().muted))
                            .child(label),
                    )
                    .children(rows)
            });

        Some(
            div()
                .id("workspace-notification-center")
                .debug_selector(|| "workspace-notification-center".into())
                .absolute()
                .when(narrow, |panel| panel.inset_0())
                .when(!narrow, |panel| {
                    panel
                        .top(px(44.))
                        .right_2()
                        .w(px(360.))
                        .max_h(px(460.))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(theme().border))
                })
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .bg(rgb(theme().surface))
                .occlude()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .px_2()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .when(narrow, |head| {
                                    head.child(
                                        div()
                                            .id("workspace-notifications-back")
                                            .h(px(44.))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .child("‹ Workspace")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_notifications(cx)
                                            })),
                                    )
                                })
                                .child("Notifications"),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    session_tree::action_button(
                                        "notification-settings",
                                        "Settings",
                                        self.notifications.settings_open,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.notifications.settings_open =
                                                !this.notifications.settings_open;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .when(!narrow, |head| {
                                    head.child(
                                        browser::icon_button(
                                            "workspace-notifications-close",
                                            IconName::Close,
                                            "Close notifications",
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.close_notifications(cx)
                                            }),
                                        ),
                                    )
                                }),
                        ),
                )
                .when(self.notifications.settings_open, |panel| {
                    panel.child(self.notification_settings(cx))
                })
                .child(
                    div()
                        .id("workspace-notification-list")
                        .min_h_0()
                        .overflow_y_scroll()
                        .when(self.notifications.history.is_empty(), |list| {
                            list.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .text_sm()
                                    .text_color(rgb(theme().muted))
                                    .child("No notifications"),
                            )
                        })
                        .children(content),
                )
                .into_any_element(),
        )
    }

    fn notification_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::platform::notifications as host;
        use crate::workspace::session_tree::action_button;
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .px_2()
            .py_1()
            .child(
                action_button(
                    "enable-system-notifications",
                    "Enable system notifications",
                    false,
                )
                .on_click(cx.listener(|this, _, _, _| this.platform.enable_notifications())),
            )
            .child(
                action_button("test-system-notification", "Test notification", false)
                    .on_click(cx.listener(|this, _, _, _| this.platform.test_notification())),
            )
            .child(
                action_button(
                    "toggle-reply-sound",
                    if host::reply_sound() {
                        "Reply sound on"
                    } else {
                        "Reply sound off"
                    },
                    host::reply_sound(),
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    host::toggle_reply_sound();
                    cx.notify();
                })),
            )
    }

    fn notification_row(
        &self,
        source: &Destination,
        event: &Event,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let detail = match (source, &event.kind) {
            (
                Destination::Session(node),
                Kind::SessionAttention { session, .. } | Kind::AutoReviewDenied { session, .. },
            ) => {
                format!(
                    "{} / {}",
                    self.notification_node(node.as_deref()),
                    session_tree::display_label(session)
                )
            }
            (Destination::Chat(source), Kind::ChatReply { subject, .. }) => {
                let node = self.notification_node(Some(source.destination()));
                if subject.is_empty() {
                    node
                } else {
                    format!("{node} / {}", session_tree::display_label(subject))
                }
            }
            _ => String::new(),
        };
        let event_id = event.id.clone();
        let unread = self.notifications.unread_notices.contains(&event_id);
        let can_open = pending
            || matches!(
                event.kind,
                Kind::ChatReply { .. } | Kind::AutoReviewDenied { .. }
            );
        div()
            .id(gpui::SharedString::from(format!(
                "workspace-event-{}",
                event.id
            )))
            .debug_selector({
                let id = event.id.clone();
                move || format!("workspace-event-{id}").into()
            })
            .min_h(px(44.))
            .px_3()
            .py_2()
            .rounded_sm()
            .when(pending || unread, |row| row.bg(rgb(theme().selected)))
            .child(div().text_sm().child(match (&event.kind, pending) {
                (Kind::SessionAttention { .. }, false) => "Response request closed",
                _ => title(&event.kind),
            }))
            .child(div().text_xs().text_color(rgb(theme().muted)).child(detail))
            .when(can_open, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(rgb(theme().selected)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_notification(&event_id, window, cx);
                    }))
            })
    }

    pub(in crate::workspace) fn notification_back_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.notifications.previous.as_ref()?;
        Some(
            session_tree::action_button("return-after-notification", "‹ Previous", false)
                .accessibility_label("Return to previous workspace view")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.restore_notification_workspace(window, cx);
                }))
                .into_any_element(),
        )
    }
}
