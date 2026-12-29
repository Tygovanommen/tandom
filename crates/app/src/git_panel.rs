//! The Git panel of one ticket: PhpStorm's Git tool window. It sits at the bottom of the window
//! at the full width, in the same place as the terminal (only one of the two is shown at a
//! time; the rail has a button for each). Its tabs are the Git Log and Git History views
//! (`git_log.rs`) that the tree's menu or the rail button opened.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::access::Explained as _;
use crate::collapse::PanelHover;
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

    fn render_header(&self, hover: &PanelHover, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hide = ui::tool_button("git-panel-hide", assets::ICON_MINUS)
            .aria_label("Hide the Git log")
            .explain("Hide")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(GitPanelEvent::Hide)));
        let accent = theme::active_accent(cx).color();
        let tabs = self.logs.iter().enumerate().map(|(ix, tab)| {
            let active = ix == self.active;
            ui::clickable(ui::eid("git-log-tab", ix))
                .tab(tab.view.read(cx).tab_title(), active)
                .group("git-log-tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .h_full()
                .px(px(10.))
                .cursor_pointer()
                .whitespace_nowrap()
                .map(|el| if active { el.text_color(theme::text()).font_weight(FontWeight::MEDIUM) } else { el.text_color(theme::muted()).hover(|s| s.text_color(theme::text())) })
                .child(div().max_w(px(260.)).truncate().child(tab.view.read(cx).tab_title()))
                .child(
                    ui::clickable(ui::eid("close-git-log-tab", ix))
                        .aria_label("Close tab")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .mx(px(-3.))
                        .rounded(px(4.))
                        // over the end of another tab's name while the pointer is on it
                        .when(!active, |close| {
                            close.absolute().right(px(8.)).bg(theme::panel()).invisible().group_hover("git-log-tab", |s| s.visible())
                        })
                        .hover(|s| s.bg(theme::border_input()))
                        .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close(ix, window, cx);
                        })),
                )
                .when(active, |el| el.child(div().absolute().left(px(8.)).right(px(8.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.active = ix;
                    this.focus_active(window, cx);
                    cx.notify();
                }))
        });
        div()
            .h(theme::tab_bar_height())
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .pl(px(14.))
            .pr(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .pr(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(ui::glyph(assets::ICON_GIT_BRANCH, px(14.), theme::muted()))
                    .child("Git log"),
            )
            .child(div().id("git-log-tabs").h_full().flex().items_center().gap(px(2.)).min_w_0().overflow_x_scroll().track_scroll(&self.tab_scroll).children(tabs))
            .child(div().flex_1())
            .children(self.logs.get(self.active).map(|tab| tab.view.update(cx, |log, cx| log.render_refresh(cx).into_any_element())))
            .child(hover.reveal(hide, window, cx))
    }
}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = PanelHover::new("git-panel-hover", window, cx);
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
        hover.track(div().id("git-panel")).size_full().flex().flex_col().child(self.render_header(&hover, window, cx)).child(body)
    }
}
