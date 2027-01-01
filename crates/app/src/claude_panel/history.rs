//! The earlier sessions popover of the tab strip: every conversation of this worktree under the
//! day it was last used, with a search field. The arrow keys, Enter and Escape work while typing.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use tandom_core::forget;

use crate::access::Explained as _;
use crate::file_menu;
use crate::toast::{Countdown as _, LONG};
use super::*;

/// What the popover keeps. The conversations are [`ClaudePanel::history`], which the starters of
/// an empty session use too.
pub(super) struct HistoryList {
    search: Entity<InputState>,
    /// The id of the session the arrow keys went to; `None` is the first one worth resuming.
    selected: Option<String>,
    scroll: ScrollHandle,
    _search_events: Subscription,
}

impl HistoryList {
    pub(super) fn new(chat: bool, window: &mut Window, cx: &mut Context<ClaudePanel>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(if chat { "Search chats" } else { "Search earlier sessions" }));
        let events = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.history_list.selected = None;
                this.history_list.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
            InputEvent::PressEnter { .. } if this.history_open => {
                let rows = this.history_rows(cx);
                if let Some(past) = this.history_selection(&rows).and_then(|ix| rows[ix].past()).map(|ix| this.history[ix].clone()) {
                    this.open_past(past, window, cx);
                }
            }
            _ => {}
        });
        HistoryList { search, selected: None, scroll: ScrollHandle::new(), _search_events: events }
    }
}

impl ClaudePanel {
    pub(super) fn open_history(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.history_open = open;
        self.opened += u64::from(open);
        if open {
            self.history_list.selected = None;
            self.history_list.scroll.set_offset(point(px(0.), px(0.)));
            self.history_list.search.update(cx, |search, cx| search.set_value("", window, cx));
            self.read_history(cx);
        }
        cx.notify();
    }

    /// Reads the conversations of this worktree again, off the UI thread.
    pub(super) fn read_history(&mut self, cx: &mut Context<Self>) {
        self.history_loading = true;
        let cwd = self.ctx.ticket_dir.clone();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { api::list_past_sessions(&cwd) }).await;
            this.update(cx, |this, cx| {
                this.history = found;
                this.history_loaded = true;
                this.history_loading = false;
                this.tidy_chats(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn is_open_in_tab(&self, past: &PastSession) -> bool {
        self.sessions.iter().any(|session| session.info.id.as_deref() == Some(past.id.as_str()))
    }

    /// The conversations "Clear history" takes out: all that are not open.
    fn clearable(&self) -> Vec<PastSession> {
        self.history.iter().filter(|past| !self.is_open_in_tab(past)).cloned().collect()
    }

    /// The cross of a row. What goes to the Trash can come back, so only the rest is asked about.
    fn request_forget(&mut self, past: PastSession, window: &mut Window, cx: &mut Context<Self>) {
        if file_menu::TRASH && forget::stored_as_files(past.provider) {
            self.forget(vec![past], window, cx);
            return;
        }
        let text = format!("Delete \u{201c}{}\u{201d}? It also goes from {}'s own list. This can not be undone.", past.title, past.provider.cli_name());
        self.open_history(false, window, cx);
        let view = cx.entity().downgrade();
        ui::confirm(if self.ctx.chat { "Delete chat" } else { "Delete session" }, text, "history-delete-cancel")
            .action("history-delete-confirm", "Delete", ui::ButtonKind::Danger, move |window, cx| {
                view.update(cx, |this, cx| this.forget(vec![past.clone()], window, cx)).ok();
            })
            .open(window, cx);
    }

    fn request_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let past = self.clearable();
        if past.is_empty() {
            return;
        }
        let text = logic::clear_history_text(&past, self.ctx.chat, |provider| file_menu::TRASH && forget::stored_as_files(provider));
        self.open_history(false, window, cx);
        let view = cx.entity().downgrade();
        ui::confirm("Clear history", text, "history-clear-cancel")
            .action("history-clear-confirm", "Clear history", ui::ButtonKind::Danger, move |window, cx| {
                // one of them can have been opened since
                let past = past.clone();
                view.update(cx, |this, cx| {
                    let past = past.into_iter().filter(|past| !this.is_open_in_tab(past)).collect();
                    this.forget(past, window, cx);
                })
                .ok();
            })
            .open(window, cx);
    }

    /// Takes `gone` off the list at once and out of the agents' history, then reads that again:
    /// what could not go is back in the list, and a notification says why.
    fn forget(&mut self, gone: Vec<PastSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.history.retain(|past| !gone.iter().any(|gone| gone.id == past.id && gone.provider == past.provider));
        self.history_list.selected = None;
        cx.notify();
        let cwd = self.ctx.ticket_dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx.background_spawn(async move { forget::forget_sessions(&cwd, &gone, file_menu::move_to_trash) }).await;
            this.update_in(cx, |this, window, cx| {
                this.read_history(cx);
                if let Some(text) = logic::not_forgotten_text(&done) {
                    // (that one still runs is no error)
                    let note = if done.errors.is_empty() { Notification::info(text) } else { Notification::error(text) };
                    window.push_notification(note.closes_after(LONG), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn history_rows(&self, cx: &App) -> Vec<HistoryRow> {
        logic::history_rows(&self.history, &self.history_list.search.read(cx).value(), now_unix())
    }

    /// The row the keyboard is on: the one it went to, else the newest that has no tab yet.
    fn history_selection(&self, rows: &[HistoryRow]) -> Option<usize> {
        let find = |wanted: &dyn Fn(&PastSession) -> bool| {
            rows.iter().position(|row| row.past().is_some_and(|ix| wanted(&self.history[ix])))
        };
        self.history_list
            .selected
            .as_ref()
            .and_then(|id| find(&|past| past.id == *id))
            .or_else(|| find(&|past| !self.is_open_in_tab(past)))
            .or_else(|| find(&|_| true))
    }

    fn move_history_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let rows = self.history_rows(cx);
        let Some(at) = self.history_selection(&rows) else {
            return;
        };
        let next = if down {
            (at + 1..rows.len()).find(|ix| rows[*ix].past().is_some())
        } else {
            (0..at).rev().find(|ix| rows[*ix].past().is_some())
        };
        // at the top the heading above the first session comes into view too
        let Some(next) = next else {
            if !down {
                self.history_list.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
            return;
        };
        self.history_list.selected = rows[next].past().map(|ix| self.history[ix].id.clone());
        self.history_list.scroll.scroll_to_item(next);
        cx.notify();
    }

    /// The clock right of "+" in the tab strip, and its popover.
    pub(crate) fn render_history_button(&mut self, anchor: Anchor, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = ghost("claude-history", theme::tab_height(), self.history_open)
            .opens_popover()
            .aria_label("Earlier sessions")
            .aria_expanded(self.history_open)
            .w(theme::tab_height())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_HISTORY, theme::tool_icon(), theme::muted()))
            .when(!self.history_open, |button| button.explain("Earlier sessions"))
            .into_any_element();
        let history = self.history_open.then(|| {
            let content = self.render_history(window, cx);
            popover_surface("claude-history-surface", self.opened, content, cx)
        });
        Popover::new("claude-history-popover")
            .anchor(anchor)
            .appearance(false)
            .track_focus(&self.history_list.search.read(cx).focus_handle(cx))
            .open(self.history_open)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| this.open_history(*open, window, cx)))
            .trigger(ui::MenuTrigger(button))
            .children(history)
    }

    /// The header of Chats: the shown conversation, which opens the list of all of them; a new one,
    /// and the size of the panel.
    pub(super) fn render_chat_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.sessions.get(self.active);
        let title = session.filter(|session| !session.info.title.is_empty()).map_or("New chat".into(), |session| tab_title(&session.info));
        let state = session.map(status_of).filter(|status| *status != ui::Status::Idle);
        let others = self.sessions.iter().enumerate().filter(|(ix, session)| *ix != self.active && status_of(session) != ui::Status::Idle).count();
        let button = ghost("chats-list", theme::tab_height(), self.history_open)
            .opens_popover()
            .aria_label(format!("{title}. All chats"))
            .aria_expanded(self.history_open)
            .max_w_full()
            .children(state.map(|state| ui::status(state, px(13.))))
            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(ui::glyph(assets::ICON_CHEVRON_DOWN, px(9.), theme::muted()))
            .when(others > 0, |button| button.child(div().flex_none().text_size(theme::font_small()).text_color(theme::muted()).child(format!("{others} more active"))))
            .into_any_element();
        let history = self.history_open.then(|| {
            let content = self.render_history(window, cx);
            popover_surface("claude-history-surface", self.opened, content, cx)
        });
        let list = Popover::new("chats-list-popover")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .track_focus(&self.history_list.search.read(cx).focus_handle(cx))
            .open(self.history_open)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| this.open_history(*open, window, cx)))
            .trigger(ui::MenuTrigger(button))
            .children(history);
        let tool = |id: &'static str, icon: &'static str, about: &'static str| ui::tool_button(id, icon).aria_label(about).explain(about);
        let (size_icon, size_about) = if self.wide { (assets::ICON_REDUCE, "Make smaller") } else { (assets::ICON_ENLARGE, "Make larger") };
        h_flex()
            .h(theme::tab_bar_height())
            .flex_none()
            .w_full()
            .min_w_0()
            .px(px(6.))
            .gap(px(2.))
            .border_b_1()
            .border_color(theme::border())
            .child(h_flex().flex_1().min_w_0().child(list))
            .child(tool("chats-new", assets::ICON_PLUS, "New chat").on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx))))
            .child(tool("chats-size", size_icon, size_about).on_click(cx.listener(|_, _, _, cx| cx.emit(ClaudePanelEvent::Enlarge))))
            .child(tool("chats-hide", assets::ICON_CLOSE, "Close").on_click(cx.listener(|_, _, _, cx| cx.emit(ClaudePanelEvent::Hide))))
    }

    fn render_history(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_unix();
        let rows = self.history_rows(cx);
        let selected = self.history_selection(&rows);
        // whose session it is only matters when there are both
        let mixed = self.history.iter().any(|past| past.provider != self.history[0].provider);
        // Chats has no tabs to reach a conversation by that the agent has not written down (yet).
        let searching = !self.history_list.search.read(cx).value().trim().is_empty();
        let unlisted: Vec<(u64, SharedString, ui::Status)> = self
            .sessions
            .iter()
            .filter(|session| self.ctx.chat && !searching && !session.items.is_empty())
            .filter(|session| !self.history.iter().any(|past| session.info.id.as_deref() == Some(past.id.as_str())))
            .map(|session| (session.key, tab_title(&session.info), status_of(session)))
            .collect();
        let empty = if !self.history_loaded {
            None
        } else if self.history.is_empty() && unlisted.is_empty() {
            Some(if self.ctx.chat { "No chats yet." } else { "No earlier sessions in this worktree yet." })
        } else if rows.is_empty() && unlisted.is_empty() {
            Some(if self.ctx.chat { "No chat matches your search." } else { "No session matches your search." })
        } else {
            None
        };
        let rows: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(ix, row)| match row {
                HistoryRow::Heading(text) => div()
                    .flex_none()
                    .px_2()
                    .pt(px(if ix == 0 { 4. } else { 10. }))
                    .pb(px(4.))
                    .text_size(theme::font_tiny())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(*text)
                    .into_any_element(),
                HistoryRow::Past(past) => self.render_past(*past, selected == Some(ix), mixed, now, cx),
            })
            .collect();
        // (it is about all of them, not about what a search found)
        let clear = (!searching && self.history.iter().any(|past| !self.is_open_in_tab(past))).then(|| {
            h_flex().flex_none().justify_end().mt(px(4.)).pt(px(4.)).border_t_1().border_color(theme::border()).child(
                ghost("claude-history-clear", px(26.), false)
                    .text_color(theme::muted())
                    .child(ui::glyph(assets::ICON_TRASH, px(12.), theme::muted()))
                    .child("Clear history…")
                    .on_click(cx.listener(|this, _, window, cx| this.request_clear(window, cx))),
            )
        });
        let scroll = &self.history_list.scroll;
        v_flex()
            // the panel can be narrower than this: the popover then reaches over what is left of it
            .w(px(420.).min(window.viewport_size().width - px(32.)))
            .capture_action(cx.listener(|this, _: &input::MoveUp, _, cx| {
                this.move_history_selection(false, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &input::MoveDown, _, cx| {
                this.move_history_selection(true, cx);
                cx.stop_propagation();
            }))
            .child(
                ui::well()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(30.))
                    .px(px(8.))
                    .mb(px(4.))
                    .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                    .child(div().flex_1().min_w_0().child(
                        Input::new(&self.history_list.search).text_size(theme::font_size()).id("claude-history-search").aria_label(if self.ctx.chat { "Search chats" } else { "Search earlier sessions" }).appearance(false).bordered(false).focus_bordered(false),
                    )),
            )
            .when(!self.history_loaded, |list| list.child(div().px_2().py(px(8.)).child(ui::loading("Looking for earlier sessions…"))))
            .children(empty.map(|text| div().px_2().py(px(8.)).text_color(theme::muted()).child(text)))
            .children(unlisted.into_iter().map(|(key, title, status)| {
                ui::fade_row(("chats-open", key as usize), hex(CONTROL_BG))
                    .aria_label(title.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(30.))
                    .px_2()
                    .gap(px(10.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .child(ui::status(status, px(12.)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_session(key, window, cx);
                    }))
            }))
            // the thin scrollbar sits in the popover's padding, clear of the times
            .child(
                div()
                    .relative()
                    .mr(px(-6.))
                    .child(
                        v_flex()
                            .id("claude-history-list")
                            .pr(px(8.))
                            .max_h(ui::list_height(px(460.), px(170.), window))
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .children(rows),
                    )
                    .child(ui::scrollbar(scroll, true)),
            )
            .children(clear)
    }

    /// One conversation: what it began with, below it what was asked last when that is something
    /// else, and when that was.
    fn render_past(&self, ix: usize, selected: bool, mixed: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let past = &self.history[ix];
        let chosen = past.clone();
        let quiet = if selected { theme::text_soft() } else { theme::muted() };
        let key = SharedString::from(format!("claude-history-row-{}", past.id));
        let (rest, hover) = if selected { (theme::selected(), theme::selected()) } else { (motion::clear(hex(CONTROL_BG)), hex(CONTROL_BG)) };
        let group = SharedString::from(format!("claude-history-group-{}", past.id));
        let open = self.is_open_in_tab(past);
        let gone = past.clone();
        let row = h_flex()
            .id(key.clone())
            .group(group.clone())
            .flex_none()
            .h(px(if past.last_prompt.is_some() { 44. } else { 30. }))
            .px_2()
            .gap(px(10.))
            .rounded(theme::radius_row())
            .cursor_pointer();
        ui::fade_on(row, key, rest, hover)
            .in_list()
            .role(Role::ListBoxOption)
            .aria_selected(selected)
            .aria_label(past.full_title.clone())
            .aria_description(logic::history_when(now, past.modified_unix))
            .when(mixed, |row| row.child(provider_mark(past.provider, px(12.))))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id(SharedString::from(format!("claude-history-title-{}", past.id)))
                            .truncate()
                            .child(SharedString::from(past.title.clone()))
                            .explain_full(past.full_title.clone()),
                    )
                    .children(past.last_prompt.as_ref().map(|last| {
                        div().truncate().text_size(theme::font_small()).text_color(quiet).child(format!("Last: {last}"))
                    })),
            )
            // Chats has no tabs: only what one is doing, or that its answer was not seen yet
            .children(self.sessions.iter().filter(|_| self.ctx.chat).find(|open| open.info.id.as_deref() == Some(past.id.as_str())).map(status_of).filter(|status| *status != ui::Status::Idle).map(|status| ui::status(status, px(12.))))
            .when(open && !self.ctx.chat, |row| {
                row.child(
                    div()
                        .flex_none()
                        .px(px(5.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(theme::border_popover())
                        .text_size(theme::font_tiny())
                        .text_color(theme::text_soft())
                        .child("Open"),
                )
            })
            // the cross takes the place of the time while the mouse is on the row
            .child(
                h_flex()
                    .relative()
                    .flex_none()
                    .min_w(px(18.))
                    .justify_end()
                    .child(
                        div()
                            .text_size(theme::font_small())
                            .text_color(quiet)
                            .when(!open, |time| time.group_hover(group.clone(), |s| s.invisible()))
                            .child(logic::history_when(now, past.modified_unix)),
                    )
                    .when(!open, |end| {
                        end.child(
                            ui::clickable(SharedString::from(format!("claude-history-remove-{}", past.id)))
                                .aria_label("Remove from history")
                                .absolute()
                                .right_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(18.))
                                .rounded(px(4.))
                                .invisible()
                                .group_hover(group, |s| s.visible())
                                .hover(|s| s.bg(theme::border_input()))
                                .explain("Remove from history")
                                .child(ui::glyph(assets::ICON_CLOSE, px(12.), theme::muted()))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.request_forget(gone.clone(), window, cx);
                                })),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.open_past(chosen.clone(), window, cx)))
            .into_any_element()
    }
}
