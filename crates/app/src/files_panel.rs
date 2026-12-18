//! The Files panel of one ticket, with a "Project | Commit" switch at the top as PhpStorm's
//! left tool windows: Project is a search box with either the file tree (one root per repo) or
//! the search results below it; Commit is the Commit tool window (`commit_panel.rs`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FileChange, RepoStatus};
use tandom_core::search;

use crate::theme::px;
use crate::collapse::{self, Disclosure};
use crate::commit_panel::{CommitPanel, CommitPanelEvent, CommitRequest};
use crate::file_menu::{self, NameDialog, NameEvent, NewKind};
use crate::git_log::LogTarget;
use crate::file_tree::{self, Change, Changes, RepoRoot, Row, RowKind, Selection, TreeModel};
use crate::search_view::{self, SearchResults, SearchRow, FILE_LIMIT, TEXT_LIMIT};
use crate::{assets, file_icons, theme, ui};

/// Row numbers given to the rows of a closing folder while they fade, so their ids do not
/// clash with the rows of the list.
const GHOST_ROWS: usize = 1 << 20;

/// How long typing must pause before a search starts.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(140);

pub enum FilesEvent {
    /// Open this file in the editor; with a 1-based line and column to jump to. `focus`: move
    /// the cursor into it (a single click in the tree leaves it in the tree, as in PhpStorm).
    Open { path: PathBuf, at: Option<(usize, usize)>, focus: bool },
    /// A folder was opened or closed (for remembering the tree between runs).
    TreeChanged,
    /// From the Commit view: show the diff of a changed file.
    OpenDiff { repo: RepoRoot, file: FileChange },
    /// From the Commit view: commit (and push) the ticked files.
    Commit(CommitRequest),
    /// From the Commit view: roll these files back (after asking).
    Rollback(Vec<(RepoRoot, Vec<FileChange>)>),
    /// From the Commit view: read git state again.
    RefreshGit,
    /// From the Commit view: Claude finished writing the commit message (`Err`: why not).
    CommitMessageGenerated(Result<(), String>),
    /// The collapse button right of the switch: hide the panel.
    Hide,
    /// "Add to Claude" in the tree's menu: attach these files or folders to the Claude input.
    AddToClaude(Vec<PathBuf>),
    /// "Show Git History" / "Show Git Log" in the tree's menu: open the log tab.
    ShowGitLog(LogTarget),
}

/// Where the speed search looks from the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchStep {
    /// The selected row itself, else the next match (after typing).
    Here,
    /// The match after the selected row (Down).
    Next,
    /// The match before it (Up).
    Previous,
}

/// The row of `labels` the speed search `query` goes to, looking from `from` in the direction
/// of `step` and wrapping around. Case is ignored. A name that starts with the query wins over
/// one that only has it somewhere, so `ro` finds `routes` before `errors`.
fn speed_search_match(labels: &[&str], query: &str, from: Option<usize>, step: SearchStep) -> Option<usize> {
    let count = labels.len();
    if count == 0 || query.is_empty() {
        return None;
    }
    let query = query.to_lowercase();
    let from = from.unwrap_or(0).min(count - 1);
    let order: Vec<usize> = match step {
        SearchStep::Here => (0..count).map(|n| (from + n) % count).collect(),
        SearchStep::Next => (1..=count).map(|n| (from + n) % count).collect(),
        SearchStep::Previous => (1..=count).map(|n| (from + count - n % count) % count).collect(),
    };
    let lower: Vec<String> = labels.iter().map(|label| label.to_lowercase()).collect();
    // A label like "resources / views / auth" (folders shown as one row) matches on any part.
    let starts = |ix: usize| lower[ix].starts_with(&query) || lower[ix].split(" / ").any(|part| part.starts_with(&query));
    let has = |ix: usize| lower[ix].contains(&query);
    match step {
        SearchStep::Here => order.iter().copied().find(|&ix| starts(ix)).or_else(|| order.iter().copied().find(|&ix| has(ix))),
        // Stepping keeps to the same kind of match as the current one, so Down does not wander
        // to weaker matches while better ones are left.
        _ => {
            let any_start = (0..count).any(starts);
            order.iter().copied().find(|&ix| if any_start { starts(ix) } else { has(ix) })
        }
    }
}

/// What a row of the tree's menu does.
type MenuAction = Box<dyn Fn(&mut FilesPanel, &mut Window, &mut Context<FilesPanel>)>;

/// The right-click menu of a row of the tree.
struct TreeMenu {
    path: PathBuf,
    /// What the menu acts on when several rows are selected (the clicked one among them).
    selection: Vec<PathBuf>,
    kind: RowKind,
    at: Point<Pixels>,
    /// The files on the clipboard when the menu opened, for Paste.
    paste: Vec<PathBuf>,
    /// The repo the row is in, with its local changes in the row, for Show Diff and Rollback.
    /// `None` outside a git repo.
    git: Option<(RepoRoot, Vec<FileChange>)>,
}

/// Which view the panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftView {
    Project,
    Commit,
}

pub struct FilesPanel {
    view: LeftView,
    /// Whether the pointer is over the panel: its hide button fades in while it is.
    hovered: bool,
    commit: Entity<CommitPanel>,
    tree: TreeModel,
    rows: Rc<Vec<Row>>,
    loading: Vec<PathBuf>,
    statuses: Vec<Option<RepoStatus>>,
    changes: Rc<Changes>,
    active_file: Option<PathBuf>,
    /// The selected rows; Backspace, Copy and the menu act on them.
    selection: Selection,
    /// Held by the tree while it takes the keyboard.
    tree_focus: FocusHandle,
    /// Typed while the tree has the keyboard: the selection jumps to a row whose name has it
    /// (PhpStorm's speed search). Ends on Escape, a click, or when the tree loses focus.
    speed_search: Option<String>,
    tree_scroll: UniformListScrollHandle,
    /// A folder opening or closing, played over the rows.
    disclosure: Disclosure<Row>,
    /// A folder that was opened before its contents were read: it slides open once they are.
    opening: Option<PathBuf>,
    search_input: Entity<InputState>,
    /// The search box is hidden until a search is started (Double Shift or the menu); it slides
    /// shut again on Escape, or when it loses focus while empty.
    search_open: bool,
    /// `Some` while the search box holds a query.
    results: Option<Rc<SearchResults>>,
    results_scroll: UniformListScrollHandle,
    search_generation: usize,
    search_cancel: Arc<AtomicBool>,
    /// The open right-click menu of the tree.
    menu: Option<TreeMenu>,
    /// The New File / New Directory dialog's events.
    dialog_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FilesEvent> for FilesPanel {}

impl FilesPanel {
    pub fn new(repos: Vec<RepoRoot>, expanded: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search files and text"));
        let commit = cx.new(|cx| CommitPanel::new(repos.clone(), window, cx));
        let tree_focus = cx.focus_handle();
        let subscriptions = vec![
            cx.on_blur(&tree_focus, window, |this, _, cx| this.end_speed_search(cx)),
            cx.subscribe_in(&search_input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.query_changed(cx),
                InputEvent::PressEnter { .. } => this.open_selected(window, cx),
                // Clicking away from an empty box puts it away again.
                InputEvent::Blur if this.search_input.read(cx).value().trim().is_empty() => this.close_search(cx),
                _ => {}
            }),
            cx.subscribe_in(&commit, window, |this, _, event: &CommitPanelEvent, window, cx| {
                cx.emit(match event {
                    CommitPanelEvent::OpenDiff { repo, file } => {
                        FilesEvent::OpenDiff { repo: repo.clone(), file: file.clone() }
                    }
                    CommitPanelEvent::Commit(request) => FilesEvent::Commit(request.clone()),
                    CommitPanelEvent::Rollback(files) => FilesEvent::Rollback(files.clone()),
                    CommitPanelEvent::Refresh => FilesEvent::RefreshGit,
                    CommitPanelEvent::MessageGenerated(result) => FilesEvent::CommitMessageGenerated(result.clone()),
                    CommitPanelEvent::OpenFile(path) => FilesEvent::Open { path: path.clone(), at: None, focus: true },
                    CommitPanelEvent::ShowGitLog(target) => FilesEvent::ShowGitLog(target.clone()),
                    CommitPanelEvent::AddToClaude(paths) => FilesEvent::AddToClaude(paths.clone()),
                    CommitPanelEvent::Delete(path) => return this.request_delete(vec![path.clone()], window, cx),
                    CommitPanelEvent::Ignore { repo, path } => return this.ignore(repo.dir.clone(), path.clone(), window, cx),
                })
            }),
            // The changed-file count on the switch follows the panel.
            cx.observe(&commit, |_, _, cx| cx.notify()),
        ];
        let statuses = vec![None; repos.len()];
        let mut this = FilesPanel {
            view: LeftView::Project,
            hovered: false,
            commit,
            tree: TreeModel::new(repos, expanded),
            rows: Rc::new(Vec::new()),
            loading: Vec::new(),
            statuses,
            changes: Rc::new(Changes::default()),
            active_file: None,
            selection: Selection::default(),
            tree_focus,
            speed_search: None,
            tree_scroll: UniformListScrollHandle::new(),
            disclosure: Disclosure::default(),
            opening: None,
            search_input,
            search_open: false,
            results: None,
            results_scroll: UniformListScrollHandle::new(),
            search_generation: 0,
            search_cancel: Arc::new(AtomicBool::new(false)),
            menu: None,
            dialog_subscription: None,
            _subscriptions: subscriptions,
        };
        this.rebuild_rows();
        this.load_missing(cx);
        this
    }

    // ----- tree ----------------------------------------------------------------------------

    fn rebuild_rows(&mut self) {
        self.rows = Rc::new(self.tree.rows());
        // Rows that changed in another way (a reload, a reveal) are not animated.
        self.disclosure.stop();
    }

    /// Plays folder `dir` opening or closing, from the rows as they were before.
    fn disclose(&mut self, dir: &Path, before: &[Row]) {
        if let Some(at) = self.rows.iter().position(|row| row.path == dir) {
            self.disclosure.changed(at, before, &self.rows);
        }
    }

    /// Reads the open folders that were not read yet, in the background.
    fn load_missing(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self.tree.missing().into_iter().filter(|d| !self.loading.contains(d)).collect();
        self.load(dirs, cx);
    }

    /// Reads every open folder again (after Claude or another program changed files).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self.tree.loaded().into_iter().filter(|d| !self.loading.contains(d)).collect();
        self.load(dirs, cx);
    }

    fn load(&mut self, dirs: Vec<PathBuf>, cx: &mut Context<Self>) {
        if dirs.is_empty() {
            return;
        }
        self.loading.extend(dirs.iter().cloned());
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    dirs.into_iter().map(|dir| (file_tree::load_dir(&dir), dir)).collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                let before = this.rows.clone();
                // Only a folder that was just clicked open, read on its own, slides open.
                let opened = match (&this.opening, loaded.as_slice()) {
                    (Some(opening), [(_, dir)]) if opening == dir => this.opening.take(),
                    _ => None,
                };
                for (nodes, dir) in loaded {
                    this.loading.retain(|d| *d != dir);
                    this.tree.set_children(dir, nodes);
                }
                this.rebuild_rows();
                if let Some(dir) = opened {
                    this.disclose(&dir, &before);
                }
                this.scroll_to_active();
                // Folders that became visible and are open (restored state, reveal) come next.
                this.load_missing(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_dir(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let before = self.rows.clone();
        self.tree.toggle(dir);
        self.rebuild_rows();
        // Rows that closed into the folder are no longer selected; the folder is, in their place.
        let hidden = self.selection.paths().iter().any(|p| p != dir && p.starts_with(dir));
        self.selection.retain_rows(&self.rows);
        if hidden && !self.selection.contains(dir) {
            self.selection.toggle(dir);
        }
        self.disclose(dir, &before);
        let missing = self.tree.missing();
        self.opening = missing.iter().any(|d| d == dir).then(|| dir.to_path_buf());
        self.load_missing(cx);
        cx.emit(FilesEvent::TreeChanged);
        cx.notify();
    }

    pub fn expanded_dirs(&self) -> Vec<PathBuf> {
        self.tree.expanded_dirs()
    }

    /// Git state per repo, in the order of the roots.
    pub fn set_statuses(&mut self, statuses: Vec<Option<RepoStatus>>, cx: &mut Context<Self>) {
        self.commit.update(cx, |commit, cx| commit.git_read(cx));
        if statuses == self.statuses {
            return;
        }
        self.commit.update(cx, |commit, cx| commit.set_statuses(statuses.clone(), cx));
        self.changes = Rc::new(Changes::from_statuses(
            self.tree
                .roots()
                .iter()
                .zip(&statuses)
                .filter_map(|(root, status)| Some((root.dir.as_path(), status.as_ref()?))),
        ));
        self.statuses = statuses;
        // A folder that turned out not to be a git repo has no Commit view to stay on.
        if !self.has_git() {
            self.view = LeftView::Project;
        }
        cx.notify();
    }

    /// Whether any root is (or may still turn out to be) a git repo. Until a root's state is
    /// read it counts as one, so the Commit tab does not blink in for the usual case.
    fn has_git(&self) -> bool {
        self.statuses.iter().any(|status| status.as_ref().is_none_or(|status| status.error.is_none()))
    }

    /// Marks the file shown in the editor and makes sure its row can be seen.
    pub fn set_active_file(&mut self, file: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.active_file == file {
            return;
        }
        self.active_file = file;
        if let Some(file) = self.active_file.clone() {
            // As PhpStorm's "Always Select Opened File"; a file opened by clicking its row is
            // selected already, so a Cmd or Shift selection around it stays.
            if !self.selection.contains(&file) {
                self.selection.select(&file);
            }
            self.tree.reveal(&file);
            self.rebuild_rows();
            self.load_missing(cx);
            self.scroll_to_active();
        }
        cx.notify();
    }

    fn scroll_to_active(&self) {
        let Some(file) = &self.active_file else {
            return;
        };
        if let Some(ix) = self.rows.iter().position(|row| row.path == *file) {
            self.tree_scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
    }

    // ----- selection and keyboard ----------------------------------------------------------

    /// A click on a row: Cmd adds or removes it, Shift selects up to it, a plain click selects
    /// it and opens the file (the cursor stays in the tree until a double click) or the folder.
    fn click_row(&mut self, path: &Path, kind: RowKind, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.tree_focus.focus(window, cx);
        self.speed_search = None;
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            self.selection.toggle(path);
        } else if modifiers.shift {
            self.selection.extend(&self.rows, path);
        } else {
            self.selection.select(path);
            match kind {
                RowKind::File => {
                    let focus = event.click_count() >= 2;
                    cx.emit(FilesEvent::Open { path: path.to_path_buf(), at: None, focus });
                }
                // The second click of a double click would close the folder again.
                _ if event.click_count() < 2 => self.toggle_dir(path, cx),
                _ => {}
            }
        }
        cx.notify();
    }

    /// The selected paths in the order of the rows.
    fn selected_paths(&self) -> Vec<PathBuf> {
        self.rows.iter().filter(|row| self.selection.contains(&row.path)).map(|row| row.path.clone()).collect()
    }

    /// Selects row `ix` (or extends to it with Shift) and keeps it on screen.
    fn select_row(&mut self, ix: usize, extend: bool, cx: &mut Context<Self>) {
        let Some(path) = self.rows.get(ix).map(|row| row.path.clone()) else {
            return;
        };
        if extend {
            self.selection.extend(&self.rows, &path);
        } else {
            self.selection.select(&path);
        }
        self.tree_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn end_speed_search(&mut self, cx: &mut Context<Self>) {
        if self.speed_search.take().is_some() {
            cx.notify();
        }
    }

    /// Speed search: typing a name in the tree. Gives whether it took the key.
    fn speed_search_key(&mut self, keystroke: &Keystroke, lead: Option<usize>, cx: &mut Context<Self>) -> bool {
        let modifiers = &keystroke.modifiers;
        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function;
        let typed = keystroke.key_char.as_deref().filter(|text| plain && !text.is_empty() && !text.chars().any(char::is_control));
        let Some(query) = self.speed_search.clone() else {
            // a leading space is not a name
            let Some(text) = typed.filter(|text| !text.starts_with(' ')) else {
                return false;
            };
            self.speed_search = Some(text.to_string());
            self.jump_to_match(lead, SearchStep::Here, cx);
            return true;
        };
        match keystroke.key.as_str() {
            "escape" => self.speed_search = None,
            "backspace" => {
                let mut query = query;
                query.pop();
                self.speed_search = (!query.is_empty()).then_some(query);
                if self.speed_search.is_some() {
                    self.jump_to_match(lead, SearchStep::Here, cx);
                }
            }
            "down" => self.jump_to_match(lead, SearchStep::Next, cx),
            "up" => self.jump_to_match(lead, SearchStep::Previous, cx),
            _ => match typed {
                Some(text) => {
                    self.speed_search = Some(query + text);
                    self.jump_to_match(lead, SearchStep::Here, cx);
                }
                // Any other key (Enter, Left, Right, ...) ends the search and does its own job.
                None => {
                    self.speed_search = None;
                    cx.notify();
                    return false;
                }
            },
        }
        cx.notify();
        true
    }

    /// Selects the row the speed search points at, from the selected row on.
    fn jump_to_match(&mut self, lead: Option<usize>, step: SearchStep, cx: &mut Context<Self>) {
        let Some(query) = &self.speed_search else { return };
        let labels: Vec<&str> = self.rows.iter().map(|row| row.label.as_str()).collect();
        if let Some(ix) = speed_search_match(&labels, query, lead, step) {
            self.select_row(ix, false, cx);
        }
    }

    /// Whether the speed search text is in no row's name (it is then drawn in red).
    fn speed_search_fails(&self) -> bool {
        self.speed_search.as_deref().is_some_and(|query| {
            let labels: Vec<&str> = self.rows.iter().map(|row| row.label.as_str()).collect();
            speed_search_match(&labels, query, None, SearchStep::Here).is_none()
        })
    }

    fn on_tree_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let (cmd, shift) = (keystroke.modifiers.secondary(cx), keystroke.modifiers.shift);
        let count = self.rows.len();
        let lead = self.selection.lead().and_then(|lead| self.rows.iter().position(|row| row.path == lead));
        if count > 0 && self.speed_search_key(keystroke, lead, cx) {
            cx.stop_propagation();
            return;
        }
        match keystroke.key.as_str() {
            _ if count == 0 => return,
            "down" => self.select_row(lead.map_or(0, |ix| (ix + 1).min(count - 1)), shift, cx),
            "up" => self.select_row(lead.map_or(count - 1, |ix| ix.saturating_sub(1)), shift, cx),
            "home" => self.select_row(0, shift, cx),
            "end" => self.select_row(count - 1, shift, cx),
            // Closes an open folder, else goes to the folder above.
            "left" => {
                let Some(ix) = lead else { return };
                let row = self.rows[ix].clone();
                if row.kind != RowKind::File && row.expanded {
                    self.selection.select(&row.path);
                    self.toggle_dir(&row.path, cx);
                } else if let Some(parent) = self.rows[..ix].iter().rposition(|r| r.depth < row.depth) {
                    self.select_row(parent, false, cx);
                }
            }
            // Opens a closed folder, else goes into it.
            "right" => {
                let Some(ix) = lead else { return };
                let row = self.rows[ix].clone();
                if row.kind == RowKind::File {
                    return;
                }
                if !row.expanded {
                    self.toggle_dir(&row.path, cx);
                } else if self.rows.get(ix + 1).is_some_and(|next| next.depth > row.depth) {
                    self.select_row(ix + 1, false, cx);
                }
            }
            "enter" => {
                let files: Vec<PathBuf> = self
                    .rows
                    .iter()
                    .filter(|row| row.kind == RowKind::File && self.selection.contains(&row.path))
                    .map(|row| row.path.clone())
                    .collect();
                match (files.is_empty(), lead) {
                    (false, _) => {
                        for path in files {
                            cx.emit(FilesEvent::Open { path, at: None, focus: true });
                        }
                    }
                    (true, Some(ix)) => {
                        let dir = self.rows[ix].path.clone();
                        self.toggle_dir(&dir, cx);
                    }
                    (true, None) => return,
                }
            }
            "backspace" | "delete" => {
                let paths = self.selection.top_level(&self.rows);
                if paths.is_empty() {
                    return;
                }
                self.request_delete(paths, window, cx);
            }
            "a" if cmd => {
                self.selection.select_all(&self.rows);
                cx.notify();
            }
            "c" if cmd => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                file_menu::copy_files(&paths, cx);
            }
            "v" if cmd => {
                let Some(row) = lead.map(|ix| self.rows[ix].clone()) else { return };
                let sources = file_menu::files_on_clipboard(cx);
                if sources.is_empty() {
                    return;
                }
                self.paste(Self::folder_for(&row.path, row.kind), sources, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    // ----- right-click menu ----------------------------------------------------------------

    /// Opens the menu of a row: of the selection when the row is in it, else of the row alone
    /// (which becomes the selection).
    fn open_menu(&mut self, path: PathBuf, kind: RowKind, at: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.selection.contains(&path) {
            self.selection.select(&path);
        }
        let selection = self.selected_paths();
        let selection = if selection.len() > 1 { selection } else { Vec::new() };
        let paste = file_menu::files_on_clipboard(cx);
        let git = self.git_of(&path);
        self.menu = Some(TreeMenu { path, selection, kind, at, paste, git });
        cx.notify();
    }

    /// The repo `path` is in (the innermost root) and its index.
    fn root_of(&self, path: &Path) -> Option<(usize, &RepoRoot)> {
        self.tree
            .roots()
            .iter()
            .enumerate()
            .filter(|(_, root)| path.starts_with(&root.dir))
            .max_by_key(|(_, root)| root.dir.as_os_str().len())
    }

    /// The repo of `path` when git can read it, with the changed files at or under `path`.
    fn git_of(&self, path: &Path) -> Option<(RepoRoot, Vec<FileChange>)> {
        let (ix, root) = self.root_of(path)?;
        let status = self.statuses.get(ix)?.as_ref().filter(|status| status.error.is_none())?;
        let rel = relative(path, &root.dir)?;
        let files = status
            .files
            .iter()
            .filter(|file| {
                let changed = file.path.trim_end_matches('/');
                rel.is_empty()
                    || changed == rel
                    || changed.strip_prefix(rel.as_str()).is_some_and(|rest| rest.starts_with('/'))
            })
            .cloned()
            .collect();
        Some((root.clone(), files))
    }

    /// The folder New and Paste put things in: the row's folder, or the folder of its file.
    fn folder_for(path: &Path, kind: RowKind) -> PathBuf {
        match kind {
            RowKind::File => path.parent().unwrap_or(path).to_path_buf(),
            _ => path.to_path_buf(),
        }
    }

    /// Reads the tree again with `path` (just made or pasted) on screen.
    fn show_new(&mut self, path: Option<&Path>, cx: &mut Context<Self>) {
        if let Some(path) = path {
            self.tree.reveal(path);
            self.rebuild_rows();
            cx.emit(FilesEvent::TreeChanged);
        }
        self.refresh(cx);
        self.load_missing(cx);
        cx.emit(FilesEvent::RefreshGit);
        cx.notify();
    }

    pub fn new_entry(&mut self, kind: NewKind, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| NameDialog::new(kind, dir, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &NameEvent, window, cx| {
            let NameEvent::Created(path) = event;
            window.close_dialog(cx);
            this.show_new(Some(path), cx);
            if path.is_file() {
                cx.emit(FilesEvent::Open { path: path.clone(), at: None, focus: true });
            }
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, _| {
            d.title(SharedString::from(kind.title()))
                .w(px(440.))
                .overlay_closable(false)
                // Enter belongs to the dialog's own field.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_input(window, cx));
    }

    fn paste(&mut self, dir: PathBuf, sources: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::paste_into(&dir, &sources) }).await;
            this.update_in(cx, |this, window, cx| {
                let first = result.as_ref().ok().and_then(|made| made.first().cloned());
                this.show_new(first.as_deref(), cx);
                if let Err(message) = result {
                    window.push_notification(Notification::error(message), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Asks, then moves `paths` to the Trash.
    fn request_delete(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let what = describe(&paths);
        let (title, text, confirm) = if file_menu::TRASH {
            ("Move to Trash", format!("Move {what} to the Trash?"), "Move to Trash")
        } else {
            ("Delete", format!("Delete {what}? This can not be undone."), "Delete")
        };
        let view = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let paths = paths.clone();
            dialog.title(title).w(px(440.)).overlay_closable(false).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(div().text_color(theme::text_soft()).child(text.clone()))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                ui::button("delete-cancel", "Cancel", ui::ButtonKind::Secondary, false)
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(ui::button("delete-confirm", confirm, ui::ButtonKind::Danger, false).on_click(
                                move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let paths = paths.clone();
                                    view.update(cx, |this, cx| this.delete(paths, window, cx));
                                },
                            )),
                    ),
            )
        });
    }

    /// "Add to .gitignore" of a new file in the Commit view; git state is read again after.
    fn ignore(&mut self, repo: PathBuf, path: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::git_ignore(&repo, &path) }).await;
            this.update_in(cx, |this, window, cx| {
                this.show_new(None, cx);
                cx.emit(FilesEvent::RefreshGit);
                if let Err(error) = result {
                    window.push_notification(Notification::error(error.message), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn delete(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        // The row below the deleted ones takes the selection, as in PhpStorm; the keyboard
        // comes back to the tree when the deleted rows were selected there.
        let deleting_selection = paths.iter().all(|p| self.selection.contains(p));
        if deleting_selection {
            match self.selection.after_delete(&self.rows) {
                Some(next) => self.selection.select(&next),
                None => self.selection = Selection::default(),
            }
            self.tree_focus.focus(window, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            let errors = cx
                .background_spawn(async move {
                    paths.iter().filter_map(|path| file_menu::move_to_trash(path).err()).collect::<Vec<_>>()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.show_new(None, cx);
                for message in errors {
                    window.push_notification(Notification::error(message), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    // ----- Project | Commit ----------------------------------------------------------------

    /// Shows the Commit view and puts the cursor in its message (Cmd+K).
    pub fn show_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_git() {
            return;
        }
        self.view = LeftView::Commit;
        self.commit.update(cx, |commit, cx| commit.focus_message(window, cx));
        cx.notify();
    }

    /// The Commit view is the one shown.
    pub fn showing_commit(&self) -> bool {
        self.view == LeftView::Commit
    }

    /// The shell's answer to [`FilesEvent::Commit`].
    pub fn commit_finished(&mut self, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        self.commit.update(cx, |commit, cx| commit.commit_finished(result, window, cx));
    }

    fn set_view(&mut self, view: LeftView, window: &mut Window, cx: &mut Context<Self>) {
        if view == LeftView::Commit {
            self.show_commit(window, cx);
        } else {
            self.view = view;
            cx.notify();
        }
    }

    /// "Project | Commit (n)" at the top of the panel, with the collapse button on the right. As
    /// in PhpStorm, that button only shows while the pointer is over the panel; it keeps its
    /// place when hidden, so nothing moves when it appears.
    fn render_switch(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reveal = collapse::reveal("files-hide-reveal", self.hovered, window, cx);
        let count = self.commit.read(cx).changed_count();
        let tab = |id: &'static str, label: &'static str, view: LeftView, cx: &mut Context<Self>| {
            let active = self.view == view;
            ui::clickable(id)
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(24.))
                .px(px(10.))
                .rounded(theme::radius())
                .cursor_pointer()
                .text_color(if active { theme::text() } else { theme::muted() })
                .when(active, |t| t.bg(theme::raised()).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |t| t.hover(|s| s.bg(theme::hover())))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| this.set_view(view, window, cx)))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .px(px(8.))
            .pt(px(8.))
            .text_size(theme::font_small())
            .child(tab("left-view-project", "Project", LeftView::Project, cx))
            // Outside git there is nothing to commit: no Commit tab.
            .when(self.has_git(), |bar| bar.child(tab("left-view-commit", "Commit", LeftView::Commit, cx).when(count > 0, |t| {
                t.child(
                    div()
                        .px(px(5.))
                        .rounded(px(7.))
                        .bg(theme::border_input())
                        .text_size(theme::font_tiny())
                        .text_color(theme::text_soft())
                        .child(count.to_string()),
                )
            })))
            .child(div().flex_1())
            .child(collapse::revealed(
                ui::clickable("files-hide")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::hover()))
                    .child(ui::glyph(assets::ICON_PANEL_LEFT_CLOSE, theme::icon_size(), theme::muted()))
                    .tooltip(|window, cx| Tooltip::new("Hide").build(window, cx))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FilesEvent::Hide))),
                reveal,
            ))
    }

    // ----- search --------------------------------------------------------------------------

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = LeftView::Project;
        self.search_open = true;
        cx.notify();
        self.search_input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).value().to_string();
        // Whatever is still running is for an older query.
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_cancel = Arc::new(AtomicBool::new(false));
        self.search_generation += 1;
        if query.trim().is_empty() {
            self.results = None;
            cx.notify();
            return;
        }
        if self.results.is_none() {
            self.results = Some(Rc::new(SearchResults::searching()));
        }
        cx.notify();

        let generation = self.search_generation;
        let cancel = self.search_cancel.clone();
        let roots: Vec<PathBuf> = self.tree.roots().iter().map(|r| r.dir.clone()).collect();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let flag = cancel.clone();
            let (files, text) = cx
                .background_spawn(async move {
                    let files = search::find_files_cancellable(&roots, &query, FILE_LIMIT, &flag);
                    // One letter matches nearly every line; wait for a second one.
                    let text = if query.trim().chars().count() >= 2 {
                        search::find_text_cancellable(&roots, &query, TEXT_LIMIT, &flag)
                    } else {
                        Vec::new()
                    };
                    (files, text)
                })
                .await;
            this.update(cx, |this, cx| {
                // A newer query was typed while this one ran: drop the stale results.
                if this.search_generation != generation {
                    return;
                }
                this.results = Some(Rc::new(SearchResults::new(files, text)));
                this.results_scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(results) = &mut self.results else {
            return;
        };
        let results = Rc::make_mut(results);
        results.move_selection(down);
        if let Some(ix) = results.selected {
            self.results_scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.results.as_ref().and_then(|r| r.selected) else {
            return;
        };
        self.open_result(row, window, cx);
    }

    fn open_result(&mut self, row: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, at)) = self.results.as_ref().and_then(|r| r.target(row)) else {
            return;
        };
        if let Some(results) = &mut self.results {
            Rc::make_mut(results).selected = Some(row);
        }
        cx.emit(FilesEvent::Open { path, at, focus: true });
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| input.set_value("", window, cx));
        // set_value does not emit Change.
        self.query_changed(cx);
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        if self.search_open {
            self.search_open = false;
            cx.notify();
        }
    }

    // ----- rendering -----------------------------------------------------------------------

    /// The search box, sliding open below the Project | Commit switch (pushing the tree down)
    /// and fading in as it comes; `t` is how far open it is.
    fn render_search_box(&self, t: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let field = div()
            .relative()
            .top(px(-6.) * (1. - t))
            .opacity(t)
            .px(px(8.))
            .pt(px(8.))
            .pb(px(6.));
        let height = search_closed_gap() + (search_box_height() - search_closed_gap()) * t;
        div().flex_none().h(height).overflow_hidden().when(t > 0., |slot| slot.child(field.child(
            div()
                .id("search-box")
                .flex()
                .items_center()
                .gap(px(2.))
                .h(px(28.))
                .pl(px(8.))
                .pr(px(8.))
                .rounded(theme::radius())
                .bg(theme::input_bg())
                .border_1()
                .border_color(theme::border_input())
                // Up, Down and Escape belong to the result list while the box has focus.
                .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                    if this.results.is_some() {
                        this.move_selection(false, cx);
                        cx.stop_propagation();
                    }
                }))
                .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                    if this.results.is_some() {
                        this.move_selection(true, cx);
                        cx.stop_propagation();
                    }
                }))
                // Escape drops the query and puts the box away.
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.clear_search(window, cx);
                    this.close_search(cx);
                    window.blur(cx);
                    cx.stop_propagation();
                }))
                .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                .child(div().flex_1().min_w_0().child(
                    Input::new(&self.search_input).id("search").appearance(false).bordered(false).focus_bordered(false),
                ))
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::font_tiny())
                        .text_color(theme::muted())
                        .child(ui::search_shortcut()),
                ),
        )))
    }

    fn render_tree(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let changes = self.changes.clone();
        let selection = self.selection.clone();
        // Blue while the tree has the keyboard, grey while it is elsewhere, as in PhpStorm.
        let focused = self.tree_focus.contains_focused(window, cx);
        let branches: Vec<SharedString> = self
            .statuses
            .iter()
            .map(|status| match status {
                None => SharedString::default(),
                Some(s) if s.error.is_some() => "no git".into(),
                Some(s) => s.branch.clone().unwrap_or_else(|| "detached".into()).into(),
            })
            .collect();
        let mono = cx.theme().mono_font_family.clone();
        let view = cx.entity();
        let accent = theme::active_accent(cx).color();
        let disclosure = self.disclosure.frame(window, cx);

        div()
            .id("file-tree-box")
            .relative()
            .flex_1()
            .min_h_0()
            .track_focus(&self.tree_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_tree_key(event, window, cx)))
            .child(
                uniform_list("file-tree", rows.len(), move |range, _window, _cx| {
                    // Draws a row; `ix` is its number, which ids and clicks use.
                    let draw = |ix: usize, row: &Row| -> AnyElement {
                        let is_selected = selection.contains(&row.path);
                        let is_active = is_selected && focused;
                        let name_colour = match row.kind {
                            RowKind::File => match changes.of(&row.path) {
                                Some(Change::Modified) => Some(theme::amber_text()),
                                Some(Change::Added) => Some(theme::green_text()),
                                None => None,
                            },
                            _ => None,
                        }
                        // Ignored by git: dimmed, as it never goes into a commit.
                        .or(row.ignored.then(theme::muted));
                        let chevron = match row.kind {
                            RowKind::File => div().w(theme::chevron_size()).flex_none().into_any_element(),
                            _ => collapse::chevron(
                                ElementId::Name(format!("tree-chevron:{}", row.path.display()).into()),
                                row.expanded,
                                theme::muted(),
                            )
                            .into_any_element(),
                        };
                        // Folders are thin outline glyphs (the root in the workspace colour),
                        // files get their type icon.
                        let icon = match row.kind {
                            RowKind::Root(_) => {
                                ui::glyph(file_icons::for_folder(row.expanded), theme::icon_size(), accent)
                                    .into_any_element()
                            }
                            RowKind::Dir => {
                                ui::glyph(file_icons::for_folder(row.expanded), theme::icon_size(), theme::muted())
                                    .into_any_element()
                            }
                            RowKind::File => ui::file_icon(file_icons::for_file(&row.label)).into_any_element(),
                        };
                        let icon = div().flex_none().flex().when(row.ignored, |icon| icon.opacity(0.5)).child(icon);
                        let path = row.path.clone();
                        let kind = row.kind;
                        let click_view = view.clone();
                        let line = if is_active {
                            ui::fade(ui::eid("tree-row", ix), theme::selected(), theme::selected())
                                .text_color(theme::white())
                        } else if is_selected {
                            ui::fade(ui::eid("tree-row", ix), theme::raised(), theme::raised())
                        } else {
                            ui::fade_row(ui::eid("tree-row", ix), theme::hover())
                        }
                        .group("tree-row")
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(theme::tree_row_height())
                        .w_full()
                        .pl(px(6.) + theme::tree_indent() * row.depth as f32)
                        .pr(px(8.))
                        .rounded(theme::radius_row())
                        .whitespace_nowrap();
                        let line = line
                            .child(chevron)
                            .child(icon)
                            .on_click({
                                let path = path.clone();
                                move |event, window, cx| {
                                    click_view.update(cx, |this, cx| this.click_row(&path, kind, event, window, cx));
                                }
                            })
                            .on_mouse_down(MouseButton::Right, {
                                let (view, path) = (view.clone(), path.clone());
                                move |event, window, cx| {
                                    let at = event.position;
                                    view.update(cx, |this, cx| {
                                        this.tree_focus.focus(window, cx);
                                        this.open_menu(path.clone(), kind, at, cx)
                                    });
                                }
                            });
                        let line = match row.kind {
                            RowKind::Root(repo) => {
                                let button_view = view.clone();
                                // The name has priority: it keeps its full width while the
                                // branch is there, the branch shortens with an ellipsis, and
                                // when not even a few characters of it fit it wraps onto a
                                // second line that the row's height cuts off. Only then does
                                // the name itself shorten.
                                line.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .flex_1()
                                        .min_w_0()
                                        .h(theme::tree_row_height())
                                        .overflow_hidden()
                                        .gap_x(px(6.))
                                        .child(
                                            div()
                                                .h(theme::tree_row_height())
                                                .flex()
                                                .items_center()
                                                .flex_shrink(1.)
                                                .min_w_0()
                                                .max_w_full()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(div().truncate().child(SharedString::from(row.label.clone()))),
                                        )
                                        .child(
                                            div()
                                                .h(theme::tree_row_height())
                                                .flex()
                                                .items_center()
                                                .justify_end()
                                                .flex_grow(1.)
                                                .flex_shrink(1.)
                                                .flex_basis(px(0.))
                                                .min_w(theme::branch_min_width())
                                                .font_family(mono.clone())
                                                .text_size(theme::font_tiny())
                                                .text_color(theme::muted())
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(branches.get(repo).cloned().unwrap_or_default()),
                                                ),
                                        ),
                                )
                                .child(
                                    // Over the end of the row, so that it takes no room from the
                                    // branch while it is hidden.
                                    ui::clickable(ui::eid("repo-menu", repo))
                                        .absolute()
                                        .right(px(4.))
                                        .top(px(3.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(18.))
                                        .rounded(px(4.))
                                        .bg(theme::raised())
                                        .invisible()
                                        .group_hover("tree-row", |s| s.visible())
                                        .hover(|s| s.bg(theme::border_input()))
                                        .child(ui::glyph(assets::ICON_MORE, px(14.), theme::text_soft()))
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            let at = window.mouse_position();
                                            button_view
                                                .update(cx, |this, cx| this.open_menu(path.clone(), kind, at, cx));
                                        }),
                                )
                            }
                            _ => line.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when_some(name_colour.filter(|_| !is_active), |name, colour| {
                                        name.text_color(colour)
                                    })
                                    .child(SharedString::from(row.label.clone())),
                            ),
                        };
                        // The list gives each row its full width; the 6 px at the sides
                        // are padding of this wrapper, not margin of the row.
                        div().w_full().h(theme::tree_row_height()).px(px(6.)).child(line).into_any_element()
                    };
                    range
                        .map(|ix| match &disclosure {
                            Some(frame) => frame.uniform_row(
                                ix,
                                draw(ix, &rows[ix]),
                                theme::tree_row_height(),
                                theme::panel(),
                                |n, row| draw(GHOST_ROWS + n, row),
                            ),
                            None => draw(ix, &rows[ix]),
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.tree_scroll)
                .size_full(),
            )
            .child(ui::scrollbar(&self.tree_scroll, true))
            .when_some(self.speed_search.clone().filter(|_| focused), |tree, query| {
                let colour = if self.speed_search_fails() { theme::red_text() } else { theme::text() };
                tree.child(
                    div()
                        .id("tree-speed-search")
                        .absolute()
                        .top(px(4.))
                        .right(px(12.))
                        .max_w(px(220.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(24.))
                        .px(px(8.))
                        .rounded(theme::radius_row())
                        .bg(theme::raised())
                        .border_1()
                        .border_color(theme::border_input())
                        .shadow_md()
                        .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                        .child(div().truncate().text_color(colour).child(query)),
                )
            })
    }

    fn render_results(&self, results: &Rc<SearchResults>, cx: &mut Context<Self>) -> impl IntoElement {
        let results = results.clone();
        let repo_names: Rc<Vec<String>> = Rc::new(self.tree.roots().iter().map(|r| r.name.clone()).collect());
        let mono = cx.theme().mono_font_family.clone();
        let view = cx.entity();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                uniform_list("search-results", results.rows.len(), move |range, _window, _cx| {
                    range
                        .map(|ix| {
                            let row = &results.rows[ix];
                            let selected = results.selected == Some(ix);
                            let openable = !matches!(row, SearchRow::Header(_) | SearchRow::Info(_));
                            let view = view.clone();
                            let line = ui::clickable(ui::eid("result", ix))
                                .h(theme::tree_row_height())
                                .w_full()
                                .rounded(theme::radius_row())
                                .flex()
                                .flex_col()
                                .justify_center()
                                .map(|line| {
                                    if selected {
                                        line.bg(theme::selected())
                                    } else if openable {
                                        line.hover(|s| s.bg(theme::hover()))
                                    } else {
                                        line
                                    }
                                })
                                .child(search_view::render_row(row, &results, &repo_names, &mono))
                                .when(openable, |line| {
                                    line.cursor_pointer().on_click(move |_, window, cx| {
                                        view.update(cx, |this, cx| this.open_result(ix, window, cx));
                                    })
                                });
                            div().w_full().h(theme::tree_row_height()).px(px(6.)).child(line)
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.results_scroll)
                .size_full(),
            )
            .child(ui::scrollbar(&self.results_scroll, true))
    }

    fn render_menu(&self, menu: &TreeMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let TreeMenu { path, selection, kind, at, paste, git } = menu;
        let (kind, at) = (*kind, *at);
        // Several rows selected: Copy, Copy Path, Add to Claude and Delete take them all; New
        // and Paste go by the clicked row; Git is for one row only.
        let many = !selection.is_empty();
        let targets: Vec<PathBuf> = if many { selection.clone() } else { vec![path.clone()] };
        let title = match kind {
            _ if many => format!("{} items", selection.len()),
            RowKind::Root(repo) => self.tree.roots().get(repo).map(|r| r.name.clone()).unwrap_or_default(),
            _ => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        let folder = Self::folder_for(path, kind);
        let rel = self.root_of(path).and_then(|(_, root)| relative(path, &root.dir)).filter(|rel| !rel.is_empty());
        let rels: Option<Vec<String>> = targets
            .iter()
            .map(|p| self.root_of(p).and_then(|(_, root)| relative(p, &root.dir)).filter(|rel| !rel.is_empty()))
            .collect();
        let item = |id: &'static str, label: &'static str, hint: String, cx: &mut Context<Self>, action: MenuAction| {
            ui::menu_row(id, false).child(div().flex_1().child(label)).child(ui::menu_hint(hint)).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.menu = None;
                    action(this, window, cx);
                    cx.notify();
                },
            ))
        };
        let disabled =
            |id: &'static str, label: &'static str| ui::menu_row_disabled(id).child(div().flex_1().child(label));

        let new_file = {
            let folder = folder.clone();
            item(
                "tree-new-file",
                "New File…",
                String::new(),
                cx,
                Box::new(move |this, window, cx| this.new_entry(NewKind::File, folder.clone(), window, cx)),
            )
        };
        let new_dir = {
            let folder = folder.clone();
            item(
                "tree-new-dir",
                "New Directory…",
                String::new(),
                cx,
                Box::new(move |this, window, cx| this.new_entry(NewKind::Directory, folder.clone(), window, cx)),
            )
        };
        let copy = {
            let targets = targets.clone();
            item(
                "tree-copy",
                "Copy",
                String::new(),
                cx,
                Box::new(move |_, _, cx| file_menu::copy_files(&targets, cx)),
            )
        };
        let copy_path = {
            let text = targets.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
            item(
                "tree-copy-path",
                "Copy Path",
                String::new(),
                cx,
                Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
            )
        };
        let copy_relative = rels.map(|rels| rels.join("\n")).map(|rel| {
            item(
                "tree-copy-relative",
                "Copy Relative Path",
                String::new(),
                cx,
                Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(rel.clone()))),
            )
        });
        let paste_row = if paste.is_empty() {
            disabled("tree-paste", "Paste").into_any_element()
        } else {
            let hint = match paste.as_slice() {
                [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                many => format!("{} items", many.len()),
            };
            let (folder, sources) = (folder.clone(), paste.clone());
            item(
                "tree-paste",
                "Paste",
                hint,
                cx,
                Box::new(move |this, window, cx| this.paste(folder.clone(), sources.clone(), window, cx)),
            )
            .into_any_element()
        };
        let add_to_claude = {
            let targets = targets.clone();
            item(
                "tree-add-to-claude",
                "Add to Claude",
                String::new(),
                cx,
                Box::new(move |_, _, cx| cx.emit(FilesEvent::AddToClaude(targets.clone()))),
            )
        };
        let git_rows: Vec<AnyElement> = match git {
            _ if many => Vec::new(),
            None => Vec::new(),
            Some((root, changes)) => {
                let mut rows = Vec::new();
                let rel = rel.clone().unwrap_or_default();
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .pb(px(4.))
                        .text_size(theme::font_tiny())
                        .text_color(theme::muted())
                        .child(ui::glyph(assets::ICON_GIT, px(12.), theme::muted()))
                        .child(format!("Git · {}", root.name))
                        .into_any_element(),
                );
                let target = LogTarget {
                    repo: root.clone(),
                    path: Some(rel.clone()).filter(|r| !r.is_empty()),
                    is_file: kind == RowKind::File,
                };
                let history_label = if target.path.is_none() { "Show Git Log" } else { "Show Git History" };
                rows.push(
                    item(
                        "tree-history",
                        history_label,
                        String::new(),
                        cx,
                        Box::new(move |_, _, cx| cx.emit(FilesEvent::ShowGitLog(target.clone()))),
                    )
                    .into_any_element(),
                );
                let own_change = changes.iter().find(|change| kind == RowKind::File && change.path == rel).cloned();
                rows.push(match own_change {
                    Some(change) => {
                        let root = root.clone();
                        item(
                            "tree-diff",
                            "Show Diff",
                            String::new(),
                            cx,
                            Box::new(move |_, _, cx| {
                                cx.emit(FilesEvent::OpenDiff { repo: root.clone(), file: change.clone() })
                            }),
                        )
                        .into_any_element()
                    }
                    None if kind == RowKind::File => disabled("tree-diff", "Show Diff").into_any_element(),
                    None => div().into_any_element(),
                });
                rows.push(if changes.is_empty() {
                    disabled("tree-rollback", "Rollback…").into_any_element()
                } else {
                    let files = vec![(root.clone(), changes.clone())];
                    let hint = if kind == RowKind::File { String::new() } else { changes.len().to_string() };
                    item(
                        "tree-rollback",
                        "Rollback…",
                        hint,
                        cx,
                        Box::new(move |_, _, cx| cx.emit(FilesEvent::Rollback(files.clone()))),
                    )
                    .into_any_element()
                });
                rows
            }
        };
        // Repo roots are never deleted; with several rows, what is inside a selected folder goes
        // with the folder.
        let doomed = if many { self.selection.top_level(&self.rows) } else { vec![path.clone()] };
        let deletable = if many { !doomed.is_empty() } else { !matches!(kind, RowKind::Root(_)) };
        let delete = deletable.then(|| {
            let label = if file_menu::TRASH { "Move to Trash…" } else { "Delete…" };
            let hint = if many { doomed.len().to_string() } else { String::new() };
            item(
                "tree-delete",
                label,
                hint,
                cx,
                Box::new(move |this, window, cx| this.request_delete(doomed.clone(), window, cx)),
            )
            .text_color(theme::red_text())
        });

        deferred(
            anchored().position(at).snap_to_window_with_margin(px(8.)).child(
                ui::popup()
                    .w(px(240.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(ui::menu_title(title))
                    .child(new_file)
                    .child(new_dir)
                    .child(ui::menu_separator())
                    .child(copy)
                    .child(copy_path)
                    .children(copy_relative)
                    .child(paste_row)
                    .child(ui::menu_separator())
                    .child(add_to_claude)
                    .when(!git_rows.is_empty(), |menu| menu.child(ui::menu_separator()).children(git_rows))
                    .when_some(delete, |menu, delete| menu.child(ui::menu_separator()).child(delete)),
            ),
        )
        .with_priority(1)
    }
}

/// "\"a.php\"", "the folder \"app\" and everything in it", or "\"a.php\", \"b.php\" and 3 more
/// items" for the delete dialog.
fn describe(paths: &[PathBuf]) -> String {
    let name = |path: &PathBuf| format!("\"{}\"", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
    match paths {
        [one] if one.is_dir() => format!("the folder {} and everything in it", name(one)),
        [one] => name(one),
        many => {
            let shown: Vec<String> = many.iter().take(2).map(name).collect();
            let rest = many.len() - shown.len();
            let folders = if many.iter().any(|p| p.is_dir()) { ", with everything in the folders," } else { "" };
            match rest {
                0 => format!("{} and {}{folders}", shown[0], shown[1]),
                _ => format!("{} and {rest} more item{}{folders}", shown.join(", "), if rest == 1 { "" } else { "s" }),
            }
        }
    }
}

/// `path` relative to `root` with `/` between the parts, as git writes paths; empty for the root.
fn relative(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    Some(rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

/// The search box's full height: its 28 px field and the padding around it.
fn search_box_height() -> Pixels { px(8. + 28. + 6.) }

/// The room between the Project | Commit switch and the tree while the search box is shut.
fn search_closed_gap() -> Pixels { px(8.) }

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Asked every frame, also under Commit, so the motion keeps its state.
        let search_id = ui::eid("files-search", cx.entity_id().as_u64() as usize);
        let search_t = collapse::openness(search_id, self.search_open, window, cx);
        let panel = div()
            .id("files-panel")
            .size_full()
            .flex()
            .flex_col()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(self.render_switch(window, cx));
        if self.view == LeftView::Commit {
            return panel.child(div().flex_1().min_h_0().child(self.commit.clone()));
        }
        panel
            // Fully shut, only the gap is left: the field is out, so nothing can focus or click it.
            .child(self.render_search_box(search_t, cx))
            .map(|panel| match self.results.clone() {
                Some(results) => panel.child(self.render_results(&results, cx)),
                None => panel.child(self.render_tree(window, cx)),
            })
            .when_some(self.menu.as_ref(), |panel, menu| panel.child(self.render_menu(menu, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{speed_search_match, SearchStep};

    const ROWS: [&str; 6] = ["backend", "app", "errors", "resources / views / auth", "routes", "README.md"];

    #[test]
    fn speed_search_prefers_names_that_start_with_the_text() {
        let find = |query: &str, from: Option<usize>| speed_search_match(&ROWS, query, from, SearchStep::Here);
        assert_eq!(find("ro", None), Some(4));
        assert_eq!(find("RO", None), Some(4), "case is ignored");
        assert_eq!(find("views", None), Some(3), "a part of a joined folder row");
        assert_eq!(find("rors", None), Some(2), "else anywhere in the name");
        assert_eq!(find("r", Some(4)), Some(4), "the selected row stays when it matches");
        assert_eq!(find("b", Some(5)), Some(0), "wraps around");
        assert_eq!(find("zzz", None), None);
        assert_eq!(find("", None), None);
    }

    #[test]
    fn up_and_down_step_through_the_matches() {
        let step = |from: usize, step| speed_search_match(&ROWS, "r", Some(from), step);
        assert_eq!(step(3, SearchStep::Next), Some(4));
        assert_eq!(step(4, SearchStep::Next), Some(5));
        assert_eq!(step(5, SearchStep::Next), Some(3), "wraps; `errors` only has an r inside");
        assert_eq!(step(3, SearchStep::Previous), Some(5));
        assert_eq!(speed_search_match(&ROWS, "rors", Some(2), SearchStep::Next), Some(2), "the only match");
    }
}
