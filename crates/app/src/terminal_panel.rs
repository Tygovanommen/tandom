//! The terminal panel of one ticket: a row of terminal tabs over the active terminal, like
//! PhpStorm's Terminal tool window. Each tab is a shell of its own; all of them keep running
//! while another ticket is shown, and stop when their tab closes or the ticket is closed.

use std::path::{Path, PathBuf};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::terminal_view::{CloseTerminalTab, NewTerminalTab, TerminalView, TerminalViewEvent};
use crate::{assets, theme, ui};

pub enum TerminalPanelEvent {
    /// The hide button, or the last tab closed: the shell hides the panel.
    Hide,
}

struct TerminalTab {
    view: Entity<TerminalView>,
    label: SharedString,
    _subscription: Subscription,
}

pub struct TerminalPanel {
    /// Where a new plain tab starts (the ticket folder).
    cwd: PathBuf,
    tabs: Vec<TerminalTab>,
    active: usize,
    /// For "Local", "Local 2", ...
    opened: usize,
    tab_scroll: ScrollHandle,
}

impl EventEmitter<TerminalPanelEvent> for TerminalPanel {}

impl TerminalPanel {
    pub fn new(cwd: PathBuf) -> Self {
        TerminalPanel { cwd, tabs: Vec::new(), active: 0, opened: 0, tab_scroll: ScrollHandle::new() }
    }

    /// Opens a first shell when there is none.
    pub fn ensure_tab(&mut self, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            self.new_tab(None, None, cx);
        }
    }

    /// Opens a new shell in `cwd` (the ticket folder when `None`) and shows it.
    pub fn new_tab(&mut self, cwd: Option<PathBuf>, label: Option<String>, cx: &mut Context<Self>) -> Entity<TerminalView> {
        let cwd = cwd.filter(|dir| dir.is_dir()).unwrap_or_else(|| self.cwd.clone());
        let view = cx.new(|cx| TerminalView::new(cwd, cx));
        self.opened += 1;
        let label = label.unwrap_or_else(|| if self.opened == 1 { "Local".into() } else { format!("Local {}", self.opened) });
        let subscription = cx.subscribe(&view, |this, view, event: &TerminalViewEvent, cx| match event {
            // A shell that ended (`exit`, Ctrl+D) closes its tab, unless it failed right away:
            // then its tab stays to show what went wrong.
            TerminalViewEvent::Exited { quick_failure: false } => {
                if let Some(ix) = this.tabs.iter().position(|tab| tab.view == view) {
                    this.remove(ix, cx);
                }
            }
            TerminalViewEvent::Exited { quick_failure: true } => {}
        });
        self.tabs.push(TerminalTab { view: view.clone(), label: label.into(), _subscription: subscription });
        self.active = self.tabs.len() - 1;
        cx.notify();
        view
    }

    /// Runs commands in a new tab named `label`, started in `cwd`.
    pub fn run(&mut self, cwd: &Path, label: String, commands: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.new_tab(Some(cwd.to_path_buf()), Some(label), cx);
        view.update(cx, |view, cx| {
            view.run_when_ready(commands, cx);
            view.focus(window, cx);
        });
    }

    pub fn focus_active(&self, window: &mut Window, cx: &mut App) {
        if let Some(tab) = self.tabs.get(self.active) {
            let handle = tab.view.read(cx).focus_handle(cx);
            handle.focus(window, cx);
        }
    }

    /// Keyboard focus is in one of the terminals.
    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.tabs.iter().any(|tab| tab.view.read(cx).is_focused(window))
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.active = ix;
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// Closes a tab, which stops its shell. Closing the last one hides the panel.
    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.remove(ix, cx);
        if !self.tabs.is_empty() {
            self.focus_active(window, cx);
        }
    }

    fn remove(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        // Dropping the view drops its `Terminal`, which hangs up the shell.
        self.tabs.remove(ix);
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.opened = 0;
            cx.emit(TerminalPanelEvent::Hide);
        }
        cx.notify();
    }

    fn close_active(&mut self, _: &CloseTerminalTab, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active;
        self.close(active, window, cx);
    }

    fn new_tab_action(&mut self, _: &NewTerminalTab, window: &mut Window, cx: &mut Context<Self>) {
        self.new_tab(None, None, cx);
        self.focus_active(window, cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let icon_button = |id: &'static str, icon: &'static str| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(theme::RADIUS_ROW)
                .cursor_pointer()
                .hover(|s| s.bg(theme::raised()))
                .child(ui::glyph(icon, px(14.), theme::muted()))
        };
        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            let active = ix == self.active;
            ui::clickable(ui::eid("terminal-tab", ix))
                .group("terminal-tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(24.))
                .pl(px(8.))
                .pr(px(4.))
                .rounded(theme::RADIUS_ROW)
                .cursor_pointer()
                .whitespace_nowrap()
                .text_size(theme::FONT_SMALL)
                .map(|el| if active { el.bg(theme::raised()).text_color(theme::text()) } else { el.text_color(theme::text_soft()).hover(|s| s.bg(theme::hover())) })
                .child(div().max_w(px(220.)).truncate().child(tab.label.clone()))
                .child(
                    ui::clickable(ui::eid("close-terminal-tab", ix))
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
                                .group_hover("terminal-tab", |s| s.visible()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close(ix, window, cx);
                        })),
                )
                .when(active, |el| el.child(div().absolute().left(px(4.)).right(px(4.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent)))
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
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
                    .text_size(theme::FONT_SMALL)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_soft())
                    .child(ui::glyph(assets::ICON_TERMINAL, px(14.), theme::muted()))
                    .child("Terminal"),
            )
            .child(
                div()
                    .id("terminal-tabs")
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .on_scroll({
                        // GPUI scrolls a sideways-only strip by a vertical wheel only when the
                        // event has no sideways part; a vertical trackpad swipe nearly always has
                        // a little, so make a mostly vertical swipe move the full distance (as the
                        // editor's tab strip does).
                        let handle = self.tab_scroll.clone();
                        let panel = cx.entity_id();
                        move |event: &ScrollEvent, window, cx| {
                            let delta = event.delta.pixel_delta(window.line_height());
                            if !delta.x.is_zero() && delta.y.abs() > delta.x.abs() {
                                let offset = handle.offset();
                                handle.set_offset(point(offset.x + (delta.y - delta.x), offset.y));
                                cx.notify(panel);
                            }
                        }
                    })
                    .children(tabs),
            )
            .child(
                icon_button("terminal-new-tab", assets::ICON_PLUS)
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab_action(&NewTerminalTab, window, cx))),
            )
            .child(div().flex_1())
            .child(icon_button("terminal-hide", assets::ICON_MINUS).on_click(cx.listener(|_, _, _, cx| cx.emit(TerminalPanelEvent::Hide))))
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tabs.get(self.active) {
            Some(tab) => div().flex_1().min_h_0().child(tab.view.clone()).into_any_element(),
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::muted())
                .child("No terminal open. The + button starts one.")
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(Self::close_active))
            .on_action(cx.listener(Self::new_tab_action))
            .child(self.render_header(cx))
            .child(body)
    }
}
