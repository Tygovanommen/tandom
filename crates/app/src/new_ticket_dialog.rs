//! The New ticket dialog: a key, the branch it gets, and per repo whether it gets a worktree
//! and from which branch.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, RepoChoice, SetupRun, Ticket, Workspace};
use tandom_core::{config, git, model};

use crate::theme::px;
use crate::{theme, ui};

pub enum NewTicketEvent {
    /// The ticket exists on disk now (possibly with warnings, which the dialog keeps showing).
    /// The setup commands of its new worktrees are for the shell to run in their terminals.
    Created(Ticket, Vec<SetupRun>),
    /// "Ports and databases…" was clicked: open that dialog on top of this one.
    Isolate,
}

struct RepoRow {
    name: String,
    worktree: bool,
    base: Entity<InputState>,
    /// Its setup command from `.workspace.json` (empty: none), to say it will run.
    setup: String,
}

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
    _subscriptions: Vec<Subscription>,
}

/// The name shown in the empty field, and in what the worktree gets while there is none yet.
const EXAMPLE: &str = "LOGIN-42";

/// How many of the steps so far stay on screen: enough to see progress, few enough that the
/// dialog does not grow while it works.
const STEPS_SHOWN: usize = 4;

impl EventEmitter<NewTicketEvent> for NewTicketDialog {}

impl NewTicketDialog {
    pub fn new(workspace: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key = cx.new(|cx| InputState::new(window, cx).placeholder(EXAMPLE));
        let repo_names: Vec<String> =
            workspace.tickets.first().map(|main| main.repos.iter().map(|r| r.name.clone()).collect()).unwrap_or_default();
        let repos = repo_names
            .iter()
            .map(|name| RepoRow {
                name: name.clone(),
                worktree: true,
                base: cx.new(|cx| InputState::new(window, cx).placeholder("default branch")),
                setup: String::new(),
            })
            .collect();
        let subscriptions = vec![cx.subscribe_in(&key, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                if matches!(this.phase, Phase::Failed(_)) {
                    this.phase = Phase::Editing;
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.create(window, cx),
            _ => {}
        })];
        let this = NewTicketDialog {
            workspace,
            branch_pattern: config::DEFAULT_BRANCH_PATTERN.to_string(),
            key,
            repos,
            phase: Phase::Editing,
            steps: Vec::new(),
            own: Vec::new(),
            own_for: Default::default(),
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
        if !self.repos.iter().any(|r| r.worktree) {
            return Some("Choose at least one repo.".into());
        }
        None
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Creating | Phase::Warnings(_)) || self.problem(cx).is_some() {
            return;
        }
        let key = self.key_text(cx);
        let branch = self.branch_pattern.replace("{ticket}", &key);
        let choices: Vec<RepoChoice> = self
            .repos
            .iter()
            .map(|row| {
                let base = row.base.read(cx).value().trim().to_string();
                RepoChoice { repo: row.name.clone(), worktree: row.worktree, base_branch: (!base.is_empty()).then_some(base) }
            })
            .collect();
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
                    api::create_ticket_reporting(&workspace, &key, &branch, &choices, &mut report)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(created) => {
                        cx.emit(NewTicketEvent::Created(created.ticket, created.setup));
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

    /// "Ports and databases" was saved: what the worktree gets is read again.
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
        let accent = theme::active_accent(cx).color();
        let key = self.key_text(cx);
        let branch = if key.is_empty() { self.branch_pattern.clone() } else { self.branch_pattern.replace("{ticket}", &key) };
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
        let repo_rows = self.repos.iter().enumerate().map(|(ix, row)| {
            ui::box_row()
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
                .child(div().w(px(150.)).flex_none().child(Input::new(&row.base).text_size(theme::font_size()).bg(theme::input_bg()).id(ui::eid("new-ticket-base", ix)).aria_label("Branch to start from").disabled(!row.worktree || busy)))
                .into_any_element()
        });

        ui::dialog_body()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::field_label("Name"))
                    .child(Input::new(&self.key).text_size(theme::font_size()).bg(theme::input_bg()).id("new-ticket-key").aria_label("Name").disabled(busy))
                    .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(format!("Creates the branch {}", branch.replace("{ticket}", "…")))),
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
                        ui::small_button("new-ticket-isolate", "Ports and databases…")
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
                (_, Some(problem)) if !problem.is_empty() => div().text_size(theme::font_small()).text_color(theme::amber_text()).child(problem.clone()),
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
