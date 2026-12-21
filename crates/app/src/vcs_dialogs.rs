//! The small dialogs of the git workflow, after PhpStorm's: Update Project (merge or rebase,
//! remembered; only shown when a branch can not be fast-forwarded), Push (what goes where, per repo), Reset Current Branch to Here (the four modes) and the file
//! list of "Compare with current".
//! They only collect the choice; the shell runs git.

use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, FileChange, Outgoing, UpdateMethod};
use tandom_core::gitlog::ResetMode;

use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::shell::change_word;
use crate::{file_icons, theme, ui};

// ----- Update Project ------------------------------------------------------------------------

pub enum UpdateEvent {
    Run(UpdateMethod),
}

pub struct UpdateDialog {
    /// Repo name and its branch.
    repos: Vec<(String, String)>,
    method: UpdateMethod,
    /// The ticket's "Update from base branch" rather than Update Project.
    from_base: bool,
}

impl EventEmitter<UpdateEvent> for UpdateDialog {}

impl UpdateDialog {
    pub fn new(repos: Vec<(String, String)>, method: UpdateMethod) -> Self {
        UpdateDialog { repos, method, from_base: false }
    }

    /// A ticket's "Update from base branch": `repos` is each repo with "branch ← base". Merge is
    /// chosen, as a rebase of a pushed branch can not be pushed again without force.
    pub fn from_base(repos: Vec<(String, String)>) -> Self {
        UpdateDialog { repos, method: UpdateMethod::Merge, from_base: true }
    }
}

/// A radio row with a title and a line of detail under it.
fn radio(id: &'static str, on: bool, accent: Hsla, title: &'static str, detail: &'static str) -> impl ui::Clickable {
    ui::radio(id, on, false, accent, div().flex().flex_col().child(title).child(div().text_size(theme::font_small()).text_color(theme::muted()).child(detail)))
}

impl Render for UpdateDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let method = self.method;
        let repos = self.repos.iter().map(|(name, branch)| {
            div()
                .flex()
                .gap(px(8.))
                .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                .child(div().min_w_0().truncate().font_family(mono.clone()).text_size(theme::font_small()).text_color(theme::text_soft()).child(branch.clone()))
        });
        let content = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .pt(px(6.))
            .child(div().text_color(theme::text_soft()).child(match (self.from_base, self.repos.len() == 1) {
                (true, _) => "Bring in what was added to the base branch since the worktree started. The base is fetched first.",
                (false, true) => "This branch and its remote both have new commits, so it can not simply be fast-forwarded.",
                (false, false) => "These branches and their remotes both have new commits, so they can not simply be fast-forwarded.",
            }))
            .child(div().flex().flex_col().gap(px(4.)).children(repos))
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child("Update type"))
            .child(
                radio("update-merge", method == UpdateMethod::Merge, accent, "Merge", if self.from_base {
                    "Merge the base branch into the worktree's branch."
                } else {
                    "Merge the incoming changes into the current branch."
                })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.method = UpdateMethod::Merge;
                        cx.notify();
                    })),
            )
            .child(
                radio("update-rebase", method == UpdateMethod::Rebase, accent, "Rebase", if self.from_base {
                    "Replay the worktree's commits on top of the base. A branch that was pushed can then only be pushed with force, which Tandom never does."
                } else {
                    "Rebase the current branch on top of the incoming changes."
                })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.method = UpdateMethod::Rebase;
                        cx.notify();
                    })),
            )
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(if self.from_base {
                "Merge and rebase do not start with uncommitted changes. On a conflict you resolve it or abort, which puts everything back."
            } else {
                "Merge and rebase do not start with uncommitted changes. On a conflict you resolve it or abort, which puts everything back. \
                 The choice is remembered for next time."
            }))
            .child(
                ui::dialog_footer(ui::cancel_button("update-cancel", "Cancel", false))
                    .child(
                        ui::button("update-confirm", "Update", ui::ButtonKind::Primary(accent), false)
                            .on_click(cx.listener(|this, _, _, cx| cx.emit(UpdateEvent::Run(this.method)))),
                    ),
            );
        ui::fade_in("update-dialog", content)
    }
}

// ----- Push ------------------------------------------------------------------------------------

pub enum PushEvent {
    Run(Vec<RepoRoot>),
}

pub struct PushDialog {
    /// Per repo: `None` while reading.
    repos: Vec<(RepoRoot, Option<Result<Outgoing, String>>)>,
    scroll: ScrollHandle,
}

impl EventEmitter<PushEvent> for PushDialog {}

impl PushDialog {
    /// `branch`: a local branch to push (the branches popup's "Push…" of a branch that is not
    /// checked out); `None` pushes the current branch of each repo.
    pub fn new(repos: Vec<RepoRoot>, branch: Option<String>, cx: &mut Context<Self>) -> Self {
        let dirs: Vec<_> = repos.iter().map(|r| r.dir.clone()).collect();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    dirs.iter()
                        .map(|d| match &branch {
                            Some(branch) => api::git_outgoing_of(d, branch),
                            None => api::git_outgoing(d),
                        })
                        .map(|r| r.map_err(|e| e.message))
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                for (slot, result) in this.repos.iter_mut().zip(read) {
                    slot.1 = Some(result);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        PushDialog { repos: repos.into_iter().map(|r| (r, None)).collect(), scroll: ScrollHandle::new() }
    }

    /// The repos that have something to push.
    fn to_push(&self) -> Vec<RepoRoot> {
        self.repos
            .iter()
            .filter(|(_, out)| matches!(out, Some(Ok(o)) if !o.commits.is_empty() || o.new_branch))
            .map(|(r, _)| r.clone())
            .collect()
    }
}

impl Render for PushDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let loading = self.repos.iter().any(|(_, o)| o.is_none());
        let to_push = self.to_push();
        let sections = self.repos.iter().map(|(repo, out)| {
            let head = div().flex().items_center().gap(px(8.)).child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(repo.name.clone()));
            let body: AnyElement = match out {
                None => div().text_color(theme::muted()).child("Reading…").into_any_element(),
                Some(Err(message)) => ui::error_text(message.clone()).into_any_element(),
                Some(Ok(o)) => div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(theme::font_small())
                            .text_color(theme::text_soft())
                            .child(format!("{} → {}{}", o.branch, o.target, if o.new_branch { "  (new)" } else { "" })),
                    )
                    .when(o.commits.is_empty(), |c| {
                        c.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(if o.new_branch {
                            "No new commits; creates the branch on the remote."
                        } else {
                            "Nothing to push."
                        }))
                    })
                    .children(o.commits.iter().map(|c| {
                        let (hash, subject) = c.split_once(' ').unwrap_or((c.as_str(), ""));
                        div()
                            .flex()
                            .gap(px(8.))
                            .text_size(theme::font_small())
                            .child(div().flex_none().font_family(mono.clone()).text_color(theme::hsla(crate::branch_popup::PULL_BLUE)).child(hash.to_string()))
                            .child(div().min_w_0().truncate().child(subject.to_string()))
                    }))
                    .into_any_element(),
            };
            div().flex().flex_col().gap(px(4.)).child(head.child(div())).child(body)
        });
        let disabled = loading || to_push.is_empty();
        let content = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .pt(px(6.))
            .child(
                ui::well()
                    .id("push-list")
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(10.))
                    .children(sections),
            )
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child("Never forced: when the remote has new commits the push is refused and nothing changes."))
            .child(
                ui::dialog_footer(ui::cancel_button("push-cancel", "Cancel", false))
                    .child(
                        ui::button("push-confirm", "Push", ui::ButtonKind::Primary(accent), disabled)
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, _, cx| cx.emit(PushEvent::Run(this.to_push()))))),
                    ),
            );
        ui::fade_in("push-dialog", content)
    }
}

// ----- Compare with current ----------------------------------------------------------------------

pub enum CompareEvent {
    Open(FileChange),
}

/// The files that differ between a branch and the current HEAD (or, with `working_tree`, the
/// files on disk: "Show Diff with Working Tree"); a click opens the diff.
pub struct CompareDialog {
    files: Option<Result<Vec<FileChange>, String>>,
    working_tree: bool,
    scroll: ScrollHandle,
}

impl EventEmitter<CompareEvent> for CompareDialog {}

impl CompareDialog {
    pub fn new(repo: RepoRoot, branch: String, working_tree: bool, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if working_tree {
                        api::git_diff_with_working_tree(&repo.dir, &branch).map_err(|e| e.message)
                    } else {
                        api::git_compare_with(&repo.dir, &branch).map_err(|e| e.message)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.files = Some(result);
                cx.notify();
            })
            .ok();
        })
        .detach();
        CompareDialog { files: None, working_tree, scroll: ScrollHandle::new() }
    }
}

impl Render for CompareDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match &self.files {
            None => div().text_color(theme::muted()).child("Comparing…").into_any_element(),
            Some(Err(message)) => div().text_color(theme::red_text()).child(message.clone()).into_any_element(),
            Some(Ok(files)) if files.is_empty() => div().text_color(theme::muted()).child("No files differ.").into_any_element(),
            Some(Ok(files)) => {
                let current = if self.working_tree { "only on disk" } else { "only in current" };
                let rows = files.iter().enumerate().map(|(ix, file)| {
                    let (word, colour) = match file.kind.as_str() {
                        // As seen from the branch: "A" is only in the current branch (or on disk).
                        "A" => (current, theme::green_text()),
                        "D" => ("only in branch", theme::red_text()),
                        _ => change_word(&file.kind),
                    };
                    let name = file.path.rsplit('/').next().unwrap_or_default().to_string();
                    let open = file.clone();
                    ui::menu_row(ui::eid("compare-file", ix), false)
                        .child(ui::file_icon(file_icons::for_file(&name)))
                        .child(div().flex_1().min_w_0().truncate().text_color(colour).child(file.path.clone()))
                        .child(ui::menu_hint(word))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(CompareEvent::Open(open.clone()))))
                });
                div()
                    .id("compare-list")
                    .flex()
                    .flex_col()
                    .max_h(px(380.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .into_any_element()
            }
        };
        let count = match &self.files {
            Some(Ok(files)) => format!("{} file(s) differ. Click one to see its diff.", files.len()),
            _ => String::new(),
        };
        let content = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(6.))
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(count))
            .child(body)
            .child(div().flex().justify_end().child(ui::button("compare-close", "Close", ui::ButtonKind::Secondary, false).on_click(|_, window, cx| window.close_dialog(cx))));
        ui::fade_in("compare-dialog", content)
    }
}

// ----- Reset Current Branch to Here -------------------------------------------------------------

pub enum ResetEvent {
    Confirm(ResetMode),
}

/// The body of the "Reset Current Branch to Here" dialog: the four modes, Mixed chosen, Hard
/// in red with what it destroys.
pub struct ResetDialog {
    branch: String,
    commit: String,
    mode: ResetMode,
}

impl EventEmitter<ResetEvent> for ResetDialog {}

impl ResetDialog {
    pub fn new(branch: String, commit: String) -> Self {
        ResetDialog { branch, commit, mode: ResetMode::Mixed }
    }
}

impl Render for ResetDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let options = [
            (ResetMode::Soft, "Soft", "The changes of the later commits become staged changes. Your local changes stay."),
            (ResetMode::Mixed, "Mixed", "The changes of the later commits become unstaged local changes. Your local changes stay."),
            (ResetMode::Keep, "Keep", "The later commits are dropped. Your local changes stay; git refuses when they are in the way."),
            (ResetMode::Hard, "Hard", "The later commits and ALL your local changes to tracked files are thrown away. This can not be undone."),
        ];
        let rows = options.into_iter().map(|(mode, name, text)| {
            let on = self.mode == mode;
            let danger = mode == ResetMode::Hard;
            ui::clickable(SharedString::from(format!("reset-mode-{name}")))
                .flex()
                .gap(px(10.))
                .p(px(8.))
                .rounded(theme::radius())
                .cursor_pointer()
                .border_1()
                .border_color(if on { accent } else { theme::border_input() })
                .when(on, |r| r.bg(theme::raised()))
                .hover(|r| r.bg(theme::raised()))
                .child(ui::radio_mark(on, accent).mt(px(1.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .whitespace_normal()
                        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(if danger { theme::red_text() } else { theme::text() }).child(name))
                        .child(div().text_size(theme::font_small()).text_color(theme::text_soft()).child(text)),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mode = mode;
                    cx.notify();
                }))
        });
        let hard = self.mode == ResetMode::Hard;
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .text_color(theme::text_soft())
                    .child(format!("Move {} back to {}. Commits after it are no longer on the branch.", self.branch, self.commit)),
            )
            .child(div().flex().flex_col().gap(px(6.)).children(rows))
            .child(
                ui::dialog_footer(ui::cancel_button("reset-cancel", "Cancel", false))
                    .child(
                        ui::button("reset-confirm", if hard { "Reset and Discard" } else { "Reset" }, if hard { ui::ButtonKind::Danger } else { ui::ButtonKind::Primary(accent) }, false)
                            .on_click(cx.listener(|this, _, _, cx| cx.emit(ResetEvent::Confirm(this.mode)))),
                    ),
            )
    }
}
