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

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::WindowExt as _;
use tandom_core::gitlog::{self, CommitDetails, CommitFile, GraphRow, LogCommit, LogQuery, RefKind, ResetMode};

use crate::theme::px;
use crate::diff_view::DiffSource;
use crate::file_tree::RepoRoot;
use crate::{assets, file_icons, theme, ui};

/// Commits read at first; "Load more" adds as many again.
const PAGE: usize = 1000;
/// Width of one lane of the graph.
const LANE: f32 = 12.;
/// Room left of the first lane.
const GRAPH_PAD: f32 = 6.;
fn row_height() -> Pixels { px(24.) }
fn author_width() -> Pixels { px(150.) }
fn date_width() -> Pixels { px(130.) }
fn side_width() -> Pixels { px(440.) }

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
    details: Option<Result<CommitDetails, SharedString>>,
    details_generation: usize,
    /// The file of the selected commit whose diff the preview tab shows.
    selected_file: Option<String>,
    /// Folders of the changed-files tree that are folded ("" is the root).
    folded: HashSet<String>,
    menu: Option<LogMenu>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GitLogEvent> for GitLogView {}

/// What a row of the commit menu does.
type MenuAction = Box<dyn Fn(&mut GitLogView, &mut Context<GitLogView>)>;

impl GitLogView {
    pub fn new(target: LogTarget, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by message, author or hash"));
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
            details: None,
            details_generation: 0,
            selected_file: None,
            folded: HashSet::new(),
            menu: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    /// The tab's name in the Git panel (which says "Git" already): "Log: backend",
    /// "History: notes.md".
    pub fn tab_title(&self) -> SharedString {
        match &self.target.path {
            None => format!("Log: {}", self.target.repo.name).into(),
            Some(path) => format!("History: {}", path.rsplit('/').next().unwrap_or(path)).into(),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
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
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { gitlog::commit_details(&dir, &hash) }).await;
            this.update(cx, |this, cx| {
                if this.details_generation != generation {
                    return;
                }
                let files = read.as_ref().map(|d| d.files.clone()).unwrap_or_default();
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
            })
            .ok();
        })
        .detach();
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
        let place = match &self.target.path {
            None => self.target.repo.name.clone(),
            Some(path) => format!("{} · {path}", self.target.repo.name),
        };
        let count = if self.loading && self.data.commits.is_empty() {
            "Reading…".to_string()
        } else if self.filter.is_empty() {
            let n = self.data.commits.len();
            format!("{n}{} commit{}", if self.data.more { "+" } else { "" }, if n == 1 { "" } else { "s" })
        } else {
            format!("{} of {}", self.visible.len(), self.data.commits.len())
        };
        let segment = |id: &'static str, label: &'static str, on: bool| {
            ui::clickable(id)
                .flex()
                .items_center()
                .h(px(22.))
                .px(px(8.))
                .rounded(theme::radius_row())
                .text_size(theme::font_small())
                .cursor_pointer()
                .when(on, |s| s.bg(theme::raised()).text_color(theme::text()))
                .when(!on, |s| s.text_color(theme::muted()).hover(|s| s.text_color(theme::text())))
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(36.))
            .px(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .w(px(300.))
                    .flex_shrink(1.)
                    .min_w(px(140.))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(theme::radius())
                    .bg(theme::input_bg())
                    .border_1()
                    .border_color(theme::border_input())
                    .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.filter_input).id("git-log-filter").appearance(false).bordered(false).focus_bordered(false))),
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
            .child(
                ui::clickable("git-log-refresh")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::raised()))
                    .tooltip(|window, cx| Tooltip::new("Refresh").build(window, cx))
                    .child(self.spin.icon("git-log-refresh-spin", ui::glyph(assets::ICON_RELOAD, px(14.), theme::text_soft()), cx))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.))
            .px(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::font_tiny())
            .text_color(theme::muted())
            .child(div().flex_1().pl(px(4.)).child("Commit"))
            .child(div().w(author_width()).flex_none().child("Author"))
            .child(div().w(date_width()).flex_none().child("Date"));
        if let Some(error) = &self.error {
            return div().flex_1().flex().flex_col().child(header).child(message(error.clone())).into_any_element();
        }
        if !self.loading && self.data.commits.is_empty() {
            let text = if self.target.path.is_some() { "No commits touch this path yet." } else { "No commits yet." };
            return div().flex_1().flex().flex_col().child(header).child(message(text.into())).into_any_element();
        }
        let data = self.data.clone();
        let visible = self.visible.clone();
        let show_graph = self.filter.is_empty() && !data.graph.is_empty();
        let selected = self.selected.clone();
        let view = cx.entity();
        let more_row = data.more && self.filter.is_empty();
        let count = visible.len() + usize::from(more_row);
        div()
            .id("git-log-list")
            .track_focus(&self.focus)
            .key_context("GitLog")
            .relative()
            .flex_1()
            .min_w_0()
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
            .child(header)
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
                                    commit_row(row, ix, commit, graph, is_selected, in_head, is_head, data.days.as_ref(), &view)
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
        let Some(commit) = self.selected_commit().cloned() else {
            return side.child(message("Select a commit to see its changes.".into()));
        };
        let details = match &self.details {
            None => return side.child(message("Reading…".into())),
            Some(Err(error)) => return side.child(message(error.clone())),
            Some(Ok(details)) if details.hash == commit.hash => details.clone(),
            Some(Ok(_)) => return side.child(message("Reading…".into())),
        };
        side.child(self.render_files(&details.files, cx)).child(self.render_details(&details, cx))
    }

    /// The changed files as PhpStorm shows them: "N files", then folders (chains of single
    /// folders joined, "crates/app") with their file count, then the files, coloured by change.
    fn render_files(&self, files: &[CommitFile], cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let rows = file_tree(files, &self.folded);
        let selected_file = self.selected_file.clone();
        let rendered = rows.into_iter().enumerate().map(|(ix, row)| {
            let indent = px(4.) + theme::tree_indent() * row.depth as f32;
            let base = |selected: bool| {
                if selected { ui::fade(ui::eid("git-log-file", ix), theme::selected(), theme::selected()) } else { ui::fade_row(ui::eid("git-log-file", ix), theme::hover()) }
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(theme::tree_row_height())
                    .pl(indent)
                    .pr(px(8.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .whitespace_nowrap()
            };
            match row.kind {
                FileRowKind::Folder { key, label, count, open } => {
                    let toggle_view = view.clone();
                    base(false)
                        .child(ui::glyph(if open { assets::ICON_CHEVRON_DOWN } else { assets::ICON_CHEVRON_RIGHT }, theme::chevron_size(), theme::muted()))
                        .child(ui::glyph(file_icons::for_folder(open), theme::icon_size(), theme::muted()))
                        .when(!label.is_empty(), |r| r.child(div().min_w_0().truncate().child(label)))
                        .child(div().flex_none().text_color(theme::muted()).child(if count == 1 { "1 file".to_string() } else { format!("{count} files") }))
                        .on_click(move |_, _, cx| {
                            toggle_view.update(cx, |this, cx| {
                                if !this.folded.remove(&key) {
                                    this.folded.insert(key.clone());
                                }
                                cx.notify();
                            })
                        })
                        .into_any_element()
                }
                FileRowKind::File(file) => {
                    let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_string();
                    let selected = selected_file.as_deref() == Some(file.path.as_str());
                    let colour = match file.kind.as_str() {
                        "A" => theme::green_text(),
                        "D" => theme::muted(),
                        _ => theme::blue_text(),
                    };
                    let renamed = file.old_path.as_ref().map(|old| format!("← {}", old.rsplit('/').next().unwrap_or(old)));
                    let (click_view, menu_view, click_file, menu_file) = (view.clone(), view.clone(), file.clone(), file.clone());
                    base(selected)
                        .child(div().w(theme::chevron_size()).flex_none())
                        .child(ui::file_icon(file_icons::for_file(&name)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(if selected { theme::white() } else { colour })
                                .when(file.kind == "D", |d| d.line_through())
                                .child(name),
                        )
                        .when_some(renamed, |r, renamed| r.child(div().flex_none().text_color(theme::muted()).child(renamed)))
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
                }
            }
        });
        div()
            .id("git-log-files")
            .flex_1()
            .min_h(px(60.))
            .overflow_y_scroll()
            .p(px(4.))
            .flex()
            .flex_col()
            .children(rendered)
    }

    /// The message and the facts of the commit, under the files.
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
            1 => Some(format!("In 1 branch: {branches}")),
            n => Some(format!("In {n}{} branches: {branches}", if details.more_branches { "+" } else { "" })),
        };
        let committed = (details.committer != details.author || details.committer_date != details.author_date)
            .then(|| format!("Committed by {} on {}", details.committer, date(&details.committer_date)));
        let mono = cx.theme().mono_font_family.clone();
        div()
            .id("git-log-details")
            .flex_1()
            .min_h(px(60.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(12.))
            .py(px(10.))
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .font_family(mono)
                    .whitespace_normal()
                    .child(div().font_weight(FontWeight::BOLD).text_color(theme::text()).child(subject))
                    .when(!body.is_empty(), |d| d.child(div().text_color(theme::text_soft()).child(body))),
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
                            .tooltip(|window, cx| Tooltip::new("Copy revision number").build(window, cx))
                            .child(gitlog::short(&hash).to_string())
                            .child(ui::glyph(assets::ICON_COPY, px(12.), theme::muted()))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
                                view.update(cx, |_, cx| cx.emit(GitLogEvent::Info("Copied the revision number.".into())));
                            }),
                    )
                    .child(div().text_color(theme::text_soft()).child(details.author.clone()))
                    .child(format!("<{}>", details.email))
                    .child(format!("on {}", date(&details.author_date))),
            )
            .when_some(committed, |d, text| d.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(text)))
            .when_some(in_branches, |d, text| d.child(div().text_size(theme::font_small()).text_color(theme::muted()).whitespace_normal().child(text)))
    }

    fn render_menu(&self, menu: &LogMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |id: &'static str, label: String, cx: &mut Context<Self>, action: MenuAction| {
            ui::menu_row(id, false).child(div().flex_1().child(label)).on_click(cx.listener(move |this, _, _, cx| {
                this.menu = None;
                action(this, cx);
                cx.notify();
            }))
        };
        let disabled = |id: &'static str, label: &str, why: &str| {
            ui::menu_row_disabled(id).child(div().flex_1().child(label.to_string())).child(ui::menu_hint(why.to_string()))
        };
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
                        item("log-copy", "Copy Revision Number".into(), cx, Box::new(move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
                            cx.emit(GitLogEvent::Info("Copied the revision number.".into()));
                        }))
                        .into_any_element(),
                    );
                }
                rows.push(ui::menu_separator().into_any_element());
                let h = hash.clone();
                rows.push(item("log-checkout", "Checkout Revision".into(), cx, Box::new(move |this, cx| this.act(LogAction::Checkout { hash: h.clone() }, cx))).into_any_element());
                let h = hash.clone();
                rows.push(item("log-branch", "New Branch from Here…".into(), cx, Box::new(move |this, cx| this.act(LogAction::NewBranch { hash: h.clone() }, cx))).into_any_element());
                match (&self.target.path, self.target.is_file) {
                    (Some(path), true) => {
                        let source = DiffSource {
                            repo: self.target.repo.clone(),
                            path: path.clone(),
                            left: tandom_core::api::Version::Rev(hash.clone()),
                            right: tandom_core::api::Version::WorkTree,
                            left_path: commit.path.clone().filter(|p| p != path),
                        };
                        rows.push(item("log-compare", "Compare with Local".into(), cx, Box::new(move |_, cx| cx.emit(GitLogEvent::OpenDiff(source.clone())))).into_any_element());
                    }
                    _ => {
                        let h = hash.clone();
                        rows.push(
                            item("log-compare", "Compare with Local…".into(), cx, Box::new(move |this, cx| this.act(LogAction::CompareWithLocal { hash: h.clone() }, cx)))
                                .into_any_element(),
                        );
                    }
                }
                rows.push(ui::menu_separator().into_any_element());
                if in_head {
                    rows.push(disabled("log-cherry-pick", "Cherry-Pick", "in current branch").into_any_element());
                } else if commit.is_merge() {
                    rows.push(disabled("log-cherry-pick", "Cherry-Pick", "merge commit").into_any_element());
                } else {
                    let h = hash.clone();
                    rows.push(item("log-cherry-pick", "Cherry-Pick".into(), cx, Box::new(move |this, cx| this.act(LogAction::CherryPick { hash: h.clone() }, cx))).into_any_element());
                }
                if !in_head {
                    rows.push(disabled("log-revert", "Revert Commit", "not in current branch").into_any_element());
                } else if commit.is_merge() {
                    rows.push(disabled("log-revert", "Revert Commit", "merge commit").into_any_element());
                } else {
                    let h = hash.clone();
                    rows.push(item("log-revert", "Revert Commit".into(), cx, Box::new(move |this, cx| this.act(LogAction::Revert { hash: h.clone() }, cx))).into_any_element());
                }
                let unpushed = self.data.unpushed.contains(&commit.hash);
                if !is_head {
                    rows.push(disabled("log-undo", "Undo Commit", "not the last commit").into_any_element());
                } else if commit.is_merge() || commit.parents.is_empty() {
                    rows.push(disabled("log-undo", "Undo Commit", if commit.is_merge() { "merge commit" } else { "first commit" }).into_any_element());
                } else if !unpushed {
                    rows.push(disabled("log-undo", "Undo Commit", "pushed").into_any_element());
                } else {
                    rows.push(item("log-undo", "Undo Commit".into(), cx, Box::new(move |this, cx| this.act(LogAction::UndoCommit, cx))).into_any_element());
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
                    Some(why) => rows.push(disabled("log-drop", "Drop Commit", why).into_any_element()),
                    None => {
                        let (h, s) = (hash.clone(), subject.clone());
                        rows.push(item("log-drop", "Drop Commit…".into(), cx, Box::new(move |this, cx| this.act(LogAction::Drop { hash: h.clone(), subject: s.clone() }, cx))).into_any_element());
                    }
                }
                if is_head {
                    rows.push(disabled("log-reset", "Reset Current Branch to Here…", "already here").into_any_element());
                } else {
                    let (h, s) = (hash.clone(), subject.clone());
                    rows.push(item("log-reset", "Reset Current Branch to Here…".into(), cx, Box::new(move |this, cx| this.act(LogAction::Reset { hash: h.clone(), subject: s.clone() }, cx))).into_any_element());
                }
                if let (Some(target), true) = (self.target.path.clone(), self.target.is_file) {
                    rows.push(ui::menu_separator().into_any_element());
                    let rev_path = commit.path.clone().unwrap_or_else(|| target.clone());
                    let h = hash.clone();
                    rows.push(
                        item("log-get", "Get This Revision…".into(), cx, Box::new(move |this, cx| {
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
                    rows.push(item("log-file-diff", "Show Diff in Tab".into(), cx, Box::new(move |_, cx| cx.emit(GitLogEvent::OpenDiff(source.clone())))).into_any_element());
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
                    rows.push(item("log-file-local", "Compare with Local".into(), cx, Box::new(move |_, cx| cx.emit(GitLogEvent::OpenDiff(source.clone())))).into_any_element());
                }
                if exists {
                    let path = self.target.repo.dir.join(&file.path);
                    rows.push(item("log-file-open", "Open in Editor".into(), cx, Box::new(move |_, cx| cx.emit(GitLogEvent::OpenFile(path.clone())))).into_any_element());
                }
                if file.kind != "D" {
                    rows.push(ui::menu_separator().into_any_element());
                    let (h, p) = (commit.hash.clone(), file.path.clone());
                    rows.push(
                        item("log-file-get", "Get This Revision…".into(), cx, Box::new(move |this, cx| {
                            this.act(LogAction::GetRevision { hash: h.clone(), rev_path: p.clone(), target: p.clone() }, cx)
                        }))
                        .into_any_element(),
                    );
                }
                let path = file.path.clone();
                rows.push(ui::menu_separator().into_any_element());
                rows.push(item("log-file-copy", "Copy Relative Path".into(), cx, Box::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path.clone())))).into_any_element());
                *at
            }
        };
        deferred(
            anchored().position(at).snap_to_window_with_margin(px(8.)).child(
                ui::popup()
                    .id("git-log-menu")
                    .w(px(290.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .children(rows),
            ),
        )
        .with_priority(2)
        .into_any_element()
    }
}

/// A row of the changed-files tree.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileRow {
    depth: usize,
    kind: FileRowKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FileRowKind {
    /// `key` is the folder's path ("" for the root, whose `label` is empty).
    Folder { key: String, label: String, count: usize, open: bool },
    File(CommitFile),
}

#[derive(Default)]
struct Folder {
    folders: BTreeMap<String, Folder>,
    files: Vec<CommitFile>,
    count: usize,
}

/// The rows of the changed-files tree: the root ("N files"), then per folder its subfolders
/// (folders first, by name) and files. A folder with only one subfolder and no files of its own
/// is joined with it ("crates/app"). Folded folders hide what is in them.
fn file_tree(files: &[CommitFile], folded: &HashSet<String>) -> Vec<FileRow> {
    let mut root = Folder::default();
    for file in files {
        let mut node = &mut root;
        node.count += 1;
        let mut parts: Vec<&str> = file.path.split('/').collect();
        parts.pop();
        for part in parts {
            node = node.folders.entry(part.to_string()).or_default();
            node.count += 1;
        }
        node.files.push(file.clone());
    }
    let mut rows = Vec::new();
    let open = !folded.contains("");
    rows.push(FileRow { depth: 0, kind: FileRowKind::Folder { key: String::new(), label: String::new(), count: root.count, open } });
    if open {
        push_folder(&root, "", 1, folded, &mut rows);
    }
    rows
}

fn push_folder(folder: &Folder, prefix: &str, depth: usize, folded: &HashSet<String>, rows: &mut Vec<FileRow>) {
    for (name, mut child) in folder.folders.iter().map(|(n, c)| (n.clone(), c)) {
        let mut label = name.clone();
        let mut key = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        while child.files.is_empty() && child.folders.len() == 1 {
            let (next_name, next) = child.folders.iter().next().unwrap();
            label = format!("{label}/{next_name}");
            key = format!("{key}/{next_name}");
            child = next;
        }
        let open = !folded.contains(&key);
        rows.push(FileRow { depth, kind: FileRowKind::Folder { key: key.clone(), label, count: child.count, open } });
        if open {
            push_folder(child, &key, depth + 1, folded, rows);
        }
    }
    let mut files = folder.files.clone();
    files.sort_by_key(|a| a.path.to_lowercase());
    rows.extend(files.into_iter().map(|file| FileRow { depth, kind: FileRowKind::File(file) }));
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
    div().flex_1().flex().items_center().justify_center().p(px(24.)).text_color(theme::muted()).text_size(theme::font_small()).child(text)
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
    selected: bool,
    in_head: bool,
    is_head: bool,
    days: Option<&(String, String)>,
    view: &Entity<GitLogView>,
) -> AnyElement {
    let text = if selected {
        theme::white()
    } else if in_head {
        theme::text()
    } else {
        theme::text_soft()
    };
    let graph_el = match graph {
        Some(graph) => {
            let width = px(GRAPH_PAD * 2. + LANE * graph.lanes.max(1) as f32);
            canvas(|_, _, _| {}, move |bounds, _, window, _| paint_graph(&graph, is_head, bounds, window)).w(width).h_full().flex_none().into_any_element()
        }
        None => div().w(px(6.)).flex_none().into_any_element(),
    };
    let shown = ref_labels(&commit.refs);
    let hidden = shown.len().saturating_sub(3);
    let labels = shown.into_iter().take(3).map(|(name, kind)| {
        let (fg, icon) = match kind {
            RefKind::Local { current: true } => (theme::accent(), Some(assets::ICON_GIT_BRANCH)),
            RefKind::Local { .. } => (theme::amber_text(), Some(assets::ICON_GIT_BRANCH)),
            RefKind::Head => (theme::text(), None),
            RefKind::Tag => (theme::green_text(), Some(assets::ICON_TAG)),
            RefKind::Remote => (theme::violet_text(), Some(assets::ICON_GIT_BRANCH)),
        };
        div()
            .flex()
            .flex_shrink(1.)
            .min_w(px(30.))
            .max_w(px(200.))
            .items_center()
            .gap(px(4.))
            .text_size(theme::font_small())
            .text_color(if selected { theme::white() } else { fg })
            .when(matches!(kind, RefKind::Local { current: true }), |d| d.font_weight(FontWeight::SEMIBOLD))
            .when_some(icon, |d, icon| d.child(ui::glyph(icon, px(12.), if selected { theme::white() } else { fg }).flex_none()))
            .child(div().min_w_0().truncate().child(name))
    });
    let (click_view, menu_view, hash, menu_hash) = (view.clone(), view.clone(), commit.hash.clone(), commit.hash.clone());
    if selected { ui::fade(ui::eid("git-log-row", row), theme::selected(), theme::selected()) } else { ui::fade_row(ui::eid("git-log-row", row), theme::hover()) }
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
                .gap(px(6.))
                .child(div().flex_1().min_w(px(80.)).truncate().when(is_head, |d| d.font_weight(FontWeight::SEMIBOLD)).child(commit.subject.clone()))
                .child(
                    div()
                        .flex()
                        .flex_shrink(1.)
                        .justify_end()
                        .items_center()
                        .gap(px(10.))
                        .max_w(px(420.))
                        .min_w_0()
                        .overflow_hidden()
                        .children(labels)
                        .when(hidden > 0, |d| d.child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(format!("+{hidden}")))),
                ),
        )
        .child(div().w(author_width()).flex_none().pl(px(10.)).truncate().text_color(if selected { text } else { theme::muted() }).child(commit.author.clone()))
        .child(
            div()
                .w(date_width())
                .flex_none()
                .truncate()
                .text_size(theme::font_small())
                .text_color(if selected { text } else { theme::muted() })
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("git-log")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .text_size(theme::font_size())
            .text_color(theme::text())
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().flex().child(self.render_list(cx)).child(self.render_side(cx)))
            .when_some(self.menu.as_ref(), |d, menu| d.child(self.render_menu(menu, cx)))
    }
}

// ----- Reset Current Branch to Here -------------------------------------------------------------

pub enum ResetEvent {
    Confirm(ResetMode),
}

/// The body of the "Reset Current Branch to Here" dialog: the four modes, Mixed chosen, Hard
/// in red with what it destroys.
pub struct ResetDialog {
    branch: String,
    commit: String,
    mode: ResetMode,
}

impl EventEmitter<ResetEvent> for ResetDialog {}

impl ResetDialog {
    pub fn new(branch: String, commit: String) -> Self {
        ResetDialog { branch, commit, mode: ResetMode::Mixed }
    }
}

impl Render for ResetDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let options = [
            (ResetMode::Soft, "Soft", "The changes of the later commits become staged changes. Your local changes stay."),
            (ResetMode::Mixed, "Mixed", "The changes of the later commits become unstaged local changes. Your local changes stay."),
            (ResetMode::Keep, "Keep", "The later commits are dropped. Your local changes stay; git refuses when they are in the way."),
            (ResetMode::Hard, "Hard", "The later commits and ALL your local changes to tracked files are thrown away. This can not be undone."),
        ];
        let rows = options.into_iter().map(|(mode, name, text)| {
            let on = self.mode == mode;
            let danger = mode == ResetMode::Hard;
            ui::clickable(SharedString::from(format!("reset-mode-{name}")))
                .flex()
                .gap(px(10.))
                .p(px(8.))
                .rounded(theme::radius())
                .cursor_pointer()
                .border_1()
                .border_color(if on { accent } else { theme::border_input() })
                .when(on, |r| r.bg(theme::raised()))
                .hover(|r| r.bg(theme::raised()))
                .child(
                    div()
                        .mt(px(2.))
                        .size(px(14.))
                        .flex_none()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(if on { accent } else { theme::border_popover() })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |d| d.child(div().size(px(6.)).rounded(px(3.)).bg(accent))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .whitespace_normal()
                        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(if danger { theme::red_text() } else { theme::text() }).child(name))
                        .child(div().text_size(theme::font_small()).text_color(theme::text_soft()).child(text)),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mode = mode;
                    cx.notify();
                }))
        });
        let hard = self.mode == ResetMode::Hard;
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .text_color(theme::text_soft())
                    .child(format!("Move {} back to {}. Commits after it are no longer on the branch.", self.branch, self.commit)),
            )
            .child(div().flex().flex_col().gap(px(6.)).children(rows))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(ui::button("reset-cancel", "Cancel", ui::ButtonKind::Secondary, false).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(
                        ui::button("reset-confirm", if hard { "Reset and Discard" } else { "Reset" }, if hard { ui::ButtonKind::Danger } else { ui::ButtonKind::Primary(accent) }, false)
                            .on_click(cx.listener(|this, _, _, cx| cx.emit(ResetEvent::Confirm(this.mode)))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::pretty_date;

    #[test]
    fn changed_files_form_a_compact_tree() {
        use super::{file_tree, FileRowKind};
        use std::collections::HashSet;
        use tandom_core::gitlog::CommitFile;
        let f = |p: &str| CommitFile { path: p.into(), old_path: None, kind: "M".into() };
        let files = vec![f("crates/app/src/shell/rail.rs"), f("crates/app/src/main.rs"), f("crates/app/assets/icons/git.svg"), f("README.md")];
        let rows = file_tree(&files, &HashSet::new());
        let text: Vec<String> = rows
            .iter()
            .map(|r| match &r.kind {
                FileRowKind::Folder { label, count, .. } => format!("{}{label} ({count})", "  ".repeat(r.depth)),
                FileRowKind::File(file) => format!("{}{}", "  ".repeat(r.depth), file.path.rsplit('/').next().unwrap()),
            })
            .collect();
        assert_eq!(
            text,
            vec![" (4)", "  crates/app (3)", "    assets/icons (1)", "      git.svg", "    src (2)", "      shell (1)", "        rail.rs", "      main.rs", "  README.md"]
        );
        let folded: HashSet<String> = ["crates/app/src".to_string()].into();
        assert_eq!(file_tree(&files, &folded).len(), 6);
    }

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
