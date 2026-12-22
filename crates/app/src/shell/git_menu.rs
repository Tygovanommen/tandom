//! Git basics of the window: the shortcuts (commit, push, update), fetch and push of the
//! ticket's repos, and the branch dialog. The branches popup (`shell/vcs.rs`) builds on these.
//! The work itself is in `tandom_core::gitops`; here it is run in the background and ends in a
//! notification card. Nothing here forces a push, resets, or discards changes.

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use tandom_core::api::{self, GitError, GitErrorKind};

use super::cards::Tone;
use super::Shell;
use crate::theme::px;
use crate::branch_dialog::{BranchDialog, BranchEvent, BranchMode};
use crate::file_tree::RepoRoot;
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitOp {
    Fetch,
    Push,
}

impl GitOp {
    /// "Pushing", for "Pushing backend…".
    fn doing(self) -> &'static str {
        match self {
            GitOp::Fetch => "Fetching",
            GitOp::Push => "Pushing",
        }
    }

    /// "Push", for card titles.
    fn name(self) -> &'static str {
        match self {
            GitOp::Fetch => "Fetch",
            GitOp::Push => "Push",
        }
    }

    fn run(self, dir: &std::path::Path) -> Result<String, GitError> {
        match self {
            GitOp::Fetch => api::git_fetch(dir),
            GitOp::Push => api::git_push(dir),
        }
    }
}

/// "⌘K" on macOS, "Ctrl+K" elsewhere; with shift "⇧⌘K" / "Ctrl+Shift+K".
pub(super) fn shortcut(key: &str, shift: bool) -> String {
    match (cfg!(target_os = "macos"), shift) {
        (true, false) => format!("⌘{key}"),
        (true, true) => format!("⇧⌘{key}"),
        (false, false) => format!("Ctrl+{key}"),
        (false, true) => format!("Ctrl+Shift+{key}"),
    }
}

impl Shell {
    /// The repos of the ticket on screen.
    pub(super) fn active_repos(&self) -> Vec<RepoRoot> {
        self.active_ticket().map(Self::repo_roots).unwrap_or_default()
    }

    /// Whether the active ticket has a git repo: false with nothing open, or for a plain
    /// folder that is not one. A repo whose state is not read yet counts, so the git buttons
    /// do not blink in after opening a ticket.
    pub(super) fn has_git_repo(&self) -> bool {
        self.active_repos().iter().any(|repo| self.statuses.get(&repo.dir).is_none_or(|status| status.error.is_none()))
    }

    /// Cmd+K, as in PhpStorm: the Commit tool window (the Commit view of the left panel).
    pub fn commit_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_git_repo() {
            return;
        }
        self.show_commit_view(window, cx);
    }

    /// Cmd+Shift+K, as in PhpStorm: the Push dialog for the ticket's repos.
    pub fn push_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_git_repo() {
            return;
        }
        self.open_push_dialog(window, cx);
    }

    /// Cmd+T, as in PhpStorm: Update Project for the ticket's repos.
    pub fn pull_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_git_repo() {
            return;
        }
        self.open_update_project(window, cx);
    }

    /// Runs one git action on one or more repos in the background, one after the other, and
    /// reports the result in a card. Only one action runs at a time.
    pub(super) fn run_git(&mut self, op: GitOp, repos: Vec<RepoRoot>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        if repos.is_empty() {
            return;
        }
        let Some(ticket_dir) = self.active.clone() else {
            return;
        };
        if let Some(running) = &self.git_running {
            let text = format!("{running} Wait for it to finish.");
            self.push_card(Some(&ticket_dir), "Git is busy", &text, Tone::Info, None, cx);
            return;
        }
        let all = repos.len() > 1;
        let what = if all { format!("{} repos", repos.len()) } else { repos[0].name.clone() };
        self.git_running = Some(format!("{} {what}…", op.doing()).into());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move { repos.into_iter().map(|repo| (op.run(&repo.dir), repo)).collect::<Vec<_>>() })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.git_running = None;
                let mut done: Vec<String> = Vec::new();
                let mut stopped = false;
                for (result, repo) in results {
                    match result {
                        Ok(message) if all => done.push(format!("{}: {message}", repo.name)),
                        Ok(message) => done.push(message),
                        Err(error) if error.kind == GitErrorKind::Conflict => {
                            this.conflict_card(op.name(), &repo, &error, cx);
                            stopped = true;
                        }
                        Err(error) => {
                            let title = format!("{} failed · {}", op.name(), repo.name);
                            this.push_card(Some(&ticket_dir), title, &error.message, Tone::Error, None, cx);
                        }
                    }
                }
                if !done.is_empty() {
                    let title = if all { format!("{} all repos", op.name()) } else { format!("{} · {what}", op.name()) };
                    this.push_card(Some(&ticket_dir), title, &done.join("  ·  "), Tone::Info, None, cx);
                }
                if stopped {
                    this.open_conflicts(window, cx);
                }
                // Branch heads, ahead/behind changed.
                this.refresh_files_of(&ticket_dir, window, cx);
                this.refresh_git(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "New branch…" (in one or more repos, optionally from another branch), "Rename…" (in the
    /// first repo) or "Checkout Tag or Revision…".
    pub(super) fn open_branch_dialog_for(
        &mut self,
        repos: Vec<RepoRoot>,
        mode: BranchMode,
        start: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        let Some(first) = repos.first().cloned() else {
            return;
        };
        let Some(ticket_dir) = self.active.clone() else {
            return;
        };
        let names = repos.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
        let title = match (mode, &start) {
            (BranchMode::New, Some(start)) => format!("New branch from {start}"),
            (BranchMode::New, None) => format!("New branch in {names}"),
            (BranchMode::Rename, old) => format!("Rename branch {}", old.as_deref().unwrap_or_default()),
            (BranchMode::Revision, _) => "Checkout Tag or Revision".to_string(),
        };
        let current = self.statuses.get(&first.dir).and_then(|s| s.branch.clone());
        let dialog = cx.new(|cx| BranchDialog::new(repos, mode, current, start, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &BranchEvent, window, cx| {
            let BranchEvent::Done(summary) = event;
            window.close_dialog(cx);
            this.push_card(Some(&ticket_dir), format!("Branch · {names}"), summary, Tone::Info, None, cx);
            // Another branch means other files.
            this.refresh_files_of(&ticket_dir, window, cx);
            this.refresh_git(window, cx);
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, _| {
            d.text_size(theme::font_size()).title(SharedString::from(title.clone())).w(px(440.))
                .overlay_closable(false)
                // Enter belongs to the dialog's own field (and must not close it before git answered).
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_input(window, cx));
        cx.notify();
    }
}

/// The word and colour for a change kind of `git status`.
pub(crate) fn change_word(kind: &str) -> (&'static str, Hsla) {
    match kind {
        "?" => ("new", theme::green_text()),
        "A" => ("added", theme::green_text()),
        "D" => ("deleted", theme::red_text()),
        "R" => ("renamed", theme::amber_text()),
        "U" => ("conflict", theme::red_text()),
        _ => ("modified", theme::amber_text()),
    }
}
