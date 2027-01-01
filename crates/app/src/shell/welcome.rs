//! The welcome screen, in place of the ticket while no workspace is open: what Tandom is, the
//! ways to start (new workspace, clone, open a folder, or pick one of the workspaces found), and
//! a checklist of what it needs on this computer (git, and an agent such as Claude Code or Codex).

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::setup::{SetupCheck, ToolCheck};

use super::{Menu, Shell};
use crate::access;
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
        let lead = "Every project gets a workspace, every task its own worktree of each repo, and Claude works next to your code.";
        let mut actions = Vec::new();
        // the first one stands out
        let colour = if found > 0 { theme::text_soft() } else { accent };
        if found > 0 {
            actions.push(action(
                "welcome-open-workspace",
                assets::ICON_GRID,
                "Open a workspace",
                format!("{found} found in your projects folder"),
                accent,
                true,
                cx.listener(|this, _, window, cx| this.toggle_menu(Menu::AllWorkspaces, window, cx)),
            ));
        }
        actions.push(action(
            "welcome-new-workspace",
            assets::ICON_PLUS,
            "New workspace",
            "Clone your repos, or move clones you have, into one".into(),
            colour,
            found == 0,
            cx.listener(|this, _, window, cx| this.open_new_workspace(window, cx)),
        ));
        actions.push(action(
            "welcome-clone",
            assets::ICON_DOWNLOAD,
            "Clone a repository",
            "From a URL, GitHub, GitLab or Bitbucket".into(),
            theme::text_soft(),
            false,
            cx.listener(|this, _, window, cx| this.open_clone_repo(window, cx)),
        ));
        actions.push(action(
            "welcome-open-folder",
            assets::ICON_FOLDER,
            "Open a folder",
            "Any folder, no workspace needed".into(),
            theme::text_soft(),
            false,
            cx.listener(|this, _, window, cx| this.open_folder(window, cx)),
        ));
        actions.push(action(
            "welcome-chats",
            assets::ICON_ASK,
            "Ask a question",
            "A chat without a project".into(),
            theme::text_soft(),
            false,
            cx.listener(|this, _, window, cx| this.open_chats(true, window, cx)),
        ));

        let projects = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(theme::font_small())
            .text_color(theme::muted())
            .child(div().flex_none().child("Projects go in"))
            .child(div().min_w_0().truncate().font_family(theme::MONO_FONT).text_color(theme::text_soft()).child(ui::short_path(&self.projects_dir)))
            .child(
                ui::clickable("welcome-projects-folder")
                    .flex_none()
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(theme::radius())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_soft())
                    .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                    .child("Change…")
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            );

        div()
            .id("welcome")
            .flex_1()
            .h_full()
            .rounded(theme::radius_panel())
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w(px(568.))
                    .max_w_full()
                    .my_auto()
                    .py(px(40.))
                    .px(px(24.))
                    .flex()
                    .flex_col()
                    .gap(px(30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(img(assets::ICON_TANDOM).size(px(44.)).mb(px(8.)))
                            .child(div().text_size(px(26.)).line_height(px(34.)).font_weight(FontWeight::SEMIBOLD).child(access::prose("Welcome to Tandom")))
                            .child(div().text_size(px(14.)).text_color(theme::text_soft()).line_height(px(22.)).child(access::text("welcome-lead", lead))),
                    )
                    .child(div().flex().flex_col().gap(px(8.)).children(actions))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .children(self.setup.as_ref().filter(|setup| !setup.complete()).map(|setup| render_setup(setup, cx)))
                            .child(projects),
                    ),
            )
            .into_any_element()
    }
}

/// A big row that starts something: an icon, a title and a line under it. The `first` one has a
/// border in the accent colour.
fn action(
    id: &'static str,
    icon: &'static str,
    title: &'static str,
    about: String,
    colour: Hsla,
    first: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ui::fade(id, theme::panel(), theme::hover())
        .aria_label(title)
        .aria_description(about.clone())
        .flex()
        .items_center()
        .gap(px(14.))
        .px(px(16.))
        .py(px(13.))
        .rounded(px(9.))
        .border_1()
        .border_color(if first { colour } else { theme::border() })
        .child(ui::glyph(icon, px(18.), colour))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_size(theme::font_small()).text_color(theme::muted()).truncate().child(about)),
        )
        .child(ui::glyph(assets::ICON_CHEVRON_RIGHT, theme::chevron_size(), theme::muted()))
        .on_click(on_click)
        .into_any_element()
}

/// "Before you start": git, and the agents with how to install or sign in to each.
fn render_setup(setup: &SetupCheck, cx: &mut Context<Shell>) -> AnyElement {
    let rows = [
        tool_row("welcome-setup-git", "Git", &setup.git, "Tandom runs git for everything", "", "https://git-scm.com/downloads"),
        tool_row("welcome-setup-claude", "Claude Code", &setup.claude, "You need only one agent", "Run `claude` in a terminal, or pick the API key in Settings", "https://code.claude.com"),
        tool_row("welcome-setup-codex", "Codex", &setup.codex, "You need only one agent", "Run `codex login` in a terminal", "https://github.com/openai/codex"),
    ];
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).text_color(theme::text_soft()).child("Before you start"))
                .child(
                    ui::ghost_button("welcome-setup-recheck", "")
                        .aria_label("Check again")
                        .gap(px(6.))
                        .child(ui::glyph(assets::ICON_REFRESH, px(12.), theme::muted()))
                        .child("Check again")
                        .mr(px(-12.))
                        .text_size(theme::font_small())
                        .on_click(cx.listener(|this, _, _, cx| this.check_setup(cx))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(9.))
                .border_1()
                .border_color(theme::border())
                .children(rows.into_iter().enumerate().map(|(ix, row)| row.when(ix > 0, |row| row.border_t_1().border_color(theme::border())))),
        )
        .into_any_element()
}

/// A line of the checklist: a tick when the tool is ready, else what to do and a link.
fn tool_row(id: &'static str, name: &'static str, tool: &ToolCheck, missing: &str, sign_in: &str, url: &'static str) -> Div {
    let (shape, words) = match (tool.program.is_some(), tool.signed_in) {
        (true, true) => (ui::Status::Done, "Ready".to_string()),
        (true, false) => (ui::Status::NeedsYou, format!("Not signed in. {sign_in}.")),
        (false, _) => (ui::Status::Idle, format!("Not installed. {missing}.")),
    };
    div()
        .flex()
        .items_center()
        .gap(px(11.))
        .min_h(px(46.))
        .px(px(14.))
        .child(div().flex_none().child(ui::status(shape, px(14.))))
        .child(div().flex_none().w(px(92.)).font_weight(FontWeight::MEDIUM).child(name))
        .child(div().flex_1().min_w_0().py(px(6.)).text_size(theme::font_small()).text_color(theme::muted()).child(words))
        .when(tool.program.is_none(), |row| {
            row.child(ui::ghost_button(id, "Get it").on_click(move |_, _, cx| cx.open_url(url)))
        })
}
