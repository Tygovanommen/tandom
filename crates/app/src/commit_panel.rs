//! The Commit tool window (PhpStorm's, in the left panel): the changed files of every repo of
//! the ticket, per repo in their folders, each with a check box; a commit message; "Amend"; and Commit /
//! Commit and Push. Double click or Enter on a file opens its diff, Space ticks it. As in
//! PhpStorm, changed tracked files start ticked and new (unversioned) files do not.
//!
//! Right-clicking a file opens its menu: Show Diff, Open in Editor, Rollback…, Delete…, Show Git
//! History, Add to .gitignore (new files), Add to Claude and the copy-path entries. A folder's
//! menu does the same for the changed files in it. A repo heading's menu rolls back all of its
//! files or opens its Git Log.
//!
//! The panel only collects what to do: committing, pushing and rolling back are done by the
//! shell (`shell/vcs.rs`), which runs one git action at a time and reports in cards.
//!
//! The sparkles button next to "Amend" has Claude write the message from the ticked changes
//! (`api::generate_commit_message`), as PhpStorm's AI Assistant does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FileChange, RepoStatus};

use crate::access::{self, Explained as _};
use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::shell::change_word;
use crate::collapse::{self, Disclosure};
use crate::file_menu;
use crate::claude_panel::{line_counts, ClaudePanel};
use crate::git_log::LogTarget;
use crate::{assets, file_icons, hunk_choices, theme, ui};

/// Row numbers given to the rows of a closing repo while they fade, so their ids do not clash
/// with the rows of the list.
const GHOST_ROWS: usize = 1 << 20;

/// What the Commit button asks the shell to do.
#[derive(Debug, Clone)]
pub struct CommitRequest {
    /// Per repo the ticked paths (`FileChange::path`), and the ticked files of which some
    /// changes were unticked in their diff.
    pub repos: Vec<(RepoRoot, Vec<String>, Vec<api::PartialFile>)>,
    pub message: String,
    pub amend: bool,
    pub push: bool,
}

pub enum CommitPanelEvent {
    OpenDiff { repo: RepoRoot, file: FileChange },
    Commit(CommitRequest),
    /// "Rollback…" of these files; the shell asks first.
    Rollback(Vec<(RepoRoot, Vec<FileChange>)>),
    /// The Checks tab: does it work?
    OpenChecks,
    /// Read git state again.
    Refresh,
    /// "Open in Editor" of a file's menu.
    OpenFile(PathBuf),
    /// "Delete…" of a file's (or the selection's) menu; the files panel asks first.
    Delete(Vec<PathBuf>),
    /// "Show Git History" / "Show Git Log" of a menu.
    ShowGitLog(LogTarget),
    /// "Add to .gitignore" of a new file (`path` as git lists it).
    Ignore { repo: RepoRoot, path: String },
    /// "Add to Claude" of a file's menu.
    AddToClaude(Vec<PathBuf>),
    /// The banner of a merge, rebase, cherry-pick or revert in progress: Resolve…, Continue.
    Conflicts(crate::conflicts_dialog::ConflictAction),
    /// Claude finished writing the commit message (the sparkles button); `Err` says why not.
    /// The shell tells the user when they are not looking at the Commit view.
    MessageGenerated(Result<(), String>),
}

/// The open right-click menu: where it opened. It acts on the current selection.
struct RowMenu {
    at: Point<Pixels>,
}

/// A row of the list: a repo heading, a folder with changed files in it, or a changed file.
#[derive(Debug, Clone, PartialEq)]
enum Row {
    Repo(usize),
    Dir(usize, Folder),
    /// The last number is how deep it is in the tree (1: in the repo's root).
    File(usize, FileChange, usize),
}

/// A folder of the list. Folders that each hold only the next one share a row, as in the file tree.
#[derive(Debug, Clone, PartialEq)]
struct Folder {
    /// The deepest folder of the row, from the repo's root, without a slash at the end.
    path: String,
    /// "name", or "a / b" for joined folders.
    label: String,
    depth: usize,
}

impl Folder {
    fn holds(&self, file: &FileChange) -> bool {
        in_folder(&self.path, &file.path)
    }
}

fn in_folder(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// Adds the rows of `files`, which all are in the folder whose path is the first `at` bytes of
/// theirs (its slash included): folders first, then files, both by name.
fn push_tree(repo: usize, files: &[&FileChange], at: usize, depth: usize, collapsed: &HashSet<RowKey>, rows: &mut Vec<Row>) {
    // A nested repo is listed as "folder/": it has no files to show, so it is a leaf.
    fn plain(file: &FileChange) -> &str {
        file.path.trim_end_matches('/')
    }
    let mut folders: BTreeMap<(String, &str), Vec<&FileChange>> = BTreeMap::new();
    let mut leaves: Vec<&FileChange> = Vec::new();
    for &file in files {
        match plain(file)[at..].split_once('/') {
            Some((name, _)) => folders.entry((name.to_lowercase(), name)).or_default().push(file),
            None => leaves.push(file),
        }
    }
    for ((_, name), inside) in folders {
        let first = plain(inside[0]);
        let mut end = at + name.len();
        let mut label = name.to_string();
        while let Some((next, _)) = first[end + 1..].split_once('/') {
            let longer = end + 1 + next.len();
            if !inside.iter().all(|file| in_folder(&first[..longer], plain(file))) {
                break;
            }
            label = format!("{label} / {next}");
            end = longer;
        }
        let row = Row::Dir(repo, Folder { path: first[..end].to_string(), label, depth });
        let open = !collapsed.contains(&row.key());
        rows.push(row);
        if open {
            push_tree(repo, &inside, end + 1, depth + 1, collapsed, rows);
        }
    }
    leaves.sort_by_cached_key(|file| (plain(file).to_lowercase(), file.path.clone()));
    rows.extend(leaves.into_iter().map(|file| Row::File(repo, file.clone(), depth)));
}

impl Row {
    /// A stable id for the row, so a selection survives a rebuild.
    fn key(&self) -> RowKey {
        match self {
            Row::Repo(repo) => RowKey::Repo(*repo),
            Row::Dir(repo, folder) => RowKey::Dir(*repo, folder.path.clone()),
            Row::File(repo, file, _) => RowKey::File(*repo, file.path.clone()),
        }
    }

    fn depth(&self) -> usize {
        match self {
            Row::Repo(_) => 0,
            Row::Dir(_, folder) => folder.depth,
            Row::File(_, _, depth) => *depth,
        }
    }
}

/// The stable id of a row (its repo, or its repo and path): what a selection remembers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RowKey {
    Repo(usize),
    Dir(usize, String),
    File(usize, String),
}

/// The selected rows, by stable key, so a selection outlives a rebuild. As in the files tree and
/// PhpStorm: a click selects one row, Cmd+click adds or removes one, Shift+click selects the rows
/// between the anchor (the last row clicked without Shift) and the clicked one.
#[derive(Default)]
struct Selection {
    keys: Rc<HashSet<RowKey>>,
    /// Where a Shift range starts.
    anchor: Option<RowKey>,
    /// The row the keyboard moves from: the last one clicked or moved to.
    lead: Option<RowKey>,
}

impl Selection {
    fn contains(&self, key: &RowKey) -> bool {
        self.keys.contains(key)
    }

    fn lead(&self) -> Option<&RowKey> {
        self.lead.as_ref()
    }

    /// Only `key`.
    fn select(&mut self, key: RowKey) {
        self.keys = Rc::new(HashSet::from([key.clone()]));
        self.anchor = Some(key.clone());
        self.lead = Some(key);
    }

    /// Cmd+click: adds `key`, or takes it out when it was in.
    fn toggle(&mut self, key: RowKey) {
        let keys = Rc::make_mut(&mut self.keys);
        if !keys.remove(&key) {
            keys.insert(key.clone());
        }
        self.anchor = Some(key.clone());
        self.lead = Some(key);
    }

    /// Shift+click or Shift+arrow: the rows from the anchor to `key`, ends included.
    fn extend(&mut self, rows: &[Row], key: RowKey) {
        let to = rows.iter().position(|r| r.key() == key);
        let from = self.anchor.as_ref().and_then(|a| rows.iter().position(|r| r.key() == *a));
        let (Some(from), Some(to)) = (from.or(to), to) else {
            return;
        };
        let (start, end) = (from.min(to), from.max(to));
        self.keys = Rc::new(rows[start..=end].iter().map(Row::key).collect());
        self.anchor = Some(rows[from].key());
        self.lead = Some(key);
    }

    /// Forgets what is no longer a row (committed, rolled back, folded away).
    fn retain(&mut self, rows: &[Row]) {
        let shown: HashSet<RowKey> = rows.iter().map(Row::key).collect();
        Rc::make_mut(&mut self.keys).retain(|k| shown.contains(k));
        if !self.anchor.as_ref().is_some_and(|k| shown.contains(k)) {
            self.anchor = None;
        }
        if !self.lead.as_ref().is_some_and(|k| shown.contains(k)) {
            self.lead = rows.iter().rev().map(Row::key).find(|k| self.keys.contains(k));
        }
    }
}

pub struct CommitPanel {
    repos: Vec<RepoRoot>,
    statuses: Rc<Vec<Option<RepoStatus>>>,
    rows: Rc<Vec<Row>>,
    /// (repo index, path) of the ticked files.
    ticked: Rc<HashSet<(usize, String)>>,
    /// Files seen before: a file that shows up for the first time gets the default tick once.
    seen: HashSet<(usize, String)>,
    /// The closed repos and folders.
    collapsed: HashSet<RowKey>,
    /// The rows of a repo or folder sliding open or shut.
    disclosure: Disclosure<Row>,
    selection: Selection,
    message: Entity<TextareaState>,
    amend: bool,
    /// The message "Amend" filled in, so unticking it can take it out again.
    amend_message: Option<String>,
    busy: bool,
    /// The Refresh icon turning until the shell has read git state again.
    spin: ui::Spin,
    /// In agentic mode: the Claude panel whose tasks and subagents show under the files.
    beside: Option<Entity<ClaudePanel>>,
    /// The lines each changed file gained and lost, per repo; read for agentic mode only.
    lines: Rc<Vec<HashMap<String, (u32, u32)>>>,
    lines_task: Option<Task<()>>,
    /// Claude is writing the message.
    generating: bool,
    error: Option<SharedString>,
    menu: Option<RowMenu>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    /// The partly ticked files of the commit that is running.
    committing: Vec<PathBuf>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CommitPanelEvent> for CommitPanel {}

impl ui::MenuOwner for CommitPanel {
    fn close_menu(&mut self) {
        self.menu = None;
    }
}

impl CommitPanel {
    pub fn new(repos: Vec<RepoRoot>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Grows with the text, then scrolls. No fixed `.h()` on the `Textarea`: that only shrinks
        // the frame, and the rows would run on over the buttons below it.
        let message = cx.new(|cx| TextareaState::new(window, cx).placeholder("Commit message").auto_grow(3, 8));
        let subscriptions = vec![
            cx.subscribe(&message, |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.error = None;
                    cx.notify();
                }
            }),
            // a change ticked or unticked in a diff tab: the file's box shows "partly"
            cx.observe_global::<hunk_choices::HunkChoices>(|_, cx| cx.notify()),
        ];
        let statuses = Rc::new(vec![None; repos.len()]);
        CommitPanel {
            repos,
            statuses,
            rows: Rc::new(Vec::new()),
            ticked: Rc::default(),
            seen: HashSet::new(),
            collapsed: HashSet::new(),
            disclosure: Disclosure::default(),
            selection: Selection::default(),
            message,
            amend: false,
            amend_message: None,
            busy: false,
            spin: ui::Spin::default(),
            beside: None,
            lines: Rc::default(),
            lines_task: None,
            generating: false,
            error: None,
            menu: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            committing: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    /// The number of changed files over all repos (for the "Commit" switch).
    pub fn changed_count(&self) -> usize {
        self.statuses.iter().flatten().map(|s| s.files.len()).sum()
    }

    /// The keyboard focus of the list of changed files.
    pub fn list_focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn focus_message(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.message.update(cx, |message, cx| message.focus(window, cx));
    }

    /// The shell has read git state again (also when nothing changed): the Refresh icon stops.
    pub fn git_read(&mut self, cx: &mut Context<Self>) {
        self.spin.stop(cx, |this| &mut this.spin);
    }

    /// Git state per repo, in the order of the repos.
    pub fn set_statuses(&mut self, statuses: Vec<Option<RepoStatus>>, cx: &mut Context<Self>) {
        self.statuses = Rc::new(statuses);
        let mut present = HashSet::new();
        for (repo, status) in self.statuses.iter().enumerate() {
            for file in status.iter().flat_map(|s| &s.files) {
                let key = (repo, file.path.clone());
                if self.seen.insert(key.clone()) && file.kind != "?" {
                    Rc::make_mut(&mut self.ticked).insert(key.clone());
                }
                present.insert(key);
            }
        }
        // Committed or rolled back: forget them, so they start fresh when they change again.
        Rc::make_mut(&mut self.ticked).retain(|key| present.contains(key));
        self.seen.retain(|key| present.contains(key));
        // A folder without changes is forgotten too, so new changes in it are not hidden.
        self.collapsed.retain(|key| match key {
            RowKey::Dir(repo, dir) => present.iter().any(|(r, path)| r == repo && in_folder(dir, path)),
            _ => true,
        });
        self.rebuild_rows();
        // Keep selected the rows that are still there.
        self.selection.retain(&self.rows);
        self.read_lines(cx);
        cx.notify();
    }

    /// The shell calls this every render: in agentic mode the panel shows what goes with the
    /// conversation of `claude` as well.
    pub fn set_beside(&mut self, claude: Option<Entity<ClaudePanel>>, cx: &mut Context<Self>) {
        if self.beside != claude {
            self.beside = claude;
            self.read_lines(cx);
            cx.notify();
        }
    }

    /// Counts the changed lines per file, in the background.
    fn read_lines(&mut self, cx: &mut Context<Self>) {
        if self.beside.is_none() {
            return;
        }
        let repos: Vec<(PathBuf, Vec<FileChange>)> = self.repos.iter().enumerate().map(|(ix, repo)| (repo.dir.clone(), self.files_of(ix).to_vec())).collect();
        self.lines_task = Some(cx.spawn(async move |this, cx| {
            let lines = cx.background_spawn(async move { repos.iter().map(|(dir, files)| api::changed_lines(dir, files)).collect::<Vec<_>>() }).await;
            this.update(cx, |this, cx| {
                this.lines = Rc::new(lines);
                cx.notify();
            })
            .ok();
        }));
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        for (repo, status) in self.statuses.iter().enumerate() {
            let Some(status) = status.as_ref().filter(|s| s.error.is_none() && !s.files.is_empty()) else { continue };
            rows.push(Row::Repo(repo));
            if !self.collapsed.contains(&RowKey::Repo(repo)) {
                let files: Vec<&FileChange> = status.files.iter().collect();
                push_tree(repo, &files, 0, 1, &self.collapsed, &mut rows);
            }
        }
        self.rows = Rc::new(rows);
        self.disclosure.stop();
    }

    fn files_of(&self, repo: usize) -> &[FileChange] {
        self.statuses.get(repo).and_then(|s| s.as_ref()).map(|s| s.files.as_slice()).unwrap_or_default()
    }

    /// The changed files in `folder`, also those in folders below it.
    fn files_in(&self, repo: usize, folder: &Folder) -> Vec<FileChange> {
        self.files_of(repo).iter().filter(|file| folder.holds(file)).cloned().collect()
    }

    fn toggle_file(&mut self, repo: usize, path: &str, cx: &mut Context<Self>) {
        let key = (repo, path.to_string());
        // A partly ticked file becomes wholly ticked, as a box that shows "some" does.
        let file = self.repos[repo].dir.join(path);
        if self.ticked.contains(&key) && !hunk_choices::excluded(&file, cx).is_empty() {
            hunk_choices::clear(&file, cx);
            cx.notify();
            return;
        }
        let ticked = Rc::make_mut(&mut self.ticked);
        if !ticked.remove(&key) {
            ticked.insert(key);
        }
        cx.notify();
    }

    /// Ticks every file of a repo or folder row, or unticks them when all were ticked.
    fn toggle_under(&mut self, row: &Row, cx: &mut Context<Self>) {
        let (repo, files) = match row {
            Row::Repo(repo) => (*repo, self.files_of(*repo).to_vec()),
            Row::Dir(repo, folder) => (*repo, self.files_in(*repo, folder)),
            Row::File(..) => return,
        };
        let keys: Vec<(usize, String)> = files.into_iter().map(|file| (repo, file.path)).collect();
        let all = keys.iter().all(|key| self.ticked.contains(key));
        let ticked = Rc::make_mut(&mut self.ticked);
        for key in keys {
            if all {
                ticked.remove(&key);
            } else {
                ticked.insert(key);
            }
        }
        cx.notify();
    }

    /// Opens or closes a repo or folder.
    fn toggle_collapsed(&mut self, key: RowKey, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key.clone());
        }
        let before = self.rows.clone();
        let lead_shown = self.lead_ix().is_some();
        self.rebuild_rows();
        if let Some(at) = self.rows.iter().position(|row| row.key() == key) {
            self.disclosure.changed(at, &before, &self.rows);
        }
        // The keyboard's row was folded away: go on from what closed over it.
        if lead_shown && self.lead_ix().is_none() {
            self.selection.select(key);
        }
        cx.notify();
    }

    /// The row the keyboard moves from, as a list index.
    fn lead_ix(&self) -> Option<usize> {
        self.selection.lead().and_then(|lead| self.rows.iter().position(|r| r.key() == *lead))
    }

    /// Puts row `ix` on screen and focuses the list.
    fn reveal(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// A click on a row: Cmd adds or removes it, Shift selects up to it, a plain click selects
    /// just it (and a double click opens it).
    fn click_row(&mut self, ix: usize, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.rows.get(ix).map(Row::key) else {
            return; // a row of a closing repo, while it fades
        };
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            self.selection.toggle(key);
        } else if modifiers.shift {
            self.selection.extend(&self.rows, key);
        } else {
            self.selection.select(key);
            if event.click_count() == 2 {
                self.activate(ix, cx);
            }
        }
        self.reveal(ix, window, cx);
    }

    /// Keyboard selection: selects row `ix`, or extends the selection to it with Shift.
    fn select_row(&mut self, ix: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.rows.get(ix).map(Row::key) else {
            return; // a row of a closing repo, while it fades
        };
        if extend {
            self.selection.extend(&self.rows, key);
        } else {
            self.selection.select(key);
        }
        self.reveal(ix, window, cx);
    }

    fn activate(&mut self, ix: usize, cx: &mut Context<Self>) {
        match self.rows.get(ix).cloned() {
            Some(Row::File(repo, file, _)) => {
                if let Some(root) = self.repos.get(repo).cloned() {
                    cx.emit(CommitPanelEvent::OpenDiff { repo: root, file });
                }
            }
            Some(row) => self.toggle_collapsed(row.key(), cx),
            None => {}
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let shift = event.keystroke.modifiers.shift;
        let lead = self.lead_ix();
        match event.keystroke.key.as_str() {
            "down" => self.select_row(lead.map_or(0, |ix| (ix + 1).min(count - 1)), shift, window, cx),
            "up" => self.select_row(lead.map_or(0, |ix| ix.saturating_sub(1)), shift, window, cx),
            "enter" => {
                if let Some(ix) = lead {
                    self.activate(ix, cx);
                }
            }
            "space" => match lead.and_then(|ix| self.rows.get(ix).cloned()) {
                Some(Row::File(repo, file, _)) => self.toggle_file(repo, &file.path, cx),
                Some(row) => self.toggle_under(&row, cx),
                None => return,
            },
            // Closes an open folder; from a file or a closed folder it goes to the folder above.
            "left" => {
                let Some((ix, row)) = lead.and_then(|ix| Some((ix, self.rows.get(ix)?.clone()))) else { return };
                if !matches!(row, Row::File(..)) && !self.collapsed.contains(&row.key()) {
                    self.toggle_collapsed(row.key(), cx);
                } else if let Some(above) = self.rows[..ix].iter().rposition(|above| above.depth() < row.depth()) {
                    self.select_row(above, false, window, cx);
                }
            }
            // Opens a closed folder; from an open one it goes to the first row in it.
            "right" => match lead.and_then(|ix| Some((ix, self.rows.get(ix)?.clone()))) {
                None | Some((_, Row::File(..))) => return,
                Some((_, row)) if self.collapsed.contains(&row.key()) => self.toggle_collapsed(row.key(), cx),
                Some((ix, _)) => self.select_row((ix + 1).min(count - 1), false, window, cx),
            },
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Opens the right-click menu at `at`. A right-click on a row that is not part of the
    /// selection selects just it first (as the Finder and PhpStorm do); one inside the selection
    /// keeps it, so the menu acts on every selected row.
    fn open_menu(&mut self, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.rows.get(ix).map(Row::key) else {
            return; // a row of a closing repo, while it fades
        };
        if !self.selection.contains(&key) {
            self.selection.select(key);
        }
        self.reveal(ix, window, cx);
        self.menu = Some(RowMenu { at });
        cx.notify();
    }

    /// The selected rows, in the order of the list.
    fn selected_rows(&self) -> Vec<Row> {
        self.rows.iter().filter(|r| self.selection.contains(&r.key())).cloned().collect()
    }

    /// The files of the selection, deduped: a selected repo or folder brings all of its files.
    fn selected_files(&self) -> Vec<(usize, FileChange)> {
        let mut out: Vec<(usize, FileChange)> = Vec::new();
        let mut seen: HashSet<(usize, String)> = HashSet::new();
        for row in self.rows.iter().filter(|r| self.selection.contains(&r.key())) {
            let (repo, files) = match row {
                Row::Repo(repo) => (*repo, self.files_of(*repo).to_vec()),
                Row::Dir(repo, folder) => (*repo, self.files_in(*repo, folder)),
                Row::File(repo, file, _) => (*repo, vec![file.clone()]),
            };
            for file in files {
                if seen.insert((repo, file.path.clone())) {
                    out.push((repo, file));
                }
            }
        }
        out
    }

    fn render_menu(&self, menu: &RowMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected_rows();
        let rows: Vec<AnyElement> = match selected.as_slice() {
            [Row::Repo(repo)] => self.repo_menu(*repo, cx),
            [Row::Dir(repo, folder)] => self.folder_menu(*repo, folder, cx),
            [Row::File(repo, file, _)] => self.file_menu(*repo, file, cx),
            [] => Vec::new(),
            _ => self.multi_menu(cx),
        };
        if rows.is_empty() {
            return div().into_any_element();
        }
        ui::context_menu(menu.at, 1, ui::menu_popup(px(240.), cx).id("commit-menu").children(rows)).into_any_element()
    }

    /// The right-click menu of a repo heading: roll back all of its files, show its Git Log.
    fn repo_menu(&self, repo: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let busy = self.busy;
        let mut rows: Vec<AnyElement> = Vec::new();
        let Some(root) = self.repos.get(repo).cloned() else {
            return rows;
        };
        let files = self.files_of(repo).to_vec();
        rows.push(ui::menu_title(root.name.clone()).into_any_element());
        rows.push(if files.is_empty() {
            ui::menu_item_disabled("commit-menu-rollback", "Rollback All…", "no changes").into_any_element()
        } else if busy {
            ui::menu_item_disabled("commit-menu-rollback", "Rollback All…", "committing").into_any_element()
        } else {
            let all = vec![(root.clone(), files.clone())];
            ui::menu_item("commit-menu-rollback", "Rollback All…", files.len().to_string(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Rollback(all.clone()))))
                .into_any_element()
        });
        rows.push(ui::menu_separator().into_any_element());
        let target = LogTarget { repo: root.clone(), path: None, is_file: false };
        rows.push(ui::menu_item("commit-menu-history", "Show Git Log", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::ShowGitLog(target.clone())))).into_any_element());
        let dir = root.dir.display().to_string();
        rows.push(ui::menu_item("commit-menu-copy-path", "Copy Path", String::new(), cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(dir.clone())))).into_any_element());
        rows
    }

    /// The right-click menu of a folder. Rollback and delete take only the changed files in it.
    fn folder_menu(&self, repo: usize, folder: &Folder, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        let Some(root) = self.repos.get(repo).cloned() else {
            return rows;
        };
        let files = self.files_in(repo, folder);
        let full = root.dir.join(&folder.path);
        let live: Vec<PathBuf> = files.iter().filter(|f| f.kind != "D").map(|f| root.dir.join(f.path.trim_end_matches('/'))).collect();
        rows.push(ui::menu_title(folder.label.clone()).into_any_element());
        rows.push(if self.busy {
            ui::menu_item_disabled("commit-menu-rollback", "Rollback…", "committing").into_any_element()
        } else {
            let all = vec![(root.clone(), files.clone())];
            ui::menu_item("commit-menu-rollback", format!("Rollback {}…", files_word(files.len())), String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Rollback(all.clone())))).into_any_element()
        });
        if files.iter().all(|f| f.kind == "?" || f.kind == "A") {
            rows.push(ui::menu_item_disabled("commit-menu-history", "Show Git History", "new files").into_any_element());
        } else {
            let target = LogTarget { repo: root.clone(), path: Some(folder.path.clone()), is_file: false };
            rows.push(ui::menu_item("commit-menu-history", "Show Git History", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::ShowGitLog(target.clone())))).into_any_element());
        }
        if files.iter().all(|f| f.kind == "?") {
            let path = format!("{}/", folder.path);
            rows.push(
                ui::menu_item("commit-menu-ignore", "Add to .gitignore", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Ignore { repo: root.clone(), path: path.clone() })))
                    .into_any_element(),
            );
        }
        rows.push(ui::menu_separator().into_any_element());
        if !live.is_empty() {
            let full = full.clone();
            rows.push(ui::menu_item("commit-menu-claude", "Add to Claude", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::AddToClaude(vec![full.clone()])))).into_any_element());
        }
        let text = full.display().to_string();
        rows.push(ui::menu_item("commit-menu-copy-path", "Copy Path", String::new(), cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))).into_any_element());
        let relative = folder.path.clone();
        rows.push(ui::menu_item("commit-menu-copy-relative", "Copy Relative Path", String::new(), cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(relative.clone())))).into_any_element());
        if !live.is_empty() {
            rows.push(ui::menu_separator().into_any_element());
            let label = if file_menu::TRASH { format!("Move {} to Trash…", files_word(live.len())) } else { format!("Delete {}…", files_word(live.len())) };
            rows.push(ui::menu_item("commit-menu-delete", label, String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Delete(live.clone())))).text_color(theme::red_text()).into_any_element());
        }
        rows
    }

    /// The right-click menu of a single file.
    fn file_menu(&self, repo: usize, file: &FileChange, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let busy = self.busy;
        let mut rows: Vec<AnyElement> = Vec::new();
        let Some(root) = self.repos.get(repo).cloned() else {
            return rows;
        };
        let plain = file.path.trim_end_matches('/').to_string();
        let is_dir = file.path.ends_with('/');
        let full = root.dir.join(&plain);
        let name = plain.rsplit('/').next().unwrap_or(&plain).to_string();
        let new = file.kind == "?" || file.kind == "A";
        let gone = file.kind == "D";
        rows.push(ui::menu_title(name).into_any_element());
        {
            let (root, file) = (root.clone(), file.clone());
            rows.push(
                ui::menu_item("commit-menu-diff", "Show Diff", "Enter", cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::OpenDiff { repo: root.clone(), file: file.clone() })))
                    .into_any_element(),
            );
        }
        if gone || is_dir {
            rows.push(ui::menu_item_disabled("commit-menu-open", "Open in Editor", if gone { "deleted" } else { "folder" }).into_any_element());
        } else {
            let full = full.clone();
            rows.push(ui::menu_item("commit-menu-open", "Open in Editor", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::OpenFile(full.clone())))).into_any_element());
        }
        rows.push(ui::menu_separator().into_any_element());
        if busy {
            rows.push(ui::menu_item_disabled("commit-menu-rollback", "Rollback…", "committing").into_any_element());
        } else {
            let files = vec![(root.clone(), vec![file.clone()])];
            rows.push(ui::menu_item("commit-menu-rollback", "Rollback…", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Rollback(files.clone())))).into_any_element());
        }
        if new {
            rows.push(ui::menu_item_disabled("commit-menu-history", "Show Git History", "new file").into_any_element());
        } else {
            let target = LogTarget { repo: root.clone(), path: Some(plain.clone()), is_file: !is_dir };
            rows.push(ui::menu_item("commit-menu-history", "Show Git History", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::ShowGitLog(target.clone())))).into_any_element());
        }
        if file.kind == "?" {
            let (root, path) = (root.clone(), file.path.clone());
            rows.push(
                ui::menu_item("commit-menu-ignore", "Add to .gitignore", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Ignore { repo: root.clone(), path: path.clone() })))
                    .into_any_element(),
            );
        }
        rows.push(ui::menu_separator().into_any_element());
        if !gone {
            let full = full.clone();
            rows.push(ui::menu_item("commit-menu-claude", "Add to Claude", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::AddToClaude(vec![full.clone()])))).into_any_element());
        }
        {
            let text = full.display().to_string();
            rows.push(ui::menu_item("commit-menu-copy-path", "Copy Path", String::new(), cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))).into_any_element());
        }
        {
            let rel = plain.clone();
            rows.push(ui::menu_item("commit-menu-copy-relative", "Copy Relative Path", String::new(), cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(rel.clone())))).into_any_element());
        }
        if !gone {
            rows.push(ui::menu_separator().into_any_element());
            let label = if file_menu::TRASH { "Move to Trash…" } else { "Delete…" };
            rows.push(ui::menu_item("commit-menu-delete", label, String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Delete(vec![full.clone()])))).text_color(theme::red_text()).into_any_element());
        }
        rows
    }

    /// The right-click menu of a multi-row selection: one action for every selected file at once.
    fn multi_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let busy = self.busy;
        let mut rows: Vec<AnyElement> = Vec::new();
        let files = self.selected_files();
        if files.is_empty() {
            return rows;
        }
        let grouped = self.group_by_repo(&files);
        // Full paths of the files that still exist (Add to Claude and Delete leave out deleted).
        let live: Vec<PathBuf> = files
            .iter()
            .filter(|(_, f)| f.kind != "D")
            .filter_map(|(repo, f)| self.repos.get(*repo).map(|root| root.dir.join(f.path.trim_end_matches('/'))))
            .collect();
        let all_paths = files
            .iter()
            .filter_map(|(repo, f)| self.repos.get(*repo).map(|root| root.dir.join(f.path.trim_end_matches('/')).display().to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        rows.push(ui::menu_title(files_word(files.len())).into_any_element());
        rows.push(if busy {
            ui::menu_item_disabled("commit-menu-rollback", "Rollback…", "committing").into_any_element()
        } else {
            ui::menu_item("commit-menu-rollback", format!("Rollback {}…", files_word(files.len())), String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Rollback(grouped.clone())))).into_any_element()
        });
        if !live.is_empty() {
            let claude = live.clone();
            rows.push(ui::menu_item("commit-menu-claude", "Add to Claude", String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::AddToClaude(claude.clone())))).into_any_element());
        }
        rows.push(ui::menu_separator().into_any_element());
        rows.push(ui::menu_item("commit-menu-copy-path", "Copy Paths", String::new(), cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(all_paths.clone())))).into_any_element());
        if !live.is_empty() {
            rows.push(ui::menu_separator().into_any_element());
            let label = if file_menu::TRASH { format!("Move {} to Trash…", files_word(live.len())) } else { format!("Delete {}…", files_word(live.len())) };
            let del = live.clone();
            rows.push(ui::menu_item("commit-menu-delete", label, String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Delete(del.clone())))).text_color(theme::red_text()).into_any_element());
        }
        rows
    }

    /// Groups `files` (as [`Self::selected_files`] gives them) per repo, in the order they came.
    fn group_by_repo(&self, files: &[(usize, FileChange)]) -> Vec<(RepoRoot, Vec<FileChange>)> {
        let mut out: Vec<(RepoRoot, Vec<FileChange>)> = Vec::new();
        for (repo, file) in files {
            let Some(root) = self.repos.get(*repo).cloned() else {
                continue;
            };
            match out.iter_mut().find(|(r, _)| r.dir == root.dir) {
                Some((_, list)) => list.push(file.clone()),
                None => out.push((root, vec![file.clone()])),
            }
        }
        out
    }

    fn ticked_files(&self) -> Vec<(RepoRoot, Vec<FileChange>)> {
        self.repos
            .iter()
            .enumerate()
            .filter_map(|(ix, root)| {
                let files: Vec<FileChange> = self.files_of(ix).iter().filter(|f| self.ticked.contains(&(ix, f.path.clone()))).cloned().collect();
                (!files.is_empty()).then(|| (root.clone(), files))
            })
            .collect()
    }

    fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.amend = !self.amend;
        let current = self.message.read(cx).value().to_string();
        if !self.amend {
            if self.amend_message.take().is_some_and(|filled| filled == current) {
                self.message.update(cx, |m, cx| m.set_value("", window, cx));
            }
            cx.notify();
            return;
        }
        cx.notify();
        if !current.trim().is_empty() {
            return;
        }
        // PhpStorm fills in the last commit's message: of the first repo with ticked files.
        let ticked = self.ticked_files();
        let Some(dir) = ticked.first().map(|(r, _)| r.dir.clone()).or_else(|| self.repos.first().map(|r| r.dir.clone())) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let message = cx.background_spawn(async move { api::git_last_commit_message(&dir) }).await;
            this.update_in(cx, |this, window, cx| {
                if let Some(message) = message.filter(|_| this.amend && this.message.read(cx).value().trim().is_empty()) {
                    this.message.update(cx, |m, cx| m.set_value(message.clone(), window, cx));
                    this.amend_message = Some(message);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Has Claude write the message for the ticked files; it replaces what the box holds.
    fn generate_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.generating {
            return;
        }
        let repos: Vec<api::CommitChanges> = self
            .ticked_files()
            .into_iter()
            .map(|(root, files)| api::CommitChanges {
                name: root.name,
                dir: root.dir,
                paths: files.into_iter().map(|f| f.path).collect(),
            })
            .collect();
        if repos.is_empty() {
            return;
        }
        let amend = self.amend;
        self.generating = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let claude = api::AppState::load().claude;
                    api::generate_commit_message(&repos, amend, &claude.writer(api::WritingTask::CommitMessage), &claude.commit_message_instructions)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.generating = false;
                match result {
                    Ok(message) => {
                        this.message
                            .update(cx, |m, cx| m.set_value(message, window, cx));
                        this.error = None;
                        cx.emit(CommitPanelEvent::MessageGenerated(Ok(())));
                    }
                    Err(error) => {
                        cx.emit(CommitPanelEvent::MessageGenerated(Err(error.to_string())));
                        this.error = Some(error.into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn commit(&mut self, push: bool, cx: &mut Context<Self>) {
        if self.busy || self.generating {
            return;
        }
        let message = self.message.read(cx).value().to_string();
        let repos: Vec<(RepoRoot, Vec<String>, Vec<api::PartialFile>)> = self
            .ticked_files()
            .into_iter()
            .map(|(root, files)| {
                let paths: Vec<String> = files.into_iter().map(|f| f.path).collect();
                let partial = paths
                    .iter()
                    .filter_map(|path| {
                        let file = root.dir.join(path);
                        let excluded = hunk_choices::excluded(&file, cx);
                        let seen = hunk_choices::seen(&file, cx);
                        (!excluded.is_empty()).then(|| api::PartialFile { path: path.clone(), excluded, seen })
                    })
                    .collect();
                (root, paths, partial)
            })
            .collect();
        if message.trim().is_empty() || repos.is_empty() {
            return;
        }
        self.committing = repos.iter().flat_map(|(root, _, partial)| partial.iter().map(|f| root.dir.join(&f.path))).collect();
        self.busy = true;
        self.error = None;
        cx.emit(CommitPanelEvent::Commit(CommitRequest { repos, message, amend: self.amend, push }));
        cx.notify();
    }

    /// The shell's answer to a [`CommitPanelEvent::Commit`]: `Ok` clears the message.
    pub fn commit_finished(&mut self, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        let committed = std::mem::take(&mut self.committing);
        match result {
            Ok(()) => {
                // what was left out is all that is left of those files: tick it again
                for file in committed {
                    hunk_choices::clear(&file, cx);
                }
                self.message.update(cx, |m, cx| m.set_value("", window, cx));
                self.amend = false;
                self.amend_message = None;
                self.error = None;
            }
            Err(message) => self.error = Some(message.into()),
        }
        cx.notify();
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let view = cx.entity();
        let mono = cx.theme().mono_font_family.clone();
        let selected = self.selection.keys.clone();
        let focused = self.focus.contains_focused(window, cx);
        let repos = self.repos.clone();
        let statuses = self.statuses.clone();
        let ticked = self.ticked.clone();
        let collapsed = self.collapsed.clone();
        let busy = self.busy;
        let wide = self.beside.is_some();
        let lines = self.lines.clone();
        let height = theme::tree_row_height() * rows.len() as f32;
        let lead = self.lead_ix().filter(|_| focused);
        let disclosure = self.disclosure.frame(window, cx);
        div()
            .id("commit-list-box")
            .relative()
            // in agentic mode the tasks follow right under the files
            .map(|list| if wide { list.h(height).flex_shrink(1.).min_h(px(60.)) } else { list.flex_1().min_h_0() })
            .track_focus(&crate::access::list_focus(&self.focus, window, cx))
            .role(Role::Tree)
            .aria_label("Changed files")
            .when(focused && lead.is_none() && access::keyboard(window), access::ring)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            .child(
                uniform_list("commit-list", rows.len(), move |range, _window, cx| {
                    // Draws a row; `ix` is its number, which ids and clicks use.
                    let draw = |ix: usize, row: &Row| -> AnyElement {
                            let is_selected = selected.contains(&row.key());
                            let line = if is_selected {
                                let bg = if focused || !wide { theme::selected() } else { theme::raised() };
                                ui::fade(ui::eid("commit-row", ix), bg, bg)
                            } else {
                                ui::fade_row(ui::eid("commit-row", ix), theme::hover())
                            }
                            .flex()
                            .items_center()
                            .gap(px(ROW_GAP))
                            .h(theme::tree_row_height())
                            .w_full()
                            .pr(px(10.))
                            .rounded(theme::radius())
                            .whitespace_nowrap()
                            .cursor_pointer();
                            let click_view = view.clone();
                            let line = line.on_click(move |event: &ClickEvent, window, cx| {
                                click_view.update(cx, |this, cx| this.click_row(ix, event, window, cx));
                            });
                            let menu_view = view.clone();
                            let line = line.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                                let at = event.position;
                                menu_view.update(cx, |this, cx| this.open_menu(ix, at, window, cx));
                            });
                            let tick_view = view.clone();
                            let line = match row {
                                Row::Repo(repo) => {
                                    let repo = *repo;
                                    let files = statuses.get(repo).and_then(|s| s.as_ref()).map(|s| s.files.as_slice()).unwrap_or_default();
                                    let on = files.iter().filter(|f| ticked.contains(&(repo, f.path.clone()))).count();
                                    let branch = statuses.get(repo).and_then(|s| s.as_ref()).and_then(|s| s.branch.clone()).unwrap_or_default();
                                    let open = !collapsed.contains(&row.key());
                                    let (fold, under) = (row.key(), row.clone());
                                    let chevron_view = view.clone();
                                    let name = repos.get(repo).map(|r| r.name.clone()).unwrap_or_default();
                                    line.pl(px(REPO_INSET))
                                        .list_row(Role::TreeItem, format!("{name}, {on} of {} in the commit", files.len()), is_selected, lead == Some(ix))
                                        .aria_level(1)
                                        .aria_expanded(open)
                                        .child(
                                            ui::clickable(ui::eid("commit-repo-fold", repo))
                                                .in_list()
                                                .aria_label(if open { "Fold" } else { "Unfold" })
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .justify_center()
                                                .size(px(CHEVRON))
                                                .child(collapse::chevron(ui::eid("commit-repo-chevron", repo), open, theme::muted()))
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    chevron_view.update(cx, |this, cx| this.toggle_collapsed(fold.clone(), cx));
                                                }),
                                        )
                                        .child(tick_box(ui::eid("commit-repo-tick", repo), if on == 0 { Some(false) } else if on == files.len() { Some(true) } else { None }, busy, move |cx| {
                                            tick_view.update(cx, |this, cx| this.toggle_under(&under, cx));
                                        }))
                                        .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(repos.get(repo).map(|r| r.name.clone()).unwrap_or_default()))
                                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_size(theme::font_tiny()).text_color(theme::muted()).child(branch))
                                        .when(wide, |line| line.child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(files_word(files.len()))))
                                }
                                Row::Dir(repo, folder) => {
                                    let repo = *repo;
                                    let files = statuses.get(repo).and_then(|s| s.as_ref()).map(|s| s.files.as_slice()).unwrap_or_default();
                                    let (mut count, mut on) = (0, 0);
                                    for file in files.iter().filter(|file| folder.holds(file)) {
                                        count += 1;
                                        on += usize::from(ticked.contains(&(repo, file.path.clone())));
                                    }
                                    let open = !collapsed.contains(&row.key());
                                    let (fold, under) = (row.key(), row.clone());
                                    let chevron_view = view.clone();
                                    let id = |part: &str| ElementId::Name(format!("commit-dir-{part}:{repo}:{}", folder.path).into());
                                    line.pl(px(REPO_INSET) + theme::tree_indent() * folder.depth as f32)
                                        .list_row(Role::TreeItem, format!("{}, {on} of {count} in the commit", folder.label), is_selected, lead == Some(ix))
                                        .aria_level(folder.depth + 1)
                                        .aria_expanded(open)
                                        .child(
                                            ui::clickable(id("fold"))
                                                .in_list()
                                                .aria_label(if open { "Fold" } else { "Unfold" })
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .justify_center()
                                                .size(px(CHEVRON))
                                                .child(collapse::chevron(id("chevron"), open, theme::muted()))
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    chevron_view.update(cx, |this, cx| this.toggle_collapsed(fold.clone(), cx));
                                                }),
                                        )
                                        .child(tick_box(id("tick"), if on == 0 { Some(false) } else if on == count { Some(true) } else { None }, busy, move |cx| {
                                            tick_view.update(cx, |this, cx| this.toggle_under(&under, cx));
                                        }))
                                        .child(ui::glyph(file_icons::for_folder(false), theme::icon_size(), theme::muted()))
                                        .child(div().min_w_0().truncate().child(folder.label.clone()))
                                        .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(files_word(count)))
                                        .explain(SharedString::from(folder.path.clone()))
                                }
                                Row::File(repo, file, depth) => {
                                    let repo = *repo;
                                    let (word, colour) = change_word(&file.kind);
                                    let plain = file.path.trim_end_matches('/');
                                    let name = plain.rsplit('/').next().unwrap_or(plain).to_string();
                                    let icon = if file.path.ends_with('/') {
                                        ui::glyph(file_icons::for_folder(false), theme::icon_size(), theme::muted()).into_any_element()
                                    } else {
                                        ui::file_icon(file_icons::for_file(&name)).into_any_element()
                                    };
                                    let tip = SharedString::from(format!("{} · {word}", file.path));
                                    let on = ticked.contains(&(repo, file.path.clone()));
                                    // some of its changes are unticked in its diff
                                    let some = on && repos.get(repo).is_some_and(|r| !hunk_choices::excluded(&r.dir.join(&file.path), cx).is_empty());
                                    let path = file.path.clone();
                                    // Ticks line up with those of the folders beside it, past their chevron. The same
                                    // parts as there, not their sum: GPUI rounds each length to whole pixels, so at 110%
                                    // zoom a sum lands a pixel off.
                                    let included = if some { "partly in the commit" } else if on { "in the commit" } else { "not in the commit" };
                                    line.pl(px(REPO_INSET) + theme::tree_indent() * *depth as f32)
                                        .list_row(Role::TreeItem, format!("{name}, {word}, {included}"), is_selected, lead == Some(ix))
                                        .aria_level(depth + 1)
                                        .child(div().flex_none().size(px(CHEVRON)))
                                        .child(tick_box(ui::eid("commit-tick", ix), if some { None } else { Some(on) }, busy, move |cx| {
                                            tick_view.update(cx, |this, cx| this.toggle_file(repo, &path, cx));
                                        }))
                                        .child(icon)
                                        .child(div().flex_1().min_w_0().truncate().text_color(colour).child(name))
                                        .when(some, |line| {
                                            line.child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child("partly"))
                                        })
                                        .children(lines.get(repo).filter(|_| wide).and_then(|lines| lines.get(&file.path)).map(|(added, removed)| line_counts(*added, *removed, &mono)))
                                        .explain(tip.clone())
                                }
                            };
                            div().w_full().h(theme::tree_row_height()).px(px(6.)).child(line).into_any_element()
                    };
                    range
                        .map(|ix| match &disclosure {
                            Some(frame) => frame.uniform_row(ix, draw(ix, &rows[ix]), theme::tree_row_height(), theme::panel(), |n, row| {
                                draw(GHOST_ROWS + n, row)
                            }),
                            None => draw(ix, &rows[ix]),
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .child(ui::scrollbar(&self.scroll, true))
    }
}

impl CommitPanel {
    /// A banner per repo with a merge, rebase, cherry-pick or revert in progress: what it is, how
    /// many files still have conflicts, and the way on (Resolve…, or Continue once they are
    /// resolved; Abort… asks in the Conflicts dialog).
    fn render_in_progress(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::conflicts_dialog::{abort_label, continue_label, ConflictAction};
        let accent = theme::active_accent(cx).color();
        let multi = self.repos.len() > 1;
        self.statuses
            .iter()
            .enumerate()
            .filter_map(|(ix, status)| {
                let state = status.as_ref()?.in_progress.as_ref()?;
                let repo = self.repos.get(ix)?.clone();
                let left = state.files.len();
                let what = match left {
                    0 => "All conflicts resolved".to_string(),
                    1 => "1 file with conflicts".to_string(),
                    n => format!("{n} files with conflicts"),
                };
                let title = if multi { format!("{} · {}", repo.name, state.title) } else { state.title.clone() };
                let emit = |action: ConflictAction| cx.listener(move |_, _, _, cx| cx.emit(CommitPanelEvent::Conflicts(action.clone())));
                let buttons = div()
                    .flex()
                    .gap(px(6.))
                    .mt(px(4.))
                    .child(if left > 0 {
                        ui::button(ui::eid("commit-resolve", ix), "Resolve…", ui::ButtonKind::Primary(accent), false)
                            .h(px(24.))
                            .on_click(emit(ConflictAction::Show))
                    } else {
                        ui::button(ui::eid("commit-continue", ix), continue_label(state), ui::ButtonKind::Primary(accent), false)
                            .h(px(24.))
                            .on_click(emit(ConflictAction::Continue(repo.clone())))
                    })
                    .child(
                        ui::button(ui::eid("commit-abort", ix), format!("{}…", abort_label(state)), ui::ButtonKind::Secondary, false)
                            .h(px(24.))
                            .on_click(emit(ConflictAction::Show)),
                    );
                Some(
                    div()
                        .flex()
                        .flex_none()
                        .flex_col()
                        .gap(px(2.))
                        .mx(px(8.))
                        .mb(px(6.))
                        .p(px(8.))
                        .rounded(theme::radius())
                        .border_1()
                        .border_color(theme::border_popover())
                        .bg(theme::raised())
                        .text_size(theme::font_small())
                        .child(div().flex().items_center().gap(px(6.)).child(ui::status(if left > 0 { ui::Status::NeedsYou } else { ui::Status::Done }, px(13.))).child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title)))
                        .child(div().text_color(theme::muted()).child(what))
                        .child(buttons)
                        .into_any_element(),
                )
            })
            .collect()
    }
}

/// Left padding of a repo row, before its chevron.
const REPO_INSET: f32 = 6.;
/// The repo row's fold chevron box.
const CHEVRON: f32 = 10.;
/// Space between a row's parts.
const ROW_GAP: f32 = 8.;

/// "1 file" or "N files", for menu labels.
fn files_word(n: usize) -> String {
    match n {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}

/// A 14 px check box; `None` is "some ticked". Its click does not select the row.
fn tick_box(id: ElementId, state: Option<bool>, disabled: bool, on_toggle: impl Fn(&mut App) + 'static) -> impl IntoElement {
    let filled = state != Some(false);
    ui::clickable(id)
        .in_list()
        .role(Role::CheckBox)
        .aria_label("In the commit")
        .aria_toggled(state.map_or(Toggled::Mixed, Toggled::from))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(15.))
        .rounded(px(3.))
        .border_1()
        .map(|b| if filled { b.bg(theme::text()).border_color(theme::text()) } else { b.bg(theme::input_bg()).border_color(theme::border_popover()) })
        .map(|b| match state {
            Some(true) => b.child(ui::glyph(assets::ICON_CHECK, px(11.), theme::panel())),
            None => b.child(div().w(px(7.)).h(px(2.)).rounded(px(1.)).bg(theme::panel())),
            Some(false) => b,
        })
        .when(!disabled, |b| {
            b.cursor_pointer().on_click(move |_, _, cx| {
                cx.stop_propagation();
                on_toggle(cx);
            })
        })
}

/// A square icon button of the panel's toolbar.
fn tool(id: &'static str, icon: &'static str, tip: &'static str, disabled: bool) -> ui::Press {
    tool_with(id, ui::glyph(icon, px(14.), theme::text_soft()).into_any_element(), tip, disabled)
}

fn tool_with(id: &'static str, icon: AnyElement, tip: &'static str, disabled: bool) -> ui::Press {
    ui::clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(theme::radius())
        .when(!disabled, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())))
        .when(disabled, |b| b.opacity(0.4).unusable(true))
        .explain(tip)
        .child(icon)
}

impl CommitPanel {
    /// Show diff, Rollback and Refresh: in the panel's own bar, or in the header above it in
    /// agentic mode.
    pub fn render_tools(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let busy = self.busy;
        let ticked = self.ticked.len();
        let selected_file = self.lead_ix().filter(|ix| matches!(self.rows.get(*ix), Some(Row::File(..))));
        vec![
            tool("commit-show-diff", assets::ICON_DIFF, "Show diff (Enter)", selected_file.is_none())
                    .when_some(selected_file, |b, ix| b.on_click(cx.listener(move |this, _, _, cx| this.activate(ix, cx))))
                .into_any_element(),
            tool("commit-rollback", assets::ICON_ROLLBACK, "Rollback ticked files…", ticked == 0 || busy).when(ticked > 0 && !busy, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        let files = this.ticked_files();
                        cx.emit(CommitPanelEvent::Rollback(files));
                    }))
                })
                .into_any_element(),
            tool("commit-checks", assets::ICON_CHECKS, "Checks: run the tests and look at the page", false)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CommitPanelEvent::OpenChecks)))
                .into_any_element(),
            tool_with("commit-refresh", self.spin.icon("commit-refresh-spin", ui::glyph(assets::ICON_RELOAD, px(14.), theme::text_soft()), cx), "Refresh", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.spin.start();
                        cx.notify();
                        cx.emit(CommitPanelEvent::Refresh);
                    }))
                .into_any_element(),
        ]
    }
}

impl Render for CommitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy;
        let generating = self.generating;
        // only files that are listed stay ticked (`set_statuses`)
        let ticked = self.ticked.len();
        let total = self.changed_count();
        let has_message = !self.message.read(cx).value().trim().is_empty();
        let disabled = busy || generating || ticked == 0 || !has_message;
        let can_generate = !busy && !generating && ticked > 0;
        let wide = self.beside.is_some();
        let beside = self.beside.clone().map(|claude| claude.update(cx, |claude, cx| claude.render_beside(cx))).unwrap_or_default();
        let loaded = self.statuses.iter().any(Option::is_some);

        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(36.))
            .pl(px(16.))
            .pr(px(6.))
            .child(div().flex_1().text_size(theme::font_small()).text_color(theme::muted()).child(match (total, ticked) {
                (0, _) => "No changes".to_string(),
                (total, ticked) => format!("{ticked} of {total} files ticked"),
            }))
            .children((!wide).then(|| self.render_tools(cx)).into_iter().flatten());

        let banners = self.render_in_progress(cx);
        let list = if total == 0 && wide {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(24.))
                .py(px(32.))
                .text_center()
                .child(if loaded {
                    div().font_weight(FontWeight::MEDIUM).child("No changes yet")
                } else {
                    div().flex().justify_center().child(ui::loading("Reading git…"))
                })
                .child(div().text_size(theme::font_small()).text_color(theme::muted()).child("Files Claude edits in this session show up here."))
                .into_any_element()
        } else if total == 0 {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .text_color(theme::muted())
                .child(if loaded {
                    div().w_full().min_w_0().text_center().child("No local changes. Edited files show up here.")
                } else {
                    div().child(ui::loading("Reading git…"))
                })
                .into_any_element()
        } else {
            self.render_list(window, cx).into_any_element()
        };

        let bottom = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(if wide { 8. } else { 10. }))
            .p(px(12.))
            .border_t_1()
            .border_color(theme::border())
            // The id lets scripts click into the message.
            .child(
                ui::clickable("commit-message")
                    .relative()
                    .child(Textarea::new(&self.message).aria_label("Commit message").bg(theme::input_bg()).text_size(theme::font_size()).disabled(busy || generating))
                    .child(div().absolute().right(px(4.)).bottom(px(4.)).child(
                        tool("commit-generate-message", assets::ICON_SPARKLES, "Write the message with Claude", !can_generate).when(can_generate, |b| {
                            b.on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.generate_message(window, cx)
                            }))
                        }),
                    )),
            )
            .when_some(self.error.clone(), |col, error| {
                col.child(ui::error_text(error).id("commit-panel-error").test_support())
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        ui::checkbox("commit-amend", self.amend, "Amend the last commit", div().text_color(theme::text_soft()).child("Amend the last commit"))
                            .when(!busy, |c| c.on_click(cx.listener(|this, _, window, cx| this.toggle_amend(window, cx)))),
                    )
                    .child(div().flex_1())
                    .when(busy, |row| {
                        row.child(ui::loading_small("Committing…"))
                    })
                    .when(generating, |row| {
                        row.child(ui::loading_small("Writing message…"))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        ui::button("commit-panel-commit", if self.amend { "Amend Commit" } else { "Commit" }, ui::ButtonKind::Primary(accent), disabled)
                            .flex_1()
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, _, cx| this.commit(false, cx)))),
                    )
                    .child(
                        ui::button("commit-panel-push", "Commit and Push…", ui::ButtonKind::Secondary, disabled)
                            .flex_1()
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, _, cx| this.commit(true, cx)))),
                    ),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .map(|panel| if wide { panel.pt(px(6.)) } else { panel.child(toolbar) })
            .children(banners)
            .child(list)
            .when(wide, |panel| {
                panel.child(div().id("commit-beside").flex_1().min_h_0().mt(px(4.)).overflow_y_scroll().flex().flex_col().children(beside))
            })
            .when(!wide || total > 0, |panel| panel.child(bottom))
            .when_some(self.menu.as_ref(), |panel, menu| panel.child(self.render_menu(menu, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{in_folder, push_tree, FileChange, Row, RowKey};

    fn drawn(paths: &[&str], collapsed: &[&str]) -> Vec<String> {
        let files: Vec<FileChange> = paths.iter().map(|path| FileChange { path: path.to_string(), kind: "?".into(), staged: false }).collect();
        let collapsed = collapsed.iter().map(|dir| RowKey::Dir(0, dir.to_string())).collect();
        let mut rows = Vec::new();
        push_tree(0, &files.iter().collect::<Vec<_>>(), 0, 1, &collapsed, &mut rows);
        rows.iter()
            .map(|row| match row {
                Row::Repo(_) => unreachable!(),
                Row::Dir(_, folder) => format!("{}{}/", "  ".repeat(folder.depth - 1), folder.label),
                Row::File(_, file, depth) => format!("{}{}", "  ".repeat(depth - 1), file.path),
            })
            .collect()
    }

    #[test]
    fn files_are_listed_in_their_folders() {
        let paths = ["README.md", "new/Zed.rs", "new/deep/er/a.rs", "new/deep/er/b.rs", "new/alpha.rs", "src/one/x.rs", "src-old/y.rs", "é/ü/z.rs", "nested/"];
        assert_eq!(
            drawn(&paths, &[]),
            [
                "new/",
                "  deep / er/",
                "    new/deep/er/a.rs",
                "    new/deep/er/b.rs",
                "  new/alpha.rs",
                "  new/Zed.rs",
                "src / one/",
                "  src/one/x.rs",
                "src-old/",
                "  src-old/y.rs",
                "é / ü/",
                "  é/ü/z.rs",
                "nested/",
                "README.md",
            ]
        );
    }

    #[test]
    fn a_closed_folder_hides_what_is_in_it() {
        assert_eq!(drawn(&["a/b/x", "a/y", "ab/z"], &["a"]), ["a/", "ab/", "  ab/z"]);
        assert_eq!(drawn(&["a/b/x", "a/y"], &["a/b"]), ["a/", "  b/", "  a/y"]);
    }

    #[test]
    fn a_folder_holds_only_what_is_below_it() {
        assert!(in_folder("a", "a/b/c"));
        assert!(!in_folder("a", "ab/c"));
        assert!(!in_folder("a", "a"));
    }
}
