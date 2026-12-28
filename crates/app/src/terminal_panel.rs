//! The terminal panel of one ticket: a row of terminal tabs over the active terminal, like
//! PhpStorm's Terminal tool window. Each tab is a shell of its own; all of them keep running
//! while another ticket is shown, and stop when their tab closes or the ticket is closed.
//!
//! Opening the panel starts one shell per repo of the ticket, already in that repo's folder and
//! named after it, so there is never a need to `cd` into a repo first.

use std::path::{Path, PathBuf};

use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::access::Explained as _;
use crate::editor_pane::CloseWhich;
use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::terminal_view::{CloseTerminalTab, NewTerminalTab, TerminalView, TerminalViewEvent};
use crate::{assets, keys, theme, ui};

pub enum TerminalPanelEvent {
    /// The hide button, or the last tab closed: the shell hides the panel.
    Hide,
    /// A web address was Cmd+clicked in a terminal.
    OpenLink(String),
    /// "Add to Claude": attach this text of the tab `label` (started in `dir`) to the Claude
    /// input. `selection`: it is what the user selected, not the latest output.
    AddToClaude { label: String, dir: PathBuf, text: String, selection: bool },
}

struct TerminalTab {
    view: Entity<TerminalView>,
    label: SharedString,
    /// The folder the shell started in, and the name a sibling started from `+` builds on:
    /// the repo's name, or "Local" for the ticket folder.
    dir: PathBuf,
    base: String,
    /// The command an agent started this tab for (`terminal_run`).
    agent_command: Option<String>,
    _subscription: Subscription,
}

pub struct TerminalPanel {
    /// Where a tab starts when the ticket has no repos (the ticket folder).
    cwd: PathBuf,
    /// The ticket's repos: opening the panel starts a shell in each.
    repos: Vec<RepoRoot>,
    tabs: Vec<TerminalTab>,
    active: usize,
    tab_scroll: ScrollHandle,
    /// The right-click menu of a tab: its terminal (a tab can go while the menu is open), and where.
    tab_menu: Option<(EntityId, Point<Pixels>)>,
}

impl EventEmitter<TerminalPanelEvent> for TerminalPanel {}

impl ui::MenuOwner for TerminalPanel {
    fn close_menu(&mut self) {
        self.tab_menu = None;
    }
}

impl TerminalPanel {
    pub fn new(cwd: PathBuf, repos: Vec<RepoRoot>) -> Self {
        TerminalPanel { cwd, repos, tabs: Vec::new(), active: 0, tab_scroll: ScrollHandle::new(), tab_menu: None }
    }

    /// The ticket's repos changed. Shells already running stay; the next opening uses the new list.
    pub fn set_repos(&mut self, repos: Vec<RepoRoot>) {
        self.repos = repos;
    }

    /// When no shell runs: one per repo, each in its repo's folder, the first one shown.
    /// A ticket without repos gets one shell in the ticket folder.
    pub fn ensure_tab(&mut self, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            return;
        }
        let repos: Vec<RepoRoot> = self.repos.iter().filter(|repo| repo.dir.is_dir()).cloned().collect();
        if repos.is_empty() {
            self.new_tab(None, None, cx);
        } else {
            for repo in repos {
                self.new_tab(Some(repo.dir), Some(repo.name), cx);
            }
        }
        self.active = 0;
    }

    /// Opens a new shell in `cwd` (the ticket folder when `None`) and shows it. Its tab is named
    /// `label` ("Local" when `None`), with a number added when a tab of that name is open.
    pub fn new_tab(&mut self, cwd: Option<PathBuf>, label: Option<String>, cx: &mut Context<Self>) -> Entity<TerminalView> {
        let cwd = cwd.filter(|dir| dir.is_dir()).unwrap_or_else(|| self.cwd.clone());
        let view = cx.new(|cx| TerminalView::new(cwd.clone(), cx));
        let base = label.unwrap_or_else(|| "Local".into());
        let label = unique_label(&base, self.tabs.iter().map(|tab| tab.label.as_ref()));
        let subscription = cx.subscribe(&view, |this, view, event: &TerminalViewEvent, cx| match event {
            // A shell that ended (`exit`, Ctrl+D) closes its tab, unless it failed right away:
            // then its tab stays to show what went wrong.
            TerminalViewEvent::Exited { quick_failure: false } => {
                if let Some(ix) = this.tabs.iter().position(|tab| tab.view == view) {
                    this.remove(ix, cx);
                }
            }
            TerminalViewEvent::Exited { quick_failure: true } => {}
            TerminalViewEvent::OpenLink(url) => cx.emit(TerminalPanelEvent::OpenLink(url.clone())),
            TerminalViewEvent::AddToClaude(text) => {
                if let Some(tab) = this.tabs.iter().find(|tab| tab.view == view) {
                    cx.emit(TerminalPanelEvent::AddToClaude { label: tab.label.to_string(), dir: tab.dir.clone(), text: text.clone(), selection: true });
                }
            }
        });
        self.tabs.push(TerminalTab { view: view.clone(), label: label.into(), dir: cwd, base, agent_command: None, _subscription: subscription });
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

    /// Runs the commands of a file in folder `cwd` (a README's Run button) in the terminal of
    /// the repo holding that folder: its tab when that shell waits at its prompt, else a new tab
    /// for the repo, so a running dev server or editor is never typed into. A folder below the
    /// repo root gets a `cd` first. A folder outside every repo gets a tab of its own, `label`.
    pub fn run_in_repo(&mut self, cwd: &Path, label: String, commands: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = repo_of(&self.repos, cwd).cloned() else {
            self.run(cwd, label, commands, window, cx);
            return;
        };
        self.ensure_tab(cx);
        let commands = if cwd == repo.dir { commands } else { format!("cd {}\n{commands}", shell_quote(cwd)) };
        let reusable = |tab: &TerminalTab| tab.dir == repo.dir && tab.view.read(cx).takes_commands();
        let ix = match self.tabs.get(self.active).filter(|tab| reusable(tab)) {
            Some(_) => Some(self.active),
            None => self.tabs.iter().position(reusable),
        };
        let view = match ix {
            Some(ix) => {
                self.active = ix;
                cx.notify();
                self.tabs[ix].view.clone()
            }
            None => self.new_tab(Some(repo.dir.clone()), Some(repo.name.clone()), cx),
        };
        view.update(cx, |view, cx| {
            view.run_when_ready(commands, cx);
            view.focus(window, cx);
        });
    }

    /// The terminal of the tab shown.
    pub fn shown(&self) -> Option<Entity<TerminalView>> {
        self.tabs.get(self.active).map(|tab| tab.view.clone())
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
            cx.emit(TerminalPanelEvent::Hide);
        }
        cx.notify();
    }

    /// Closes several tabs at once, seen from the right-clicked tab `anchor`, which takes over
    /// when the tab shown is among the closed ones. Closing all of them hides the panel.
    fn close_tabs(&mut self, which: CloseWhich, anchor: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.position(anchor) else {
            return;
        };
        let shown = self.tabs.get(self.active).map(|tab| tab.view.entity_id());
        let mut ix = 0;
        // Dropping the views hangs up their shells, as in `remove`.
        self.tabs.retain(|_| {
            ix += 1;
            !which.closes(ix - 1, pos)
        });
        self.active = shown.and_then(|id| self.position(id)).or_else(|| self.position(anchor)).unwrap_or(0);
        if self.tabs.is_empty() {
            cx.emit(TerminalPanelEvent::Hide);
        } else {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// Where the tab with terminal `id` is.
    fn position(&self, id: EntityId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.view.entity_id() == id)
    }

    /// The right-click menu of a tab: the close variants, as on the editor's tabs.
    fn render_tab_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (id, at) = self.tab_menu?;
        let pos = self.position(id)?;
        let mut rows = vec![ui::menu_item(
            "terminal-tab-menu-close",
            "Close Tab",
            keys::hint("terminal-close-tab", cx),
            cx,
            Box::new(move |this: &mut Self, window, cx| {
                if let Some(ix) = this.position(id) {
                    this.close(ix, window, cx);
                }
            }),
        )];
        for (row, label, which) in [
            ("terminal-tab-menu-close-others", "Close Other Tabs", CloseWhich::Others),
            ("terminal-tab-menu-close-left", "Close Tabs to the Left", CloseWhich::Left),
            ("terminal-tab-menu-close-right", "Close Tabs to the Right", CloseWhich::Right),
            ("terminal-tab-menu-close-all", "Close All Tabs", CloseWhich::All),
        ] {
            rows.push(if (0..self.tabs.len()).any(|ix| which.closes(ix, pos)) {
                ui::menu_item(row, label, "", cx, Box::new(move |this: &mut Self, window, cx| this.close_tabs(which, id, window, cx)))
            } else {
                ui::menu_item_disabled(row, label, "")
            });
        }
        Some(ui::context_menu(at, 1, ui::menu_popup(px(240.), cx).id("terminal-tab-menu").children(rows)))
    }

    /// The names of the tabs in which a command runs: quitting stops it.
    pub fn busy_tabs(&self, cx: &App) -> Vec<SharedString> {
        self.tabs.iter().filter(|tab| tab.view.read(cx).busy()).map(|tab| tab.label.clone()).collect()
    }

    /// Runs `command` in a tab of its own in `dir`, for the agent's `terminal_run`: the tab's
    /// name, its terminal, and whether it took the place of the one an earlier run of the same command
    /// ended in. Never a tab of the user's, where something may be typed at the prompt. The
    /// focus stays where it is, and so does the tab shown while the user types in it.
    pub fn agent_run(&mut self, dir: &Path, command: &str, window: &Window, cx: &mut Context<Self>) -> Result<(String, Entity<TerminalView>, bool), String> {
        let earlier = self.tabs.iter().find(|tab| tab.dir == dir && tab.agent_command.as_deref() == Some(command));
        if let Some(tab) = earlier.filter(|tab| tab.view.read(cx).busy()) {
            return Err(format!(
                "This command already runs in the terminal tab \"{}\". terminal_read shows its output; to restart it, use terminal_stop first.",
                tab.label
            ));
        }
        let earlier = earlier.map(|tab| tab.view.clone());
        self.ensure_tab(cx);
        let typing_in = self.is_focused(window, cx).then(|| self.tabs.get(self.active).map(|tab| tab.view.clone())).flatten();
        // removed after the new one is there: closing the last tab hides the panel
        let place = earlier.as_ref().and_then(|view| self.tabs.iter().position(|tab| tab.view == *view));
        if let Some(ix) = place {
            // its name is free for the new one
            self.tabs[ix].label = SharedString::default();
        }
        let view = self.new_tab(Some(dir.to_path_buf()), Some(command_label(command)), cx);
        let mut tab = self.tabs.pop().expect("just added");
        tab.agent_command = Some(command.to_string());
        let label = tab.label.to_string();
        match place {
            Some(ix) => self.tabs[ix] = tab,
            None => self.tabs.push(tab),
        }
        let show = typing_in.filter(|typing| Some(typing) != earlier.as_ref()).unwrap_or_else(|| view.clone());
        self.active = self.tabs.iter().position(|tab| tab.view == show).unwrap_or(0);
        view.update(cx, |view, cx| view.run_when_ready(command.to_string(), cx));
        cx.notify();
        Ok((label, view, place.is_some()))
    }

    /// The tabs, for the agent's `terminal_tabs`: name, folder, whether a command runs in it,
    /// and whether it is the tab shown.
    pub fn agent_tabs(&self, cx: &App) -> Vec<(String, PathBuf, bool, bool)> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| (tab.label.to_string(), tab.dir.clone(), tab.view.read(cx).busy(), ix == self.active))
            .collect()
    }

    /// The tab `which` (its name, or its number from 1), else the tab shown: its name and terminal.
    pub fn agent_find(&self, which: Option<&str>) -> Result<(String, Entity<TerminalView>), String> {
        if self.tabs.is_empty() {
            return Err("No terminal tab is open in this worktree.".into());
        }
        let ix = match which.map(str::trim).filter(|w| !w.is_empty()) {
            None => self.active.min(self.tabs.len() - 1),
            Some(which) => self
                .tabs
                .iter()
                .position(|tab| tab.label.as_ref() == which)
                .or_else(|| self.tabs.iter().position(|tab| tab.label.eq_ignore_ascii_case(which)))
                .or_else(|| which.parse::<usize>().ok().filter(|n| (1..=self.tabs.len()).contains(n)).map(|n| n - 1))
                .ok_or_else(|| {
                    let names: Vec<String> = self.tabs.iter().map(|tab| format!("\"{}\"", tab.label)).collect();
                    format!("There is no terminal tab \"{which}\". The tabs: {}.", names.join(", "))
                })?,
        };
        Ok((self.tabs[ix].label.to_string(), self.tabs[ix].view.clone()))
    }

    /// The last `lines` lines of tab `which` (see [`Self::agent_find`]), for the agent's
    /// `terminal_read`: the tab's name and the text.
    pub fn agent_read(&self, which: Option<&str>, lines: usize, cx: &App) -> Result<(String, String), String> {
        let (label, view) = self.agent_find(which)?;
        let text = view.read(cx).recent_text(lines).ok_or_else(|| format!("The terminal tab \"{label}\" has no shell."))?;
        Ok((label, text))
    }

    /// "Add to Claude" in the header's menu: the selection of the shown tab, else its latest output.
    fn add_to_claude(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if let Some((text, selection)) = tab.view.read(cx).capture() {
            cx.emit(TerminalPanelEvent::AddToClaude { label: tab.label.to_string(), dir: tab.dir.clone(), text, selection });
        }
    }

    fn close_active(&mut self, _: &CloseTerminalTab, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active;
        self.close(active, window, cx);
    }

    /// `+` (and its shortcut): another shell in the folder of the tab shown, so a second shell
    /// for a repo needs no `cd` either.
    fn new_tab_action(&mut self, _: &NewTerminalTab, window: &mut Window, cx: &mut Context<Self>) {
        let (dir, base) = match self.tabs.get(self.active) {
            Some(tab) => (Some(tab.dir.clone()), Some(tab.base.clone())),
            None => match self.repos.iter().find(|repo| repo.dir.is_dir()) {
                Some(repo) => (Some(repo.dir.clone()), Some(repo.name.clone())),
                None => (None, None),
            },
        };
        self.new_tab(dir, base, cx);
        self.focus_active(window, cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            let active = ix == self.active;
            let id = tab.view.entity_id();
            ui::clickable(ui::eid("terminal-tab", ix))
                .tab(tab.label.clone(), active)
                .group("terminal-tab")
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
                .child(div().max_w(px(220.)).truncate().child(tab.label.clone()))
                .child(
                    ui::clickable(ui::eid("close-terminal-tab", ix))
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
                            close.absolute().right(px(8.)).bg(theme::panel()).invisible().group_hover("terminal-tab", |s| s.visible())
                        })
                        .hover(|s| s.bg(theme::border_input()))
                        .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close(ix, window, cx);
                        })),
                )
                .when(active, |el| el.child(div().absolute().left(px(8.)).right(px(8.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.tab_menu = Some((id, event.position));
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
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
                    .child(ui::glyph(assets::ICON_TERMINAL, px(14.), theme::muted()))
                    .child("Terminal"),
            )
            .child(
                div()
                    .id("terminal-tabs")
                    .role(Role::TabList)
                    .aria_label("Terminals")
                    .h_full()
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
                ui::tool_button("terminal-new-tab", assets::ICON_PLUS)
                    .aria_label("New terminal")
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab_action(&NewTerminalTab, window, cx))),
            )
            .child(div().flex_1())
            .when(!self.tabs.is_empty(), |header| {
                let view = cx.entity();
                header.child(
                    ui::MenuTrigger(ui::tool_button("terminal-more", assets::ICON_MORE).opens_popover().explain("More"))
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                            menu.item(
                                PopupMenuItem::new("Add the selection or latest output to Claude")
                                    .icon(Icon::empty().path(assets::ICON_ADD_TO_CLAUDE))
                                    .on_click(window.listener_for(&view, |this: &mut TerminalPanel, _, _, cx| this.add_to_claude(cx))),
                            )
                        }),
                )
            })
            .child(ui::tool_button("terminal-hide", assets::ICON_MINUS).aria_label("Hide the terminal").on_click(cx.listener(|_, _, _, cx| cx.emit(TerminalPanelEvent::Hide))))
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
            .children(self.render_tab_menu(cx))
    }
}

/// What "Add to Claude" hands over for terminal text: the name of the attachment and the text
/// with a line on where it comes from.
pub fn capture_text(label: &str, dir: &Path, text: &str, selection: bool) -> (String, String) {
    let what = if selection { "Text selected in" } else { "The latest output of" };
    let text = format!("{what} the terminal tab \"{label}\" (started in {}), in Tandom.\n\n{}\n", dir.display(), text.trim_end());
    (format!("Terminal {label}.log"), text)
}

/// The repo holding `dir`: the deepest root it is in.
fn repo_of<'a>(repos: &'a [RepoRoot], dir: &Path) -> Option<&'a RepoRoot> {
    repos.iter().filter(|repo| dir.starts_with(&repo.dir)).max_by_key(|repo| repo.dir.components().count())
}

/// `path` as one shell word: single-quoted, with `'` written as `'\''`.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// The name of a tab an agent runs `command` in: its first line, shortened.
fn command_label(command: &str) -> String {
    const MAX: usize = 32;
    let line = command.trim().lines().next().unwrap_or_default().trim();
    if line.chars().count() <= MAX {
        return line.to_string();
    }
    format!("{}…", line.chars().take(MAX - 1).collect::<String>().trim_end())
}

/// `base` when no tab is named that, else `base 2`, `base 3`, ... (the first one free).
fn unique_label<'a>(base: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    if !taken.clone().any(|label| label == base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} {n}")).find(|label| !taken.clone().any(|t| t == label)).unwrap()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{capture_text, command_label, repo_of, shell_quote, unique_label};
    use crate::editor_pane::CloseWhich;
    use crate::file_tree::RepoRoot;

    #[test]
    fn close_rows_pick_tabs_around_the_clicked_one() {
        let closed = |which: CloseWhich, anchor| (0..4).filter(|ix| which.closes(*ix, anchor)).collect::<Vec<_>>();
        assert_eq!(closed(CloseWhich::Others, 1), [0, 2, 3]);
        assert_eq!(closed(CloseWhich::Left, 1), [0]);
        assert_eq!(closed(CloseWhich::Right, 1), [2, 3]);
        assert_eq!(closed(CloseWhich::All, 1), [0, 1, 2, 3]);
        assert!(closed(CloseWhich::Left, 0).is_empty() && closed(CloseWhich::Right, 3).is_empty());
    }

    fn root(name: &str, dir: &str) -> RepoRoot {
        RepoRoot { name: name.into(), dir: PathBuf::from(dir) }
    }

    #[test]
    fn a_folder_belongs_to_the_deepest_repo_holding_it() {
        let repos = [root("main", "/ws/main"), root("api", "/ws/t-1/api"), root("web", "/ws/t-1/web")];
        assert_eq!(repo_of(&repos, Path::new("/ws/t-1/api")).map(|r| r.name.as_str()), Some("api"));
        assert_eq!(repo_of(&repos, Path::new("/ws/t-1/web/docs")).map(|r| r.name.as_str()), Some("web"));
        assert_eq!(repo_of(&repos, Path::new("/ws/t-1/apiary")).map(|r| r.name.as_str()), None);
        assert_eq!(repo_of(&repos, Path::new("/ws/t-1")).map(|r| r.name.as_str()), None);
        let nested = [root("outer", "/ws/main"), root("inner", "/ws/main/inner")];
        assert_eq!(repo_of(&nested, Path::new("/ws/main/inner/x")).map(|r| r.name.as_str()), Some("inner"));
    }

    #[test]
    fn terminal_text_says_where_it_comes_from() {
        let (name, text) = capture_text("backend (2)", Path::new("/p/acme/T-1/backend"), "$ npm test\nFAIL\n\n", false);
        assert_eq!(name, "Terminal backend (2).log");
        assert_eq!(text, "The latest output of the terminal tab \"backend (2)\" (started in /p/acme/T-1/backend), in Tandom.\n\n$ npm test\nFAIL\n");
        assert!(capture_text("Local", Path::new("/p"), "FAIL", true).1.starts_with("Text selected in the terminal tab \"Local\""));
    }

    #[test]
    fn paths_are_quoted_for_the_shell() {
        assert_eq!(shell_quote(Path::new("/a b/c")), "'/a b/c'");
        assert_eq!(shell_quote(Path::new("/it's")), r"'/it'\''s'");
    }

    #[test]
    fn an_agents_tab_is_named_after_its_command() {
        assert_eq!(command_label(" npm run dev \n"), "npm run dev");
        assert_eq!(command_label("cd api\nphp artisan serve"), "cd api");
        assert_eq!(command_label("php artisan serve --host=0.0.0.0 --port=8001"), "php artisan serve --host=0.0.0.…");
    }

    #[test]
    fn labels_get_the_first_free_number() {
        assert_eq!(unique_label("api", [].into_iter()), "api");
        assert_eq!(unique_label("api", ["web", "api"].into_iter()), "api 2");
        assert_eq!(unique_label("api", ["api", "api 3"].into_iter()), "api 2");
        assert_eq!(unique_label("api", ["api", "api 2"].into_iter()), "api 3");
    }
}
