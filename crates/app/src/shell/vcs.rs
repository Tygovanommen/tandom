//! The PhpStorm-style git workflow of the window: the branches popup of the title bar and what
//! its entries do, Update Project, Push, the Commit tool window's commit and rollback, and the
//! diff tabs. Git runs on the background executor, one action at a time (`git_running`), and
//! every action ends in a notification card and a fresh read of the git state.

use std::path::Path;

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use tandom_core::api::{self, FileChange, GitError, GitErrorKind, GitPrefs, UpdateMethod};

use super::cards::Tone;
use super::git_menu::GitOp;
use super::{ahead_of, Menu, Shell};
use crate::symbols::Leads;
use crate::theme::px;
use crate::branch_dialog::BranchMode;
use crate::branch_popup::{BranchPopup, BranchPopupEvent, TreeState, VcsAction};
use crate::commit_panel::CommitRequest;
use crate::diff_view::{DiffSource, DiffView, DiffViewEvent};
use crate::editor_pane::TabIcon;
use crate::history_view::{HistoryView, HistoryViewEvent};
use crate::file_tree::RepoRoot;
use crate::vcs_dialogs::{CompareDialog, CompareEvent, PushDialog, PushEvent, UpdateDialog, UpdateEvent};
use crate::{assets, theme, ui};

/// What the git workflow keeps in the shell.
#[derive(Default)]
pub(super) struct VcsState {
    /// The branches popup while it is open.
    pub branch_popup: Option<Entity<BranchPopup>>,
    /// Which nodes of the popup's branch tree are open, kept between openings.
    tree_state: TreeState,
    _popup_subscription: Option<Subscription>,
    _dialog_subscription: Option<Subscription>,
    /// The Conflicts dialog while it is open (`shell/conflicts.rs`).
    pub conflicts: Option<WeakEntity<crate::conflicts_dialog::ConflictsDialog>>,
    pub _conflicts_subscription: Option<Subscription>,
}

/// One repo's answer to a git job.
type JobResult = Vec<(RepoRoot, Result<String, GitError>)>;

impl Shell {
    // ----- title bar data --------------------------------------------------------------------

    /// The branch of the ticket for the title bar: the branch when all repos agree, else
    /// "N branches". `None` until git was read.
    pub(super) fn vcs_branch_label(&self) -> Option<String> {
        let mut branches: Vec<String> = Vec::new();
        for repo in self.active_repos() {
            let status = self.statuses.get(&repo.dir)?;
            if status.error.is_some() {
                continue;
            }
            let branch = status.branch.clone().unwrap_or_else(|| "detached".into());
            if !branches.contains(&branch) {
                branches.push(branch);
            }
        }
        match branches.len() {
            0 => None,
            1 => branches.pop(),
            n => Some(format!("{n} branches")),
        }
    }

    /// Commits to pull and to push over the ticket's repos, as last fetched.
    pub(super) fn vcs_counts(&self) -> (u32, u32) {
        self.active_repos()
            .iter()
            .filter_map(|repo| self.statuses.get(&repo.dir))
            .filter(|s| s.error.is_none())
            .fold((0, 0), |(incoming, outgoing), s| (incoming + s.behind, outgoing + ahead_of(s)))
    }

    // ----- branches popup ----------------------------------------------------------------------

    pub(super) fn toggle_branch_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_menu(Menu::Branches, window, cx);
        if self.menu != Some(Menu::Branches) {
            self.vcs.branch_popup = None;
            return;
        }
        let repos = self.active_repos();
        let shortcuts = ["git-update", "git-commit", "git-push"].map(|id| crate::keys::hint(id, cx).to_string());
        let tree_state = self.vcs.tree_state.clone();
        let popup = cx.new(|cx| BranchPopup::new(repos, shortcuts, tree_state, window, cx));
        self.vcs._popup_subscription = Some(cx.subscribe_in(&popup, window, |this, popup, event: &BranchPopupEvent, window, cx| {
            // As in PhpStorm, Fetch keeps the popup open and shows the branches again after it.
            if let BranchPopupEvent::Action(VcsAction::Fetch) = event {
                this.fetch_from_popup(popup.clone(), window, cx);
                return;
            }
            this.close_branch_popup(window, cx);
            if let BranchPopupEvent::Action(action) = event {
                this.run_vcs_action(action.clone(), window, cx);
            }
        }));
        popup.update(cx, |popup, cx| popup.focus(window, cx));
        self.vcs.branch_popup = Some(popup);
        self.refresh_git(window, cx);
    }

    fn fetch_from_popup(&mut self, popup: Entity<BranchPopup>, window: &mut Window, cx: &mut Context<Self>) {
        let repos = self.active_repos();
        let what = if repos.len() == 1 { repos[0].name.clone() } else { format!("{} repos", repos.len()) };
        // `run_git_job` closes menus; this one stays.
        let menu = self.menu;
        let started = self.run_git_job(
            format!("Fetching {what}…"),
            "Fetch".into(),
            move || {
                let results = tandom_core::parallel::map(&repos, |repo| api::git_fetch(&repo.dir));
                repos.into_iter().zip(results).collect()
            },
            |this, _, _, cx| {
                if let Some(popup) = this.vcs.branch_popup.clone() {
                    popup.update(cx, |popup, cx| popup.reload(cx));
                }
            },
            window,
            cx,
        );
        self.menu = menu;
        if started {
            popup.update(cx, |popup, cx| popup.set_fetching(cx));
        }
        cx.notify();
    }

    fn close_branch_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu == Some(Menu::Branches) {
            self.menu = None;
        }
        self.vcs.branch_popup = None;
        self.focus_editor(window, cx);
        cx.notify();
    }

    /// Runs what was chosen in the branches popup.
    pub(super) fn run_vcs_action(&mut self, action: VcsAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            VcsAction::UpdateProject => self.open_update_project(window, cx),
            VcsAction::Commit => self.show_commit_view(window, cx),
            VcsAction::Push => self.open_push_dialog(window, cx),
            VcsAction::PushBranch { repo, branch } => self.open_push_dialog_for(vec![repo], Some(branch), window, cx),
            VcsAction::Fetch => {
                let repos = self.active_repos();
                self.run_git(GitOp::Fetch, repos, window, cx);
            }
            VcsAction::CheckoutRevision => {
                let repos = self.active_repos();
                self.open_branch_dialog_for(repos, BranchMode::Revision, None, window, cx);
            }
            VcsAction::Rename { repo, branch } => self.open_branch_dialog_for(vec![repo], BranchMode::Rename, Some(branch), window, cx),
            VcsAction::CheckoutAndRebase { repo, branch } => {
                let job_repo = repo.clone();
                self.run_git_job(format!("Checking out {branch} and rebasing it…"), "Checkout and Rebase".into(), move || {
                    let result = api::git_checkout_and_rebase(&job_repo.dir, &branch);
                    vec![(job_repo, result)]
                }, |_, _, _, _| {}, window, cx);
            }
            VcsAction::UpdateBranch { repo, branch } => {
                let job_repo = repo.clone();
                self.run_git_job(format!("Updating {branch}…"), "Update".into(), move || {
                    let result = api::git_update_branch(&job_repo.dir, &branch);
                    vec![(job_repo, result)]
                }, |_, _, _, _| {}, window, cx);
            }
            VcsAction::PullInto { repo, branch, rebase } => {
                let job_repo = repo.clone();
                let (doing, title) = if rebase { ("Pulling with rebase", "Pull Using Rebase") } else { ("Pulling with merge", "Pull Using Merge") };
                self.run_git_job(format!("{doing} from {branch}…"), title.into(), move || {
                    let result = api::git_pull_into_current(&job_repo.dir, &branch, rebase);
                    vec![(job_repo, result)]
                }, |_, _, _, _| {}, window, cx);
            }
            VcsAction::DiffWithWorkingTree { repo, branch } => self.open_compare(repo, branch, true, window, cx),
            VcsAction::NewBranch => {
                let repos = self.active_repos();
                self.open_branch_dialog_for(repos, BranchMode::New, None, window, cx);
            }
            VcsAction::NewBranchFrom { repo, start } => self.open_branch_dialog_for(vec![repo], BranchMode::New, Some(start), window, cx),
            VcsAction::Checkout { repo, branch } => {
                let job_repo = repo.clone();
                self.run_git_job(format!("Checking out {branch}…"), "Checkout".into(), move || {
                    let result = checkout(&job_repo.dir, &branch);
                    vec![(job_repo, result)]
                }, |_, _, _, _| {}, window, cx);
            }
            VcsAction::Merge { repo, branch } => {
                let job_repo = repo.clone();
                self.run_git_job(format!("Merging {branch}…"), "Merge".into(), move || {
                    let result = api::git_merge(&job_repo.dir, &branch);
                    vec![(job_repo, result)]
                }, |_, _, _, _| {}, window, cx);
            }
            VcsAction::Rebase { repo, branch } => {
                let job_repo = repo.clone();
                self.run_git_job(format!("Rebasing onto {branch}…"), "Rebase".into(), move || {
                    let result = api::git_rebase_onto(&job_repo.dir, &branch);
                    vec![(job_repo, result)]
                }, |_, _, _, _| {}, window, cx);
            }
            VcsAction::Compare { repo, branch } => self.open_compare(repo, branch, false, window, cx),
            VcsAction::Delete { repo, branch } => self.confirm_delete_branch(repo, branch, window, cx),
        }
    }

    // ----- jobs ----------------------------------------------------------------------------------

    /// Runs `job` (git calls for one or more repos) in the background as the one git action of
    /// the moment, then reports each repo's answer in a card, calls `then` and reads the git
    /// state again. Returns false when another git action is still running.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_git_job(
        &mut self,
        doing: String,
        title: String,
        job: impl FnOnce() -> JobResult + Send + 'static,
        then: impl FnOnce(&mut Shell, &JobResult, &mut Window, &mut Context<Shell>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.menu = None;
        self.save_open_files(cx);
        let Some(ticket_dir) = self.active.clone() else {
            return false;
        };
        if let Some(running) = &self.git_running {
            let text = format!("{running} Wait for it to finish.");
            self.push_card(Some(&ticket_dir), "Git is busy", &text, Tone::Info, None, cx);
            return false;
        }
        self.git_running = Some(doing.into());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let results = cx.background_spawn(async move { job() }).await;
            this.update_in(cx, |this, window, cx| {
                this.git_running = None;
                let multi = results.len() > 1;
                let mut done = Vec::new();
                for (repo, result) in &results {
                    match result {
                        Ok(message) if multi => done.push(format!("{}: {message}", repo.name)),
                        Ok(message) => done.push(message.clone()),
                        Err(error) if error.kind == GitErrorKind::Conflict => {
                            this.conflict_card(&title, repo, error, cx);
                        }
                        Err(error) => {
                            this.push_card(Some(&ticket_dir), format!("{title} failed · {}", repo.name), &error.message, Tone::Error, None, cx);
                        }
                    }
                }
                if !done.is_empty() {
                    let heading = if multi { format!("{title} · all repos") } else { format!("{title} · {}", results[0].0.name) };
                    this.push_card(Some(&ticket_dir), heading, &done.join("  ·  "), Tone::Info, None, cx);
                }
                then(this, &results, window, cx);
                this.conflicts_after_job(&results, window, cx);
                this.refresh_files_of(&ticket_dir, window, cx);
                this.refresh_git(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    // ----- Update Project, Push ------------------------------------------------------------------

    /// Update Project (Cmd+T) for every repo of the ticket: fetch and fast-forward right away.
    /// Only repos whose branch and remote both have new commits need a merge or a rebase; for
    /// those (and only then) the Update dialog asks which, with the last choice preselected.
    pub(super) fn open_update_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let repos = self.active_repos();
        if repos.is_empty() {
            return;
        }
        let what = if repos.len() == 1 { repos[0].name.clone() } else { format!("{} repos", repos.len()) };
        let diverged: std::sync::Arc<std::sync::Mutex<Vec<RepoRoot>>> = Default::default();
        let found = diverged.clone();
        self.run_git_job(
            format!("Updating {what}…"),
            "Update Project".into(),
            move || {
                let mut results = Vec::new();
                for repo in repos {
                    match api::git_update_fast_forward(&repo.dir) {
                        Err(error) if error.kind == GitErrorKind::CannotFastForward => found.lock().unwrap().push(repo),
                        result => results.push((repo, result)),
                    }
                }
                results
            },
            move |this, _, window, cx| {
                let diverged = std::mem::take(&mut *diverged.lock().unwrap());
                if !diverged.is_empty() {
                    this.ask_update_method(diverged, window, cx);
                }
            },
            window,
            cx,
        );
    }

    /// The Update dialog for repos that can not be fast-forwarded: merge or rebase.
    fn ask_update_method(&mut self, repos: Vec<RepoRoot>, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<(String, String)> = repos
            .iter()
            .map(|r| (r.name.clone(), self.statuses.get(&r.dir).and_then(|s| s.branch.clone()).unwrap_or_default()))
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let prefs = cx.background_spawn(async { GitPrefs::load() }).await;
            this.update_in(cx, |this, window, cx| {
                let dialog = cx.new(|_| UpdateDialog::new(names, prefs.update_method));
                this.vcs._dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &UpdateEvent, window, cx| {
                    let UpdateEvent::Run(method) = event;
                    window.close_dialog(cx);
                    this.update_project(repos.clone(), *method, window, cx);
                }));
                window.open_dialog(cx, move |d, _, _| {
                    crate::ui::dialog(d).title("Update Project").w(px(460.)).overlay_closable(false).on_ok(|_, _, _| false).child(dialog.clone())
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn update_project(&mut self, repos: Vec<RepoRoot>, method: UpdateMethod, window: &mut Window, cx: &mut Context<Self>) {
        // Remember the choice for next time.
        cx.background_spawn(async move {
            let mut prefs = GitPrefs::load();
            prefs.update_method = method;
            let _ = prefs.save();
        })
        .detach();
        let what = if repos.len() == 1 { repos[0].name.clone() } else { format!("{} repos", repos.len()) };
        self.run_git_job(
            format!("Updating {what}…"),
            "Update Project".into(),
            move || {
                let results = tandom_core::parallel::map(&repos, |repo| api::git_update(&repo.dir, method));
                repos.into_iter().zip(results).collect()
            },
            |_, _, _, _| {},
            window,
            cx,
        );
    }

    /// The Push dialog: per repo what would be pushed where; Push pushes the repos that have
    /// something to push.
    pub(super) fn open_push_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repos = self.active_repos();
        self.open_push_dialog_for(repos, None, window, cx);
    }

    /// The Push dialog for the current branch of `repos`, or for local branch `branch`.
    fn open_push_dialog_for(&mut self, repos: Vec<RepoRoot>, branch: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if repos.is_empty() {
            return;
        }
        let dialog = cx.new(|cx| PushDialog::new(repos, branch.clone(), cx));
        self.vcs._dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &PushEvent, window, cx| {
            let PushEvent::Run(repos) = event;
            window.close_dialog(cx);
            match branch.clone() {
                None => this.run_git(GitOp::Push, repos.clone(), window, cx),
                Some(branch) => {
                    let repos = repos.clone();
                    this.run_git_job(format!("Pushing {branch}…"), "Push".into(), move || {
                        repos.into_iter().map(|repo| (api::git_push_branch(&repo.dir, &branch), repo)).map(|(r, repo)| (repo, r)).collect()
                    }, |_, _, _, _| {}, window, cx);
                }
            }
        }));
        window.open_dialog(cx, move |d, _, _| crate::ui::dialog(d).title("Push commits").w(px(620.)).on_ok(|_, _, _| false).child(dialog.clone()));
        cx.notify();
    }

    // ----- Commit tool window ----------------------------------------------------------------------

    /// Cmd+K: the Commit view of the left panel, with the cursor in the message.
    pub(super) fn show_commit_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        // The Commit view lives in the left panel, which agentic mode does not show.
        self.leave_agentic_mode(window, cx);
        if self.state.files_collapsed {
            self.state.files_collapsed = false;
            self.save_state(cx);
        }
        if let Some(view) = self.active_view() {
            view.files.update(cx, |files, cx| files.show_commit(window, cx));
        }
        self.refresh_git(window, cx);
        cx.notify();
    }

    /// A notification about a generated commit message was clicked: show its ticket with the
    /// Commit view.
    pub fn show_ticket_commit(&mut self, dir: &Path, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        if self.find_ticket(dir).is_none() {
            return;
        }
        if self.active.as_deref() != Some(dir) {
            self.activate(dir.to_path_buf(), window, cx);
        }
        self.show_commit_view(window, cx);
    }

    /// Claude finished writing a commit message (the sparkles button). It can take a while, so
    /// when the user is not looking at that Commit view they are told, as for a Claude session:
    /// a card while the window is active, Tandom's desktop notification while it is not.
    pub(super) fn commit_message_generated(
        &mut self,
        dir: &Path,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_front = window.is_window_active();
        let watched = in_front
            && self.active.as_deref() == Some(dir)
            && !self.state.files_collapsed
            && self.views.get(dir).is_some_and(|view| view.files.read(cx).showing_commit());
        if watched {
            return;
        }
        let Some((ws_ix, ticket)) = self.find_ticket(dir) else {
            return;
        };
        let place = format!("{} · {}", self.workspaces[ws_ix].name, ticket.name);
        let (title, body, tone) = match &result {
            Ok(()) => ("Commit message ready", place, Tone::Info),
            Err(error) => ("Commit message failed", format!("{place}: {}", error.trim()), Tone::Error),
        };
        if self.state.ui.notify_in_app && in_front {
            self.push_card(Some(dir), title, &body, tone, Some(super::cards::CardAction::Commit), cx);
        }
        if self.state.ui.notify_native && (!in_front || !self.state.ui.notify_in_app) {
            let notice = crate::notifications::Notice {
                badge: self.badge_for(dir),
                title: title.into(),
                body: body.into(),
                target: crate::notifications::Target { dir: dir.to_path_buf(), place: crate::notifications::Place::Commit },
                sticky: result.is_err(),
            };
            let display = window.display(cx).map(|display| display.id());
            crate::notifications::show(notice, display, cx);
        }
        cx.notify();
    }

    /// Commit (and push) from the Commit view.
    pub(super) fn commit_from_panel(&mut self, request: CommitRequest, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ticket_dir) = self.active.clone() else {
            return;
        };
        self.save_open_files(cx);
        // The commit takes what is on disk: say so when editor tabs of these repos could not be saved.
        let unsaved = self
            .active_view()
            .map(|view| {
                view.editor.read(cx).unsaved(cx).iter().filter(|(path, _)| request.repos.iter().any(|(r, _, _)| path.starts_with(&r.dir))).count()
            })
            .unwrap_or(0);
        if unsaved > 0 {
            let text = format!("{unsaved} open file(s) have unsaved changes; the commit takes the files as they are on disk.");
            self.push_card(Some(&ticket_dir), "Unsaved files", &text, Tone::Info, None, cx);
        }
        let CommitRequest { repos, message, amend, push } = request;
        let committed_dir = ticket_dir.clone();
        let started = self.run_git_job(
            if amend { "Amending…".into() } else { "Committing…".into() },
            if amend { "Amend".into() } else { "Commit".into() },
            move || {
                repos
                    .into_iter()
                    .map(|(repo, paths, partial)| {
                        let result = api::git_commit_partial(&repo.dir, &paths, &partial, &message, amend);
                        (repo, result)
                    })
                    .collect()
            },
            move |this, results, window, cx| {
                let failed: Vec<String> =
                    results.iter().filter_map(|(repo, r)| r.as_ref().err().map(|e| format!("{}: {}", repo.name, e.message))).collect();
                let result = if failed.is_empty() { Ok(()) } else { Err(failed.join("\n")) };
                if let Some(view) = this.views.get(&committed_dir) {
                    view.files.update(cx, |files, cx| files.commit_finished(result, window, cx));
                }
                let committed: Vec<RepoRoot> = results.iter().filter(|(_, r)| r.is_ok()).map(|(repo, _)| repo.clone()).collect();
                if push && !committed.is_empty() {
                    this.run_git(GitOp::Push, committed, window, cx);
                }
            },
            window,
            cx,
        );
        if !started {
            if let Some(view) = self.views.get(&ticket_dir) {
                view.files.update(cx, |files, cx| files.commit_finished(Err("Another git action is running; try again when it is done.".into()), window, cx));
            }
        }
    }

    /// Rollback, after asking with the file names in front of the user. New files are deleted.
    pub(super) fn request_rollback(&mut self, files: Vec<(RepoRoot, Vec<FileChange>)>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let files: Vec<(RepoRoot, Vec<FileChange>)> = files.into_iter().filter(|(_, f)| !f.is_empty()).collect();
        if files.is_empty() {
            return;
        }
        let count: usize = files.iter().map(|(_, f)| f.len()).sum();
        let multi = files.len() > 1;
        let lines: Vec<(String, bool)> = files
            .iter()
            .flat_map(|(repo, list)| {
                list.iter().map(move |f| {
                    let new = f.kind == "?" || f.kind == "A";
                    (if multi { format!("{}/{}", repo.name, f.path) } else { f.path.clone() }, new)
                })
            })
            .collect();
        let deletes = lines.iter().filter(|(_, new)| *new).count();
        let view = cx.entity();
        let title = if count == 1 { "Rollback Changes".to_string() } else { format!("Rollback {count} Files") };
        window.open_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let files = files.clone();
            let rows = lines.iter().map(|(path, new)| {
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
                ui::box_row()
                    .child(ui::file_icon(crate::file_icons::for_file(name)))
                    .child(div().flex_none().text_color(if *new { theme::green_text() } else { theme::blue_text() }).child(name.to_string()))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::font_small()).text_color(theme::muted()).child(dir.replace('/', " / ")))
                    .child(if *new { ui::menu_hint("New file, will be deleted").text_color(theme::red_text()) } else { ui::menu_hint("Goes back") })
                    .into_any_element()
            });
            let text = if deletes > 0 {
                "Your changes to these files are lost: they go back to the last commit. New files are deleted. This can not be undone."
            } else {
                "Your changes to these files are lost: they go back to the last commit. This can not be undone."
            };
            crate::ui::dialog(dialog).title(SharedString::from(title.clone())).w(px(620.)).overlay_closable(false).child(
                ui::dialog_body()
                    .child(div().text_color(theme::text_soft()).child(text))
                    .child(
                        div()
                            .id("rollback-files")
                            .max_h(px(260.))
                            .overflow_y_scroll()
                            .child(ui::rows_box(rows)),
                    )
                    .child(
                        ui::dialog_footer(ui::cancel_button("rollback-cancel", "Cancel", false))
                            .child(ui::button("rollback-confirm", "Rollback", ui::ButtonKind::Danger, false).on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let files = files.clone();
                                view.update(cx, |this, cx| {
                                    this.run_git_job(
                                        "Rolling back…".into(),
                                        "Rollback".into(),
                                        move || {
                                            files
                                                .into_iter()
                                                .map(|(repo, list)| {
                                                    let paths: Vec<String> = list.into_iter().map(|f| f.path).collect();
                                                    let result = api::git_rollback(&repo.dir, &paths);
                                                    (repo, result)
                                                })
                                                .collect()
                                        },
                                        |_, _, _, _| {},
                                        window,
                                        cx,
                                    );
                                });
                            })),
                    ),
            )
        });
        cx.notify();
    }

    // ----- diffs -------------------------------------------------------------------------------------

    /// Opens (or shows) the diff tab of `source` in the active ticket's editor.
    pub(super) fn open_diff(&mut self, source: DiffSource, window: &mut Window, cx: &mut Context<Self>) {
        self.open_diff_focused(source, true, window, cx);
    }

    /// [`Self::open_diff`]; with `take_focus` false the keyboard focus stays where it is.
    fn open_diff_focused(&mut self, source: DiffSource, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        let key = source.key();
        if let Some(existing) = editor.read(cx).view::<DiffView>(&key) {
            existing.update(cx, |diff, cx| diff.reload(cx));
            editor.update(cx, |editor, cx| editor.show_view(&key, take_focus, window, cx));
            cx.notify();
            return;
        }
        let diff = cx.new(|cx| DiffView::new(source, cx));
        cx.subscribe_in(&diff, window, |this, _, event: &DiffViewEvent, window, cx| match event {
            DiffViewEvent::OpenFile(path, line) => {
                if let Some(view) = this.active_view() {
                    let at = line.map(|line| (line, 1));
                    view.editor.update(cx, |editor, cx| editor.open(path.clone(), at, true, window, cx));
                }
            }
            DiffViewEvent::Symbol(symbol, leads) => {
                let to = match leads {
                    Leads::To(path, at) => Some((path.clone(), *at)),
                    Leads::ToList => None,
                };
                this.follow_symbol(symbol, to, window, cx);
            }
            DiffViewEvent::Changed => {
                this.refresh_git(window, cx);
                this.refresh_active_files(window, cx);
            }
            DiffViewEvent::Rollback(source) => {
                let file = this.statuses.get(&source.repo.dir).and_then(|s| s.files.iter().find(|f| f.path == source.path).cloned());
                match file {
                    Some(file) => this.request_rollback(vec![(source.repo.clone(), vec![file])], window, cx),
                    None => {
                        let about = this.active.clone();
                        this.push_card(about.as_deref(), "Rollback", &format!("{} has no local changes.", source.path), Tone::Info, None, cx);
                    }
                }
            }
        })
        .detach();
        let focus = diff.read(cx).focus_handle();
        editor.update(cx, |editor, cx| {
            editor.open_view_focused(key, TabIcon::Glyph(assets::ICON_DIFF), diff, |diff, _| diff.title(), Some(focus), take_focus, window, cx)
        });
        cx.notify();
    }

    /// The repo of the worktree `dir` is in that holds `path`, and the path inside it.
    pub(crate) fn repo_of(&self, dir: &Path, path: &Path) -> Option<(RepoRoot, String)> {
        let worktree = crate::app_tools::pick_view(self.views.keys().map(|key| (key, key)), dir)?;
        let (_, ticket) = self.find_ticket(worktree)?;
        // the deepest, as a repo can sit inside the ticket folder of another
        Self::repo_roots(ticket)
            .into_iter()
            .filter_map(|repo| {
                let rest = path.strip_prefix(&repo.dir).ok()?.to_string_lossy().replace('\\', "/");
                Some((repo, rest))
            })
            .filter(|(_, rest)| !rest.is_empty())
            .max_by_key(|(repo, _)| repo.dir.components().count())
    }

    /// An agent shows the user the local changes of a file (`diff_open`), without the keyboard
    /// focus. Only in the worktree on screen: false when `dir` is in another one.
    pub(crate) fn show_change_for_agent(&mut self, dir: &Path, repo: RepoRoot, path: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.active.as_deref().is_some_and(|active| crate::app_tools::owns(active, dir)) {
            return false;
        }
        if self.state.agentic_mode {
            self.agentic_review = true;
        }
        self.open_diff_focused(DiffSource::local(repo, path), false, window, cx);
        true
    }

    /// A file in the Changes card under one of Claude's answers: the local changes of `path` (a
    /// full path in one of the repos of ticket `dir`). In agentic mode the editor then shows next
    /// to the conversation.
    pub(super) fn show_claude_change(&mut self, dir: &Path, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.active.as_deref() != Some(dir) {
            return;
        }
        let Some((repo, rest)) = self.repo_of(dir, path) else {
            let about = self.active.clone();
            let text = format!("{} is not in one of this worktree's repos.", path.display());
            self.push_card(about.as_deref(), "Changes", &text, Tone::Info, None, cx);
            return;
        };
        if self.state.agentic_mode {
            self.agentic_review = true;
        }
        self.open_diff(DiffSource::local(repo, rest), window, cx);
    }

    /// The local changes of a changed file (Commit view, Show changes).
    pub(super) fn open_change(&mut self, repo: RepoRoot, file: FileChange, window: &mut Window, cx: &mut Context<Self>) {
        if file.path.ends_with('/') {
            // Only a clone in the checkout, or a folder with too many new files to list them.
            let about = self.active.clone();
            let text = format!("{} is listed as one folder: it has very many new files or is a git repository of its own. Open its files from the Files view.", file.path);
            self.push_card(about.as_deref(), "Diff", &text, Tone::Info, None, cx);
            return;
        }
        if file.kind == "U" {
            // a conflict: the merge window when both sides have it, else the Conflicts dialog
            let mergeable = self
                .statuses
                .get(&repo.dir)
                .and_then(|s| s.in_progress.as_ref())
                .and_then(|s| s.files.iter().find(|f| f.path == file.path))
                .is_none_or(|f| f.mergeable());
            if mergeable {
                self.open_merge(repo, file.path, window, cx);
            } else {
                self.open_conflicts(window, cx);
            }
            return;
        }
        if self.state.agentic_mode {
            self.agentic_review = true;
        }
        self.open_diff(DiffSource::local(repo, file.path), window, cx);
    }

    /// Reads the diff tabs of a ticket again (after a save, a commit, a pull).
    pub(super) fn reload_diffs(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let Some(editor) = self.views.get(dir).map(|view| view.editor.clone()) else {
            return;
        };
        let diffs: Vec<Entity<DiffView>> = editor.read(cx).view_keys().iter().filter_map(|key| editor.read(cx).view::<DiffView>(key)).collect();
        for diff in diffs {
            diff.update(cx, |diff, cx| diff.reload(cx));
        }
        self.reload_histories(dir, cx);
    }

    /// Reads the Local History tabs of a ticket again (a save or another program made a version).
    pub(super) fn reload_histories(&mut self, dir: &Path, cx: &mut Context<Self>) {
        self.recheck(dir, cx);
        let Some(editor) = self.views.get(dir).map(|view| view.editor.clone()) else {
            return;
        };
        let histories: Vec<Entity<HistoryView>> = editor.read(cx).view_keys().iter().filter_map(|key| editor.read(cx).view::<HistoryView>(key)).collect();
        for history in histories {
            history.update(cx, |history, cx| history.reload(cx));
        }
    }

    /// "Local History" of a file (the tree's and a tab's menu): its earlier versions in a tab,
    /// each compared with the file as it is now.
    pub(super) fn open_local_history(&mut self, path: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        let Some(view) = self.active_view() else {
            return;
        };
        let editor = view.editor.clone();
        let key = HistoryView::key(&path);
        if let Some(existing) = editor.read(cx).view::<HistoryView>(&key) {
            existing.update(cx, |history, cx| history.reload(cx));
            editor.update(cx, |editor, cx| editor.activate_view(&key, window, cx));
            cx.notify();
            return;
        }
        // The repo the file is in; a file outside every repo is shown from its own folder.
        let repo = Self::repo_roots(&view.ticket)
            .into_iter()
            .filter(|root| path.starts_with(&root.dir))
            .max_by_key(|root| root.dir.as_os_str().len())
            .unwrap_or_else(|| RepoRoot { name: String::new(), dir: path.parent().map(Path::to_path_buf).unwrap_or_default() });
        let Ok(rel) = path.strip_prefix(&repo.dir).map(|rel| rel.to_string_lossy().replace('\\', "/")) else {
            return;
        };
        let history = cx.new(|cx| HistoryView::new(path.clone(), repo, rel, cx));
        cx.subscribe_in(&history, window, move |this, _, event: &HistoryViewEvent, window, cx| {
            let HistoryViewEvent::Revert(revision) = event;
            // What is typed in a tab of this file is saved first, so the history has it.
            this.save_open_files(cx);
            if let Err(message) = api::history_revert(&path, revision) {
                if let Some(dir) = this.active.clone() {
                    this.push_card(Some(&dir), "Revert failed", &message, Tone::Error, None, cx);
                }
            }
            this.refresh_git(window, cx);
            this.refresh_active_files(window, cx);
        })
        .detach();
        let focus = history.read(cx).focus_handle();
        editor.update(cx, |editor, cx| {
            editor.open_view(key, TabIcon::Glyph(assets::ICON_HISTORY), history, |history, _| history.title(), Some(focus), window, cx)
        });
        cx.notify();
    }

    // ----- branches ------------------------------------------------------------------------------

    /// "Compare with current", or with `working_tree` "Show Diff with Working Tree".
    pub(super) fn open_compare(&mut self, repo: RepoRoot, branch: String, working_tree: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.statuses.get(&repo.dir).and_then(|s| s.branch.clone()).unwrap_or_else(|| "HEAD".into());
        let title = if working_tree {
            format!("{} · {branch} ↔ working tree", repo.name)
        } else {
            format!("{} · {branch} ↔ {current}", repo.name)
        };
        let dialog = cx.new(|cx| CompareDialog::new(repo.clone(), branch.clone(), working_tree, cx));
        self.vcs._dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &CompareEvent, window, cx| {
            let CompareEvent::Open(file) = event;
            window.close_dialog(cx);
            let source = DiffSource {
                repo: repo.clone(),
                path: file.path.clone(),
                left: api::Version::Rev(branch.clone()),
                right: if working_tree { api::Version::WorkTree } else { api::Version::Rev("HEAD".into()) },
                left_path: None,
            };
            this.open_diff(source, window, cx);
        }));
        window.open_dialog(cx, move |d, _, _| crate::ui::dialog(d).title(SharedString::from(title.clone())).w(px(520.)).child(dialog.clone()));
        cx.notify();
    }

    fn confirm_delete_branch(&mut self, repo: RepoRoot, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        let text = format!(
            "Delete the local branch {branch} in {}? A branch with commits that are not merged anywhere is not deleted.",
            repo.name
        );
        ui::confirm("Delete Branch", text, "delete-branch-cancel")
            .width(px(440.))
            .action("delete-branch-confirm", "Delete", ui::ButtonKind::Danger, move |window, cx| {
                let (repo, branch) = (repo.clone(), branch.clone());
                view.update(cx, |this, cx| {
                    this.run_git_job(
                        format!("Deleting {branch}…"),
                        "Delete branch".into(),
                        move || {
                            let result = api::git_delete_branch(&repo.dir, &branch);
                            vec![(repo, result)]
                        },
                        |_, _, _, _| {},
                        window,
                        cx,
                    );
                });
            })
            .open(window, cx);
        cx.notify();
    }
}

/// "Checkout" of the branches popup: a local branch is switched to; a remote one (`origin/x`)
/// becomes the local branch `x` that tracks it, or `x` itself when that exists already.
fn checkout(dir: &Path, branch: &str) -> Result<String, GitError> {
    let overview = api::git_branch_overview(dir)?;
    if overview.local.iter().any(|b| b.name == branch) {
        return api::git_switch_branch(dir, branch);
    }
    match branch.split_once('/') {
        Some((remote, name)) if overview.remote.iter().any(|r| r == branch) && !remote.is_empty() => {
            if overview.local.iter().any(|b| b.name == name) {
                api::git_switch_branch(dir, name)
            } else {
                api::git_create_branch_from(dir, name, branch)
            }
        }
        _ => api::git_switch_branch(dir, branch),
    }
}
