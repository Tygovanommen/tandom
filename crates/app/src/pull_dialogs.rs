//! The dialogs around pull requests that are open already: picking reviewers, assignees or labels
//! ([`PickDialog`]), merging one or several in the order the user puts them ([`MergeDialog`]),
//! the open requests of the workspace's repos ([`OpenPullsDialog`]), and which one gets a video
//! ([`VideoDialog`]).

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, MergeMethod, OpenPull, Person, PickKind, PrState, PullAction, PullChecks, PullDetails, PullRequest, RepoChoice, RepoKind, ReviewerState, SetupRun, Workspace};

use crate::access::{self, Explained as _};
use crate::file_tree::RepoRoot;
use crate::pull_view::{check_status, state_pill};
use crate::theme::px;
use crate::{assets, theme, ui};

fn note(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_size(theme::font_small()).text_color(color).child(access::prose(text))
}

// ----- a video ---------------------------------------------------------------------------------------

pub enum VideoEvent {
    Add(RepoRoot, PullRequest),
}

/// Which of several open pull requests gets a video.
pub struct VideoDialog {
    pulls: Vec<(RepoRoot, PullRequest)>,
    chosen: usize,
    /// Of the video, as text.
    size: String,
}

impl EventEmitter<VideoEvent> for VideoDialog {}

impl VideoDialog {
    pub fn new(pulls: Vec<(RepoRoot, PullRequest)>, size: String) -> Self {
        VideoDialog { pulls, chosen: 0, size }
    }
}

impl Render for VideoDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels: Vec<String> = self.pulls.iter().map(|(repo, pull)| format!("{} {} · {}", repo.name, pull.reference(), pull.title)).collect();
        let (view, chosen) = (cx.entity(), self.chosen);
        let picker = crate::settings_dialog::picker("video-pull", "Pull request", labels.get(chosen).cloned().unwrap_or_default())
            .w_full()
            .dropdown_menu(move |menu, window, _| {
                labels.iter().enumerate().fold(menu.min_w(px(420.)).max_w(px(420.)).max_h(px(320.)).scrollable(true), |menu, (ix, label)| {
                    let pick = window.listener_for(&view, move |this: &mut VideoDialog, _, _, cx| {
                        this.chosen = ix;
                        cx.notify();
                    });
                    let label = label.clone();
                    // a long title ends in an ellipsis instead of at the edge of the menu
                    let row = PopupMenuItem::element(move |_, _| div().w(px(360.)).truncate().child(label.clone()));
                    menu.item(row.checked(ix == chosen).on_click(pick))
                })
            });
        ui::dialog_body()
            .child(div().flex().flex_col().gap(px(6.)).child(ui::field_label("Pull request")).child(picker))
            .child(note(format!("The video ({}) goes at the end of its description.", self.size), theme::muted()))
            .child(ui::dialog_footer(ui::cancel_button("share-video-cancel", "Cancel", false)).child(
                ui::button("share-video", "Add video", ui::ButtonKind::Primary(theme::active_accent(cx).color()), false).on_click(cx.listener(|this, _, window, cx| {
                    if let Some((repo, pull)) = this.pulls.get(this.chosen).cloned() {
                        window.close_dialog(cx);
                        cx.emit(VideoEvent::Add(repo, pull));
                    }
                })),
            ))
    }
}

// ----- reviewers, assignees, labels ------------------------------------------------------------------

pub enum PickEvent {
    Chosen(PickKind, Vec<Person>),
}

pub struct PickDialog {
    kind: PickKind,
    chosen: Vec<Person>,
    /// `None` while they are read.
    all: Option<Vec<Person>>,
    error: Option<SharedString>,
    search: Entity<InputState>,
    _search: Subscription,
}

impl EventEmitter<PickEvent> for PickDialog {}

impl PickDialog {
    pub fn new(of: &PullDetails, kind: PickKind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chosen: Vec<Person> = match kind {
            // who answered already is not asked any more; ticking them asks again
            PickKind::Reviewers if of.pull.forge == api::Forge::GitHub => {
                of.reviewers.iter().filter(|r| r.state == ReviewerState::Waiting && !r.person.id.starts_with("team:")).map(|r| r.person.clone()).collect()
            }
            PickKind::Reviewers => of.reviewers.iter().map(|r| r.person.clone()).collect(),
            PickKind::Assignees => of.assignees.clone(),
            PickKind::Labels => of.labels.iter().map(|l| Person { id: l.clone(), name: l.clone() }).collect(),
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let changed = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let of = of.clone();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { api::pull_candidates(&of, kind) }).await;
            this.update(cx, |this, cx| {
                match found {
                    Ok(all) => this.all = Some(all),
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        PickDialog { kind, chosen, all: None, error: None, search, _search: changed }
    }

    pub fn heading(kind: PickKind) -> &'static str {
        match kind {
            PickKind::Reviewers => "Reviewers",
            PickKind::Assignees => "Assignees",
            PickKind::Labels => "Labels",
        }
    }
}

impl Render for PickDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let query = self.search.read(cx).value().trim().to_lowercase();
        // The chosen ones first, also one that is not in the list (left the project).
        let others = self.all.iter().flatten().filter(|p| !self.chosen.iter().any(|c| c.id == p.id));
        let shown: Vec<(Person, bool)> = self
            .chosen
            .iter()
            .map(|p| (p.clone(), true))
            .chain(others.map(|p| (p.clone(), false)))
            .filter(|(p, _)| query.is_empty() || p.name.to_lowercase().contains(&query))
            .collect();
        let none = shown.is_empty() && self.all.is_some();
        let rows = shown.into_iter().enumerate().map(|(ix, (person, on))| {
            ui::checkbox(ui::eid("pick", ix), on, person.name.clone(), div().child(person.name.clone())).px(px(8.)).py(px(4.)).on_click(cx.listener(move |this, _, _, cx| {
                if on {
                    this.chosen.retain(|p| p.id != person.id);
                } else {
                    this.chosen.push(person.clone());
                }
                cx.notify();
            }))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(Input::new(&self.search).text_size(theme::font_size()).bg(theme::input_bg()).id("pick-search").aria_label("Search"))
            .child(
                ui::well()
                    .id("pick-list")
                    .h(px(260.))
                    .p(px(4.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(none, |list| list.child(note("Nothing found.", theme::muted()).p(px(8.))))
                    .when(self.all.is_none() && self.error.is_none(), |list| list.child(ui::loading_small("Reading…").p(px(8.)))),
            )
            .children(self.error.clone().map(ui::error_text))
            .child(ui::dialog_footer(ui::cancel_button("pick-cancel", "Cancel", false)).child(
                ui::button("pick-save", "Save", ui::ButtonKind::Primary(accent), false).on_click(cx.listener(|this, _, window, cx| {
                    cx.emit(PickEvent::Chosen(this.kind, this.chosen.clone()));
                    window.close_dialog(cx);
                })),
            ))
    }
}

// ----- merging -----------------------------------------------------------------------------------------

pub enum MergeEvent {
    /// Requests that were merged (also when a later one failed), or will be by the host.
    Merged(Vec<RepoRoot>),
}

struct MergeRow {
    repo: RepoRoot,
    /// What the title bar knew; the details are read again here.
    pull: PullRequest,
    details: Option<Result<PullDetails, SharedString>>,
    method: MergeMethod,
    picked: bool,
    /// How it went.
    done: Option<Result<SharedString, SharedString>>,
}

impl MergeRow {
    fn ready(&self) -> Option<&PullDetails> {
        self.details.as_ref()?.as_ref().ok()
    }

    /// It can not be merged now, but the host can do it later by itself.
    fn only_auto(&self) -> bool {
        self.ready().is_some_and(|of| of.merging.blocked.is_some() && of.merging.can_auto)
    }

    fn can_pick(&self) -> bool {
        self.done.is_none() && self.ready().is_some_and(|of| of.pull.is_open() && (of.merging.blocked.is_none() || of.merging.can_auto))
    }
}

/// Merges requests one after the other, top to bottom. It stops at the first that fails: what
/// comes after it may need it.
pub struct MergeDialog {
    rows: Vec<MergeRow>,
    delete_branch: bool,
    auto: bool,
    running: bool,
}

impl EventEmitter<MergeEvent> for MergeDialog {}

impl MergeDialog {
    /// `only`: the request this was opened from; the others are listed, but not ticked.
    pub fn new(pulls: Vec<(RepoRoot, PullRequest)>, only: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let rows: Vec<MergeRow> =
            pulls.into_iter().map(|(repo, pull)| MergeRow { repo, pull, details: None, method: MergeMethod::Merge, picked: false, done: None }).collect();
        for row in &rows {
            let (dir, number, only) = (row.repo.dir.clone(), row.pull.number, only.clone());
            cx.spawn(async move |this, cx| {
                let read = dir.clone();
                let found = cx.background_spawn(async move { api::pull_details(&read, number) }).await;
                this.update(cx, |this, cx| {
                    if let Some(row) = this.rows.iter_mut().find(|row| row.repo.dir == dir) {
                        if let Ok(of) = &found {
                            row.method = of.merging.methods.first().copied().unwrap_or(MergeMethod::Merge);
                            this.delete_branch |= of.merging.deletes_branch;
                        }
                        row.details = Some(found.map_err(SharedString::from));
                        row.picked = row.can_pick() && !row.only_auto() && only.as_ref().is_none_or(|only| *only == row.repo.dir);
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        MergeDialog { rows, delete_branch: false, auto: false, running: false }
    }

    pub fn is_busy(&self) -> bool {
        self.running
    }

    fn move_row(&mut self, ix: usize, up: bool, cx: &mut Context<Self>) {
        let to = if up { ix.checked_sub(1) } else { Some(ix + 1).filter(|to| *to < self.rows.len()) };
        if let Some(to) = to {
            self.rows.swap(ix, to);
            cx.notify();
        }
    }

    /// Whether the host is asked to merge later: only for a single request, as the order of
    /// several could not be kept.
    fn waits(&self) -> bool {
        let picked: Vec<&MergeRow> = self.rows.iter().filter(|r| r.picked).collect();
        matches!(picked.as_slice(), [one] if one.only_auto() || (self.auto && one.ready().is_some_and(|of| of.merging.can_auto)))
    }

    /// Why Merge can not be pressed.
    fn problem(&self) -> Option<String> {
        let picked: Vec<&MergeRow> = self.rows.iter().filter(|r| r.picked).collect();
        if picked.is_empty() {
            return Some(if self.rows.iter().any(|r| r.details.is_none()) { String::new() } else { "Choose what to merge.".into() });
        }
        let waiting = picked.iter().find(|row| row.only_auto()).filter(|_| picked.len() > 1)?;
        Some(format!("{} is not ready yet. Merge it on its own to have the host do it later.", waiting.repo.name))
    }

    fn merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.problem().is_some() {
            return;
        }
        let (auto, delete_branch) = (self.waits(), self.delete_branch);
        let jobs: Vec<(RepoRoot, PullDetails, MergeMethod)> =
            self.rows.iter().filter(|r| r.picked).filter_map(|r| Some((r.repo.clone(), r.ready()?.clone(), r.method))).collect();
        self.running = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let mut merged = Vec::new();
            let mut failed = false;
            for (repo, of, method) in jobs {
                let dir = repo.dir.clone();
                let result = cx.background_spawn(async move { api::pull_act(&dir, &of, &PullAction::Merge { method, delete_branch, auto }) }).await;
                failed = result.is_err();
                if !failed {
                    merged.push(repo.clone());
                }
                this.update(cx, |this, cx| {
                    if let Some(row) = this.rows.iter_mut().find(|row| row.repo.dir == repo.dir) {
                        // a failed one stays ticked, to try again
                        row.picked = result.is_err();
                        row.done = result.map(SharedString::from).map_err(SharedString::from).into();
                    }
                    cx.notify();
                })
                .ok();
                if failed {
                    break;
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.running = false;
                if !merged.is_empty() {
                    cx.emit(MergeEvent::Merged(merged));
                }
                // a branch that could not be deleted is said in the row: leave it on screen
                let all_well = this.rows.iter().all(|r| !matches!(&r.done, Some(Ok(said)) if said.contains("not deleted")));
                if !failed && all_well {
                    window.close_dialog(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for MergeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let several = self.rows.len() > 1;
        let running = self.running;
        let count = self.rows.len();
        let rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let can_pick = !running && (row.can_pick() || matches!(row.done, Some(Err(_))));
            let (line, color) = match (&row.done, &row.details) {
                (Some(Ok(said)), _) => (said.clone(), theme::green_text()),
                (Some(Err(why)), _) => (why.clone(), theme::red_text()),
                (None, None) => ("Reading…".into(), theme::muted()),
                (None, Some(Err(why))) => (why.clone(), theme::red_text()),
                (None, Some(Ok(of))) => match (&of.merging.blocked, of.pull.checks) {
                    (Some(why), _) => (why.clone().into(), theme::amber_text()),
                    (None, PullChecks::Failing) => ("Can be merged, but a check fails".into(), theme::red_text()),
                    (None, PullChecks::Pending) => ("Can be merged; its checks are still running".into(), theme::amber_text()),
                    _ => ("Ready to merge".into(), theme::text_soft()),
                },
            };
            let mark = match (&row.done, &row.details) {
                (Some(Ok(_)), _) => ui::Status::Done,
                (Some(Err(_)), _) | (None, Some(Err(_))) => ui::Status::Failed,
                (None, None) => ui::Status::Working,
                (None, Some(Ok(of))) if of.merging.blocked.is_some() => ui::Status::NeedsYou,
                (None, Some(Ok(of))) => match of.pull.checks {
                    PullChecks::Failing => ui::Status::Failed,
                    PullChecks::Pending => ui::Status::Working,
                    _ => ui::Status::Done,
                },
            };
            let methods = row.ready().map(|of| of.merging.methods.clone()).unwrap_or_default();
            let method = row.method;
            let arrow = |id: &str, icon: &'static str, off: bool| {
                ui::fade_row(ui::eid(id, ix), theme::hover())
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(20.))
                    .rounded(px(5.))
                    .map(|b| if off { b.opacity(0.4).unusable(true) } else { b.cursor_pointer() })
                    .child(ui::glyph(icon, px(12.), theme::text_soft()))
            };
            ui::box_row()
                .min_h(px(64.))
                .when(several, |line| {
                    line.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap(px(2.))
                            .child(
                                arrow("merge-up", assets::ICON_ARROW_UP, running || ix == 0)
                                    .explain("Merge earlier")
                                    .when(!running && ix > 0, |b| b.on_click(cx.listener(move |this, _, _, cx| this.move_row(ix, true, cx)))),
                            )
                            .child(
                                arrow("merge-down", assets::ICON_ARROW_DOWN, running || ix + 1 == count)
                                    .explain("Merge later")
                                    .when(!running && ix + 1 < count, |b| b.on_click(cx.listener(move |this, _, _, cx| this.move_row(ix, false, cx)))),
                            ),
                    )
                })
                .child(
                    ui::checkbox(
                        ui::eid("merge-row", ix),
                        row.picked,
                        format!("{} {}, {}. {line}", row.pull.reference(), row.pull.title, row.repo.name),
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(format!("{} {}", row.pull.reference(), row.pull.title)))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(ui::status(mark, px(12.)))
                                    .child(note(format!("{}. {line}", row.repo.name), color).min_w_0().truncate()),
                            ),
                    )
                    .flex_1()
                    .min_w_0()
                    .when(!can_pick, |check| check.opacity(0.6))
                    .when(can_pick, |check| {
                        check.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(row) = this.rows.get_mut(ix) {
                                row.picked = !row.picked;
                            }
                            cx.notify();
                        }))
                    }),
                )
                .when(row.done.is_none() && !methods.is_empty(), |line| {
                    // one well with the ways to merge, the chosen one lit
                    line.child(div().flex().flex_none().gap(px(2.)).p(px(2.)).rounded(theme::radius()).bg(theme::input_bg()).children(methods.into_iter().map(|one| {
                        let on = one == method;
                        ui::clickable(SharedString::from(format!("merge-method-{ix}-{}", one.label())))
                        .role(Role::RadioButton)
                        .aria_toggled(on.into())
                        .unusable(running)
                            .flex()
                            .items_center()
                            .h(px(24.))
                            .px(px(10.))
                            .rounded(px(5.))
                            .text_size(theme::font_small())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if on { theme::text() } else { theme::text_soft() })
                            .when(on, |b| b.bg(theme::border_input()))
                            .child(one.label())
                            .when(!running, |b| {
                                b.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(row) = this.rows.get_mut(ix) {
                                        row.method = one;
                                    }
                                    cx.notify();
                                }))
                            })
                    })))
                })
                .into_any_element()
        });
        let picked: Vec<&MergeRow> = self.rows.iter().filter(|r| r.picked).collect();
        let may_wait = matches!(picked.as_slice(), [one] if one.ready().is_some_and(|of| of.merging.can_auto));
        let (waits, forced) = (self.waits(), matches!(picked.as_slice(), [one] if one.only_auto()));
        let problem = self.problem();
        let label = match (running, waits, picked.len()) {
            (true, ..) => "Merging…".to_string(),
            (_, true, _) => "Merge when ready".into(),
            (_, _, 0 | 1) => "Merge".into(),
            (_, _, n) => format!("Merge {n} in this order"),
        };
        let disabled = running || problem.is_some();
        ui::dialog_body()
            .when(several, |col| col.child(div().text_color(theme::text_soft()).child("Merged from top to bottom. It stops at the first one that fails.")))
            .child(ui::rows_box(rows))
            .child(ui::checkbox("merge-delete-branch", self.delete_branch, "Delete the branch on the host", div().child("Delete the branch on the host")).when(!running, |check| {
                check.on_click(cx.listener(|this, _, _, cx| {
                    this.delete_branch = !this.delete_branch;
                    cx.notify();
                }))
            }))
            .when(may_wait, |col| {
                col.child(ui::checkbox("merge-auto", waits, "Let the host merge it once its requirements are met", div().child("Let the host merge it once its requirements are met")).when(!running && !forced, |check| {
                    check.on_click(cx.listener(|this, _, _, cx| {
                        this.auto = !this.auto;
                        cx.notify();
                    }))
                }))
            })
            .children(problem.filter(|p| !p.is_empty()).map(|p| note(p, theme::muted())))
            .child(ui::dialog_footer(ui::cancel_button("merge-cancel", if self.rows.iter().any(|r| r.done.is_some()) { "Close" } else { "Cancel" }, running)).child(
                ui::job_button("merge-confirm", label, ui::ButtonKind::Primary(accent), disabled, running).when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.merge(window, cx)))),
            ))
    }
}

// ----- the open requests of the workspace -----------------------------------------------------------------

pub enum OpenPullsEvent {
    /// Show it in a tab of the worktree that is open now.
    Show { repo: String, number: u64 },
    /// Its branch has a worktree (just made, or already there): go there and show it.
    Go { ticket: PathBuf, repo: String, number: u64, setup: Vec<SetupRun> },
}

/// `None` while it is read.
type Found = Option<Result<Vec<OpenPull>, SharedString>>;

pub struct OpenPullsDialog {
    workspace: Workspace,
    /// The clones in `main`, and what was found for each.
    repos: Vec<(RepoRoot, Found)>,
    only_mine: bool,
    /// The user chose a list: it does not change by itself any more.
    chose: bool,
    search: Entity<InputState>,
    /// What is being made.
    busy: Option<SharedString>,
    error: Option<SharedString>,
    _search: Subscription,
}

impl EventEmitter<OpenPullsEvent> for OpenPullsDialog {}

impl OpenPullsDialog {
    pub fn new(workspace: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let main = workspace.tickets.iter().find(|t| t.is_main);
        let repos: Vec<RepoRoot> = main
            .map(|main| main.repos.iter().filter(|r| r.kind != RepoKind::Missing).map(|r| RepoRoot { name: r.name.clone(), dir: r.dir.clone() }).collect())
            .unwrap_or_default();
        for (ix, repo) in repos.iter().enumerate() {
            let dir = repo.dir.clone();
            cx.spawn(async move |this, cx| {
                let found = cx.background_spawn(async move { api::list_open_pulls(&dir) }).await;
                this.update(cx, |this, cx| {
                    this.repos[ix].1 = Some(found.map_err(SharedString::from));
                    // nothing waits for the user: show what there is
                    let done = this.repos.iter().all(|(_, found)| found.is_some());
                    if done && !this.chose && !this.all().any(|(_, pull)| pull.waits_for_me) {
                        this.only_mine = false;
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search by title, number, author or branch"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let changed = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        OpenPullsDialog { workspace, repos: repos.into_iter().map(|r| (r, None)).collect(), only_mine: true, chose: false, search, busy: None, error: None, _search: changed }
    }

    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    fn all(&self) -> impl Iterator<Item = (&RepoRoot, &OpenPull)> {
        self.repos.iter().flat_map(|(repo, found)| found.iter().flatten().flatten().map(move |pull| (repo, pull)))
    }

    /// Makes a worktree on the request's branch, or finds the one that is on it already.
    fn check_out(&mut self, repo: RepoRoot, pull: OpenPull, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(format!("Making a worktree for {}…", pull.pull.reference()).into());
        self.error = None;
        cx.notify();
        // The other repos with an open request from a branch of the same name belong to it.
        let along: Vec<(String, String)> =
            self.all().filter(|(r, other)| r.name != repo.name && !pull.fork && !other.fork && other.source_branch == pull.source_branch).map(|(r, other)| (r.name.clone(), other.pull.base.clone())).collect();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let name = repo.name.clone();
            let number = pull.pull.number;
            let result = cx.background_spawn(async move { make_worktree(&workspace, &repo, &pull, &along) }).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok((ticket, setup)) => {
                        window.close_dialog(cx);
                        cx.emit(OpenPullsEvent::Go { ticket, repo: name, number, setup });
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// *blocking*. The worktree folder on the branch of `pull`, and the setup commands to run in it
/// when it is new.
pub fn make_worktree(workspace: &Workspace, repo: &RepoRoot, pull: &OpenPull, along: &[(String, String)]) -> Result<(PathBuf, Vec<SetupRun>), String> {
    let branch = api::review_branch(&repo.dir, pull)?;
    let on_it = workspace.tickets.iter().find(|ticket| {
        ticket.repos.iter().any(|r| {
            r.name == repo.name && matches!(r.kind, RepoKind::Clone | RepoKind::Worktree) && tandom_core::git::current_branch(&r.dir).as_deref() == Some(branch.as_str())
        })
    });
    if let Some(ticket) = on_it {
        return Ok((ticket.dir.clone(), Vec::new()));
    }
    let key = worktree_name(&branch, pull.pull.number, |name| {
        workspace.tickets.iter().any(|t| t.name.eq_ignore_ascii_case(name)) || workspace.tickets_root.join(name).exists()
    });
    let mut choices = vec![RepoChoice { repo: repo.name.clone(), worktree: true, base_branch: Some(pull.pull.base.clone()) }];
    choices.extend(along.iter().map(|(repo, base)| RepoChoice { repo: repo.clone(), worktree: true, base_branch: Some(base.clone()) }));
    let made = api::create_ticket_reporting(workspace, &key, &branch, &choices, &mut |_| {})?;
    // Someone else's fork is not trusted to run its install scripts here.
    let setup = if pull.fork { Vec::new() } else { made.setup };
    Ok((made.ticket.dir, setup))
}

/// A folder name for a branch: its last part (`feature/LOGIN-42` → `LOGIN-42`), so the issue
/// tracker link works, else `review-<number>`.
fn worktree_name(branch: &str, number: u64, taken: impl Fn(&str) -> bool) -> String {
    let last = branch.rsplit('/').next().unwrap_or(branch);
    let name: String = last.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect();
    let name = name.trim_matches(|c| c == '-' || c == '.').to_string();
    let review = format!("review-{number}");
    let fits = |name: &String| tandom_core::model::is_valid_ticket_key(name) && !name.eq_ignore_ascii_case(tandom_core::model::MAIN) && !taken(name);
    let numbered = (2..100).map(|n| format!("review-{number}-{n}"));
    [name, review].into_iter().chain(numbered).find(fits).unwrap_or_else(|| format!("review-{number}"))
}

impl Render for OpenPullsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let several = self.repos.len() > 1;
        let waiting = self.all().filter(|(_, p)| p.waits_for_me).count();
        let total = self.all().count();
        let busy = self.busy.is_some();
        let mut shown: Vec<(RepoRoot, OpenPull)> = self
            .all()
            .filter(|(_, p)| !self.only_mine || p.waits_for_me)
            .filter(|(repo, p)| {
                let text = format!("{} {} {} {} {}", repo.name, p.pull.reference(), p.pull.title, p.author, p.source_branch).to_lowercase();
                query.split_whitespace().all(|word| text.contains(word))
            })
            .map(|(repo, p)| (repo.clone(), p.clone()))
            .collect();
        shown.sort_by_key(|(_, p)| !p.waits_for_me);
        let empty = shown.is_empty();
        let reading = self.repos.iter().any(|(_, found)| found.is_none());
        let errors: Vec<String> = self.repos.iter().filter_map(|(repo, found)| Some(format!("{}: {}", repo.name, found.as_ref()?.as_ref().err()?))).collect();

        let rows = shown.into_iter().enumerate().map(|(ix, (repo, pull))| {
            let (_, color) = state_pill(pull.pull.state);
            let show = OpenPullsEvent::Show { repo: repo.name.clone(), number: pull.pull.number };
            let place = if several { format!("{} · ", repo.name) } else { String::new() };
            let who = if pull.mine { "you".to_string() } else { pull.author.clone() };
            ui::menu_row(ui::eid("open-pull", ix), false)
                .role(Role::Button)
                .aria_label(format!("{} {}", pull.pull.reference(), pull.pull.title))
                .aria_description(format!("{place}{who}, {}", pull.pull.status_line()))
                .h_auto()
                .py(px(6.))
                .child(ui::glyph(assets::ICON_PULL_REQUEST, px(14.), color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(format!("{} {}", pull.pull.reference(), pull.pull.title)))
                        .child(note(format!("{place}{who} · {} → {}{}", pull.source_branch, pull.pull.base, if pull.fork { " · from a fork" } else { "" }), theme::muted()).truncate()),
                )
                .when(pull.pull.state == PrState::Draft, |row| row.child(note("Draft", theme::muted())))
                .when(pull.waits_for_me, |row| row.child(note("Review", theme::amber_text())))
                .when(pull.pull.checks != PullChecks::None, |row| row.child(ui::status(check_status(pull.pull.checks), px(12.))))
                .child(
                    ui::small_button(ui::eid("open-pull-worktree", ix), "Worktree")
                        .explain("Check its branch out in a worktree of its own")
                        .when(busy, |b| b.opacity(0.5))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.check_out(repo.clone(), pull.clone(), window, cx);
                        })),
                )
                .when(!busy, |row| {
                    row.on_click(cx.listener(move |_, _, window, cx| {
                        window.close_dialog(cx);
                        if let OpenPullsEvent::Show { repo, number } = &show {
                            cx.emit(OpenPullsEvent::Show { repo: repo.clone(), number: *number });
                        }
                    }))
                })
        });
        let list = |id: &'static str, label: String, mine: bool, cx: &Context<Self>| {
            let on = self.only_mine == mine;
            ui::small_button(id, label).when(!on, |b| b.opacity(0.6)).on_click(cx.listener(move |this, _, _, cx| {
                this.only_mine = mine;
                this.chose = true;
                cx.notify();
            }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(Input::new(&self.search).text_size(theme::font_size()).bg(theme::input_bg()).id("open-pulls-search").aria_label("Search"))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(list("open-pulls-mine", format!("Waiting for my review ({waiting})"), true, cx))
                    .child(list("open-pulls-all", format!("All open ({total})"), false, cx)),
            )
            .child(
                ui::well()
                    .id("open-pulls-list")
                    .h(ui::list_height(px(380.), px(330.), window))
                    .p(px(4.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |list| {
                        if reading {
                            return list.child(ui::loading_small("Asking the hosts…").p(px(8.)));
                        }
                        let text = if self.only_mine { "Nothing waits for your review." } else { "No open requests." };
                        list.child(note(text, theme::muted()).p(px(8.)))
                    }),
            )
            .children(errors.into_iter().map(ui::error_text))
            .children(self.error.clone().map(ui::error_text))
            .children(self.busy.clone().map(|text| ui::working_line(text, theme::text_soft()).text_size(theme::font_small())))
            .child(ui::dialog_footer(ui::cancel_button("open-pulls-close", "Close", busy)))
    }
}

#[cfg(test)]
mod tests {
    use super::worktree_name;

    #[test]
    fn a_worktree_is_named_after_its_branch() {
        assert_eq!(worktree_name("feature/LOGIN-42", 7, |_| false), "LOGIN-42");
        assert_eq!(worktree_name("feature/LOGIN-42", 7, |name| name == "LOGIN-42"), "review-7");
        assert_eq!(worktree_name("main", 7, |_| false), "review-7");
        assert_eq!(worktree_name("fix/spatie(1)", 7, |_| false), "spatie-1");
        assert_eq!(worktree_name("x", 7, |name| name == "x" || name == "review-7"), "review-7-2");
    }
}
