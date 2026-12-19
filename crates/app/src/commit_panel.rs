//! The Commit tool window (PhpStorm's, in the left panel): the changed files of every repo of
//! the ticket, grouped per repo, each with a check box; a commit message; "Amend"; and Commit /
//! Commit and Push. Double click or Enter on a file opens its diff, Space ticks it. As in
//! PhpStorm, changed tracked files start ticked and new (unversioned) files do not.
//!
//! Right-clicking a file opens its menu: Show Diff, Open in Editor, Rollback…, Delete…, Show Git
//! History, Add to .gitignore (new files), Add to Claude and the copy-path entries. A repo
//! heading's menu rolls back all of its files or opens its Git Log.
//!
//! The panel only collects what to do: committing, pushing and rolling back are done by the
//! shell (`shell/vcs.rs`), which runs one git action at a time and reports in cards.
//!
//! The sparkles button next to "Amend" has Claude write the message from the ticked changes
//! (`api::generate_commit_message`), as PhpStorm's AI Assistant does.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FileChange, RepoStatus};

use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::shell::change_word;
use crate::collapse::{self, Disclosure};
use crate::file_menu;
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
    /// Read git state again.
    Refresh,
    /// "Open in Editor" of a file's menu.
    OpenFile(PathBuf),
    /// "Delete…" of a file's menu; the files panel asks first.
    Delete(PathBuf),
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

/// The open right-click menu: the row it is for and where it opened.
struct RowMenu {
    row: Row,
    at: Point<Pixels>,
}

/// A row of the list: a repo heading or one of its files.
#[derive(Debug, Clone, PartialEq)]
enum Row {
    Repo(usize),
    File(usize, FileChange),
}

pub struct CommitPanel {
    repos: Vec<RepoRoot>,
    statuses: Vec<Option<RepoStatus>>,
    rows: Rc<Vec<Row>>,
    /// (repo index, path) of the ticked files.
    ticked: HashSet<(usize, String)>,
    /// Files seen before: a file that shows up for the first time gets the default tick once.
    seen: HashSet<(usize, String)>,
    collapsed: HashSet<usize>,
    /// A repo's files sliding open or shut.
    disclosure: Disclosure<Row>,
    selected: Option<usize>,
    message: Entity<TextareaState>,
    amend: bool,
    /// The message "Amend" filled in, so unticking it can take it out again.
    amend_message: Option<String>,
    busy: bool,
    /// The Refresh icon turning until the shell has read git state again.
    spin: ui::Spin,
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
        let message = cx.new(|cx| TextareaState::new(window, cx).placeholder("Commit message").auto_grow(3, 10));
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
        let statuses = vec![None; repos.len()];
        CommitPanel {
            repos,
            statuses,
            rows: Rc::new(Vec::new()),
            ticked: HashSet::new(),
            seen: HashSet::new(),
            collapsed: HashSet::new(),
            disclosure: Disclosure::default(),
            selected: None,
            message,
            amend: false,
            amend_message: None,
            busy: false,
            spin: ui::Spin::default(),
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

    pub fn focus_message(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.message.update(cx, |message, cx| message.focus(window, cx));
    }

    /// The shell has read git state again (also when nothing changed): the Refresh icon stops.
    pub fn git_read(&mut self, cx: &mut Context<Self>) {
        self.spin.stop(cx, |this| &mut this.spin);
    }

    /// Git state per repo, in the order of the repos.
    pub fn set_statuses(&mut self, statuses: Vec<Option<RepoStatus>>, cx: &mut Context<Self>) {
        let selected = self.selected.and_then(|ix| self.rows.get(ix).cloned());
        self.statuses = statuses;
        let mut present = HashSet::new();
        for (repo, status) in self.statuses.iter().enumerate() {
            for file in status.iter().flat_map(|s| &s.files) {
                let key = (repo, file.path.clone());
                if self.seen.insert(key.clone()) && file.kind != "?" {
                    self.ticked.insert(key.clone());
                }
                present.insert(key);
            }
        }
        // Committed or rolled back: forget them, so they start fresh when they change again.
        self.ticked.retain(|key| present.contains(key));
        self.seen.retain(|key| present.contains(key));
        self.rebuild_rows();
        // Keep the same row selected when it is still there.
        self.selected = selected.and_then(|row| self.rows.iter().position(|r| same_row(r, &row))).or(self.selected.filter(|ix| *ix < self.rows.len()));
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        for (repo, status) in self.statuses.iter().enumerate() {
            let Some(status) = status.as_ref().filter(|s| s.error.is_none() && !s.files.is_empty()) else { continue };
            rows.push(Row::Repo(repo));
            if !self.collapsed.contains(&repo) {
                rows.extend(status.files.iter().map(|file| Row::File(repo, file.clone())));
            }
        }
        self.rows = Rc::new(rows);
        self.disclosure.stop();
    }

    fn files_of(&self, repo: usize) -> &[FileChange] {
        self.statuses.get(repo).and_then(|s| s.as_ref()).map(|s| s.files.as_slice()).unwrap_or_default()
    }

    fn ticked_in(&self, repo: usize) -> usize {
        self.files_of(repo).iter().filter(|f| self.ticked.contains(&(repo, f.path.clone()))).count()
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
        if !self.ticked.remove(&key) {
            self.ticked.insert(key);
        }
        cx.notify();
    }

    fn toggle_repo(&mut self, repo: usize, cx: &mut Context<Self>) {
        let paths: Vec<String> = self.files_of(repo).iter().map(|f| f.path.clone()).collect();
        let all = self.ticked_in(repo) == paths.len();
        for path in paths {
            if all {
                self.ticked.remove(&(repo, path));
            } else {
                self.ticked.insert((repo, path));
            }
        }
        cx.notify();
    }

    fn toggle_collapsed(&mut self, repo: usize, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&repo) {
            self.collapsed.insert(repo);
        }
        let before = self.rows.clone();
        self.rebuild_rows();
        if let Some(at) = self.rows.iter().position(|row| *row == Row::Repo(repo)) {
            self.disclosure.changed(at, &before, &self.rows);
        }
        cx.notify();
    }

    fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.rows.len() {
            return; // a row of a closing repo, while it fades
        }
        self.selected = Some(ix);
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn activate(&mut self, ix: usize, cx: &mut Context<Self>) {
        match self.rows.get(ix).cloned() {
            Some(Row::File(repo, file)) => {
                if let Some(root) = self.repos.get(repo).cloned() {
                    cx.emit(CommitPanelEvent::OpenDiff { repo: root, file });
                }
            }
            Some(Row::Repo(repo)) => self.toggle_collapsed(repo, cx),
            None => {}
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => self.select(self.selected.map_or(0, |ix| (ix + 1).min(count - 1)), window, cx),
            "up" => self.select(self.selected.map_or(0, |ix| ix.saturating_sub(1)), window, cx),
            "enter" => {
                if let Some(ix) = self.selected {
                    self.activate(ix, cx);
                }
            }
            "space" => match self.selected.and_then(|ix| self.rows.get(ix).cloned()) {
                Some(Row::File(repo, file)) => self.toggle_file(repo, &file.path, cx),
                Some(Row::Repo(repo)) => self.toggle_repo(repo, cx),
                None => return,
            },
            "left" => match self.selected.and_then(|ix| self.rows.get(ix).cloned()) {
                Some(Row::Repo(repo)) if !self.collapsed.contains(&repo) => self.toggle_collapsed(repo, cx),
                _ => return,
            },
            "right" => match self.selected.and_then(|ix| self.rows.get(ix).cloned()) {
                Some(Row::Repo(repo)) if self.collapsed.contains(&repo) => self.toggle_collapsed(repo, cx),
                _ => return,
            },
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Selects row `ix` and opens its right-click menu at `at`.
    fn open_menu(&mut self, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix).cloned() else {
            return; // a row of a closing repo, while it fades
        };
        self.select(ix, window, cx);
        self.menu = Some(RowMenu { row, at });
        cx.notify();
    }

    fn render_menu(&self, menu: &RowMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        let mut rows: Vec<AnyElement> = Vec::new();
        match &menu.row {
            Row::Repo(repo) => {
                let Some(root) = self.repos.get(*repo).cloned() else {
                    return div().into_any_element();
                };
                let files = self.files_of(*repo).to_vec();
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
            }
            Row::File(repo, file) => {
                let Some(root) = self.repos.get(*repo).cloned() else {
                    return div().into_any_element();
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
                    rows.push(ui::menu_item("commit-menu-delete", label, String::new(), cx, Box::new(move |_, _, cx| cx.emit(CommitPanelEvent::Delete(full.clone())))).text_color(theme::red_text()).into_any_element());
                }
            }
        }
        ui::context_menu(menu.at, 1, ui::menu_popup(px(240.), cx).id("commit-menu").children(rows)).into_any_element()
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
                    api::generate_commit_message(&repos, amend, claude.connection, claude.provider, &claude.commit_message_instructions)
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
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let selected = self.selected;
        let focused = self.focus.contains_focused(window, cx);
        let repos = self.repos.clone();
        let statuses = self.statuses.clone();
        let ticked = self.ticked.clone();
        // ticked files with changes unticked in their diff
        let partly: HashSet<(usize, String)> = self
            .ticked
            .iter()
            .filter(|(repo, path)| !hunk_choices::excluded(&self.repos[*repo].dir.join(path), cx).is_empty())
            .cloned()
            .collect();
        let collapsed = self.collapsed.clone();
        let busy = self.busy;
        let disclosure = self.disclosure.frame(window, cx);
        div()
            .id("commit-list-box")
            .relative()
            .flex_1()
            .min_h_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            .child(
                uniform_list("commit-list", rows.len(), move |range, _window, _cx| {
                    // Draws a row; `ix` is its number, which ids and clicks use.
                    let draw = |ix: usize, row: &Row| -> AnyElement {
                            let is_selected = selected == Some(ix);
                            let line = if is_selected {
                                let bg = if focused { theme::selected() } else { theme::raised() };
                                ui::fade(ui::eid("commit-row", ix), bg, bg)
                            } else {
                                ui::fade_row(ui::eid("commit-row", ix), theme::hover())
                            }
                            .flex()
                            .items_center()
                            .gap(px(ROW_GAP))
                            .h(theme::tree_row_height())
                            .w_full()
                            .pr(px(8.))
                            .rounded(theme::radius_row())
                            .whitespace_nowrap()
                            .cursor_pointer();
                            let click_view = view.clone();
                            let line = line.on_click(move |event: &ClickEvent, window, cx| {
                                click_view.update(cx, |this, cx| {
                                    this.select(ix, window, cx);
                                    if event.click_count() == 2 {
                                        this.activate(ix, cx);
                                    }
                                });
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
                                    let files = statuses.get(repo).and_then(|s| s.as_ref()).map(|s| s.files.clone()).unwrap_or_default();
                                    let on = files.iter().filter(|f| ticked.contains(&(repo, f.path.clone()))).count();
                                    let branch = statuses.get(repo).and_then(|s| s.as_ref()).and_then(|s| s.branch.clone()).unwrap_or_default();
                                    let open = !collapsed.contains(&repo);
                                    let chevron_view = view.clone();
                                    line.pl(px(REPO_INSET))
                                        .child(
                                            ui::clickable(ui::eid("commit-repo-fold", repo))
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .justify_center()
                                                .size(px(CHEVRON))
                                                .child(collapse::chevron(ui::eid("commit-repo-chevron", repo), open, theme::muted()))
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    chevron_view.update(cx, |this, cx| this.toggle_collapsed(repo, cx));
                                                }),
                                        )
                                        .child(tick_box(ui::eid("commit-repo-tick", repo), if on == 0 { Some(false) } else if on == files.len() { Some(true) } else { None }, accent, busy, move |cx| {
                                            tick_view.update(cx, |this, cx| this.toggle_repo(repo, cx));
                                        }))
                                        .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(repos.get(repo).map(|r| r.name.clone()).unwrap_or_default()))
                                        .child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_size(theme::font_tiny()).text_color(theme::muted()).child(branch))
                                        .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(match files.len() {
                                            1 => "1 file".to_string(),
                                            n => format!("{n} files"),
                                        }))
                                }
                                Row::File(repo, file) => {
                                    let repo = *repo;
                                    let (word, colour) = change_word(&file.kind);
                                    let plain = file.path.trim_end_matches('/');
                                    let (dir, name) = match plain.rsplit_once('/') {
                                        Some((dir, name)) => (dir.to_string(), name.to_string()),
                                        None => (String::new(), plain.to_string()),
                                    };
                                    let icon = if file.path.ends_with('/') {
                                        ui::glyph(file_icons::for_folder(false), theme::icon_size(), theme::muted()).into_any_element()
                                    } else {
                                        ui::file_icon(file_icons::for_file(&name)).into_any_element()
                                    };
                                    let on = ticked.contains(&(repo, file.path.clone()));
                                    let some = partly.contains(&(repo, file.path.clone()));
                                    let path = file.path.clone();
                                    // Ticks line up with the repo row's tick, past its chevron.
                                    line.pl(px(REPO_INSET + CHEVRON + ROW_GAP))
                                        .child(tick_box(ui::eid("commit-tick", ix), if some { None } else { Some(on) }, accent, busy, move |cx| {
                                            tick_view.update(cx, |this, cx| this.toggle_file(repo, &path, cx));
                                        }))
                                        .child(icon)
                                        .child(div().flex_none().max_w(px(200.)).truncate().when(!is_selected, |d| d.text_color(colour)).child(name))
                                        .child(div().flex_1().min_w_0().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir))
                                        .when(some, |line| {
                                            line.child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child("partly"))
                                        })
                                        .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(word))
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
                        .border_color(if left > 0 { theme::red_text().opacity(0.5) } else { theme::border() })
                        .bg(theme::raised())
                        .text_size(theme::font_small())
                        .child(div().flex().items_center().gap(px(6.)).child(if left > 0 { ui::glyph(assets::ICON_ALERT_TRIANGLE, px(13.), theme::red_text()) } else { ui::glyph(assets::ICON_CHECK, px(13.), theme::green_text()) }).child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title)))
                        .child(div().text_color(theme::muted()).child(what))
                        .child(buttons)
                        .into_any_element(),
                )
            })
            .collect()
    }
}

/// Left padding of a repo row, before its chevron.
const REPO_INSET: f32 = 4.;
/// The repo row's fold chevron box.
const CHEVRON: f32 = 14.;
/// Space between a row's parts.
const ROW_GAP: f32 = 6.;

/// Whether two rows are the same repo heading or the same file.
fn same_row(a: &Row, b: &Row) -> bool {
    match (a, b) {
        (Row::Repo(x), Row::Repo(y)) => x == y,
        (Row::File(rx, fx), Row::File(ry, fy)) => rx == ry && fx.path == fy.path,
        _ => false,
    }
}

/// A 14 px check box; `None` is "some ticked". Its click does not select the row.
fn tick_box(id: ElementId, state: Option<bool>, accent: Hsla, disabled: bool, on_toggle: impl Fn(&mut App) + 'static) -> impl IntoElement {
    let filled = state != Some(false);
    ui::clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded(px(3.))
        .border_1()
        .map(|b| if filled { b.bg(accent).border_color(accent) } else { b.bg(theme::input_bg()).border_color(theme::border_popover()) })
        .map(|b| match state {
            Some(true) => b.child(ui::glyph(assets::ICON_CHECK, px(11.), theme::on_accent())),
            None => b.child(div().w(px(7.)).h(px(2.)).rounded(px(1.)).bg(theme::on_accent())),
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
fn tool(id: &'static str, icon: &'static str, tip: &'static str, disabled: bool) -> impl ui::Clickable {
    tool_with(id, ui::glyph(icon, px(14.), theme::text_soft()).into_any_element(), tip, disabled)
}

fn tool_with(id: &'static str, icon: AnyElement, tip: &'static str, disabled: bool) -> impl ui::Clickable {
    ui::clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(theme::radius())
        .when(!disabled, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())))
        .when(disabled, |b| b.opacity(0.4))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .child(icon)
}

impl Render for CommitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy;
        let generating = self.generating;
        let ticked: usize = self
            .ticked_files()
            .iter()
            .map(|(_, files)| files.len())
            .sum();
        let total = self.changed_count();
        let has_message = !self.message.read(cx).value().trim().is_empty();
        let disabled = busy || generating || ticked == 0 || !has_message;
        let can_generate = !busy && !generating && ticked > 0;
        let selected_file = match self.selected.and_then(|ix| self.rows.get(ix)) {
            Some(Row::File(..)) => self.selected,
            _ => None,
        };
        let loaded = self.statuses.iter().any(Option::is_some);

        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(30.))
            .px(px(8.))
            .child(div().flex_1().text_size(theme::font_small()).text_color(theme::muted()).child(match (total, ticked) {
                (0, _) => "No changes".to_string(),
                (total, ticked) => format!("Changes · {ticked} of {total} ticked"),
            }))
            .child(
                tool("commit-show-diff", assets::ICON_DIFF, "Show diff (Enter)", selected_file.is_none())
                    .when_some(selected_file, |b, ix| b.on_click(cx.listener(move |this, _, _, cx| this.activate(ix, cx)))),
            )
            .child(
                tool("commit-rollback", assets::ICON_ROLLBACK, "Rollback ticked files…", ticked == 0 || busy).when(ticked > 0 && !busy, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        let files = this.ticked_files();
                        cx.emit(CommitPanelEvent::Rollback(files));
                    }))
                }),
            )
            .child(
                tool_with("commit-refresh", self.spin.icon("commit-refresh-spin", ui::glyph(assets::ICON_RELOAD, px(14.), theme::text_soft()), cx), "Refresh", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.spin.start();
                        cx.notify();
                        cx.emit(CommitPanelEvent::Refresh);
                    })),
            );

        let banners = self.render_in_progress(cx);
        let list = if total == 0 {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .text_color(theme::muted())
                .child(div().text_center().child(if loaded { "No local changes. Edited files show up here." } else { "Reading git…" }))
                .into_any_element()
        } else {
            self.render_list(window, cx).into_any_element()
        };

        let bottom = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(8.))
            .p(px(8.))
            .border_t_1()
            .border_color(theme::border())
            // The id lets scripts click into the message.
            .child(
                ui::clickable("commit-message")
                    .child(Textarea::new(&self.message).disabled(busy || generating)),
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
                        ui::checkbox("commit-amend", self.amend, accent, div().text_size(theme::font_small()).child("Amend"))
                            .when(!busy, |c| c.on_click(cx.listener(|this, _, window, cx| this.toggle_amend(window, cx)))),
                    )
                    .child(div().flex_1())
                    .when(busy, |row| {
                        row.child(
                            div()
                                .text_size(theme::font_small())
                                .text_color(theme::muted())
                                .child("Committing…"),
                        )
                    })
                    .when(generating, |row| {
                        row.child(
                            div()
                                .text_size(theme::font_small())
                                .text_color(theme::muted())
                                .child("Writing message…"),
                        )
                    })
                    .child(
                        tool(
                            "commit-generate-message",
                            assets::ICON_SPARKLES,
                            "Generate commit message with Claude",
                            !can_generate,
                        )
                        .when(can_generate, |b| {
                            b.on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.generate_message(window, cx)
                                }),
                            )
                        }),
                    ),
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
            .child(toolbar)
            .children(banners)
            .child(list)
            .child(bottom)
            .when_some(self.menu.as_ref(), |panel, menu| panel.child(self.render_menu(menu, cx)))
    }
}
