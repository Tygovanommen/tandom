//! Merge conflicts in the shell: the Conflicts dialog (opened when a git action stops on
//! conflicts, from its card and from the Commit view's banner), the merge window tabs, and the
//! git jobs behind Accept, Continue and Abort.

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use tandom_core::api::{self, GitError, GitErrorKind};

use super::cards::CardAction;
use super::Shell;
use crate::conflicts_dialog::{ConflictAction, ConflictsDialog};
use crate::editor_pane::TabIcon;
use crate::file_tree::RepoRoot;
use crate::merge_view::{MergeView, MergeViewEvent};
use crate::theme::px;
use crate::assets;

impl Shell {
    /// The Conflicts dialog while it is open.
    fn conflicts_dialog(&self) -> Option<Entity<ConflictsDialog>> {
        self.vcs.conflicts.as_ref().and_then(|dialog| dialog.upgrade())
    }

    /// The Conflicts dialog for the active ticket's repos (or reads it again when it is open).
    pub(super) fn open_conflicts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(open) = self.conflicts_dialog() {
            open.update(cx, |dialog, cx| dialog.reload(cx));
            return;
        }
        let repos = self.active_repos();
        if repos.is_empty() {
            return;
        }
        let dialog = cx.new(|cx| ConflictsDialog::new(repos, cx));
        self.vcs._conflicts_subscription =
            Some(cx.subscribe_in(&dialog, window, |this, _, action: &ConflictAction, window, cx| this.conflict_action(action.clone(), window, cx)));
        self.vcs.conflicts = Some(dialog.downgrade());
        window.open_dialog(cx, move |d, _, _| d.text_size(crate::theme::font_size()).title("Conflicts").w(px(640.)).overlay_closable(false).on_ok(|_, _, _| false).child(dialog.clone()));
        cx.notify();
    }

    /// What the Conflicts dialog or the Commit view's banner asked for.
    pub(super) fn conflict_action(&mut self, action: ConflictAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            ConflictAction::Show => self.open_conflicts(window, cx),
            ConflictAction::Merge { repo, path } => {
                if self.conflicts_dialog().is_some() {
                    window.close_dialog(cx);
                }
                self.open_merge(repo, path, window, cx);
            }
            ConflictAction::Accept { repo, path, side } => {
                let word = if side == api::MergeSide::Ours { "yours" } else { "theirs" };
                self.run_conflict_job(repo, format!("Taking {word} for {path}…"), "Resolve".into(), move |dir| api::git_accept_side(dir, &path, side), false, window, cx);
            }
            ConflictAction::Continue(repo) => {
                let title = self.statuses.get(&repo.dir).and_then(|s| s.in_progress.as_ref()).map(crate::conflicts_dialog::continue_label).unwrap_or("Continue");
                self.run_conflict_job(repo, format!("{title}…"), title.into(), api::git_finish_operation, true, window, cx);
            }
            ConflictAction::Abort(repo) => {
                let title = self.statuses.get(&repo.dir).and_then(|s| s.in_progress.as_ref()).map(crate::conflicts_dialog::abort_label).unwrap_or("Abort");
                self.run_conflict_job(repo, format!("{title}…"), title.into(), api::git_abort_operation, true, window, cx);
            }
        }
    }

    /// Runs a conflict action for one repo; afterwards the dialog reads the state again, or with
    /// `close_when_done` closes when the repo has nothing in progress any more.
    #[allow(clippy::too_many_arguments)]
    fn run_conflict_job(
        &mut self,
        repo: RepoRoot,
        doing: String,
        title: String,
        job: impl FnOnce(&std::path::Path) -> Result<String, GitError> + Send + 'static,
        close_when_done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let job_repo = repo.clone();
        let started = self.run_git_job(
            doing,
            title,
            move || {
                let result = job(&job_repo.dir);
                vec![(job_repo, result)]
            },
            move |this, results, window, cx| {
                let finished = results.iter().all(|(_, r)| r.is_ok());
                let dialog = this.conflicts_dialog();
                if close_when_done && finished {
                    if dialog.is_some() {
                        window.close_dialog(cx);
                    }
                    // a merge tab of a repo whose merge is over has nothing left to show
                    this.close_merge_tabs(&repo, window, cx);
                } else if let Some(dialog) = dialog {
                    dialog.update(cx, |dialog, cx| dialog.reload(cx));
                }
            },
            window,
            cx,
        );
        if started {
            if let Some(dialog) = self.conflicts_dialog() {
                dialog.update(cx, |dialog, cx| dialog.set_busy(cx));
            }
        }
    }

    /// After a git job: when one of its repos stopped on conflicts, the Conflicts dialog shows
    /// (or reads them again). Returns whether it did, so the caller can word its card.
    pub(super) fn conflicts_after_job(&mut self, results: &[(RepoRoot, Result<String, GitError>)], window: &mut Window, cx: &mut Context<Self>) -> bool {
        let stopped = results.iter().any(|(_, r)| matches!(r, Err(e) if e.kind == GitErrorKind::Conflict));
        if stopped {
            self.open_conflicts(window, cx);
        }
        stopped
    }

    /// The card for a repo whose git action stopped on conflicts: says so, with Resolve….
    pub(super) fn conflict_card(&mut self, title: &str, repo: &RepoRoot, error: &GitError, cx: &mut Context<Self>) {
        let about = self.active.clone();
        let heading = format!("{title} stopped on conflicts · {}", repo.name);
        self.push_sticky_card(about.as_deref(), heading, &error.message, Some(CardAction::Conflicts), cx);
    }

    /// The merge window of a conflicted file, as an editor tab.
    pub(super) fn open_merge(&mut self, repo: RepoRoot, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        let key = MergeView::key(&repo, &path);
        if editor.update(cx, |editor, cx| editor.activate_view(&key, window, cx)) {
            return;
        }
        let view = cx.new(|cx| MergeView::new(repo, path, cx));
        let tab_key = key.clone();
        cx.subscribe_in(&view, window, move |this, _, event: &MergeViewEvent, window, cx| {
            let MergeViewEvent::Resolved = event;
            if let Some(editor) = this.active_view().map(|view| view.editor.clone()) {
                editor.update(cx, |editor, cx| editor.close_view(&tab_key, window, cx));
            }
            this.refresh_active_files(window, cx);
            this.refresh_git(window, cx);
            // on to the next file, or Continue
            this.open_conflicts(window, cx);
        })
        .detach();
        let focus = view.read(cx).focus_handle();
        editor.update(cx, |editor, cx| editor.open_view(key, TabIcon::Glyph(assets::ICON_DIFF), view, |view, _| view.title(), Some(focus), window, cx));
        cx.notify();
    }

    /// Closes the merge tabs of files in `repo` (its merge was finished or aborted).
    fn close_merge_tabs(&mut self, repo: &RepoRoot, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        let prefix = MergeView::key(repo, "");
        let keys: Vec<SharedString> = editor.read(cx).view_keys().into_iter().filter(|key| key.starts_with(prefix.as_str())).collect();
        editor.update(cx, |editor, cx| {
            for key in keys {
                editor.close_view(&key, window, cx);
            }
        });
    }
}
