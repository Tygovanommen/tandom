//! The Git Log of a repo and the Git History of a file or folder, as a tab of the Git panel
//! (`git_panel.rs`, at the bottom at the full width, where the terminal is), in the spirit of PhpStorm's Git tool window: the commits
//! with their commit graph (lanes, merges, branch and tag labels), and on the right the selected
//! commit's changed files as a folder tree over its message and details. Clicking a file shows
//! its diff in the editor's diff preview tab; double-clicking opens it in a tab of its own.
//!
//! The right-click menu of a commit has PhpStorm's actions: Copy Revision Number, Checkout
//! Revision, New Branch, Compare with Local, Cherry-Pick, Revert Commit, Undo Commit, Drop
//! Commit, Reset Current Branch to Here and (in a file's history) Get This Revision. The view only asks; the
//! shell confirms the risky ones and runs them (`shell/git_log_actions.rs`), then calls
//! [`GitLogView::reload`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::gitlog::{self, CommitDetails, CommitFile, GraphRow, LogCommit, LogQuery, RefKind};

use crate::access::{self, Explained as _};
use crate::theme::px;
use crate::diff_view::DiffSource;
use crate::file_tree::RepoRoot;
use crate::{assets, file_icons, theme, ui};

/// How long the selection rests before the next commit is read while one is still being read.
const DETAILS_DELAY: Duration = Duration::from_millis(80);
/// Commits read at first; "Load more" adds as many again.
const PAGE: usize = 1000;
/// Width of one lane of the graph.
const LANE: f32 = 16.;
/// Room left of the first lane.
const GRAPH_PAD: f32 = 3.;
/// The messages line up past this many lanes; only rows with more start further right.
const GRAPH_LANES: usize = 6;
fn row_height() -> Pixels { px(26.) }
fn author_width() -> Pixels { px(110.) }
fn date_width() -> Pixels { px(130.) }
fn side_width() -> Pixels { px(400.) }

/// What a log tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTarget {
    pub repo: RepoRoot,
    /// Relative to the repo, with `/`; `None` for the whole repo.
    pub path: Option<String>,
    pub is_file: bool,
}

impl LogTarget {
    /// The editor-tab key: one tab per repo, folder or file.
    pub fn key(&self) -> String {
        format!("git-log:{}:{}", self.repo.dir.display(), self.path.as_deref().unwrap_or(""))
    }
}

/// What the user asked for in a menu; the shell runs it.
#[derive(Debug, Clone)]
pub enum LogAction {
    Checkout { hash: String },
    NewBranch { hash: String },
    /// Repo-wide: the files that differ between the commit and the working tree.
    CompareWithLocal { hash: String },
    CherryPick { hash: String },
    Revert { hash: String },
    /// The last commit (not pushed): back into local changes.
    UndoCommit,
    /// Remove a commit that is not pushed from the current branch.
    Drop { hash: String, subject: String },
    Reset { hash: String, subject: String },
    /// Write the file as it was in `hash` (called `rev_path` there) over `target`.
    GetRevision { hash: String, rev_path: String, target: String },
}

pub enum GitLogEvent {
    /// Open a diff in an editor tab of its own.
    OpenDiff(DiffSource),
    /// Show a diff in the editor's one diff preview tab, keeping focus in the log.
    PreviewDiff(DiffSource),
    OpenFile(PathBuf),
    Action { repo: RepoRoot, action: LogAction },
    /// Something for a card (Copy Revision Number).
    Info(String),
}

/// The list as last read.
#[derive(Default)]
struct LogData {
    commits: Vec<LogCommit>,
    graph: Vec<GraphRow>,
    /// Commits HEAD reaches (revert: in it; cherry-pick: not in it).
    in_head: HashSet<String>,
    /// Commits HEAD reaches that no remote branch has (drop: only these).
    unpushed: HashSet<String>,
    head: Option<String>,
    /// Today's and yesterday's date, for "Today 14:02".
    days: Option<(String, String)>,
    /// More commits than were read.
    more: bool,
}

/// An open right-click menu.
enum LogMenu {
    Commit { ix: usize, at: Point<Pixels> },
    File { file: CommitFile, at: Point<Pixels> },
}

pub struct GitLogView {
    target: LogTarget,
    all_branches: bool,
    limit: usize,
    data: Rc<LogData>,
    loading: bool,
    /// The Refresh icon turning while the commits are read.
    spin: ui::Spin,
    error: Option<SharedString>,
    generation: usize,
    filter_input: Entity<InputState>,
    filter: String,
    /// Indices into `data.commits` that pass the filter.
    visible: Rc<Vec<usize>>,
    /// The selected commit, by hash, so a reload keeps it.
    selected: Option<String>,
    /// The commit to select once it was read ([`Self::reveal`]).
    wanted: Option<String>,
    details: Option<Result<CommitDetails, SharedString>>,
    files_scroll: UniformListScrollHandle,
    /// The read of `details` that is under way; replacing it drops the one before.
    details_read: Option<Task<()>>,
    details_generation: usize,
    /// The file of the selected commit whose diff the preview tab shows.
    selected_file: Option<String>,
    menu: Option<LogMenu>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GitLogEvent> for GitLogView {}

impl ui::MenuOwner for GitLogView {
    fn close_menu(&mut self) {
        self.menu = None;
    }
}

impl GitLogView {
    pub fn new(target: LogTarget, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Message, author or hash"));
        let subscriptions = vec![cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.filter = input.read(cx).value().trim().to_lowercase();
                this.apply_filter();
                cx.notify();
            }
        })];
        // A file's history is the history of the current branch, as in PhpStorm.
        let all_branches = target.path.is_none();
        let mut this = GitLogView {
            target,
            all_branches,
            limit: PAGE,
            data: Rc::default(),
            loading: true,
            spin: ui::Spin::default(),
            error: None,
            generation: 0,
            filter_input,
            filter: String::new(),
            visible: Rc::default(),
            selected: None,
            wanted: None,
            details: None,
            files_scroll: UniformListScrollHandle::new(),
            details_read: None,
            details_generation: 0,
            selected_file: None,
            menu: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    /// The tab's name in the Git panel (which says "Git log" already): "backend",
    /// "History: notes.md".
    pub fn tab_title(&self) -> SharedString {
        match &self.target.path {
            None => self.target.repo.name.clone().into(),
            Some(path) => format!("History: {}", path.rsplit('/').next().unwrap_or(path)).into(),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The repo the log is of.
    pub fn repo_dir(&self) -> PathBuf {
        self.target.repo.dir.clone()
    }

    /// Reads the commits again (after a git action, or Refresh).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.spin.start();
        let dir = self.target.repo.dir.clone();
        let query = LogQuery { path: self.target.path.clone(), follow: self.target.is_file, all_branches: self.all_branches, limit: self.limit };
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let commits = gitlog::log(&dir, &query)?;
                    let graph = if query.follow { Vec::new() } else { gitlog::graph(&commits) };
                    let in_head = gitlog::head_commits(&dir, query.limit * 4);
                    let unpushed = gitlog::unpushed_commits(&dir, query.limit * 4);
                    let head = gitlog::head(&dir);
                    let days = gitlog::local_days(commits.first());
                    let more = commits.len() >= query.limit;
                    Ok::<_, tandom_core::gitops::GitError>(LogData { commits, graph, in_head, unpushed, head, days, more })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                this.spin.stop(cx, |this| &mut this.spin);
                match read {
                    Ok(data) => {
                        this.error = None;
                        this.data = Rc::new(data);
                        this.apply_filter();
                        if !this.select_wanted(cx) {
                            if this.data.more {
                                // It is further back.
                                this.limit *= 4;
                                this.reload(cx);
                                return;
                            }
                            this.wanted = None;
                        }
                        let still_there = this.selected.as_ref().is_some_and(|h| this.data.commits.iter().any(|c| c.hash == *h));
                        if still_there {
                            // Its files may differ now (amended, rebased away): read them again.
                            this.load_details(cx);
                        } else {
                            let first = this.visible.first().map(|&ix| this.data.commits[ix].hash.clone());
                            this.selected = None;
                            if let Some(hash) = first {
                                this.select_hash(hash, cx);
                            } else {
                                this.details = None;
                            }
                        }
                    }
                    Err(error) => {
                        this.error = Some(error.message.into());
                        this.data = Rc::default();
                        this.visible = Rc::default();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Selects commit `hash` and brings it into view, reading further back when it is not in the list
    /// yet. For a commit HEAD reaches.
    pub fn reveal(&mut self, hash: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.clear();
        self.filter_input.update(cx, |input, cx| input.set_value("", window, cx));
        self.apply_filter();
        self.wanted = Some(hash);
        // Else it is looked for in what is being read.
        if !self.select_wanted(cx) && !self.loading {
            self.reload(cx);
        }
        cx.notify();
    }

    /// False when there is a wanted commit that is not in the list.
    fn select_wanted(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(hash) = self.wanted.clone() else {
            return true;
        };
        let Some(row) = self.visible.iter().position(|&ix| self.data.commits[ix].hash == hash) else {
            return false;
        };
        self.wanted = None;
        self.select_hash(hash, cx);
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        true
    }

    fn apply_filter(&mut self) {
        let words: Vec<&str> = self.filter.split_whitespace().collect();
        let visible = self
            .data
            .commits
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                words.iter().all(|w| {
                    c.subject.to_lowercase().contains(w)
                        || c.author.to_lowercase().contains(w)
                        || c.hash.starts_with(w)
                        || c.refs.iter().any(|r| r.name.to_lowercase().contains(w))
                })
            })
            .map(|(ix, _)| ix)
            .collect();
        self.visible = Rc::new(visible);
    }

    fn selected_commit(&self) -> Option<&LogCommit> {
        let hash = self.selected.as_ref()?;
        self.data.commits.iter().find(|c| c.hash == *hash)
    }

    fn select_hash(&mut self, hash: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(hash.as_str()) {
            return;
        }
        self.selected = Some(hash);
        self.load_details(cx);
        cx.notify();
    }

    /// Reads the selected commit's files and message; in a file's history the diff of that file
    /// is shown right away.
    fn load_details(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = self.selected_commit().cloned() else {
            return;
        };
        self.details_generation += 1;
        let generation = self.details_generation;
        let dir = self.target.repo.dir.clone();
        let hash = commit.hash.clone();
        // Going through the list with a key held down: only read where it comes to rest.
        let wait = self.details_read.is_some().then_some(DETAILS_DELAY);
        self.details_read = Some(cx.spawn(async move |this, cx| {
            if let Some(wait) = wait {
                cx.background_executor().timer(wait).await;
            }
            let read = cx
                .background_spawn({
                    let (dir, hash) = (dir.clone(), hash.clone());
                    async move { gitlog::commit_details(&dir, &hash) }
                })
                .await;
            let current = this.update(cx, |this, cx| {
                if this.details_generation != generation {
                    return false;
                }
                let files = read.as_ref().map(|d| d.files.clone()).unwrap_or_default();
                let mut read = read;
                // Read again (Refresh): the branches stay up until they are read again too.
                if let (Ok(new), Some(Ok(old))) = (&mut read, this.details.as_mut()) {
                    if new.hash == old.hash {
                        (new.branches, new.more_branches) = (std::mem::take(&mut old.branches), old.more_branches);
                    }
                }
                this.details = Some(read.map_err(|e| e.message.into()));
                // Keep the file that was shown when the new commit changed it too; in a file's
                // history show the file itself; otherwise nothing until one is clicked.
                let wanted = commit.path.clone().or_else(|| this.target.path.clone().filter(|_| this.target.is_file));
                let keep = this.selected_file.clone().filter(|f| files.iter().any(|c| c.path == *f));
                let file = keep.or_else(|| wanted.filter(|w| files.iter().any(|c| c.path == *w)));
                match file.and_then(|path| files.iter().find(|f| f.path == path).cloned()) {
                    Some(file) => this.show_preview(&file, cx),
                    None => this.selected_file = None,
                }
                cx.notify();
                true
            });
            // Slow in a repo with many branches or a long history, so the files do not wait for it.
            if current.unwrap_or(false) {
                let (branches, more) = cx.background_spawn(async move { gitlog::containing_branches(&dir, &hash) }).await;
                this.update(cx, |this, cx| {
                    if let (true, Some(Ok(details))) = (this.details_generation == generation, this.details.as_mut()) {
                        (details.branches, details.more_branches) = (branches, more);
                        cx.notify();
                    }
                })
                .ok();
            }
            this.update(cx, |this, _| {
                if this.details_generation == generation {
                    this.details_read = None;
                }
            })
            .ok();
        }));
    }

    fn diff_source(&self, file: &CommitFile) -> Option<DiffSource> {
        let commit = self.selected_commit()?;
        Some(DiffSource::commit(self.target.repo.clone(), &commit.hash, file.path.clone(), file.old_path.clone()))
    }

    fn show_preview(&mut self, file: &CommitFile, cx: &mut Context<Self>) {
        let Some(source) = self.diff_source(file) else {
            return;
        };
        self.selected_file = Some(file.path.clone());
        cx.emit(GitLogEvent::PreviewDiff(source));
        cx.notify();
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let pos = self.selected.as_ref().and_then(|h| self.visible.iter().position(|&ix| self.data.commits[ix].hash == *h));
        let next = match pos {
            None => 0,
            Some(p) if down => (p + 1).min(self.visible.len().saturating_sub(1)),
            Some(p) => p.saturating_sub(1),
        };
        if let Some(&ix) = self.visible.get(next) {
            self.select_hash(self.data.commits[ix].hash.clone(), cx);
            self.scroll.scroll_to_item(next, ScrollStrategy::Center);
        }
    }

    fn set_all_branches(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.all_branches != all {
            self.all_branches = all;
            self.reload(cx);
        }
    }

    fn act(&mut self, action: LogAction, cx: &mut Context<Self>) {
        self.menu = None;
        cx.emit(GitLogEvent::Action { repo: self.target.repo.clone(), action });
        cx.notify();
    }

    // ----- drawing ---------------------------------------------------------------------------------

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // the tab says which repo
        let place = self.target.path.as_ref().map(|path| format!("{} / {}", self.target.repo.name, path.replace('/', " / "))).unwrap_or_default();
        let count = if self.loading && self.data.commits.is_empty() {
            String::new()
        } else if self.filter.is_empty() {
            let n = self.data.commits.len();
            format!("{n}{} commit{}", if self.data.more { "+" } else { "" }, if n == 1 { "" } else { "s" })
        } else {
            format!("{} of {}", self.visible.len(), self.data.commits.len())
        };
        let segment = |id: &'static str, label: &'static str, on: bool| {
            ui::clickable(id)
                .role(Role::RadioButton)
                .aria_toggled(on.into())
                .flex()
                .items_center()
                .h(px(24.))
                .px(px(12.))
                .rounded(theme::radius())
                .text_size(theme::font_small())
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(on, |s| s.bg(theme::border_input()).text_color(theme::text()))
                .when(!on, |s| s.text_color(theme::muted()).hover(|s| s.text_color(theme::text())))
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(42.))
            .px(px(10.))
            .child(
                ui::well()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .w(px(320.))
                    .flex_shrink(1.)
                    .min_w(px(140.))
                    .h(px(28.))
                    .pl(px(10.))
                    .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.filter_input).px_0().text_size(theme::font_size()).id("git-log-filter").aria_label("Filter commits").appearance(false).bordered(false).focus_bordered(false))),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(theme::radius())
                    .bg(theme::input_bg())
                    .child(segment("git-log-all", "All branches", self.all_branches).on_click(cx.listener(|this, _, _, cx| this.set_all_branches(true, cx))))
                    .child(segment("git-log-head", "Current branch", !self.all_branches).on_click(cx.listener(|this, _, _, cx| this.set_all_branches(false, cx)))),
            )
            .child(div().flex_1().min_w_0().truncate().text_align(TextAlign::Right).text_size(theme::font_small()).text_color(theme::muted()).child(place))
            .child(div().flex_none().whitespace_nowrap().text_size(theme::font_small()).text_color(theme::muted()).child(count))
    }

    /// The button in the panel's bar that reads the log again.
    pub fn render_refresh(&self, cx: &mut Context<Self>) -> impl IntoElement {
        ui::fade_row("git-log-refresh", theme::raised())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(theme::tool_size())
            .rounded(theme::radius())
            .cursor_pointer()
            .explain("Refresh")
            .child(self.spin.icon("git-log-refresh-spin", ui::glyph(assets::ICON_RELOAD, theme::tool_icon(), theme::muted()), cx))
            .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(error) = &self.error {
            return div().flex_1().flex().flex_col().child(message(error.clone())).into_any_element();
        }
        if self.loading && self.data.commits.is_empty() {
            return div().flex_1().flex().flex_col().child(ui::loading_area("Reading the log…")).into_any_element();
        }
        if self.data.commits.is_empty() {
            let text = if self.target.path.is_some() { "No commits touch this path yet." } else { "No commits yet." };
            return div().flex_1().flex().flex_col().child(message(text.into())).into_any_element();
        }
        let data = self.data.clone();
        let visible = self.visible.clone();
        let show_graph = self.filter.is_empty() && !data.graph.is_empty();
        let lanes = data.graph.iter().map(|row| row.lanes).max().unwrap_or(1).min(GRAPH_LANES);
        let selected = self.selected.clone();
        let view = cx.entity();
        let mono = cx.theme().mono_font_family.clone();
        let more_row = data.more && self.filter.is_empty();
        let count = visible.len() + usize::from(more_row);
        div()
            .id("git-log-list")
            .track_focus(&crate::access::list_focus(&self.focus, window, cx))
            .key_context("GitLog")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "down" => {
                    this.move_selection(true, cx);
                    cx.stop_propagation();
                }
                "up" => {
                    this.move_selection(false, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("git-log-rows", count, move |range, _window, _cx| {
                            range
                                .map(|row| {
                                    let Some(&ix) = visible.get(row) else {
                                        let view = view.clone();
                                        return div()
                                            .h(row_height())
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(ui::small_button("git-log-more", "Load more commits").on_click(move |_, _, cx| {
                                                view.update(cx, |this, cx| {
                                                    this.limit += PAGE;
                                                    this.reload(cx);
                                                })
                                            }))
                                            .into_any_element();
                                    };
                                    let commit = &data.commits[ix];
                                    let graph = show_graph.then(|| data.graph.get(ix).cloned()).flatten();
                                    let is_selected = selected.as_deref() == Some(commit.hash.as_str());
                                    let in_head = data.in_head.contains(&commit.hash);
                                    let is_head = data.head.as_deref() == Some(commit.hash.as_str());
                                    commit_row(row, ix, commit, graph, lanes, is_selected, in_head, is_head, data.days.as_ref(), &mono, &view)
                                })
                                .collect()
                        })
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .child(ui::scrollbar(&self.scroll, true)),
            )
            .into_any_element()
    }

    fn render_side(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let side = div().id("git-log-side").w(side_width()).flex_none().flex().flex_col().border_l_1().border_color(theme::border());
        let Some(commit) = self.selected_commit() else {
            return side.child(message("Select a commit to see its changes.".into()));
        };
        let details = match &self.details {
            None => return side.child(ui::loading_area("Reading…").text_size(theme::font_small())),
            Some(Err(error)) => return side.child(message(error.clone())),
            Some(Ok(details)) if details.hash == commit.hash => details,
            Some(Ok(_)) => return side.child(ui::loading_area("Reading…").text_size(theme::font_small())),
        };
        side.child(self.render_details(details, cx))
            .child(div().h(px(1.)).mx(px(16.)).flex_none().bg(theme::border()))
            .child(self.render_files(details, cx))
            .child(self.render_actions(commit, cx))
    }

    /// The changed files, coloured by change, each with the folder it is in.
    fn render_files(&self, details: &CommitDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let files = Rc::new(details.files.clone());
        let selected_file = self.selected_file.clone();
        let draw = move |ix: usize, file: CommitFile| {
            let (dir, name) = match file.path.rsplit_once('/') {
                Some((dir, name)) => (dir.to_string(), name.to_string()),
                None => (String::new(), file.path.clone()),
            };
            let selected = selected_file.as_deref() == Some(file.path.as_str());
            let colour = match file.kind.as_str() {
                "A" => theme::green_text(),
                "D" => theme::muted(),
                _ => theme::blue_text(),
            };
            let renamed = file.old_path.as_ref().map(|old| format!("← {}", old.rsplit('/').next().unwrap_or(old)));
            let (click_view, menu_view, click_file, menu_file) = (view.clone(), view.clone(), file.clone(), file.clone());
            let id = ui::eid("git-log-file", ix);
            let row = if selected { ui::fade(id, theme::selected(), theme::selected()) } else { ui::fade_row(id, theme::hover()) };
            row.list_row(Role::ListBoxOption, format!("{name}, {}", crate::shell::change_word(&file.kind).0), selected, false)
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .gap(px(7.))
                .h(theme::tree_row_height())
                .px(px(10.))
                .rounded(theme::radius())
                .cursor_pointer()
                .whitespace_nowrap()
                .child(ui::file_icon(file_icons::for_file(&name)))
                .child(div().flex_none().max_w(px(240.)).truncate().text_color(colour).when(file.kind == "D", |d| d.line_through()).child(name))
                .when_some(renamed, |r, renamed| r.child(div().flex_none().text_color(theme::muted()).child(renamed)))
                .child(div().flex_1().min_w_0().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir))
                .on_click(move |event: &ClickEvent, window, cx| {
                    click_view.update(cx, |this, cx| {
                        this.menu = None;
                        if event.click_count() == 2 {
                            if let Some(source) = this.diff_source(&click_file) {
                                cx.emit(GitLogEvent::OpenDiff(source));
                            }
                        } else {
                            this.focus.focus(window, cx);
                            this.show_preview(&click_file, cx);
                        }
                    })
                })
                .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                    let at = event.position;
                    menu_view.update(cx, |this, cx| {
                        this.selected_file = Some(menu_file.path.clone());
                        this.menu = Some(LogMenu::File { file: menu_file.clone(), at });
                        cx.notify();
                    })
                })
                .into_any_element()
        };
        div()
            .id("git-log-files")
            .relative()
            .flex_1()
            .min_h(px(60.))
            .px(px(6.))
            .py(px(8.))
            .child(
                uniform_list("git-log-file-rows", files.len(), move |range, _, _| range.map(|ix| draw(ix, files[ix].clone())).collect::<Vec<_>>())
                    .track_scroll(&self.files_scroll)
                    .size_full(),
            )
            .child(ui::scrollbar(&self.files_scroll, true))
    }

    /// The most used actions of the commit's right-click menu; one that can not run now is left
    /// out (the menu says why).
    fn render_actions(&self, commit: &LogCommit, cx: &mut Context<Self>) -> impl IntoElement {
        let in_head = self.data.in_head.contains(&commit.hash);
        let file = match &self.details {
            Some(Ok(details)) => details.files.iter().find(|file| Some(&file.path) == self.selected_file.as_ref()).or(details.files.first()).cloned(),
            _ => None,
        };
        let source = file.and_then(|file| self.diff_source(&file));
        let (pick, revert) = (commit.hash.clone(), commit.hash.clone());
        div()
            .flex()
            .flex_none()
            .gap(px(8.))
            .px(px(16.))
            .pb(px(14.))
            .pt(px(8.))
            .children(source.map(|source| {
                ui::button("git-log-show-diff", "Show diff", ui::ButtonKind::Secondary, false)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(GitLogEvent::OpenDiff(source.clone()))))
            }))
            .when(!in_head && !commit.is_merge(), |row| {
                row.child(
                    ui::ghost_button("git-log-cherry-pick", "Cherry-Pick")
                        .on_click(cx.listener(move |this, _, _, cx| this.act(LogAction::CherryPick { hash: pick.clone() }, cx))),
                )
            })
            .when(in_head && !commit.is_merge(), |row| {
                row.child(
                    ui::ghost_button("git-log-revert", "Revert Commit")
                        .on_click(cx.listener(move |this, _, _, cx| this.act(LogAction::Revert { hash: revert.clone() }, cx))),
                )
            })
    }

    /// The message and the facts of the commit.
    fn render_details(&self, details: &CommitDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let (subject, body) = match details.message.split_once('\n') {
            Some((subject, body)) => (subject.to_string(), body.trim().to_string()),
            None => (details.message.clone(), String::new()),
        };
        let hash = details.hash.clone();
        let date = |d: &str| pretty_date(d, self.data.days.as_ref());
        let mut branches = details.branches.join(", ");
        if details.more_branches {
            branches.push_str(", …");
        }
        let in_branches = match details.branches.len() {
            0 => None,
            1 => Some(format!("In {branches}")),
            n => Some(format!("In {n}{} branches: {branches}", if details.more_branches { "+" } else { "" })),
        };
        let committed = (details.committer != details.author || details.committer_date != details.author_date)
            .then(|| format!("Committed by {} on {}", details.committer, date(&details.committer_date)));
        let mono = cx.theme().mono_font_family.clone();
        div()
            .id("git-log-details")
            .flex_none()
            .max_h(relative(0.5))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(16.))
            .py(px(14.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .whitespace_normal()
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(access::text("git-log-subject", subject)))
                    .when(!body.is_empty(), |d| d.child(div().text_color(theme::text_soft()).child(access::text("git-log-body", body)))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(6.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child(
                        ui::clickable("git-log-copy-hash")
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .cursor_pointer()
                            .text_color(theme::text_soft())
                            .hover(|s| s.text_color(theme::text()))
                            .explain("Copy revision number")
                            .font_family(mono)
                            .child(gitlog::short(&hash).to_string())
                            .child(ui::glyph(assets::ICON_COPY, px(12.), theme::muted()))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
                                view.update(cx, |_, cx| cx.emit(GitLogEvent::Info("Copied the revision number.".into())));
                            }),
                    )
                    .child(
                        div()
                            .id("git-log-author")
                            .pl(px(4.))
                            .tooltip({
                                let email = SharedString::from(details.email.clone());
                                move |window, cx| Tooltip::new(email.clone()).build(window, cx)
                            })
                            .child(format!("{}, {}", details.author, date(&details.author_date))),
                    ),
            )
            .when_some(committed, |d, text| d.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(text)))
            .when_some(in_branches, |d, text| d.child(div().text_size(theme::font_small()).text_color(theme::muted()).whitespace_normal().child(text)))
    }

    fn render_menu(&self, menu: &LogMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        let at = match menu {
            LogMenu::Commit { ix, at } => {
                let Some(commit) = self.data.commits.get(*ix).cloned() else {
                    return div().into_any_element();
                };
                let in_head = self.data.in_head.contains(&commit.hash);
                let is_head = self.data.head.as_deref() == Some(commit.hash.as_str());
                let (hash, subject) = (commit.hash.clone(), commit.subject.clone());
                rows.push(ui::menu_title(format!("Commit {} · {}", commit.short(), short_text(&commit.subject, 34))).into_any_element());
                {
                    let hash = hash.clone();
                    rows.push(
                        ui::menu_item("log-copy", "Copy Revision Number", "", cx, Box::new(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
                            cx.emit(GitLogEvent::Info("Copied the revision number.".into()));
                        }))
                        .into_any_element(),
                    );
                }
                rows.push(ui::menu_separator().into_any_element());
                let h = hash.clone();
                rows.push(ui::menu_item("log-checkout", "Checkout Revision", "", cx, Box::new(move |this, _, cx| this.act(LogAction::Checkout { hash: h.clone() }, cx))).into_any_element());
                let h = hash.clone();
                rows.push(ui::menu_item("log-branch", "New Branch from Here…", "", cx, Box::new(move |this, _, cx| this.act(LogAction::NewBranch { hash: h.clone() }, cx))).into_any_element());
                match (&self.target.path, self.target.is_file) {
                    (Some(path), true) => {
                        let source = DiffSource {
                            repo: self.target.repo.clone(),
                            path: path.clone(),
                            left: tandom_core::api::Version::Rev(hash.clone()),
                            right: tandom_core::api::Version::WorkTree,
                            left_path: commit.path.clone().filter(|p| p != path),
                        };
                        rows.push(ui::menu_item("log-compare", "Compare with Local", "", cx, Box::new(move |_, _, cx| cx.emit(GitLogEvent::OpenDiff(source.clone())))).into_any_element());
                    }
                    _ => {
                        let h = hash.clone();
                        rows.push(
                            ui::menu_item("log-compare", "Compare with Local…", "", cx, Box::new(move |this, _, cx| this.act(LogAction::CompareWithLocal { hash: h.clone() }, cx)))
                                .into_any_element(),
                        );
                    }
                }
                rows.push(ui::menu_separator().into_any_element());
                if in_head {
                    rows.push(ui::menu_item_disabled("log-cherry-pick", "Cherry-Pick", "in current branch").into_any_element());
                } else if commit.is_merge() {
                    rows.push(ui::menu_item_disabled("log-cherry-pick", "Cherry-Pick", "merge commit").into_any_element());
                } else {
                    let h = hash.clone();
                    rows.push(ui::menu_item("log-cherry-pick", "Cherry-Pick", "", cx, Box::new(move |this, _, cx| this.act(LogAction::CherryPick { hash: h.clone() }, cx))).into_any_element());
                }
                if !in_head {
                    rows.push(ui::menu_item_disabled("log-revert", "Revert Commit", "not in current branch").into_any_element());
                } else if commit.is_merge() {
                    rows.push(ui::menu_item_disabled("log-revert", "Revert Commit", "merge commit").into_any_element());
                } else {
                    let h = hash.clone();
                    rows.push(ui::menu_item("log-revert", "Revert Commit", "", cx, Box::new(move |this, _, cx| this.act(LogAction::Revert { hash: h.clone() }, cx))).into_any_element());
                }
                let unpushed = self.data.unpushed.contains(&commit.hash);
                if !is_head {
                    rows.push(ui::menu_item_disabled("log-undo", "Undo Commit", "not the last commit").into_any_element());
                } else if commit.is_merge() || commit.parents.is_empty() {
                    rows.push(ui::menu_item_disabled("log-undo", "Undo Commit", if commit.is_merge() { "merge commit" } else { "first commit" }).into_any_element());
                } else if !unpushed {
                    rows.push(ui::menu_item_disabled("log-undo", "Undo Commit", "pushed").into_any_element());
                } else {
                    rows.push(ui::menu_item("log-undo", "Undo Commit", "", cx, Box::new(move |this, _, cx| this.act(LogAction::UndoCommit, cx))).into_any_element());
                }
                let drop_blocked = if !in_head {
                    Some("not in current branch")
                } else if !unpushed {
                    Some("pushed")
                } else if commit.is_merge() {
                    Some("merge commit")
                } else if commit.parents.is_empty() {
                    Some("first commit")
                } else {
                    None
                };
                match drop_blocked {
                    Some(why) => rows.push(ui::menu_item_disabled("log-drop", "Drop Commit", why).into_any_element()),
                    None => {
                        let (h, s) = (hash.clone(), subject.clone());
                        rows.push(ui::menu_item("log-drop", "Drop Commit…", "", cx, Box::new(move |this, _, cx| this.act(LogAction::Drop { hash: h.clone(), subject: s.clone() }, cx))).into_any_element());
                    }
                }
                if is_head {
                    rows.push(ui::menu_item_disabled("log-reset", "Reset Current Branch to Here…", "already here").into_any_element());
                } else {
                    let (h, s) = (hash.clone(), subject.clone());
                    rows.push(ui::menu_item("log-reset", "Reset Current Branch to Here…", "", cx, Box::new(move |this, _, cx| this.act(LogAction::Reset { hash: h.clone(), subject: s.clone() }, cx))).into_any_element());
                }
                if let (Some(target), true) = (self.target.path.clone(), self.target.is_file) {
                    rows.push(ui::menu_separator().into_any_element());
                    let rev_path = commit.path.clone().unwrap_or_else(|| target.clone());
                    let h = hash.clone();
                    rows.push(
                        ui::menu_item("log-get", "Get This Revision…", "", cx, Box::new(move |this, _, cx| {
                            this.act(LogAction::GetRevision { hash: h.clone(), rev_path: rev_path.clone(), target: target.clone() }, cx)
                        }))
                        .into_any_element(),
                    );
                }
                *at
            }
            LogMenu::File { file, at } => {
                let Some(commit) = self.selected_commit().cloned() else {
                    return div().into_any_element();
                };
                let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_string();
                rows.push(ui::menu_title(format!("{name} @ {}", commit.short())).into_any_element());
                if let Some(source) = self.diff_source(file) {
                    rows.push(ui::menu_item("log-file-diff", "Show Diff in Tab", "", cx, Box::new(move |_, _, cx| cx.emit(GitLogEvent::OpenDiff(source.clone())))).into_any_element());
                }
                let exists = self.target.repo.dir.join(&file.path).exists();
                if file.kind != "D" {
                    let source = DiffSource {
                        repo: self.target.repo.clone(),
                        path: file.path.clone(),
                        left: tandom_core::api::Version::Rev(commit.hash.clone()),
                        right: tandom_core::api::Version::WorkTree,
                        left_path: None,
                    };
                    rows.push(ui::menu_item("log-file-local", "Compare with Local", "", cx, Box::new(move |_, _, cx| cx.emit(GitLogEvent::OpenDiff(source.clone())))).into_any_element());
                }
                if exists {
                    let path = self.target.repo.dir.join(&file.path);
                    rows.push(ui::menu_item("log-file-open", "Open in Editor", "", cx, Box::new(move |_, _, cx| cx.emit(GitLogEvent::OpenFile(path.clone())))).into_any_element());
                }
                if file.kind != "D" {
                    rows.push(ui::menu_separator().into_any_element());
                    let (h, p) = (commit.hash.clone(), file.path.clone());
                    rows.push(
                        ui::menu_item("log-file-get", "Get This Revision…", "", cx, Box::new(move |this, _, cx| {
                            this.act(LogAction::GetRevision { hash: h.clone(), rev_path: p.clone(), target: p.clone() }, cx)
                        }))
                        .into_any_element(),
                    );
                }
                let path = file.path.clone();
                rows.push(ui::menu_separator().into_any_element());
                rows.push(ui::menu_item("log-file-copy", "Copy Relative Path", "", cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(path.clone())))).into_any_element());
                *at
            }
        };
        ui::context_menu(at, 2, ui::menu_popup(px(290.), cx).id("git-log-menu").children(rows)).into_any_element()
    }
}

/// The labels of a commit as PhpStorm shows them: a local branch and the remote branch of the
/// same name as one "origin & main", then the rest.
fn ref_labels(refs: &[gitlog::RefLabel]) -> Vec<(String, RefKind)> {
    let mut used = vec![false; refs.len()];
    let mut out = Vec::new();
    for (i, r) in refs.iter().enumerate() {
        if used[i] {
            continue;
        }
        if let RefKind::Local { .. } = r.kind {
            let remote = refs.iter().enumerate().find(|(j, other)| {
                !used[*j] && other.kind == RefKind::Remote && other.name.split_once('/').is_some_and(|(_, branch)| branch == r.name)
            });
            if let Some((j, other)) = remote {
                used[j] = true;
                let remote_name = other.name.split_once('/').map(|(remote, _)| remote).unwrap_or("");
                out.push((format!("{remote_name} & {}", r.name), r.kind));
                used[i] = true;
                continue;
            }
        }
        used[i] = true;
        out.push((r.name.clone(), r.kind));
    }
    out
}

/// A grey line in the middle of an empty area.
fn message(text: SharedString) -> Div {
    div().flex_1().flex().items_center().justify_center().p(px(24.)).text_color(theme::muted()).text_size(theme::font_small()).child(access::prose(text))
}

fn short_text(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    } else {
        text.to_string()
    }
}

/// `2026-12-17 14:02` as "Today 14:02", "Yesterday 14:02" or "17 Dec 2026, 14:02".
fn pretty_date(date: &str, days: Option<&(String, String)>) -> String {
    let Some((day, time)) = date.split_once(' ') else {
        return date.to_string();
    };
    if let Some((today, yesterday)) = days {
        if day == today {
            return format!("Today {time}");
        }
        if day == yesterday {
            return format!("Yesterday {time}");
        }
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = day.split('-');
    match (parts.next(), parts.next().and_then(|m| m.parse::<usize>().ok()), parts.next().and_then(|d| d.parse::<u32>().ok())) {
        (Some(year), Some(month @ 1..=12), Some(d)) => format!("{d} {} {year}, {time}", MONTHS[month - 1]),
        _ => date.to_string(),
    }
}

/// One commit of the list: graph, subject, labels, author, date.
#[allow(clippy::too_many_arguments)]
fn commit_row(
    row: usize,
    ix: usize,
    commit: &LogCommit,
    graph: Option<GraphRow>,
    lanes: usize,
    selected: bool,
    in_head: bool,
    is_head: bool,
    days: Option<&(String, String)>,
    mono: &SharedString,
    view: &Entity<GitLogView>,
) -> AnyElement {
    let text = if selected || in_head {
        theme::text()
    } else {
        theme::text_soft()
    };
    let graph_el = match graph {
        Some(graph) => {
            let width = px(GRAPH_PAD * 2. + LANE * graph.lanes.max(lanes) as f32);
            canvas(|_, _, _| {}, move |bounds, _, window, _| paint_graph(&graph, is_head, bounds, window)).w(width).h_full().flex_none().into_any_element()
        }
        None => div().w(px(6.)).flex_none().into_any_element(),
    };
    let shown = ref_labels(&commit.refs);
    let hidden = shown.len().saturating_sub(3);
    let labels = shown.into_iter().take(3).map(|(name, kind)| {
        let (fg, icon) = match kind {
            RefKind::Local { current: true } => (theme::text(), Some(assets::ICON_GIT_BRANCH)),
            RefKind::Local { .. } => (theme::text_soft(), Some(assets::ICON_GIT_BRANCH)),
            RefKind::Head => (theme::text(), None),
            RefKind::Tag => (theme::text_soft(), Some(assets::ICON_TAG)),
            RefKind::Remote => (theme::muted(), Some(assets::ICON_GIT_BRANCH)),
        };
        div()
            .flex()
            .flex_shrink(1.)
            .min_w(px(30.))
            .max_w(px(200.))
            .items_center()
            .gap(px(5.))
            .h(px(18.))
            .px(px(7.))
            .rounded(px(5.))
            .border_1()
            .border_color(theme::border_input())
            .font_family(mono.clone())
            .text_size(theme::font_tiny())
            .text_color(fg)
            .when(matches!(kind, RefKind::Local { current: true }), |d| d.font_weight(FontWeight::SEMIBOLD))
            .when_some(icon, |d, icon| d.child(ui::glyph(icon, px(10.), fg).flex_none()))
            .child(div().min_w_0().truncate().child(name))
    });
    let (click_view, menu_view, hash, menu_hash) = (view.clone(), view.clone(), commit.hash.clone(), commit.hash.clone());
    let line = if selected { ui::fade(ui::eid("git-log-row", row), theme::selected(), theme::selected()) } else { ui::fade_row(ui::eid("git-log-row", row), theme::hover()) };
    line.list_row(Role::ListBoxOption, format!("{}, {}, {}", commit.subject, commit.author, pretty_date(&commit.date, days)), selected, false)
        .flex()
        .items_center()
        .h(row_height())
        .w_full()
        .px(px(4.))
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(text)
        .child(graph_el)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().min_w(px(80.)).truncate().when(is_head, |d| d.font_weight(FontWeight::SEMIBOLD)).child(commit.subject.clone()))
                .child(
                    div()
                        .flex()
                        .flex_shrink(1.)
                        .items_center()
                        .gap(px(8.))
                        .max_w(px(420.))
                        .min_w_0()
                        .overflow_hidden()
                        .children(labels)
                        .when(hidden > 0, |d| d.child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(format!("+{hidden}")))),
                ),
        )
        .child(div().w(author_width()).flex_none().px(px(10.)).truncate().text_color(theme::text_soft()).child(commit.author.clone()))
        .child(
            div()
                .w(date_width())
                .flex_none()
                .truncate()
                .text_size(theme::font_small())
                .text_color(theme::muted())
                .child(pretty_date(&commit.date, days)),
        )
        .on_click(move |_, window, cx| {
            click_view.update(cx, |this, cx| {
                this.menu = None;
                this.focus.focus(window, cx);
                this.select_hash(hash.clone(), cx);
            })
        })
        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
            let at = event.position;
            menu_view.update(cx, |this, cx| {
                this.select_hash(menu_hash.clone(), cx);
                this.menu = Some(LogMenu::Commit { ix, at });
                cx.notify();
            })
        })
        .into_any_element()
}

/// Draws a row's part of the commit graph: the lanes as lines (curves where they bend) and the
/// commit as a dot, the current commit as a ring.
fn paint_graph(graph: &GraphRow, is_head: bool, bounds: Bounds<Pixels>, window: &mut Window) {
    let x = |lane: usize| bounds.origin.x + px(GRAPH_PAD + LANE * lane as f32 + LANE / 2.);
    let y = |third: u8| bounds.origin.y + bounds.size.height * (third as f32 / 2.);
    for line in &graph.lines {
        let (from, to) = (point(x(line.x1), y(line.y1)), point(x(line.x2), y(line.y2)));
        let mut path = PathBuilder::stroke(px(1.6));
        path.move_to(from);
        if line.x1 == line.x2 {
            path.line_to(to);
        } else {
            let mid = (from.y + to.y) / 2.;
            path.cubic_bezier_to(to, point(from.x, mid), point(to.x, mid));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, theme::graph_color(line.color));
        }
    }
    let center = point(x(graph.node), y(1));
    let color = theme::graph_color(graph.color);
    if is_head {
        window.paint_quad(fill(Bounds::centered_at(center, size(px(11.), px(11.))), color).corner_radii(px(5.5)));
        window.paint_quad(fill(Bounds::centered_at(center, size(px(5.), px(5.))), theme::panel()).corner_radii(px(2.5)));
    } else {
        window.paint_quad(fill(Bounds::centered_at(center, size(px(8.), px(8.))), color).corner_radii(px(4.)));
    }
}

impl Render for GitLogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("git-log")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .text_size(theme::font_size())
            .text_color(theme::text())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(self.render_toolbar(cx)).child(self.render_list(window, cx)))
                    .child(self.render_side(cx)),
            )
            .when_some(self.menu.as_ref(), |d, menu| d.child(self.render_menu(menu, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::pretty_date;

    #[test]
    fn local_and_remote_branch_share_a_label() {
        use super::ref_labels;
        use tandom_core::gitlog::{RefKind, RefLabel};
        let refs = vec![
            RefLabel { name: "main".into(), kind: RefKind::Local { current: true } },
            RefLabel { name: "v1".into(), kind: RefKind::Tag },
            RefLabel { name: "origin/main".into(), kind: RefKind::Remote },
            RefLabel { name: "origin/dev".into(), kind: RefKind::Remote },
        ];
        let names: Vec<String> = ref_labels(&refs).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["origin & main", "v1", "origin/dev"]);
    }

    #[test]
    fn dates_read_like_phpstorm() {
        let days = ("2026-12-17".to_string(), "2026-12-16".to_string());
        assert_eq!(pretty_date("2026-12-17 14:02", Some(&days)), "Today 14:02");
        assert_eq!(pretty_date("2026-12-16 09:30", Some(&days)), "Yesterday 09:30");
        assert_eq!(pretty_date("2026-03-05 09:30", Some(&days)), "5 Mar 2026, 09:30");
        assert_eq!(pretty_date("odd", None), "odd");
    }
}
