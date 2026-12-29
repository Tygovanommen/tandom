//! The Files panel of one ticket, with a "Project | Commit" switch at the top as PhpStorm's
//! left tool windows: Project is the file tree (one root per repo); Commit is the Commit tool
//! window (`commit_panel.rs`). File and text search lives in its own popup (`search_modal.rs`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::notification::Notification;
use crate::access::{self, Explained as _};
use crate::toast::{Countdown as _, LONG};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FileChange, RepoStatus};

use crate::theme::px;
use crate::collapse::{self, Disclosure, PanelHover};
use crate::commit_panel::{CommitPanel, CommitPanelEvent, CommitRequest};
use crate::file_menu::{self, NameDialog, NameEvent, NewKind};
use crate::git_log::LogTarget;
use crate::file_tree::{self, Change, Changes, RepoRoot, Row, RowKind, Selection, TreeModel};
use crate::{assets, file_icons, theme, ui};

/// Row numbers given to the rows of a closing folder while they fade, so their ids do not
/// clash with the rows of the list.
const GHOST_ROWS: usize = 1 << 20;

pub enum FilesEvent {
    /// Open this file in the editor; with a 1-based line and column to jump to. `focus`: move
    /// the cursor into it (a single click in the tree leaves it in the tree, as in PhpStorm).
    Open { path: PathBuf, at: Option<(usize, usize)>, focus: bool },
    /// A folder was opened or closed (for remembering the tree between runs).
    TreeChanged,
    /// Files or folders were moved in the tree (from, to): open tabs go along.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// Files or folders were deleted in the tree: their tabs close.
    Deleted(Vec<PathBuf>),
    /// From the Commit view: show the diff of a changed file.
    OpenDiff { repo: RepoRoot, file: FileChange },
    /// From the Commit view: commit (and push) the ticked files.
    Commit(CommitRequest),
    /// From the Commit view: roll these files back (after asking).
    Rollback(Vec<(RepoRoot, Vec<FileChange>)>),
    /// From the Commit view's banner of a merge in progress: Resolve…, Continue, Abort….
    Conflicts(crate::conflicts_dialog::ConflictAction),
    /// From the Commit view: the Checks tab.
    OpenChecks,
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
    /// "Local History" in the tree's menu: the earlier versions of this file.
    ShowLocalHistory(PathBuf),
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

/// The folder that takes the dragged files when they are let go now.
struct DropTarget {
    dir: PathBuf,
    /// Opens the folder when the pointer stays on it.
    _open: Option<Task<()>>,
}

/// How long dragged files are held over a closed folder before it opens.
const DROP_OPENS: Duration = Duration::from_millis(600);

/// Which view the panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftView {
    Project,
    Commit,
}

pub struct FilesPanel {
    view: LeftView,
    commit: Entity<CommitPanel>,
    tree: TreeModel,
    rows: Rc<Vec<Row>>,
    loading: Vec<PathBuf>,
    statuses: Vec<Option<RepoStatus>>,
    changes: Rc<Changes>,
    active_file: Option<PathBuf>,
    /// An agent shows this file or folder; its row may still have to be read.
    revealing: Option<PathBuf>,
    /// The row an agent showed last: kept in view, instead of the active file, while selected.
    revealed: Option<PathBuf>,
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
    /// Files are dragged over the tree.
    drop_target: Option<DropTarget>,
    /// The open right-click menu of the tree.
    menu: Option<TreeMenu>,
    /// The New File / New Directory dialog's events.
    dialog_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FilesEvent> for FilesPanel {}

impl ui::MenuOwner for FilesPanel {
    fn close_menu(&mut self) {
        self.menu = None;
    }
}

impl FilesPanel {
    pub fn new(repos: Vec<RepoRoot>, expanded: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let commit = cx.new(|cx| CommitPanel::new(repos.clone(), window, cx));
        let tree_focus = cx.focus_handle();
        let subscriptions = vec![
            cx.on_blur(&tree_focus, window, |this, _, cx| this.end_speed_search(cx)),
            cx.subscribe_in(&commit, window, |this, _, event: &CommitPanelEvent, window, cx| {
                cx.emit(match event {
                    CommitPanelEvent::OpenDiff { repo, file } => {
                        FilesEvent::OpenDiff { repo: repo.clone(), file: file.clone() }
                    }
                    CommitPanelEvent::Commit(request) => FilesEvent::Commit(request.clone()),
                    CommitPanelEvent::Rollback(files) => FilesEvent::Rollback(files.clone()),
                    CommitPanelEvent::OpenChecks => FilesEvent::OpenChecks,
                    CommitPanelEvent::Refresh => FilesEvent::RefreshGit,
                    CommitPanelEvent::Conflicts(action) => FilesEvent::Conflicts(action.clone()),
                    CommitPanelEvent::MessageGenerated(result) => FilesEvent::CommitMessageGenerated(result.clone()),
                    CommitPanelEvent::OpenFile(path) => FilesEvent::Open { path: path.clone(), at: None, focus: true },
                    CommitPanelEvent::ShowGitLog(target) => FilesEvent::ShowGitLog(target.clone()),
                    CommitPanelEvent::AddToClaude(paths) => FilesEvent::AddToClaude(paths.clone()),
                    CommitPanelEvent::Delete(paths) => return this.request_delete(paths.clone(), window, cx),
                    CommitPanelEvent::Ignore { repo, path } => return this.ignore(repo.dir.clone(), path.clone(), window, cx),
                })
            }),
            // The changed-file count on the switch follows the panel.
            cx.observe(&commit, |_, _, cx| cx.notify()),
        ];
        let statuses = vec![None; repos.len()];
        let mut this = FilesPanel {
            view: LeftView::Project,
            commit,
            tree: TreeModel::new(repos, expanded),
            rows: Rc::new(Vec::new()),
            loading: Vec::new(),
            statuses,
            changes: Rc::new(Changes::default()),
            active_file: None,
            revealing: None,
            revealed: None,
            selection: Selection::default(),
            tree_focus,
            speed_search: None,
            tree_scroll: UniformListScrollHandle::new(),
            disclosure: Disclosure::default(),
            opening: None,
            drop_target: None,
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
        let dirs: Vec<_> = self.tree.missing().into_iter().filter(|d| !self.loading.contains(d)).map(|dir| (dir, None)).collect();
        self.load(dirs, cx);
    }

    /// Reads every open folder again (after Claude or another program changed files); one that
    /// was not changed since it was read is skipped (`file_tree::reload_dir`).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<_> = self
            .tree
            .loaded()
            .into_iter()
            .filter(|d| !self.loading.contains(d))
            .map(|dir| {
                let known = self.tree.known(&dir);
                (dir, known)
            })
            .collect();
        self.load(dirs, cx);
    }

    /// Reads `dirs`, each with what it was read as before (if anything).
    fn load(&mut self, dirs: Vec<(PathBuf, Option<file_tree::Known>)>, cx: &mut Context<Self>) {
        if dirs.is_empty() {
            return;
        }
        self.loading.extend(dirs.iter().map(|(dir, _)| dir.clone()));
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    dirs.into_iter()
                        .map(|(dir, known)| {
                            let read = file_tree::reload_dir(&dir, known.as_ref().map(|(stamp, nodes)| (stamp, nodes.as_slice())));
                            (read, dir)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                let before = this.rows.clone();
                // Only a folder that was just clicked open, read on its own, slides open.
                let opened = match (&this.opening, loaded.as_slice()) {
                    (Some(opening), [(_, dir)]) if opening == dir => this.opening.take(),
                    _ => None,
                };
                let mut changed = false;
                for (read, dir) in loaded {
                    this.loading.retain(|d| *d != dir);
                    if let Some((nodes, stamp)) = read {
                        changed |= this.tree.set_children(dir, nodes, stamp);
                    }
                }
                // A refresh that found every folder as it was leaves the rows, the scroll position
                // and a folder that is sliding open alone.
                if !changed && opened.is_none() {
                    return;
                }
                this.rebuild_rows();
                this.select_revealed();
                if let Some(dir) = opened {
                    this.disclose(&dir, &before);
                }
                // Not under files that are dragged over the tree: the folder would slip away.
                if this.drop_target.is_none() {
                    this.scroll_to_active();
                }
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

    /// An agent shows the user `path`: the tree opens down to it and selects it. Its row may
    /// come only after the folders are read ([`Self::revealed`]).
    pub fn reveal_for_agent(&mut self, path: &Path, is_dir: bool, cx: &mut Context<Self>) {
        self.view = LeftView::Project;
        self.speed_search = None;
        if is_dir {
            self.tree.reveal_dir(path);
        } else {
            self.tree.reveal(path);
        }
        self.revealing = Some(path.to_path_buf());
        self.revealed = None;
        self.rebuild_rows();
        self.select_revealed();
        self.scroll_to_active();
        self.load_missing(cx);
        // a file that was just made is not in the rows yet
        self.refresh(cx);
        cx.emit(FilesEvent::TreeChanged);
        cx.notify();
    }

    /// Whether the row of the last [`Self::reveal_for_agent`] was found.
    pub fn revealed(&self) -> bool {
        self.revealing.is_none()
    }

    /// Gives up on a row that did not come, so it is not selected at some later moment.
    pub fn stop_revealing(&mut self) {
        self.revealing = None;
    }

    fn select_revealed(&mut self) {
        let Some(path) = &self.revealing else {
            return;
        };
        if let Some(ix) = file_tree::row_of(&self.rows, path) {
            let row = self.rows[ix].path.clone();
            self.selection.select(&row);
            self.revealed = Some(row);
            self.revealing = None;
        }
    }

    /// Folders of the tree are being read.
    pub fn is_loading(&self) -> bool {
        !self.loading.is_empty()
    }

    /// The tree as the user sees it, for an agent; paths are taken from `base`.
    pub fn describe(&self, base: &Path, max: usize) -> String {
        file_tree::describe_rows(&self.rows, base, &self.changes, &self.selection, self.active_file.as_deref(), max)
    }

    /// The entries of one folder (`file_tree::load_dir`) the same way.
    pub fn describe_nodes(&self, nodes: Vec<file_tree::Node>, base: &Path, max: usize) -> String {
        let open = self.tree.expanded_dirs();
        let rows: Vec<Row> = nodes
            .into_iter()
            .map(|node| Row {
                expanded: node.is_dir && open.contains(&node.path),
                path: node.path,
                label: node.label,
                depth: 0,
                kind: if node.is_dir { RowKind::Dir } else { RowKind::File },
                ignored: node.ignored,
            })
            .collect();
        file_tree::describe_rows(&rows, base, &self.changes, &self.selection, self.active_file.as_deref(), max)
    }

    fn scroll_to_active(&self) {
        let revealed = self.revealed.as_ref().filter(|path| self.selection.lead() == Some(path.as_path()));
        let Some(file) = revealed.or(self.active_file.as_ref()) else {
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

    /// Puts the keyboard in what the panel shows: the tree, or the list of changes.
    pub fn focus_active(&self, window: &mut Window, cx: &mut App) {
        match self.view {
            LeftView::Commit => self.commit.read(cx).list_focus().focus(window, cx),
            _ => self.tree_focus.focus(window, cx),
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
            crate::ui::dialog(d).title(SharedString::from(kind.title()))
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
                    window.push_notification(Notification::error(message).closes_after(LONG), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    // ----- dropping files on a folder ------------------------------------------------------

    /// Files are dragged somewhere in the window; `bounds` is the tree. The row under the
    /// pointer gives the folder they go in, below the rows it is the only root there is.
    fn drag_over(&mut self, paths: &[PathBuf], at: Point<Pixels>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !bounds.contains(&at) {
            return self.end_drag_over(cx);
        }
        let list = self.tree_scroll.0.borrow().base_handle.clone();
        let (edge, step) = (theme::tree_row_height(), theme::tree_row_height() / 2.);
        // Near the top or bottom the tree scrolls; the system keeps reporting a still pointer.
        let mut offset = list.offset();
        if at.y < bounds.top() + edge {
            offset.y = (offset.y + step).min(px(0.));
        } else if at.y > bounds.bottom() - edge {
            offset.y = (offset.y - step).max(-list.max_offset().y).min(px(0.));
        }
        if offset != list.offset() {
            list.set_offset(offset);
            cx.notify();
        }
        let row = self.rows.get(((at.y - bounds.top() - offset.y) / theme::tree_row_height()) as usize);
        let dir = match (row, self.tree.roots()) {
            (Some(row), _) => Some(Self::folder_for(&row.path, row.kind)),
            (None, [root]) => Some(root.dir.clone()),
            _ => None,
        };
        let Some(dir) = dir.filter(|dir| file_tree::drop_on(self.tree.roots(), dir, paths).is_some()) else {
            return self.end_drag_over(cx);
        };
        if self.drop_target.as_ref().is_some_and(|target| target.dir == dir) {
            return;
        }
        let closed = row.is_some_and(|row| row.kind != RowKind::File && !row.expanded);
        let open = closed.then(|| {
            let dir = dir.clone();
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(DROP_OPENS).await;
                this.update(cx, |this, cx| {
                    if this.rows.iter().any(|row| row.path == dir && !row.expanded) {
                        this.toggle_dir(&dir, cx);
                    }
                })
                .ok();
            })
        });
        self.drop_target = Some(DropTarget { dir, _open: open });
        cx.notify();
    }

    fn end_drag_over(&mut self, cx: &mut Context<Self>) {
        if self.drop_target.take().is_some() {
            cx.notify();
        }
    }

    /// The dragged files were let go over the tree: files of the tree move, others are copied.
    fn drop_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(DropTarget { dir, .. }) = self.drop_target.take() else {
            return;
        };
        cx.notify();
        match file_tree::drop_on(self.tree.roots(), &dir, &paths) {
            Some(file_tree::Drop::Move) => self.move_files(dir, paths, window, cx),
            Some(file_tree::Drop::Copy) => self.paste(dir, paths, window, cx),
            None => {}
        }
    }

    fn move_files(&mut self, dir: PathBuf, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (moves, error) = cx.background_spawn(async move { api::move_into(&dir, &paths) }).await;
            this.update_in(cx, |this, window, cx| {
                if let Some((_, first)) = moves.first() {
                    // First: a tab with unsaved text must not be saved to where the file was.
                    cx.emit(FilesEvent::Moved(moves.clone()));
                    this.tree.moved(&moves);
                    this.selection.select(first);
                    for (_, to) in &moves[1..] {
                        this.selection.toggle(to);
                    }
                    this.show_new(Some(first), cx);
                }
                if let Some(message) = error {
                    window.push_notification(Notification::error(message).closes_after(LONG), cx);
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
        ui::confirm(title, text, "delete-cancel")
            .width(px(440.))
            .action("delete-confirm", confirm, ui::ButtonKind::Danger, move |window, cx| {
                let paths = paths.clone();
                view.update(cx, |this, cx| this.delete(paths, window, cx));
            })
            .open(window, cx);
    }

    /// "Add to .gitignore" of a new file in the Commit view; git state is read again after.
    fn ignore(&mut self, repo: PathBuf, path: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::git_ignore(&repo, &path) }).await;
            this.update_in(cx, |this, window, cx| {
                this.show_new(None, cx);
                cx.emit(FilesEvent::RefreshGit);
                if let Err(error) = result {
                    window.push_notification(Notification::error(error.message).closes_after(LONG), cx);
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
            let (deleted, errors) = cx
                .background_spawn(async move {
                    let (mut deleted, mut errors) = (Vec::new(), Vec::new());
                    for path in paths {
                        match file_menu::move_to_trash(&path) {
                            Ok(()) => deleted.push(path),
                            Err(message) => errors.push(message),
                        }
                    }
                    (deleted, errors)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if !deleted.is_empty() {
                    cx.emit(FilesEvent::Deleted(deleted));
                }
                this.show_new(None, cx);
                for message in errors {
                    window.push_notification(Notification::error(message).closes_after(LONG), cx);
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

    /// The Commit view, which agentic mode shows in a panel of its own.
    pub fn commit_panel(&self) -> Entity<CommitPanel> {
        self.commit.clone()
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

    /// "Files | Commit n" at the top of the panel, with the hide button on the right while the
    /// pointer is over the panel.
    fn render_switch(&self, hover: &PanelHover, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.commit.read(cx).changed_count();
        let tab = |id: &'static str, label: &'static str, view: LeftView, cx: &mut Context<Self>| {
            let active = self.view == view;
            ui::clickable(id)
                .flex()
                .items_center()
                .gap(px(7.))
                .h(px(26.))
                .px(px(10.))
                .rounded(theme::radius())
                .cursor_pointer()
                .tab(label, active)
                .text_color(if active { theme::text() } else { theme::muted() })
                .when(active, |t| t.bg(theme::raised()).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |t| t.hover(|s| s.bg(theme::hover())))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| this.set_view(view, window, cx)))
        };
        let hide = ui::tool_button("files-hide", assets::ICON_PANEL_LEFT_CLOSE)
            .aria_label("Hide the files panel")
            .explain("Hide")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(FilesEvent::Hide)));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(theme::tab_bar_height())
            .px(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .child(tab("left-view-project", "Files", LeftView::Project, cx))
            // Outside git there is nothing to commit: no Commit tab.
            .when(self.has_git(), |bar| bar.child(tab("left-view-commit", "Commit", LeftView::Commit, cx).when(count > 0, |t| {
                t.child(
                    div().text_size(theme::font_tiny()).font_weight(FontWeight::MEDIUM).text_color(theme::muted()).child(count.to_string()),
                )
            })))
            .child(div().flex_1())
            .child(hover.reveal(hide, window, cx))
    }

    // ----- rendering -----------------------------------------------------------------------

    fn render_tree(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let changes = self.changes.clone();
        let selection = self.selection.clone();
        // What dragging a selected row takes along.
        let selected_paths = self.selection.top_level(&self.rows);
        let focused = self.tree_focus.contains_focused(window, cx);
        // The row the keyboard is on.
        let lead = self.selection.lead().filter(|_| focused).map(|path| path.to_path_buf());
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
        let disclosure = self.disclosure.frame(window, cx);
        // The folder dragged files go in is tinted, with all that is in it.
        let drop_dir = self.drop_target.as_ref().filter(|_| cx.has_active_drag()).map(|target| target.dir.clone());
        let drop_tint = theme::active_accent(cx).color().opacity(0.18);

        div()
            .id("file-tree-box")
            .relative()
            .flex_1()
            .min_h_0()
            .track_focus(&crate::access::list_focus(&self.tree_focus, window, cx))
            .role(Role::Tree)
            .aria_label("Files")
            .when(focused && lead.is_none() && access::keyboard(window), access::ring)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_tree_key(event, window, cx)))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, window, cx| {
                let paths = event.drag(cx).paths().to_vec();
                this.drag_over(&paths, event.event.position, event.bounds, window, cx);
            }))
            .on_file_drop_exit(cx.listener(|this, _, _, cx| this.end_drag_over(cx)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.drop_files(paths.paths().to_vec(), window, cx)))
            .child(
                uniform_list("file-tree", rows.len(), move |range, _window, _cx| {
                    // Draws a row; `ix` is its number, which ids and clicks use.
                    let draw = |ix: usize, row: &Row| -> AnyElement {
                        let is_selected = selection.contains(&row.path);
                        let name_colour = match row.kind {
                            RowKind::File => match changes.of(&row.path) {
                                Some(Change::Modified) => Some(theme::blue_text()),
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
                        // Folders are thin outline glyphs,
                        // files get their type icon.
                        let icon = match row.kind {
                            // the chevron and the bold name say enough
                            RowKind::Root(_) => None,
                            RowKind::Dir => Some(ui::glyph(file_icons::for_folder(false), px(14.), theme::muted()).into_any_element()),
                            RowKind::File => Some(ui::file_icon(file_icons::for_file(&row.label)).into_any_element()),
                        };
                        let icon = icon.map(|icon| div().flex_none().flex().when(row.ignored, |i| i.opacity(0.5)).child(icon));
                        let path = row.path.clone();
                        let kind = row.kind;
                        let click_view = view.clone();
                        let line = if is_selected {
                            ui::fade(ui::eid("tree-row", ix), theme::selected(), theme::selected())
                        } else {
                            ui::fade_row(ui::eid("tree-row", ix), theme::hover())
                        }
                        .group("tree-row")
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .h(theme::tree_row_height())
                        .w_full()
                        .pl(px(6.) + theme::tree_indent() * row.depth as f32)
                        .pr(px(10.))
                        .rounded(theme::radius())
                        .whitespace_nowrap()
                        .list_row(Role::TreeItem, row.label.clone(), is_selected, lead.as_ref() == Some(&row.path))
                        .aria_level(row.depth + 1)
                        .when(row.kind != RowKind::File, |line| line.aria_expanded(row.expanded))
                        .aria_description(match row.kind {
                            RowKind::File => match changes.of(&row.path) {
                                Some(Change::Modified) => "modified",
                                Some(Change::Added) => "added",
                                None => "",
                            },
                            _ => "",
                        });
                        let dragged = if selected_paths.contains(&row.path) {
                            selected_paths.clone()
                        } else {
                            vec![row.path.clone()]
                        };
                        let line = drag_files(line, dragged)
                            .child(chevron)
                            .children(icon)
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
                                        .in_list()
                                        .aria_label("More")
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
                                    .when_some(name_colour, |name, colour| {
                                        name.text_color(colour)
                                    })
                                    .child(SharedString::from(row.label.clone())),
                            ),
                        };
                        // The list gives each row its full width; the 6 px at the sides
                        // are padding of this wrapper, not margin of the row.
                        let takes_drop = drop_dir.as_ref().is_some_and(|dir| row.path.starts_with(dir));
                        div()
                            .w_full()
                            .h(theme::tree_row_height())
                            .px(px(6.))
                            .when(takes_drop, |wrapper| wrapper.bg(drop_tint))
                            .child(line)
                            .into_any_element()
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

        let new_file = {
            let folder = folder.clone();
            ui::menu_item(
                "tree-new-file",
                "New File…",
                String::new(),
                cx,
                Box::new(move |this, window, cx| this.new_entry(NewKind::File, folder.clone(), window, cx)),
            )
        };
        let new_dir = {
            let folder = folder.clone();
            ui::menu_item(
                "tree-new-dir",
                "New Directory…",
                String::new(),
                cx,
                Box::new(move |this, window, cx| this.new_entry(NewKind::Directory, folder.clone(), window, cx)),
            )
        };
        let copy = {
            let targets = targets.clone();
            ui::menu_item(
                "tree-copy",
                "Copy",
                String::new(),
                cx,
                Box::new(move |_, _, cx| file_menu::copy_files(&targets, cx)),
            )
        };
        let copy_path = {
            let text = targets.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
            ui::menu_item(
                "tree-copy-path",
                "Copy Path",
                String::new(),
                cx,
                Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
            )
        };
        let copy_relative = rels.map(|rels| rels.join("\n")).map(|rel| {
            ui::menu_item(
                "tree-copy-relative",
                "Copy Relative Path",
                String::new(),
                cx,
                Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(rel.clone()))),
            )
        });
        let paste_row = if paste.is_empty() {
            ui::menu_item_disabled("tree-paste", "Paste", "").into_any_element()
        } else {
            let hint = match paste.as_slice() {
                [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                many => format!("{} items", many.len()),
            };
            let (folder, sources) = (folder.clone(), paste.clone());
            ui::menu_item(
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
            ui::menu_item(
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
                    ui::menu_item(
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
                        ui::menu_item(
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
                    None if kind == RowKind::File => ui::menu_item_disabled("tree-diff", "Show Diff", "").into_any_element(),
                    None => div().into_any_element(),
                });
                rows.push(if changes.is_empty() {
                    ui::menu_item_disabled("tree-rollback", "Rollback…", "").into_any_element()
                } else {
                    let files = vec![(root.clone(), changes.clone())];
                    let hint = if kind == RowKind::File { String::new() } else { changes.len().to_string() };
                    ui::menu_item(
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
            ui::menu_item(
                "tree-delete",
                label,
                hint,
                cx,
                Box::new(move |this, window, cx| this.request_delete(doomed.clone(), window, cx)),
            )
            .text_color(theme::red_text())
        });

        ui::context_menu(
            at,
            1,
            ui::menu_popup(px(240.), cx)
                .child(ui::menu_title(title))
                .child(new_file)
                .child(new_dir)
                .child(ui::menu_separator())
                .child(copy)
                .child(copy_path)
                .children(copy_relative)
                .child(paste_row)
                .child(ui::menu_separator())
                // One row only: it selects the file or folder in a window of its parent folder.
                .when(!many, |menu| {
                    let path = path.clone();
                    let label = match std::env::consts::OS {
                        "macos" => "Open in Finder",
                        "windows" => "Open in Explorer",
                        _ => "Open in File Manager",
                    };
                    menu.child(ui::menu_item(
                        "tree-reveal",
                        label,
                        String::new(),
                        cx,
                        Box::new(move |_, _, cx| cx.reveal_path(&path)),
                    ))
                })
                .child(add_to_claude)
                .when(!many && path.is_file(), |menu| {
                    let path = path.clone();
                    menu.child(ui::menu_item(
                        "tree-local-history",
                        "Local History",
                        String::new(),
                        cx,
                        Box::new(move |_, _, cx| cx.emit(FilesEvent::ShowLocalHistory(path.clone()))),
                    ))
                })
                .when(!git_rows.is_empty(), |menu| menu.child(ui::menu_separator()).children(git_rows))
                .when_some(delete, |menu, delete| menu.child(ui::menu_separator()).child(delete)),
        )
    }
}

/// Lets `row` be dragged as these files and folders: to another app, a page in the browser tab,
/// or the Claude panel, which takes them as it takes files from Finder.
fn drag_files<E: StatefulInteractiveElement>(row: E, paths: Vec<PathBuf>) -> E {
    row.on_drag(ExternalPaths(paths.into()), |paths, _, window, cx| {
        // GPUI hands a drag to the system once the pointer is outside the window. A page in the
        // browser tab is a native view inside it, which only sees system drags, so tell GPUI the
        // pointer left right away. Deferred: the drag starts after this callback.
        window.defer(cx, |window, cx| {
            let outside = MouseMoveEvent {
                position: point(px(-1.), px(-1.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: window.modifiers(),
            };
            window.dispatch_event(PlatformInput::MouseMove(outside), cx);
        });
        // Draws nothing: the system shows the files' icons at the pointer.
        cx.new(|_| paths.clone())
    })
    .external_drag_payload(|paths: &ExternalPaths, _, _| {
        let entries = paths.paths().iter().map(|path| (path.clone(), path.is_dir()));
        Some(ExternalDragPayload::Files(FileDragPaths::new(entries)))
    })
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

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = PanelHover::new("files-panel-hover", window, cx);
        let panel = hover
            .track(div().id("files-panel"))
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_switch(&hover, window, cx));
        if self.view == LeftView::Commit {
            return panel.child(div().flex_1().min_h_0().child(self.commit.clone()));
        }
        panel
            // The gap between the Files | Commit switch and the tree.
            .child(div().flex_none().h(px(6.)))
            .child(self.render_tree(window, cx))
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

/// Needs GPUI's test windows: `cargo test -p tandom --features driver dragging_rows`.
#[cfg(all(test, feature = "driver"))]
mod dragging_rows {
    use std::path::PathBuf;

    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _, TestAppContext,
        VisualTestContext, Window, div, point, px,
    };

    use super::drag_files;

    struct Rows(Vec<PathBuf>);

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(drag_files(div().id("row").size_full(), self.0.clone()))
        }
    }

    #[gpui_kit::test]
    fn go_to_the_system_while_still_inside_the_window(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Rows(vec![std::env::temp_dir()]));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.simulate_mouse_down(point(px(10.), px(10.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(point(px(11.), px(10.)), MouseButton::Left, Modifiers::default());
        assert!(!cx.update(|_, cx| cx.has_active_drag()), "a click that moves a little is no drag");
        cx.simulate_mouse_move(point(px(20.), px(20.)), MouseButton::Left, Modifiers::default());
        // GPUI hands a drag over when it sees the pointer outside the window.
        let (dragging, at) = cx.update(|window, cx| (cx.has_active_drag(), window.mouse_position()));
        assert!(dragging);
        assert_eq!(at, point(px(-1.), px(-1.)));
    }
}

/// Needs GPUI's test windows: `cargo test -p tandom --features driver dropping_files`.
#[cfg(all(test, feature = "driver"))]
mod dropping_files {
    use std::path::{Path, PathBuf};

    use gpui_kit::{point, px, Entity, ExternalPaths, FileDropEvent, InputEvent as _, TestAppContext, VisualTestContext};

    use super::FilesPanel;
    use crate::file_tree::RepoRoot;
    use crate::theme;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tandom-drop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::write(dir.join("app/x.php"), "").unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        dir
    }

    /// Drags `path` in from the system and lets it go on the row of `on`.
    fn drop_on(panel: &Entity<FilesPanel>, path: PathBuf, on: &Path, cx: &mut VisualTestContext) {
        let at = panel.update(cx, |panel, _| {
            let list = panel.tree_scroll.0.borrow().base_handle.bounds();
            let ix = panel.rows.iter().position(|row| row.path == on).expect("a row");
            point(px(60.), list.top() + theme::tree_row_height() * (ix as f32 + 0.5))
        });
        let mut send = |event: FileDropEvent| {
            cx.update(|window, cx| window.dispatch_event(event.to_platform_input(), cx));
            cx.run_until_parked();
        };
        send(FileDropEvent::Entered { position: at, paths: ExternalPaths([path].into_iter().collect()) });
        send(FileDropEvent::Pending { position: at });
        send(FileDropEvent::Submit { position: at });
        send(FileDropEvent::Exited);
    }

    #[gpui_kit::test]
    fn an_agent_reveals_a_file_in_a_closed_folder_and_a_new_one(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::component::init);
        let dir = folder("reveal");
        let root = RepoRoot { name: "repo".into(), dir: dir.clone() };
        let window = cx.add_window(|window, cx| FilesPanel::new(vec![root], Vec::new(), window, cx));
        let panel = window.root(cx).unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |panel, _| panel.describe(&dir, 99)), "./\napp/ (closed)\na.txt");

        std::fs::write(dir.join("new.mp4"), "").unwrap();
        for file in ["app/x.php", "new.mp4"] {
            panel.update(cx, |panel, cx| panel.reveal_for_agent(&dir.join(file), false, cx));
            cx.run_until_parked();
            panel.read_with(cx, |panel, _| {
                assert!(panel.revealed(), "{file}");
                assert_eq!(panel.selected_paths(), [dir.join(file)]);
            });
        }
        panel.update(cx, |panel, cx| panel.reveal_for_agent(&dir.join("gone"), false, cx));
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |panel, _| panel.revealed()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui_kit::test]
    fn moves_a_file_of_the_tree_and_copies_one_from_outside(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::component::init);
        let (dir, outside) = (folder("in"), folder("out"));
        let root = RepoRoot { name: "repo".into(), dir: dir.clone() };
        let window = cx.add_window(|window, cx| FilesPanel::new(vec![root], Vec::new(), window, cx));
        let panel = window.root(cx).unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        drop_on(&panel, dir.join("a.txt"), &dir.join("app"), cx);
        assert!(dir.join("app/a.txt").exists() && !dir.join("a.txt").exists(), "moved");
        panel.update(cx, |panel, _| {
            assert!(panel.rows.iter().any(|row| row.path == dir.join("app/a.txt")), "its row is shown");
            assert!(panel.selection.contains(&dir.join("app/a.txt")));
            assert!(panel.drop_target.is_none());
        });

        // On a file: next to it. The name is taken there, so the copy gets another.
        drop_on(&panel, outside.join("a.txt"), &dir.join("app/x.php"), cx);
        assert!(dir.join("app/a copy.txt").exists() && outside.join("a.txt").exists(), "copied");
        for dir in [dir, outside] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
