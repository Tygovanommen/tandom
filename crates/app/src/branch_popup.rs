//! The Git branches popup of the title bar, modelled on PhpStorm's: a search field, the main
//! actions (Update Project, Commit, Push, New Branch, Fetch), then per repo its local and remote
//! branches. A branch opens a submenu to its right: Checkout, New Branch from, Compare with
//! current, Merge into current, Rebase current onto, Delete.
//!
//! Keyboard: type to filter, Up/Down to move, Enter or Right to open a branch's submenu, Enter
//! to run, Left or Escape to go back. The popup only says what was chosen
//! ([`BranchPopupEvent::Action`]); the shell runs it.

use std::rc::Rc;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::{self, BranchOverview};

use crate::file_tree::RepoRoot;
use crate::{assets, theme, ui};

/// What the user chose in the popup.
#[derive(Debug, Clone, PartialEq)]
pub enum VcsAction {
    UpdateProject,
    Commit,
    Push,
    NewBranch,
    Fetch,
    /// `branch` is a local name or a remote one (`origin/x`).
    Checkout { repo: RepoRoot, branch: String },
    NewBranchFrom { repo: RepoRoot, start: String },
    Compare { repo: RepoRoot, branch: String },
    Merge { repo: RepoRoot, branch: String },
    Rebase { repo: RepoRoot, branch: String },
    Delete { repo: RepoRoot, branch: String },
}

pub enum BranchPopupEvent {
    Action(VcsAction),
    Close,
}

const ROW: Pixels = px(28.);
const HEADER: Pixels = px(24.);
const WIDTH: Pixels = px(360.);
/// Room above the list: the search field and the popup's padding.
const LIST_TOP: Pixels = px(48.);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Top {
    Update,
    Commit,
    Push,
    NewBranch,
    Fetch,
}

impl Top {
    const ALL: [Top; 5] = [Top::Update, Top::Commit, Top::Push, Top::NewBranch, Top::Fetch];

    fn label(self) -> &'static str {
        match self {
            Top::Update => "Update Project…",
            Top::Commit => "Commit…",
            Top::Push => "Push…",
            Top::NewBranch => "New Branch…",
            Top::Fetch => "Fetch",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Top::Update => "branch-action-update",
            Top::Commit => "branch-action-commit",
            Top::Push => "branch-action-push",
            Top::NewBranch => "branch-action-new-branch",
            Top::Fetch => "branch-action-fetch",
        }
    }

    fn action(self) -> VcsAction {
        match self {
            Top::Update => VcsAction::UpdateProject,
            Top::Commit => VcsAction::Commit,
            Top::Push => VcsAction::Push,
            Top::NewBranch => VcsAction::NewBranch,
            Top::Fetch => VcsAction::Fetch,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Item {
    Top(Top),
    Header(String),
    Branch { repo: usize, name: String, remote: bool, current: bool, ahead: u32, behind: u32 },
    Note(String),
}

impl Item {
    fn selectable(&self) -> bool {
        matches!(self, Item::Top(_) | Item::Branch { .. })
    }

    fn height(&self) -> Pixels {
        match self {
            Item::Header(_) => HEADER,
            _ => ROW,
        }
    }
}

/// One entry of a branch's submenu.
#[derive(Debug, Clone, PartialEq)]
struct SubItem {
    id: &'static str,
    label: String,
    action: VcsAction,
    danger: bool,
}

pub struct BranchPopup {
    repos: Vec<RepoRoot>,
    /// Per repo: `None` while reading, then the branches or why they could not be read.
    branches: Vec<Option<Result<BranchOverview, String>>>,
    shortcuts: [String; 3],
    search: Entity<InputState>,
    items: Rc<Vec<Item>>,
    selected: Option<usize>,
    /// The branch item whose submenu is open, and the selected entry in it.
    submenu: Option<(usize, usize)>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BranchPopupEvent> for BranchPopup {}

impl BranchPopup {
    /// `shortcuts`: the keys of Update Project, Commit and Push, as shown in hints.
    pub fn new(repos: Vec<RepoRoot>, shortcuts: [String; 3], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search for branches and actions"));
        let subscriptions = vec![cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| match event {
            InputEvent::Change => {
                this.submenu = None;
                this.rebuild(cx);
                this.selected = this.first_selectable(0, true);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.confirm(cx),
            _ => {}
        })];
        let count = repos.len();
        let mut this = BranchPopup {
            repos,
            branches: vec![None; count],
            shortcuts,
            search,
            items: Rc::new(Vec::new()),
            selected: None,
            submenu: None,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this.selected = this.first_selectable(0, true);
        this.load(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    fn load(&self, cx: &mut Context<Self>) {
        let dirs: Vec<_> = self.repos.iter().map(|r| r.dir.clone()).collect();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    dirs.iter().map(|dir| api::git_branch_overview(dir).map_err(|e| e.message)).collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                this.branches = read.into_iter().map(Some).collect();
                let keep = this.selected.and_then(|ix| this.items.get(ix).cloned());
                this.rebuild(cx);
                this.selected = keep.and_then(|item| this.items.iter().position(|i| *i == item)).or_else(|| this.first_selectable(0, true));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &App) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let matches = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        let mut items: Vec<Item> = Top::ALL.iter().filter(|t| matches(t.label())).map(|t| Item::Top(*t)).collect();
        let multi = self.repos.len() > 1;
        for (ix, repo) in self.repos.iter().enumerate() {
            let mut section = Vec::new();
            match self.branches.get(ix).cloned().flatten() {
                None => section.push(Item::Note("Reading branches…".into())),
                Some(Err(message)) => section.push(Item::Note(message)),
                Some(Ok(overview)) => {
                    let current = overview.current.clone();
                    let local: Vec<Item> = overview
                        .local
                        .iter()
                        .filter(|b| matches(&b.name))
                        .map(|b| Item::Branch {
                            repo: ix,
                            name: b.name.clone(),
                            remote: false,
                            current: current.as_deref() == Some(b.name.as_str()),
                            ahead: b.ahead,
                            behind: b.behind,
                        })
                        .collect();
                    let remote: Vec<Item> = overview
                        .remote
                        .iter()
                        .filter(|b| matches(b))
                        .map(|b| Item::Branch { repo: ix, name: b.clone(), remote: true, current: false, ahead: 0, behind: 0 })
                        .collect();
                    if !local.is_empty() {
                        section.push(Item::Header(if multi { format!("{} · Local", repo.name) } else { "Local".into() }));
                        section.extend(local);
                    }
                    if !remote.is_empty() {
                        section.push(Item::Header(if multi { format!("{} · Remote", repo.name) } else { "Remote".into() }));
                        section.extend(remote);
                    }
                }
            }
            items.extend(section);
        }
        self.items = Rc::new(items);
    }

    fn first_selectable(&self, from: usize, down: bool) -> Option<usize> {
        if down {
            (from..self.items.len()).find(|ix| self.items[*ix].selectable())
        } else {
            (0..=from.min(self.items.len().saturating_sub(1))).rev().find(|ix| self.items[*ix].selectable())
        }
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some((item, sub)) = self.submenu {
            let count = self.sub_items(item).len();
            if count > 0 {
                let next = if down { (sub + 1) % count } else { (sub + count - 1) % count };
                self.submenu = Some((item, next));
            }
            cx.notify();
            return;
        }
        let next = match self.selected {
            None => self.first_selectable(0, true),
            Some(ix) if down => self.first_selectable(ix + 1, true).or(Some(ix)),
            Some(ix) if ix == 0 => Some(ix),
            Some(ix) => self.first_selectable(ix - 1, false).or(Some(ix)),
        };
        self.selected = next;
        if let Some(ix) = next {
            self.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn sub_items(&self, item: usize) -> Vec<SubItem> {
        let Some(Item::Branch { repo, name, remote, current, .. }) = self.items.get(item).cloned() else {
            return Vec::new();
        };
        let Some(root) = self.repos.get(repo).cloned() else {
            return Vec::new();
        };
        let head = self
            .branches
            .get(repo)
            .cloned()
            .flatten()
            .and_then(|r| r.ok())
            .and_then(|o| o.current)
            .unwrap_or_else(|| "HEAD".into());
        let sub = |id: &'static str, label: String, action: VcsAction| SubItem { id, label, action, danger: false };
        let mut out = Vec::new();
        if !current {
            out.push(sub("branch-sub-checkout", "Checkout".into(), VcsAction::Checkout { repo: root.clone(), branch: name.clone() }));
        }
        out.push(sub(
            "branch-sub-new-from",
            format!("New Branch from '{name}'…"),
            VcsAction::NewBranchFrom { repo: root.clone(), start: name.clone() },
        ));
        if !current {
            out.push(sub("branch-sub-compare", format!("Compare with '{head}'"), VcsAction::Compare { repo: root.clone(), branch: name.clone() }));
            out.push(sub("branch-sub-merge", format!("Merge '{name}' into '{head}'"), VcsAction::Merge { repo: root.clone(), branch: name.clone() }));
            out.push(sub("branch-sub-rebase", format!("Rebase '{head}' onto '{name}'"), VcsAction::Rebase { repo: root.clone(), branch: name.clone() }));
        }
        if !current && !remote {
            out.push(SubItem { id: "branch-sub-delete", label: "Delete…".into(), action: VcsAction::Delete { repo: root, branch: name }, danger: true });
        }
        out
    }

    fn open_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        match self.selected {
            Some(ix) if matches!(self.items.get(ix), Some(Item::Branch { .. })) => {
                self.submenu = Some((ix, 0));
                cx.notify();
                true
            }
            _ => false,
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some((item, sub)) = self.submenu {
            if let Some(entry) = self.sub_items(item).get(sub) {
                cx.emit(BranchPopupEvent::Action(entry.action.clone()));
            }
            return;
        }
        match self.selected.and_then(|ix| self.items.get(ix).cloned()) {
            Some(Item::Top(top)) => cx.emit(BranchPopupEvent::Action(top.action())),
            Some(Item::Branch { .. }) => {
                self.open_submenu(cx);
            }
            _ => {}
        }
    }

    fn click_item(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        match self.items.get(ix).cloned() {
            Some(Item::Top(top)) => cx.emit(BranchPopupEvent::Action(top.action())),
            Some(Item::Branch { .. }) => {
                if self.submenu.map(|(item, _)| item) == Some(ix) {
                    self.submenu = None;
                    cx.notify();
                } else {
                    self.open_submenu(cx);
                }
            }
            _ => {}
        }
    }

    /// Where the submenu of `item` starts, from the top of the popup.
    fn submenu_top(&self, item: usize) -> Pixels {
        let above: Pixels = self.items.iter().take(item).map(Item::height).fold(px(0.), |a, b| a + b);
        LIST_TOP + above + self.scroll.offset().y - px(6.)
    }

    fn render_item(&self, ix: usize, item: &Item, accent: Hsla, mono: SharedString, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected == Some(ix);
        let open = self.submenu.map(|(i, _)| i) == Some(ix);
        match item {
            Item::Header(text) => div()
                .h(HEADER)
                .flex()
                .items_end()
                .px(px(8.))
                .pb(px(3.))
                .text_size(theme::FONT_TINY)
                .text_color(theme::muted())
                .child(text.clone())
                .into_any_element(),
            Item::Note(text) => div().h(ROW).flex().items_center().px(px(8.)).text_size(theme::FONT_SMALL).text_color(theme::muted()).child(text.clone()).into_any_element(),
            Item::Top(top) => {
                let top = *top;
                let (icon, colour) = match top {
                    Top::Update => (assets::ICON_PULL, theme::hsla(PULL_BLUE)),
                    Top::Commit => (assets::ICON_CHECK, theme::green_text()),
                    Top::Push => (assets::ICON_PUSH, theme::green_text()),
                    Top::NewBranch => (assets::ICON_PLUS, theme::text_soft()),
                    Top::Fetch => (assets::ICON_ARROW_DOWN, theme::text_soft()),
                };
                let hint = match top {
                    Top::Update => self.shortcuts[0].clone(),
                    Top::Commit => self.shortcuts[1].clone(),
                    Top::Push => self.shortcuts[2].clone(),
                    _ => String::new(),
                };
                ui::menu_row(top.id(), selected)
                    .child(ui::glyph(icon, px(15.), if selected { theme::white() } else { colour }))
                    .child(div().flex_1().child(top.label()))
                    .child(ui::menu_hint(hint))
                    .on_click(cx.listener(move |this, _, _, cx| this.click_item(ix, cx)))
                    .into_any_element()
            }
            Item::Branch { name, remote, current, ahead, behind, .. } => {
                let icon = if *remote { assets::ICON_GIT_BRANCH } else { assets::ICON_BRANCH };
                let icon_colour = if *current { accent } else { theme::muted() };
                ui::menu_row(ui::eid("branch-row", ix), selected || open)
                    .child(ui::glyph(icon, px(14.), if selected || open { theme::white() } else { icon_colour }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono)
                            .text_size(theme::FONT_SMALL)
                            .when(*current, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(name.clone()),
                    )
                    .when(*current, |row| row.child(ui::menu_hint("current")))
                    .when(*behind > 0, |row| row.child(div().flex_none().text_size(theme::FONT_TINY).text_color(theme::hsla(PULL_BLUE)).child(format!("↓{behind}"))))
                    .when(*ahead > 0, |row| row.child(div().flex_none().text_size(theme::FONT_TINY).text_color(theme::green_text()).child(format!("↑{ahead}"))))
                    .child(ui::glyph(assets::ICON_CHEVRON_RIGHT, theme::CHEVRON_SIZE, theme::muted()))
                    .on_click(cx.listener(move |this, _, _, cx| this.click_item(ix, cx)))
                    .into_any_element()
            }
        }
    }

    fn render_submenu(&self, item: usize, sub: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.sub_items(item);
        let rows = entries.into_iter().enumerate().map(|(ix, entry)| {
            let action = entry.action.clone();
            ui::menu_row(entry.id, ix == sub)
                .when(entry.danger && ix != sub, |row| row.text_color(theme::red_text()))
                .child(ui::glyph(
                    match entry.id {
                        "branch-sub-checkout" => assets::ICON_BRANCH,
                        "branch-sub-new-from" => assets::ICON_PLUS,
                        "branch-sub-compare" => assets::ICON_DIFF,
                        "branch-sub-merge" => assets::ICON_MERGE,
                        "branch-sub-rebase" => assets::ICON_GIT_BRANCH,
                        _ => assets::ICON_TRASH,
                    },
                    px(14.),
                    if ix == sub { theme::white() } else if entry.danger { theme::red_text() } else { theme::muted() },
                ))
                .child(div().flex_1().min_w_0().truncate().child(entry.label))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(BranchPopupEvent::Action(action.clone()))))
        });
        div().ml(px(-4.)).mt(self.submenu_top(item).max(px(0.))).child(ui::popup().id("branch-submenu").w(px(300.)).children(rows))
    }
}

/// PhpStorm's blue of "Update Project" and incoming commits.
pub const PULL_BLUE: u32 = 0x5c9df0;

impl Render for BranchPopup {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let items = self.items.clone();
        let rows: Vec<AnyElement> = items.iter().enumerate().map(|(ix, item)| self.render_item(ix, item, accent, mono.clone(), cx)).collect();
        let list = div().id("branch-popup-list").flex().flex_col().max_h(px(460.)).overflow_y_scroll().track_scroll(&self.scroll).children(rows);
        // The submenu sits next to the popup in the same row, so a click on it is a click
        // inside the popup's element (the shell closes the popup on a click outside).
        div()
            .flex()
            .items_start()
            .child(
                ui::popup()
                    .id("branch-popup")
                    .w(WIDTH)
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        this.move_selection(false, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        this.move_selection(true, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveRight, _, cx| {
                        if this.submenu.is_none() && this.open_submenu(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                        if this.submenu.take().is_some() {
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                        if this.submenu.take().is_some() {
                            cx.notify();
                        } else {
                            cx.emit(BranchPopupEvent::Close);
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(px(30.))
                            .px(px(8.))
                            .mb(px(6.))
                            .rounded(theme::RADIUS)
                            .bg(theme::input_bg())
                            .border_1()
                            .border_color(theme::border_input())
                            .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                            .child(div().flex_1().min_w_0().child(Input::new(&self.search).id("branch-search").appearance(false).bordered(false).focus_bordered(false))),
                    )
                    .child(list),
            )
            .when_some(self.submenu, |el, (item, sub)| el.child(self.render_submenu(item, sub, cx)))
    }
}
