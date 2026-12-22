//! The Clone repository dialog, PhpStorm's "Get from Version Control": the sources on the left
//! (Repository URL, GitHub, GitLab, Bitbucket), the source's pane on the right, and below it where the
//! clone goes: a new workspace, or a workspace that already has several repos.
//!
//! - **Repository URL**: any git URL (`https://…`, `git@host:org/repo.git`,
//!   `ssh://user@host:2222/path`, `user@host:path`), with a Test button (`git ls-remote`).
//! - **GitHub / GitLab**: the repos of the account the host's CLI (`gh`, `glab`) is logged in
//!   with, searchable; a host field for GitHub Enterprise and self-hosted GitLab; SSH or HTTPS.
//!   The account name is a menu: `gh` keeps several accounts per host, and picking one makes it
//!   gh's active account (`gh auth switch`), or adds one. Without a login the pane signs in with
//!   the CLI's browser login (`sign_in.rs`; for a self-hosted GitLab in a terminal tab).
//! - **Bitbucket** (bitbucket.org only): the same list, with the login git's credential helper
//!   keeps for the host; without one the pane asks for an API token and gives it to git.

use std::path::PathBuf;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Account, Forge, NewRepo, Protocol, RemoteInfo, RemoteRepo, RepoSource, Workspace};
use tandom_core::model;

use crate::theme::px;
use crate::sign_in::{SignInEvent, SignInView};
use crate::{assets, theme, ui};

fn list_row() -> Pixels { px(30.) }
const LIST_ROWS: usize = 8;

pub enum CloneEvent {
    /// The clone is done: a new workspace, or the workspace it was added to, as on disk now.
    Cloned(Workspace),
    /// Run this login command in a terminal tab (the dialog closes for it).
    Login(String),
    /// Signed in to an account, or another one was put in use.
    AccountChanged,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Url,
    Hosted(Forge),
}

enum HostStatus {
    /// Not looked at yet.
    Idle,
    Loading,
    /// Making this account gh's active one.
    Switching(SharedString),
    NoCli,
    LoggedOut { why: SharedString, others: Vec<SharedString> },
    Failed(SharedString),
    Ready {
        user: SharedString,
        /// The CLI's other accounts on the host, to switch to.
        others: Vec<SharedString>,
        repos: Vec<RemoteRepo>,
    },
}

/// The GitHub, GitLab or Bitbucket pane.
struct HostPane {
    host: Entity<InputState>,
    status: HostStatus,
    protocol: Protocol,
    /// `full_name` of the chosen repo.
    chosen: Option<String>,
    scroll: UniformListScrollHandle,
    /// Answers of an older load (another host) are dropped.
    generation: u64,
    /// The sign-in in the browser; while it runs it is all the pane shows.
    sign_in: Entity<SignInView>,
}

enum Test {
    Idle,
    Running,
    Passed(RemoteInfo),
    Failed(SharedString),
}

#[derive(Clone, PartialEq)]
enum Target {
    NewWorkspace,
    /// The root of a workspace with several repos.
    Existing(PathBuf),
}

enum Phase {
    Editing,
    Cloning(SharedString),
    Failed(SharedString),
    Warnings(Vec<SharedString>),
}

pub struct CloneDialog {
    projects_dir: PathBuf,
    /// All workspaces: names that are taken, and those a repo can be added to.
    workspaces: Vec<Workspace>,
    /// A terminal tab can be opened for a login (there is a ticket on screen).
    has_terminal: bool,
    source: Source,
    url: Entity<InputState>,
    test: Test,
    test_generation: u64,
    github: HostPane,
    gitlab: HostPane,
    bitbucket: HostPane,
    search: Entity<InputState>,
    into: Target,
    ws_name: Entity<InputState>,
    ws_name_touched: bool,
    repo_name: Entity<InputState>,
    repo_name_touched: bool,
    /// The URL the names were filled in from, so they are only filled in when it changes.
    named_from: String,
    phase: Phase,
    _progress: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CloneEvent> for CloneDialog {}

impl CloneDialog {
    pub fn new(projects_dir: PathBuf, workspaces: Vec<Workspace>, has_terminal: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("git@github.com:org/repo.git, https://… or ssh://user@host:port/path"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search repositories"));
        let ws_name = cx.new(|cx| InputState::new(window, cx).placeholder("workspace name"));
        let repo_name = cx.new(|cx| InputState::new(window, cx).placeholder("repo name"));
        let pane = |forge: Forge, window: &mut Window, cx: &mut Context<Self>| HostPane {
            host: cx.new(|cx| InputState::new(window, cx).placeholder(forge.default_host())),
            status: HostStatus::Idle,
            protocol: Protocol::Ssh,
            chosen: None,
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            sign_in: cx.new(|_| SignInView::new(forge)),
        };
        let github = pane(Forge::GitHub, window, cx);
        let gitlab = pane(Forge::GitLab, window, cx);
        let mut bitbucket = pane(Forge::Bitbucket, window, cx);
        bitbucket.protocol = Protocol::Https;

        let mut subscriptions = vec![
            cx.subscribe_in(&url, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.test = Test::Idle;
                    this.test_generation += 1;
                    this.url_changed(window, cx);
                }
                InputEvent::PressEnter { .. } => this.clone_repo(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&search, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    // the best hit is chosen as the user types, as in PhpStorm's list
                    if let Source::Hosted(forge) = this.source {
                        let first = this.hits(forge, cx).first().map(|r| r.full_name.clone());
                        this.pane_mut(forge).chosen = first;
                        this.pane_mut(forge).scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    this.url_changed(window, cx);
                }
                InputEvent::PressEnter { .. } => this.clone_repo(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&ws_name, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.ws_name_touched = !input.read(cx).value().trim().is_empty();
                    this.edited(cx);
                }
                InputEvent::PressEnter { .. } => this.clone_repo(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&repo_name, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.repo_name_touched = !input.read(cx).value().trim().is_empty();
                    this.edited(cx);
                }
                InputEvent::PressEnter { .. } => this.clone_repo(window, cx),
                _ => {}
            }),
        ];
        for (forge, sign_in) in [(Forge::GitHub, &github.sign_in), (Forge::GitLab, &gitlab.sign_in), (Forge::Bitbucket, &bitbucket.sign_in)] {
            subscriptions.push(cx.subscribe_in(sign_in, window, move |this, _, event: &SignInEvent, window, cx| match event {
                SignInEvent::SignedIn => {
                    cx.emit(CloneEvent::AccountChanged);
                    this.load(forge, window, cx);
                }
                SignInEvent::Closed => cx.notify(),
            }));
        }
        for forge in [Forge::GitHub, Forge::GitLab] {
            let host = if forge == Forge::GitHub { github.host.clone() } else { gitlab.host.clone() };
            subscriptions.push(cx.subscribe_in(&host, window, move |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.load(forge, window, cx);
                }
            }));
        }

        CloneDialog {
            projects_dir,
            workspaces,
            has_terminal,
            source: Source::Url,
            url,
            test: Test::Idle,
            test_generation: 0,
            github,
            gitlab,
            bitbucket,
            search,
            into: Target::NewWorkspace,
            ws_name,
            ws_name_touched: false,
            repo_name,
            repo_name_touched: false,
            named_from: String::new(),
            phase: Phase::Editing,
            _progress: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_first(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.source {
            Source::Url => self.url.update(cx, |input, cx| input.focus(window, cx)),
            Source::Hosted(_) => self.search.update(cx, |input, cx| input.focus(window, cx)),
        }
    }

    /// True while cloning: the dialog must not be closed then.
    pub fn is_busy(&self) -> bool {
        matches!(self.phase, Phase::Cloning(_))
    }

    fn pane(&self, forge: Forge) -> &HostPane {
        match forge {
            Forge::GitHub => &self.github,
            Forge::GitLab => &self.gitlab,
            Forge::Bitbucket => &self.bitbucket,
        }
    }

    fn pane_mut(&mut self, forge: Forge) -> &mut HostPane {
        match forge {
            Forge::GitHub => &mut self.github,
            Forge::GitLab => &mut self.gitlab,
            Forge::Bitbucket => &mut self.bitbucket,
        }
    }

    fn set_source(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || self.source == source {
            return;
        }
        self.source = source;
        if let Source::Hosted(forge) = source {
            if matches!(self.pane(forge).status, HostStatus::Idle) {
                self.load(forge, window, cx);
            }
        }
        self.focus_first(window, cx);
        self.url_changed(window, cx);
    }

    /// Asks the host's CLI who is logged in, then for the repos.
    fn load(&mut self, forge: Forge, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.pane(forge).host.read(cx).value().trim().to_string();
        let pane = self.pane_mut(forge);
        pane.generation += 1;
        let generation = pane.generation;
        pane.status = HostStatus::Loading;
        pane.chosen = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (status, protocol) = cx
                .background_spawn(async move {
                    match api::forge_account(forge, &host) {
                        Account::NoCli => (HostStatus::NoCli, None),
                        Account::LoggedOut { why, others } => {
                            (HostStatus::LoggedOut { why: why.into(), others: others.into_iter().map(SharedString::from).collect() }, None)
                        }
                        Account::LoggedIn { user, protocol, others } => match api::forge_repos(forge, &host) {
                            Ok(repos) => {
                                let others = others.into_iter().map(SharedString::from).collect();
                                (HostStatus::Ready { user: user.into(), others, repos }, Some(protocol))
                            }
                            Err(error) => (HostStatus::Failed(error.into()), Some(protocol)),
                        },
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let pane = this.pane_mut(forge);
                if pane.generation != generation {
                    return;
                }
                if let Some(protocol) = protocol {
                    pane.protocol = protocol;
                }
                pane.status = status;
                // the best hit of what is already in the search box
                let first = this.hits(forge, cx).first().map(|r| r.full_name.clone());
                this.pane_mut(forge).chosen = first;
                // the search box only exists now
                if this.source == Source::Hosted(forge) && !this.is_busy() {
                    this.search.update(cx, |input, cx| input.focus(window, cx));
                }
                this.url_changed(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Makes `user` the CLI's active account on the pane's host, then loads its repos.
    fn switch_account(&mut self, forge: Forge, user: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let host = self.pane(forge).host.read(cx).value().trim().to_string();
        let pane = self.pane_mut(forge);
        pane.generation += 1;
        let generation = pane.generation;
        pane.status = HostStatus::Switching(user.clone());
        pane.chosen = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let switched = cx.background_spawn(async move { api::forge_switch_account(forge, &host, &user) }).await;
            this.update_in(cx, |this, window, cx| {
                if this.pane(forge).generation != generation {
                    return;
                }
                match switched {
                    Ok(()) => {
                        cx.emit(CloneEvent::AccountChanged);
                        this.load(forge, window, cx)
                    }
                    Err(error) => {
                        this.pane_mut(forge).status = HostStatus::Failed(error.into());
                        this.url_changed(window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// The loaded repos of `forge` that match the search text.
    fn hits(&self, forge: Forge, cx: &App) -> Vec<RemoteRepo> {
        match &self.pane(forge).status {
            HostStatus::Ready { repos, .. } => {
                let query = self.search.read(cx).value().to_string();
                api::filter_remote_repos(repos, &query).into_iter().cloned().collect()
            }
            _ => Vec::new(),
        }
    }

    /// Moves the chosen repo up or down the list (the search box has focus).
    fn move_choice(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Source::Hosted(forge) = self.source else {
            return;
        };
        let hits = self.hits(forge, cx);
        if hits.is_empty() {
            return;
        }
        let at = self.pane(forge).chosen.as_ref().and_then(|c| hits.iter().position(|r| &r.full_name == c));
        let next = match (at, down) {
            (None, _) => 0,
            (Some(ix), true) => (ix + 1).min(hits.len() - 1),
            (Some(ix), false) => ix.saturating_sub(1),
        };
        let pane = self.pane_mut(forge);
        pane.chosen = Some(hits[next].full_name.clone());
        pane.scroll.scroll_to_item(next, ScrollStrategy::Center);
        self.url_changed(window, cx);
    }

    fn choose(&mut self, forge: Forge, full_name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        self.pane_mut(forge).chosen = Some(full_name);
        self.url_changed(window, cx);
    }

    fn set_protocol(&mut self, forge: Forge, protocol: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        self.pane_mut(forge).protocol = protocol;
        self.url_changed(window, cx);
    }

    /// The URL that will be cloned: as typed, or the chosen repo's.
    fn clone_url(&self, cx: &App) -> String {
        match self.source {
            Source::Url => self.url.read(cx).value().trim().to_string(),
            Source::Hosted(forge) => {
                let pane = self.pane(forge);
                let HostStatus::Ready { repos, .. } = &pane.status else {
                    return String::new();
                };
                let chosen = pane.chosen.as_ref().and_then(|c| repos.iter().find(|r| &r.full_name == c));
                chosen.map(|r| r.url(pane.protocol).to_string()).unwrap_or_default()
            }
        }
    }

    /// Fills in the names the user did not type, from the URL.
    fn url_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.clone_url(cx);
        if url != self.named_from {
            self.named_from = url;
            self.fill_names(window, cx);
        }
        self.edited(cx);
    }

    /// The names the user did not type, from the URL. A new workspace and its one repo are both
    /// named after the whole repo (`shop-api`); a repo added to workspace `shop` is `api`.
    fn fill_names(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.named_from.clone();
        let names = api::suggest_names(&url);
        let whole = if names.workspace == names.repo {
            names.repo.clone()
        } else {
            // the separator the URL has ('-' or '_')
            ['-', '_']
                .iter()
                .map(|sep| format!("{}{sep}{}", names.workspace, names.repo))
                .find(|whole| url.contains(whole.as_str()))
                .unwrap_or_else(|| format!("{}-{}", names.workspace, names.repo))
        };
        let repo = match &self.into {
            Target::NewWorkspace => whole.clone(),
            Target::Existing(root) => {
                let ws = self.workspaces.iter().find(|ws| &ws.root == root).map(|ws| ws.name.to_lowercase()).unwrap_or_default();
                let lower = whole.to_lowercase();
                match lower.strip_prefix(&ws).filter(|rest| rest.starts_with(['-', '_']) && rest.len() > 1) {
                    Some(rest) => whole[whole.len() - rest.len() + 1..].to_string(),
                    None => whole.clone(),
                }
            }
        };
        if !self.ws_name_touched {
            self.ws_name.update(cx, |input, cx| input.set_value(whole, window, cx));
        }
        if !self.repo_name_touched {
            self.repo_name.update(cx, |input, cx| input.set_value(repo, window, cx));
        }
    }

    /// Any edit clears an error from the last try.
    fn edited(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Editing;
        }
        cx.notify();
    }

    fn test_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().trim().to_string();
        if url.is_empty() || matches!(self.test, Test::Running) {
            return;
        }
        self.test_generation += 1;
        let generation = self.test_generation;
        self.test = Test::Running;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::test_clone_url(&url) }).await;
            this.update(cx, |this, cx| {
                if this.test_generation == generation {
                    this.test = match result {
                        Ok(info) => Test::Passed(info),
                        Err(error) => Test::Failed(error.into()),
                    };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_into(&mut self, into: Target, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy() {
            self.into = into;
            self.fill_names(window, cx);
            self.edited(cx);
        }
    }

    /// Workspaces a repo can be added to: real workspaces with their repos in `main/<name>`.
    fn targets(&self) -> Vec<&Workspace> {
        self.workspaces.iter().filter(|ws| !ws.folder && !ws.single_repo).collect()
    }

    /// Signs in in the browser, to the pane's host.
    fn sign_in(&mut self, forge: Forge, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.pane(forge).host.read(cx).value().trim().to_string();
        self.pane(forge).sign_in.clone().update(cx, |view, cx| view.start(host, window, cx));
        cx.notify();
    }

    fn login(&mut self, forge: Forge, cx: &mut Context<Self>) {
        let host = self.pane(forge).host.read(cx).value().trim().to_string();
        cx.emit(CloneEvent::Login(forge.login_command(&host)));
    }

    /// Why the dialog can not clone yet; `None` when it can. An empty string: nothing to say.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        let url = self.clone_url(cx);
        if url.is_empty() {
            return Some("".into());
        }
        match api::parse_repo_source(&url) {
            Some(RepoSource::Url(_)) => {}
            Some(RepoSource::Folder(_)) => {
                return Some("That is a folder on this computer. Use New workspace to move a clone into a workspace.".into())
            }
            None => return Some(format!("{url} does not look like a git URL.").into()),
        }
        let repo = self.repo_name.read(cx).value().trim().to_string();
        if let Err(problem) = api::check_repo_name(&repo) {
            return Some(problem.into());
        }
        match &self.into {
            Target::NewWorkspace => {
                let name = self.ws_name.read(cx).value().trim().to_string();
                let folders: Vec<String> =
                    self.workspaces.iter().filter_map(|ws| ws.root.file_name()).map(|f| f.to_string_lossy().into_owned()).collect();
                let taken = self.workspaces.iter().map(|ws| ws.name.as_str()).chain(folders.iter().map(String::as_str));
                if let Err(problem) = api::check_workspace_name(&name, taken) {
                    return Some(problem.into());
                }
            }
            Target::Existing(root) => {
                let Some(ws) = self.workspaces.iter().find(|ws| &ws.root == root) else {
                    return Some("Choose a workspace.".into());
                };
                let has = ws.tickets.first().is_some_and(|main| main.repos.iter().any(|r| r.name.eq_ignore_ascii_case(&repo)));
                if has {
                    return Some(format!("{} already has a repo called {repo}.", ws.name).into());
                }
            }
        }
        None
    }

    fn clone_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Editing | Phase::Failed(_)) || self.problem(cx).is_some() {
            return;
        }
        let url = self.clone_url(cx);
        let repo = NewRepo::Clone { name: self.repo_name.read(cx).value().trim().to_string(), url: url.clone() };
        let into = match &self.into {
            Target::NewWorkspace => Err(self.ws_name.read(cx).value().trim().to_string()),
            Target::Existing(root) => match self.workspaces.iter().find(|ws| &ws.root == root) {
                Some(ws) => Ok(ws.clone()),
                None => return,
            },
        };
        let projects_dir = self.projects_dir.clone();
        self.phase = Phase::Cloning(format!("Cloning {url}…").into());
        cx.notify();

        let (tx, rx) = async_channel::unbounded::<String>();
        self._progress = Some(cx.spawn(async move |this, cx| {
            while let Ok(step) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.is_busy() {
                        this.phase = Phase::Cloning(format!("{step}…").into());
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
                    match into {
                        Err(name) => api::create_workspace_with_progress(&projects_dir, &name, &[repo], &mut progress),
                        Ok(ws) => api::add_repos(&ws, &[repo], &mut progress),
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(done) => {
                        this.phase = Phase::Warnings(done.warnings.iter().cloned().map(Into::into).collect());
                        cx.emit(CloneEvent::Cloned(done.workspace));
                        if done.warnings.is_empty() {
                            window.close_dialog(cx);
                        }
                    }
                    Err(message) => this.phase = Phase::Failed(api::explain_clone_error(&url, &message).into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A two-way switch such as SSH | HTTPS.
    fn segment(id: ElementId, label: &'static str, on: bool) -> ui::Fade {
        ui::fade(id, if on { theme::selected() } else { theme::border_input() }, if on { theme::selected() } else { theme::border_popover() })
            .flex()
            .items_center()
            .h(px(22.))
            .px(px(10.))
            .rounded(theme::radius_row())
            .text_size(theme::font_small())
            .cursor_pointer()
            .text_color(if on { theme::white() } else { theme::text_soft() })
            .child(label)
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy();
        let item = |id: &'static str, icon: &'static str, label: &'static str, source: Source, cx: &mut Context<Self>| {
            ui::menu_row(id, self.source == source)
                .child(ui::glyph(icon, px(14.), if self.source == source { theme::white() } else { theme::text_soft() }))
                .child(label)
                .when(!busy, |row| row.on_click(cx.listener(move |this, _, window, cx| this.set_source(source, window, cx))))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(170.))
            .gap(px(2.))
            .pr(px(10.))
            .border_r_1()
            .border_color(theme::border())
            .child(item("clone-src-url", assets::ICON_LINK, "Repository URL", Source::Url, cx))
            .child(item("clone-src-github", assets::ICON_GITHUB, "GitHub", Source::Hosted(Forge::GitHub), cx))
            .child(item("clone-src-gitlab", assets::ICON_GITLAB, "GitLab", Source::Hosted(Forge::GitLab), cx))
            .child(item("clone-src-bitbucket", assets::ICON_BITBUCKET, "Bitbucket", Source::Hosted(Forge::Bitbucket), cx))
    }

    fn render_url_pane(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.is_busy();
        let url = self.url.read(cx).value().trim().to_string();
        let can_test = !busy && !url.is_empty() && !matches!(self.test, Test::Running);
        let result: Option<(String, Hsla)> = match &self.test {
            Test::Idle => None,
            Test::Running => Some((format!("Connecting to {}…", tandom_core::forge::host_of(&url)), theme::text_soft())),
            Test::Passed(info) => Some((
                match &info.default_branch {
                    Some(branch) => format!("Connection successful. The clone checks out {branch}."),
                    None => "Connection successful. The repository is empty.".to_string(),
                },
                theme::green_text(),
            )),
            Test::Failed(error) => Some((error.to_string(), theme::red_text())),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(ui::field_label("URL"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.url).id("clone-url").disabled(busy)))
                    .child(
                        ui::button("clone-test", "Test", ui::ButtonKind::Secondary, !can_test)
                            .when(can_test, |b| b.on_click(cx.listener(|this, _, window, cx| this.test_url(window, cx)))),
                    ),
            )
            .when_some(result, |col, (text, colour)| col.child(div().id("clone-test-result").text_size(theme::font_small()).text_color(colour).child(text)))
            .child(
                div()
                    .mt(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child("Works with any git server:")
                    .child("  https://gitlab.example.com/team/app.git")
                    .child("  git@bitbucket.org:team/app.git")
                    .child("  ssh://git@git.example.com:2222/team/app.git")
                    .child("  deploy@10.0.0.5:/srv/git/app.git")
                    .child(
                        div()
                            .mt(px(4.))
                            .child("SSH uses your keys and ssh-agent. A host you never connected to is trusted on first use; a changed host key is refused."),
                    ),
            )
    }

    /// The logged-in account as a menu: gh's other accounts on the host to switch to, and adding
    /// one. GitLab's CLI has one account per host, so there it only offers to log in again.
    fn account_picker(&self, forge: Forge, user: SharedString, others: Vec<SharedString>, host: &str, busy: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let has_terminal = self.has_terminal;
        let login = forge.login_command(host);
        let multi = forge == Forge::GitHub;
        let can_sign_in = api::can_sign_in(forge, host);
        Button::new(ui::eid("clone-account", forge as usize))
            .small()
            .label(user.clone())
            .dropdown_caret(true)
            .disabled(busy)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                let menu = menu.label(format!("{} account", forge.label())).item(PopupMenuItem::new(user.clone()).checked(true));
                let menu = others.iter().cloned().fold(menu, |menu, other| {
                    let to = other.clone();
                    menu.item(PopupMenuItem::new(other).on_click(window.listener_for(&view, move |this: &mut CloneDialog, _, window, cx| {
                        this.switch_account(forge, to.clone(), window, cx)
                    })))
                });
                let add = if multi { "Add account" } else { "Log in again" };
                let menu = menu.separator();
                if can_sign_in {
                    menu.item(PopupMenuItem::new("Sign in with another account…").on_click(
                        window.listener_for(&view, move |this: &mut CloneDialog, _, window, cx| this.sign_in(forge, window, cx)),
                    ))
                } else if has_terminal {
                    menu.item(PopupMenuItem::new(format!("{add} in terminal…")).on_click(
                        window.listener_for(&view, move |this: &mut CloneDialog, _, _, cx| this.login(forge, cx)),
                    ))
                } else {
                    let copy = login.clone();
                    menu.item(
                        PopupMenuItem::new(format!("{add}: copy `{login}`"))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                    )
                }
            })
    }

    fn render_host_pane(&self, forge: Forge, cx: &mut Context<Self>) -> Div {
        let busy = self.is_busy();
        let pane = self.pane(forge);
        let host = pane.host.read(cx).value().trim().to_string();
        let host_shown = tandom_core::forge::clean_host(forge, &host);
        let can_refresh = !busy && !matches!(pane.status, HostStatus::Loading | HostStatus::Switching(_));

        let header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(ui::field_label("Host"))
            .map(|row| {
                if forge.has_host_field() {
                    row.child(div().w(px(200.)).child(Input::new(&pane.host).id(ui::eid("clone-host", forge as usize)).disabled(busy)))
                } else {
                    row.child(div().text_color(theme::text_soft()).child(forge.default_host()))
                }
            })
            .child(
                ui::small_button(ui::eid("clone-refresh", forge as usize), "Refresh")
                    .text_size(theme::font_small())
                    .when(!can_refresh, |b| b.opacity(0.45))
                    .when(can_refresh, |b| b.on_click(cx.listener(move |this, _, window, cx| this.load(forge, window, cx)))),
            )
            .child(div().flex_1())
            .when(matches!(pane.status, HostStatus::Ready { .. }), |row| {
                let protocol = pane.protocol;
                row.child(
                    Self::segment(ui::eid("clone-ssh", forge as usize), "SSH", protocol == Protocol::Ssh)
                        .on_click(cx.listener(move |this, _, window, cx| this.set_protocol(forge, Protocol::Ssh, window, cx))),
                )
                .child(
                    Self::segment(ui::eid("clone-https", forge as usize), "HTTPS", protocol == Protocol::Https)
                        .on_click(cx.listener(move |this, _, window, cx| this.set_protocol(forge, Protocol::Https, window, cx))),
                )
            });

        let message = |lines: Vec<(String, Hsla)>| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .h(list_row() * LIST_ROWS as f32 + px(36.))
                .p(px(12.))
                .rounded(theme::radius())
                .border_1()
                .border_color(theme::border_input())
                .text_size(theme::font_small())
                .children(lines.into_iter().map(|(text, colour)| div().text_color(colour).child(text)))
        };
        let mono = cx.theme().mono_font_family.clone();
        let command_row = |id: &'static str, command: String, runnable: bool, cx: &mut Context<Self>| {
            let copy = command.clone();
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(theme::radius_row())
                        .bg(theme::input_bg())
                        .font_family(mono.clone())
                        .text_color(theme::text())
                        .truncate()
                        .child(command),
                )
                .child(
                    ui::small_button(ElementId::Name(format!("{id}-copy").into()), "Copy")
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                )
                .when(runnable, |row| {
                    row.child(
                        ui::small_button(ElementId::Name(format!("{id}-run").into()), "Log in in terminal")
                            .on_click(cx.listener(move |this, _, _, cx| this.login(forge, cx))),
                    )
                })
        };

        let can_sign_in = api::can_sign_in(forge, &host);
        let accent = theme::active_accent(cx).color();
        let offer = |cx: &mut Context<Self>| {
            div().flex().child(
                ui::button(ui::eid("clone-sign-in", forge as usize), format!("Sign in with {}", forge.label()), ui::ButtonKind::Primary(accent), busy)
                    .when(!busy, |b| b.on_click(cx.listener(move |this, _, window, cx| this.sign_in(forge, window, cx)))),
            )
        };

        let body: AnyElement = match &pane.status {
            _ if !pane.sign_in.read(cx).is_idle() => message(Vec::new()).child(pane.sign_in.clone()).into_any_element(),
            HostStatus::Idle | HostStatus::Loading => {
                message(vec![(format!("Loading your repositories on {host_shown}…"), theme::text_soft())]).into_any_element()
            }
            HostStatus::Switching(user) => {
                message(vec![(format!("Switching {} to {user} on {host_shown}…", forge.cli()), theme::text_soft())]).into_any_element()
            }
            HostStatus::NoCli => message(vec![(
                format!("Signing in to {} goes through its {} tool. Install it in a terminal, then Refresh:", forge.label(), forge.cli()),
                theme::text(),
            )])
            .child(command_row("clone-install", forge.install_hint().to_string(), false, cx))
            .child(div().text_color(theme::muted()).child("Or paste the URL under Repository URL."))
            .into_any_element(),
            HostStatus::LoggedOut { why, others } => message(vec![
                (format!("Not signed in to {host_shown}."), theme::text()),
                // "run gh auth login" is what the button is for
                (if can_sign_in && why.contains("auth login") { String::new() } else { why.to_string() }, theme::muted()),
            ])
            .when(can_sign_in, |body| body.child(offer(cx)))
            .when(!others.is_empty(), |body| {
                // gh's active account is the broken one: another account it holds may work
                body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_color(theme::text()).child("Switch to another account:"))
                        .children(others.iter().enumerate().map(|(ix, other)| {
                            let to = other.clone();
                            ui::small_button(ui::eid("clone-switch", ix), other.clone())
                                .when(busy, |b| b.opacity(0.45))
                                .when(!busy, |b| b.on_click(cx.listener(move |this, _, window, cx| this.switch_account(forge, to.clone(), window, cx))))
                        })),
                )
            })
            .when(!can_sign_in, |body| {
                body.child(command_row("clone-login", forge.login_command(&host), self.has_terminal, cx))
                    .child(div().text_color(theme::muted()).child("Refresh when you are logged in."))
            })
            .into_any_element(),
            HostStatus::Failed(error) => message(vec![(error.to_string(), theme::red_text())]).into_any_element(),
            HostStatus::Ready { user, others, repos } => {
                let hits = self.hits(forge, cx);
                let chosen = pane.chosen.clone();
                let count = hits.len();
                let view = cx.entity();
                let rows: Vec<(String, String, bool, bool)> = hits
                    .iter()
                    .map(|r| (r.full_name.clone(), r.description.clone(), r.private, chosen.as_deref() == Some(r.full_name.as_str())))
                    .collect();
                let list = uniform_list(ui::eid("clone-repos", forge as usize), count, move |range, _window, _cx| {
                    range
                        .map(|ix| {
                            let (name, description, private, selected) = rows[ix].clone();
                            let view = view.clone();
                            let click_name = name.clone();
                            let row = ui::menu_row(ui::eid("clone-repo", ix), selected)
                                .w_full()
                                .h(list_row())
                                .child(div().flex_none().max_w(px(260.)).truncate().child(name))
                                .when(private, |row| {
                                    row.child(ui::glyph(assets::ICON_LOCK, px(11.), if selected { theme::white() } else { theme::muted() }))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(theme::font_small())
                                        .text_color(if selected { theme::white() } else { theme::muted() })
                                        .child(description),
                                )
                                .on_click(move |_, window, cx| {
                                    view.update(cx, |this, cx| this.choose(forge, click_name.clone(), window, cx));
                                });
                            div().w_full().h(list_row()).pr(px(10.)).child(row)
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&pane.scroll)
                .h(list_row() * LIST_ROWS as f32);
                let total = repos.len();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.search).id(ui::eid("clone-search", forge as usize)).prefix(ui::glyph(assets::ICON_SEARCH, px(13.), theme::muted())).disabled(busy)),
                            )
                            .child(ui::field_label(if count == total { total.to_string() } else { format!("{count} of {total}") }))
                            .child(self.account_picker(forge, user.clone(), others.clone(), &host, busy, cx)),
                    )
                    .child(if count == 0 {
                        div()
                            .h(list_row() * LIST_ROWS as f32)
                            .p(px(12.))
                            .text_color(theme::muted())
                            .child(if total == 0 { "This account has no repositories." } else { "No repository matches." })
                            .into_any_element()
                    } else {
                        div().relative().child(list).child(ui::scrollbar(&pane.scroll, true)).into_any_element()
                    })
                    .into_any_element()
            }
        };

        div().flex().flex_col().gap(px(8.)).child(header).child(body)
    }

    fn render_destination(&self, accent: Hsla, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy();
        let mono = cx.theme().mono_font_family.clone();
        let targets: Vec<(PathBuf, String)> = self.targets().into_iter().map(|ws| (ws.root.clone(), ws.name.clone())).collect();
        let none = targets.is_empty();
        let ws_name = self.ws_name.read(cx).value().trim().to_string();
        let repo = self.repo_name.read(cx).value().trim().to_string();
        let repo_shown = if repo.is_empty() { "<repo>".to_string() } else { repo };
        let where_to = match &self.into {
            Target::NewWorkspace => self.projects_dir.join(if ws_name.is_empty() { "<name>" } else { ws_name.as_str() }).join(model::MAIN),
            Target::Existing(root) => root.join(model::MAIN).join(&repo_shown),
        };

        let chips = targets.into_iter().enumerate().map(|(ix, (root, name))| {
            let on = self.into == Target::Existing(root.clone());
            ui::fade(ui::eid("clone-target", ix), if on { theme::selected() } else { theme::border_input() }, if on { theme::selected() } else { theme::border_popover() })
                .flex()
                .items_center()
                .h(px(24.))
                .px(px(10.))
                .rounded(theme::radius_row())
                .text_size(theme::font_small())
                .text_color(if on { theme::white() } else { theme::text_soft() })
                .cursor_pointer()
                .child(name)
                .when(!busy, |chip| chip.on_click(cx.listener(move |this, _, window, cx| this.set_into(Target::Existing(root.clone()), window, cx))))
        });

        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(12.))
            .border_t_1()
            .border_color(theme::border())
            .child(ui::field_label("Clone into"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div().w(px(170.)).flex_none().child(
                            ui::radio("clone-into-new", self.into == Target::NewWorkspace, busy, accent, "New workspace")
                                .when(!busy, |r| r.on_click(cx.listener(|this, _, window, cx| this.set_into(Target::NewWorkspace, window, cx)))),
                        ),
                    )
                    .child(div().flex_1().child(Input::new(&self.ws_name).id("clone-ws-name").disabled(busy || self.into != Target::NewWorkspace))),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div().w(px(170.)).flex_none().child(
                            ui::radio("clone-into-existing", matches!(self.into, Target::Existing(_)), busy || none, accent, "Add to workspace").when(
                                !busy && !none,
                                |r| {
                                    r.on_click(cx.listener(|this, _, window, cx| {
                                        if !matches!(this.into, Target::Existing(_)) {
                                            let first = this.targets().first().map(|ws| ws.root.clone());
                                            if let Some(root) = first {
                                                this.set_into(Target::Existing(root), window, cx);
                                            }
                                        }
                                    }))
                                },
                            ),
                        ),
                    )
                    .child(if none {
                        div()
                            .min_h(px(28.))
                            .flex()
                            .items_center()
                            .text_size(theme::font_small())
                            .text_color(theme::muted())
                            .child("No workspace with several repos. A one-repo workspace has its repo in main/ itself.")
                            .into_any_element()
                    } else {
                        div()
                            .id("clone-targets")
                            .flex_1()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .py(px(2.))
                            .max_h(px(64.))
                            .overflow_y_scroll()
                            .children(chips)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().w(px(170.)).flex_none().pl(px(24.)).child(ui::field_label("Repo name")))
                    .child(div().w(px(200.)).child(Input::new(&self.repo_name).id("clone-repo-name").disabled(busy)))
                    .child(
                        div()
                            .id("clone-where")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono)
                            .text_size(theme::font_small())
                            .text_color(theme::text_soft())
                            .child(where_to.display().to_string()),
                    ),
            )
    }
}

impl Render for CloneDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.is_busy();

        if let Phase::Warnings(warnings) = &self.phase {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child("The repository was cloned, with warnings:")
                .child(
                    div()
                        .id("clone-warnings")
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .text_color(theme::amber_text())
                        .children(warnings.iter().map(|w| div().child(w.clone()))),
                )
                .child(div().flex().justify_end().child(
                    ui::button("clone-close", "Close", ui::ButtonKind::Primary(accent), false).on_click(|_, window, cx| window.close_dialog(cx)),
                ))
                .into_any_element();
        }

        let pane = match self.source {
            Source::Url => self.render_url_pane(cx),
            Source::Hosted(forge) => self.render_host_pane(forge, cx),
        };
        let problem = self.problem(cx);

        // Dialogs draw in the root overlay, outside the shell, so they don't inherit its text size.
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(theme::font_size())
            .line_height(px(18.))
            // Up and Down move through the repo list while the search box has focus.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if matches!(this.source, Source::Hosted(_)) && this.search.read(cx).focus_handle(cx).is_focused(window) {
                    this.move_choice(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if matches!(this.source, Source::Hosted(_)) && this.search.read(cx).focus_handle(cx).is_focused(window) {
                    this.move_choice(true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .min_h(list_row() * LIST_ROWS as f32 + px(80.))
                    .child(self.render_nav(cx))
                    .child(div().flex_1().min_w_0().child(pane)),
            )
            .child(self.render_destination(accent, cx))
            .child(match (&self.phase, &problem) {
                (Phase::Cloning(step), _) => div().id("clone-progress").text_size(theme::font_small()).text_color(theme::text_soft()).truncate().child(step.clone()),
                (Phase::Failed(message), _) => ui::error_text(message.clone()).id("clone-error"),
                (_, Some(problem)) => div().id("clone-problem").text_size(theme::font_small()).text_color(theme::amber_text()).child(problem.clone()),
                _ => div().id("clone-status"),
            })
            .child(
                ui::dialog_footer(ui::cancel_button("clone-cancel", "Cancel", busy))
                    .child({
                        let disabled = busy || problem.is_some();
                        ui::button("clone-go", if busy { "Cloning…" } else { "Clone" }, ui::ButtonKind::Primary(accent), disabled)
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.clone_repo(window, cx))))
                    }),
            )
            .into_any_element()
    }
}
