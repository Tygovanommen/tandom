//! The git menu behind each repo of the status bar: commit, push, pull, fetch, branches, the
//! list of changed files, and pull/push for all repos of the ticket. The work itself is in
//! `ws_core::gitops`; here it is run in the background and ends in a notification card.
//! Nothing in this menu forces a push, resets, or discards changes.

use std::path::PathBuf;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::{self, GitError, GitErrorKind};

use super::cards::{CardAction, Tone};
use super::{ahead_of, Menu, Shell};
use crate::branch_dialog::{BranchDialog, BranchEvent, BranchMode};
use crate::commit_dialog::{CommitDialog, CommitEvent};
use crate::file_tree::RepoRoot;
use crate::{file_icons, theme, ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitOp {
    Fetch,
    Pull,
    PullRebase,
    Push,
}

impl GitOp {
    /// "Pushing", for "Pushing backend…".
    fn doing(self) -> &'static str {
        match self {
            GitOp::Fetch => "Fetching",
            GitOp::Pull => "Pulling",
            GitOp::PullRebase => "Pulling with rebase",
            GitOp::Push => "Pushing",
        }
    }

    /// "Push", for card titles.
    fn name(self) -> &'static str {
        match self {
            GitOp::Fetch => "Fetch",
            GitOp::Pull => "Pull",
            GitOp::PullRebase => "Pull with rebase",
            GitOp::Push => "Push",
        }
    }

    fn run(self, dir: &std::path::Path) -> Result<String, GitError> {
        match self {
            GitOp::Fetch => api::git_fetch(dir),
            GitOp::Pull => api::git_pull(dir, false),
            GitOp::PullRebase => api::git_pull(dir, true),
            GitOp::Push => api::git_push(dir),
        }
    }
}

/// "⌘K" on macOS, "Ctrl+K" elsewhere; with shift "⇧⌘K" / "Ctrl+Shift+K".
fn shortcut(key: &str, shift: bool) -> String {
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

    /// The repo the keyboard shortcuts act on: the one the active file is in, else the first.
    fn shortcut_repo(&self, cx: &App) -> Option<usize> {
        let repos = self.active_repos();
        let file = self.active_view().and_then(|view| view.editor.read(cx).active_file());
        file.and_then(|file| repos.iter().position(|repo| file.path.starts_with(&repo.dir))).or(if repos.is_empty() { None } else { Some(0) })
    }

    pub fn commit_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(repo) = self.shortcut_repo(cx) {
            self.open_commit(repo, window, cx);
        }
    }

    pub fn push_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(repo) = self.shortcut_repo(cx).and_then(|ix| self.active_repos().into_iter().nth(ix)) {
            self.run_git(GitOp::Push, vec![repo], window, cx);
        }
    }

    pub fn pull_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(repo) = self.shortcut_repo(cx).and_then(|ix| self.active_repos().into_iter().nth(ix)) {
            self.run_git(GitOp::Pull, vec![repo], window, cx);
        }
    }

    /// Runs one git action on one or more repos in the background, one after the other, and
    /// reports the result in a card. Only one action runs at a time.
    pub(super) fn run_git(&mut self, op: GitOp, repos: Vec<RepoRoot>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if repos.is_empty() {
            return;
        }
        let Some(ticket_dir) = self.active.clone() else {
            return;
        };
        let badge = self.badge_for(&ticket_dir);
        if let Some(running) = &self.git_running {
            let text = format!("{running} Wait for it to finish.");
            self.push_card(badge, "Git is busy", &text, Tone::Info, None, cx);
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
                for (result, repo) in results {
                    match result {
                        Ok(message) if all => done.push(format!("{}: {message}", repo.name)),
                        Ok(message) => done.push(message),
                        Err(error) => {
                            // Only a refused fast-forward has a safe next step to offer.
                            let action = (op == GitOp::Pull && error.kind == GitErrorKind::CannotFastForward)
                                .then(|| CardAction::PullRebase(repo.clone()));
                            let title = format!("{} failed · {}", op.name(), repo.name);
                            this.push_card(badge.clone(), title, &error.message, Tone::Error, action, cx);
                        }
                    }
                }
                if !done.is_empty() {
                    let title = if all { format!("{} all repos", op.name()) } else { format!("{} · {what}", op.name()) };
                    this.push_card(badge.clone(), title, &done.join("  ·  "), Tone::Info, None, cx);
                }
                // Branch heads, ahead/behind and (after a pull) files changed.
                this.refresh_files_of(&ticket_dir, window, cx);
                this.refresh_git(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the Commit dialog of a repo. The changed files are read from git first, so the list
    /// is what is on disk now and not what the last poll saw.
    pub(super) fn open_commit(&mut self, repo_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
        let Some(repo) = self.active_repos().into_iter().nth(repo_ix) else {
            return;
        };
        let Some(ticket_dir) = self.active.clone() else {
            return;
        };
        let dir = repo.dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let status = cx.background_spawn(async move { api::repo_status(&dir) }).await;
            this.update_in(cx, |this, window, cx| {
                // The user went elsewhere while git was read.
                if this.active.as_ref() != Some(&ticket_dir) {
                    return;
                }
                this.statuses.insert(repo.dir.clone(), status.clone());
                this.push_statuses(cx);
                this.show_commit_dialog(repo, status, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn show_commit_dialog(&mut self, repo: RepoRoot, status: api::RepoStatus, window: &mut Window, cx: &mut Context<Self>) {
        let badge = self.active.clone().and_then(|dir| self.badge_for(&dir));
        if let Some(error) = &status.error {
            self.push_card(badge, format!("Commit · {}", repo.name), error, Tone::Error, None, cx);
            return;
        }
        if status.files.is_empty() {
            self.push_card(badge, format!("Commit · {}", repo.name), "There are no changes to commit.", Tone::Info, None, cx);
            return;
        }
        // The commit takes what is on disk: say so when editor tabs of this repo are not saved.
        let unsaved = self
            .active_view()
            .map(|view| view.editor.read(cx).unsaved(cx).iter().filter(|(path, _)| path.starts_with(&repo.dir)).count())
            .unwrap_or(0);
        let branch = status.branch.clone().unwrap_or_else(|| "detached".into());
        let title = format!("Commit to {}", repo.name);
        let dialog = cx.new(|cx| CommitDialog::new(repo.clone(), branch, status.files, unsaved, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &CommitEvent, window, cx| {
            let CommitEvent::Done { summary, push } = event;
            window.close_dialog(cx);
            let badge = this.active.clone().and_then(|dir| this.badge_for(&dir));
            this.push_card(badge, format!("Commit · {}", repo.name), summary, Tone::Info, None, cx);
            this.refresh_git(window, cx);
            if *push {
                this.run_git(GitOp::Push, vec![repo.clone()], window, cx);
            }
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, _| {
            d.title(SharedString::from(title.clone())).w(px(560.))
                .overlay_closable(false)
                // Enter belongs to the dialog's own field (and must not close it before git answered).
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_message(window, cx));
        cx.notify();
    }

    fn open_branch_dialog(&mut self, repo_ix: usize, mode: BranchMode, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(repo) = self.active_repos().into_iter().nth(repo_ix) else {
            return;
        };
        let Some(ticket_dir) = self.active.clone() else {
            return;
        };
        let title = match mode {
            BranchMode::New => format!("New branch in {}", repo.name),
            BranchMode::Switch => format!("Switch branch in {}", repo.name),
        };
        let current = self.statuses.get(&repo.dir).and_then(|s| s.branch.clone());
        let name = repo.name.clone();
        let dialog = cx.new(|cx| BranchDialog::new(repo, mode, current, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, _, event: &BranchEvent, window, cx| {
            let BranchEvent::Done(summary) = event;
            window.close_dialog(cx);
            let badge = this.badge_for(&ticket_dir);
            this.push_card(badge, format!("Branch · {name}"), summary, Tone::Info, None, cx);
            // Another branch means other files.
            this.refresh_files_of(&ticket_dir, window, cx);
            this.refresh_git(window, cx);
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, _| {
            d.title(SharedString::from(title.clone())).w(px(440.))
                .overlay_closable(false)
                // Enter belongs to the dialog's own field (and must not close it before git answered).
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_input(window, cx));
        cx.notify();
    }

    fn open_changed_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.open(path, None, true, window, cx));
        }
        cx.notify();
    }

    /// The menu that hangs above a repo of the status bar.
    pub(super) fn render_git_menu(&self, repo_ix: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let repos = self.active_repos();
        let anchor = div().absolute().bottom(px(24.)).left_0();
        let Some(repo) = repos.get(repo_ix).cloned() else {
            return anchor;
        };
        let status = self.statuses.get(&repo.dir);
        let branch = status.and_then(|s| s.branch.clone()).unwrap_or_default();
        let changed = status.map(|s| s.changed).unwrap_or(0);
        let ahead = status.map(ahead_of).unwrap_or(0);
        let behind = status.map(|s| s.behind).unwrap_or(0);
        let busy = self.git_running.is_some();
        let mono = cx.theme().mono_font_family.clone();

        // A row that does something; while a git action runs every row is off.
        let item = |id: &'static str, label: &'static str, hint: String, bold: bool| {
            let row = if busy { ui::menu_row_disabled(id) } else { ui::menu_row(id, false) };
            row.when(bold, |row| row.font_weight(FontWeight::SEMIBOLD)).child(div().flex_1().child(label)).child(ui::menu_hint(hint))
        };
        let view = cx.entity();
        let run = |op: GitOp, repos: Vec<RepoRoot>| {
            let view = view.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| this.run_git(op, repos.clone(), window, cx));
            }
        };
        let one = vec![repo.clone()];
        let names = repos.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
        let push_hint = match ahead {
            0 => shortcut("K", true),
            1 => format!("1 commit  {}", shortcut("K", true)),
            n => format!("{n} commits  {}", shortcut("K", true)),
        };
        let pull_hint = match behind {
            0 => shortcut("T", false),
            n => format!("{n} behind  {}", shortcut("T", false)),
        };
        let commit_hint = match changed {
            0 => shortcut("K", false),
            n => format!("{n} changed  {}", shortcut("K", false)),
        };

        let surface = ui::popup()
            .w(px(290.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .pt(px(4.))
                    .pb(px(6.))
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(repo.name.clone()))
                    .child(
                        div().flex_1().min_w_0().truncate().font_family(mono).text_size(theme::FONT_TINY).text_color(theme::text_soft()).child(branch),
                    ),
            )
            .child(
                item("git-commit", "Commit…", commit_hint, true)
                    .when(!busy, |row| row.on_click(cx.listener(move |this, _, window, cx| this.open_commit(repo_ix, window, cx)))),
            )
            .child(item("git-push", "Push", push_hint, false).when(!busy, |row| row.on_click(run(GitOp::Push, one.clone()))))
            .child(item("git-pull", "Pull", pull_hint, false).when(!busy, |row| row.on_click(run(GitOp::Pull, one.clone()))))
            .child(item("git-fetch", "Fetch", String::new(), false).when(!busy, |row| row.on_click(run(GitOp::Fetch, one.clone()))))
            .child(ui::menu_separator())
            .child(item("git-new-branch", "New branch…", String::new(), false).when(!busy, |row| {
                row.on_click(cx.listener(move |this, _, window, cx| this.open_branch_dialog(repo_ix, BranchMode::New, window, cx)))
            }))
            .child(item("git-switch-branch", "Switch branch…", String::new(), false).when(!busy, |row| {
                row.on_click(cx.listener(move |this, _, window, cx| this.open_branch_dialog(repo_ix, BranchMode::Switch, window, cx)))
            }))
            .child(
                ui::menu_row("git-show-changes", false)
                    .child(div().flex_1().child("Show changes"))
                    .child(ui::menu_hint(if changed == 0 { "none".to_string() } else { changed.to_string() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.menu = Some(Menu::Changes(repo_ix));
                        cx.notify();
                    })),
            )
            .child(ui::menu_separator())
            .child(
                item("git-pull-all", "Pull all repos", names, false)
                    .when(!busy, |row| row.on_click(run(GitOp::Pull, repos.clone()))),
            )
            .child(
                item("git-push-all", "Push all repos", String::new(), false)
                    .when(!busy, |row| row.on_click(run(GitOp::Push, repos.clone()))),
            );
        anchor.child(deferred(ui::pop_in("git-menu", surface)).with_priority(1))
    }

    /// "Show changes": the changed files of a repo; a click opens the file.
    pub(super) fn render_changes_menu(&self, repo_ix: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let anchor = div().absolute().bottom(px(24.)).left_0();
        let Some(repo) = self.active_repos().into_iter().nth(repo_ix) else {
            return anchor;
        };
        let files = self.statuses.get(&repo.dir).map(|s| s.files.clone()).unwrap_or_default();
        let rows = files.iter().enumerate().map(|(ix, file)| {
            let (word, colour) = change_word(&file.kind);
            let name = file.path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string();
            let folder = file.path.ends_with('/');
            // A deleted file has nothing to open, a new folder is opened in the tree.
            let openable = file.kind != "D" && !folder;
            let path = repo.dir.join(&file.path);
            let row = if openable { ui::menu_row(ui::eid("change-item", ix), false) } else { ui::menu_row_disabled(ui::eid("change-item", ix)).opacity(0.7) };
            row.map(|row| {
                if folder {
                    row.child(ui::glyph(file_icons::for_folder(false), theme::ICON_SIZE, theme::muted()))
                } else {
                    row.child(ui::file_icon(file_icons::for_file(&name)))
                }
            })
            .child(div().flex_1().min_w_0().truncate().text_color(colour).child(file.path.clone()))
            .child(ui::menu_hint(word))
            .when(openable, |row| row.on_click(cx.listener(move |this, _, window, cx| this.open_changed_file(path.clone(), window, cx))))
        });
        let surface = ui::popup()
            .w(px(380.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
            .child(ui::menu_title(format!("Changes in {}", repo.name)))
            .map(|surface| {
                if files.is_empty() {
                    surface.child(div().h(px(28.)).px(px(8.)).flex().items_center().text_color(theme::muted()).child("No changed files"))
                } else {
                    surface.child(div().id("changes-list").flex().flex_col().max_h(px(360.)).overflow_y_scroll().children(rows))
                }
            });
        anchor.child(deferred(ui::pop_in("git-changes", surface)).with_priority(1))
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
