//! The title bar: workspace switcher, ticket switcher and VCS widget, plus the menus that hang
//! under the switchers.

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Menu, Shell};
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
    pub(super) fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.active_workspace().map(|(ix, ws)| (ws.name.clone(), WorkspaceAccent::for_index(ix)));
        // A plain folder has no tickets: no ticket switcher, and its name only once.
        let folder = self.active_workspace().is_some_and(|(_, ws)| ws.folder);
        let ticket = self.active_ticket().filter(|_| !folder).map(|t| t.name.clone());

        let switcher = |id: &'static str, rest: Hsla, hover: Hsla| {
            ui::fade(id, rest, hover).flex().flex_none().items_center().h(px(28.)).rounded(theme::RADIUS).cursor_pointer()
        };
        let chevron = || ui::glyph(assets::ICON_CHEVRON_DOWN, theme::CHEVRON_SIZE, theme::muted());
        let toggle = |id: &'static str, icon: &'static str| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(theme::RADIUS)
                .cursor_pointer()
                .hover(|s| s.bg(theme::raised()))
                .child(ui::glyph(icon, theme::ICON_SIZE, theme::muted()))
        };

        div()
            .id("title-bar")
            .relative()
            .h(theme::TITLE_BAR_HEIGHT)
            .flex_none()
            // Windows and Linux: the bar is a caption area for the system (drag, and on Windows
            // the double click that maximises). On macOS the regions below do both themselves.
            .when(!cfg!(target_os = "macos"), |bar| bar.window_control_area(WindowControlArea::Drag))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .pr(px(10.))
                    // The room for the traffic lights on macOS; it drags and zooms like the rest.
                    .child(self.title_region("title-bar-left", cx).w(theme::TITLE_BAR_LEFT).h_full().flex_none())
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(theme::GAP)
                            // Always there, also with no workspace open: its menu is the way to
                            // All workspaces, New workspace, Open folder and Clone repository.
                            .child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .child(
                                        switcher("workspace-switcher", theme::switcher_bg(), theme::raised())
                                            .gap(px(8.))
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
                                            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Workspaces, window, cx))),
                                    )
                                    .when(self.menu == Some(Menu::Workspaces), |anchor| anchor.child(self.render_workspace_menu(cx))),
                            )
                            .when_some(ticket, |bar, name| {
                                bar.child(
                                    div().relative().flex_none().child(
                                        switcher(
                                            "ticket-switcher",
                                            if self.menu == Some(Menu::Tickets) { theme::switcher_bg() } else { theme::switcher_bg().opacity(0.) },
                                            theme::switcher_bg(),
                                        )
                                        .gap(px(6.))
                                        .px(px(8.))
                                        .child(ui::glyph(assets::ICON_BRANCH, px(14.), theme::muted()))
                                        .child(name)
                                        .child(chevron())
                                        .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Tickets, window, cx))),
                                    )
                                    .when(self.menu == Some(Menu::Tickets), |anchor| anchor.child(self.render_ticket_menu(cx))),
                                )
                            })
                            // A collapsed Files panel comes back from the active workspace's
                            // badge on the rail.
                            .when_some(self.vcs_branch_label(), |bar, label| bar.child(self.render_vcs_widget(label, cx))),
                    )
                    // The empty stretch between the two groups: a double
                    // click zooms the window, and on macOS it moves it.
                    .child(self.title_region("title-bar-centre", cx).flex_1().min_w(theme::GAP).h_full())
                    .child({
                        let right = div().flex().flex_none().items_center().gap(theme::GAP);
                        let right = right.when(self.active_view().is_some(), |right| {
                            right.child(
                                toggle("toggle-agentic-mode", assets::ICON_SPARKLES)
                                    .when(self.state.agentic_mode, |b| b.bg(theme::switcher_bg()))
                                    .tooltip(|window, cx| {
                                        Tooltip::new("Agentic mode: just the conversation, no files or editor").build(window, cx)
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_agentic_mode(window, cx))),
                            )
                        });
                        #[cfg(target_os = "macos")]
                        let browser_open = self.active_view().is_some_and(|view| view.editor.read(cx).browser_tab_open());
                        #[cfg(target_os = "macos")]
                        let right = right.child(
                            toggle("toggle-browser-panel", assets::ICON_GLOBE)
                                .when(browser_open, |b| b.bg(theme::switcher_bg()))
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_browser_panel(window, cx))),
                        );
                        // An open Claude panel hides itself from its own header; collapsed, it
                        // comes back from here.
                        right.when(self.state.claude_collapsed, |right| {
                            right.child(
                                toggle("toggle-claude-panel", assets::ICON_PANEL_RIGHT_OPEN)
                                    .tooltip(|window, cx| Tooltip::new("Show Claude").build(window, cx))
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_claude_panel(window, cx))),
                            )
                        })
                    }),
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
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(theme::RADIUS)
                            .cursor_pointer()
                            .when_some(branch_tip, |b, tip| b.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
                            .child(ui::glyph(assets::ICON_GIT_BRANCH, px(14.), theme::muted()))
                            .child(div().max_w(px(220.)).truncate().child(label))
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
                            .child(ui::glyph(assets::ICON_CHEVRON_DOWN, theme::CHEVRON_SIZE, theme::muted()))
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_branch_popup(window, cx))),
                    )
                    .when_some(self.vcs.branch_popup.clone().filter(|_| open), |anchor, popup| {
                        anchor.child(
                            div().absolute().top(px(30.)).left_0().child(
                                deferred(
                                    div()
                                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                            this.vcs.branch_popup = None;
                                            this.close_menu(cx);
                                        }))
                                        .child(popup),
                                )
                                .with_priority(1),
                            ),
                        )
                    }),
            )
    }


    /// An empty stretch of the title bar. A double click zooms the window the way the system
    /// does it: on macOS whatever "double-click a window's title bar to" is set to (zoom by
    /// default), on Linux maximise/restore; on Windows the system's own caption handling does
    /// it (see `render_title_bar`). On macOS the region also moves the window: the window is
    /// opened with `app_owns_titlebar_drag`, so AppKit leaves both to us and a double click is
    /// not handled twice. The switchers are not part of a region, so clicking them never drags
    /// or zooms.
    fn title_region(&self, id: &'static str, cx: &mut Context<Self>) -> impl ui::Clickable {
        let mac = cfg!(target_os = "macos");
        let windows = cfg!(target_os = "windows");
        ui::clickable(id)
            .when(!windows, |region| {
                region.on_click(cx.listener(move |_, event: &ClickEvent, window, _| {
                    if event.click_count() == 2 {
                        if mac {
                            window.titlebar_double_click();
                        } else {
                            window.zoom_window();
                        }
                    }
                }))
            })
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
    fn menu_surface(&self, width: Pixels, cx: &mut Context<Self>) -> (Div, Div) {
        let anchor = div().absolute().top(px(30.)).left_0();
        let surface = ui::popup().w(width).on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));
        (anchor, surface)
    }

    /// The workspaces on the rail (the ones that were opened), and the way to all others.
    fn render_workspace_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active_workspace().map(|(ix, _)| ix);
        let (anchor, surface) = self.menu_surface(px(260.), cx);
        let rows = self.rail_workspaces().into_iter().enumerate().map(|(row, ix)| {
            let ws = &self.workspaces[ix];
            let selected = active == Some(ix);
            ui::menu_row(ui::eid("workspace-item", row), selected)
                .child(badge(&ws.name, WorkspaceAccent::for_index(ix), px(20.), px(5.), px(10.)))
                .child(div().flex_1().min_w_0().truncate().when(selected, |d| d.font_weight(FontWeight::SEMIBOLD)).child(ws.name.clone()))
                .child(
                    div()
                        .text_size(theme::FONT_SMALL)
                        .text_color(if selected { theme::white() } else { theme::text_soft() })
                        .child(if self.workspace_unread(ws) {
                            "Claude finished".to_string()
                        } else if ws.folder {
                            "folder".to_string()
                        } else {
                            match ws.tickets.len().saturating_sub(1) {
                                0 => "no tickets".to_string(),
                                1 => "1 ticket".to_string(),
                                n => format!("{n} tickets"),
                            }
                        }),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.switch_workspace(ix, window, cx)))
        });
        let total = self.workspaces.len();
        let any_open = !self.rail_workspaces().is_empty();
        // a plain folder has no repos to manage
        let editable = self.active_workspace().is_some_and(|(_, ws)| !ws.folder);
        anchor.child(
            deferred(ui::pop_in(
                "workspace-menu",
                surface
                    .when(any_open, |menu| {
                        menu.child(ui::menu_title("Open workspaces"))
                            .child(div().id("workspace-list").flex().flex_col().max_h(px(360.)).overflow_y_scroll().children(rows))
                            .child(ui::menu_separator())
                    })
                    .when(editable, |menu| {
                        menu.child(
                            ui::menu_row("workspace-edit", false)
                                .child(ui::glyph(assets::ICON_PENCIL, px(14.), theme::text_soft()))
                                .child(div().flex_1().child("Edit workspace…"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_edit_workspace(window, cx)
                                })),
                        )
                        .child(ui::menu_separator())
                    })
                    .child(
                        ui::menu_row("workspace-all", false)
                            .child(ui::glyph(assets::ICON_GRID, px(14.), theme::text_soft()))
                            .child(div().flex_1().child("All workspaces…"))
                            .child(ui::menu_hint(total.to_string()))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.menu = None;
                                this.toggle_menu(Menu::AllWorkspaces, window, cx);
                            })),
                    )
                    .child(
                        ui::menu_row("workspace-new", false)
                            .child(ui::glyph(assets::ICON_PLUS, px(14.), theme::text_soft()))
                            .child(div().flex_1().child("New workspace…"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_new_workspace(window, cx))),
                    )
                    .child(
                        ui::menu_row("workspace-open-folder", false)
                            .child(ui::glyph(assets::ICON_FOLDER_OPEN, px(14.), theme::text_soft()))
                            .child(div().flex_1().child("Open folder…"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_folder(window, cx))),
                    )
                    .child(
                        ui::menu_row("workspace-clone-repo", false)
                            .child(ui::glyph(assets::ICON_GIT, px(14.), theme::text_soft()))
                            .child(div().flex_1().child("Clone repository…"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_clone_repo(window, cx))),
                    ),
            ))
            .with_priority(1),
        )
    }

    fn render_ticket_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (anchor, surface) = self.menu_surface(px(280.), cx);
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
                .child(ui::dot(match summary {
                    Some(s) if s.is_clean() => theme::green(),
                    Some(_) => theme::accent(),
                    None => theme::border_popover(),
                }))
                .child(div().flex_1().min_w_0().truncate().when(selected, |d| d.font_weight(FontWeight::SEMIBOLD)).child(ticket.name.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::FONT_SMALL)
                        .text_color(if selected { theme::white() } else { theme::text_soft() })
                        .child(match (running, summary) {
                            _ if self.unread.contains(&ticket.dir) => "Claude finished".to_string(),
                            (true, _) => "Claude is working".to_string(),
                            (false, Some(summary)) => summary.label(),
                            (false, None) => "…".to_string(),
                        }),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.activate(dir.clone(), window, cx)))
        });
        let finish = active.clone().filter(|ticket| !ticket.is_main).map(|ticket| {
            ui::menu_row("finish-ticket", false)
                .child(format!("Finish {}…", ticket.name))
                .on_click(cx.listener(|this, _, window, cx| this.open_finish(window, cx)))
        });
        anchor.child(
            deferred(ui::pop_in(
                "ticket-menu",
                surface
                    .child(ui::menu_title(format!("Tickets in {}", ws.name)))
                    .child(div().id("ticket-list").flex().flex_col().max_h(px(360.)).overflow_y_scroll().children(rows))
                    .child(ui::menu_separator())
                    .child(
                        ui::menu_row("new-ticket", false)
                            .child("New ticket…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_new_ticket(window, cx))),
                    )
                    .children(finish),
            ))
            .with_priority(1),
        )
    }
}
