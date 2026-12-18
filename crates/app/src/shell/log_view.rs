//! The Git Log and Git History tabs (`git_log.rs`) in the window: opening them, and running
//! what their menus ask for. Everything git does goes through [`Shell::run_git_job`] (one action
//! at a time, a card with the result, git state read again), after which the log tabs of the
//! ticket read their commits again. Reset, Drop Commit and Get This Revision ask first.

use std::path::Path;

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use tandom_core::gitlog;

use super::cards::Tone;
use super::Shell;
use crate::theme::px;
use crate::branch_dialog::BranchMode;
use crate::editor_pane::TabIcon;
use crate::file_tree::RepoRoot;
use crate::diff_view::{DiffSource, DiffView, DiffViewEvent};
use crate::git_log::{GitLogEvent, GitLogView, LogAction, LogTarget, ResetDialog, ResetEvent};
use crate::{assets, theme, ui};

impl Shell {
    /// Opens (or shows and refreshes) the log tab of `target` in the active ticket's bottom
    /// panel, next to the terminal, and gives the panel room for it.
    pub(super) fn open_git_log(&mut self, target: LogTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(panel) = self.active_view().map(|view| view.git.clone()) else {
            return;
        };
        let key = target.key();
        let log = match panel.read(cx).log(&key) {
            Some(existing) => {
                existing.update(cx, |log, cx| log.reload(cx));
                existing
            }
            None => {
                let log = cx.new(|cx| GitLogView::new(target, window, cx));
                cx.subscribe_in(&log, window, |this, log, event: &GitLogEvent, window, cx| match event {
                    GitLogEvent::OpenDiff(source) => this.open_diff(source.clone(), window, cx),
                    GitLogEvent::PreviewDiff(source) => {
                        this.preview_diff(source.clone(), window, cx);
                        let focus = log.read(cx).focus_handle();
                        focus.focus(window, cx);
                    }
                    GitLogEvent::OpenFile(path) => {
                        if let Some(view) = this.active_view() {
                            view.editor.update(cx, |editor, cx| editor.open(path.clone(), None, true, window, cx));
                        }
                    }
                    GitLogEvent::Action { repo, action } => this.run_log_action(repo.clone(), action.clone(), window, cx),
                    GitLogEvent::Info(text) => {
                        let about = this.active.clone();
                        this.push_card(about.as_deref(), "Git", text, Tone::Info, None, cx);
                    }
                })
                .detach();
                log
            }
        };
        panel.update(cx, |panel, cx| panel.show_log(key, log.clone(), cx));
        self.open_bottom_panel_for_git(window, cx);
        let focus = log.read(cx).focus_handle();
        focus.focus(window, cx);
        cx.notify();
    }

    /// The rail's Git button: shows the Git panel in the terminal's place, or hides it when it
    /// is showing. With no log open yet it opens the log of the repo of the file in the editor
    /// (else of the first repo).
    pub(super) fn toggle_git_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.active_view().map(|view| view.git.clone()) else {
            return;
        };
        if !self.state.agentic_mode && self.state.terminal_open && self.bottom == super::BottomTool::Git {
            self.hide_terminal(window, cx);
            return;
        }
        if !self.has_git_repo() {
            return;
        }
        if panel.read(cx).is_empty() {
            self.open_default_git_log(window, cx);
            return;
        }
        self.open_bottom_panel_for_git(window, cx);
        panel.update(cx, |panel, cx| panel.focus_active(window, cx));
        cx.notify();
    }

    /// The log of the repo of the file in the editor, else of the first repo.
    pub(super) fn open_default_git_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repos = self.active_repos();
        let file = self.active_view().and_then(|view| view.editor.read(cx).active_file()).map(|f| f.path);
        let repo = file
            .and_then(|path| repos.iter().filter(|r| path.starts_with(&r.dir)).max_by_key(|r| r.dir.as_os_str().len()).cloned())
            .or_else(|| repos.first().cloned());
        if let Some(repo) = repo {
            self.open_git_log(LogTarget { repo, path: None, is_file: false }, window, cx);
        }
    }

    /// Reads the commits of a ticket's log tabs again (after a git action or a commit).
    pub(super) fn reload_git_logs(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let Some(panel) = self.views.get(dir).map(|view| view.git.clone()) else {
            return;
        };
        for log in panel.read(cx).logs() {
            log.update(cx, |log, cx| log.reload(cx));
        }
    }

    /// The editor's one diff preview tab: clicking files in the log replaces what it shows,
    /// so the tabs do not pile up (double-click opens a tab of its own).
    fn preview_diff(&mut self, source: DiffSource, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        if let Some(existing) = editor.read(cx).view::<DiffView>(PREVIEW_KEY) {
            existing.update(cx, |diff, cx| diff.set_source(source, cx));
            let focus = existing.read(cx).focus_handle();
            editor.update(cx, |editor, cx| {
                editor.open_view_focused(PREVIEW_KEY, TabIcon::Glyph(assets::ICON_DIFF), existing, preview_title, Some(focus), false, window, cx)
            });
            return;
        }
        let diff = cx.new(|cx| DiffView::new(source, cx));
        cx.subscribe_in(&diff, window, |this, _, event: &DiffViewEvent, window, cx| {
            if let DiffViewEvent::OpenFile(path, line) = event {
                if let Some(view) = this.active_view() {
                    let at = line.map(|line| (line, 1));
                    view.editor.update(cx, |editor, cx| editor.open(path.clone(), at, true, window, cx));
                }
            }
        })
        .detach();
        let focus = diff.read(cx).focus_handle();
        editor.update(cx, |editor, cx| {
            editor.open_view_focused(PREVIEW_KEY, TabIcon::Glyph(assets::ICON_DIFF), diff, preview_title, Some(focus), false, window, cx)
        });
    }

    fn run_log_action(&mut self, repo: RepoRoot, action: LogAction, window: &mut Window, cx: &mut Context<Self>) {
        type Git = Box<dyn FnOnce(&Path) -> Result<String, tandom_core::gitops::GitError> + Send>;
        let job = |repo: &RepoRoot, f: Git| {
            let repo = repo.clone();
            move || {
                let result = f(&repo.dir);
                vec![(repo, result)]
            }
        };
        match action {
            LogAction::Checkout { hash } => {
                let short = gitlog::short(&hash).to_string();
                let work = job(&repo, Box::new(move |dir| tandom_core::api::git_checkout_revision(dir, &short)));
                self.run_git_job(format!("Checking out {}…", gitlog::short(&hash)), "Checkout Revision".into(), work, |_, _, _, _| {}, window, cx);
            }
            LogAction::NewBranch { hash } => {
                self.open_branch_dialog_for(vec![repo], BranchMode::New, Some(gitlog::short(&hash).to_string()), window, cx);
            }
            LogAction::CompareWithLocal { hash } => self.open_compare(repo, gitlog::short(&hash).to_string(), true, window, cx),
            LogAction::CherryPick { hash } => {
                let h = hash.clone();
                let work = job(&repo, Box::new(move |dir| gitlog::cherry_pick(dir, &h)));
                self.run_git_job(format!("Cherry-picking {}…", gitlog::short(&hash)), "Cherry-Pick".into(), work, |_, _, _, _| {}, window, cx);
            }
            LogAction::Revert { hash } => {
                let h = hash.clone();
                let work = job(&repo, Box::new(move |dir| gitlog::revert(dir, &h)));
                self.run_git_job(format!("Reverting {}…", gitlog::short(&hash)), "Revert Commit".into(), work, |_, _, _, _| {}, window, cx);
            }
            LogAction::UndoCommit => {
                let work = job(&repo, Box::new(gitlog::undo_commit));
                self.run_git_job("Undoing the last commit…".into(), "Undo Commit".into(), work, |_, _, _, _| {}, window, cx);
            }
            LogAction::Drop { hash, subject } => self.confirm_drop(repo, hash, subject, window, cx),
            LogAction::Reset { hash, subject } => self.confirm_reset(repo, hash, subject, window, cx),
            LogAction::GetRevision { hash, rev_path, target } => self.confirm_get_revision(repo, hash, rev_path, target, window, cx),
        }
    }

    /// "Reset Current Branch to Here…": the dialog with the four modes, then the reset.
    fn confirm_reset(&mut self, repo: RepoRoot, hash: String, subject: String, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.statuses.get(&repo.dir).and_then(|s| s.branch.clone()).unwrap_or_else(|| "HEAD".into());
        let commit = format!("{} ({})", gitlog::short(&hash), short_subject(&subject));
        let dialog = cx.new(|_| ResetDialog::new(branch.clone(), commit));
        cx.subscribe_in(&dialog, window, move |this, _, event: &ResetEvent, window, cx| {
            let ResetEvent::Confirm(mode) = *event;
            window.close_dialog(cx);
            let (job_repo, h) = (repo.clone(), hash.clone());
            let doing = format!("Resetting {branch} to {} ({})…", gitlog::short(&hash), mode.name());
            this.run_git_job(
                doing,
                "Reset".into(),
                move || {
                    let result = gitlog::reset(&job_repo.dir, &h, mode);
                    vec![(job_repo, result)]
                },
                |_, _, _, _| {},
                window,
                cx,
            );
        })
        .detach();
        window.open_dialog(cx, move |d, _, _| d.title("Reset Current Branch to Here").w(px(500.)).overlay_closable(false).child(dialog.clone()));
        cx.notify();
    }

    /// "Drop Commit…": asks, then removes the commit from the branch (a rebase of the commits
    /// after it, aborted on a conflict).
    fn confirm_drop(&mut self, repo: RepoRoot, hash: String, subject: String, window: &mut Window, cx: &mut Context<Self>) {
        let branch = self.statuses.get(&repo.dir).and_then(|s| s.branch.clone()).unwrap_or_else(|| "the current branch".into());
        let text = format!(
            "Remove commit {} ({}) from {branch}? Its changes are gone from the branch; the commits after it stay. If they build on it, nothing is changed.",
            gitlog::short(&hash),
            short_subject(&subject)
        );
        let view = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let (view, repo, hash) = (view.clone(), repo.clone(), hash.clone());
            dialog.title("Drop Commit").w(px(460.)).overlay_closable(false).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().text_color(theme::text_soft()).child(text.clone()))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(ui::button("drop-commit-cancel", "Cancel", ui::ButtonKind::Secondary, false).on_click(|_, window, cx| window.close_dialog(cx)))
                            .child(ui::button("drop-commit-confirm", "Drop", ui::ButtonKind::Danger, false).on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let (repo, hash) = (repo.clone(), hash.clone());
                                view.update(cx, |this, cx| {
                                    this.run_git_job(
                                        format!("Dropping {}…", gitlog::short(&hash)),
                                        "Drop Commit".into(),
                                        move || {
                                            let result = gitlog::drop_commit(&repo.dir, &hash);
                                            vec![(repo, result)]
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

    /// "Get This Revision…": asks, then writes the old version over the file.
    fn confirm_get_revision(&mut self, repo: RepoRoot, hash: String, rev_path: String, target: String, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.statuses.get(&repo.dir).is_some_and(|s| s.files.iter().any(|f| f.path == target));
        let text = if changed {
            format!("{target} gets its content from commit {}. Your local changes to it are lost; this can not be undone.", gitlog::short(&hash))
        } else {
            format!("{target} gets its content from commit {}. The change shows up in the Commit view, where you can roll it back.", gitlog::short(&hash))
        };
        let view = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let (view, repo, hash, rev_path, target) = (view.clone(), repo.clone(), hash.clone(), rev_path.clone(), target.clone());
            dialog.title("Get This Revision").w(px(460.)).overlay_closable(false).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().text_color(theme::text_soft()).child(text.clone()))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(ui::button("get-revision-cancel", "Cancel", ui::ButtonKind::Secondary, false).on_click(|_, window, cx| window.close_dialog(cx)))
                            .child(
                                ui::button("get-revision-confirm", "Get Revision", if changed { ui::ButtonKind::Danger } else { ui::ButtonKind::Secondary }, false).on_click(
                                    move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let (repo, hash, rev_path, target) = (repo.clone(), hash.clone(), rev_path.clone(), target.clone());
                                        view.update(cx, |this, cx| {
                                            this.run_git_job(
                                                format!("Getting {target} from {}…", gitlog::short(&hash)),
                                                "Get This Revision".into(),
                                                move || {
                                                    let result = gitlog::get_revision(&repo.dir, &hash, &rev_path, &target);
                                                    vec![(repo, result)]
                                                },
                                                |_, _, _, _| {},
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            ),
                    ),
            )
        });
        cx.notify();
    }
}

/// The editor-tab key of the diff preview.
const PREVIEW_KEY: &str = "git-diff-preview";

fn preview_title(diff: &DiffView, _: &App) -> SharedString {
    format!("Preview: {}", diff.title()).into()
}

fn short_subject(subject: &str) -> String {
    if subject.chars().count() > 50 {
        format!("{}…", subject.chars().take(49).collect::<String>())
    } else {
        subject.to_string()
    }
}
