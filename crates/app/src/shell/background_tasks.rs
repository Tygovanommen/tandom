//! The running subagents, over every open ticket: a chip in the title bar with a dropdown.

use std::time::Instant;

use gpui_kit::component::{spinner::Spinner, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Menu, Shell};
use crate::theme::px;
use crate::{theme, ui};

/// "45s", "1m 21s": how long a background task has been running.
fn elapsed_label(started: Instant) -> String {
    let secs = started.elapsed().as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

impl Shell {
    /// The "N running" chip, and its dropdown of subagents, at the right end of the title bar.
    /// `None` while no subagent runs.
    pub(super) fn render_background_tasks(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tasks = self.background_tasks(cx);
        if tasks.is_empty() {
            return None;
        }
        let open = self.menu == Some(Menu::Background);
        let count = tasks.len();
        let chip = div()
            .relative()
            .flex_none()
            .child(
                ui::clickable("background-tasks")
                    .aria_label(if count == 1 { "1 background task".to_string() } else { format!("{count} background tasks") })
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .when(open, |d| d.bg(theme::switcher_bg()))
                    .hover(|s| s.bg(theme::switcher_bg()))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .whitespace_nowrap()
                    .child(Spinner::new().xsmall().color(theme::muted()))
                    .child(if count == 1 { "1 running".to_string() } else { format!("{count} running") })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Background, window, cx))),
            )
            .when(open, |anchor| {
                let surface = ui::popup()
                    .w(px(320.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
                    .child(ui::menu_title(if count == 1 { "1 background task".to_string() } else { format!("{count} background tasks") }));
                let rows = tasks.into_iter().enumerate().map(|(ix, task)| {
                    let dir = task.ticket_dir.clone();
                    ui::clickable(ui::eid("background-task", ix)).role(Role::MenuItem).aria_label(format!("{}, {}", task.label, task.ticket_name))
                        .flex()
                        .flex_none()
                        .items_start()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(theme::radius_row())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::border_input()))
                        .child(div().mt(px(2.)).child(Spinner::new().xsmall().color(theme::muted())))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().truncate().child(task.label))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.))
                                        .text_size(theme::font_tiny())
                                        .text_color(theme::muted())
                                        .child(task.ticket_name)
                                        .child(elapsed_label(task.started)),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| this.activate(dir.clone(), window, cx)))
                });
                anchor.child(
                    deferred(
                        div()
                            .absolute()
                            .top(px(30.))
                            .right_0()
                            .child(
                                surface.child(
                                    div().id("background-task-list").flex().flex_col().max_h(px(280.)).overflow_y_scroll().children(rows),
                                ),
                            ),
                    )
                    .with_priority(1),
                )
            });
        Some(chip)
    }
}
