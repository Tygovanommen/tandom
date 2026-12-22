//! "New branch…": can create the branch in several repos at once (the title bar's branches popup
//! does that for every repo of the ticket, as PhpStorm does for its repositories) and can start
//! from another branch ("New Branch from 'x'…").
//!
//! The branches popup also uses it for "Rename…" of a branch (`start` is the old name) and for
//! "Checkout Tag or Revision…" (in every repo of the ticket).

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api;

use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::{theme, ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchMode {
    New,
    /// Renames branch `start` (one repo).
    Rename,
    /// Checks out a branch, tag or commit in each repo.
    Revision,
}

pub enum BranchEvent {
    /// The branch was created, renamed or checked out; one line for the user.
    Done(String),
}

pub struct BranchDialog {
    /// Rename uses the first; New and Revision run in each.
    repos: Vec<RepoRoot>,
    /// New: the branch to start from; `None` is the current commit. Rename: the old name.
    start: Option<String>,
    mode: BranchMode,
    current: Option<String>,
    input: Entity<InputState>,
    busy: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BranchEvent> for BranchDialog {}

impl BranchDialog {
    pub fn new(
        repos: Vec<RepoRoot>,
        mode: BranchMode,
        current: Option<String>,
        start: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = match mode {
            BranchMode::New => "feature/my-branch",
            BranchMode::Rename => "New name",
            BranchMode::Revision => "Branch, tag or commit hash",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        if let (BranchMode::Rename, Some(old)) = (mode, &start) {
            input.update(cx, |input, cx| input.set_value(old.clone(), window, cx));
        }
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.confirm(window, cx),
            _ => {}
        })];
        BranchDialog { repos, start, mode, current, input, busy: false, error: None, _subscriptions: subscriptions }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).value().trim().to_string();
        self.run(name, window, cx);
    }

    fn run(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || name.is_empty() {
            return;
        }
        let repos = self.repos.clone();
        let start = self.start.clone();
        let mode = self.mode;
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let multi = repos.len() > 1;
            let results = cx
                .background_spawn(async move {
                    let run = |dir: &std::path::Path| match (mode, &start) {
                        (BranchMode::New, Some(start)) => api::git_create_branch_from(dir, &name, start),
                        (BranchMode::New, None) => api::git_create_branch(dir, &name),
                        (BranchMode::Rename, Some(old)) => api::git_rename_branch(dir, old, &name),
                        (BranchMode::Rename, None) => api::git_rename_branch(dir, "", &name),
                        (BranchMode::Revision, _) => api::git_checkout_revision(dir, &name),
                    };
                    match mode {
                        BranchMode::New | BranchMode::Revision => repos.iter().map(|r| (r.name.clone(), run(&r.dir))).collect::<Vec<_>>(),
                        BranchMode::Rename => {
                            repos.first().map(|r| vec![(r.name.clone(), run(&r.dir))]).unwrap_or_default()
                        }
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                let line = |repo: &str, text: &str| if multi { format!("{repo}: {text}") } else { text.to_string() };
                let done: Vec<String> = results.iter().filter_map(|(repo, r)| r.as_ref().ok().map(|t| line(repo, t))).collect();
                let failed: Vec<String> = results.iter().filter_map(|(repo, r)| r.as_ref().err().map(|e| line(repo, &e.message))).collect();
                if done.is_empty() {
                    this.error = Some(failed.join("\n").into());
                } else {
                    // Some repos did it: report everything in the card, the dialog closes.
                    cx.emit(BranchEvent::Done(done.into_iter().chain(failed).collect::<Vec<_>>().join("  ·  ")));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for BranchDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy;
        let typed = !self.input.read(cx).value().trim().is_empty();
        let current = self.current.clone();

        let names = self.repos.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(" and ");
        let note = match self.mode {
            BranchMode::New => {
                let starts = match (&self.start, &current) {
                    (Some(start), _) => format!("Starts at {start} and is checked out."),
                    (None, Some(branch)) if self.repos.len() == 1 => format!("Starts at the current commit of {branch}."),
                    _ => "Starts at the current commit.".to_string(),
                };
                let where_ = if self.repos.len() > 1 { format!(" Created in {names}.") } else { String::new() };
                format!("{starts}{where_} Your local changes come along.")
            }
            BranchMode::Rename => {
                let old = self.start.clone().unwrap_or_default();
                format!("Renames the local branch {old} in {names}. The branch on the remote keeps its name.")
            }
            BranchMode::Revision => {
                let where_ = if self.repos.len() > 1 { format!(" in {names}") } else { String::new() };
                format!("Enter reference (branch, tag) name or commit hash. Checked out{where_}; anything but a local branch as a detached HEAD. If local changes are in the way git refuses; nothing is discarded.")
            }
        };

        let disabled = busy || !typed;
        let label = match (self.mode, busy) {
            (BranchMode::New, false) => "Create branch",
            (BranchMode::New, true) => "Creating…",
            (BranchMode::Rename, false) => "Rename",
            (BranchMode::Rename, true) => "Renaming…",
            (BranchMode::Revision, false) => "Checkout",
            (BranchMode::Revision, true) => "Checking out…",
        };
        let content = div()
            .flex()
            .flex_col()
            .pt(px(6.))
            .gap(px(12.))
            .child(Input::new(&self.input).id("branch-input").disabled(busy))
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(note))
            .when_some(self.error.clone(), |col, error| {
                col.child(ui::error_text(error).id("branch-error").test_support())
            })
            .child(
                ui::dialog_footer(ui::cancel_button("branch-cancel", "Cancel", busy)).child(
                    ui::button("branch-create", label, ui::ButtonKind::Primary(accent), disabled)
                        .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))),
                ),
            );
        ui::fade_in("branch-dialog", content)
    }
}
