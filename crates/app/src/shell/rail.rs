//! The workspace rail: one coloured badge per workspace that was opened (the newest on top, the
//! active one ringed, a dot when Claude finished there; clicking the active one reopens a
//! collapsed Files panel), the "New workspace" (+), "Open folder" and "All
//! workspaces" buttons and the settings gear. Hovering a badge shows a card with the workspace's name, tickets and repos;
//! right-clicking it offers to close the workspace.

use std::path::{Path, PathBuf};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::Workspace;

use super::title_bar::badge;
use super::{Menu, Shell};
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

/// Room above the first badge and below the last one (the bottom fade covers it).
const RAIL_PAD_TOP: Pixels = px(6.);
const RAIL_PAD_BOTTOM: Pixels = px(28.);
/// How many tickets a hover card lists before it says "+N more".
const CARD_TICKETS: usize = 8;

/// The rail order for a state file from before the rail was saved: the workspaces of the open
/// ticket tabs, the most recently used first. `root_of` gives the workspace folder of a ticket
/// folder (`None` when the ticket is gone).
pub(super) fn rail_from_tabs(open_tabs: &[PathBuf], root_of: impl Fn(&Path) -> Option<PathBuf>) -> Vec<PathBuf> {
    let mut rail: Vec<PathBuf> = Vec::new();
    for root in open_tabs.iter().rev().filter_map(|dir| root_of(dir)) {
        if !rail.contains(&root) {
            rail.push(root);
        }
    }
    rail
}

impl Shell {
    /// Indexes into `workspaces` of the workspaces on the rail, top to bottom. Folders that are
    /// not a workspace of the current projects folder are skipped (and kept in the state).
    pub(super) fn rail_workspaces(&self) -> Vec<usize> {
        self.state.rail.iter().filter_map(|root| self.workspaces.iter().position(|ws| ws.root == *root)).collect()
    }

    /// Puts a workspace on top of the rail when it is not on it yet.
    pub(super) fn add_to_rail(&mut self, root: &Path) {
        if !self.state.rail.iter().any(|r| r == root) {
            self.state.rail.insert(0, root.to_path_buf());
        }
    }

    pub(super) fn workspace_unread(&self, ws: &Workspace) -> bool {
        ws.tickets.iter().any(|ticket| self.unread.contains(&ticket.dir))
    }

    fn set_rail_hover(&mut self, rail: usize, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        if hovered {
            if self.rail_hover != Some(rail) {
                self.rail_hover = Some(rail);
                // The card shows each ticket's git state: read it now.
                if let Some(ws) = self.rail_workspaces().get(rail).and_then(|ix| self.workspaces.get(*ix)) {
                    let mut dirs: Vec<PathBuf> = ws.tickets.iter().flat_map(Self::repo_roots).map(|r| r.dir).collect();
                    dirs.sort();
                    dirs.dedup();
                    self.read_statuses(dirs, false, window, cx);
                }
                cx.notify();
            }
        } else if self.rail_hover == Some(rail) {
            self.rail_hover = None;
            cx.notify();
        }
    }

    pub(super) fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active_workspace().map(|(ix, _)| ix);
        let view = cx.entity();
        let badges = self.rail_workspaces().into_iter().enumerate().map(|(rail, ws_ix)| {
            let ws = &self.workspaces[ws_ix];
            let accent = WorkspaceAccent::for_index(ws_ix);
            let is_active = active == Some(ws_ix);
            let hover_view = view.clone();
            ui::fade(ui::eid("rail-workspace", rail), accent.badge_bg(), theme::brighten(accent.badge_bg(), 1.18))
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(theme::RAIL_BADGE)
                .rounded(px(8.))
                .cursor_pointer()
                .text_color(accent.badge_fg())
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .active(|s| s.opacity(0.85))
                .child(ui::initials(&ws.name))
                // The ring of the active workspace: a 2 px gap in the ground colour, then the accent.
                .when(is_active, |b| {
                    b.child(div().absolute().inset(px(-3.5)).rounded(px(11.)).border(px(1.5)).border_color(accent.color()))
                })
                .when(self.workspace_unread(ws), |b| {
                    b.child(
                        div()
                            .id(ui::eid("rail-dot", rail))
                            .test_support()
                            .absolute()
                            .top(px(-2.))
                            .right(px(-2.))
                            .size(px(12.))
                            .rounded_full()
                            .bg(theme::accent())
                            .border(px(2.))
                            .border_color(theme::ground()),
                    )
                })
                .on_hover_change(move |hovered, window, cx| {
                    hover_view.update(cx, |this, cx| this.set_rail_hover(rail, hovered, window, cx));
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.rail_hover = None;
                        this.menu = Some(Menu::RailContext { rail, at: event.position });
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.rail_hover = None;
                    this.switch_workspace(ws_ix, window, cx);
                    // The active workspace's badge brings a collapsed Files panel back.
                    if is_active && this.state.files_collapsed {
                        this.toggle_files_panel(window, cx);
                    }
                }))
        });

        // The fades say "there is more": at the bottom while badges are hidden below, at the top
        // once the list is scrolled.
        let offset = self.rail_scroll.offset().y;
        let max = self.rail_scroll.max_offset().y;
        let fade = |top: bool, height: Pixels| {
            let (from, to) = if top { (1., 0.) } else { (0., 1.) };
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(height)
                .map(|f| if top { f.top_0() } else { f.bottom_0() })
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(theme::ground().opacity(from), 0.),
                    linear_color_stop(theme::ground().opacity(to), 1.),
                ))
        };
        let tool = |id: &'static str, icon: &'static str| {
            ui::fade_row(id, theme::raised())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(theme::RAIL_BADGE)
                .rounded(px(8.))
                .cursor_pointer()
                .active(|s| s.opacity(0.8))
                .child(ui::glyph(icon, px(15.), theme::text_soft()))
        };
        let all_open = self.menu == Some(Menu::AllWorkspaces);

        div()
            .id("rail")
            .w(theme::RAIL_WIDTH)
            .h_full()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .pb(px(6.))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("rail-workspaces")
                            .size_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(theme::RAIL_GAP)
                            .pt(RAIL_PAD_TOP)
                            .pb(RAIL_PAD_BOTTOM)
                            .overflow_y_scroll()
                            .track_scroll(&self.rail_scroll)
                            // The fades depend on the scroll position.
                            .on_scroll(cx.listener(|this, _, _, cx| {
                                this.rail_hover = None;
                                cx.notify();
                            }))
                            .children(badges),
                    )
                    .when(offset < px(-1.), |list| list.child(fade(true, px(24.))))
                    .when(max > px(0.) && offset > -max + px(1.), |list| list.child(fade(false, px(36.)))),
            )
            .child(
                tool("rail-new-workspace", "icons/plus.svg")
                    .mt(px(4.))
                    .on_click(cx.listener(|this, _, window, cx| this.open_new_workspace(window, cx))),
            )
            .child(
                tool("rail-open-folder", assets::ICON_FOLDER_OPEN)
                    .mt(px(2.))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Open folder…").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.open_folder(window, cx))),
            )
            .child(
                tool("rail-clone-repo", assets::ICON_FETCH)
                    .mt(px(2.))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Clone repository…").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.open_clone_repo(window, cx))),
            )
            .child(
                div().relative().flex_none().mt(px(2.)).child(
                    tool("all-workspaces", assets::ICON_GRID)
                        .when(all_open, |b| b.bg(theme::raised()))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::AllWorkspaces, window, cx))),
                ),
            )
            // PhpStorm keeps the Terminal tool window button at the bottom left.
            .child(
                tool("toggle-terminal-panel", assets::ICON_TERMINAL)
                    .mt(px(2.))
                    .when(self.state.terminal_open, |b| b.bg(theme::raised()))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_terminal_panel(window, cx))),
            )
            .child(
                tool("settings", assets::ICON_GEAR)
                    .mt(px(2.))
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
    }

    /// The card next to the badge under the mouse, or nothing.
    pub(super) fn render_rail_card(&self, _cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let rail = self.rail_hover?;
        if self.menu.is_some() {
            return None;
        }
        let ws = self.workspaces.get(*self.rail_workspaces().get(rail)?)?;
        let step = theme::RAIL_BADGE + theme::RAIL_GAP;
        let top = (theme::TITLE_BAR_HEIGHT + RAIL_PAD_TOP + step * rail as f32 + self.rail_scroll.offset().y).max(theme::TITLE_BAR_HEIGHT);

        let shown = ws.tickets.iter().take(CARD_TICKETS);
        let rows = shown.map(|ticket| {
            let (label, colour) = match self.summary(ticket) {
                Some(summary) if summary.is_clean() && summary.ahead == 0 => (summary.label(), theme::text_soft()),
                Some(summary) => (summary.label(), theme::amber_text()),
                None => ("…".to_string(), theme::text_soft()),
            };
            div()
                .flex()
                .justify_between()
                .gap(px(12.))
                .text_size(theme::FONT_SMALL)
                .child(div().min_w_0().truncate().child(ticket.name.clone()))
                .child(div().flex_none().text_color(colour).child(label))
        });
        let more = ws.tickets.len().saturating_sub(CARD_TICKETS);
        let repos: Vec<&str> = ws.tickets.first().map(|main| main.repos.iter().map(|r| r.name.as_str()).collect()).unwrap_or_default();

        let card = ui::popup_surface()
            .id("rail-card")
            .test_support()
            .w(px(230.))
            .px(px(12.))
            .py(px(10.))
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD).child(ws.name.clone()))
                    .when(self.workspace_unread(ws), |head| {
                        head.child(div().flex_none().text_size(theme::FONT_SMALL).text_color(theme::accent()).child("Claude finished"))
                    }),
            )
            .children(rows)
            .when(more > 0, |card| {
                card.child(div().text_size(theme::FONT_SMALL).text_color(theme::muted()).child(format!("+{more} more")))
            })
            // A plain folder's one repo is the folder itself.
            .when(!ws.folder, |card| card.child(div().text_size(theme::FONT_SMALL).text_color(theme::text_soft()).child(repos.join(", "))));
        Some(
            deferred(
                div()
                    .absolute()
                    .left(theme::GAP + theme::RAIL_WIDTH + px(4.))
                    .top(top)
                    .child(ui::pop_in(ui::eid("rail-card-pop", rail), div().child(card))),
            )
            .with_priority(1),
        )
    }

    /// The right-click menu of a badge.
    pub(super) fn render_rail_menu(&self, rail: usize, at: Point<Pixels>, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ws_ix = *self.rail_workspaces().get(rail)?;
        let ws = self.workspaces.get(ws_ix)?;
        let menu = ui::popup()
            .w(px(220.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
            .child(ui::menu_title(ws.name.clone()))
            .child(
                ui::menu_row("rail-close", false)
                    .child(div().flex_1().child("Close"))
                    .child(ui::menu_hint(if self.state.folders.contains(&ws.root) { "forgets the folder" } else { "removes it from the rail" }))
                    .on_click(cx.listener(move |this, _, window, cx| this.request_close_workspace(ws_ix, window, cx))),
            );
        Some(deferred(anchored().position(at).snap_to_window_with_margin(px(8.)).child(ui::pop_in("rail-menu", menu))).with_priority(1))
    }
}

/// The square with a workspace's initials at rail size, for cards.
pub(crate) fn small_badge(name: &str, accent: WorkspaceAccent) -> Div {
    badge(name, accent, px(24.), px(7.), px(9.))
}

#[cfg(test)]
mod tests {
    use super::rail_from_tabs;
    use std::path::{Path, PathBuf};

    #[test]
    fn rail_of_an_old_state_is_the_workspaces_of_the_open_tabs_newest_first() {
        let root_of = |dir: &Path| match dir.to_str() {
            Some("/p/gone/main") => None,
            _ => dir.parent().map(Path::to_path_buf),
        };
        let tabs: Vec<PathBuf> =
            ["/p/acme/main", "/p/chat/main", "/p/gone/main", "/p/acme/LOGIN-42"].iter().map(PathBuf::from).collect();
        assert_eq!(rail_from_tabs(&tabs, root_of), [PathBuf::from("/p/acme"), PathBuf::from("/p/chat")]);
        assert!(rail_from_tabs(&[], root_of).is_empty());
    }
}
