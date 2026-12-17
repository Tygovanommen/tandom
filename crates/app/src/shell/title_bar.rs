//! The title bar: workspace switcher, ticket switcher and the centred "workspace · ticket · file",
//! plus the two menus that hang under the switchers.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Menu, Shell};
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

/// The small square with a workspace's initials.
fn badge(name: &str, accent: WorkspaceAccent, size: Pixels, radius: Pixels, font: Pixels) -> Div {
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

pub(super) fn workspace_badge(name: &str, accent: WorkspaceAccent) -> Div {
    badge(name, accent, px(32.), px(9.), theme::FONT_TINY)
}

impl Shell {
    pub(super) fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.active_workspace().map(|(ix, ws)| (ws.name.clone(), WorkspaceAccent::for_index(ix)));
        let ticket = self.active_ticket().map(|t| t.name.clone());
        let file = self.active_view().and_then(|view| view.editor.read(cx).active_file()).map(|file| file.name);
        let centre: String =
            [workspace.as_ref().map(|(name, _)| name.clone()), ticket.clone(), file].into_iter().flatten().collect::<Vec<_>>().join(" · ");

        let switcher = |id: &'static str| {
            ui::clickable(id).flex().flex_none().items_center().h(px(28.)).rounded(theme::RADIUS).cursor_pointer()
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
            // The whole bar moves the window (macOS, where the system title bar is hidden).
            .window_control_area(WindowControlArea::Drag)
            .child(
                // Centred on the whole bar, regardless of how wide the switchers on either side
                // are: painted first, so they (opaque) cover it where the two overlap.
                div().absolute().inset_0().flex().items_center().justify_center().child(
                    div()
                        .max_w(px(460.))
                        .min_w_0()
                        .truncate()
                        .text_center()
                        .text_size(theme::FONT_SMALL)
                        .text_color(theme::muted())
                        .child(centre),
                ),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme::GAP)
                    .pl(theme::TITLE_BAR_LEFT)
                    .pr(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(theme::GAP)
                            .when_some(workspace, |bar, (name, accent)| {
                                bar.child(
                                    div().relative().flex_none().child(
                                        switcher("workspace-switcher")
                                            .gap(px(8.))
                                            .pl(px(4.))
                                            .pr(px(8.))
                                            .bg(theme::switcher_bg())
                                            .hover(|s| s.bg(theme::raised()))
                                            .child(badge(&name, accent, px(20.), px(5.), px(10.)))
                                            .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                                            .child(chevron())
                                            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Workspaces, window, cx))),
                                    )
                                    .when(self.menu == Some(Menu::Workspaces), |anchor| anchor.child(self.render_workspace_menu(cx))),
                                )
                            })
                            .when_some(ticket, |bar, name| {
                                bar.child(
                                    div().relative().flex_none().child(
                                        switcher("ticket-switcher")
                                            .gap(px(6.))
                                            .px(px(8.))
                                            .hover(|s| s.bg(theme::switcher_bg()))
                                            .when(self.menu == Some(Menu::Tickets), |s| s.bg(theme::switcher_bg()))
                                            .child(ui::glyph(assets::ICON_BRANCH, px(14.), theme::muted()))
                                            .child(name)
                                            .child(chevron())
                                            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Tickets, window, cx))),
                                    )
                                    .when(self.menu == Some(Menu::Tickets), |anchor| anchor.child(self.render_ticket_menu(cx))),
                                )
                            })
                            .child(
                                toggle(
                                    "toggle-files-panel",
                                    if self.state.files_collapsed { assets::ICON_PANEL_LEFT_OPEN } else { assets::ICON_PANEL_LEFT_CLOSE },
                                )
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_files_panel(window, cx))),
                            ),
                    )
                    .child({
                        let right = div().flex().flex_none().items_center().gap(theme::GAP);
                        #[cfg(target_os = "macos")]
                        let browser_open = self.active_view().is_some_and(|view| view.editor.read(cx).browser_tab_open());
                        #[cfg(target_os = "macos")]
                        let right = right.child(
                            toggle("toggle-browser-panel", assets::ICON_GLOBE)
                                .when(browser_open, |b| b.bg(theme::switcher_bg()))
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_browser_panel(window, cx))),
                        );
                        right.child(
                            toggle(
                                "toggle-claude-panel",
                                if self.state.claude_collapsed { assets::ICON_PANEL_RIGHT_OPEN } else { assets::ICON_PANEL_RIGHT_CLOSE },
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_claude_panel(window, cx))),
                        )
                    }),
            )
    }

    /// A menu hanging under its switcher: painted above everything, closed by a click elsewhere.
    fn menu_surface(&self, width: Pixels, cx: &mut Context<Self>) -> (Div, Div) {
        let anchor = div().absolute().top(px(30.)).left_0();
        let surface = ui::popup().w(width).on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)));
        (anchor, surface)
    }

    fn render_workspace_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active_workspace().map(|(ix, _)| ix);
        let (anchor, surface) = self.menu_surface(px(260.), cx);
        let rows = self.workspaces.iter().enumerate().map(|(ix, ws)| {
            let selected = active == Some(ix);
            ui::menu_row(ui::eid("workspace-item", ix), selected)
                .child(badge(&ws.name, WorkspaceAccent::for_index(ix), px(20.), px(5.), px(10.)))
                .child(div().flex_1().min_w_0().truncate().when(selected, |d| d.font_weight(FontWeight::SEMIBOLD)).child(ws.name.clone()))
                .child(
                    div()
                        .text_size(theme::FONT_SMALL)
                        .text_color(if selected { theme::white() } else { theme::text_soft() })
                        .child(match ws.tickets.len().saturating_sub(1) {
                            0 => "no tickets".to_string(),
                            1 => "1 ticket".to_string(),
                            n => format!("{n} tickets"),
                        }),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.switch_workspace(ix, window, cx)))
        });
        anchor.child(deferred(surface.child(ui::menu_title("Workspaces")).children(rows)).with_priority(1))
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
            deferred(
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
            )
            .with_priority(1),
        )
    }
}
