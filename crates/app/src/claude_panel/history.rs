//! The earlier sessions popover of the tab strip: every conversation of this worktree under the
//! day it was last used, with a search field. The arrow keys, Enter and Escape work while typing.

use gpui_kit::component::input::{Input, InputState};

use crate::access::Explained as _;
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
    pub(super) fn new(window: &mut Window, cx: &mut Context<ClaudePanel>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search earlier sessions"));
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
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn is_open_in_tab(&self, past: &PastSession) -> bool {
        self.sessions.iter().any(|session| session.info.id.as_deref() == Some(past.id.as_str()))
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

    fn render_history(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_unix();
        let rows = self.history_rows(cx);
        let selected = self.history_selection(&rows);
        // whose session it is only matters when there are both
        let mixed = self.history.iter().any(|past| past.provider != self.history[0].provider);
        let empty = if !self.history_loaded {
            None
        } else if self.history.is_empty() {
            Some("No earlier sessions in this worktree yet.")
        } else if rows.is_empty() {
            Some("No session matches your search.")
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
                        Input::new(&self.history_list.search).text_size(theme::font_size()).id("claude-history-search").aria_label("Search earlier sessions").appearance(false).bordered(false).focus_bordered(false),
                    )),
            )
            .when(!self.history_loaded, |list| list.child(div().px_2().py(px(8.)).child(ui::loading("Looking for earlier sessions…"))))
            .children(empty.map(|text| div().px_2().py(px(8.)).text_color(theme::muted()).child(text)))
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
    }

    /// One conversation: what it began with, below it what was asked last when that is something
    /// else, and when that was.
    fn render_past(&self, ix: usize, selected: bool, mixed: bool, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let past = &self.history[ix];
        let chosen = past.clone();
        let quiet = if selected { theme::text_soft() } else { theme::muted() };
        let key = SharedString::from(format!("claude-history-row-{}", past.id));
        let (rest, hover) = if selected { (theme::selected(), theme::selected()) } else { (motion::clear(hex(CONTROL_BG)), hex(CONTROL_BG)) };
        let row = h_flex()
            .id(key.clone())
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
            .when(self.is_open_in_tab(past), |row| {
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
            .child(
                div().flex_none().text_size(theme::font_small()).text_color(quiet).child(logic::history_when(now, past.modified_unix)),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.open_past(chosen.clone(), window, cx)))
            .into_any_element()
    }
}
