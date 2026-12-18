//! The status bar: git state per repo on the left; path, language and Saved/Modified of the
//! active file in the middle; a dropdown of running subagents, over every open ticket, on the
//! right.

use std::time::Instant;

use gpui_kit::component::{spinner::Spinner, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ahead_of, Menu, Shell};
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

fn language_label(language: &str) -> &'static str {
    match language {
        "php" => "PHP",
        "javascript" => "JavaScript",
        "typescript" => "TypeScript",
        "tsx" => "TSX",
        "json" => "JSON",
        "markdown" => "Markdown",
        "css" => "CSS",
        "html" => "HTML",
        "vue" => "Vue",
        _ => "Plain text",
    }
}

impl Shell {
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let repos = self.active_ticket().map(Self::repo_roots).unwrap_or_default();
        let file = self.active_view().and_then(|view| view.editor.read(cx).active_file());
        let repo_items: Vec<_> = repos
            .into_iter()
            .enumerate()
            .map(|(ix, repo)| {
            let status = self.statuses.get(&repo.dir);
            let (branch, state, dirty): (String, String, bool) = match status {
                None => (String::new(), String::new(), false),
                Some(s) if s.error.is_some() => ("not a git repo".into(), String::new(), false),
                Some(s) => {
                    let ahead = ahead_of(s);
                    let state = match (s.changed, ahead) {
                        (0, 0) => String::new(),
                        (0, ahead) => format!("↑{ahead}"),
                        (changed, 0) => format!("{changed} changed"),
                        (changed, ahead) => format!("{changed} changed ↑{ahead}"),
                    };
                    (s.branch.clone().unwrap_or_else(|| "detached".into()), state, s.changed > 0 || ahead > 0)
                }
            };
            // A folder that is not a git repo has no git menu: just its name and that.
            if status.is_some_and(|s| s.error.is_some()) {
                return div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(20.))
                    .px(px(6.))
                    .child(div().text_color(theme::text()).child(repo.name))
                    .child(branch)
                    .into_any_element();
            }
            // Each repo is a button that opens its git menu above the bar.
            let open = self.menu == Some(Menu::Git(ix)) || self.menu == Some(Menu::Changes(ix));
            let button = if open {
                ui::fade(ui::eid("git-repo", ix), theme::raised(), theme::raised())
            } else {
                ui::fade_row(ui::eid("git-repo", ix), theme::raised())
            };
            div()
                .relative()
                .flex_none()
                .child(
                    button
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .h(px(20.))
                        .px(px(6.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .child(div().text_color(theme::text()).child(repo.name))
                        .child(branch)
                        .when(!state.is_empty(), |row| {
                            row.child(div().text_color(if dirty { theme::amber_text() } else { theme::green_text() }).child(state))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| this.toggle_menu(Menu::Git(ix), window, cx))),
                )
                .when(self.menu == Some(Menu::Git(ix)), |anchor| anchor.child(self.render_git_menu(ix, cx)))
                .when(self.menu == Some(Menu::Changes(ix)), |anchor| anchor.child(self.render_changes_menu(ix, cx)))
                .into_any_element()
            })
            .collect();
        let tasks = self.background_tasks(cx);
        div()
            .id("status-bar")
            .h(theme::status_bar_height())
            .flex()
            .flex_none()
            .items_center()
            // 16 px between items as in the mockup; the repo buttons bring 6 px of their own.
            .gap(px(16.))
            // From the window edge, under the rail, as PhpStorm: the rail ends above the bar.
            .pl(px(6.))
            .pr(px(12.))
            .text_size(theme::font_small())
            .text_color(theme::muted())
            .whitespace_nowrap()
            .children(repo_items)
            .when_some(self.git_running.clone(), |bar, running| {
                bar.child(div().id("git-running").test_support().flex_none().text_color(theme::amber_text()).child(running))
            })
            .child(div().flex_1())
            .when_some(file, |bar, file| {
                let path = std::iter::once(file.repo.as_str())
                    .filter(|repo| !repo.is_empty())
                    .chain(file.rel.split('/'))
                    .collect::<Vec<_>>()
                    .join(" / ");
                bar.child(div().flex_shrink(1.).min_w_0().truncate().child(path))
                    .child(div().flex_none().child(language_label(file.language)))
                    .child(
                        div()
                            .id("save-state")
                            .flex_none()
                            .when(file.modified, |d| d.text_color(theme::amber_text()))
                            .child(if file.modified { "Modified" } else { "Saved" }),
                    )
            })
            .when(!tasks.is_empty(), |bar| bar.child(self.render_background_tasks(tasks, cx)))
    }

    /// The "N running" chip, and its dropdown of subagents (open upward: it sits above the
    /// chip, since the chip itself is at the bottom of the window).
    fn render_background_tasks(&self, tasks: Vec<super::BackgroundTask>, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.menu == Some(Menu::Background);
        let count = tasks.len();
        div()
            .relative()
            .flex_none()
            .child(
                ui::clickable("background-tasks")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(20.))
                    .px(px(8.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .when(open, |d| d.bg(theme::switcher_bg()))
                    .hover(|s| s.bg(theme::switcher_bg()))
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
                    ui::clickable(ui::eid("background-task", ix))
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
                            .bottom(theme::status_bar_height() + px(4.))
                            .right_0()
                            .child(
                                surface.child(
                                    div().id("background-task-list").flex().flex_col().max_h(px(280.)).overflow_y_scroll().children(rows),
                                ),
                            ),
                    )
                    .with_priority(1),
                )
            })
    }
}
