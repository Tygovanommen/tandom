//! The workspace rail: one coloured badge per workspace opened this session (the newest on top, the
//! active one ringed, a dot when Claude finished there; clicking the active one reopens a
//! collapsed Files panel), the "New workspace" (+), Terminal and Git buttons and the settings gear.
//! Every workspace, Open folder and Clone repository are in the workspace switcher's menu. Hovering a badge shows a card with the workspace's name, tickets and repos;
//! right-clicking it offers its colours, Edit workspace and Close.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::Workspace;

use crate::access::Explained as _;
use super::title_bar::badge;
use super::{BottomTool, Menu, Shell};
use crate::colour_picker::{ColourPicked, ColourPicker};
use crate::theme::px;
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

/// Room above the first badge and below the last one (the bottom fade covers it).
fn rail_pad_top() -> Pixels { px(8.) }
fn rail_pad_bottom() -> Pixels { px(28.) }
/// How many tickets a hover card lists before it says "+N more".
const CARD_TICKETS: usize = 8;
/// How long the badge of a closed workspace takes to shrink away.
pub(super) const CLOSE_BADGE: Duration = Duration::from_millis(200);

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
        let has_ticket = self.active_view().is_some();
        let view = cx.entity();
        let badges = self.rail_workspaces().into_iter().enumerate().map(|(rail, ws_ix)| {
            let ws = &self.workspaces[ws_ix];
            let accent = self.workspace_accent(ws_ix);
            let is_active = active == Some(ws_ix);
            let hover_view = view.clone();
            ui::fade(ui::eid("rail-workspace", rail), accent.badge_bg(), theme::brighten(accent.badge_bg(), 1.18))
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(theme::rail_badge())
                .rounded(px(7.))
                .cursor_pointer()
                .text_color(accent.badge_fg())
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .active(|s| s.opacity(0.85))
                .aria_label(if self.workspace_unread(ws) { format!("Workspace {}, Claude finished", ws.name) } else { format!("Workspace {}", ws.name) })
                .aria_selected(is_active)
                .child(ui::initials(&ws.name))
                // The ring of the active workspace: a 2 px gap in the ground colour, then the accent.
                .when(is_active, |b| {
                    b.child(div().absolute().inset(px(-3.5)).rounded(px(10.)).border(px(1.5)).border_color(accent.color()))
                })
                .when(self.workspace_unread(ws), |b| {
                    b.child(
                        div()
                            .id(ui::eid("rail-dot", rail))
                            .test_support()
                            .absolute()
                            .top(px(-4.))
                            .right(px(-4.))
                            .p(px(1.))
                            .rounded_full()
                            .bg(theme::ground())
                            .child(ui::status(ui::Status::Done, px(11.))),
                    )
                })
                .on_hover_change(move |hovered, window, cx| {
                    hover_view.update(cx, |this, cx| this.set_rail_hover(rail, hovered, window, cx));
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.rail_hover = None;
                        this.rail_picker = None;
                        this.menu = Some(Menu::RailContext { rail, at: event.position });
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.rail_hover = None;
                    this.switch_workspace(ws_ix, window, cx);
                    // The active workspace's badge brings a collapsed Files panel back (agentic
                    // mode shows no Files panel to bring back).
                    if is_active && this.state.files_collapsed && !this.state.agentic_mode {
                        this.toggle_files_panel(window, cx);
                    }
                }))
                .into_any_element()
        });
        let mut badges: Vec<AnyElement> = badges.collect();
        // Closed workspaces shrink away in their old places; the badges below slide up as the
        // closing one and the gap under it fold to nothing.
        let mut closing: Vec<&super::ClosingBadge> = self.rail_closing.iter().collect();
        closing.sort_by_key(|closing| closing.rail);
        for closing in closing {
            let accent = closing.accent;
            let ghost = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .size(theme::rail_badge())
                .rounded(px(7.))
                .bg(accent.badge_bg())
                .text_color(accent.badge_fg())
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(ui::initials(&closing.name))
                .with_animation(
                    ui::eid("rail-closing", closing.id),
                    Animation::new(CLOSE_BADGE).with_easing(ease_in_out),
                    |ghost, t| {
                        let left = 1. - t;
                        ghost.size(theme::rail_badge() * left).rounded(px(7.) * left).mb(-theme::rail_gap() * t).opacity(left)
                    },
                );
            badges.insert(closing.rail.min(badges.len()), ghost.into_any_element());
        }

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
                .size(theme::tool_size())
                .rounded(theme::radius())
                .cursor_pointer()
                .active(|s| s.opacity(0.8))
                .child(ui::glyph(icon, theme::tool_icon(), theme::muted()))
        };

        div()
            .id("rail")
            .w(theme::rail_width())
            .h_full()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .pb(px(4.))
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
                            .gap(theme::rail_gap())
                            .pt(rail_pad_top())
                            .pb(rail_pad_bottom())
                            .overflow_y_scroll()
                            .track_scroll(&self.rail_scroll)
                            // The fades depend on the scroll position.
                            .on_scroll(cx.listener(|this, _, _, cx| {
                                this.rail_hover = None;
                                cx.notify();
                            }))
                            .children(badges)
                            // The switcher's menu: every workspace, New workspace, Open folder
                            // and Clone repository.
                            .child(
                                tool("rail-add", assets::ICON_PLUS)
                                    .explain("Open a workspace")
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::AllWorkspaces, window, cx))),
                            ),
                    )
                    .when(offset < px(-1.), |list| list.child(fade(true, px(24.))))
                    .when(max > px(0.) && offset > -max + px(1.), |list| list.child(fade(false, px(36.)))),
            )
            // PhpStorm keeps the Terminal tool window button at the bottom left. Both tool
            // windows belong to a ticket: with nothing open (the welcome screen) they are not
            // there, and a folder that is not a git repo has no Git button.
            .when(has_ticket, |rail| rail.child(
                tool("toggle-terminal-panel", assets::ICON_TERMINAL)
                    .mt(px(4.))
                    .when(!self.state.agentic_mode && self.state.terminal_open && self.bottom == BottomTool::Terminal, |b| b.bg(theme::raised()))
                    .explain("Terminal")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_terminal_panel(window, cx))),
            ))
            // PhpStorm's Git tool window, in the same place at the bottom: one of the two shows.
            .when(has_ticket && self.has_git_repo(), |rail| rail.child(
                tool("toggle-git-panel", assets::ICON_GIT_BRANCH)
                    .mt(px(10.))
                    .when(!self.state.agentic_mode && self.state.terminal_open && self.bottom == BottomTool::Git, |b| b.bg(theme::raised()))
                    .explain("Git")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_git_panel(window, cx))),
            ))
            .child(
                tool("settings", assets::ICON_GEAR)
                    .aria_label("Settings")
                    .mt(px(if has_ticket { 10. } else { 4. })).mb(px(6.))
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
        let step = theme::rail_badge() + theme::rail_gap();
        let top = (theme::title_bar_height() + rail_pad_top() + step * rail as f32 + self.rail_scroll.offset().y).max(theme::title_bar_height());

        let shown = ws.tickets.iter().take(CARD_TICKETS);
        let rows = shown.map(|ticket| {
            let label = self.summary(ticket).map_or("…".to_string(), |summary| summary.label());
            div()
                .flex()
                .justify_between()
                .gap(px(12.))
                .text_size(theme::font_small())
                .child(div().min_w_0().truncate().child(ticket.name.clone()))
                .child(div().flex_none().text_color(theme::text_soft()).child(label))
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
                        head.child(div().flex_none().text_size(theme::font_small()).text_color(theme::accent()).child("Claude finished"))
                    }),
            )
            .children(rows)
            .when(more > 0, |card| {
                card.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(format!("+{more} more")))
            })
            // A plain folder's one repo is the folder itself.
            .when(!ws.folder, |card| card.child(div().text_size(theme::font_small()).text_color(theme::text_soft()).child(repos.join(", "))));
        Some(
            deferred(
                div()
                    .absolute()
                    .left(theme::gap() + theme::rail_width() + px(4.))
                    .top(top)
                    .child(ui::pop_in(ui::eid("rail-card-pop", rail), div().child(card))),
            )
            .with_priority(1),
        )
    }

    /// Folds the colour picker in the right-click menu of a badge out, or in again.
    fn toggle_rail_picker(&mut self, ws_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.rail_picker.take().is_some() {
            return;
        }
        let Some(root) = self.workspaces.get(ws_ix).map(|ws| ws.root.clone()) else {
            return;
        };
        let colour = self.workspace_accent(ws_ix).picked();
        let picker = cx.new(|cx| ColourPicker::new(colour, window, cx));
        let picked = cx.subscribe(&picker, move |this, _, ColourPicked(colour), cx| {
            // the list may have changed since
            if let Some(ws_ix) = this.workspaces.iter().position(|ws| ws.root == root) {
                this.set_workspace_colour(ws_ix, &theme::hex(*colour), cx);
            }
        });
        self.rail_picker = Some((picker, picked));
    }

    /// The right-click menu of a badge.
    pub(super) fn render_rail_menu(&self, rail: usize, at: Point<Pixels>, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ws_ix = *self.rail_workspaces().get(rail)?;
        let ws = self.workspaces.get(ws_ix)?;
        let view = cx.entity();
        let pick = move |name: &'static str, _: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                this.close_menu(cx);
                this.set_workspace_colour(ws_ix, name, cx);
            })
        };
        let view = cx.entity();
        let custom = move |window: &mut Window, cx: &mut App| view.update(cx, |this, cx| this.toggle_rail_picker(ws_ix, window, cx));
        let colours = ui::colour_dots("rail-colour", self.workspace_accent(ws_ix), pick, custom);
        let menu = ui::popup()
            .w(px(220.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
            .child(ui::menu_title(ws.name.clone()))
            .child(colours.px(px(6.)).pb(px(2.)))
            .children(self.rail_picker.as_ref().map(|(picker, _)| div().px(px(10.)).py(px(8.)).child(picker.clone())))
            .child(ui::menu_separator())
            .when(Self::can_edit_workspace(ws), |menu| {
                menu.child(
                    ui::menu_row("rail-edit", false)
                        .aria_label("Edit workspace…")
                        .child(div().flex_1().child("Edit workspace…"))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_edit_workspace(ws_ix, window, cx))),
                )
            })
            .child(
                ui::menu_row("rail-close", false)
                    .aria_label("Close workspace")
                    .child(div().flex_1().child("Close"))
                    .child(ui::menu_hint("removes it from the rail"))
                    .on_click(cx.listener(move |this, _, window, cx| this.request_close_workspace(ws_ix, window, cx))),
            );
        Some(deferred(anchored().position(at).snap_to_window_with_margin(px(8.)).child(ui::pop_menu("rail-menu", menu))).with_priority(1))
    }
}

/// The square with a workspace's initials at rail size, for cards.
pub(crate) fn small_badge(name: &str, accent: WorkspaceAccent) -> Div {
    badge(name, accent, px(24.), px(7.), px(9.))
}
