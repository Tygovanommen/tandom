//! The New ticket dialog: a key, and per repo whether it gets a worktree and from which branch, with
//! the branch and folder that gives and what is in the way of it. The key can be typed, or picked from Jira's issues
//! (`jira_picker.rs`); a typed key is looked up there too, for the issue's title.

use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, RepoChoice, RepoOutcome, SetupRun, Ticket, TicketCheck, Workspace};
use tandom_core::{config, git, jira, model};

use crate::jira_picker::{JiraPicker, JiraPickerEvent, PAUSE};
use crate::theme::px;
use crate::{access, theme, ui};

pub enum NewTicketEvent {
    /// The ticket exists on disk now (possibly with warnings, which the dialog keeps showing).
    /// The setup commands of its new worktrees are for the shell to run in their terminals.
    /// The text is that of its Jira issue, for the agent's input.
    Created(Ticket, Vec<SetupRun>, Option<String>),
    /// "Run worktrees side by side…" was clicked: open that dialog on top of this one.
    Isolate,
    /// The login for Jira does not work any more: open its settings instead of this dialog.
    JiraSettings,
    /// The issues to list for this workspace from now on.
    JiraView(jira::View),
}

struct RepoRow {
    name: String,
    worktree: bool,
    base: Entity<InputState>,
    /// Its setup command from `.workspace.json` (empty: none), to say it will run.
    setup: String,
}

/// What a [`TicketCheck`] is of: the key, the branch and the repos.
type Checked = (String, String, Vec<RepoChoice>);

enum Phase {
    Editing,
    Creating,
    Failed(SharedString),
    /// Created, with things the user should know about.
    Warnings(Vec<SharedString>),
}

pub struct NewTicketDialog {
    workspace: Workspace,
    /// From `.workspace.json`; the default pattern until it is read.
    branch_pattern: String,
    key: Entity<InputState>,
    repos: Vec<RepoRow>,
    phase: Phase,
    /// What creating has done so far, oldest first, as the steps come in. Only the last few are
    /// shown; the point is that the user sees it moving.
    steps: Vec<SharedString>,
    /// What the worktree gets for itself, a line per repo, for the name and repos it was read for.
    own: Vec<SharedString>,
    own_for: (String, Vec<String>),
    /// What creating would run into, and for which form that was read.
    check: Option<(Checked, TicketCheck)>,
    /// The form it was asked for last; `None` asks again.
    check_for: Option<Checked>,
    _check: Task<()>,
    jira: jira::Settings,
    /// The list of Jira issues, while it is open.
    picker: Option<(Entity<JiraPicker>, Subscription)>,
    /// The issue picked last, or found for a typed key; it counts while the name still has its key
    /// ([`Self::issue`]).
    picked: Option<jira::Issue>,
    _lookup: Task<()>,
    /// Move the issue to "in progress" once the worktree is there.
    start_work: bool,
    _subscriptions: Vec<Subscription>,
}

/// The name shown in the empty field, and in what the worktree gets while there is none yet.
const EXAMPLE: &str = "LOGIN-42";

/// How long the form has to stay the same before git is asked about it.
const CHECK_PAUSE: Duration = Duration::from_millis(200);

/// How many of the steps so far stay on screen: enough to see progress, few enough that the
/// dialog does not grow while it works.
const STEPS_SHOWN: usize = 4;

impl EventEmitter<NewTicketEvent> for NewTicketDialog {}

impl NewTicketDialog {
    pub fn new(workspace: Workspace, jira: jira::Settings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key = cx.new(|cx| InputState::new(window, cx).placeholder(EXAMPLE));
        let repo_names: Vec<String> =
            workspace.tickets.first().map(|main| main.repos.iter().map(|r| r.name.clone()).collect()).unwrap_or_default();
        let repos: Vec<RepoRow> = repo_names
            .iter()
            .map(|name| RepoRow {
                name: name.clone(),
                worktree: true,
                base: cx.new(|cx| InputState::new(window, cx).placeholder("default branch")),
                setup: String::new(),
            })
            .collect();
        let mut subscriptions = vec![cx.subscribe_in(&key, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                if matches!(this.phase, Phase::Failed(_)) {
                    this.phase = Phase::Editing;
                }
                this.look_up(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.create(window, cx),
            _ => {}
        })];
        subscriptions.extend(repos.iter().map(|row| {
            cx.subscribe(&row.base, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if matches!(this.phase, Phase::Failed(_)) {
                        this.phase = Phase::Editing;
                    }
                    cx.notify();
                }
            })
        }));
        // branches and folders can have changed in a terminal meanwhile
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_for = None;
                cx.notify();
            }
        }));
        let this = NewTicketDialog {
            workspace,
            branch_pattern: config::DEFAULT_BRANCH_PATTERN.to_string(),
            key,
            repos,
            phase: Phase::Editing,
            steps: Vec::new(),
            own: Vec::new(),
            own_for: Default::default(),
            check: None,
            check_for: None,
            _check: Task::ready(()),
            picker: None,
            picked: None,
            _lookup: Task::ready(()),
            start_work: jira.start_work == jira::StartWork::Always,
            jira,
            _subscriptions: subscriptions,
        };
        this.load_defaults(window, cx);
        this
    }

    pub fn focus_key(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.key.update(cx, |key, cx| key.focus(window, cx));
    }

    /// Reads the branch pattern and each repo's base branch, to show what will happen.
    fn load_defaults(&self, window: &mut Window, cx: &mut Context<Self>) {
        let config_file = self.workspace.tickets_root.join(config::FILE_NAME);
        let workspace = self.workspace.clone();
        let main_repos: Vec<(String, std::path::PathBuf)> = self
            .workspace
            .tickets
            .first()
            .map(|main| main.repos.iter().map(|r| (r.name.clone(), r.dir.clone())).collect())
            .unwrap_or_default();
        cx.spawn_in(window, async move |this, cx| {
            let (pattern, bases, setups) = cx
                .background_spawn(async move {
                    let config = config::WorkspaceConfig::load(&config_file).ok();
                    let bases: Vec<(String, String)> = main_repos
                        .into_iter()
                        .map(|(name, dir)| {
                            let configured = config.as_ref().and_then(|c| c.repos.get(&name)).and_then(|r| r.base_branch.clone());
                            let base = configured.unwrap_or_else(|| git::default_branch(&dir));
                            (name, base)
                        })
                        .collect();
                    (config.map(|c| c.branch_pattern), bases, api::setup_commands(&workspace))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if let Some(pattern) = pattern {
                    this.branch_pattern = pattern;
                }
                for (name, base) in bases {
                    if let Some(row) = this.repos.iter().find(|r| r.name == name) {
                        row.base.update(cx, |input, cx| input.set_placeholder(base, window, cx));
                    }
                }
                for (name, setup) in setups {
                    if let Some(row) = this.repos.iter_mut().find(|r| r.name == name) {
                        row.setup = setup;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn key_text(&self, cx: &App) -> String {
        self.key.read(cx).value().trim().to_string()
    }

    /// The Jira site to pick issues from, when the user is signed in to the workspace's.
    fn jira(&self) -> Option<String> {
        self.jira.site_for(self.workspace.issue_url.as_deref())
    }

    /// The issue the worktree is for: its key is the name, or the start of it.
    fn issue(&self, cx: &App) -> Option<&jira::Issue> {
        let key = model::issue_key(&self.key_text(cx))?;
        self.picked.as_ref().filter(|issue| issue.key.eq_ignore_ascii_case(&key))
    }

    /// Asks Jira for the issue whose key was typed, once typing pauses. Without an answer (many names
    /// only look like they have a key) the name is just a name.
    fn look_up(&mut self, cx: &mut Context<Self>) {
        self._lookup = Task::ready(());
        let key = model::issue_key(&self.key_text(cx)).filter(|key| key.contains('-'));
        let (Some(key), Some(site)) = (key, self.jira()) else {
            return;
        };
        self._lookup = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            // picking an issue changes the name too
            if this.read_with(cx, |this, cx| this.issue(cx).is_some()).unwrap_or(true) {
                return;
            }
            if let Ok(Some(issue)) = cx.background_spawn(async move { jira::issue(&site, &key) }).await {
                this.update(cx, |this, cx| {
                    this.picked = Some(issue);
                    cx.notify();
                })
                .ok();
            }
        });
    }

    /// The issue can move to "in progress", and the user wants to be able to.
    fn moves_issue(&self, cx: &App) -> bool {
        self.jira.start_work != jira::StartWork::Never && self.issue(cx).is_some_and(|issue| issue.to_do)
    }

    /// Opens the list of Jira issues, or closes it.
    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.picker.take().is_some() {
            self.focus_key(window, cx);
            return;
        }
        let Some(site) = self.jira() else {
            return;
        };
        let picker = cx.new(|cx| JiraPicker::new(site, self.jira.clone(), self.jira.view(&self.workspace.root), window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, _, event: &JiraPickerEvent, window, cx| match event {
            JiraPickerEvent::Picked(issue) => {
                let name = this.jira.name_for(issue);
                this.key.update(cx, |key, cx| key.set_value(name, window, cx));
                this.picked = Some(issue.clone());
                this.picker = None;
                this.focus_key(window, cx);
                cx.notify();
            }
            JiraPickerEvent::View(view) => {
                this.jira.set_view(&this.workspace.root, view.clone());
                cx.emit(NewTicketEvent::JiraView(view.clone()));
            }
            JiraPickerEvent::OpenSettings => cx.emit(NewTicketEvent::JiraSettings),
        });
        self.picker = Some((picker, subscription));
    }

    /// Why the form can not be sent as it is; `None` when it can.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        let key = self.key_text(cx);
        if key.is_empty() {
            return Some("".into());
        }
        if !model::is_valid_ticket_key(&key) {
            return Some("Use letters, digits, '-', '_' and '.', for example LOGIN-42.".into());
        }
        let folder = model::ticket_folder_name(&key);
        if self.workspace.tickets.iter().any(|t| t.name.eq_ignore_ascii_case(&folder)) {
            return Some(format!("{folder} already exists in {}.", self.workspace.name).into());
        }
        if folder.eq_ignore_ascii_case(model::MAIN) {
            return Some(format!("{folder} is the folder worktrees are made from. Choose another name.").into());
        }
        if !self.repos.iter().any(|r| r.worktree) {
            return Some("Choose at least one repo.".into());
        }
        let check = self.current_check(cx)?;
        if let Some(problem) = &check.problem {
            return Some(problem.clone().into());
        }
        // one that can be made is enough; what is wrong with each is said at the repo
        let none = check.repos.iter().all(|repo| matches!(repo.outcome, RepoOutcome::Problem(_)));
        none.then(|| "".into())
    }

    /// The branch the worktrees get, when they are called `key`.
    fn branch(&self, key: &str) -> String {
        config::branch_name(&self.branch_pattern, key)
    }

    /// The repos as the form has them now.
    fn choices(&self, cx: &App) -> Vec<RepoChoice> {
        self.repos
            .iter()
            .map(|row| {
                let base = row.base.read(cx).value().trim().to_string();
                RepoChoice { repo: row.name.clone(), worktree: row.worktree, base_branch: (!base.is_empty()).then_some(base) }
            })
            .collect()
    }

    fn form(&self, cx: &App) -> Checked {
        let key = self.key_text(cx);
        let branch = self.branch(&key);
        (key, branch, self.choices(cx))
    }

    /// What creating would run into; `None` while that is not known for what the form has now.
    fn current_check(&self, cx: &App) -> Option<&TicketCheck> {
        self.check.as_ref().filter(|(of, _)| *of == self.form(cx)).map(|(_, check)| check)
    }

    /// Reads [`Self::check`] again when the form has changed, once typing pauses.
    fn read_check(&mut self, cx: &mut Context<Self>) {
        // while it is being made, its own folder and branches would be in the way
        if !matches!(self.phase, Phase::Editing | Phase::Failed(_)) {
            return;
        }
        let form = self.form(cx);
        if self.check_for.as_ref() == Some(&form) {
            return;
        }
        self.check_for = Some(form.clone());
        if !model::is_valid_ticket_key(&form.0) {
            self._check = Task::ready(());
            return;
        }
        let workspace = self.workspace.clone();
        self._check = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_PAUSE).await;
            let (form, check) = cx
                .background_spawn(async move {
                    let check = api::check_ticket(&workspace, &form.0, &form.1, &form.2);
                    (form, check)
                })
                .await;
            this.update(cx, |this, cx| {
                this.check = Some((form, check));
                cx.notify();
            })
            .ok();
        });
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Creating | Phase::Warnings(_)) || self.problem(cx).is_some() {
            return;
        }
        let key = self.key_text(cx);
        let branch = self.branch(&key);
        let choices = self.choices(cx);
        self._check = Task::ready(());
        self.check_for = None;
        let issue = self.issue(cx).cloned();
        let site = self.jira();
        let start_work = self.start_work && self.moves_issue(cx);
        let text_in_prompt = self.jira.text_in_prompt;
        self.picker = None;
        let workspace = self.workspace.clone();
        self.phase = Phase::Creating;
        self.steps.clear();
        cx.notify();
        // The fetches take seconds to minutes, so creating says what it is doing while it does
        // it: the steps come over a channel and land in `steps` as they happen. The sender is
        // dropped when the work ends, which ends the loop reading them.
        let (send_step, steps) = async_channel::unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Ok(step) = steps.recv().await {
                this.update(cx, |this, cx| {
                    this.steps.push(step.into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    // unbounded: sending never waits, so a slow UI can not hold up the work
                    let mut report = |step: &str| {
                        send_step.send_blocking(step.to_string()).ok();
                    };
                    let mut created = api::create_ticket_reporting(&workspace, &key, &branch, &choices, &mut report)?;
                    let mut prompt = None;
                    if let Some(issue) = issue {
                        if let Err(error) = api::save_issue_title(&workspace, &created.ticket.name, &issue.title) {
                            created.warnings.push(error);
                        }
                        // its menu and pull requests link to the issue from now on
                        if let Some(site) = site.as_ref().filter(|_| workspace.issue_url.is_none() && !workspace.folder) {
                            created.warnings.extend(api::set_issue_url(&workspace.root, &jira::issue_url(site)).err());
                        }
                        if let Some(site) = site.as_ref().filter(|_| text_in_prompt) {
                            report(&format!("Jira: reading {}", issue.key));
                            match jira::prompt(site, &issue.key) {
                                Ok(text) => prompt = Some(text),
                                Err(error) => created.warnings.push(error),
                            }
                        }
                        if let Some(site) = site.filter(|_| start_work) {
                            report(&format!("Jira: moving {} to in progress", issue.key));
                            created.warnings.extend(jira::start_work(&site, &issue.key).err());
                        }
                    }
                    Ok::<_, String>((created, prompt))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((created, prompt)) => {
                        cx.emit(NewTicketEvent::Created(created.ticket, created.setup, prompt));
                        if created.warnings.is_empty() {
                            window.close_dialog(cx);
                        } else {
                            this.phase = Phase::Warnings(created.warnings.into_iter().map(Into::into).collect());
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

    /// "Run worktrees side by side" was saved: what the worktree gets is read again.
    pub fn isolation_changed(&mut self, cx: &mut Context<Self>) {
        self.own_for = Default::default();
        self.read_own(cx);
    }

    /// Reads [`Self::own`] again when the name or the ticked repos are others.
    fn read_own(&mut self, cx: &mut Context<Self>) {
        let repos: Vec<String> = self.repos.iter().filter(|row| row.worktree).map(|row| row.name.clone()).collect();
        let key = Some(self.key_text(cx)).filter(|key| model::is_valid_ticket_key(key)).unwrap_or_else(|| EXAMPLE.into());
        let now = (key, repos);
        if now == self.own_for {
            return;
        }
        self.own_for = now.clone();
        let workspace = self.workspace.clone();
        cx.spawn(async move |this, cx| {
            let ((key, repos), read_for) = (now.clone(), now);
            let lines = cx.background_spawn(async move { api::preview(&workspace, &key, &repos) }).await;
            this.update(cx, |this, cx| {
                if this.own_for == read_for {
                    this.own = lines.into_iter().map(Into::into).collect();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Under a ticked repo: the branch and the folder it gets, and what is to be said about them.
    /// Without a name that can be, `…` stands for it, so that the form keeps its size.
    fn preview(&self, ix: usize, key: &str, check: Option<&TicketCheck>) -> Div {
        let repo = &self.repos[ix].name;
        let key = if model::is_valid_ticket_key(key) { key } else { "…" };
        let line = |label: &'static str, id: &'static str, value: String| {
            div()
                .flex()
                .gap(px(8.))
                .child(div().w(px(42.)).flex_none().text_color(theme::muted()).child(access::prose(label)))
                .child(div().flex_1().min_w_0().text_color(theme::text_soft()).child(access::text(ui::eid(id, ix), value)))
        };
        let outcome = check.and_then(|check| check.repos.iter().find(|r| r.repo == *repo)).map(|r| &r.outcome);
        let said = match outcome {
            Some(RepoOutcome::Note(text)) => Some((text, theme::muted())),
            Some(RepoOutcome::Problem(text)) => Some((text, theme::amber_text())),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            // under the repo's name, past its check box
            .pl(px(36.))
            .pr(px(12.))
            .pb(px(8.))
            .text_size(theme::font_small())
            .child(line("Branch", "new-ticket-branch", self.branch(key)))
            .child(line("Folder", "new-ticket-folder", ui::short_path(&api::ticket_checkout(&self.workspace, key, repo))))
            .children(said.map(|(text, color)| div().text_color(color).child(access::text(ui::eid("new-ticket-check", ix), text.clone()))))
    }

    /// Which setup commands will run once it is created (Edit workspace sets them), or `None`.
    fn setup_note(&self) -> Option<String> {
        let runs: Vec<String> = self
            .repos
            .iter()
            .filter(|row| row.worktree && !row.setup.is_empty())
            .map(|row| {
                let command = row.setup.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("; ");
                if self.repos.len() == 1 { command } else { format!("{}: {command}", row.name) }
            })
            .collect();
        (!runs.is_empty()).then(|| format!("Then runs in the terminal: {}", runs.join(" · ")))
    }

    /// What creating is doing now, under a spinner, so it is plain that the dialog is working
    /// and not stuck. The step it is on leads; the [`STEPS_SHOWN`] before it stay as ticked-off
    /// lines, so the list does not grow with the number of repos.
    fn progress(&self) -> Div {
        let shown = self.steps.len().saturating_sub(STEPS_SHOWN);
        let (now, done) = match self.steps[shown..].split_last() {
            Some((now, done)) => (now.clone(), done),
            // before the first step arrives: the fetch it is about to do is the slow part
            None => ("Creating worktrees… fetching from the remote can take a moment.".into(), &[][..]),
        };
        let done = done.iter().map(|step| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(theme::muted())
                .child(ui::glyph("icons/check.svg", px(12.), theme::muted()))
                .child(step.clone())
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .text_size(theme::font_small())
            .children(done)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_color(theme::text_soft())
                    .child(div().flex_none().child(Spinner::new().with_size(px(12.)).color(theme::text_soft())))
                    .child(now),
            )
    }
}

impl Render for NewTicketDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.read_own(cx);
        self.read_check(cx);
        let accent = theme::active_accent(cx).color();
        let key = self.key_text(cx);
        let problem = self.problem(cx);
        let busy = matches!(self.phase, Phase::Creating);

        if let Phase::Warnings(warnings) = &self.phase {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(format!("{} was created, with warnings:", model::ticket_folder_name(&key)))
                .child(
                    div()
                        .id("new-ticket-warnings")
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .text_color(theme::amber_text())
                        .children(warnings.iter().map(|w| div().child(w.clone()))),
                )
                .child(div().flex().justify_end().child(
                    ui::button("new-ticket-close", "Close", ui::ButtonKind::Primary(accent), false)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ))
                .into_any_element();
        }

        let single = self.repos.len() == 1;
        let check = self.current_check(cx);
        let repo_rows = self.repos.iter().enumerate().map(|(ix, row)| {
            let controls = ui::box_row()
                .child(
                    ui::checkbox(ui::eid("new-ticket-repo", ix), row.worktree, row.name.clone(), div().font_weight(FontWeight::MEDIUM).truncate().child(row.name.clone()))
                        .flex_1()
                        .min_w_0()
                        .when(!busy && !single, |check| {
                            check.on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(row) = this.repos.get_mut(ix) {
                                    row.worktree = !row.worktree;
                                }
                                cx.notify();
                            }))
                        }),
                )
                .child(div().flex_none().text_size(theme::font_small()).text_color(theme::muted()).child("from"))
                .child(div().w(px(150.)).flex_none().child(Input::new(&row.base).text_size(theme::font_size()).bg(theme::input_bg()).id(ui::eid("new-ticket-base", ix)).aria_label("Branch to start from").disabled(!row.worktree || busy)));
            div().flex().flex_col().child(controls).when(row.worktree, |col| col.child(self.preview(ix, &key, check))).into_any_element()
        });

        ui::dialog_body()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::field_label("Name"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().child(Input::new(&self.key).text_size(theme::font_size()).bg(theme::input_bg()).id("new-ticket-key").aria_label("Name").disabled(busy)))
                            .when(self.jira().is_some(), |row| {
                                row.child(
                                    ui::small_button("new-ticket-jira", if self.picker.is_some() { "Hide issues" } else { "Pick from Jira…" })
                                        .unusable(busy)
                                        .when(busy, |b| b.opacity(0.45))
                                        .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.toggle_picker(window, cx)))),
                                )
                            }),
                    )
                    .children(self.issue(cx).map(|issue| div().id("new-ticket-issue").truncate().child(issue.title.clone())))
                    .children(self.picker.as_ref().map(|(picker, _)| picker.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::field_label(if single { "Repo and base branch" } else { "Repos" }))
                    .child(ui::rows_box(repo_rows))
                    .when(!single, |col| {
                        col.child(
                            div()
                                .text_size(theme::font_small())
                                .text_color(theme::muted())
                                .child("A repo that is not ticked is shown from main and is not branched."),
                        )
                    }),
            )
            .children(self.issue(cx).filter(|_| self.moves_issue(cx)).map(|issue| {
                let label = format!("Move {} to in progress in Jira", issue.key);
                ui::checkbox("new-ticket-start-work", self.start_work, label.clone(), div().child(label)).when(!busy, |check| {
                    check.on_click(cx.listener(|this, _, _, cx| {
                        this.start_work = !this.start_work;
                        cx.notify();
                    }))
                })
            }))
            .child({
                let none = self.own.is_empty();
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child(
                        div()
                            .id("new-ticket-own")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .when(none, |col| col.child("Uses the ports and database of main."))
                            .children(self.own.iter().map(|line| div().child(line.clone()))),
                    )
                    .child(
                        ui::small_button("new-ticket-isolate", "Run worktrees side by side…")
                            .text_size(theme::font_small())
                            .unusable(busy)
                            .when(busy, |b| b.opacity(0.45))
                            .when(!busy, |b| b.on_click(cx.listener(|_, _, _, cx| cx.emit(NewTicketEvent::Isolate)))),
                    )
            })
            .when_some(self.setup_note(), |col, note| {
                col.child(
                    div().id("new-ticket-setup").text_size(theme::font_small()).text_color(theme::muted()).child(note),
                )
            })
            .child(match (&self.phase, &problem) {
                (Phase::Creating, _) => self.progress(),
                (Phase::Failed(message), _) => ui::error_text(message.clone()),
                (_, Some(problem)) if !problem.is_empty() => div().text_size(theme::font_small()).text_color(theme::amber_text()).child(access::prose(problem.clone())),
                _ => div().hidden(),
            })
            .child(
                ui::dialog_footer(ui::cancel_button("new-ticket-cancel", "Cancel", busy)).child(if busy {
                    ui::busy_button("new-ticket-create", "Creating…", ui::ButtonKind::Primary(accent))
                } else {
                    let disabled = problem.is_some();
                    ui::button("new-ticket-create", "Create worktree", ui::ButtonKind::Primary(accent), disabled)
                        .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.create(window, cx))))
                }),
            )
            .into_any_element()
    }
}
