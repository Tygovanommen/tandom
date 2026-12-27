//! The subagents and background commands over every open ticket: a chip in the title bar with a
//! dropdown. What ended stays in it as long as in the card of its session (see
//! `claude_panel/agents.rs`): a moment, or when it failed until that was looked at.

use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::AgentOutcome;

use super::{BackgroundTask, Menu, Shell};
use crate::access::Explained as _;
use crate::theme::px;
use crate::{theme, ui};

/// What is seen of a task: the seconds on its clock and how it ended.
pub(super) type Mark = (u64, Option<AgentOutcome>);

fn marks(tasks: &[BackgroundTask]) -> Vec<Mark> {
    tasks.iter().map(|task| (task.task.took.as_secs(), task.task.ended)).collect()
}

/// "45s", "1m 21s", "2h 5m": how long a background task has been running, or ran.
fn elapsed_label(took: Duration) -> String {
    let secs = took.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

/// What the chip says, and the mark before it: what runs counts, then what failed.
fn chip_label(ended: &[Option<AgentOutcome>]) -> (ui::Status, String) {
    let count = |outcome: Option<AgentOutcome>| ended.iter().filter(|ended| **ended == outcome).count();
    match (count(None), count(Some(AgentOutcome::Failed))) {
        (0, 0) => (ui::Status::Done, format!("{} ended", ended.len())),
        (0, failed) => (ui::Status::Failed, format!("{failed} failed")),
        (running, 0) => (ui::Status::Working, format!("{running} running")),
        (running, failed) => (ui::Status::Working, format!("{running} running, {failed} failed")),
    }
}

impl Shell {
    /// Whether the title bar shows something else of the tasks than there is now. Asked when the
    /// panel of a worktree that is not on screen changes, which it does for every word it gets.
    pub(super) fn background_tasks_changed(&self, cx: &App) -> bool {
        marks(&self.background_tasks(cx)) != *self.tasks_drawn.borrow()
    }

    /// The "N running" chip, and its dropdown of tasks, at the right end of the title bar.
    /// `None` while there are none.
    pub(super) fn render_background_tasks(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tasks = self.background_tasks(cx);
        self.tasks_drawn.replace(marks(&tasks));
        if tasks.is_empty() {
            return None;
        }
        let open = self.menu == Some(Menu::Background);
        let count = tasks.len();
        let title = if count == 1 { "1 background task".to_string() } else { format!("{count} background tasks") };
        let (status, label) = chip_label(&tasks.iter().map(|task| task.task.ended).collect::<Vec<_>>());
        let chip = div()
            .relative()
            .flex_none()
            .child(
                ui::clickable("background-tasks")
                    .aria_label(format!("Background tasks: {label}"))
                    .aria_expanded(open)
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
                    .child(ui::status(status, px(12.)))
                    .child(label)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Background, window, cx))),
            )
            .when(open, |anchor| {
                let surface = ui::popup()
                    .w(px(360.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
                    .child(ui::menu_title(title));
                let rows = tasks.into_iter().enumerate().map(|(ix, BackgroundTask { ticket_dir, ticket_name, task })| {
                    let took = elapsed_label(task.took);
                    let failed = task.ended == Some(AgentOutcome::Failed);
                    let status = match task.ended {
                        None => ui::Status::Working,
                        Some(AgentOutcome::Completed) => ui::Status::Done,
                        Some(AgentOutcome::Failed) => ui::Status::Failed,
                        Some(AgentOutcome::Stopped) => ui::Status::Idle,
                    };
                    let said = [task.label.as_str(), task.detail.as_str(), ticket_name.as_str(), took.as_str()];
                    let said = said.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ");
                    let label = SharedString::from(task.label);
                    let (session, task_id) = (task.session, task.task_id);
                    ui::clickable(ui::eid("background-task", ix))
                        .role(Role::MenuItem)
                        .aria_label(said)
                        .flex()
                        .flex_none()
                        .items_start()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(theme::radius_row())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::border_input()))
                        .child(div().flex_none().mt(px(3.)).child(ui::status(status, px(12.))))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().id(ui::eid("background-task-name", ix)).truncate().child(label.clone()).explain_full(label))
                                .when(!task.detail.is_empty(), |col| {
                                    let colour = if failed { theme::red_text() } else { theme::text_soft() };
                                    col.child(div().truncate().text_size(theme::font_small()).text_color(colour).child(task.detail))
                                })
                                .child(div().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(ticket_name)),
                        )
                        .child(div().flex_none().mt(px(2.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(took))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.menu = None;
                            this.show_claude_session(&ticket_dir, session, window, cx);
                            if let (Some(view), Some(task_id)) = (this.views.get(&ticket_dir), &task_id) {
                                view.claude.update(cx, |panel, cx| panel.show_task(session, task_id, cx));
                            }
                        }))
                });
                let rows: Vec<_> = rows.collect();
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tandom_core::api::AgentOutcome;

    use super::{chip_label, elapsed_label};
    use crate::ui;

    #[test]
    fn elapsed() {
        let label = |secs| elapsed_label(Duration::from_secs(secs));
        assert_eq!([0, 59, 60, 81, 3599, 3600, 7530].map(label), ["0s", "59s", "1m 0s", "1m 21s", "59m 59s", "1h 0m", "2h 5m"]);
    }

    #[test]
    fn the_chip_names_what_runs_then_what_failed() {
        use AgentOutcome::{Completed, Failed, Stopped};
        let label = |ended: &[Option<AgentOutcome>]| chip_label(ended).1;
        assert_eq!(label(&[None, None, Some(Completed)]), "2 running");
        assert_eq!(label(&[None, Some(Failed)]), "1 running, 1 failed");
        assert_eq!(label(&[Some(Failed), Some(Completed)]), "1 failed");
        assert_eq!(label(&[Some(Completed), Some(Stopped)]), "2 ended");
        assert!(chip_label(&[None, Some(Failed)]).0 == ui::Status::Working);
        assert!(chip_label(&[Some(Failed)]).0 == ui::Status::Failed);
    }
}
