//! A ticket's pull requests (merge requests on GitLab) and its way out: the chip next to the VCS
//! widget with their state, its menu, Create pull request…, Update from base branch… and the
//! ticket's page in the issue tracker.
//!
//! The state of a branch's pull request is asked of `gh` / `glab` after its git state was read,
//! at most every [`PULL_POLL`] per checkout (sooner when the branch changed), so the ticket menu
//! shows it for every ticket too.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, PrState, PullChecks, PullRequest, PullReview, RepoKind, Ticket, UpdateMethod};

use super::cards::{CardAction, Tone};
use super::{Menu, Shell};
use crate::file_tree::RepoRoot;
use crate::pull_dialog::{PullDialog, PullEvent};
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
                        Ok(pr) => pr,
                        Err(_) => this.pulls.entries.get(&dir).filter(|e| e.branch == branch).and_then(|e| e.pr.clone()),
                    };
                    this.pulls.entries.insert(dir, PullEntry { branch, pr, at: Instant::now() });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Another account may see other pull requests: asks about all the known ones again.
    pub(super) fn git_account_changed(&mut self, cx: &mut Context<Self>) {
        let dirs = self.pulls.entries.keys().cloned().collect();
        self.refresh_pulls(dirs, true, cx);
    }

    /// The pull requests of the branches `ticket`'s own checkouts are on now, by repo name.
    fn ticket_pulls(&self, ticket: &Ticket) -> Vec<(String, PullRequest)> {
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

    /// For a row of the ticket menu: the ticket's pull requests in a word, in their colour.
    pub(super) fn ticket_pull_badge(&self, ticket: &Ticket) -> Option<(String, Hsla)> {
        badge(&self.ticket_pulls(ticket))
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
        let (label, color) = badge(&pulls)?;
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
                        .gap(px(5.))
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(theme::radius())
                        .cursor_pointer()
                        // Not over its own menu.
                        .when(!open, |chip| chip.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
                        .child(ui::glyph(assets::ICON_PULL_REQUEST, px(14.), color))
                        .child(div().text_color(color).child(label))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Pulls, window, cx))),
                )
                .when(open, |anchor| anchor.child(self.render_pulls_menu(pulls, cx))),
        )
    }

    fn render_pulls_menu(&self, pulls: Vec<(String, PullRequest)>, cx: &mut Context<Self>) -> impl IntoElement {
        let (anchor, surface) = self.menu_surface(px(360.), cx);
        let rows = pulls.into_iter().enumerate().map(|(ix, (repo, pr))| {
            let url = pr.url.clone();
            ui::menu_row(ui::eid("pull-item", ix), false)
                .h_auto()
                .py(px(5.))
                .items_start()
                .child(div().pt(px(5.)).child(ui::dot(pull_color(&pr))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().truncate().child(format!("{repo} {} {}", pr.reference(), pr.title)))
                        .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(format!("{} → {}", pr.status_line(), pr.base))),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = None;
                    if let Some(dir) = this.active.clone() {
                        this.open_link(&dir, &url, window, cx);
                    }
                    cx.notify();
                }))
        });
        anchor.child(
            deferred(ui::pop_in(
                "pulls-menu",
                surface
                    .child(ui::menu_title("Pull requests"))
                    .children(rows)
                    .child(ui::menu_separator())
                    .child(
                        ui::menu_row("pull-create", false)
                            .child("Create pull request…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_create_pull(window, cx))),
                    )
                    .child(ui::menu_row("pull-refresh", false).child("Refresh").on_click(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        let dirs = this.own_repos().into_iter().map(|r| r.dir).collect();
                        this.refresh_pulls(dirs, true, cx);
                        cx.notify();
                    }))),
            ))
            .with_priority(1),
        )
    }

    // ----- Create pull request ---------------------------------------------------------------------

    /// The Create pull request dialog for the active ticket's own checkouts, each into the branch
    /// it started from.
    pub(super) fn open_create_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let (Some((_, ws)), Some(ticket)) = (self.active_workspace(), self.active_ticket()) else {
            return;
        };
        let root = ws.tickets_root.clone();
        let ticket_name = ticket.name.clone();
        let issue = self.active_issue().map(|(_, link)| link);
        let repos = self.own_repos();
        if repos.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let name = ticket_name.clone();
            let with_bases: Vec<(RepoRoot, String)> = cx
                .background_spawn(async move {
                    repos.into_iter().map(|repo| {
                        let base = api::ticket_base_branch(&root, &name, &repo.name, &repo.dir);
                        (repo, base)
                    }).collect()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let dialog = cx.new(|cx| PullDialog::new(ticket_name.clone(), issue, with_bases, window, cx));
                this.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &PullEvent, window, cx| {
                    let PullEvent::Created(created) = event;
                    this.pulls_created(created, window, cx);
                }));
                let title = format!("Create pull request · {ticket_name}");
                window.open_dialog(cx, move |d, _, _| d.text_size(theme::font_size()).title(SharedString::from(title.clone())).w(px(560.)).overlay_closable(false).child(dialog.clone()));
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
            self.push_card(about.as_deref(), title, &pr.title, Tone::Info, Some(CardAction::OpenUrl(pr.url.clone())), cx);
        }
        // The branches were pushed.
        self.refresh_git(window, cx);
        cx.notify();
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
                    d.text_size(theme::font_size()).title("Update from base branch").w(px(480.)).overlay_closable(false).on_ok(|_, _, _| false).child(dialog.clone())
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
    use super::badge;
    use crate::theme;
    use tandom_core::api::{Forge, PrState, PullChecks, PullRequest};

    fn pr(number: u64, state: PrState, checks: PullChecks) -> PullRequest {
        PullRequest { forge: Forge::GitHub, number, title: String::new(), url: String::new(), base: "main".into(), state, checks, review: None }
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
