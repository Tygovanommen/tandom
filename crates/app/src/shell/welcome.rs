//! The welcome screen, in place of the ticket while no workspace is open: what Tandom is, the
//! ways to start (new workspace, clone, open a folder, or pick one of the workspaces found), and
//! a checklist of what it needs on this computer (git, and Claude Code or Codex signed in).

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::setup::{SetupCheck, ToolCheck};

use super::{Menu, Shell};
use crate::theme::px;
use crate::{assets, theme, ui};

impl Shell {
    /// Looks again at what is installed (in the background). Only while the welcome screen
    /// is up: it is the only place that shows it.
    pub(super) fn check_setup(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        let connection = self.state.claude.connection;
        let checked = cx.background_spawn(async move { tandom_core::setup::check(connection) });
        cx.spawn(async move |this, cx| {
            let setup = checked.await;
            this.update(cx, |this, cx| {
                if this.setup.as_ref() != Some(&setup) {
                    this.setup = Some(setup);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        let found = self.workspaces.len();
        let lead = if found == 0 {
            format!(
                "Every project gets a workspace, every ticket its own folder with a git worktree of each repo, and Claude works next to your code. No workspaces in {} yet: start with one of these.",
                self.projects_dir.display()
            )
        } else {
            "Every project gets a workspace, every ticket its own folder with a git worktree of each repo, and Claude works next to your code.".to_string()
        };
        let mut actions = Vec::new();
        if found > 0 {
            actions.push(action(
                "welcome-open-workspace",
                assets::ICON_GRID,
                "Open a workspace",
                format!("{found} found in your projects folder"),
                accent,
                cx.listener(|this, _, window, cx| this.toggle_menu(Menu::AllWorkspaces, window, cx)),
            ));
        }
        actions.push(action(
            "welcome-new-workspace",
            assets::ICON_PLUS,
            "New workspace",
            "Clone your repos, or move clones you have, into one".into(),
            accent,
            cx.listener(|this, _, window, cx| this.open_new_workspace(window, cx)),
        ));
        actions.push(action(
            "welcome-clone",
            assets::ICON_DOWNLOAD,
            "Clone a repository",
            "From a URL, GitHub or GitLab".into(),
            accent,
            cx.listener(|this, _, window, cx| this.open_clone_repo(window, cx)),
        ));
        actions.push(action(
            "welcome-open-folder",
            assets::ICON_FOLDER_OPEN,
            "Open a folder",
            "Any folder, without tickets".into(),
            accent,
            cx.listener(|this, _, window, cx| this.open_folder(window, cx)),
        ));

        let projects = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(theme::font_small())
            .text_color(theme::muted())
            .child(format!("Projects folder: {}", self.projects_dir.display()))
            .child(
                ui::clickable("welcome-projects-folder")
                    .text_color(accent)
                    .hover(|s| s.underline())
                    .child("Change")
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            );

        div()
            .id("welcome")
            .flex_1()
            .h_full()
            .rounded(theme::radius_panel())
            .bg(theme::panel())
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w(px(560.))
                    .max_w_full()
                    .my_auto()
                    .py(px(40.))
                    .px(px(24.))
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(div().text_size(px(22.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD).child("Welcome to Tandom"))
                            .child(div().text_color(theme::text_soft()).line_height(px(20.)).child(lead)),
                    )
                    .child(div().flex().flex_col().gap(px(6.)).children(actions))
                    .child(projects)
                    .children(self.setup.as_ref().filter(|setup| !setup.complete()).map(|setup| render_setup(setup, cx))),
            )
            .into_any_element()
    }
}

/// A big row that starts something: an icon, a title and a line under it.
fn action(
    id: &'static str,
    icon: &'static str,
    title: &'static str,
    about: String,
    accent: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ui::fade_row(id, theme::hover())
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .py(px(10.))
        .rounded(theme::radius_row())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(32.))
                .rounded(px(8.))
                .bg(theme::raised())
                .child(ui::glyph(icon, px(16.), accent)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_size(theme::font_small()).text_color(theme::muted()).truncate().child(about)),
        )
        .on_click(on_click)
        .into_any_element()
}

/// "Before you start": git, and the agents with how to install or sign in to each.
fn render_setup(setup: &SetupCheck, cx: &mut Context<Shell>) -> AnyElement {
    let git_hint = "Tandom runs git for everything. Install it, then come back.";
    let claude_hint = if setup.claude.program.is_none() {
        "Install Claude Code, then run `claude` once in a terminal to sign in."
    } else {
        "Run `claude` once in a terminal to sign in, or pick the API key in Settings → AI agents."
    };
    let codex_hint =
        if setup.codex.program.is_none() { "Or install Codex (npm install -g @openai/codex)." } else { "Run `codex login` once in a terminal." };
    let mut rows = vec![tool_row("welcome-setup-git", assets::ICON_GIT, "Git", &setup.git, git_hint, "https://git-scm.com/downloads")];
    rows.push(tool_row("welcome-setup-claude", assets::ICON_CLAUDE, "Claude Code", &setup.claude, claude_hint, "https://code.claude.com"));
    rows.push(tool_row("welcome-setup-codex", assets::ICON_OPENAI, "Codex", &setup.codex, codex_hint, "https://github.com/openai/codex"));
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Before you start"))
                .child(
                    ui::button("welcome-setup-recheck", "Check again", ui::ButtonKind::Secondary, false)
                        .on_click(cx.listener(|this, _, _, cx| this.check_setup(cx))),
                ),
        )
        .child(
            div()
                .text_size(theme::font_small())
                .text_color(theme::muted())
                .child("Tandom needs git, and Claude Code or Codex for the agent panel."),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(theme::radius_row())
                .border_1()
                .border_color(theme::border())
                .children(rows.into_iter().enumerate().map(|(ix, row)| row.when(ix > 0, |row| row.border_t_1().border_color(theme::border())))),
        )
        .into_any_element()
}

/// A line of the checklist: a tick when the tool is ready, else what to do and a link.
fn tool_row(id: &'static str, icon: &'static str, name: &'static str, tool: &ToolCheck, hint: &'static str, url: &'static str) -> Div {
    let (status, colour) = match (tool.program.is_some(), tool.signed_in) {
        (true, true) => ("Ready", theme::green_text()),
        (true, false) => ("Not signed in", theme::amber_text()),
        (false, _) => ("Not installed", theme::amber_text()),
    };
    let ready = tool.ready();
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(8.))
        .child(div().flex_none().child(ui::glyph(icon, px(16.), theme::text_soft())))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(name)
                        .child(div().text_size(theme::font_small()).text_color(colour).child(status)),
                )
                .when(!ready, |col| col.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(hint))),
        )
        .when(ready, |row| row.child(ui::glyph(assets::ICON_CHECK, px(14.), theme::green_text())))
        .when(!ready && tool.program.is_none(), |row| {
            row.child(
                ui::button(id, "Get it", ui::ButtonKind::Secondary, false).on_click(move |_, _, cx| cx.open_url(url)),
            )
        })
}
