//! Chats: questions without a project. A button in the title bar opens a panel under it, over the window,
//! so that the worktree stays where it is; a click beside it closes it, and enlarged it takes the place of everything but the rail.
//! It is a [`ClaudePanel`](crate::claude_panel::ClaudePanel) as a worktree has (`PanelContext::chat`
//! gives it a header and texts of its own), on a folder that is no workspace (`model::chats_dir`).
//! Its view is in `Shell::views` with the others, for settings, drafts and quitting, but it is never
//! the active one. Hidden, its conversations go on, and the button shows how they are.

use std::path::{Path, PathBuf};

use gpui_kit::component::input::Escape;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::{api, model};

use super::{cards, Shell};
use crate::access::Explained as _;
use crate::claude_contract::ClaudePanelEvent;
use crate::claude_panel::Beside;
use crate::theme::{px, WorkspaceAccent};
use crate::{assets, keys, theme, ui};

/// The panel of Chats.
pub(super) struct Chats {
    /// [`model::chats_dir`]: the key of its view.
    pub dir: PathBuf,
    pub open: bool,
    large: bool,
    focus: FocusHandle,
    /// What had the keyboard before it opened.
    before: Option<FocusHandle>,
}

impl Chats {
    pub fn new(cx: &mut App) -> Chats {
        Chats { dir: model::chats_dir(), open: false, large: false, focus: cx.focus_handle(), before: None }
    }
}

impl Shell {
    /// Shows Chats; `new` starts a conversation, unless nothing was said yet in the one shown.
    pub fn open_chats(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || window.has_active_dialog(cx) {
            return;
        }
        let dir = self.chats.dir.clone();
        if !self.views.contains_key(&dir) {
            let Some(ticket) = api::load_chats().and_then(|ws| ws.tickets.into_iter().next()) else {
                let text = format!("{} can not be made or read.", dir.display());
                self.push_card(None, "Chats", &text, cards::Tone::Error, None, cx);
                return;
            };
            self.ensure_view(&ticket, &dir, WorkspaceAccent::default(), window, cx);
        }
        self.menu = None;
        if !self.chats.open {
            self.chats.open = true;
            self.chats.before = window.focused(cx);
        }
        self.unread.remove(&dir);
        if let Some(view) = self.views.get(&dir) {
            view.claude.update(cx, |panel, cx| if new { panel.new_chat(window, cx) } else { panel.focus_input(window, cx) });
        }
        self.claude_session_seen(window, cx);
        cx.notify();
    }

    /// Hides it; the keyboard goes back to where it was.
    pub(super) fn close_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chats.open {
            return;
        }
        self.chats.open = false;
        // (an answer that came while the window was in the background, and was seen since)
        self.unread.remove(&self.chats.dir);
        let had_focus = self.chats.focus.contains_focused(window, cx);
        if let Some(before) = self.chats.before.take().filter(|_| had_focus) {
            before.focus(window, cx);
        }
        // the conversation it covered is in view again
        self.claude_session_seen(window, cx);
        cx.notify();
    }

    /// Cmd+W with the keyboard in Chats is about Chats, not the editor tab behind it.
    pub(super) fn close_focused_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let here = self.chats.open && self.chats.focus.contains_focused(window, cx);
        if here {
            self.close_chats(window, cx);
        }
        here
    }

    /// What the panel asks for that goes differently than for a worktree, which has an editor and a
    /// terminal. False for everything else.
    pub(super) fn on_chats_event(&mut self, event: &ClaudePanelEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match event {
            ClaudePanelEvent::Hide => self.close_chats(window, cx),
            ClaudePanelEvent::Enlarge => {
                self.chats.large = !self.chats.large;
                // (the click took the keyboard from the input)
                if let Some(view) = self.views.get(&self.chats.dir) {
                    view.claude.update(cx, |panel, cx| panel.focus_input(window, cx));
                }
                cx.notify();
            }
            ClaudePanelEvent::OpenLink(url) => match self.active.clone() {
                Some(dir) if ui::links_in_app_browser(cx) => {
                    // the page opens in the editor: not behind the panel
                    self.chats.large = false;
                    self.open_link(&dir, url, window, cx);
                }
                _ => cx.open_url(url),
            },
            // Shown in the Finder, not opened: that could run what an agent wrote.
            ClaudePanelEvent::OpenFile { path, .. } | ClaudePanelEvent::ShowChange(path) => {
                if path.exists() {
                    cx.reveal_path(path);
                } else {
                    let text = format!("{} no longer exists.", path.display());
                    self.push_card(None, "Open file", &text, cards::Tone::Info, None, cx);
                }
            }
            ClaudePanelEvent::RunInTerminal { title, command } => {
                if let Some(dir) = self.run_cli_command(title.clone(), command.clone(), window, cx) {
                    self.check_agents_after_setup(&dir, cx);
                    self.close_chats(window, cx);
                }
            }
            ClaudePanelEvent::OpenServer(_) | ClaudePanelEvent::ShowCommit => {}
            _ => return false,
        }
        true
    }

    /// The agent in `agent` showed the user something: when that is a chat that fills the window, it makes room.
    pub(super) fn chats_aside(&mut self, agent: &Path, cx: &mut Context<Self>) {
        if self.is_chats(agent) && self.chats.large {
            self.chats.large = false;
            cx.notify();
        }
    }

    pub(super) fn is_chats(&self, dir: &Path) -> bool {
        self.chats.dir == dir
    }

    /// The button in the title bar. While the panel is hidden a dot on it says how the conversations are.
    pub(super) fn render_chats_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.views.get(&self.chats.dir).map(|view| view.claude.read(cx)).filter(|_| !self.chats.open);
        let name = panel.and_then(|panel| panel.active_provider()).unwrap_or(self.state.claude.provider).name();
        let (dot, says) = match () {
            _ if panel.is_some_and(|panel| panel.waits_for_user()) => (Some(theme::amber_text()), format!("Quick question: {name} needs your answer")),
            _ if !self.chats.open && self.unread.contains(&self.chats.dir) => (Some(theme::green_text()), "Quick question: your answer is ready".to_string()),
            _ if panel.is_some_and(|panel| panel.is_running()) => (Some(theme::hsla(crate::branch_popup::PULL_BLUE)), format!("Quick question: {name} is working")),
            _ => (None, "Quick question".to_string()),
        };
        let key = keys::hint("new-chat", cx);
        let about = if key.is_empty() || dot.is_some() { says.clone() } else { format!("{says} ({key})") };
        ui::clickable("toggle-chats")
            .aria_label(says)
            .aria_expanded(self.chats.open)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(theme::tool_size())
            .rounded(theme::radius())
            .cursor_pointer()
            .when(self.chats.open, |button| button.bg(theme::switcher_bg()))
            .hover(|s| s.bg(theme::raised()))
            .child(ui::glyph(assets::ICON_ASK, theme::tool_icon(), theme::text_soft()))
            .children(dot.map(|colour| div().absolute().top(px(2.)).right(px(2.)).size(px(7.)).rounded_full().bg(colour)))
            .when(!self.chats.open, |button| button.explain(about))
            .on_click(cx.listener(|this, _, window, cx| {
                if this.chats.open {
                    this.close_chats(window, cx);
                } else {
                    this.open_chats(false, window, cx);
                }
            }))
    }

    pub(super) fn render_chats(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let view = self.views.get(&self.chats.dir).filter(|_| self.chats.open)?;
        let large = self.chats.large;
        view.claude.update(cx, |panel, cx| panel.set_layout(large, Beside::default(), cx));
        let size = window.viewport_size();
        let (top, gap) = (theme::title_bar_height(), theme::gap());
        let (width, height) = if large {
            (size.width - theme::rail_width() - gap * 3., size.height - top - gap)
        } else {
            // only the prompt, until there is something to read
            let height = if view.claude.read(cx).started() { px(640.) } else { px(250.) };
            (px(460.).min(size.width - gap * 2.), height.min(size.height - top - gap * 2.))
        };
        let panel = div()
            .id("chats")
            .track_focus(&self.chats.focus)
            .size_full()
            .rounded(theme::radius_panel())
            .border_1()
            .border_color(theme::border_popover())
            .bg(theme::panel())
            .shadow_lg()
            .overflow_hidden()
            // what is open in it (a popover, the completion of a word) takes Escape first
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.close_chats(window, cx)))
            .child(view.claude.clone());
        let place = div().absolute().top(top).right(gap).w(width).h(height).occlude();
        // a click beside it closes it and still does what it was for; not one in the title bar, where its button is
        let beside = div().absolute().top(top).left_0().right_0().bottom_0().on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_chats(window, cx)));
        Some(div().absolute().inset_0().child(beside).child(place.child(ui::pop_in("chats-pop", div().size_full().child(panel)))))
    }
}
