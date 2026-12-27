//! Agentic mode's side panels: the sessions of every worktree of the workspace on the left, and
//! what changed in the active one on the right (the Commit view of the files panel).

use std::path::{Path, PathBuf};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::agent::Provider;

use crate::access::Explained as _;
use super::Shell;
use crate::claude_panel::{self, logic, SessionRow};
use crate::theme::px;
use crate::{assets, theme, ui};

/// How many earlier sessions the list ends with; the clock above the conversation has them all.
const EARLIER: usize = 3;

pub(super) fn sessions_width() -> Pixels { px(270.) }
pub(super) fn changes_width() -> Pixels { px(320.) }

/// The bar at the top of a side panel.
fn header() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(theme::tab_bar_height())
        .pl(px(12.))
        .pr(px(6.))
        .border_b_1()
        .border_color(theme::border())
}

fn island() -> Div {
    div().h_full().flex_none().flex().flex_col().bg(theme::panel()).rounded(theme::radius_panel()).overflow_hidden()
}

impl Shell {
    /// Every worktree of the active workspace with its sessions. A click on a session shows it.
    pub(super) fn render_sessions(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active.clone();
        let tickets = active
            .as_deref()
            .and_then(|dir| self.find_ticket(dir))
            .map(|(ws, _)| self.workspaces[ws].tickets.clone())
            .unwrap_or_default();
        // The clock in the header: all of them, to search and open.
        let history = self
            .active_view()
            .map(|view| view.claude.clone())
            .map(|claude| claude.update(cx, |panel, cx| panel.render_history_button(Anchor::TopLeft, window, cx).into_any_element()));
        let earlier = match self.active_view().map(|view| view.claude.clone()) {
            Some(claude) => claude.update(cx, |panel, cx| panel.earlier_sessions(EARLIER, cx)),
            None => Vec::new(),
        };

        let mut rows: Vec<AnyElement> = Vec::new();
        for (ix, ticket) in tickets.iter().enumerate() {
            let is_active = active.as_deref() == Some(ticket.dir.as_path());
            let folded = self.sessions_folded.contains(&ticket.dir);
            // a worktree nothing was asked in is only in the title bar's menu
            let used = match self.views.get(&ticket.dir) {
                Some(view) => view.claude.read(cx).started_any(),
                None => !self.state.sessions_for(&ticket.dir).is_empty(),
            };
            if !is_active && !used {
                continue;
            }
            // uncommitted files say more than commits to push
            let git = self.summary(ticket).and_then(|summary| match (summary.changed, summary.ahead) {
                (0, 0) => None,
                (0, ahead) => Some(format!("↑{ahead}")),
                (changed, _) => Some(format!("{changed} changed")),
            });
            let (fold_dir, show_dir) = (ticket.dir.clone(), ticket.dir.clone());
            rows.push(
                ui::fade_row(ui::eid("sessions-worktree", ix), theme::hover())
                    .aria_label(ticket.name.clone())
                    .aria_expanded(!folded)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(28.))
                    .mt(px(8.))
                    .pl(px(4.))
                    .pr(px(10.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .child(
                        ui::clickable(ui::eid("sessions-fold", ix))
                            .aria_label(if folded { "Show its sessions" } else { "Hide its sessions" })
                            .flex_none()
                            .p(px(2.))
                            .child(ui::glyph(if folded { assets::ICON_CHEVRON_RIGHT } else { assets::ICON_CHEVRON_DOWN }, px(10.), theme::muted()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if !this.sessions_folded.remove(&fold_dir) {
                                    this.sessions_folded.insert(fold_dir.clone());
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(ticket.name.clone()))
                    .children(git.map(|git| div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(git)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.active.as_deref() != Some(show_dir.as_path()) {
                            this.activate(show_dir.clone(), window, cx);
                        }
                    }))
                    .into_any_element(),
            );
            if folded {
                continue;
            }
            match self.views.get(&ticket.dir) {
                Some(view) => {
                    let sessions = view.claude.read(cx).session_rows();
                    let mixed = sessions.iter().any(|session| session.provider != sessions[0].provider);
                    for session in sessions {
                        rows.push(self.render_session(&ticket.dir, session, is_active, mixed, cx));
                    }
                }
                // not opened since the start: what the last run left there
                None => {
                    for (at, info) in self.state.sessions_for(&ticket.dir).iter().enumerate() {
                        let title = if info.title.trim().is_empty() { "New session".to_string() } else { info.title.clone() };
                        let full = claude_panel::full_title(info);
                        let dir = ticket.dir.clone();
                        rows.push(
                            session_row(ui::eid(&format!("sessions-saved-{ix}"), at), false)
                                .aria_label(full.clone())
                                .child(div().pt(px(2.)).child(ui::status(ui::Status::Idle, px(13.))))
                                .child(div().id(ui::eid(&format!("sessions-saved-title-{ix}"), at)).flex_1().min_w_0().truncate().child(title).explain_full(full))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.activate(dir.clone(), window, cx);
                                    if let Some(view) = this.views.get(&dir) {
                                        view.claude.update(cx, |panel, cx| panel.show_session_at(at, window, cx));
                                    }
                                }))
                                .into_any_element(),
                        );
                    }
                }
            }
        }

        let now = claude_panel::now_unix();
        let past = earlier.into_iter().enumerate().map(|(ix, past)| {
            let title = past.title.clone();
            let when = logic::ago(now, past.modified_unix);
            ui::fade_row(ui::eid("sessions-earlier", ix), theme::hover())
                .aria_label(past.full_title.clone())
                .aria_description(when.clone())
                .flex()
                .items_center()
                .gap(px(9.))
                .h(px(28.))
                .px(px(10.))
                .rounded(theme::radius())
                .cursor_pointer()
                .text_color(theme::text_soft())
                .child(ui::glyph(assets::ICON_HISTORY, px(12.), theme::muted()))
                .child(div().id(("sessions-earlier-title", ix)).flex_1().min_w_0().truncate().child(title).explain_full(past.full_title.clone()))
                .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(when))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(view) = this.active_view() {
                        view.claude.update(cx, |panel, cx| panel.open_past(past.clone(), window, cx));
                    }
                }))
        });
        let past: Vec<_> = past.collect();

        island()
            .w(sessions_width())
            .child(
                header()
                    .gap(px(4.))
                    .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Sessions"))
                    .children(history)
                    .child(
                        ui::fade_row("sessions-new", theme::raised())
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(theme::tool_size())
                            .rounded(theme::radius())
                            .cursor_pointer()
                            .child(ui::glyph(assets::ICON_PLUS, theme::tool_icon(), theme::text()))
                            .explain("New session in this worktree")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(view) = this.active_view() {
                                    view.claude.update(cx, |panel, cx| panel.new_tab(window, cx));
                                }
                            })),
                    ),
            )
            .child(div().id("sessions-list").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().px(px(6.)).pb(px(6.)).children(rows))
            .when(!past.is_empty(), |panel| {
                panel.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .p(px(6.))
                        .child(ui::menu_title("Earlier").px(px(10.)))
                        .children(past),
                )
            })
    }

    /// A session of an open worktree: its state, title, and what it does or when it was used.
    fn render_session(&self, dir: &Path, session: SessionRow, in_active: bool, mixed: bool, cx: &mut Context<Self>) -> AnyElement {
        let key = session.key;
        let selected = in_active && session.active;
        // keys count per worktree
        let id = |part: &str| ui::eid(&format!("{part}-{}", dir.display()), key as usize);
        let (show_dir, close_dir): (PathBuf, PathBuf) = (dir.to_path_buf(), dir.to_path_buf());
        let close = div()
            .id(id("sessions-close"))
            .absolute()
            .top(px(7.))
            .right(px(7.))
            .p(px(3.))
            .rounded(px(4.))
            .bg(theme::raised())
            .invisible()
            .group_hover("session", |s| s.visible())
            .hover(|s| s.bg(theme::border_popover()))
            .child(ui::glyph(assets::ICON_CLOSE, px(12.), theme::text_soft()))
            .explain("Close session")
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if let Some(view) = this.views.get(&close_dir) {
                    view.claude.update(cx, |panel, cx| panel.request_close(key, window, cx));
                }
            }));
        session_row(id("sessions-row"), selected)
            .aria_label(session.full_title.clone())
            .aria_description(session.line.clone())
            .aria_selected(selected)
            .group("session")
            .relative()
            .child(div().pt(px(2.)).child(ui::status(session.status, px(13.))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .when(mixed, |line| {
                                line.child(ui::glyph(
                                    claude_panel::provider_mark_path(session.provider),
                                    px(11.),
                                    if session.provider == Provider::Claude { theme::hsla(claude_panel::CLAUDE_MARK) } else { theme::text() },
                                ))
                            })
                            .child(
                                div()
                                    .id(id("sessions-title"))
                                    .min_w_0()
                                    .truncate()
                                    .when(selected || session.status == ui::Status::NeedsYou, |title| title.font_weight(FontWeight::MEDIUM))
                                    .child(session.title)
                                    .explain_full(session.full_title),
                            ),
                    )
                    .child(div().truncate().text_size(theme::font_small()).text_color(if session.status == ui::Status::NeedsYou { theme::amber_text() } else { theme::muted() }).child(session.line)),
            )
            .children(session.clock.map(|clock| div().flex_none().font_family(cx.theme().mono_font_family.clone()).text_size(theme::font_tiny()).text_color(theme::muted()).child(clock)))
            .child(close)
            .on_click(cx.listener(move |this, _, window, cx| this.show_claude_session(&show_dir, key, window, cx)))
            .into_any_element()
    }

    /// The changed files of the active worktree, to look at and commit, and below them how full
    /// the shown session's context is.
    pub(super) fn render_changes(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let view = self.active_view()?;
        let commit = view.files.read(cx).commit_panel();
        let count = commit.read(cx).changed_count();
        let context = view.claude.read(cx).context_fill(cx);
        Some(
            island()
                .w(changes_width())
                .child(
                    header()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Changes"))
                        .when(count > 0, |bar| {
                            bar.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .h(px(18.))
                                    .px(px(7.))
                                    .rounded(px(9.))
                                    .bg(theme::raised())
                                    .text_size(theme::font_tiny())
                                    .text_color(theme::text_soft())
                                    .child(count.to_string()),
                            )
                        })
                        .child(div().flex_1())
                        .when(count > 0, |bar| bar.children(commit.update(cx, |commit, cx| commit.render_tools(cx)))),
                )
                // not cached: the tasks and subagents in it are the Claude panel's
                .child(div().flex_1().min_h_0().child(commit.clone()))
                .children(context.map(|(fraction, words)| {
                    div()
                        .id("changes-context")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(10.))
                        .h(px(38.))
                        .px(px(16.))
                        .border_t_1()
                        .border_color(theme::border())
                        .text_size(theme::font_small())
                        .child(div().flex_1().text_color(theme::text_soft()).child("Context"))
                        .child(claude_panel::meter(fraction, px(56.)))
                        .child(logic::percent(fraction))
                        .explain(words.clone())
                })),
        )
    }
}

fn session_row(id: ElementId, selected: bool) -> ui::Fade {
    let row = if selected { ui::fade(id, theme::selected(), theme::selected()) } else { ui::fade_row(id, theme::hover()) };
    row.flex().flex_none().items_start().gap(px(9.)).px(px(10.)).py(px(7.)).rounded(px(7.)).cursor_pointer()
}
