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
use ws_core::api::{self, ExternalApp, FileChange, RepoStatus};
use ws_core::search;

use crate::commit_panel::{CommitPanel, CommitPanelEvent, CommitRequest};
use crate::file_tree::{self, Change, Changes, RepoRoot, Row, RowKind, TreeModel};
use crate::search_view::{self, SearchResults, SearchRow, FILE_LIMIT, TEXT_LIMIT};
use crate::collapse::{self, Disclosure};
use crate::{assets, file_icons, theme, ui};

/// Row numbers given to the rows of a closing folder while they fade, so their ids do not
/// clash with the rows of the list.
const GHOST_ROWS: usize = 1 << 20;

/// How long typing must pause before a search starts.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(140);

pub enum FilesEvent {
    /// Open this file in the editor; with a 1-based line and column to jump to.
    Open { path: PathBuf, at: Option<(usize, usize)> },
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
    /// The collapse button right of the switch: hide the panel.
    Hide,
}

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
    tree_scroll: UniformListScrollHandle,
    /// A folder opening or closing, played over the rows.
    disclosure: Disclosure<Row>,
    /// A folder that was opened before its contents were read: it slides open once they are.
    opening: Option<PathBuf>,
    search_input: Entity<InputState>,
    /// `Some` while the search box holds a query.
    results: Option<Rc<SearchResults>>,
    results_scroll: UniformListScrollHandle,
    search_generation: usize,
    search_cancel: Arc<AtomicBool>,
    /// The repo whose "Open in" menu is open, and where.
    repo_menu: Option<(usize, Point<Pixels>)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FilesEvent> for FilesPanel {}

impl FilesPanel {
    pub fn new(repos: Vec<RepoRoot>, expanded: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search files and text"));
        let commit = cx.new(|cx| CommitPanel::new(repos.clone(), window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&search_input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.query_changed(cx),
                InputEvent::PressEnter { .. } => this.open_selected(window, cx),
                _ => {}
            }),
            cx.subscribe(&commit, |_, _, event: &CommitPanelEvent, cx| {
                cx.emit(match event {
                    CommitPanelEvent::OpenDiff { repo, file } => FilesEvent::OpenDiff { repo: repo.clone(), file: file.clone() },
                    CommitPanelEvent::Commit(request) => FilesEvent::Commit(request.clone()),
                    CommitPanelEvent::Rollback(files) => FilesEvent::Rollback(files.clone()),
                    CommitPanelEvent::Refresh => FilesEvent::RefreshGit,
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
            tree_scroll: UniformListScrollHandle::new(),
            disclosure: Disclosure::default(),
            opening: None,
            search_input,
            results: None,
            results_scroll: UniformListScrollHandle::new(),
            search_generation: 0,
            search_cancel: Arc::new(AtomicBool::new(false)),
            repo_menu: None,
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
        if statuses == self.statuses {
            return;
        }
        self.commit.update(cx, |commit, cx| commit.set_statuses(statuses.clone(), cx));
        self.changes = Rc::new(Changes::from_statuses(
            self.tree.roots().iter().zip(&statuses).filter_map(|(root, status)| Some((root.dir.as_path(), status.as_ref()?))),
        ));
        self.statuses = statuses;
        cx.notify();
    }

    /// Marks the file shown in the editor and makes sure its row can be seen.
    pub fn set_active_file(&mut self, file: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.active_file == file {
            return;
        }
        self.active_file = file;
        if let Some(file) = self.active_file.clone() {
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

    fn open_in(&mut self, app: ExternalApp, repo: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.repo_menu = None;
        cx.notify();
        let Some(dir) = self.tree.roots().get(repo).map(|r| r.dir.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |_, cx| {
            let result = cx.background_spawn(async move { api::open_in(app, &dir) }).await;
            if let Err(message) = result {
                cx.update(|window, cx| window.push_notification(Notification::error(message), cx)).ok();
            }
        })
        .detach();
    }

    // ----- Project | Commit ----------------------------------------------------------------

    /// Shows the Commit view and puts the cursor in its message (Cmd+K).
    pub fn show_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = LeftView::Commit;
        self.commit.update(cx, |commit, cx| commit.focus_message(window, cx));
        cx.notify();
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

    /// "Project | Commit (n)" at the top of the panel, with the collapse button on the right.
    fn render_switch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.commit.read(cx).changed_count();
        let tab = |id: &'static str, label: &'static str, view: LeftView, cx: &mut Context<Self>| {
            let active = self.view == view;
            ui::clickable(id)
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(24.))
                .px(px(10.))
                .rounded(theme::RADIUS)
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
            .text_size(theme::FONT_SMALL)
            .child(tab("left-view-project", "Project", LeftView::Project, cx))
            .child(tab("left-view-commit", "Commit", LeftView::Commit, cx).when(count > 0, |t| {
                t.child(
                    div()
                        .px(px(5.))
                        .rounded(px(7.))
                        .bg(theme::border_input())
                        .text_size(theme::FONT_TINY)
                        .text_color(theme::text_soft())
                        .child(count.to_string()),
                )
            }))
            .child(div().flex_1())
            .child(
                ui::clickable("files-hide")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::RADIUS)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::hover()))
                    .child(ui::glyph(assets::ICON_PANEL_LEFT_CLOSE, theme::ICON_SIZE, theme::muted()))
                    .tooltip(|window, cx| Tooltip::new("Hide").build(window, cx))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FilesEvent::Hide))),
            )
    }

    // ----- search --------------------------------------------------------------------------

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = LeftView::Project;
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
        cx.emit(FilesEvent::Open { path, at });
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| input.set_value("", window, cx));
        // set_value does not emit Change.
        self.query_changed(cx);
    }

    // ----- rendering -----------------------------------------------------------------------

    fn render_search_box(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div().px(px(8.)).pt(px(8.)).pb(px(6.)).flex_none().child(
            div()
                .id("search-box")
                .flex()
                .items_center()
                .gap(px(2.))
                .h(px(28.))
                .pl(px(8.))
                .pr(px(8.))
                .rounded(theme::RADIUS)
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
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    if this.results.is_some() {
                        this.clear_search(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted()))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.search_input).id("search").appearance(false).bordered(false).focus_bordered(false),
                    ),
                )
                .child(div().flex_none().text_size(theme::FONT_TINY).text_color(theme::muted()).child(ui::search_shortcut())),
        )
    }

    fn render_tree(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let changes = self.changes.clone();
        let active = self.active_file.clone();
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
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                uniform_list("file-tree", rows.len(), move |range, _window, _cx| {
                    // Draws a row; `ix` is its number, which ids and clicks use.
                    let draw = |ix: usize, row: &Row| -> AnyElement {
                            let is_active = active.as_deref() == Some(row.path.as_path());
                            let name_colour = match row.kind {
                                RowKind::File => match changes.of(&row.path) {
                                    Some(Change::Modified) => Some(theme::amber_text()),
                                    Some(Change::Added) => Some(theme::green_text()),
                                    None => None,
                                },
                                _ => None,
                            };
                            let chevron = match row.kind {
                                RowKind::File => div().w(theme::CHEVRON_SIZE).flex_none().into_any_element(),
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
                                    ui::glyph(file_icons::for_folder(row.expanded), theme::ICON_SIZE, accent).into_any_element()
                                }
                                RowKind::Dir => {
                                    ui::glyph(file_icons::for_folder(row.expanded), theme::ICON_SIZE, theme::muted()).into_any_element()
                                }
                                RowKind::File => ui::file_icon(file_icons::for_file(&row.label)).into_any_element(),
                            };
                            let path = row.path.clone();
                            let kind = row.kind;
                            let click_view = view.clone();
                            let line = if is_active {
                                ui::fade(ui::eid("tree-row", ix), theme::selected(), theme::selected()).text_color(theme::white())
                            } else {
                                ui::fade_row(ui::eid("tree-row", ix), theme::hover())
                            }
                            .group("tree-row")
                            .relative()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(theme::TREE_ROW_HEIGHT)
                            .w_full()
                            .pl(px(6.) + theme::TREE_INDENT * row.depth as f32)
                            .pr(px(8.))
                            .rounded(theme::RADIUS_ROW)
                            .whitespace_nowrap();
                            let line = line
                                .child(chevron)
                                .child(icon)
                                .on_click(move |_, _window, cx| {
                                    click_view.update(cx, |this, cx| match kind {
                                        RowKind::File => cx.emit(FilesEvent::Open { path: path.clone(), at: None }),
                                        _ => this.toggle_dir(&path, cx),
                                    });
                                });
                            let line = match row.kind {
                                RowKind::Root(repo) => {
                                    let menu_view = view.clone();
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
                                            .h(theme::TREE_ROW_HEIGHT)
                                            .overflow_hidden()
                                            .gap_x(px(6.))
                                            .child(
                                                div()
                                                    .h(theme::TREE_ROW_HEIGHT)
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
                                                    .h(theme::TREE_ROW_HEIGHT)
                                                    .flex()
                                                    .items_center()
                                                    .justify_end()
                                                    .flex_grow(1.)
                                                    .flex_shrink(1.)
                                                    .flex_basis(px(0.))
                                                    .min_w(theme::BRANCH_MIN_WIDTH)
                                                    .font_family(mono.clone())
                                                    .text_size(theme::FONT_TINY)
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
                                                button_view.update(cx, |this, cx| {
                                                    this.repo_menu = Some((repo, at));
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .on_mouse_down(MouseButton::Right, move |event, _window, cx| {
                                        let at = event.position;
                                        menu_view.update(cx, |this, cx| {
                                            this.repo_menu = Some((repo, at));
                                            cx.notify();
                                        });
                                    })
                                }
                                _ => line
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .when_some(name_colour.filter(|_| !is_active), |name, colour| name.text_color(colour))
                                            .child(SharedString::from(row.label.clone())),
                                    ),
                            };
                            // The list gives each row its full width; the 6 px at the sides
                            // are padding of this wrapper, not margin of the row.
                            div().w_full().h(theme::TREE_ROW_HEIGHT).px(px(6.)).child(line).into_any_element()
                    };
                    range
                        .map(|ix| match &disclosure {
                            Some(frame) => frame.uniform_row(ix, draw(ix, &rows[ix]), theme::TREE_ROW_HEIGHT, theme::panel(), |n, row| {
                                draw(GHOST_ROWS + n, row)
                            }),
                            None => draw(ix, &rows[ix]),
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.tree_scroll)
                .size_full(),
            )
            .child(ui::scrollbar(&self.tree_scroll, true))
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
                                .h(theme::TREE_ROW_HEIGHT)
                                .w_full()
                                .rounded(theme::RADIUS_ROW)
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
                            div().w_full().h(theme::TREE_ROW_HEIGHT).px(px(6.)).child(line)
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.results_scroll)
                .size_full(),
            )
            .child(ui::scrollbar(&self.results_scroll, true))
    }

    fn render_repo_menu(&self, repo: usize, at: Point<Pixels>, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.tree.roots().get(repo).map(|r| r.name.clone()).unwrap_or_default();
        let item = |id: &'static str, label: &'static str, app: ExternalApp, cx: &mut Context<Self>| {
            ui::menu_row(id, false)
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| this.open_in(app, repo, window, cx)))
        };
        deferred(
            anchored().position(at).snap_to_window_with_margin(px(8.)).child(
                ui::popup()
                    .w(px(200.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.repo_menu = None;
                        cx.notify();
                    }))
                    .child(ui::menu_title(name))
                    .child(item("open-in-zed", "Open in Zed", ExternalApp::Zed, cx))
                    .child(item("open-in-phpstorm", "Open in PhpStorm", ExternalApp::PhpStorm, cx))
                    .child(item("open-in-terminal", "Open in Terminal", ExternalApp::Terminal, cx)),
            ),
        )
        .with_priority(1)
    }
}

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = div().size_full().flex().flex_col().child(self.render_switch(cx));
        if self.view == LeftView::Commit {
            return panel.child(div().flex_1().min_h_0().child(self.commit.clone()));
        }
        panel
            .child(self.render_search_box(cx))
            .map(|panel| match self.results.clone() {
                Some(results) => panel.child(self.render_results(&results, cx)),
                None => panel.child(self.render_tree(window, cx)),
            })
            .when_some(self.repo_menu, |panel, (repo, at)| panel.child(self.render_repo_menu(repo, at, cx)))
    }
}
