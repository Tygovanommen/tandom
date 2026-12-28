//! The workspace switcher's menu: every workspace found in the projects folder and the folders
//! opened with "Open folder…", filtered by typing. Choosing one opens it and puts it on the rail
//! (the rail shows the workspaces opened this session). A folder stays listed after it is closed,
//! until the cross on its row takes it off. Below the list: Edit workspace…, New
//! workspace…, Open folder… and Clone repository….

use std::path::PathBuf;

use gpui_kit::component::input::{Escape, Input, MoveDown, MoveUp};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::title_bar::badge;
use super::Shell;
use crate::access::Explained as _;
use crate::theme::px;
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

/// The workspaces whose name matches `query`, best first: names that start with the query, then
/// names that contain it, then names that have its letters in order. Case is ignored; an empty
/// query matches all, in their own order. Returns indexes into `names`.
pub(super) fn filter_workspaces(names: &[&str], query: &str) -> Vec<usize> {
    let query: String = query.trim().to_lowercase();
    if query.is_empty() {
        return (0..names.len()).collect();
    }
    let rank = |name: &str| -> Option<u8> {
        let name = name.to_lowercase();
        if name.starts_with(&query) {
            Some(0)
        } else if name.contains(&query) {
            Some(1)
        } else {
            let mut letters = name.chars();
            query.chars().all(|q| letters.any(|c| c == q)).then_some(2)
        }
    };
    let mut hits: Vec<(u8, usize)> = names.iter().enumerate().filter_map(|(ix, name)| Some((rank(name)?, ix))).collect();
    hits.sort();
    hits.into_iter().map(|(_, ix)| ix).collect()
}

impl Shell {
    /// Indexes into `workspaces` of what the list shows now.
    pub(super) fn all_workspaces_hits(&self, cx: &App) -> Vec<usize> {
        let names: Vec<&str> = self.workspaces.iter().map(|ws| ws.name.as_str()).collect();
        filter_workspaces(&names, self.all_search.read(cx).value().as_ref())
    }

    pub(super) fn open_all_workspaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.all_search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        // Up and Down start from the workspace that is shown (typing starts at the best hit).
        self.all_selected = self.active_workspace().map(|(ix, _)| ix).unwrap_or(0);
        self.all_scroll.scroll_to_item(self.all_selected, ScrollStrategy::Center);
    }

    pub(super) fn all_workspaces_move(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.all_workspaces_hits(cx).len();
        if count == 0 {
            return;
        }
        self.all_selected = if down { (self.all_selected + 1).min(count - 1) } else { self.all_selected.saturating_sub(1) };
        self.all_scroll.scroll_to_item(self.all_selected, ScrollStrategy::Center);
        cx.notify();
    }

    pub(super) fn all_workspaces_choose(&mut self, hit: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws_ix) = self.all_workspaces_hits(cx).get(hit).copied() else {
            return;
        };
        self.menu = None;
        self.switch_workspace(ws_ix, window, cx);
    }

    pub(super) fn render_all_workspaces(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hits = self.all_workspaces_hits(cx);
        let on_rail = self.rail_workspaces();
        let active = self.active_workspace().map(|(ix, _)| ix);
        let selected = self.all_selected.min(hits.len().saturating_sub(1));
        let total = self.workspaces.len();
        let editable = self.active_workspace().is_some_and(|(_, ws)| Self::can_edit_workspace(ws));
        let rows: Vec<(usize, SharedString, WorkspaceAccent, SharedString, bool, Option<PathBuf>)> = hits
            .iter()
            .map(|&ws_ix| {
                let ws = &self.workspaces[ws_ix];
                let note = if self.workspace_unread(ws) {
                    "Claude finished".to_string()
                } else if active != Some(ws_ix) && on_rail.contains(&ws_ix) {
                    "open".to_string()
                } else if ws.folder && ws.tickets.len() == 1 {
                    "folder".to_string()
                } else {
                    match ws.tickets.len().saturating_sub(1) {
                        0 => String::new(),
                        1 => "1 worktree".to_string(),
                        n => format!("{n} worktrees"),
                    }
                };
                let forget = self.can_forget_folder(ws).then(|| ws.root.clone());
                (ws_ix, ws.name.clone().into(), self.workspace_accent(ws_ix), note.into(), active == Some(ws_ix), forget)
            })
            .collect();
        let count = rows.len();
        let view = cx.entity();
        let said = rows.get(selected).map(|(_, name, _, note, _, _)| format!("{name}, {note}")).unwrap_or_default();
        let list = uniform_list("all-workspaces-list", count, move |range, _window, _cx| {
            range
                .map(|ix| {
                    let (_, name, accent, note, is_active, forget) = rows[ix].clone();
                    let forget = forget.map(|root| {
                        let view = view.clone();
                        ui::clickable(ui::eid("all-ws-forget", ix))
                            .in_list()
                            .aria_label(format!("Remove {name} from the list"))
                            .explain("Remove from the list")
                            // Over the hint at the end of the row while the pointer is on it.
                            .absolute()
                            .right(px(6.))
                            .top(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(20.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .bg(if ix == selected { theme::selected_raised() } else { theme::border_input() })
                            .invisible()
                            .group_hover("all-ws-row", |s| s.visible())
                            .hover(|s| s.bg(theme::border_popover()))
                            .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::text_soft()))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                view.update(cx, |this, cx| this.forget_folder(&root, window, cx));
                            })
                    });
                    let view = view.clone();
                    let row = ui::menu_row(ui::eid("all-ws-item", ix), ix == selected)
                        .in_list()
                        .aria_label(name.clone())
                        .aria_description(note.clone())
                        .w_full()
                        .relative()
                        .group("all-ws-row")
                        .child(badge(&name, accent, px(20.), px(5.), px(10.)))
                        .child(div().flex_1().min_w_0().truncate().when(is_active, |d| d.font_weight(FontWeight::SEMIBOLD)).child(name))
                        .child(ui::menu_hint(note.clone()).when(forget.is_some(), |hint| hint.group_hover("all-ws-row", |s| s.invisible())))
                        .children(forget)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| this.all_workspaces_choose(ix, window, cx));
                        });
                    div().w_full().h(ui::menu_row_height()).pr(px(10.)).child(row)
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.all_scroll)
        // The rest: the search field, the rows under the list and the title bar.
        .h(ui::list_height(ui::menu_row_height() * count.clamp(1, 12) as f32, px(222.), window));

        let surface = ui::popup()
            .child(crate::access::announce("all-ws-said", said))
            .w(px(300.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
            // Up, Down and Escape belong to the list while the search box has focus.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.all_workspaces_move(false, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.all_workspaces_move(true, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_menu(cx);
                this.focus_editor(window, cx);
                cx.stop_propagation();
            }))
            .child(
                ui::well()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(32.))
                    .mb(px(6.))
                    .px(px(8.))
                    .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.all_search).px_0().text_size(theme::font_size()).id("all-ws-search").aria_label("Search workspaces").appearance(false).bordered(false).focus_bordered(false),
                        ),
                    )
                    .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(
                        if count == total { format!("{total}") } else { format!("{count} of {total}") },
                    )),
            )
            .map(|surface| {
                if count == 0 {
                    surface.child(
                        div().h(px(28.)).px(px(8.)).flex().items_center().text_color(theme::muted()).child(if total == 0 {
                            format!("No workspaces in {}", self.projects_dir.display())
                        } else {
                            "No workspace with that name".to_string()
                        }),
                    )
                } else {
                    surface.child(div().relative().child(list).child(ui::scrollbar(&self.all_scroll, true)))
                }
            })
            .child(ui::menu_separator())
            // A plain folder has no repos to manage, only the setup command of its worktrees,
            // and only when it is a checkout (else it has no worktrees).
            .when(editable, |menu| {
                menu.child(
                    ui::menu_row("workspace-edit", false)
                        .child(ui::glyph(assets::ICON_PENCIL, px(13.), theme::text_soft()))
                        .aria_label("Edit this workspace…")
                        .child(div().flex_1().child(format!("Edit {}…", self.active_workspace().map(|(_, ws)| ws.name.as_str()).unwrap_or("workspace"))))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some((ws_ix, _)) = this.active_workspace() {
                                this.open_edit_workspace(ws_ix, window, cx);
                            }
                        })),
                )
                .child(
                    ui::menu_row("workspace-isolate", false)
                        .child(ui::glyph(assets::ICON_TERMINAL, px(13.), theme::text_soft()))
                        .aria_label("Ports and databases…")
                        .child(div().flex_1().child("Ports and databases…"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some((ws_ix, _)) = this.active_workspace() {
                                this.open_isolate(ws_ix, None, window, cx);
                            }
                        })),
                )
            })
            .child(
                ui::menu_row("all-ws-new", false)
                    .aria_label("New workspace…")
                    .child(ui::glyph("icons/plus.svg", px(13.), theme::text_soft()))
                    .child(div().flex_1().child("New workspace…"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_new_workspace(window, cx))),
            )
            .child(
                ui::menu_row("all-ws-open-folder", false)
                    .aria_label("Open folder…")
                    .child(ui::glyph(assets::ICON_FOLDER_OPEN, px(13.), theme::text_soft()))
                    .child(div().flex_1().child("Open folder…"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_folder(window, cx))),
            )
            .child(
                ui::menu_row("all-ws-clone-repo", false)
                    .aria_label("Clone repository…")
                    .child(ui::glyph(assets::ICON_GIT, px(13.), theme::text_soft()))
                    .child(div().flex_1().child("Clone repository…"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_clone_repo(window, cx))),
            );
        // Hangs below the workspace switcher.
        deferred(
            div()
                .absolute()
                .left(theme::title_bar_left())
                // level with the menus of the other switchers (`menu_surface`)
                .top(theme::title_bar_height() - px(4.))
                .child(ui::pop_menu("all-workspaces-menu", surface)),
        )
        .with_priority(1)
    }
}

#[cfg(test)]
mod tests {
    use super::filter_workspaces;

    #[test]
    fn filter_ranks_prefix_then_substring_then_letters_in_order() {
        let names = ["acme", "chat", "shop-backend", "BackOffice", "kassa", "habits"];
        let found = |query: &str| filter_workspaces(&names, query).into_iter().map(|ix| names[ix]).collect::<Vec<_>>();
        assert_eq!(found(""), names);
        assert_eq!(found("  "), names);
        assert_eq!(found("back"), ["BackOffice", "shop-backend"]);
        assert_eq!(found("CHAT"), ["chat"]);
        assert_eq!(found("ha"), ["habits", "chat", "shop-backend"]);
        assert_eq!(found("ks"), ["kassa"]);
        assert!(found("zzz").is_empty());
    }
}
