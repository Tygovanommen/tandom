//! The Git panel of one ticket: PhpStorm's Git tool window. It sits at the bottom of the window
//! at the full width, in the same place as the terminal (only one of the two is shown at a
//! time; the rail has a button for each). Its tabs are the Git Log and Git History views
//! (`git_log.rs`) that the tree's menu or the rail button opened.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::px;
use crate::git_log::GitLogView;
use crate::{assets, theme, ui};

pub enum GitPanelEvent {
    /// The hide button, or the last tab closed: the shell hides the panel.
    Hide,
}

struct LogTab {
    key: String,
    view: Entity<GitLogView>,
}

pub struct GitPanel {
    logs: Vec<LogTab>,
    active: usize,
    tab_scroll: ScrollHandle,
}

impl EventEmitter<GitPanelEvent> for GitPanel {}

impl GitPanel {
    pub fn new() -> Self {
        GitPanel { logs: Vec::new(), active: 0, tab_scroll: ScrollHandle::new() }
    }

    /// Adds a log tab (or shows the one with `key`).
    pub fn show_log(&mut self, key: String, view: Entity<GitLogView>, cx: &mut Context<Self>) {
        match self.logs.iter().position(|tab| tab.key == key) {
            Some(ix) => self.active = ix,
            None => {
                self.logs.push(LogTab { key, view });
                self.active = self.logs.len() - 1;
            }
        }
        cx.notify();
    }

    /// The open log tab with `key`.
    pub fn log(&self, key: &str) -> Option<Entity<GitLogView>> {
        self.logs.iter().find(|tab| tab.key == key).map(|tab| tab.view.clone())
    }

    pub fn logs(&self) -> Vec<Entity<GitLogView>> {
        self.logs.iter().map(|tab| tab.view.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }

    pub fn focus_active(&self, window: &mut Window, cx: &mut App) {
        if let Some(tab) = self.logs.get(self.active) {
            let handle = tab.view.read(cx).focus_handle();
            handle.focus(window, cx);
        }
    }

    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.logs.len() {
            return;
        }
        self.logs.remove(ix);
        if self.active > ix || self.active >= self.logs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.logs.is_empty() {
            cx.emit(GitPanelEvent::Hide);
        } else {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let tabs = self.logs.iter().enumerate().map(|(ix, tab)| {
            let active = ix == self.active;
            ui::clickable(ui::eid("git-log-tab", ix))
                .group("git-log-tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(24.))
                .pl(px(8.))
                .pr(px(4.))
                .rounded(theme::radius_row())
                .cursor_pointer()
                .whitespace_nowrap()
                .text_size(theme::font_small())
                .map(|el| if active { el.bg(theme::raised()).text_color(theme::text()) } else { el.text_color(theme::text_soft()).hover(|s| s.bg(theme::hover())) })
                .child(div().max_w(px(260.)).truncate().child(tab.view.read(cx).tab_title()))
                .child(
                    ui::clickable(ui::eid("close-git-log-tab", ix))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .rounded(px(4.))
                        .hover(|s| s.bg(theme::border_input()))
                        .child(
                            ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted())
                                .when(!active, |x| x.invisible())
                                .group_hover("git-log-tab", |s| s.visible()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close(ix, window, cx);
                        })),
                )
                .when(active, |el| el.child(div().absolute().left(px(4.)).right(px(4.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.active = ix;
                    this.focus_active(window, cx);
                    cx.notify();
                }))
        });
        div()
            .h(px(32.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .pr(px(6.))
                    .text_size(theme::font_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_soft())
                    .child(ui::glyph(assets::ICON_GIT_BRANCH, px(14.), theme::muted()))
                    .child("Git"),
            )
            .child(div().id("git-log-tabs").flex().items_center().gap(px(2.)).min_w_0().overflow_x_scroll().track_scroll(&self.tab_scroll).children(tabs))
            .child(div().flex_1())
            .child(
                ui::clickable("git-panel-hide")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::raised()))
                    .child(ui::glyph(assets::ICON_MINUS, px(14.), theme::muted()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(GitPanelEvent::Hide))),
            )
    }
}

impl Render for GitPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.logs.get(self.active) {
            Some(tab) => div().flex_1().min_h_0().child(tab.view.clone()).into_any_element(),
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::muted())
                .child("No Git Log open. Right-click a file or folder in the tree for its Git History.")
                .into_any_element(),
        };
        div().size_full().flex().flex_col().child(self.render_header(cx)).child(body)
    }
}
