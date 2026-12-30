//! The Git branches popup of the title bar, modelled on PhpStorm's (2026.3, New UI):
//!
//! - a search field ("Search for branches and actions") with the Fetch button next to it;
//! - the actions: Update Project…, Commit…, Push…, then New Branch… and Checkout Tag or
//!   Revision…;
//! - per repo the "Local" and "Remote" nodes, which open and close like folders. Remote is closed
//!   whenever the popup opens. Below them branches
//!   are a tree grouped by the parts of their names (`feature/` is a folder, remote branches sit
//!   under `origin`); folders start collapsed unless they hold the current branch, and searching
//!   opens them all. Local folders keep what was opened or closed ([`TreeState`]);
//! - a branch row: its icon (favourites have a star; a click on the icon stars or unstars it), its name,
//!   "current" for the branch that is checked out,
//!   the branch it tracks, and the commits to pull (blue) and to push (green);
//! - a branch opens a submenu to its right with PhpStorm's entries: Checkout, New Branch from,
//!   Checkout and Rebase onto, Compare with, Show Diff with Working Tree, Rebase onto, Merge
//!   into, Update, Push…, Pull into (remote branches), Rename…, Delete.
//!
//! Keyboard: type to filter, Up/Down to move, Right opens a folder or a branch's submenu, Left
//! closes it or goes to the folder above, Enter runs, Escape goes back. The popup only says what
//! was chosen ([`BranchPopupEvent::Action`]); the shell runs it. Favourites are stored in
//! [`GitPrefs`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, BranchOverview, GitPrefs};

use crate::access::{self, Explained as _};
use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::collapse::{self, Disclosure};
use crate::{assets, theme, ui};

/// What the user chose in the popup.
#[derive(Debug, Clone, PartialEq)]
pub enum VcsAction {
    UpdateProject,
    Commit,
    Push,
    NewBranch,
    Fetch,
    CheckoutRevision,
    /// `branch` is a local name or a remote one (`origin/x`).
    Checkout { repo: RepoRoot, branch: String },
    NewBranchFrom { repo: RepoRoot, start: String },
    CheckoutAndRebase { repo: RepoRoot, branch: String },
    Compare { repo: RepoRoot, branch: String },
    DiffWithWorkingTree { repo: RepoRoot, branch: String },
    Merge { repo: RepoRoot, branch: String },
    Rebase { repo: RepoRoot, branch: String },
    /// A local branch that is not checked out: fast-forward it from its upstream.
    UpdateBranch { repo: RepoRoot, branch: String },
    /// The Push dialog for a local branch that is not checked out.
    PushBranch { repo: RepoRoot, branch: String },
    /// A remote branch into the current one.
    PullInto { repo: RepoRoot, branch: String, rebase: bool },
    Rename { repo: RepoRoot, branch: String },
    Delete { repo: RepoRoot, branch: String },
}

/// Which nodes of the branch tree the user opened (`true`) or closed (`false`), over their
/// default; keyed by repo name, section and folder. The shell keeps it, so the popup opens the
/// way it was left.
pub type TreeState = Rc<RefCell<HashMap<String, bool>>>;

pub enum BranchPopupEvent {
    Action(VcsAction),
    Close,
}

fn row_height() -> Pixels { px(28.) }
/// Item numbers given to the rows of a closing folder while they fade, so their ids and clicks
/// do not clash with the items of the list.
const GHOST_ROWS: usize = 1 << 20;
fn header_height() -> Pixels { px(24.) }
/// [`ui::menu_separator`]: one pixel and 6 above and below.
fn separator_height() -> Pixels { px(13.) }
fn popup_width() -> Pixels { px(360.) }
/// Room above the list: the search field and the popup's padding.
fn list_top() -> Pixels { px(44.) }
/// The indent of one level of the branch tree.
fn indent_step() -> Pixels { px(16.) }

/// PhpStorm's blue of "Update Project" and incoming commits.
pub const PULL_BLUE: theme::Tone = theme::tone(0x5c9df0, 0x2f6fde);
/// The star of favourite branches.
const STAR_YELLOW: theme::Tone = theme::tone(0xf2c55c, 0xc98a00);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Top {
    Update,
    Commit,
    Push,
    NewBranch,
    CheckoutRevision,
}

impl Top {
    /// The two groups, with a separator between them.
    const GROUPS: [&'static [Top]; 2] = [&[Top::Update, Top::Commit, Top::Push], &[Top::NewBranch, Top::CheckoutRevision]];

    fn label(self) -> &'static str {
        match self {
            Top::Update => "Update Project…",
            Top::Commit => "Commit…",
            Top::Push => "Push…",
            Top::NewBranch => "New Branch…",
            Top::CheckoutRevision => "Checkout Tag or Revision…",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Top::Update => "branch-action-update",
            Top::Commit => "branch-action-commit",
            Top::Push => "branch-action-push",
            Top::NewBranch => "branch-action-new-branch",
            Top::CheckoutRevision => "branch-action-checkout-revision",
        }
    }

    fn action(self) -> VcsAction {
        match self {
            Top::Update => VcsAction::UpdateProject,
            Top::Commit => VcsAction::Commit,
            Top::Push => VcsAction::Push,
            Top::NewBranch => VcsAction::NewBranch,
            Top::CheckoutRevision => VcsAction::CheckoutRevision,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Local,
    Remote,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Local => "Local",
            Section::Remote => "Remote",
        }
    }
}

/// A branch as a row of the tree.
#[derive(Debug, Clone, PartialEq)]
struct BranchRow {
    repo: usize,
    section: Section,
    /// The whole name: `feature/x`, `origin/feature/x`.
    name: String,
    /// What the row shows: the part after its folder (`x`).
    label: String,
    depth: usize,
    remote: bool,
    current: bool,
    favorite: bool,
    /// The branch a local branch tracks (`origin/x`).
    upstream: Option<String>,
    ahead: u32,
    behind: u32,
}

impl BranchRow {
    /// The row in words, for a screen reader.
    fn said(&self) -> String {
        let mut said = self.name.clone();
        if self.current {
            said.push_str(", current");
        }
        if self.favorite {
            said.push_str(", favorite");
        }
        if self.ahead > 0 {
            said.push_str(&format!(", {} to push", self.ahead));
        }
        if self.behind > 0 {
            said.push_str(&format!(", {} to pull", self.behind));
        }
        said
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Item {
    Top(Top),
    Separator,
    Header(String),
    /// A node of the tree: a section ("Local", `path` empty) or a folder (`path` is `feature`
    /// or `origin/feature`).
    Group { repo: usize, section: Section, path: String, label: String, depth: usize, expanded: bool },
    Branch(BranchRow),
    Note(String),
    /// The branches of a repo are still being read.
    Reading,
}

impl Item {
    fn selectable(&self) -> bool {
        matches!(self, Item::Top(_) | Item::Group { .. } | Item::Branch(_))
    }

    fn height(&self) -> Pixels {
        match self {
            Item::Header(_) => header_height(),
            Item::Separator => separator_height(),
            Item::Top(_) => ui::menu_row_height(),
            _ => row_height(),
        }
    }

    fn depth(&self) -> usize {
        match self {
            Item::Group { depth, .. } => *depth,
            Item::Branch(row) => row.depth,
            _ => 0,
        }
    }

    /// What stays the same when the list is rebuilt (a folder opening, a search, a reload), to
    /// keep the selection on it.
    fn key(&self) -> Option<String> {
        match self {
            Item::Top(top) => Some(top.id().to_string()),
            Item::Group { repo, section, path, .. } => Some(format!("group:{repo}:{section:?}:{path}")),
            Item::Branch(row) => Some(format!("branch:{}:{:?}:{}", row.repo, row.section, row.name)),
            _ => None,
        }
    }
}

/// A branch on its way into the tree: `rest` is its name below the folder being built.
struct Leaf {
    row: BranchRow,
    rest: String,
}

/// One entry of a branch's submenu; `None` in the list is a separator.
#[derive(Debug, Clone, PartialEq)]
struct SubItem {
    id: &'static str,
    label: String,
    action: VcsAction,
    icon: Option<(&'static str, theme::Tone)>,
    danger: bool,
}

pub struct BranchPopup {
    repos: Vec<RepoRoot>,
    /// Per repo: `None` while reading, then the branches or why they could not be read.
    branches: Vec<Option<Result<BranchOverview, String>>>,
    favorites: Vec<String>,
    shortcuts: [String; 3],
    search: Entity<InputState>,
    items: Rc<Vec<Item>>,
    selected: Option<usize>,
    /// Nodes the user opened or closed, over their default.
    toggled: TreeState,
    /// The branch row under the mouse: its icon turns into the star to click.
    hovered: Option<usize>,
    /// The branch item whose submenu is open, and the selected entry in it.
    submenu: Option<(usize, usize)>,
    /// A fetch started here is running.
    fetching: bool,
    /// A folder sliding open or shut.
    disclosure: Disclosure<Item>,
    /// Where the popup is in the window, as last drawn: its submenu stays inside the window.
    origin: Rc<Cell<Point<Pixels>>>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BranchPopupEvent> for BranchPopup {}

impl BranchPopup {
    /// `shortcuts`: the keys of Update Project, Commit and Push, as shown in hints.
    /// `toggled`: the shell's [`TreeState`], shared with every popup it opens.
    pub fn new(repos: Vec<RepoRoot>, shortcuts: [String; 3], toggled: TreeState, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        // Remote starts closed every time; only what was opened under Local is kept.
        toggled.borrow_mut().retain(|key, _| !key.contains("|Remote|"));
        let count = repos.len();
        let mut this = BranchPopup {
            repos,
            branches: vec![None; count],
            favorites: GitPrefs::default().favorite_branches,
            shortcuts,
            search,
            items: Rc::new(Vec::new()),
            selected: None,
            toggled,
            hovered: None,
            submenu: None,
            fetching: false,
            disclosure: Disclosure::default(),
            origin: Rc::default(),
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

    /// Reads the branches (and the favourites) again: after a fetch started from the popup.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.fetching = false;
        self.load(cx);
        cx.notify();
    }

    /// The shell started the fetch of the popup's Fetch button.
    pub fn set_fetching(&mut self, cx: &mut Context<Self>) {
        self.fetching = true;
        cx.notify();
    }

    fn load(&self, cx: &mut Context<Self>) {
        let dirs: Vec<_> = self.repos.iter().map(|r| r.dir.clone()).collect();
        cx.spawn(async move |this, cx| {
            let (read, prefs) = cx
                .background_spawn(async move {
                    let read = dirs.iter().map(|dir| api::git_branch_overview(dir).map_err(|e| e.message)).collect::<Vec<_>>();
                    (read, GitPrefs::load())
                })
                .await;
            this.update(cx, |this, cx| {
                this.branches = read.into_iter().map(Some).collect();
                this.favorites = prefs.favorite_branches;
                this.rebuild_keeping_selection(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn rebuild_keeping_selection(&mut self, cx: &App) {
        let keep = self.selected.and_then(|ix| self.items.get(ix)).and_then(Item::key);
        let submenu = self.submenu.and_then(|(ix, sub)| self.items.get(ix).and_then(Item::key).map(|key| (key, sub)));
        self.rebuild(cx);
        let find = |key: &str| self.items.iter().position(|item| item.key().as_deref() == Some(key));
        self.selected = keep.as_deref().and_then(find).or_else(|| self.first_selectable(0, true));
        self.submenu = submenu.and_then(|(key, sub)| find(&key).map(|ix| (ix, sub)));
    }

    fn rebuild(&mut self, cx: &App) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let matches = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        let mut items: Vec<Item> = Vec::new();
        for group in Top::GROUPS {
            let tops: Vec<Item> = group.iter().filter(|t| matches(t.label())).map(|t| Item::Top(*t)).collect();
            if !tops.is_empty() && !items.is_empty() {
                items.push(Item::Separator);
            }
            items.extend(tops);
        }
        let multi = self.repos.len() > 1;
        for (ix, repo) in self.repos.iter().enumerate() {
            let header = |section: Section| if multi { format!("{} · {}", repo.name, section.title()) } else { section.title().to_string() };
            // A section node; its branches follow (one level in) only when it is open.
            let overview = match self.branches.get(ix).cloned().flatten() {
                None => {
                    items.push(Item::Header(if multi { repo.name.clone() } else { "Branches".into() }));
                    items.push(Item::Reading);
                    continue;
                }
                Some(Err(message)) => {
                    items.push(Item::Header(if multi { repo.name.clone() } else { "Branches".into() }));
                    items.push(Item::Note(message));
                    continue;
                }
                Some(Ok(overview)) => overview,
            };
            let current = overview.current.clone();
            let section_node = |items: &mut Vec<Item>, section: Section| {
                let expanded = searching || self.is_expanded(ix, section, "", section == Section::Local);
                items.push(Item::Group { repo: ix, section, path: String::new(), label: header(section), depth: 0, expanded });
                expanded
            };
            let local_row = |section: Section, name: &str| {
                let branch = overview.local.iter().find(|b| b.name == name);
                BranchRow {
                    repo: ix,
                    section,
                    name: name.to_string(),
                    label: name.to_string(),
                    depth: 0,
                    remote: false,
                    current: current.as_deref() == Some(name),
                    favorite: self.favorites.iter().any(|f| f == name),
                    upstream: branch.and_then(|b| b.upstream.clone()),
                    ahead: branch.map_or(0, |b| b.ahead),
                    behind: branch.map_or(0, |b| b.behind),
                }
            };

            let local: Vec<Leaf> = overview
                .local
                .iter()
                .filter(|b| matches(&b.name))
                .map(|b| Leaf { row: local_row(Section::Local, &b.name), rest: b.name.clone() })
                .collect();
            if !local.is_empty() && section_node(&mut items, Section::Local) {
                self.push_tree(&mut items, ix, Section::Local, "", local, 1, searching);
            }

            let remote: Vec<Leaf> = overview
                .remote
                .iter()
                .filter(|name| matches(name))
                .map(|name| Leaf {
                    row: BranchRow {
                        repo: ix,
                        section: Section::Remote,
                        name: name.clone(),
                        label: name.clone(),
                        depth: 0,
                        remote: true,
                        current: false,
                        favorite: self.favorites.iter().any(|f| f == name),
                        upstream: None,
                        ahead: 0,
                        behind: 0,
                    },
                    rest: name.clone(),
                })
                .collect();
            if !remote.is_empty() && section_node(&mut items, Section::Remote) {
                self.push_tree(&mut items, ix, Section::Remote, "", remote, 1, searching);
            }
        }
        if items.is_empty() {
            items.push(Item::Note("Nothing found".into()));
        }
        self.items = Rc::new(items);
        self.disclosure.stop();
    }

    /// Adds `leaves` below the folder `prefix` (`""` for the top): favourites first, then the
    /// folders, then the other branches, each by name.
    #[allow(clippy::too_many_arguments)]
    fn push_tree(&self, items: &mut Vec<Item>, repo: usize, section: Section, prefix: &str, leaves: Vec<Leaf>, depth: usize, searching: bool) {
        let mut folders: Vec<(String, Vec<Leaf>)> = Vec::new();
        let mut plain: Vec<BranchRow> = Vec::new();
        for leaf in leaves {
            match leaf.rest.split_once('/') {
                Some((folder, rest)) if !folder.is_empty() && !rest.is_empty() => {
                    let child = Leaf { rest: rest.to_string(), row: leaf.row };
                    match folders.iter_mut().find(|(name, _)| name == folder) {
                        Some((_, children)) => children.push(child),
                        None => folders.push((folder.to_string(), vec![child])),
                    }
                }
                _ => plain.push(BranchRow { label: leaf.rest, depth, ..leaf.row }),
            }
        }
        folders.sort_by_key(|(name, _)| name.to_lowercase());
        plain.sort_by_key(|row| (!row.favorite, row.label.to_lowercase()));
        let (favorites, others): (Vec<_>, Vec<_>) = plain.into_iter().partition(|row| row.favorite);
        items.extend(favorites.into_iter().map(Item::Branch));
        for (folder, children) in folders {
            let path = format!("{prefix}{folder}");
            let default = section == Section::Local && children.iter().any(|leaf| leaf.row.current);
            let expanded = searching || self.is_expanded(repo, section, &path, default);
            items.push(Item::Group { repo, section, path: path.clone(), label: folder, depth, expanded });
            if expanded {
                self.push_tree(items, repo, section, &format!("{path}/"), children, depth + 1, searching);
            }
        }
        items.extend(others.into_iter().map(Item::Branch));
    }

    fn tree_key(&self, repo: usize, section: Section, path: &str) -> String {
        let name = self.repos.get(repo).map(|r| r.name.as_str()).unwrap_or_default();
        format!("{name}|{section:?}|{path}")
    }

    /// Whether a node is open: what the user chose last, else `default`.
    fn is_expanded(&self, repo: usize, section: Section, path: &str, default: bool) -> bool {
        self.toggled.borrow().get(&self.tree_key(repo, section, path)).copied().unwrap_or(default)
    }

    fn first_selectable(&self, from: usize, down: bool) -> Option<usize> {
        if down {
            (from..self.items.len()).find(|ix| self.items[*ix].selectable())
        } else {
            (0..=from.min(self.items.len().saturating_sub(1))).rev().find(|ix| self.items[*ix].selectable())
        }
    }

    fn select(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        self.selected = ix;
        if let Some(ix) = ix {
            self.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some((item, sub)) = self.submenu {
            let count = self.sub_items(item).iter().flatten().count();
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
            Some(0) => Some(0),
            Some(ix) => self.first_selectable(ix - 1, false).or(Some(ix)),
        };
        self.select(next, cx);
    }

    /// Opens or closes folder `ix`, keeping it selected.
    fn set_expanded(&mut self, ix: usize, expanded: bool, cx: &mut Context<Self>) {
        let Some(Item::Group { repo, section, path, .. }) = self.items.get(ix).cloned() else {
            return;
        };
        let key = self.tree_key(repo, section, &path);
        self.toggled.borrow_mut().insert(key, expanded);
        self.submenu = None;
        let before = self.items.clone();
        let group = before.get(ix).and_then(Item::key);
        self.rebuild_keeping_selection(cx);
        if let Some(at) = group.and_then(|key| self.items.iter().position(|item| item.key().as_deref() == Some(key.as_str()))) {
            self.disclosure.changed(at, &before, &self.items);
        }
        cx.notify();
    }

    /// Right: opens a folder (or steps into an open one) or a branch's submenu.
    fn right(&mut self, cx: &mut Context<Self>) -> bool {
        if self.submenu.is_some() {
            return false;
        }
        match self.selected.and_then(|ix| self.items.get(ix).cloned().map(|item| (ix, item))) {
            Some((ix, Item::Group { expanded: false, .. })) => {
                self.set_expanded(ix, true, cx);
                true
            }
            Some((ix, Item::Group { expanded: true, .. })) => {
                let next = self.first_selectable(ix + 1, true).or(Some(ix));
                self.select(next, cx);
                true
            }
            Some((_, Item::Branch(_))) => self.open_submenu(cx),
            _ => false,
        }
    }

    /// Left: closes the submenu, closes an open folder, or goes to the folder above.
    fn left(&mut self, cx: &mut Context<Self>) -> bool {
        if self.submenu.take().is_some() {
            cx.notify();
            return true;
        }
        let Some((ix, item)) = self.selected.and_then(|ix| self.items.get(ix).cloned().map(|item| (ix, item))) else {
            return false;
        };
        if let Item::Group { expanded: true, .. } = item {
            self.set_expanded(ix, false, cx);
            return true;
        }
        let depth = item.depth();
        if depth == 0 {
            return false;
        }
        let parent = (0..ix).rev().find(|i| matches!(&self.items[*i], Item::Group { depth: d, .. } if *d == depth - 1));
        if parent.is_some() {
            self.select(parent, cx);
        }
        parent.is_some()
    }

    fn sub_items(&self, item: usize) -> Vec<Option<SubItem>> {
        let Some(Item::Branch(row)) = self.items.get(item).cloned() else {
            return Vec::new();
        };
        let Some(repo) = self.repos.get(row.repo).cloned() else {
            return Vec::new();
        };
        let head = self
            .branches
            .get(row.repo)
            .cloned()
            .flatten()
            .and_then(|r| r.ok())
            .and_then(|o| o.current)
            .unwrap_or_else(|| "HEAD".into());
        let name = row.name.clone();
        let entry = |id: &'static str, label: String, action: VcsAction| Some(SubItem { id, label, action, icon: None, danger: false });
        let mut out: Vec<Option<SubItem>> = Vec::new();
        if row.current {
            out.push(entry("branch-sub-new-from", format!("New Branch from '{name}'…"), VcsAction::NewBranchFrom { repo: repo.clone(), start: name.clone() }));
            out.push(None);
            out.push(Some(SubItem {
                id: "branch-sub-update",
                label: "Update".into(),
                action: VcsAction::UpdateProject,
                icon: Some((assets::ICON_PULL, PULL_BLUE)),
                danger: false,
            }));
            out.push(Some(SubItem {
                id: "branch-sub-push",
                label: "Push…".into(),
                action: VcsAction::Push,
                icon: Some((assets::ICON_PUSH, theme::GREEN_TEXT)),
                danger: false,
            }));
            out.push(None);
            out.push(entry("branch-sub-rename", "Rename…".into(), VcsAction::Rename { repo, branch: name }));
            return out;
        }
        let branch = || name.clone();
        out.push(entry("branch-sub-checkout", "Checkout".into(), VcsAction::Checkout { repo: repo.clone(), branch: branch() }));
        out.push(entry("branch-sub-new-from", format!("New Branch from '{name}'…"), VcsAction::NewBranchFrom { repo: repo.clone(), start: branch() }));
        out.push(entry(
            "branch-sub-checkout-rebase",
            format!("Checkout and Rebase onto '{head}'"),
            VcsAction::CheckoutAndRebase { repo: repo.clone(), branch: branch() },
        ));
        out.push(None);
        out.push(entry("branch-sub-compare", format!("Compare with '{head}'"), VcsAction::Compare { repo: repo.clone(), branch: branch() }));
        out.push(entry("branch-sub-diff-worktree", "Show Diff with Working Tree".into(), VcsAction::DiffWithWorkingTree { repo: repo.clone(), branch: branch() }));
        out.push(None);
        out.push(entry("branch-sub-rebase", format!("Rebase '{head}' onto '{name}'"), VcsAction::Rebase { repo: repo.clone(), branch: branch() }));
        out.push(entry("branch-sub-merge", format!("Merge '{name}' into '{head}'"), VcsAction::Merge { repo: repo.clone(), branch: branch() }));
        out.push(None);
        if row.remote {
            out.push(entry("branch-sub-pull-rebase", format!("Pull into '{head}' Using Rebase"), VcsAction::PullInto { repo: repo.clone(), branch: branch(), rebase: true }));
            out.push(entry("branch-sub-pull-merge", format!("Pull into '{head}' Using Merge"), VcsAction::PullInto { repo, branch: branch(), rebase: false }));
            return out;
        }
        out.push(Some(SubItem {
            id: "branch-sub-update",
            label: "Update".into(),
            action: VcsAction::UpdateBranch { repo: repo.clone(), branch: branch() },
            icon: Some((assets::ICON_PULL, PULL_BLUE)),
            danger: false,
        }));
        out.push(Some(SubItem {
            id: "branch-sub-push",
            label: "Push…".into(),
            action: VcsAction::PushBranch { repo: repo.clone(), branch: branch() },
            icon: Some((assets::ICON_PUSH, theme::GREEN_TEXT)),
            danger: false,
        }));
        out.push(None);
        out.push(entry("branch-sub-rename", "Rename…".into(), VcsAction::Rename { repo: repo.clone(), branch: branch() }));
        out.push(Some(SubItem { id: "branch-sub-delete", label: "Delete".into(), action: VcsAction::Delete { repo, branch: name }, icon: None, danger: true }));
        out
    }

    fn open_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        match self.selected {
            Some(ix) if matches!(self.items.get(ix), Some(Item::Branch(_))) => {
                self.submenu = Some((ix, 0));
                cx.notify();
                true
            }
            _ => false,
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some((item, sub)) = self.submenu {
            if let Some(entry) = self.sub_items(item).into_iter().flatten().nth(sub) {
                cx.emit(BranchPopupEvent::Action(entry.action));
            }
            return;
        }
        match self.selected.and_then(|ix| self.items.get(ix).cloned().map(|item| (ix, item))) {
            Some((_, Item::Top(top))) => cx.emit(BranchPopupEvent::Action(top.action())),
            Some((ix, Item::Group { expanded, .. })) => self.set_expanded(ix, !expanded, cx),
            Some((_, Item::Branch(_))) => {
                self.open_submenu(cx);
            }
            _ => {}
        }
    }

    fn click_item(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.items.len() {
            return; // a row of a closing folder, while it fades
        }
        self.selected = Some(ix);
        match self.items.get(ix).cloned() {
            Some(Item::Top(top)) => cx.emit(BranchPopupEvent::Action(top.action())),
            Some(Item::Group { expanded, .. }) => self.set_expanded(ix, !expanded, cx),
            Some(Item::Branch(_)) => {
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

    /// Stars or unstars a branch (by name, in every repo) and remembers it.
    fn toggle_favorite(&mut self, name: String, cx: &mut Context<Self>) {
        match self.favorites.iter().position(|f| *f == name) {
            Some(pos) => {
                self.favorites.remove(pos);
            }
            None => self.favorites.push(name),
        }
        let favorites = self.favorites.clone();
        cx.background_spawn(async move {
            let mut prefs = GitPrefs::load();
            prefs.favorite_branches = favorites;
            let _ = prefs.save();
        })
        .detach();
        self.rebuild_keeping_selection(cx);
        cx.notify();
    }

    /// Where the submenu of `item` starts, from the top of the popup.
    fn submenu_top(&self, item: usize) -> Pixels {
        let above: Pixels = self.items.iter().take(item).map(Item::height).fold(px(0.), |a, b| a + b);
        list_top() + above + self.scroll.offset().y - px(6.)
    }

    fn render_item(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected == Some(ix);
        let open = self.submenu.map(|(i, _)| i) == Some(ix);
        let indent = |depth: usize| px(10.) + indent_step() * depth as f32;
        match item {
            Item::Header(text) => div()
                .h(header_height())
                .flex()
                .items_end()
                .px(px(10.))
                .pb(px(4.))
                .text_size(theme::font_tiny())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::muted())
                .child(text.clone())
                .into_any_element(),
            Item::Separator => ui::menu_separator().into_any_element(),
            Item::Reading => div().h(row_height()).flex().items_center().px(px(10.)).child(ui::loading_small("Reading branches…")).into_any_element(),
            Item::Note(text) => div().h(row_height()).flex().items_center().px(px(10.)).text_size(theme::font_small()).text_color(theme::muted()).child(text.clone()).into_any_element(),
            Item::Top(top) => {
                let top = *top;
                let (icon, colour) = match top {
                    Top::Update => (Some(assets::ICON_PULL), theme::hsla(PULL_BLUE)),
                    Top::Commit => (Some(assets::ICON_COMMIT), theme::muted()),
                    Top::Push => (Some(assets::ICON_PUSH), theme::green_text()),
                    Top::NewBranch => (Some(assets::ICON_PLUS), theme::muted()),
                    Top::CheckoutRevision => (Some(assets::ICON_TAG), theme::muted()),
                };
                let hint = match top {
                    Top::Update => self.shortcuts[0].clone(),
                    Top::Commit => self.shortcuts[1].clone(),
                    Top::Push => self.shortcuts[2].clone(),
                    _ => String::new(),
                };
                ui::menu_row(top.id(), selected)
                    .in_list()
                    .aria_label(top.label())
                    .aria_description(hint.clone())
                    .child(div().flex_none().size(px(16.)).flex().items_center().justify_center().when_some(icon, |slot, icon| {
                        slot.child(ui::glyph(icon, px(13.), colour))
                    }))
                    .child(div().flex_1().child(top.label()))
                    .child(ui::menu_hint(hint))
                    .on_click(cx.listener(move |this, _, _, cx| this.click_item(ix, cx)))
                    .into_any_element()
            }
            Item::Group { label, depth, expanded, path, .. } => ui::menu_row(ui::eid("branch-group", ix), selected)
                .in_list()
                .aria_label(label.clone())
                .aria_expanded(*expanded)
                .h(row_height())
                .pl(indent(*depth))
                .child(collapse::chevron(
                    ElementId::Name(format!("branch-chevron:{}", item.key().unwrap_or_default()).into()),
                    *expanded,
                    if selected { theme::text() } else { theme::muted() },
                ))
                .when(path.is_empty(), |row| {
                    // A section ("Local", "api · Remote"): no folder icon, the muted text of a heading.
                    row.text_size(theme::font_small()).when(!selected, |row| row.text_color(theme::muted()))
                })
                .when(!path.is_empty(), |row| row.child(ui::glyph(assets::ICON_FOLDER, px(14.), if selected { theme::text() } else { theme::muted() })))
                .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                .on_click(cx.listener(move |this, _, _, cx| this.click_item(ix, cx)))
                .into_any_element(),
            Item::Branch(row) => {
                let lit = selected || open;
                let hovered = self.hovered == Some(ix);
                // A favourite has the star; it shows on hover as the way to add one.
                let (icon, colour) = if row.favorite {
                    (assets::ICON_STAR_FILL, theme::hsla(STAR_YELLOW))
                } else if hovered {
                    (assets::ICON_STAR, theme::muted())
                } else {
                    (assets::ICON_BRANCH, theme::muted())
                };
                let tip = if row.favorite { "Remove from Favorites" } else { "Add to Favorites" };
                let name = row.name.clone();
                let star = ui::clickable(ui::eid("branch-star", ix))
                    .in_list()
                    .flex_none()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .explain(tip)
                    .child(ui::glyph(icon, px(12.), colour))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_favorite(name.clone(), cx);
                    }));
                let soft = if lit { theme::text_soft() } else { theme::muted() };
                let this = cx.entity().downgrade();
                ui::menu_row(ui::eid("branch-row", ix), lit)
                    .in_list()
                    .aria_label(row.said())
                    .on_hover_change(move |hovered, _, cx| {
                        this.update(cx, |this, cx| {
                            let next = if hovered { Some(ix) } else { this.hovered.filter(|h| *h != ix) };
                            if this.hovered != next {
                                this.hovered = next;
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .h(row_height())
                    .pl(indent(row.depth))
                    .child(star)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(row.current, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(row.label.clone()),
                    )
                    .when(row.current, |el| {
                        el.child(div().flex().flex_none().items_center().gap(px(8.)).text_size(theme::font_small()).text_color(soft).child("current").child(ui::glyph(assets::ICON_CHECK, px(11.), theme::text())))
                    })
                    .when_some(row.upstream.clone().filter(|_| !row.current), |el, upstream| {
                        el.child(div().flex_none().max_w(px(150.)).truncate().text_size(theme::font_small()).text_color(soft).child(upstream))
                    })
                    .when(row.behind > 0, |el| el.child(count(assets::ICON_PULL, row.behind, if lit { theme::text() } else { theme::hsla(PULL_BLUE) })))
                    .when(row.ahead > 0, |el| el.child(count(assets::ICON_PUSH, row.ahead, if lit { theme::text() } else { theme::green_text() })))
                    .child(ui::glyph(assets::ICON_CHEVRON_RIGHT, theme::chevron_size(), soft))
                    .on_click(cx.listener(move |this, _, _, cx| this.click_item(ix, cx)))
                    .into_any_element()
            }
        }
    }

    fn render_submenu(&self, item: usize, sub: usize, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut ix = 0;
        let entries = self.sub_items(item);
        // It opens to the right, level with its row; near the window's edges it moves left (over
        // the popup) and up as far as it has to.
        let width = px(320.);
        let height = entries.iter().map(|e| if e.is_some() { ui::menu_row_height() } else { separator_height() }).fold(px(14.), |a, b| a + b);
        let edge = window.viewport_size();
        let origin = self.origin.get();
        let over = (origin.x + popup_width() - px(4.) + width + px(8.) - edge.width).max(px(0.));
        let lowest = (edge.height - origin.y - height - px(8.)).max(px(0.));
        let top = self.submenu_top(item).max(px(0.)).min(lowest);
        let rows: Vec<AnyElement> = entries
            .into_iter()
            .map(|entry| {
                let Some(entry) = entry else {
                    return ui::menu_separator().into_any_element();
                };
                let lit = ix == sub;
                ix += 1;
                let action = entry.action.clone();
                ui::menu_row(entry.id, lit)
                    .in_list()
                    .aria_label(entry.label.clone())
                    .when(entry.danger && !lit, |row| row.text_color(theme::red_text()))
                    .child(div().flex_none().size(px(16.)).flex().items_center().justify_center().when_some(entry.icon, |slot, (icon, colour)| {
                        slot.child(ui::glyph(icon, px(14.), if lit { theme::text() } else { theme::hsla(colour) }))
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(entry.label))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(BranchPopupEvent::Action(action.clone()))))
                    .into_any_element()
            })
            .collect();
        // One id for every row's submenu: it fades in when it opens, not again on each next row.
        let menu = div().child(ui::popup().id("branch-submenu").w(width).children(rows));
        div().flex_none().ml(px(-4.) - over).mt(top).child(ui::pop_in("branch-submenu-pop", menu))
    }
}

/// The commits to pull or to push of a branch row: the arrow and the number.
fn count(icon: &'static str, n: u32, colour: Hsla) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(1.))
        .text_size(theme::font_tiny())
        .text_color(colour)
        .child(ui::glyph(icon, px(11.), colour))
        .child(n.to_string())
}

impl Render for BranchPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let origin = self.origin.clone();
        let items = self.items.clone();
        let mut rows: Vec<AnyElement> = items.iter().enumerate().map(|(ix, item)| self.render_item(ix, item, cx)).collect();
        if let Some(frame) = self.disclosure.frame(window, cx) {
            rows = frame.reveal_rows(rows, |n, item| self.render_item(GHOST_ROWS + n, item, cx));
        }
        // The thin scrollbar shows that a long branch list scrolls (it only appears once the
        // rows overflow the 480 px). It sits in the popup's right padding: the wrapper reaches
        // the popup's edge and the rows stop 8 px before it, clear of the thumb (3-7 px in).
        let list = div()
            .relative()
            .mr(px(-6.))
            .child(
                div()
                    .id("branch-popup-list")
                    .flex()
                    .flex_col()
                    .pr(px(8.))
                    .max_h(ui::list_height(px(480.), px(36.) + list_top() + px(16.), window))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
            .child(ui::scrollbar(&self.scroll, true));
        let said = match (self.submenu, self.selected.and_then(|ix| items.get(ix))) {
            (Some((item, sub)), _) => self.sub_items(item).into_iter().flatten().nth(sub).map(|entry| entry.label.to_string()),
            (_, Some(Item::Branch(row))) => Some(row.said()),
            (_, Some(Item::Top(top))) => Some(top.label().to_string()),
            (_, Some(Item::Group { label, .. })) => Some(label.to_string()),
            _ => None,
        }
        .unwrap_or_default();
        let fetching = self.fetching;
        let fetch = ui::clickable("branch-fetch")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(theme::radius())
            .when(!fetching, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())))
            .when(fetching, |b| b.unusable(true))
            .explain(if fetching { "Fetching…" } else { "Fetch" })
            .child(if fetching { ui::spinner(px(14.), theme::text_soft()).into_any_element() } else { ui::glyph(assets::ICON_FETCH, px(15.), theme::text_soft()).into_any_element() })
            .when(!fetching, |b| b.on_click(cx.listener(|_, _, _, cx| cx.emit(BranchPopupEvent::Action(VcsAction::Fetch)))));
        // The submenu sits next to the popup in the same row, so a click on it is a click
        // inside the popup's element (the shell closes the popup on a click outside).
        div()
            .flex()
            .items_start()
            .child(
                ui::popup()
                    .id("branch-popup")
                    .flex_none()
                    .w(popup_width())
                    .child(canvas(move |bounds, _, _| origin.set(bounds.origin), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        this.move_selection(false, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        this.move_selection(true, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveRight, _, cx| {
                        if this.right(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                        if this.left(cx) {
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
                            .gap(px(4.))
                            .mb(px(6.))
                            .child(
                                ui::well()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .h(px(32.))
                                    .px(px(10.))
                                    .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.search).px_0().text_size(theme::font_size()).id("branch-search").aria_label("Search branches and actions").appearance(false).bordered(false).focus_bordered(false)),
                                    ),
                            )
                            .child(fetch),
                    )
                    .child(list)
                    .child(access::announce("branch-said", said)),
            )
            .when_some(self.submenu, |el, (item, sub)| el.child(self.render_submenu(item, sub, window, cx)))
    }
}
