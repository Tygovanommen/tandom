//! A ticket's pull requests (merge requests on GitLab) and its way out: the chip next to the VCS
//! widget with their state, its menu, Create pull request…, Update from base branch… and the
//! ticket's page in the issue tracker.
//!
//! The state of a branch's pull request is asked of `gh` / `glab` after its git state was read,
//! at most every [`PULL_POLL`] per checkout (sooner when the branch changed), so the ticket menu
//! shows it for every ticket too.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, OpenPull, PrState, PullAction, PullChecks, PullRequest, PullReview, RepoKind, SetupRun, Ticket, UpdateMethod};

use crate::access::Explained as _;
use super::cards::{CardAction, Tone};
use super::{Menu, Shell};
use crate::file_tree::RepoRoot;
use crate::editor_pane::TabIcon;
use crate::pull_dialog::{PullDialog, PullEvent};
use crate::pull_dialogs::{make_worktree, MergeDialog, MergeEvent, OpenPullsDialog, OpenPullsEvent, PickDialog, PickEvent, VideoDialog, VideoEvent};
use crate::pull_view::{PullView, PullViewEvent};
use crate::theme::px;
use crate::vcs_dialogs::{UpdateDialog, UpdateEvent};
use crate::{assets, theme, ui};

/// How long the pull request of a branch is taken as known.
const PULL_POLL: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(super) struct PullsState {
    /// Per checkout folder: the pull request of its branch, as last asked.
    entries: HashMap<PathBuf, PullEntry>,
    /// Checkouts being asked about right now.
    busy: HashSet<PathBuf>,
    /// The ticket something was merged of from here, until its state was read again.
    merging: Option<PathBuf>,
}

/// What changed for the user between two looks at a pull request; `None` when nothing they wait
/// for did.
fn news(old: &PullRequest, now: &PullRequest) -> Option<&'static str> {
    if old.number != now.number {
        return None;
    }
    match now.state {
        PrState::Merged if old.is_open() => return Some("was merged"),
        PrState::Closed if old.is_open() => return Some("was closed"),
        _ if !now.is_open() => return None,
        _ => {}
    }
    match now.review {
        Some(PullReview::Approved) if old.review != now.review => return Some("was approved"),
        Some(PullReview::ChangesRequested) if old.review != now.review => return Some("needs changes"),
        _ => {}
    }
    match now.checks {
        PullChecks::Failing if old.checks != now.checks => Some("has a failing check"),
        PullChecks::Passing if matches!(old.checks, PullChecks::Pending | PullChecks::Failing) => Some("passes its checks"),
        _ => None,
    }
}

struct PullEntry {
    /// The branch that was asked about; a checkout on another branch now is asked again.
    branch: String,
    pr: Option<PullRequest>,
    at: Instant,
}

/// The colour of a pull request's state: merged violet, closed grey, open by its checks and
/// review (failing red, waiting amber, passing green).
fn pull_color(pr: &PullRequest) -> Hsla {
    match pr.state {
        PrState::Merged => theme::violet_text(),
        PrState::Closed => theme::muted(),
        PrState::Open | PrState::Draft => match (pr.checks, pr.review) {
            (PullChecks::Failing, _) => theme::red_text(),
            (_, Some(PullReview::ChangesRequested)) => theme::amber_text(),
            (PullChecks::Pending, _) => theme::amber_text(),
            (PullChecks::Passing, _) => theme::green_text(),
            (PullChecks::None, _) => theme::text_soft(),
        },
    }
}

/// The shape of a pull request's state: whether it waits for the user, for its checks, or for
/// nothing.
fn pull_status(pr: &PullRequest) -> ui::Status {
    match (pr.state, pr.checks, pr.review) {
        (PrState::Closed, ..) => ui::Status::Idle,
        (PrState::Merged, ..) => ui::Status::Done,
        (_, PullChecks::Failing, _) => ui::Status::Failed,
        (_, _, Some(PullReview::ChangesRequested)) => ui::Status::NeedsYou,
        (_, PullChecks::Pending, _) => ui::Status::Working,
        (_, PullChecks::Passing, _) => ui::Status::Done,
        (_, PullChecks::None, _) => ui::Status::Idle,
    }
}

/// How bad a state is, to show the worst of several.
fn severity(pr: &PullRequest) -> u8 {
    match (pr.state, pr.checks, pr.review) {
        (PrState::Closed, ..) => 0,
        (PrState::Merged, ..) => 1,
        (_, PullChecks::Failing, _) => 5,
        (_, _, Some(PullReview::ChangesRequested)) | (_, PullChecks::Pending, _) => 4,
        (_, PullChecks::None, _) => 3,
        _ => 2,
    }
}

/// The badge of a ticket's pull requests: "#12" (or "2 PRs"), or "merged" when all are, in the
/// colour of the worst.
fn badge(pulls: &[(String, PullRequest)]) -> Option<(String, Hsla)> {
    let worst = pulls.iter().map(|(_, pr)| pr).max_by_key(|pr| severity(pr))?;
    let open: Vec<&PullRequest> = pulls.iter().map(|(_, pr)| pr).filter(|pr| pr.is_open()).collect();
    let short = |forge| if forge == api::Forge::GitLab { "MRs" } else { "PRs" };
    let label = match open.as_slice() {
        [] if pulls.iter().all(|(_, pr)| pr.state == PrState::Merged) => "merged".to_string(),
        [] => "closed".to_string(),
        [one] if pulls.len() == 1 => one.reference(),
        _ => format!("{} {}", pulls.len(), short(worst.forge)),
    };
    Some((label, pull_color(worst)))
}

impl Shell {
    /// Asks the hosts about the pull requests of the branches checked out in `dirs` that were
    /// not asked about lately (all of them with `force`). Needs their git state.
    pub(super) fn refresh_pulls(&mut self, dirs: Vec<PathBuf>, force: bool, cx: &mut Context<Self>) {
        let jobs: Vec<(PathBuf, String)> = dirs
            .into_iter()
            .filter_map(|dir| {
                let branch = self.statuses.get(&dir)?.branch.clone()?;
                if self.pulls.busy.contains(&dir) {
                    return None;
                }
                let fresh = self.pulls.entries.get(&dir).is_some_and(|e| e.branch == branch && e.at.elapsed() < PULL_POLL);
                (force || !fresh).then_some((dir, branch))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        for (dir, _) in &jobs {
            self.pulls.busy.insert(dir.clone());
        }
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    jobs.into_iter()
                        .map(|(dir, branch)| {
                            let pr = api::find_pull(&dir, &branch);
                            (dir, branch, pr)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                for (dir, branch, pr) in found {
                    this.pulls.busy.remove(&dir);
                    // Offline or logged out: keep what was known, and ask again later.
                    let pr = match pr {
                        Ok(pr) => {
                            this.pull_news(&dir, &branch, pr.as_ref(), cx);
                            pr
                        }
                        Err(_) => this.pulls.entries.get(&dir).filter(|e| e.branch == branch).and_then(|e| e.pr.clone()),
                    };
                    this.pulls.entries.insert(dir, PullEntry { branch, pr, at: Instant::now() });
                }
                this.offer_finish(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Something the user waits for happened to the pull request of `branch` in checkout `dir`
    /// since it was last asked about: a card says so, and its open tab reads it again.
    fn pull_news(&mut self, dir: &Path, branch: &str, now: Option<&PullRequest>, cx: &mut Context<Self>) {
        let Some(now) = now else {
            return;
        };
        let old = self.pulls.entries.get(dir).filter(|entry| entry.branch == branch).and_then(|entry| entry.pr.clone());
        let Some(old) = old.filter(|old| old != now) else {
            return;
        };
        let owner = self.workspaces.iter().flat_map(|ws| &ws.tickets).find_map(|ticket| {
            let repo = ticket.repos.iter().find(|r| r.dir == dir && matches!(r.kind, RepoKind::Clone | RepoKind::Worktree))?;
            Some((ticket.dir.clone(), RepoRoot { name: repo.name.clone(), dir: repo.dir.clone() }))
        });
        let Some((ticket, repo)) = owner else {
            return;
        };
        self.reload_pull_tabs(&ticket, cx);
        if let Some(news) = news(&old, now) {
            let title = format!("{} {} {news}", repo.name, now.reference());
            self.push_card(Some(&ticket), title, &now.title, Tone::Info, Some(CardAction::Pull(repo, now.number)), cx);
        }
    }

    /// The open pull request tabs of a ticket read theirs again.
    pub(super) fn reload_pull_tabs(&self, ticket: &Path, cx: &mut Context<Self>) {
        let Some(editor) = self.views.get(ticket).map(|view| view.editor.read(cx)) else {
            return;
        };
        let tabs: Vec<Entity<PullView>> = editor.view_keys().iter().filter_map(|key| editor.view::<PullView>(key)).collect();
        for tab in tabs {
            tab.update(cx, |tab, cx| tab.reload(cx));
        }
    }

    /// Another account may see other pull requests: asks about all the known ones again.
    pub(super) fn git_account_changed(&mut self, cx: &mut Context<Self>) {
        let dirs = self.pulls.entries.keys().cloned().collect();
        self.refresh_pulls(dirs, true, cx);
    }

    /// The pull requests of the branches `ticket`'s own checkouts are on now, by repo name.
    pub(super) fn ticket_pulls(&self, ticket: &Ticket) -> Vec<(String, PullRequest)> {
        ticket
            .repos
            .iter()
            .filter(|repo| matches!(repo.kind, RepoKind::Clone | RepoKind::Worktree))
            .filter_map(|repo| {
                let branch = self.statuses.get(&repo.dir)?.branch.as_deref()?;
                let entry = self.pulls.entries.get(&repo.dir).filter(|e| e.branch == branch)?;
                Some((repo.name.clone(), entry.pr.clone()?))
            })
            .collect()
    }

    /// For a row of the ticket menu: the ticket's open pull requests, each with the shape of
    /// its state.
    pub(super) fn ticket_pull_marks(&self, ticket: &Ticket) -> Vec<(String, ui::Status)> {
        self.ticket_pulls(ticket).iter().filter(|(_, pr)| pr.is_open()).map(|(_, pr)| (pr.reference(), pull_status(pr))).collect()
    }

    /// The checkouts of the active ticket that can have a pull request of their own.
    fn own_repos(&self) -> Vec<RepoRoot> {
        self.active_ticket()
            .map(|ticket| {
                ticket
                    .repos
                    .iter()
                    .filter(|repo| matches!(repo.kind, RepoKind::Clone | RepoKind::Worktree))
                    .map(|repo| RepoRoot { name: repo.name.clone(), dir: repo.dir.clone() })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The active ticket's page in the issue tracker, when the workspace has an `issueUrl` and
    /// the ticket a key: (key, link).
    pub(super) fn active_issue(&self) -> Option<(String, String)> {
        let (_, ws) = self.active_workspace()?;
        let ticket = self.active_ticket()?;
        let link = api::issue_link(ws.issue_url.as_deref()?, &ticket.name)?;
        Some((api::issue_key(&ticket.name)?, link))
    }

    pub(super) fn open_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let (Some((_, link)), Some(dir)) = (self.active_issue(), self.active.clone()) {
            self.open_link(&dir, &link, window, cx);
        }
        cx.notify();
    }

    // ----- the chip and its menu ----------------------------------------------------------------

    /// Next to the VCS widget: the active ticket's pull requests, when it has any.
    pub(super) fn render_pull_chip(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let pulls = self.ticket_pulls(self.active_ticket()?);
        let (label, _) = badge(&pulls)?;
        let shown: Vec<(String, ui::Status)> = pulls.iter().filter(|(_, pr)| pr.is_open()).map(|(_, pr)| (pr.reference(), pull_status(pr))).collect();
        let open = self.menu == Some(Menu::Pulls);
        let tip: String = pulls.iter().map(|(repo, pr)| format!("{repo} {}: {}", pr.reference(), pr.status_line())).collect::<Vec<_>>().join("\n");
        Some(
            div()
                .relative()
                .flex_none()
                .child(
                    ui::fade("pull-chip", if open { theme::switcher_bg() } else { theme::switcher_bg().opacity(0.) }, theme::switcher_bg())
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(theme::radius())
                        .cursor_pointer()
                        // Not over its own menu.
                        .aria_label("Pull requests")
                    .aria_expanded(open)
                    .when(!open, |chip| chip.explain(tip.clone()))
                        .gap(px(8.))
                        .text_size(theme::font_small())
                        .text_color(theme::text_soft())
                        .child(ui::glyph(assets::ICON_PULL_REQUEST, px(13.), theme::muted()))
                        // Up to three by number; more, or none open any more, in a word.
                        .map(|chip| {
                            if shown.is_empty() || shown.len() > 3 {
                                return chip.child(label);
                            }
                            chip.children(shown.into_iter().map(|(number, status)| {
                                div().flex().flex_none().items_center().gap(px(4.)).child(number).child(ui::status(status, px(11.)))
                            }))
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Pulls, window, cx))),
                )
                .when(open, |anchor| anchor.child(self.render_pulls_menu(pulls, cx))),
        )
    }

    fn render_pulls_menu(&self, pulls: Vec<(String, PullRequest)>, cx: &mut Context<Self>) -> impl IntoElement {
        let (anchor, surface) = self.menu_surface(px(360.), cx);
        let open = pulls.iter().filter(|(_, pr)| pr.is_open()).count();
        let rows = pulls.into_iter().enumerate().map(|(ix, (repo, pr))| {
            let number = pr.number;
            let root = self.own_repos().into_iter().find(|root| root.name == repo);
            ui::menu_row(ui::eid("pull-item", ix), false)
                .aria_label(format!("{} {}", pr.reference(), pr.title))
                .aria_description(format!("{repo}, {}", pr.status_line()))
                .h_auto()
                .py(px(8.))
                .items_start()
                .child(div().pt(px(3.)).child(ui::status(pull_status(&pr), px(13.))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(pr.title.clone()))
                                .child(div().flex_none().text_size(theme::font_small()).text_color(theme::muted()).child(pr.reference())),
                        )
                        .child(div().truncate().text_size(theme::font_small()).text_color(theme::muted()).child(format!("{repo}, {}", pr.status_line().trim_start_matches("Open · ").to_lowercase().replace(" · ", ", ")))),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = None;
                    if let Some(root) = root.clone() {
                        this.open_pull(root, number, window, cx);
                    }
                    cx.notify();
                }))
        });
        anchor.child(
            deferred(ui::pop_menu(
                "pulls-menu",
                surface
                    .child(ui::menu_title(match self.active_ticket() {
                        Some(ticket) => format!("Pull requests of {}", ticket.name),
                        None => "Pull requests".to_string(),
                    }))
                    .children(rows)
                    .child(ui::menu_separator())
                    .when(open > 0, |menu| {
                        menu.child(
                            ui::menu_row("pull-merge-all", false).child(ui::glyph(assets::ICON_PULL_REQUEST, px(13.), theme::muted()))
                                .child(if open == 1 { "Merge…".to_string() } else { format!("Merge {open} together…") })
                                .on_click(cx.listener(|this, _, window, cx| this.open_merge_pulls(None, window, cx))),
                        )
                    })
                    .child(
                        ui::menu_row("pull-create", false).child(ui::glyph(assets::ICON_PLUS, px(13.), theme::muted()))
                            .child("Create pull request…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_create_pull(None, window, cx))),
                    )
                    .child(
                        ui::menu_row("pull-list", false).child(ui::glyph(assets::ICON_GRID, px(13.), theme::muted()))
                            .child("All open pull requests…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_pull_list(window, cx))),
                    )
                    .child(ui::menu_row("pull-refresh", false).child(ui::glyph(assets::ICON_RELOAD, px(13.), theme::muted())).child("Refresh").on_click(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        let dirs = this.own_repos().into_iter().map(|r| r.dir).collect();
                        this.refresh_pulls(dirs, true, cx);
                        cx.notify();
                    }))),
            ))
            .with_priority(1),
        )
    }

    // ----- the tab, the list and merging ---------------------------------------------------------

    /// The tab of pull request `number` of `repo` in the active ticket's editor.
    pub(super) fn open_pull(&mut self, repo: RepoRoot, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.leave_agentic_mode(window, cx);
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        let key = PullView::key(&repo, number);
        if let Some(existing) = editor.read(cx).view::<PullView>(&key) {
            existing.update(cx, |view, cx| view.reload(cx));
            editor.update(cx, |editor, cx| editor.activate_view(&key, window, cx));
            return;
        }
        let view = cx.new(|cx| PullView::new(repo, number, cx));
        cx.subscribe_in(&view, window, |this, view, event: &PullViewEvent, window, cx| this.on_pull_event(view, event, window, cx)).detach();
        let focus = view.read(cx).focus_handle();
        editor.update(cx, |editor, cx| editor.open_view(key, TabIcon::Glyph(assets::ICON_PULL_REQUEST), view, |view, _| view.title(), Some(focus), window, cx));
        cx.notify();
    }

    /// [`Self::open_pull`] in ticket `dir`, which is shown first.
    pub(super) fn show_pull_in(&mut self, dir: PathBuf, repo: RepoRoot, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.active.as_deref() != Some(dir.as_path()) {
            self.activate(dir.clone(), window, cx);
        }
        if self.active == Some(dir) {
            self.open_pull(repo, number, window, cx);
        }
    }

    /// A worktree was made for a pull request: shows it as soon as the worktree is.
    pub(super) fn show_pending_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ready = self.pending_pull.as_ref().is_some_and(|(dir, ..)| self.find_ticket(dir).is_some());
        let Some((dir, name, number)) = self.pending_pull.take_if(|_| ready) else {
            return;
        };
        let repo = self.find_ticket(&dir).and_then(|(_, ticket)| Self::repo_roots(ticket).into_iter().find(|repo| repo.name == name));
        if let Some(repo) = repo {
            self.show_pull_in(dir, repo, number, window, cx);
        }
    }

    fn on_pull_event(&mut self, view: &Entity<PullView>, event: &PullViewEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.active.clone() else {
            return;
        };
        match event {
            PullViewEvent::OpenUrl(url) => self.open_link(&dir, url, window, cx),
            PullViewEvent::OpenDiff(source) => self.open_diff(source.clone(), window, cx),
            PullViewEvent::AddToClaude(captures) => self.add_to_claude(&dir, captures.clone(), window, cx),
            PullViewEvent::Changed => {
                let dirs = vec![view.read(cx).repo().dir.clone()];
                self.refresh_pulls(dirs, true, cx);
            }
            PullViewEvent::Merge => self.open_merge_pulls(Some(view.clone()), window, cx),
            PullViewEvent::Pick(kind) => {
                let (Some(of), kind) = (view.read(cx).details(), *kind) else {
                    return;
                };
                let dialog = cx.new(|cx| PickDialog::new(&of, kind, window, cx));
                let view = view.clone();
                self.dialog_subscription = Some(cx.subscribe(&dialog, move |_, _, event: &PickEvent, cx| {
                    let PickEvent::Chosen(kind, chosen) = event;
                    let action = PullAction::Pick { kind: *kind, chosen: chosen.clone() };
                    view.update(cx, |view, cx| view.run("Saving…", action, None, cx));
                }));
                window.open_dialog(cx, move |d, _, _| crate::ui::dialog(d).title(PickDialog::heading(kind)).w(px(380.)).overlay_closable(false).child(dialog.clone()));
            }
            PullViewEvent::CheckOut => self.check_out_pull(view, window, cx),
        }
    }

    /// "Check out in a worktree" in a pull request's tab.
    fn check_out_pull(&mut self, view: &Entity<PullView>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((_, workspace)), Some(of)) = (self.active_workspace(), view.read(cx).details()) else {
            return;
        };
        let workspace = workspace.clone();
        let name = view.read(cx).repo().name.clone();
        let main = workspace.tickets.iter().find(|t| t.is_main).and_then(|t| Self::repo_roots(t).into_iter().find(|r| r.name == name));
        let Some(repo) = main else {
            return;
        };
        let pull = OpenPull {
            pull: of.pull.clone(),
            author: of.author.clone(),
            mine: of.mine,
            waits_for_me: false,
            source_branch: of.source_branch.clone(),
            fork: of.fork,
        };
        let about = self.active.clone();
        self.push_card(about.as_deref(), format!("Making a worktree for {}…", of.pull.reference()), &of.pull.title, Tone::Info, None, cx);
        let number = of.pull.number;
        cx.spawn_in(window, async move |this, cx| {
            let made = cx.background_spawn(async move { make_worktree(&workspace, &repo, &pull, &[]) }).await;
            this.update_in(cx, |this, window, cx| match made {
                Ok((ticket, setup)) => this.go_to_pull(ticket, name, number, setup, window, cx),
                Err(error) => this.push_card(about.as_deref(), "No worktree was made", &error, Tone::Error, None, cx),
            })
            .ok();
        })
        .detach();
    }

    fn go_to_pull(&mut self, ticket: PathBuf, repo: String, number: u64, setup: Vec<SetupRun>, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_pull = Some((ticket.clone(), repo, number));
        if self.find_ticket(&ticket).is_some() {
            self.show_pending_pull(window, cx);
            return;
        }
        self.pending_setup = (!setup.is_empty()).then(|| (ticket.clone(), setup));
        self.reload_workspaces(Some(ticket), window, cx);
    }

    /// The open pull requests of the workspace's repos, those that wait for the user first.
    pub(super) fn open_pull_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some((_, workspace)) = self.active_workspace() else {
            return;
        };
        let title = format!("Open pull requests in {}", workspace.name);
        let workspace = workspace.clone();
        let dialog = cx.new(|cx| OpenPullsDialog::new(workspace, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &OpenPullsEvent, window, cx| match event {
            OpenPullsEvent::Show { repo, number } => {
                let root = this.active_ticket().and_then(|t| Self::repo_roots(t).into_iter().find(|r| r.name == *repo));
                if let Some(root) = root {
                    this.open_pull(root, *number, window, cx);
                }
            }
            OpenPullsEvent::Go { ticket, repo, number, setup } => this.go_to_pull(ticket.clone(), repo.clone(), *number, setup.clone(), window, cx),
        }));
        window.open_dialog(cx, move |d, _, cx| {
            let busy = dialog.read(cx).is_busy();
            crate::ui::dialog(d).title(SharedString::from(title.clone())).w(px(680.)).overlay_closable(false).keyboard(!busy).close_button(!busy).on_ok(|_, _, _| false).child(dialog.clone())
        });
        cx.notify();
    }

    /// The Merge dialog: the active ticket's open pull requests in the workspace's repo order, or
    /// (`from`) the one of a tab, with the ticket's others to go along.
    pub(super) fn open_merge_pulls(&mut self, from: Option<Entity<PullView>>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(ticket) = self.active_ticket() else {
            return;
        };
        let roots = self.own_repos();
        let mut pulls: Vec<(RepoRoot, PullRequest)> = self
            .ticket_pulls(ticket)
            .into_iter()
            .filter(|(_, pr)| pr.is_open())
            .filter_map(|(name, pr)| Some((roots.iter().find(|r| r.name == name)?.clone(), pr)))
            .collect();
        let one = from.and_then(|view| {
            let view = view.read(cx);
            Some((view.repo().clone(), view.details()?.pull.clone()))
        });
        let only = one.as_ref().map(|(repo, _)| repo.dir.clone());
        if let Some((repo, pull)) = one {
            // a request that is only looked at here has nothing to do with this worktree's own
            if !pulls.iter().any(|(r, p)| r.dir == repo.dir && p.number == pull.number) {
                pulls = vec![(repo, pull)];
            }
        }
        if pulls.is_empty() {
            return;
        }
        let title = if let [(_, pull)] = pulls.as_slice() { format!("Merge {}", pull.reference()) } else { format!("Merge {}", ticket.name) };
        let about = ticket.dir.clone();
        let dialog = cx.new(|cx| MergeDialog::new(pulls, only, cx));
        self.dialog_subscription = Some(cx.subscribe(&dialog, move |this, _, event: &MergeEvent, cx| {
            let MergeEvent::Merged(repos) = event;
            this.pulls.merging = Some(about.clone());
            this.reload_pull_tabs(&about, cx);
            this.refresh_pulls(repos.iter().map(|r| r.dir.clone()).collect(), true, cx);
        }));
        window.open_dialog(cx, move |d, _, cx| {
            let busy = dialog.read(cx).is_busy();
            crate::ui::dialog(d).title(SharedString::from(title.clone())).w(px(670.)).overlay_closable(false).keyboard(!busy).close_button(!busy).on_ok(|_, _, _| false).child(dialog.clone())
        });
        cx.notify();
    }

    /// Asks which pull request of the ticket at `dir` gets the video at `path`, and puts it in its
    /// description. Without an open one it offers to make one, with the video.
    pub(super) fn share_video(&mut self, dir: &Path, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ticket) = self.find_ticket(dir).map(|(_, ticket)| ticket) else {
            return;
        };
        let roots = Self::repo_roots(ticket);
        let open: Vec<(RepoRoot, PullRequest)> = self
            .ticket_pulls(ticket)
            .into_iter()
            .filter(|(_, pr)| pr.is_open())
            .filter_map(|(name, pr)| Some((roots.iter().find(|r| r.name == name)?.clone(), pr)))
            .collect();
        let none_open = open.is_empty();
        let targets: Vec<_> = open.into_iter().filter(|(_, pr)| tandom_core::pulls::can_attach(pr.forge)).collect();
        let accent = theme::active_accent(cx).color();
        let shell = cx.entity().downgrade();
        if none_open {
            ui::confirm(
                "No open pull request yet",
                "Tandom found no open pull request for this worktree. Create one now, and the video goes in its description.",
                "share-video-cancel",
            )
            .action("share-video-create", "Create pull request…", ui::ButtonKind::Primary(accent), move |window, cx| {
                shell.update(cx, |this, cx| this.open_create_pull(Some(path.clone()), window, cx)).ok();
            })
            .open(window, cx);
            return;
        }
        if targets.is_empty() {
            let why = "Tandom can not add a video on Bitbucket. Use Show in Finder above the video, and add the file there yourself.";
            self.push_card(Some(dir), "The video was not added", why, Tone::Error, None, cx);
            return;
        }
        let size = crate::image_view::file_size(std::fs::metadata(&path).map_or(0, |meta| meta.len()));
        if let [(repo, pull)] = targets.as_slice() {
            let title = format!("Add the video to {} {}?", repo.name, pull.reference());
            let text = format!("The video ({size}) goes at the end of the description of “{}”.", pull.title);
            let (dir, repo, pull) = (dir.to_path_buf(), repo.clone(), pull.clone());
            ui::confirm(title, text, "share-video-cancel")
                .action("share-video", "Add video", ui::ButtonKind::Primary(accent), move |_, cx| {
                    shell.update(cx, |this, cx| this.post_video(dir.clone(), repo.clone(), pull.clone(), path.clone(), cx)).ok();
                })
                .open(window, cx);
            return;
        }
        let dir = dir.to_path_buf();
        let dialog = cx.new(|_| VideoDialog::new(targets, size));
        self.dialog_subscription = Some(cx.subscribe(&dialog, move |this, _, event: &VideoEvent, cx| {
            let VideoEvent::Add(repo, pull) = event;
            this.post_video(dir.clone(), repo.clone(), pull.clone(), path.clone(), cx);
        }));
        window.open_dialog(cx, move |d, _, _| crate::ui::dialog(d).title("Add the video to a pull request").w(px(460.)).overlay_closable(false).child(dialog.clone()));
        cx.notify();
    }

    fn post_video(&mut self, dir: PathBuf, repo: RepoRoot, pull: PullRequest, path: PathBuf, cx: &mut Context<Self>) {
        let name = format!("{} {}", repo.name, pull.reference());
        self.push_card(Some(&dir), format!("Adding the video to {name}…"), &pull.title, Tone::Info, None, cx);
        cx.spawn(async move |this, cx| {
            let url = pull.url.clone();
            let posted = cx.background_spawn(async move { tandom_core::recordings::add(&url, &path) }).await;
            this.update(cx, |this, cx| match posted {
                Ok(()) => {
                    this.push_card(Some(&dir), format!("The video is on {name}"), &pull.title, Tone::Info, Some(CardAction::Pull(repo, pull.number)), cx);
                    this.reload_pull_tabs(&dir, cx);
                }
                Err(error) => this.push_card(Some(&dir), "The video was not added", &error, Tone::Error, None, cx),
            })
            .ok();
        })
        .detach();
    }

    /// After a merge from here: when that was the ticket's last open one, offers Finish.
    fn offer_finish(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.pulls.merging.take() else {
            return;
        };
        let Some(ticket) = self.find_ticket(&dir).map(|(_, ticket)| ticket).filter(|ticket| !ticket.is_main) else {
            return;
        };
        let pulls = self.ticket_pulls(ticket);
        if !pulls.is_empty() && pulls.iter().all(|(_, pr)| pr.state == PrState::Merged) {
            let title = format!("{} is merged", ticket.name);
            self.push_sticky_card(Some(&dir), title, "Finish removes its worktree; your main checkout stays.", Some(CardAction::Finish), cx);
        }
    }

    // ----- Create pull request ---------------------------------------------------------------------

    /// The Create pull request dialog for the active ticket's own checkouts, each into the branch
    /// it started from. `video` goes along; without one, the last recording is offered.
    pub(super) fn open_create_pull(&mut self, video: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let (Some((_, ws)), Some(ticket)) = (self.active_workspace(), self.active_ticket()) else {
            return;
        };
        let root = ws.tickets_root.clone();
        let ticket_name = ticket.name.clone();
        let videos = tandom_core::recordings::folder(&ws.root, &ticket.dir).filter(|_| self.state.ui.pull_videos);
        let issue = self.active_issue().map(|(_, link)| link);
        let issue_title_wanted = self.state.ui.jira.active() && self.state.ui.jira.title_in_pulls;
        let repos = self.own_repos();
        if repos.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let name = ticket_name.clone();
            let (with_bases, issue_title, video): (Vec<(RepoRoot, String)>, Option<String>, Option<PathBuf>) = cx
                .background_spawn(async move {
                    let with_bases = repos.into_iter().map(|repo| {
                        let base = api::ticket_base_branch(&root, &name, &repo.name, &repo.dir);
                        (repo, base)
                    }).collect();
                    (with_bases, api::saved_issue_title(&root, &name).filter(|_| issue_title_wanted), video.or_else(|| tandom_core::recordings::to_add(&videos?)))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let dialog = cx.new(|cx| PullDialog::new(ticket_name.clone(), issue, issue_title, with_bases, video, window, cx));
                this.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &PullEvent, window, cx| {
                    let PullEvent::Created(created) = event;
                    this.pulls_created(created, window, cx);
                }));
                let title = "Create pull request".to_string();
                window.open_dialog(cx, move |d, _, _| crate::ui::dialog(d).title(SharedString::from(title.clone())).w(px(670.)).overlay_closable(false).child(dialog.clone()));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pulls_created(&mut self, created: &[(RepoRoot, PullRequest)], window: &mut Window, cx: &mut Context<Self>) {
        let about = self.active.clone();
        for (repo, pr) in created {
            if let Some(branch) = self.statuses.get(&repo.dir).and_then(|s| s.branch.clone()) {
                self.pulls.entries.insert(repo.dir.clone(), PullEntry { branch, pr: Some(pr.clone()), at: Instant::now() });
            }
            let title = format!("Opened {} {} · {}", api::pull_noun(pr.forge), pr.reference(), repo.name);
            self.push_card(about.as_deref(), title, &pr.title, Tone::Info, Some(CardAction::Pull(repo.clone(), pr.number)), cx);
        }
        if created.iter().any(|(_, pr)| pr.state == PrState::Open) {
            self.issue_to_review(window, cx);
        }
        // The branches were pushed.
        self.refresh_git(window, cx);
        cx.notify();
    }

    /// Moves the active worktree's Jira issue to review, when that is turned on, and says so.
    fn issue_to_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let jira = &self.state.ui.jira;
        let site = self.active_workspace().and_then(|(_, ws)| jira.site_for(ws.issue_url.as_deref())).filter(|_| jira.review_on_pull);
        let key = self.active_ticket().and_then(|ticket| api::issue_key(&ticket.name)).filter(|key| key.contains('-'));
        let (Some(site), Some(key), about) = (site, key, self.active.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let of = key.clone();
            let moved = cx.background_spawn(async move { tandom_core::jira::to_review(&site, &of) }).await;
            this.update(cx, |this, cx| match moved {
                Ok(None) => {}
                Ok(Some(status)) => this.push_card(about.as_deref(), format!("Moved {key} to {status}"), "", Tone::Info, None, cx),
                Err(why) => this.push_card(about.as_deref(), "Jira issue not moved", &why, Tone::Error, None, cx),
            })
            .ok();
        })
        .detach();
    }

    // ----- Update from base branch -----------------------------------------------------------------

    /// Merges (or rebases onto) the branch each worktree of the active ticket started from.
    pub(super) fn open_update_from_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let (Some((_, ws)), Some(ticket)) = (self.active_workspace(), self.active_ticket().filter(|t| !t.is_main)) else {
            return;
        };
        let root = ws.tickets_root.clone();
        let ticket_name = ticket.name.clone();
        let repos: Vec<RepoRoot> = ticket
            .repos
            .iter()
            .filter(|repo| repo.kind == RepoKind::Worktree)
            .map(|repo| RepoRoot { name: repo.name.clone(), dir: repo.dir.clone() })
            .collect();
        if repos.is_empty() {
            return;
        }
        let branches: Vec<String> = repos.iter().map(|r| self.statuses.get(&r.dir).and_then(|s| s.branch.clone()).unwrap_or_default()).collect();
        cx.spawn_in(window, async move |this, cx| {
            let with_bases: Vec<(RepoRoot, String)> = cx
                .background_spawn(async move {
                    repos.into_iter().map(|repo| {
                        let base = api::ticket_base_branch(&root, &ticket_name, &repo.name, &repo.dir);
                        (repo, base)
                    }).collect()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let rows = with_bases.iter().zip(&branches).map(|((repo, base), branch)| (repo.name.clone(), format!("{branch} ← {base}"))).collect();
                let dialog = cx.new(|_| UpdateDialog::from_base(rows));
                this.dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &UpdateEvent, window, cx| {
                    let UpdateEvent::Run(method) = event;
                    window.close_dialog(cx);
                    this.update_from_base(with_bases.clone(), *method, window, cx);
                }));
                window.open_dialog(cx, move |d, _, _| {
                    crate::ui::dialog(d).title("Update from base branch").w(px(440.)).overlay_closable(false).on_ok(|_, _, _| false).child(dialog.clone())
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn update_from_base(&mut self, repos: Vec<(RepoRoot, String)>, method: UpdateMethod, window: &mut Window, cx: &mut Context<Self>) {
        let rebase = method == UpdateMethod::Rebase;
        let what = if repos.len() == 1 { repos[0].0.name.clone() } else { format!("{} repos", repos.len()) };
        self.run_git_job(
            format!("Updating {what} from the base branch…"),
            "Update from base".into(),
            move || repos.into_iter().map(|(repo, base)| (api::git_update_from_base(&repo.dir, &base, rebase), repo)).map(|(r, repo)| (repo, r)).collect(),
            |_, _, _, _| {},
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{badge, news};
    use crate::theme;
    use tandom_core::api::{Forge, PrState, PullChecks, PullRequest};

    fn pr(number: u64, state: PrState, checks: PullChecks) -> PullRequest {
        PullRequest { forge: Forge::GitHub, number, title: String::new(), url: String::new(), base: "main".into(), state, checks, review: None }
    }

    #[test]
    fn only_what_the_user_waits_for_is_news() {
        let open = |checks| pr(1, PrState::Open, checks);
        assert_eq!(news(&open(PullChecks::Pending), &open(PullChecks::Failing)), Some("has a failing check"));
        assert_eq!(news(&open(PullChecks::Pending), &open(PullChecks::Passing)), Some("passes its checks"));
        assert_eq!(news(&open(PullChecks::Failing), &open(PullChecks::Pending)), None);
        assert_eq!(news(&open(PullChecks::Failing), &pr(1, PrState::Merged, PullChecks::Failing)), Some("was merged"));
        assert_eq!(news(&pr(1, PrState::Merged, PullChecks::None), &pr(2, PrState::Open, PullChecks::Failing)), None);
    }

    #[test]
    fn the_badge_shows_the_worst_and_merged_only_when_all_are() {
        let one = vec![("api".to_string(), pr(12, PrState::Open, PullChecks::Passing))];
        assert_eq!(badge(&one).unwrap().0, "#12");
        let two = vec![("api".to_string(), pr(12, PrState::Open, PullChecks::Passing)), ("web".to_string(), pr(3, PrState::Open, PullChecks::Failing))];
        assert_eq!(badge(&two).unwrap(), ("2 PRs".to_string(), theme::red_text()));
        let merged = vec![("api".to_string(), pr(1, PrState::Merged, PullChecks::None)), ("web".to_string(), pr(2, PrState::Merged, PullChecks::None))];
        assert_eq!(badge(&merged).unwrap().0, "merged");
        let mixed = vec![("api".to_string(), pr(1, PrState::Merged, PullChecks::None)), ("web".to_string(), pr(2, PrState::Closed, PullChecks::None))];
        assert_eq!(badge(&mixed).unwrap().0, "closed");
        assert_eq!(badge(&[]), None);
    }
}
