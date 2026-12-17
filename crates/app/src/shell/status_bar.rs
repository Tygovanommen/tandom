//! The status bar: git state per repo on the left; path, language and Saved/Modified of the
//! active file on the right.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ahead_of, Menu, Shell};
use crate::{theme, ui};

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
                        (0, 0) => "clean".to_string(),
                        (0, ahead) => format!("↑{ahead}"),
                        (changed, 0) => format!("{changed} changed"),
                        (changed, ahead) => format!("{changed} changed ↑{ahead}"),
                    };
                    (s.branch.clone().unwrap_or_else(|| "detached".into()), state, s.changed > 0 || ahead > 0)
                }
            };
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
                        .child(div().text_color(if dirty { theme::amber_text() } else { theme::green_text() }).child(state))
                        .on_click(cx.listener(move |this, _, window, cx| this.toggle_menu(Menu::Git(ix), window, cx))),
                )
                .when(self.menu == Some(Menu::Git(ix)), |anchor| anchor.child(self.render_git_menu(ix, cx)))
                .when(self.menu == Some(Menu::Changes(ix)), |anchor| anchor.child(self.render_changes_menu(ix, cx)))
            })
            .collect();
        div()
            .id("status-bar")
            .h(theme::STATUS_BAR_HEIGHT)
            .flex()
            .flex_none()
            .items_center()
            // 16 px between items as in the mockup; the repo buttons bring 6 px of their own.
            .gap(px(16.))
            .pl(theme::RAIL_WIDTH + theme::GAP)
            .pr(px(12.))
            .text_size(theme::FONT_SMALL)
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
    }
}
