//! The Conflicts dialog, after PhpStorm's: shown when a merge, rebase, cherry-pick or revert
//! stops on conflicts (and from the Commit view while one is in progress). Per repo what is in
//! progress and its conflicted files, each with Accept Yours, Accept Theirs and Merge… (the
//! merge window, `merge_view.rs`). When a repo has no conflicts left, Continue finishes the
//! operation (commits the merge, goes on with the rebase); Abort puts everything back as it was
//! before it started, after asking.
//!
//! The dialog only reads git state and collects the choice; the shell runs git and reads the
//! state again ([`ConflictsDialog::reload`]).

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ConflictFile, InProgress, MergeSide};

use crate::file_tree::RepoRoot;
use crate::theme::px;
use crate::{file_icons, theme, ui};

/// What the dialog (or the Commit view's banner) asks the shell to do.
#[derive(Debug, Clone)]
pub enum ConflictAction {
    /// Open the Conflicts dialog.
    Show,
    /// The merge window of a file.
    Merge { repo: RepoRoot, path: String },
    /// A whole file as one side has it.
    Accept { repo: RepoRoot, path: String, side: MergeSide },
    /// Commit the merge / go on with the rebase.
    Continue(RepoRoot),
    /// Put everything back as before (the user confirmed).
    Abort(RepoRoot),
}

/// The words for an operation's buttons: Continue and Abort.
pub fn continue_label(state: &InProgress) -> &'static str {
    match state.operation {
        api::Operation::Merge => "Commit Merge",
        api::Operation::Rebase => "Continue Rebase",
        api::Operation::CherryPick => "Commit Cherry-Pick",
        api::Operation::Revert => "Commit Revert",
    }
}

pub fn abort_label(state: &InProgress) -> &'static str {
    match state.operation {
        api::Operation::Merge => "Abort Merge",
        api::Operation::Rebase => "Abort Rebase",
        api::Operation::CherryPick => "Abort Cherry-Pick",
        api::Operation::Revert => "Abort Revert",
    }
}

pub struct ConflictsDialog {
    /// Per repo: what is in progress, `None` while reading (repos with nothing in progress are
    /// left out once read).
    repos: Vec<(RepoRoot, Option<InProgress>)>,
    /// The repo whose Abort asks "sure?".
    confirm_abort: Option<usize>,
    busy: bool,
    scroll: ScrollHandle,
}

impl EventEmitter<ConflictAction> for ConflictsDialog {}

impl ConflictsDialog {
    pub fn new(repos: Vec<RepoRoot>, cx: &mut Context<Self>) -> Self {
        let mut this = ConflictsDialog { repos: repos.into_iter().map(|r| (r, None)).collect(), confirm_abort: None, busy: false, scroll: ScrollHandle::new() };
        this.reload(cx);
        this
    }

    /// Reads what is in progress again (after an accept, a continue).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<_> = self.repos.iter().map(|(r, _)| r.dir.clone()).collect();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { dirs.iter().map(|d| api::git_in_progress(d)).collect::<Vec<_>>() }).await;
            this.update(cx, |this, cx| {
                for (slot, state) in this.repos.iter_mut().zip(read) {
                    slot.1 = state;
                }
                this.busy = false;
                this.confirm_abort = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// A git action started for a repo: buttons wait for the next [`Self::reload`].
    pub fn set_busy(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
    }

    fn render_file(&self, repo: &RepoRoot, file: &ConflictFile, key: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_string();
        let dir = file.path.strip_suffix(name.as_str()).unwrap_or("").trim_end_matches('/').to_string();
        let sides = format!("yours {} · theirs {}", file.ours.word(), file.theirs.word());
        let busy = self.busy;
        let id = |what: &str| ui::eid(&format!("conflict-{what}"), key);
        let action = |action: ConflictAction| cx.listener(move |_, _, _, cx| cx.emit(action.clone()));
        let (repo_a, repo_b, repo_c) = (repo.clone(), repo.clone(), repo.clone());
        let mergeable = file.mergeable();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(30.))
            .text_size(theme::font_small())
            .child(ui::file_icon(file_icons::for_file(&name)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().flex().items_baseline().gap(px(6.)).child(div().flex_none().text_size(theme::font_size()).text_color(theme::red_text()).child(name)).child(
                        div().min_w_0().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir),
                    ))
                    .child(div().text_size(theme::font_tiny()).text_color(theme::muted()).child(sides)),
            )
            .child(
                ui::small_button(id("ours"), "Accept Yours")
                    .when(busy, |b| b.opacity(0.45))
                    .when(!busy, |b| b.on_click(action(ConflictAction::Accept { repo: repo_a, path: file.path.clone(), side: MergeSide::Ours }))),
            )
            .child(
                ui::small_button(id("theirs"), "Accept Theirs")
                    .when(busy, |b| b.opacity(0.45))
                    .when(!busy, |b| b.on_click(action(ConflictAction::Accept { repo: repo_b, path: file.path.clone(), side: MergeSide::Theirs }))),
            )
            .child(
                ui::small_button(id("merge"), "Merge…")
                    .when(busy || !mergeable, |b| b.opacity(0.45))
                    .when(!mergeable, |b| {
                        b.tooltip(|window, cx| Tooltip::new("One side deleted this file: accept yours or theirs").build(window, cx))
                    })
                    .when(!busy && mergeable, |b| b.on_click(action(ConflictAction::Merge { repo: repo_c, path: file.path.clone() }))),
            )
    }

    fn render_repo(&self, ix: usize, repo: &RepoRoot, state: &InProgress, multi: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy;
        let done = state.files.is_empty();
        let asking = self.confirm_abort == Some(ix);
        let files = state.files.iter().enumerate().map(|(n, file)| self.render_file(repo, file, ix * 10_000 + n, cx).into_any_element()).collect::<Vec<_>>();
        let (repo_continue, repo_abort) = (repo.clone(), repo.clone());
        let heading = if multi { format!("{} · {}", repo.name, state.title) } else { state.title.clone() };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(heading))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .p(px(8.))
                    .rounded(theme::radius())
                    .bg(theme::input_bg())
                    .when(done, |list| {
                        list.child(div().text_size(theme::font_small()).text_color(theme::green_text()).child(match state.operation {
                            api::Operation::Rebase => "All conflicts are resolved. Continue the rebase to go on with the next commit.",
                            _ => "All conflicts are resolved. Commit to finish.",
                        }))
                    })
                    .children(files),
            )
            .child(if asking {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().text_size(theme::font_small()).text_color(theme::text_soft()).child(
                        "Abort? The branch and its files go back to how they were before it started; what you resolved so far is lost.",
                    ))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(ui::button(ui::eid("conflict-abort-no", ix), "Keep Going", ui::ButtonKind::Secondary, false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.confirm_abort = None;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                ui::button(ui::eid("conflict-abort-yes", ix), abort_label(state), ui::ButtonKind::Danger, false)
                                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(ConflictAction::Abort(repo_abort.clone())))),
                            ),
                    )
            } else {
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(ui::button(ui::eid("conflict-abort", ix), abort_label(state), ui::ButtonKind::Danger, busy).when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_abort = Some(ix);
                            cx.notify();
                        }))
                    }))
                    .child(
                        ui::button(ui::eid("conflict-continue", ix), continue_label(state), ui::ButtonKind::Primary(accent), busy || !done)
                            .when(!done, |b| {
                                b.tooltip(|window, cx| Tooltip::new("Resolve every conflict first").build(window, cx))
                            })
                            .when(!busy && done, |b| b.on_click(cx.listener(move |_, _, _, cx| cx.emit(ConflictAction::Continue(repo_continue.clone()))))),
                    )
            })
    }
}

impl Render for ConflictsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reading = self.repos.iter().all(|(_, s)| s.is_none()) && self.busy;
        let shown: Vec<(usize, RepoRoot, InProgress)> =
            self.repos.iter().enumerate().filter_map(|(ix, (repo, state))| state.clone().map(|s| (ix, repo.clone(), s))).collect();
        let multi = self.repos.len() > 1;
        let sections: Vec<AnyElement> = shown.iter().map(|(ix, repo, state)| self.render_repo(*ix, repo, state, multi, cx).into_any_element()).collect();
        let content = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .pt(px(6.))
            .when(reading, |c| c.child(div().text_color(theme::muted()).child("Reading…")))
            .when(!reading && shown.is_empty(), |c| c.child(div().text_color(theme::muted()).child("Nothing is in progress any more.")))
            .when(!shown.is_empty(), |c| {
                c.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(
                    "Accept a whole file as one side has it, or open Merge… to combine them line by line. \
                     Yours is on the left of the merge window, theirs on the right.",
                ))
            })
            .child(div().id("conflicts-list").flex().flex_col().gap(px(16.)).max_h(px(460.)).overflow_y_scroll().track_scroll(&self.scroll).children(sections))
            .child(ui::dialog_footer(ui::cancel_button("conflicts-close", "Close", false)));
        ui::fade_in("conflicts-dialog", content)
    }
}
