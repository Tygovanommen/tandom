//! The title bar: workspace switcher, ticket switcher and VCS widget, plus the menus that hang
//! under the switchers.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::access::Explained as _;
use super::{Menu, Shell};
use crate::theme::px;
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

/// The small square with a workspace's initials.
pub(super) fn badge(name: &str, accent: WorkspaceAccent, size: Pixels, radius: Pixels, font: Pixels) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(radius)
        .bg(accent.badge_bg())
        .text_color(accent.badge_fg())
        .text_size(font)
        .font_weight(FontWeight::SEMIBOLD)
        .child(ui::initials(name))
}

impl Shell {
    pub(super) fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.active_workspace().map(|(ix, ws)| (ws.name.clone(), self.workspace_accent(ix)));
        // A plain folder that is no git checkout has no tickets: no ticket switcher, and its name
        // only once.
        let folder = self.active_workspace().is_some_and(|(_, ws)| !ws.has_tickets());
        let ticket = self.active_ticket().filter(|_| !folder).map(|t| t.name.clone());

        let switcher = |id: &'static str, rest: Hsla, hover: Hsla| {
            ui::fade(id, rest, hover).flex().flex_none().items_center().h(px(28.)).rounded(theme::radius()).cursor_pointer()
        };
        let chevron = || ui::glyph(assets::ICON_CHEVRON_DOWN, px(9.), theme::muted());
        let toggle = |id: &'static str, icon: &'static str| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(theme::tool_size())
                .rounded(theme::radius())
                .cursor_pointer()
                .hover(|s| s.bg(theme::raised()))
                .child(ui::glyph(icon, theme::tool_icon(), theme::text_soft()))
        };

        div()
            .id("title-bar")
            .relative()
            .h(theme::title_bar_height())
            .flex_none()
            // Linux: the bar is a caption area for the system (drag). On macOS the regions below
            // drag and zoom themselves.
            .when(!cfg!(target_os = "macos"), |bar| bar.window_control_area(WindowControlArea::Drag))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .pr(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .h_full()
                            .gap(theme::gap())
                            // The room for the traffic lights on macOS; it drags and zooms like the rest.
                            .child(self.title_region("title-bar-left", cx).w(theme::title_bar_left() - theme::gap()).h_full().flex_none())
                            // Always there, also with no workspace open: its menu lists every
                            // workspace, then New workspace, Open folder and Clone repository.
                            .child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .child(
                                        switcher("workspace-switcher", theme::switcher_bg().opacity(0.), theme::switcher_bg())
                                            .aria_label(match &workspace {
                                                Some((name, _)) => format!("Workspace: {name}"),
                                                None => "Open workspace".to_string(),
                                            })
                                            .aria_expanded(self.menu == Some(Menu::AllWorkspaces))
                                            .gap(px(7.))
                                            .pl(px(4.))
                                            .pr(px(8.))
                                            .map(|s| match workspace {
                                                Some((name, accent)) => s
                                                    .child(badge(&name, accent, px(20.), px(5.), px(10.)))
                                                    .child(div().max_w(px(220.)).truncate().font_weight(FontWeight::SEMIBOLD).child(name)),
                                                None => s
                                                    .pl(px(8.))
                                                    .child(ui::glyph(assets::ICON_GRID, px(14.), theme::text_soft()))
                                                    .child(div().text_color(theme::text_soft()).child("Open workspace")),
                                            })
                                            .child(chevron())
                                            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::AllWorkspaces, window, cx))),
                                    ),
                            )
                            .when_some(ticket, |bar, name| {
                                bar.child(
                                    div().relative().flex_none().child(
                                        switcher(
                                            "ticket-switcher",
                                            if self.menu == Some(Menu::Tickets) { theme::switcher_bg() } else { theme::switcher_bg().opacity(0.) },
                                            theme::switcher_bg(),
                                        )
                                        .aria_label(format!("Worktree: {name}"))
                                        .aria_expanded(self.menu == Some(Menu::Tickets))
                                        .gap(px(7.))
                                        .px(px(8.))
                                        .child(ui::glyph(assets::ICON_BRANCH, px(13.), theme::muted()))
                                        .child(div().max_w(px(220.)).truncate().font_weight(FontWeight::MEDIUM).child(name))
                                        .child(chevron())
                                        .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Tickets, window, cx))),
                                    )
                                    .when(self.menu == Some(Menu::Tickets), |anchor| anchor.child(self.render_ticket_menu(window, cx))),
                                )
                            })
                            // A collapsed Files panel comes back from the active workspace's
                            // badge on the rail.
                            .when_some(self.vcs_branch_label(), |bar, label| bar.child(self.render_vcs_widget(label, cx)))
                            .children(self.render_pull_chip(cx))
                            .when_some(self.git_running.clone(), |bar, running| {
                                bar.child(
                                    div()
                                        .id("git-running")
                                        .test_support()
                                        .max_w(px(260.))
                                        .truncate()
                                        .text_size(theme::font_small())
                                        .child(ui::late("git-running-line", ui::working_line(running, theme::amber_text()))),
                                )
                            })
                            // The empty stretch between the two groups: a double click zooms the
                            // window, and on macOS it moves it.
                            .child(self.title_region("title-bar-centre", cx).flex_1().min_w(theme::gap()).h_full()),
                    )
                    .child({
                        let right = div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(theme::gap());
                        #[cfg(target_os = "macos")]
                        let right = right.children(self.render_talking(cx));
                        let right = right
                            .children(self.render_background_tasks(cx))
                            .children(self.render_limits(cx))
                            .child(self.render_chats_button(cx));
                        let agentic = self.state.agentic_mode;
                        let right = right.when(self.active_view().is_some(), |right| {
                            right.child(
                                toggle("toggle-agentic-mode", if agentic { assets::ICON_CODE } else { assets::ICON_ROBOT })
                                    .explain(if agentic { "Back to the editor" } else { "Agentic mode: sessions, conversation and changes" })
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_agentic_mode(window, cx))),
                            )
                        });
                        // An open Claude panel hides itself from its own header; collapsed, it
                        // comes back from here.
                        right.when(self.claude_hidden() && self.active_view().is_some(), |right| {
                            right.child(
                                toggle("toggle-claude-panel", assets::ICON_PANEL_RIGHT_OPEN)
                                    .explain("Show Claude")
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_claude_panel(window, cx))),
                            )
                        })
                    }),
            )
    }

    /// The microphone is on in a session that is not in view: a click goes there, Done ends it.
    #[cfg(target_os = "macos")]
    fn render_talking(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (dir, talking) = self.talking_elsewhere(cx)?;
        let (panel, session) = (self.views.get(&dir)?.claude.clone(), talking.session);
        let show = ui::clickable("title-talking")
            .flex()
            .items_center()
            .min_w_0()
            .gap(px(7.))
            .cursor_pointer()
            .aria_label(format!("The microphone is on in {}", talking.title))
            .child(crate::claude_panel::red_dot())
            .child(div().flex_none().font_family(theme::MONO_FONT).child(crate::claude_panel::clock(talking.seconds)))
            .child(div().max_w(px(180.)).truncate().text_color(theme::text_soft()).child(talking.title))
            .explain("The microphone is on here. Click to go there")
            .on_click(cx.listener(move |this, _, window, cx| this.show_claude_session(&dir, session, window, cx)));
        let done = ui::fade("title-talking-done", theme::text(), theme::text().opacity(0.88))
            .flex()
            .flex_none()
            .items_center()
            .h(px(20.))
            .px(px(8.))
            .rounded(theme::radius_row())
            .cursor_pointer()
            .text_color(theme::input_bg())
            .font_weight(FontWeight::MEDIUM)
            .child("Done")
            .explain("Stop and keep the text")
            .on_click(move |_, _, cx| panel.update(cx, |panel, cx| panel.finish_dictation(cx)));
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(28.))
                .pl(px(10.))
                .pr(px(4.))
                .rounded(theme::radius())
                .border_1()
                .border_color(theme::red())
                .text_size(theme::font_small())
                .child(show)
                .child(done),
        )
    }

    /// PhpStorm's VCS widget: the branch with the incoming (blue) and outgoing (green) arrows
    /// when there are commits to pull or to push. A click opens the branches popup, which has
    /// Update Project, Commit and Push (the shortcuts work too).
    fn render_vcs_widget(&self, label: String, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.menu == Some(Menu::Branches);
        let (incoming, outgoing) = self.vcs_counts();
        let blue = theme::hsla(crate::branch_popup::PULL_BLUE);
        let plural = |n: u32, what: &str| if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") };
        // PhpStorm's tooltip of the widget's arrows.
        let branch_tip = match (incoming, outgoing) {
            (0, 0) => None,
            (i, 0) => Some(format!("There are incoming commits\n{}", plural(i, "incoming commit"))),
            (0, o) => Some(format!("There are outgoing commits\n{}", plural(o, "outgoing commit"))),
            (i, o) => Some(format!("There are incoming and outgoing commits\n{i} incoming and {o} outgoing commits")),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        ui::fade("vcs-branch", if open { theme::switcher_bg() } else { theme::switcher_bg().opacity(0.) }, theme::switcher_bg())
                            .aria_label(format!("Branch: {label}"))
                            .aria_expanded(open)
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(7.))
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(theme::radius())
                            .cursor_pointer()
                            .when_some(branch_tip, |b, tip| b.explain(tip.clone()))
                            .child(ui::glyph(assets::ICON_GIT_BRANCH, px(12.), theme::muted()))
                            .child(
                                div()
                                    .max_w(px(260.))
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(theme::font_small())
                                    .text_color(theme::text_soft())
                                    .child(label),
                            )
                            .when(incoming > 0 || outgoing > 0, |b| {
                                b.child(
                                    div()
                                        .id("vcs-in-out")
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .when(incoming > 0, |d| d.child(ui::glyph(assets::ICON_PULL, px(13.), blue)))
                                        .when(outgoing > 0, |d| d.child(ui::glyph(assets::ICON_PUSH, px(13.), theme::green_text()))),
                                )
                            })
                            .child(ui::glyph(assets::ICON_CHEVRON_DOWN, px(9.), theme::muted()))
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_branch_popup(window, cx))),
                    )
                    .when_some(self.vcs.branch_popup.clone().filter(|_| open), |anchor, popup| {
                        anchor.child(
                            div().absolute().top(px(30.)).left_0().child(
                                deferred(ui::pop_in(
                                    "branch-popup-pop",
                                    div()
                                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                            this.vcs.branch_popup = None;
                                            this.close_menu(cx);
                                        }))
                                        .child(popup),
                                ))
                                .with_priority(1),
                            ),
                        )
                    }),
            )
    }


    /// An empty stretch of the title bar. A double click zooms the window the way the system
    /// does it: on macOS whatever "double-click a window's title bar to" is set to (zoom by
    /// default), on Linux maximise/restore. On macOS the region also moves the window: the
    /// window is opened with `app_owns_titlebar_drag`, so AppKit leaves both to us and a double
    /// click is not handled twice. The switchers are not part of a region, so clicking them never
    /// drags or zooms.
    fn title_region(&self, id: &'static str, cx: &mut Context<Self>) -> impl ui::Clickable {
        let mac = cfg!(target_os = "macos");
        // Not a control for the keyboard: a plain `div`.
        div()
            .id(id)
            .on_click(cx.listener(move |_, event: &ClickEvent, window, _| {
                if event.click_count() == 2 {
                    if mac {
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                }
            }))
            .when(mac, |region| {
                region
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.title_drag = true))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.title_drag = false))
                    .on_mouse_down_out(cx.listener(|this, _, _, _| this.title_drag = false))
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                        // The first movement with the button down hands the drag to the system.
                        if this.title_drag && event.pressed_button == Some(MouseButton::Left) {
                            this.title_drag = false;
                            window.start_window_move();
                        } else if event.pressed_button != Some(MouseButton::Left) {
                            this.title_drag = false;
                        }
                    }))
            })
    }

    /// A menu hanging under its switcher: painted above everything, closed by a click elsewhere.
    pub(super) fn menu_surface(&self, width: Pixels, cx: &mut Context<Self>) -> (Div, Div) {
        let anchor = div().absolute().top(px(30.)).left_0();
        let surface = ui::popup().w(width).on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));
        (anchor, surface)
    }

    fn render_ticket_menu(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (anchor, surface) = self.menu_surface(px(330.), cx);
        let Some((_, ws)) = self.active_workspace() else {
            return anchor;
        };
        let active = self.active_ticket().cloned();
        let rows = ws.tickets.iter().enumerate().map(|(ix, ticket)| {
            let selected = active.as_ref().is_some_and(|a| a.dir == ticket.dir);
            let summary = self.summary(ticket);
            let dir = ticket.dir.clone();
            // A ticket whose Claude is in the middle of a turn says so.
            let running = self.views.get(&ticket.dir).is_some_and(|view| view.claude.read(cx).is_running());
            ui::menu_row(ui::eid("ticket-item", ix), selected)
                .aria_label(match (running, self.unread.contains(&ticket.dir)) {
                    (true, _) => format!("{}, Claude is working", ticket.name),
                    (false, true) => format!("{}, Claude finished", ticket.name),
                    (false, false) => ticket.name.clone(),
                })
                .h_auto()
                .py(px(5.))
                .child(ui::status(
                    match (running, self.unread.contains(&ticket.dir)) {
                        (true, _) => ui::Status::Working,
                        (false, true) => ui::Status::Done,
                        (false, false) => ui::Status::Idle,
                    },
                    px(13.),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(ticket.name.clone()))
                        .child(div().truncate().text_size(theme::font_small()).text_color(theme::muted()).child({
                            let git = summary.map(|summary| summary.words());
                            match (running, self.unread.contains(&ticket.dir), git) {
                                (true, _, Some(git)) => format!("Claude is working, {git}"),
                                (true, _, None) => "Claude is working".to_string(),
                                (_, true, Some(git)) => format!("Claude finished, {git}"),
                                (_, true, None) => "Claude finished".to_string(),
                                (_, _, Some(git)) if git == "nothing changed" => "Nothing changed".to_string(),
                                (_, _, Some(git)) => git,
                                (_, _, None) => "…".to_string(),
                            }
                        })),
                )
                .children(self.ticket_pull_marks(ticket).into_iter().map(|(number, status)| {
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .text_size(theme::font_small())
                        .text_color(theme::text_soft())
                        .child(number)
                        .child(ui::status(status, px(11.)))
                }))
                .on_click(cx.listener(move |this, _, window, cx| this.activate(dir.clone(), window, cx)))
        });
        let finish = active.clone().filter(|ticket| !ticket.is_main).map(|ticket| {
            ui::menu_row("finish-ticket", false).child(ui::glyph(assets::ICON_CHECK, px(13.), theme::muted()))
                .child(format!("Finish {}…", ticket.name))
                .on_click(cx.listener(|this, _, window, cx| this.open_finish(window, cx)))
        });
        // The way out of the active ticket: its tracker page, the base's news, a pull request.
        let ticket_actions = active.clone().filter(|ticket| !ticket.is_main).map(|ticket| {
            let worktrees = ticket.repos.iter().any(|r| r.kind == tandom_core::api::RepoKind::Worktree);
            div()
                .flex()
                .flex_col()
                .when_some(self.active_issue(), |col, (key, _)| {
                    col.child(
                        ui::menu_row("ticket-issue", false).child(ui::glyph(assets::ICON_PUSH, px(13.), theme::muted()))
                            .child(format!("Open {key} in the tracker"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_issue(window, cx))),
                    )
                })
                .when(worktrees, |col| {
                    col.child(
                        ui::menu_row("ticket-update-from-base", false).child(ui::glyph(assets::ICON_PULL, px(13.), theme::muted()))
                            .child("Update from base branch…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_update_from_base(window, cx))),
                    )
                    .child(
                        ui::menu_row("ticket-create-pull", false).child(ui::glyph(assets::ICON_PULL_REQUEST, px(13.), theme::muted()))
                            .child("Create pull request…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_create_pull(None, window, cx))),
                    )
                })
        });
        anchor.child(
            deferred(ui::pop_menu(
                "ticket-menu",
                surface
                    .child(ui::menu_title(format!("Worktrees in {}", ws.name)))
                    .child(div().id("ticket-list").flex().flex_col().max_h(ui::list_height(px(360.), px(340.), window)).overflow_y_scroll().children(rows))
                    .child(ui::menu_separator())
                    .child(
                        ui::menu_row("new-ticket", false).child(ui::glyph(assets::ICON_PLUS, px(13.), theme::muted()))
                            .child("New worktree…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_new_ticket(window, cx))),
                    )
                    .child(
                        ui::menu_row("ticket-open-pulls", false).child(ui::glyph(assets::ICON_PULL_REQUEST, px(13.), theme::muted()))
                            .child("Open pull requests…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_pull_list(window, cx))),
                    )
                    .when_some(active.clone().filter(|ticket| !ticket.is_main), |menu, ticket| menu.child(ui::menu_separator()).child(ui::menu_title(ticket.name)))
                    .children(ticket_actions)
                    .children(finish),
            ))
            .with_priority(1),
        )
    }
}
