//! The New workspace dialog: a name, and the repos it starts with. Each repo is a git URL to
//! clone or a folder with a clone that is already on disk (moved into the workspace). Names
//! are filled in from the URL or folder until the user types their own.
//!
//! The same screen edits a workspace (workspace menu > Edit workspace…): its name is fixed (it is
//! in the title), the repos it has are listed read-only and can be marked for removal (their clone
//! is moved out of the workspace, never deleted), and new ones are added as above. Under "Worktree
//! settings", folded until it is clicked, is all that a new worktree gets: the name of its branch, per repo the files copied
//! from main and the setup command that runs in it (`composer install`), and a button to the ports
//! and databases they get (`isolate_dialog.rs`), and the issue tracker. A plain folder that is a git checkout gets only that: it
//! has no repos to add or remove.

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, NewRepo, RepoKind, RepoSource, Workspace};
use tandom_core::config::DEFAULT_BRANCH_PATTERN;

use crate::access;
use crate::theme::px;
use crate::{assets, collapse, theme, ui};

pub enum NewWorkspaceEvent {
    /// The workspace exists on disk now (possibly with warnings, which the dialog keeps showing).
    Created(Workspace),
    /// Edit workspace changed the workspace on disk (possibly with notes and warnings, which the
    /// dialog keeps showing).
    Edited,
    /// "Change…" of "Ports and databases" was clicked: open that dialog on top of this one.
    Isolate,
}

// one per dialog: its size does not matter
#[allow(clippy::large_enum_variant)]
enum Mode {
    Create {
        projects_dir: PathBuf,
        /// Names of the workspaces that exist, to say so before trying.
        taken: Vec<String>,
    },
    Edit {
        ws: Workspace,
        /// The repos it has, in the order of its main folder.
        existing: Vec<ExistingRow>,
        /// The issue tracker link (`issueUrl`), and what it was when the dialog opened.
        issue: Entity<InputState>,
        issue_was: String,
        /// The branch of new worktrees (`branchPattern`), and what it was; `None` until read.
        branch: Entity<InputState>,
        branch_was: Option<String>,
        /// Which ports and databases new worktrees get, in a line; `None` until read.
        isolation: Option<SharedString>,
    },
}

/// A repo the edited workspace already has: shown read-only, can be marked for removal.
struct ExistingRow {
    name: String,
    /// Its URL (or folder), filled in once read.
    source: Entity<InputState>,
    /// Tickets with their own worktree of it; removing the repo removes those.
    worktrees: Vec<String>,
    removing: bool,
    /// What git ignores in those worktrees and is deleted with them, read when the repo is marked
    /// for removal; `None` until then.
    losses: Option<Vec<String>>,
    /// Its setup command, run in each new worktree of it, and what it was when read.
    setup: Entity<InputState>,
    setup_was: String,
    /// What each new worktree of it gets copied from main, with commas between, and what it was;
    /// `None` until read.
    copy: Entity<InputState>,
    copy_was: Option<String>,
}

struct RepoRow {
    /// Stable while rows are added and removed (the folder picker answers later).
    id: u64,
    name: Entity<InputState>,
    source: Entity<InputState>,
    /// The user typed the name: it is no longer filled in from the source.
    name_touched: bool,
    /// What the source field holds, read when it changed.
    parsed: Option<RepoSource>,
    /// Why that folder can not be moved into the workspace (a worktree, a link, ...).
    refused: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

enum Phase {
    Editing,
    /// Running; the step the core reported last.
    Creating(SharedString),
    Failed(SharedString),
    /// Done, with things the user should know about: where removed clones went, and warnings.
    Done {
        notes: Vec<SharedString>,
        warnings: Vec<SharedString>,
    },
}

pub struct NewWorkspaceDialog {
    mode: Mode,
    name: Entity<InputState>,
    name_touched: bool,
    /// "Worktree settings" is unfolded.
    settings_open: bool,
    rows: Vec<RepoRow>,
    next_row: u64,
    phase: Phase,
    _progress: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NewWorkspaceEvent> for NewWorkspaceDialog {}

impl NewWorkspaceDialog {
    pub fn new(projects_dir: PathBuf, taken: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::with_mode(Mode::Create { projects_dir, taken }, window, cx);
        this.add_row(window, cx);
        this
    }

    /// Edit workspace: `ws` is a workspace, or a plain folder that can have worktrees (then only
    /// what its new worktrees get can be edited).
    pub fn edit(ws: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let main = ws.tickets.iter().find(|t| t.is_main);
        let existing: Vec<ExistingRow> = main
            .map(|main| main.repos.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|repo| {
                let source = cx.new(|cx| InputState::new(window, cx));
                source.update(cx, |input, cx| input.set_value(repo.dir.display().to_string(), window, cx));
                let worktrees = ws
                    .tickets
                    .iter()
                    .filter(|t| {
                        !t.is_main && t.repos.iter().any(|r| r.name == repo.name && r.kind == RepoKind::Worktree)
                    })
                    .map(|t| t.name.clone())
                    .collect();
                let setup = cx.new(|cx| InputState::new(window, cx).placeholder("For example npm ci"));
                let copy = cx.new(|cx| InputState::new(window, cx).placeholder("Nothing"));
                ExistingRow {
                    name: repo.name.clone(),
                    source,
                    worktrees,
                    removing: false,
                    losses: None,
                    setup,
                    setup_was: String::new(),
                    copy,
                    copy_was: None,
                }
            })
            .collect();
        let ws_name = ws.name.clone();
        let read = ws.clone();
        let issue_was = ws.issue_url.clone().unwrap_or_default();
        let issue = cx.new(|cx| InputState::new(window, cx).placeholder("https://acme.atlassian.net/browse/{ticket}"));
        issue.update(cx, |input, cx| input.set_value(issue_was.clone(), window, cx));
        let issue_changed = cx.subscribe_in(&issue, window, |this: &mut Self, _, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                this.edited(cx);
            }
        });
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_BRANCH_PATTERN));
        let fields_changed: Vec<Subscription> = existing
            .iter()
            .flat_map(|row| [&row.setup, &row.copy])
            .chain([&branch])
            .map(|input| {
                cx.subscribe_in(input, window, |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.edited(cx),
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    _ => {}
                })
            })
            .collect();
        let mut this = Self::with_mode(Mode::Edit { ws, existing, issue, issue_was, branch, branch_was: None, isolation: None }, window, cx);
        this._subscriptions.push(issue_changed);
        this._subscriptions.extend(fields_changed);
        this.name.update(cx, |input, cx| input.set_value(ws_name, window, cx));
        this.name_touched = true;
        // URLs come from the config or git: off the UI thread.
        cx.spawn_in(window, async move |this, cx| {
            let (sources, setups, copies, pattern) = cx
                .background_spawn(async move {
                    (api::repo_sources(&read), api::setup_commands(&read), api::copy_lists(&read), api::branch_pattern(&read))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if let Mode::Edit { existing, branch, branch_was, .. } = &mut this.mode {
                    if branch.read(cx).value().trim().is_empty() {
                        branch.update(cx, |input, cx| input.set_value(pattern.clone(), window, cx));
                    }
                    *branch_was = Some(pattern);
                    for (name, list) in copies {
                        if let Some(row) = existing.iter_mut().find(|row| row.name == name) {
                            let list = list.join(", ");
                            if row.copy.read(cx).value().trim().is_empty() {
                                row.copy.update(cx, |input, cx| input.set_value(list.clone(), window, cx));
                            }
                            row.copy_was = Some(list);
                        }
                    }
                    for (name, source) in sources {
                        if let Some(row) = existing.iter().find(|row| row.name == name) {
                            row.source.update(cx, |input, cx| input.set_value(source, window, cx));
                        }
                    }
                    for (name, setup) in setups {
                        if let Some(row) = existing.iter_mut().find(|row| row.name == name) {
                            // not when the user typed one meanwhile
                            if row.setup.read(cx).value().trim().is_empty() {
                                row.setup.update(cx, |input, cx| input.set_value(setup.clone(), window, cx));
                            }
                            row.setup_was = setup;
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        this.read_isolation(cx);
        this
    }

    /// Reads which ports and databases new worktrees get: when it opens, and after they were changed.
    pub fn read_isolation(&mut self, cx: &mut Context<Self>) {
        let Some((ws, _)) = self.editing() else {
            return;
        };
        let ws = ws.clone();
        cx.spawn(async move |this, cx| {
            let summary = cx.background_spawn(async move { api::plans(&ws).summary() }).await;
            this.update(cx, |this, cx| {
                if let Mode::Edit { isolation, .. } = &mut this.mode {
                    *isolation = Some(summary.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn with_mode(mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("acme"));
        let subscriptions =
            vec![cx.subscribe_in(&name, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    // set_value (filling it in) does not emit Change: this is the user typing
                    this.name_touched = !input.read(cx).value().trim().is_empty();
                    this.edited(cx);
                }
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                _ => {}
            })];
        NewWorkspaceDialog {
            mode,
            name,
            name_touched: false,
            settings_open: false,
            rows: Vec::new(),
            next_row: 0,
            phase: Phase::Editing,
            _progress: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_name(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |name, cx| name.focus(window, cx));
    }

    /// True while cloning: the dialog must not be closed then.
    pub fn is_busy(&self) -> bool {
        matches!(self.phase, Phase::Creating(_))
    }

    fn editing(&self) -> Option<(&Workspace, &[ExistingRow])> {
        match &self.mode {
            Mode::Edit { ws, existing, .. } => Some((ws, existing)),
            Mode::Create { .. } => None,
        }
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_row;
        self.next_row += 1;
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("repo name"));
        let source = cx.new(|cx| InputState::new(window, cx).placeholder("git@github.com:org/backend.git or a folder"));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let touched = !input.read(cx).value().trim().is_empty();
                    if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                        row.name_touched = touched;
                    }
                    this.edited(cx);
                }
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&source, window, move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.source_changed(id, window, cx),
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                _ => {}
            }),
        ];
        if self.editing().is_some() {
            source.update(cx, |source, cx| source.focus(window, cx));
        }
        self.rows.push(RepoRow {
            id,
            name,
            source,
            name_touched: false,
            parsed: None,
            refused: None,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    fn remove_row(&mut self, id: u64, cx: &mut Context<Self>) {
        // a new workspace keeps one row to type in; an edit may add none
        if self.rows.len() > 1 || self.editing().is_some() {
            self.rows.retain(|r| r.id != id);
            self.edited(cx);
        }
    }

    /// Marks a repo of the edited workspace for removal, or takes the mark back.
    fn toggle_removing(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Mode::Edit { ws, existing, .. } = &mut self.mode {
            if let Some(row) = existing.get_mut(ix) {
                row.removing = !row.removing;
                row.losses = None;
                if row.removing && !row.worktrees.is_empty() {
                    let (ws, name) = (ws.clone(), row.name.clone());
                    cx.spawn(async move |this, cx| {
                        let repo = name.clone();
                        let losses = cx.background_spawn(async move { tandom_core::workspace_ops::removal_losses(&ws, &repo) }).await;
                        this.update(cx, |this, cx| {
                            if let Mode::Edit { existing, .. } = &mut this.mode {
                                if let Some(row) = existing.iter_mut().find(|row| row.name == name && row.removing) {
                                    row.losses = Some(losses);
                                    cx.notify();
                                }
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
            }
        }
        self.edited(cx);
    }

    /// Any edit clears an error from the last try.
    fn edited(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Editing;
        }
        cx.notify();
    }

    /// Reads the source again and fills in the names the user did not type.
    fn source_changed(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.rows.iter().position(|r| r.id == id) == Some(0);
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id) else {
            return;
        };
        let text = row.source.read(cx).value().trim().to_string();
        // a few stats; cheap enough to do on each key
        row.parsed = api::parse_repo_source(&text);
        row.refused = match &row.parsed {
            Some(RepoSource::Folder(path)) => api::check_adoptable(path).err().map(Into::into),
            _ => None,
        };
        let names = api::suggest_names(&text);
        if !row.name_touched {
            row.name.update(cx, |input, cx| input.set_value(names.repo.clone(), window, cx));
        }
        if first && !self.name_touched {
            self.name.update(cx, |input, cx| input.set_value(names.workspace, window, cx));
        }
        self.edited(cx);
    }

    /// The system's folder picker for a repo's source.
    fn browse(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a folder with a git clone".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(paths))) => {
                    let Some(dir) = paths.into_iter().next() else {
                        return;
                    };
                    if let Some(row) = this.rows.iter().find(|r| r.id == id) {
                        row.source
                            .update(cx, |input, cx| input.set_value(dir.to_string_lossy().into_owned(), window, cx));
                        this.source_changed(id, window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    this.phase = Phase::Failed(
                        format!("The folder picker could not be opened ({error}). Type the path instead.").into(),
                    );
                    cx.notify();
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    fn name_text(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_string()
    }

    /// The rows that have a source: name and source as typed, and what the source is.
    fn filled(&self, cx: &App) -> Vec<(String, String, Option<RepoSource>, Option<SharedString>)> {
        self.rows
            .iter()
            .map(|row| {
                let name = row.name.read(cx).value().trim().to_string();
                let source = row.source.read(cx).value().trim().to_string();
                (name, source, row.parsed.clone(), row.refused.clone())
            })
            .filter(|(_, source, _, _)| !source.is_empty())
            .collect()
    }

    /// The new issue tracker link, when it was changed (empty: removed).
    fn issue_change(&self, cx: &App) -> Option<String> {
        let Mode::Edit { issue, issue_was, .. } = &self.mode else {
            return None;
        };
        let now = issue.read(cx).value().trim().to_string();
        (now != issue_was.trim()).then_some(now)
    }

    /// The setup commands that were changed, as (repo, command); empty: removed. Not those of
    /// repos marked for removal.
    fn setup_changes(&self, cx: &App) -> Vec<(String, String)> {
        let Some((_, existing)) = self.editing() else {
            return Vec::new();
        };
        existing
            .iter()
            .filter(|row| !row.removing)
            .filter_map(|row| {
                let now = row.setup.read(cx).value().trim().to_string();
                (now != row.setup_was.trim()).then(|| (row.name.clone(), now))
            })
            .collect()
    }

    /// The copy lists that were changed, as (repo, entries). Not those of repos marked for removal.
    fn copy_changes(&self, cx: &App) -> Vec<(String, Vec<String>)> {
        let Some((_, existing)) = self.editing() else {
            return Vec::new();
        };
        existing
            .iter()
            .filter(|row| !row.removing)
            .filter_map(|row| {
                let now = copy_entries(&row.copy.read(cx).value());
                (now != copy_entries(row.copy_was.as_deref()?)).then(|| (row.name.clone(), now))
            })
            .collect()
    }

    /// The new branch name of worktrees, when it was changed (empty: back to the default).
    fn branch_change(&self, cx: &App) -> Option<String> {
        let Mode::Edit { branch, branch_was: Some(was), .. } = &self.mode else {
            return None;
        };
        let now = branch.read(cx).value().trim().to_string();
        let same = now == was.trim() || (now.is_empty() && was.trim() == DEFAULT_BRANCH_PATTERN);
        (!same).then_some(now)
    }

    /// The edited workspace's repos marked for removal.
    fn removing(&self) -> Vec<String> {
        self.editing()
            .map(|(_, existing)| existing.iter().filter(|r| r.removing).map(|r| r.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Adding to a single-repo workspace while keeping its repo: main/ becomes main/<repo>.
    fn converting(&self, cx: &App) -> bool {
        self.editing().is_some_and(|(ws, _)| ws.single_repo)
            && self.removing().is_empty()
            && !self.filled(cx).is_empty()
    }

    /// Why the form can not be sent as it is; `None` when it can. An empty string: nothing to say yet.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        let filled = self.filled(cx);
        let removing = self.removing();
        match &self.mode {
            Mode::Create { taken, .. } => {
                let name = self.name_text(cx);
                if name.is_empty() {
                    return Some("".into());
                }
                if let Err(problem) = api::check_workspace_name(&name, taken.iter().map(String::as_str)) {
                    return Some(problem.into());
                }
                if filled.is_empty() {
                    return Some("Add a repo: a git URL to clone, or a folder with a clone.".into());
                }
            }
            Mode::Edit { ws, existing, .. } => {
                let issue = self.issue_change(cx);
                if let Some(url) = issue.as_deref().filter(|u| !u.is_empty()) {
                    if !(url.starts_with("https://") || url.starts_with("http://")) {
                        return Some("The tracker link must start with https://.".into());
                    }
                }
                let (branch, copies) = (self.branch_change(cx), self.copy_changes(cx));
                if let Some(Err(problem)) = branch.as_deref().filter(|b| !b.is_empty()).map(api::check_branch_pattern) {
                    return Some(problem.into());
                }
                if let Some(problem) = copies.iter().flat_map(|(_, list)| list).find_map(|entry| api::check_copy_entry(entry).err()) {
                    return Some(problem.into());
                }
                let same = issue.is_none() && branch.is_none() && copies.is_empty() && self.setup_changes(cx).is_empty();
                if filled.is_empty() && removing.is_empty() && same {
                    return Some("".into());
                }
                if existing.iter().any(|row| row.removing && !row.worktrees.is_empty() && row.losses.is_none()) {
                    return Some("Checking what the worktrees hold…".into());
                }
                if self.converting(cx) {
                    let checked_out: Vec<&str> =
                        existing.iter().flat_map(|r| r.worktrees.iter().map(String::as_str)).collect();
                    if !checked_out.is_empty() {
                        return Some(
                            format!(
                                "{} has its one repo in main/ itself and worktrees of it ({}). Finish those before adding repos.",
                                ws.name,
                                checked_out.join(", ")
                            )
                            .into(),
                        );
                    }
                }
            }
        }
        for (n, (repo, source, parsed, refused)) in filled.iter().enumerate() {
            if repo.is_empty() {
                return Some(format!("Give {source} a name.").into());
            }
            if let Err(problem) = api::check_repo_name(repo) {
                return Some(problem.into());
            }
            if filled[..n].iter().any(|(other, _, _, _)| other.eq_ignore_ascii_case(repo)) {
                return Some(format!("Two repos are called {repo}.").into());
            }
            if let Some((_, existing)) = self.editing() {
                if let Some(row) = existing.iter().find(|row| row.name.eq_ignore_ascii_case(repo)) {
                    return Some(if row.removing {
                        format!("{} is being removed; save that first, then add the new {repo}.", row.name).into()
                    } else {
                        format!("The workspace already has a repo called {}.", row.name).into()
                    });
                }
            }
            if parsed.is_none() {
                return Some(format!("{source} is not a folder, and does not look like a git URL.").into());
            }
            if let Some(refused) = refused {
                return Some(refused.clone());
            }
        }
        None
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Editing | Phase::Failed(_)) || self.problem(cx).is_some() {
            return;
        }
        let name = self.name_text(cx);
        let repos: Vec<NewRepo> = self
            .filled(cx)
            .into_iter()
            .filter_map(|(repo, _, parsed, _)| match parsed? {
                RepoSource::Url(url) => Some(NewRepo::Clone { name: repo, url }),
                RepoSource::Folder(path) => Some(NewRepo::Adopt { name: repo, path }),
            })
            .collect();
        let removing = self.removing();
        let issue = self.issue_change(cx);
        let setups = self.setup_changes(cx);
        let copies = self.copy_changes(cx);
        let branch = self.branch_change(cx);
        let job = match &self.mode {
            Mode::Create { projects_dir, .. } => Err(projects_dir.clone()),
            Mode::Edit { ws, .. } => Ok(ws.clone()),
        };
        self.phase = Phase::Creating(if job.is_ok() { "Saving…" } else { "Creating the workspace…" }.into());
        cx.notify();

        // Progress lines come from the background thread over a channel.
        let (tx, rx) = async_channel::unbounded::<String>();
        self._progress = Some(cx.spawn(async move |this, cx| {
            while let Ok(step) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.is_busy() {
                        this.phase = Phase::Creating(format!("{step}…").into());
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut progress = |step: &str| {
                        let _ = tx.send_blocking(step.to_string());
                    };
                    match job {
                        Err(projects_dir) => {
                            api::create_workspace_with_progress(&projects_dir, &name, &repos, &mut progress)
                                .map(|done| (NewWorkspaceEvent::Created(done.workspace), Vec::new(), done.warnings))
                        }
                        Ok(ws) => {
                            // first: git may refuse it, and then nothing was saved yet
                            if let Some(pattern) = &branch {
                                api::set_branch_pattern(&ws, pattern)?;
                            }
                            if let Some(url) = &issue {
                                api::set_issue_url(&ws.root, url)?;
                            }
                            if !setups.is_empty() {
                                api::set_setup_commands(&ws, &setups)?;
                            }
                            if !copies.is_empty() {
                                api::set_copy_lists(&ws, &copies)?;
                            }
                            if removing.is_empty() && repos.is_empty() {
                                return Ok((NewWorkspaceEvent::Edited, Vec::new(), Vec::new()));
                            }
                            api::edit_workspace(&ws, &removing, &repos, &mut progress)
                                .map(|done| (NewWorkspaceEvent::Edited, done.notes, done.warnings))
                        }
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((event, notes, warnings)) => {
                        let quiet = notes.is_empty() && warnings.is_empty();
                        this.phase = Phase::Done {
                            notes: notes.into_iter().map(Into::into).collect(),
                            warnings: warnings.into_iter().map(Into::into).collect(),
                        };
                        cx.emit(event);
                        if quiet {
                            window.close_dialog(cx);
                        }
                    }
                    Err(message) => this.phase = Phase::Failed(message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn issue_input(&self) -> Option<Entity<InputState>> {
        match &self.mode {
            // a plain folder's tracker link is not read anywhere
            Mode::Edit { ws, .. } if ws.folder => None,
            Mode::Edit { issue, .. } => Some(issue.clone()),
            Mode::Create { .. } => None,
        }
    }

    fn branch_input(&self) -> Option<Entity<InputState>> {
        match &self.mode {
            Mode::Edit { branch, .. } => Some(branch.clone()),
            Mode::Create { .. } => None,
        }
    }

    /// The line of "Ports and databases"; `None` for a new workspace.
    fn isolation_line(&self) -> Option<SharedString> {
        match &self.mode {
            Mode::Edit { isolation, .. } => Some(isolation.clone().unwrap_or_else(|| "Reading…".into())),
            Mode::Create { .. } => None,
        }
    }

    /// The "Worktree settings" box: what new worktrees get, and the issue tracker. Empty for a new workspace.
    fn worktree_rows(&self, busy: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (Some((_, existing)), Some(branch), Some(isolation)) = (self.editing(), self.branch_input(), self.isolation_line()) else {
            return Vec::new();
        };
        let group = || div().flex().flex_col().gap(px(10.)).px(px(12.)).py(px(10.));
        let mono = cx.theme().mono_font_family.clone();
        let input = |input: &Entity<InputState>, id: ElementId, label: String| {
            Input::new(input)
                .text_size(theme::font_size())
                .bg(theme::input_bg())
                .font_family(mono.clone())
                .id(id)
                .aria_label(label)
                .disabled(busy)
        };
        let mut rows = vec![group()
            .child(setting("Branch", input(&branch, "edit-ws-branch".into(), "Branch of new worktrees".into())))
            .into_any_element()];
        let several = existing.len() > 1;
        for (ix, row) in existing.iter().enumerate().filter(|(_, row)| !row.removing) {
            let named = |label: &str| if several { format!("{label}, {}", row.name) } else { label.to_string() };
            rows.push(
                group()
                    .when(several, |col| col.child(div().truncate().font_weight(FontWeight::MEDIUM).child(row.name.clone())))
                    .child(setting(
                        "Copy from main",
                        input(&row.copy, ui::eid("edit-ws-copy", ix), named("Copy from main")),
                    ))
                    .child(setting(
                        "Setup command",
                        input(&row.setup, ui::eid("edit-ws-setup", ix), named("Setup command")),
                    ))
                    .into_any_element(),
            );
        }
        rows.push(
            group()
                .child(setting(
                    "Ports and databases",
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .min_h(px(32.))
                        .child(div().id("edit-ws-isolation").flex_1().min_w_0().text_color(theme::muted()).child(isolation))
                        .child(
                            ui::button("edit-ws-isolate", "Change…", ui::ButtonKind::Secondary, busy)
                                .aria_label("Change the ports and databases of new worktrees")
                                .when(!busy, |b| b.on_click(cx.listener(|_, _, _, cx| cx.emit(NewWorkspaceEvent::Isolate)))),
                        ),
                ))
                .into_any_element(),
        );
        if let Some(issue) = self.issue_input() {
            rows.push(group().child(setting("Issue tracker", input(&issue, "edit-ws-issue".into(), "Issue tracker".into()))).into_any_element());
        }
        rows
    }

    /// Editing a plain folder: only what its new worktrees get can change.
    fn folder(&self) -> bool {
        self.editing().is_some_and(|(ws, _)| ws.folder)
    }

    /// The note under a repo row, indented to start under the source field.
    fn note(text: String, colour: Hsla) -> Div {
        div().pl(px(24.)).text_size(theme::font_small()).text_color(colour).truncate().child(access::prose(text))
    }

    /// The rows of the repos the edited workspace already has.
    fn existing_rows(&self, busy: bool, converting: bool, cx: &mut Context<Self>) -> Vec<Div> {
        let Some((ws, existing)) = self.editing() else {
            return Vec::new();
        };
        existing
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let note = if row.removing {
                    let mut text = "Moves out of the workspace (not deleted)".to_string();
                    if !row.worktrees.is_empty() {
                        let what = if ws.single_repo { "finishes worktree" } else { "removes its worktree in" };
                        text.push_str(&format!("; {what} {}", row.worktrees.join(", ")));
                    }
                    (text, theme::amber_text())
                } else if ws.single_repo && converting {
                    (format!("Moves from main/ to main/{}", row.name), theme::amber_text())
                } else if ws.single_repo {
                    ("In main/ itself".to_string(), theme::muted())
                } else {
                    (format!("In main/{}", row.name), theme::muted())
                };
                let (icon, tooltip_id) = if row.removing {
                    (assets::ICON_ROLLBACK, "edit-ws-keep")
                } else {
                    (assets::ICON_CLOSE, "edit-ws-remove")
                };
                // where a clone is says nothing new; what is about to happen to it does
                let note = (row.removing || converting).then_some(note);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(ui::glyph(assets::ICON_BRANCH, px(14.), theme::muted()))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .flex_1()
                                    .min_w_0()
                                    .when(row.removing, |d| d.opacity(0.5))
                                    .child(div().flex_none().max_w(px(260.)).truncate().font_weight(FontWeight::MEDIUM).child(row.name.clone()))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(theme::font_small())
                                            .text_color(theme::muted())
                                            .child(row.source.read(cx).value().to_string()),
                                    ),
                            )
                            .when(!ws.folder, |line| {
                                line.child(quiet(ui::eid(tooltip_id, ix), icon, busy).aria_label(format!("{} {}", if row.removing { "Keep" } else { "Remove" }, row.name)).when(!busy, |b| {
                                    b.on_click(cx.listener(move |this, _, _, cx| this.toggle_removing(ix, cx)))
                                }))
                            }),
                    )
                    .children(note.map(|(text, colour)| Self::note(text, colour)))
                    // the whole text: this is the one warning before these files are gone
                    .children(row.losses.iter().flatten().filter(|_| row.removing).map(|loss| {
                        div().pl(px(24.)).text_size(theme::font_tiny()).text_color(theme::red_text()).child(loss.clone())
                    }))
            })
            .collect()
    }
}

/// A row of the "Worktree settings" box: what it sets on the left, the field for it on the right.
fn setting(label: &'static str, content: impl IntoElement) -> Div {
    div()
        .flex()
        .gap(px(12.))
        .child(div().flex().flex_none().items_center().w(px(140.)).h(px(32.)).child(label))
        .child(div().flex_1().min_w_0().child(content))
}

/// The files and folders of a copy field, which has commas between them.
fn copy_entries(text: &str) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    for entry in text.split(',').map(str::trim).filter(|entry| !entry.is_empty()) {
        if !entries.iter().any(|have| have == entry) {
            entries.push(entry.to_string());
        }
    }
    entries
}

/// A button of a repo's row: only its icon.
fn quiet(id: ElementId, icon: &'static str, busy: bool) -> ui::Fade {
    ui::fade_row(id, theme::hover())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(theme::radius())
        .map(|b| if busy { b.opacity(0.45).unusable(true) } else { b.cursor_pointer() })
        .child(ui::glyph(icon, px(12.), theme::muted()))
}

impl Render for NewWorkspaceDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let name = self.name_text(cx);
        let busy = self.is_busy();
        let editing = self.editing().is_some();

        if let Phase::Done { notes, warnings } = &self.phase {
            let header = match (editing, warnings.is_empty()) {
                (true, true) => format!("{name} was saved."),
                (true, false) => format!("{name} was saved, with warnings:"),
                (false, _) => format!("{name} was created, with warnings:"),
            };
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(header)
                .when(!notes.is_empty(), |col| {
                    col.child(
                        div()
                            .id("new-ws-notes")
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .text_color(theme::text_soft())
                            .children(notes.iter().map(|n| div().child(n.clone()))),
                    )
                })
                .when(!warnings.is_empty(), |col| {
                    col.child(
                        div()
                            .id("new-ws-warnings")
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .max_h(px(220.))
                            .overflow_y_scroll()
                            .text_color(theme::amber_text())
                            .children(warnings.iter().map(|w| div().child(w.clone()))),
                    )
                })
                .child(
                    div().flex().justify_end().child(
                        ui::button("new-ws-close", "Close", ui::ButtonKind::Primary(accent), false)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
                .into_any_element();
        }

        let problem = self.problem(cx);
        let filled = self.filled(cx);
        let converting = self.converting(cx);
        let where_to = match &self.mode {
            Mode::Create { projects_dir, .. } => {
                Some(format!("Goes in {}", ui::short_path(&projects_dir.join(if name.is_empty() { "…" } else { name.as_str() }))))
            }
            Mode::Edit { .. } => None,
        };
        // only a new workspace puts a lone repo in main/ itself
        let single = !editing && filled.len() == 1;
        let removable = self.rows.len() > 1 || editing;
        // when editing, the rows themselves say what is about to move
        let hint = (!editing).then_some("One repo goes in main/ itself. With more, each gets its own folder in main/.");
        let existing_rows = self.existing_rows(busy, converting, cx);
        let worktree_rows = self.worktree_rows(busy, cx);
        let folder = self.folder();

        let repo_rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let id = row.id;
            let repo = row.name.read(cx).value().trim().to_string();
            let source = row.source.read(cx).value().trim().to_string();
            let target = if single {
                "main/".to_string()
            } else {
                format!("main/{}", if repo.is_empty() { "<name>" } else { repo.as_str() })
            };
            let note: Option<(String, Hsla)> = match (&row.parsed, &row.refused) {
                _ if source.is_empty() => None,
                (Some(RepoSource::Url(_)), _) => Some((format!("Clones into {target}"), theme::muted())),
                (Some(RepoSource::Folder(_)), Some(refused)) => Some((refused.to_string(), theme::amber_text())),
                (Some(RepoSource::Folder(path)), None) => Some((
                    format!("Moves {} into {target}; its worktrees keep working", path.display()),
                    theme::muted(),
                )),
                (None, _) => Some(("Not a folder, and not a git URL".to_string(), theme::amber_text())),
            };
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(12.))
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(ui::glyph(assets::ICON_BRANCH, px(14.), theme::muted()))
                        .child(
                            div()
                                .w(px(150.))
                                .flex_none()
                                .child(Input::new(&row.name).text_size(theme::font_size()).bg(theme::input_bg()).id(ui::eid("new-ws-repo-name", ix)).aria_label("Name of the repo").disabled(busy)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&row.source).text_size(theme::font_size()).bg(theme::input_bg()).id(ui::eid("new-ws-source", ix)).aria_label("Folder or git URL").disabled(busy)),
                        )
                        .child(
                            quiet(ui::eid("new-ws-browse", ix), assets::ICON_FOLDER, busy)
                                .aria_label("Choose a folder")
                                .when(!busy, |b| {
                                    b.on_click(cx.listener(move |this, _, window, cx| this.browse(id, window, cx)))
                                }),
                        )
                        .when(removable, |line| {
                            line.child(
                                quiet(ui::eid("new-ws-remove", ix), assets::ICON_CLOSE, busy)
                                    .aria_label("Remove this repo")
                                    .when(!busy, |b| {
                                        b.on_click(cx.listener(move |this, _, _, cx| this.remove_row(id, cx)))
                                    }),
                            )
                        }),
                )
                .when_some(note, |col, (text, colour)| col.child(Self::note(text, colour)))
                .into_any_element()
        });

        let rows: Vec<AnyElement> = existing_rows.into_iter().map(IntoElement::into_any_element).chain(repo_rows).collect();
        ui::dialog_body()
            // the name of a workspace that exists is in the title and can not change
            .when(!editing, |col| {
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(ui::field_label("Name"))
                        .child(Input::new(&self.name).text_size(theme::font_size()).bg(theme::input_bg()).id("new-ws-name").aria_label("Name").disabled(busy))
                        .children(where_to.map(|text| div().id("new-ws-where").truncate().text_size(theme::font_small()).text_color(theme::muted()).child(text))),
                )
            })
            .when(!folder, |col| {
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(ui::field_label("Repos"))
                        .when(!rows.is_empty(), |col| col.child(ui::rows_box(rows)))
                        .child(
                            div().flex().child(
                                ui::button("new-ws-add-repo", "Add repo", ui::ButtonKind::Secondary, busy)
                                    .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.add_row(window, cx)))),
                            ),
                        )
                        .children(hint.map(|hint| div().text_size(theme::font_small()).text_color(theme::muted()).child(hint))),
                )
            })
            .when(!worktree_rows.is_empty(), |col| {
                // a plain folder has nothing else to edit: nothing to fold away
                let open = folder || self.settings_open;
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .when(!folder, |col| {
                            col.child(
                                div().flex().child(
                                    ui::clickable("edit-ws-settings")
                                        .aria_label("Worktree settings")
                                        .aria_expanded(open)
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .cursor_pointer()
                                        .child(collapse::chevron("edit-ws-settings-chevron", open, theme::muted()))
                                        .child(ui::field_label("Worktree settings"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.settings_open = !this.settings_open;
                                            cx.notify();
                                        })),
                                ),
                            )
                        })
                        .when(open, |col| col.child(ui::rows_box(worktree_rows))),
                )
            })
            .child(match (&self.phase, &problem) {
                (Phase::Creating(step), _) => div()
                    .id("new-ws-progress")
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(step.clone()),
                (Phase::Failed(message), _) => div()
                    .id("new-ws-error")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .text_size(theme::font_small())
                    .text_color(theme::red_text())
                    .child(message.clone()),
                (_, Some(problem)) if !problem.is_empty() => div()
                    .id("new-ws-problem")
                    .text_size(theme::font_small())
                    .text_color(theme::amber_text())
                    .child(problem.clone()),
                _ => div().id("new-ws-status").hidden(),
            })
            .child(
                ui::dialog_footer(ui::cancel_button("new-ws-cancel", "Cancel", busy))
                    .child({
                        let disabled = busy || problem.is_some();
                        let label = match (editing, busy) {
                            (true, true) => "Saving…",
                            (true, false) => "Save",
                            (false, true) => "Creating…",
                            (false, false) => "Create workspace",
                        };
                        ui::job_button("new-ws-create", label, ui::ButtonKind::Primary(accent), disabled, busy)
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))))
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::copy_entries;

    #[test]
    fn copy_field_is_split_on_commas() {
        assert_eq!(copy_entries(" .env,vendor , ,storage/my app,.env"), [".env", "vendor", "storage/my app"]);
        assert!(copy_entries(" , ").is_empty());
    }
}
