//! App settings, opened with the gear at the bottom of the rail.
//!
//! A sidebar of pages (with a search field that narrows them down) and the chosen page on the
//! right: a title, a line about what it is for, and its settings in rounded cards, each row with
//! its explanation on the left and its control on the right.
//!
//! The pages: Appearance (font size, reduced motion, where links open), Workspaces (the projects folder, and the
//! open workspace's repos with a button to the Edit workspace dialog), Git accounts (signing in to
//! GitHub, GitLab and Bitbucket),
//! Notifications (cards, system notifications, sounds), Extensions (`extensions_page.rs`: a catalog of add-ons for the browser tabs), AI agents (which agent new sessions
//! use, and per agent in `Provider::ALL` a card with its mark: its CLI's version with an Update
//! button, sign-in and what a new session starts with; dev servers) with its subpages indented below it: Instructions (sent along with
//! every session's prompt, and the commit-message prompt) and Integrations (MCP servers,
//! skills); and About. Every change is applied and saved at once by the shell
//! (`SettingsEvent`), so there is nothing to confirm: Escape or the cross closes the dialog.

use std::path::PathBuf;

use gpui_kit::base::Side;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::Icon;
use gpui_kit::component::{FocusableExt as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ClaudeConnection, ClaudeSettings, McpServerConfig, Account, Forge, ModelChoice, Provider, UiSettings};

use crate::theme::px;
use crate::claude_panel::{logic, provider_mark, provider_mark_colour, provider_mark_path};
use crate::sign_in::{SignInEvent, SignInView};
use crate::{assets, theme, ui};

pub enum SettingsEvent {
    /// A setting changed: apply and save it.
    Ui(UiSettings),
    /// Another projects folder was chosen (it exists): save it and look for workspaces there.
    ProjectsDir(PathBuf),
    /// A Claude setting changed: save it and pass it to every open Claude panel.
    Claude(ClaudeSettings),
    /// The open workspace's instructions changed: save them (keyed by `root`) and pass them to
    /// every open panel of that workspace.
    ProjectInstructions { root: PathBuf, text: String },
    /// Update was clicked for an agent's CLI: type `command` into a terminal. `version` is the
    /// one installed now, to tell when the update is done.
    UpdateCli { provider: Provider, command: String, version: String },
    /// "Edit workspace…" was clicked: close Settings and open the Edit workspace dialog of the
    /// open workspace (its repos, their setup commands, the issue tracker link).
    EditWorkspace,
    /// Signed in, out or to another git account: ask about pull requests again.
    GitAccounts,
}

/// The open workspace as the Workspaces page shows it, with the Edit workspace button.
pub struct OpenWorkspace {
    pub name: String,
    /// A plain folder that is a git checkout: it has no repos to manage, only its setup command.
    pub folder: bool,
    /// Its repos' names, in config order.
    pub repos: Vec<String>,
    pub issue_url: Option<String>,
}

/// The dialog's size; it shrinks with a small window.
pub fn dialog_width() -> Pixels { px(800.) }
fn dialog_height() -> Pixels { px(540.) }
fn sidebar_width() -> Pixels { px(200.) }

/// A page of the settings, in the order of the sidebar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Appearance,
    Workspaces,
    GitAccounts,
    Notifications,
    /// Add-ons for the in-app browser.
    Extensions,
    /// AI agents: which agent new sessions use, a card per agent, and dev servers. Its
    /// subpages follow it.
    Agents,
    Instructions,
    Integrations,
    Updates,
}

impl Page {
    const ALL: [Page; 9] = [
        Page::Appearance,
        Page::Workspaces,
        Page::GitAccounts,
        Page::Notifications,
        Page::Extensions,
        Page::Agents,
        Page::Instructions,
        Page::Integrations,
        Page::Updates,
    ];

    /// The page it sits under in the sidebar, indented below it.
    fn parent(self) -> Option<Page> {
        match self {
            Page::Instructions | Page::Integrations => Some(Page::Agents),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Workspaces => "Workspaces",
            Page::GitAccounts => "Git accounts",
            Page::Notifications => "Notifications",
            Page::Extensions => "Extensions",
            Page::Agents => "AI agents",
            Page::Instructions => "Instructions",
            Page::Integrations => "Integrations",
            Page::Updates => "About",
        }
    }

    /// The line under the page's title.
    fn intro(self) -> SharedString {
        match self {
            Page::Appearance => "How Tandom looks and moves.".into(),
            Page::Workspaces => "Where Tandom finds your workspaces, and the git repos of the open one.".into(),
            Page::GitAccounts => "Sign in to the hosts of your repositories: for your repository list, pull requests, and cloning, fetching and pushing over HTTPS.".into(),
            Page::Notifications => "How you hear that a worktree is done or waiting for you.".into(),
            Page::Extensions => "Add-ons for the browser tabs in Tandom.".into(),
            Page::Agents => "The coding agents that work in your worktrees: which one a new session talks to, how each signs in, and what a new session of it starts with.".into(),
            Page::Instructions => "What every session is told on top of what you type, and what \"Generate commit message\" asks for.".into(),
            Page::Integrations => "MCP servers every session can use, and skills Claude can call on.".into(),
            Page::Updates => "Your version, updates, and what to send when something goes wrong.".into(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Appearance => "icons/palette.svg",
            Page::Workspaces => assets::ICON_FOLDER,
            Page::GitAccounts => assets::ICON_GIT,
            Page::Notifications => "icons/bell.svg",
            Page::Extensions => assets::ICON_PUZZLE,
            Page::Agents => assets::ICON_SPARKLES,
            Page::Instructions => "icons/pencil.svg",
            Page::Integrations => assets::ICON_LINK,
            Page::Updates => "icons/info.svg",
        }
    }

    /// The driver id of its row in the sidebar: `click id:settings-page-agents`.
    fn id(self) -> &'static str {
        match self {
            Page::Appearance => "settings-page-appearance",
            Page::Workspaces => "settings-page-workspaces",
            Page::GitAccounts => "settings-page-git-accounts",
            Page::Notifications => "settings-page-notifications",
            Page::Extensions => "settings-page-extensions",
            Page::Agents => "settings-page-agents",
            Page::Instructions => "settings-page-instructions",
            Page::Integrations => "settings-page-integrations",
            Page::Updates => "settings-page-updates",
        }
    }

    /// What the search field finds the page by, besides its title: the words on it.
    fn keywords(self) -> &'static [&'static str] {
        match self {
            Page::Appearance => &["Zoom", "Interface", "size", "bigger", "smaller", "Font size", "Editor", "Reduce motion", "animation", "Motion", "Agentic mode", "Focus", "Links", "Browser", "Default browser"],
            Page::Workspaces => &[
                "Projects folder",
                "directory",
                "workspace.json",
                "This workspace",
                "Edit workspace",
                "Git",
                "Repos",
                "Repository",
                "Clone",
                "Remote",
                "Setup command",
                "Issue tracker",
            ],
            Page::GitAccounts => &[
                "GitHub",
                "GitLab",
                "Bitbucket",
                "Sign in",
                "Sign out",
                "login",
                "API token",
                "Pull requests",
            ],
            Page::Extensions => &["Browser", "Marketplace", "Add-ons", "plugins"],
            Page::Notifications => &[
                "Cards in the window",
                "System notifications",
                "Sounds",
                "Sound when done",
                "Sound on a question",
            ],
            // the agents' own names are found as well, see `matches`
            Page::Agents => &[
                "Version",
                "Update",
                "CLI",
                "Agent",
                "AI",
                "New sessions",
                "Start with",
                "Provider",
                "Sign in with",
                "API key",
                "login",
                "ChatGPT",
                "Model",
                "Effort",
                "Permissions",
                "Sandbox",
                "Dev servers",
                "browser",
            ],
            Page::Instructions => &[
                "General instructions",
                "Every session",
                "Project instructions",
                "This workspace",
                "Commit message",
                "System prompt",
                "CLAUDE.md",
            ],
            Page::Integrations => &["MCP", "MCP servers", "Skills", "SKILL.md", "plugins", "tools"],
            Page::Updates => &["Updates", "Check automatically", "Check now", "version", "GitHub", "Diagnostics", "log", "crash", "bug", "Report a problem", "issue"],
        }
    }

    /// Whether the (lower-case, non-empty) search text is in its title or its words.
    fn matches(self, query: &str) -> bool {
        let has = |text: &str| text.to_ascii_lowercase().contains(query);
        has(self.title())
            || self.keywords().iter().any(|k| has(k))
            || (self == Page::Extensions && tandom_core::extensions::CATALOG.iter().any(|extension| extension.matches(query)))
            || (self == Page::Agents
                && Provider::ALL
                    .iter()
                    .any(|p| has(p.cli_name()) || has(p.vendor())))
    }
}

/// The hosts with a card on the Git accounts page.
const FORGES: [Forge; 3] = [Forge::GitHub, Forge::GitLab, Forge::Bitbucket];

/// The page that was open last, so the dialog opens there again.
struct LastPage(Page);

/// What is known about an agent's CLI, for its "Version" row.
struct CliStatus {
    provider: Provider,
    /// `None` while it is looked for.
    installed: Option<api::InstalledCli>,
    /// The latest release, or why it could not be looked up; `None` while that is asked, and
    /// for a CLI that is not asked about (not installed, or it updates with another app).
    latest: Option<Result<String, String>>,
}

impl Global for LastPage {}

pub struct SettingsDialog {
    settings: UiSettings,
    claude: ClaudeSettings,
    projects_dir: PathBuf,
    /// How many workspaces the current projects folder has.
    workspace_count: usize,
    dir_input: Entity<InputState>,
    error: Option<SharedString>,
    page: Page,
    search: Entity<InputState>,
    /// The search text in lower case, trimmed.
    query: String,
    /// The page's scroll position; a new page starts at the top.
    scroll: ScrollHandle,
    /// Every agent's models (Codex's as its CLI lists them for the account), read when the
    /// dialog opens.
    agent_models: Vec<(Provider, Vec<ModelChoice>)>,
    /// Each agent's CLI: its version here and the latest one, looked up when the dialog opens.
    clis: Vec<CliStatus>,
    /// The open workspace, if any: its root and name. `None` when no ticket is open (a plain
    /// folder's "workspace" still counts: it just has no project instructions worth a field of
    /// its own, since finishing or reopening it keeps nothing).
    workspace: Option<(PathBuf, String)>,
    /// The open workspace's repos, for the "This workspace" card; `None` when none is open or
    /// it has nothing to edit (a plain folder that is not a git checkout).
    open_workspace: Option<OpenWorkspace>,
    general_instructions: Entity<TextareaState>,
    project_instructions: Entity<TextareaState>,
    commit_message_instructions: Entity<TextareaState>,
    mcp_rows: Vec<McpServerRow>,
    next_mcp_row: u64,
    skills: Vec<api::SkillEntry>,
    skills_error: Option<SharedString>,
    new_skill_name: Entity<InputState>,
    /// Who is signed in on each of [`FORGES`]; `None` while that is asked. Asked when the page is
    /// first shown, as it runs the hosts' CLIs.
    git_accounts: [Option<Account>; 3],
    git_asked: bool,
    git_error: Option<SharedString>,
    #[cfg(target_os = "macos")]
    extensions: Entity<crate::extensions_page::ExtensionsPage>,
    /// The sign-in to each of [`FORGES`].
    sign_ins: Vec<Entity<SignInView>>,
    _subscriptions: Vec<Subscription>,
}

/// One row of the MCP servers card: a server's fields, kept live-synced into
/// [`ClaudeSettings::mcp_servers`] (see [`SettingsDialog::sync_mcp_servers`]).
struct McpServerRow {
    /// Stable while rows are added and removed.
    id: u64,
    name: Entity<InputState>,
    command: Entity<InputState>,
    /// Space-separated.
    args: Entity<InputState>,
    /// `KEY=value`, one per line.
    env: Entity<TextareaState>,
    enabled: bool,
    _subscriptions: Vec<Subscription>,
}

impl McpServerRow {
    fn to_config(&self, cx: &App) -> McpServerConfig {
        let env = self
            .env
            .read(cx)
            .value()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
            .filter(|(key, _)| !key.is_empty())
            .collect();
        McpServerConfig {
            name: self.name.read(cx).value().trim().to_string(),
            command: self.command.read(cx).value().trim().to_string(),
            args: self.args.read(cx).value().split_whitespace().map(str::to_string).collect(),
            env,
            enabled: self.enabled,
        }
    }
}

impl EventEmitter<SettingsEvent> for SettingsDialog {}

impl SettingsDialog {
    /// `workspace`: the open workspace's root, name and its stored instructions text, when a
    /// ticket of one is open.
    pub fn new(
        settings: UiSettings,
        claude: ClaudeSettings,
        projects_dir: PathBuf,
        workspace_count: usize,
        workspace: Option<(PathBuf, String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dir_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Folder that holds your workspaces");
            input.set_value(projects_dir.to_string_lossy().into_owned(), window, cx);
            input
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a setting"));
        // Typing goes to the search field at once.
        search.update(cx, |input, cx| input.focus(window, cx));
        let text_area = |placeholder: &'static str, value: &str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = TextareaState::new(window, cx).placeholder(placeholder).auto_grow(3, 10);
                state.set_value(value.to_string(), window, cx);
                state
            })
        };
        let general_instructions = text_area(
            "For example your house style, or how to run the tests.",
            &claude.general_instructions,
            window,
            cx,
        );
        let project_text = workspace.as_ref().map(|(_, _, text)| text.as_str()).unwrap_or_default();
        let project_instructions =
            text_area("Added on top of the general instructions, only in this workspace.", project_text, window, cx);
        let commit_default = if claude.commit_message_instructions.is_empty() {
            tandom_core::commit_message::SYSTEM_PROMPT.to_string()
        } else {
            claude.commit_message_instructions.clone()
        };
        let commit_message_instructions = text_area("", &commit_default, window, cx);
        let new_skill_name = cx.new(|cx| InputState::new(window, cx).placeholder("skill-name"));
        let sign_ins: Vec<Entity<SignInView>> = FORGES.into_iter().map(|forge| cx.new(|_| SignInView::new(forge))).collect();
        let mut subscriptions = vec![
            cx.subscribe_in(&dir_input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.error = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.apply_dir(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&search, window, |this, search, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.query = search.read(cx).value().trim().to_ascii_lowercase();
                    // The open page stays if it matches; otherwise the first page that does.
                    if !this.query.is_empty() && !this.page.matches(&this.query) {
                        if let Some(page) = Page::ALL.into_iter().find(|page| page.matches(&this.query)) {
                            this.select(page, cx);
                        }
                    }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&general_instructions, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    let text = input.read(cx).value().to_string();
                    this.change_claude(|s| s.general_instructions = text, cx);
                }
            }),
            cx.subscribe_in(&project_instructions, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    if let Some((root, ..)) = this.workspace.clone() {
                        let text = input.read(cx).value().to_string();
                        cx.emit(SettingsEvent::ProjectInstructions { root, text });
                    }
                }
            }),
            cx.subscribe_in(&commit_message_instructions, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    let text = input.read(cx).value().to_string();
                    // Blank (or the default, re-typed back) is stored as empty: "use the default".
                    let stored = if text.trim().is_empty() || text == tandom_core::commit_message::SYSTEM_PROMPT { String::new() } else { text };
                    this.change_claude(|s| s.commit_message_instructions = stored, cx);
                }
            }),
        ];
        for sign_in in &sign_ins {
            subscriptions.push(cx.subscribe(sign_in, |this, _, event: &SignInEvent, cx| {
                if let SignInEvent::SignedIn = event {
                    this.git_accounts_changed(Ok(()), cx);
                }
                cx.notify();
            }));
        }
        let page = cx.try_global::<LastPage>().map_or(Page::Appearance, |last| last.0);
        let mut this = SettingsDialog {
            settings,
            claude: claude.clone(),
            projects_dir,
            workspace_count,
            dir_input,
            error: None,
            page,
            search,
            query: String::new(),
            scroll: ScrollHandle::new(),
            // a small file of the Codex CLI
            agent_models: Provider::ALL
                .into_iter()
                .map(|p| (p, api::models_for(p)))
                .collect(),
            clis: Provider::ALL.into_iter().map(|provider| CliStatus { provider, installed: None, latest: None }).collect(),
            workspace: workspace.map(|(root, name, _)| (root, name)),
            open_workspace: None,
            general_instructions,
            project_instructions,
            commit_message_instructions,
            mcp_rows: Vec::new(),
            next_mcp_row: 0,
            skills: Vec::new(),
            skills_error: None,
            new_skill_name,
            git_accounts: [None, None, None],
            git_asked: false,
            git_error: None,
            #[cfg(target_os = "macos")]
            extensions: cx.new(|cx| crate::extensions_page::ExtensionsPage::new(window, cx)),
            sign_ins,
            _subscriptions: subscriptions,
        };
        for server in claude.mcp_servers {
            this.add_mcp_row(server, window, cx);
        }
        this.reload_skills(window, cx);
        this.check_clis(cx);
        if this.page == Page::GitAccounts {
            this.load_git_accounts(cx);
        }
        this
    }

    /// Looks up each agent's CLI off the UI thread: first the copy on this computer (it answers
    /// at once), then the latest release, which is one request per CLI that can be updated from
    /// here. A copy that comes with another app is not asked about: it updates with that app.
    fn check_clis(&mut self, cx: &mut Context<Self>) {
        for provider in Provider::ALL {
            cx.spawn(async move |this, cx| {
                let installed = cx.background_spawn(async move { api::installed_cli(provider) }).await;
                let ask = installed.version.is_some() && !matches!(installed.update, api::UpdateWay::WithApp(_));
                this.update(cx, |this, cx| {
                    if let Some(cli) = this.clis.iter_mut().find(|cli| cli.provider == provider) {
                        cli.installed = Some(installed);
                    }
                    cx.notify();
                })
                .ok();
                if !ask {
                    return;
                }
                let latest = cx.background_spawn(async move { api::latest_cli(provider) }).await;
                this.update(cx, |this, cx| {
                    if let Some(cli) = this.clis.iter_mut().find(|cli| cli.provider == provider) {
                        cli.latest = Some(latest);
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// The "Version" row of an agent's card: the version and where the CLI is on the left, and
    /// on the right whether it is the latest, with an Update button when the way to update this
    /// copy is known.
    fn cli_row(&self, provider: Provider, cx: &mut Context<Self>) -> AnyElement {
        let name = provider.cli_name();
        let quiet = |text: SharedString| hint(text, theme::muted()).flex_none().into_any_element();
        let Some(cli) = self.clis.iter().find(|cli| cli.provider == provider).and_then(|cli| cli.installed.as_ref().map(|found| (found, &cli.latest)))
        else {
            return self.cli_row_with("Looking for it on this computer…".into(), quiet("".into()), cx);
        };
        let (found, latest) = cli;
        let Some(program) = &found.program else {
            return self.cli_row_with(format!("{name} is not installed.").into(), quiet("".into()), cx);
        };
        // the home folder as `~`: shorter, and the path is only there to tell two copies apart
        let place = dirs::home_dir()
            .and_then(|home| program.strip_prefix(home).ok().map(|rest| format!("~/{}", rest.display())))
            .unwrap_or_else(|| program.display().to_string());
        let Some(version) = &found.version else {
            return self.cli_row_with(format!("It did not say its version. {place}").into(), quiet("".into()), cx);
        };
        let about: SharedString = format!("{version} · {place}").into();
        let state = match (&found.update, latest) {
            (api::UpdateWay::WithApp(app), _) => quiet(format!("Updates with the {app} app").into()),
            (_, None) => quiet("Checking…".into()),
            (_, Some(Err(why))) => {
                let why: SharedString = why.clone().into();
                div()
                    .id(SharedString::from(format!("settings-{}-version-unknown", provider.name().to_ascii_lowercase())))
                    .flex_none()
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(why.clone()).build(window, cx))
                    .child(hint("Could not check for a newer one", theme::muted()))
                    .into_any_element()
            }
            (_, Some(Ok(latest))) if !api::cli_update_available(version, latest) => quiet("Up to date".into()),
            (api::UpdateWay::Command(command), Some(Ok(latest))) => {
                let (command, version) = (command.clone(), version.clone());
                let tip: SharedString = format!("Types \"{command}\" into a terminal tab").into();
                ui::button(
                    SharedString::from(format!("settings-{}-update", provider.name().to_ascii_lowercase())),
                    format!("Update to {latest}"),
                    ui::ButtonKind::Secondary,
                    false,
                )
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SettingsEvent::UpdateCli { provider, command: command.clone(), version: version.clone() })
                }))
                .into_any_element()
            }
            (_, Some(Ok(latest))) => quiet(format!("{latest} is out. Update it the way you installed it").into()),
        };
        self.cli_row_with(about, state, cx)
    }

    fn cli_row_with(&self, about: SharedString, state: AnyElement, cx: &App) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(marked("Version", &self.query, accent))
                    .child(hint(about, theme::muted()).truncate()),
            )
            .child(state)
            .into_any_element()
    }

    /// The open workspace, for the "This workspace" card of the Workspaces page.
    pub fn set_open_workspace(&mut self, open: Option<OpenWorkspace>, cx: &mut Context<Self>) {
        self.open_workspace = open;
        cx.notify();
    }

    /// The shell found the workspaces of a new projects folder.
    pub fn set_workspace_count(&mut self, projects_dir: PathBuf, count: usize, cx: &mut Context<Self>) {
        self.projects_dir = projects_dir;
        self.workspace_count = count;
        cx.notify();
    }

    fn select(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            self.scroll = ScrollHandle::new();
        }
        self.page = page;
        if page == Page::GitAccounts && !self.git_asked {
            self.load_git_accounts(cx);
        }
        cx.set_global(LastPage(page));
        cx.notify();
    }

    fn typed_dir(&self, cx: &App) -> PathBuf {
        // `~/x` and `~` mean the home folder, as in a terminal
        let text = self.dir_input.read(cx).value().trim().to_string();
        api::expand_tilde(&text).unwrap_or_else(|| PathBuf::from(text))
    }

    fn apply_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.typed_dir(cx);
        if dir.as_os_str().is_empty() || dir == self.projects_dir {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let check = dir.clone();
            let exists = cx.background_spawn(async move { check.is_dir() }).await;
            this.update(cx, |this, cx| {
                if exists {
                    this.error = None;
                    this.projects_dir = dir.clone();
                    cx.emit(SettingsEvent::ProjectsDir(dir));
                } else {
                    this.error = Some(format!("{} is not a folder.", dir.display()).into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The system's folder picker; what it returns goes into the field and is applied.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the projects folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(paths))) => {
                    if let Some(dir) = paths.into_iter().next() {
                        this.dir_input.update(cx, |input, cx| input.set_value(dir.to_string_lossy().into_owned(), window, cx));
                        this.apply_dir(window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    this.error = Some(format!("The folder picker could not be opened ({error}). Type the path instead.").into());
                    cx.notify();
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    /// The zoom changed outside the dialog (Cmd+= / Cmd+-): shown here, without an event back.
    pub fn set_zoom(&mut self, percent: f32, cx: &mut Context<Self>) {
        self.settings.ui_zoom = percent;
        cx.notify();
    }

    fn change(&mut self, edit: impl FnOnce(&mut UiSettings), cx: &mut Context<Self>) {
        edit(&mut self.settings);
        cx.emit(SettingsEvent::Ui(self.settings.clone()));
        cx.notify();
    }

    fn change_claude(&mut self, edit: impl FnOnce(&mut ClaudeSettings), cx: &mut Context<Self>) {
        let before = self.claude.clone();
        edit(&mut self.claude);
        if self.claude != before {
            cx.emit(SettingsEvent::Claude(self.claude.clone()));
            cx.notify();
        }
    }

    /// Replaces the commit-message textarea's value with the built-in default and clears the
    /// stored setting (empty means "use the default").
    fn reset_commit_message_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default = tandom_core::commit_message::SYSTEM_PROMPT.to_string();
        self.commit_message_instructions.update(cx, |state, cx| state.set_value(default, window, cx));
        self.change_claude(|s| s.commit_message_instructions = String::new(), cx);
    }

    // ----- MCP servers --------------------------------------------------------------------------

    /// Adds a row for `server` (a blank, enabled one for "Add server").
    fn add_mcp_row(&mut self, server: McpServerConfig, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_mcp_row;
        self.next_mcp_row += 1;
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("name");
            input.set_value(server.name, window, cx);
            input
        });
        let command = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("npx, or an absolute path");
            input.set_value(server.command, window, cx);
            input
        });
        let args = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("-y some-mcp-server");
            input.set_value(server.args.join(" "), window, cx);
            input
        });
        let env_text = server.env.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join("\n");
        let env = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).placeholder("KEY=value, one per line").auto_grow(1, 4);
            state.set_value(env_text, window, cx);
            state
        });
        let on_change = |this: &mut Self, event: &InputEvent, cx: &mut Context<Self>| {
            if let InputEvent::Change = event {
                this.sync_mcp_servers(cx);
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(&name, window, move |this, _, event, _, cx| on_change(this, event, cx)),
            cx.subscribe_in(&command, window, move |this, _, event, _, cx| on_change(this, event, cx)),
            cx.subscribe_in(&args, window, move |this, _, event, _, cx| on_change(this, event, cx)),
            cx.subscribe_in(&env, window, move |this, _, event, _, cx| on_change(this, event, cx)),
        ];
        self.mcp_rows.push(McpServerRow { id, name, command, args, env, enabled: server.enabled, _subscriptions: subscriptions });
        self.sync_mcp_servers(cx);
    }

    fn remove_mcp_row(&mut self, id: u64, cx: &mut Context<Self>) {
        self.mcp_rows.retain(|row| row.id != id);
        self.sync_mcp_servers(cx);
    }

    fn toggle_mcp_row(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(row) = self.mcp_rows.iter_mut().find(|row| row.id == id) {
            row.enabled = !row.enabled;
        }
        self.sync_mcp_servers(cx);
    }

    /// Rebuilds [`ClaudeSettings::mcp_servers`] from the rows and saves it.
    fn sync_mcp_servers(&mut self, cx: &mut Context<Self>) {
        let servers: Vec<McpServerConfig> = self.mcp_rows.iter().map(|row| row.to_config(cx)).collect();
        self.change_claude(|s| s.mcp_servers = servers, cx);
    }

    // ----- skills ---------------------------------------------------------------------------

    /// Reads `~/.claude/skills` again, off the UI thread.
    fn reload_skills(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.skills_error = None;
        cx.spawn_in(window, async move |this, cx| {
            let skills = cx.background_spawn(async move { api::list_skills(&api::claude_skills_dir()) }).await;
            this.update(cx, |this, cx| {
                this.skills = skills;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Creates `~/.claude/skills/<slug>/SKILL.md` from the typed name and reloads the list.
    fn create_skill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_skill_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::write_new_skill(&api::claude_skills_dir(), &name) }).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    this.new_skill_name.update(cx, |input, cx| input.set_value("", window, cx));
                    this.reload_skills(window, cx);
                }
                Err(error) => {
                    this.skills_error = Some(error.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn delete_skill(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::delete_skill(&dir) }).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.reload_skills(window, cx),
                Err(error) => {
                    this.skills_error = Some(error.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

// ----- building blocks of a page -----------------------------------------------------------------

/// `text` with the search text in it drawn in the accent colour.
fn marked(text: &'static str, query: &str, accent: Hsla) -> StyledText {
    let mark = HighlightStyle { color: Some(accent), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let ranges: Vec<_> = if query.is_empty() {
        Vec::new()
    } else {
        text.to_ascii_lowercase().match_indices(query).map(|(at, _)| (at..at + query.len(), mark)).collect()
    };
    StyledText::new(text).with_highlights(ranges)
}

fn forge_icon(forge: Forge) -> &'static str {
    match forge {
        Forge::GitHub => assets::ICON_GITHUB,
        Forge::GitLab => assets::ICON_GITLAB,
        Forge::Bitbucket => assets::ICON_BITBUCKET,
    }
}

/// Small text under a setting.
fn hint(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div().text_size(theme::font_small()).text_color(colour).child(text.into())
}

/// The button of a choice on a page: the current value and a caret. As high and with the same
/// text as [`ui::button`]; the library's own label is a size bigger.
fn picker(id: impl Into<ElementId>, label: String) -> Button {
    Button::new(id).small().h(px(28.)).child(div().text_size(theme::font_size()).child(label)).dropdown_caret(true)
}

/// The rounded box of a card, with a line between its rows.
/// A row of a card: a title with a line under it on the left, `control` on the right.
fn setting_row(title: &'static str, about: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .px(px(14.))
        .py(px(10.))
        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(1.)).child(title).child(hint(about, theme::muted())))
        .child(control)
        .into_any_element()
}

fn rows_box(rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(theme::radius_panel())
        .border_1()
        .border_color(theme::border())
        .bg(theme::hover())
        .children(rows.into_iter().enumerate().map(|(ix, row)| {
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(theme::border()))
                .child(row)
        }))
}

/// A rounded card holding rows, with a line between the rows and `title` above it.
fn card(title: &'static str, query: &str, accent: Hsla, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(theme::font_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(marked(title, query, accent)),
        )
        .child(rows_box(rows))
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = (window.viewport_size().height - px(96.)).clamp(px(320.), dialog_height());
        let page = self.render_page(cx);
        // Dialogs draw in the root overlay, outside the shell, so they don't inherit its text size.
        let content = div()
            .flex()
            .w_full()
            .h(height)
            .text_size(theme::font_size())
            .line_height(px(18.))
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.render_header())
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!("settings-body-{}", self.page.id())))
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .px(px(24.))
                                    .pb(px(24.))
                                    .child(page),
                            )
                            .child(ui::scrollbar(&self.scroll, true)),
                    ),
            );
        ui::fade_in("settings-dialog", content)
    }
}

impl SettingsDialog {
    /// "Settings", the search field and the pages (while searching, those that match), with the
    /// version at the bottom.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let pages: Vec<Page> = Page::ALL.into_iter().filter(|page| self.query.is_empty() || page.matches(&self.query)).collect();
        let rows: Vec<AnyElement> = if pages.is_empty() {
            vec![div().px(px(8.)).py(px(6.)).text_size(theme::font_small()).text_color(theme::muted()).child("No setting matches that.").into_any_element()]
        } else {
            pages
                .iter()
                .map(|&page| {
                    let selected = page == self.page;
                    // a subpage lines its icon up with its parent's title, while the parent is listed
                    let nested = page.parent().is_some_and(|parent| pages.contains(&parent));
                    ui::menu_row(page.id(), selected)
                        .when(nested, |row| row.pl(px(30.)))
                        .child(ui::glyph(page.icon(), px(14.), if selected { theme::white() } else { theme::text_soft() }))
                        .child(div().truncate().child(marked(page.title(), &self.query, accent)))
                        .on_click(cx.listener(move |this, _, _, cx| this.select(page, cx)))
                        .into_any_element()
                })
                .collect()
        };

        div()
            .flex_none()
            .w(sidebar_width())
            .h_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(10.))
            .bg(theme::ground())
            .rounded_l(theme::radius_panel())
            .border_r_1()
            .border_color(theme::border())
            .child(div().px(px(8.)).pt(px(6.)).font_weight(FontWeight::SEMIBOLD).child("Settings"))
            .child(
                Input::new(&self.search)
                    .id("settings-search")
                    .small()
                    .text_size(theme::font_size())
                    .focus_ring(false)
                    .prefix(ui::glyph(assets::ICON_SEARCH, px(12.), theme::muted())),
            )
            .child(div().id("settings-pages").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(2.)).children(rows))
            .child(div().px(px(8.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(format!("Tandom {}", tandom_core::update::CURRENT)))
    }

    /// The page's title and what it is for, with the cross that closes the dialog.
    fn render_header(&self) -> impl IntoElement {
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap(px(12.))
            .px(px(24.))
            .pt(px(20.))
            .pb(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(self.page.title()))
                    .child(hint(self.page.intro(), theme::muted())),
            )
            .child(
                ui::fade_row("settings-close", theme::border_input())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .child(ui::glyph(assets::ICON_CLOSE, px(11.), theme::muted()))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
    }

    fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let cards = match self.page {
            Page::Appearance => self.render_appearance(cx),
            Page::Workspaces => self.render_workspaces(cx),
            Page::GitAccounts => self.render_git_accounts(cx),
            Page::Notifications => self.render_notifications(cx),
            Page::Extensions => self.render_extensions(),
            Page::Agents => self.render_agents(cx),
            Page::Instructions => self.render_instructions(cx),
            Page::Integrations => self.render_integrations(cx),
            Page::Updates => self.render_updates(cx),
        };
        div().flex().flex_col().gap(px(20.)).children(cards).into_any_element()
    }

    /// The title and the explanation of a setting.
    fn label(&self, title: &'static str, text: &'static str, cx: &App) -> Div {
        let accent = theme::active_accent(cx).color();
        div().flex_1().min_w_0().flex().flex_col().gap(px(1.)).child(marked(title, &self.query, accent)).child(hint(text, theme::muted()))
    }

    /// A row with the setting on the left and its control on the right.
    fn row(&self, title: &'static str, text: &'static str, control: impl IntoElement, cx: &App) -> AnyElement {
        self.row_with_note(title, text, None, control, cx)
    }

    /// A row with one more line under its explanation (a warning, what a choice means).
    fn row_with_note(&self, title: &'static str, text: &'static str, note: Option<Div>, control: impl IntoElement, cx: &App) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(self.label(title, text, cx).children(note.map(|note| note.pt(px(4.)))))
            .child(div().flex_none().child(control))
            .into_any_element()
    }

    /// A row with a switch on the right; a click anywhere on it flips the setting.
    fn switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, flip: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        ui::toggle(id, on, theme::active_accent(cx).color())
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(self.label(title, text, cx))
            .on_click(cx.listener(move |this, _, _, cx| flip(this, cx)))
            .into_any_element()
    }

    fn ui_switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, edit: fn(&mut UiSettings), cx: &mut Context<Self>) -> AnyElement {
        self.switch(id, on, title, text, move |this, cx| this.change(edit, cx), cx)
    }

    fn claude_switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, edit: fn(&mut ClaudeSettings), cx: &mut Context<Self>) -> AnyElement {
        self.switch(id, on, title, text, move |this, cx| this.change_claude(edit, cx), cx)
    }

    fn render_appearance(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let size = self.settings.font_size();
        let step = |id: &'static str, label: &'static str, delta: f32, enabled: bool, cx: &mut Context<Self>| {
            ui::small_button(id, label)
                .size(px(28.))
                .px(px(0.))
                .when(!enabled, |b| b.opacity(0.4))
                .when(enabled, |b| {
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        let next = (this.settings.font_size() + delta).clamp(UiSettings::MIN_FONT_SIZE, UiSettings::MAX_FONT_SIZE);
                        this.change(|s| s.editor_font_size = next, cx);
                    }))
                })
        };
        let stepper = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(step("settings-font-minus", "−", -1., size > UiSettings::MIN_FONT_SIZE, cx))
            .child(div().id("settings-font-size").test_support().w(px(44.)).text_center().child(format!("{size:.0} px")))
            .child(step("settings-font-plus", "+", 1., size < UiSettings::MAX_FONT_SIZE, cx));
        let zoom = self.settings.zoom();
        let zoom_step = |id: &'static str, label: &'static str, up: bool, enabled: bool, cx: &mut Context<Self>| {
            ui::small_button(id, label)
                .size(px(28.))
                .px(px(0.))
                .when(!enabled, |b| b.opacity(0.4))
                .when(enabled, |b| b.on_click(cx.listener(move |this, _, _, cx| this.change(|s| s.ui_zoom = s.zoom_step(up), cx))))
        };
        let zoom_stepper = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .when(zoom != UiSettings::DEFAULT_ZOOM, |row| {
                row.child(
                    ui::small_button("settings-zoom-reset", "Reset")
                        .h(px(28.))
                        .px(px(8.))
                        .on_click(cx.listener(|this, _, _, cx| this.change(|s| s.ui_zoom = UiSettings::DEFAULT_ZOOM, cx))),
                )
            })
            .child(zoom_step("settings-zoom-minus", "−", false, zoom > UiSettings::MIN_ZOOM, cx))
            .child(div().id("settings-zoom").test_support().w(px(44.)).text_center().child(format!("{zoom:.0}%")))
            .child(zoom_step("settings-zoom-plus", "+", true, zoom < UiSettings::MAX_ZOOM, cx));
        let mut cards = vec![
            card(
                "Interface",
                vec![self.row("Zoom", "Makes all text, icons and spacing bigger or smaller. Also Cmd+= and Cmd+−, Cmd+0 for 100%.", zoom_stepper, cx)],
            ),
            card("Editor", vec![self.row("Font size", "Used by editor tabs, diffs and the terminal; changes show right away.", stepper, cx)]),
            card(
                "Motion",
                vec![self.ui_switch(
                    "settings-reduce-motion",
                    self.settings.reduce_motion,
                    "Reduce motion",
                    "Skip fades and slides: menus, cards and colours switch instantly.",
                    |s| s.reduce_motion = !s.reduce_motion,
                    cx,
                )],
            ),
            card(
                "Layout",
                vec![self.ui_switch(
                    "settings-default-agentic-mode",
                    self.settings.default_agentic_mode,
                    "Agentic mode by default",
                    "A worktree opens with just its conversation, centered, no files, editor or terminal. The sparkle button in the title bar still switches it either way.",
                    |s| s.default_agentic_mode = !s.default_agentic_mode,
                    cx,
                )],
            ),
        ];
        // elsewhere there is no browser of our own: links always open in the system's
        if cfg!(target_os = "macos") {
            cards.push(card(
                "Links",
                vec![self.ui_switch(
                    "settings-links-in-app-browser",
                    self.settings.links_in_app_browser,
                    "Open links in Tandom's browser",
                    "Links clicked in a terminal, a conversation or a Markdown preview open in a browser tab of the worktree. Off, your default browser opens them.",
                    |s| s.links_in_app_browser = !s.links_in_app_browser,
                    cx,
                )],
            ));
        }
        cards
    }

    fn render_workspaces(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let dir_changed = {
            let typed = self.typed_dir(cx);
            !typed.as_os_str().is_empty() && typed != self.projects_dir
        };
        let found = match self.workspace_count {
            0 => "No workspaces in this folder yet.".to_string(),
            1 => "1 workspace in this folder.".to_string(),
            n => format!("{n} workspaces in this folder."),
        };
        let status = match &self.error {
            Some(error) => hint(error.clone(), theme::red_text()),
            None => hint(found, theme::muted()),
        };
        let folder = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .child(self.label("Projects folder", "Tandom looks here for workspaces: folders with a .workspace.json.", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.dir_input).id("settings-dir").small().h(px(28.)).text_size(theme::font_size()).prefix(ui::glyph(assets::ICON_FOLDER, px(13.), theme::muted()))))
                    .child(ui::button("settings-browse", "Browse…", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))))
                    .child(
                        ui::button("settings-apply-dir", "Switch", ui::ButtonKind::Primary(accent), !dir_changed)
                            .when(dir_changed, |b| b.on_click(cx.listener(|this, _, window, cx| this.apply_dir(window, cx)))),
                    ),
            )
            .child(status);
        vec![card("Location", vec![folder.into_any_element()]), card("This workspace", vec![self.open_workspace_row(cx)])]
    }

    /// The open workspace's git repos (and issue tracker link) with a button to the Edit
    /// workspace dialog, which is where they are changed: the same one as the workspace menu's.
    fn open_workspace_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        let Some(open) = &self.open_workspace else {
            return div()
                .px(px(14.))
                .py(px(12.))
                .child(hint("Open a workspace (or a folder that is a git checkout) to edit its repos, their setup commands and its issue tracker link here.", theme::muted()))
                .into_any_element();
        };
        let repos = match open.repos.as_slice() {
            [] => "No repos yet.".to_string(),
            [one] => format!("Repo: {one}"),
            many => format!("Repos: {}", many.join(", ")),
        };
        let about = if open.folder {
            "A git checkout opened as a folder: its setup command runs in each new worktree of it.".to_string()
        } else {
            "Add or remove git repos, set the setup command each new worktree runs, and the issue tracker link.".to_string()
        };
        let issue = open.issue_url.as_deref().map_or_else(|| "Issue tracker: not set".to_string(), |url| format!("Issue tracker: {url}"));
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(open.name.clone()))
                    .child(hint(about, theme::muted()))
                    .child(hint(repos, theme::text_soft()).pt(px(4.)).truncate())
                    .when(!open.folder, |d| d.child(hint(issue, theme::text_soft()).truncate())),
            )
            .child(
                div().flex_none().child(
                    ui::button("settings-edit-workspace", "Edit workspace…", ui::ButtonKind::Primary(accent), false)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::EditWorkspace))),
                ),
            )
            .into_any_element()
    }

    // ----- git accounts -------------------------------------------------------------------------

    /// Asks each host's CLI (git for Bitbucket) who is signed in.
    fn load_git_accounts(&mut self, cx: &mut Context<Self>) {
        self.git_asked = true;
        for (at, forge) in FORGES.into_iter().enumerate() {
            cx.spawn(async move |this, cx| {
                let account = cx.background_spawn(async move { api::forge_account(forge, "") }).await;
                this.update(cx, |this, cx| {
                    this.git_accounts[at] = Some(account);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn git_accounts_changed(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.git_error = result.err().map(SharedString::from);
        self.load_git_accounts(cx);
        cx.emit(SettingsEvent::GitAccounts);
        cx.notify();
    }

    /// Runs a change of the accounts off the UI thread, then looks who is signed in now.
    fn change_git_account(&mut self, change: impl FnOnce() -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { change() }).await;
            this.update(cx, |this, cx| this.git_accounts_changed(result, cx)).ok();
        })
        .detach();
    }

    /// An account: its name, whether it is the one in use, and what can be done with it.
    fn account_row(&self, forge: Forge, ix: usize, user: &str, about: &'static str, in_use: bool, cx: &mut Context<Self>) -> AnyElement {
        let (switch_to, leave) = (user.to_string(), user.to_string());
        let name = if user.is_empty() { "Signed in".to_string() } else { user.to_string() };
        let id = |what: &str| SharedString::from(format!("settings-git-{what}-{}-{ix}", forge.label().to_ascii_lowercase()));
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(14.))
            .py(px(10.))
            .child(ui::glyph(forge_icon(forge), px(18.), if in_use { theme::text() } else { theme::muted() }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().truncate().child(name))
                    .child(hint(about, theme::muted()).truncate()),
            )
            .when(!in_use, |row| {
                row.child(ui::button(id("use"), "Use", ui::ButtonKind::Secondary, false).on_click(cx.listener(move |this, _, _, cx| {
                    let user = switch_to.clone();
                    this.change_git_account(move || api::forge_switch_account(forge, "", &user), cx)
                })))
            })
            .child(ui::button(id("sign-out"), "Sign out", ui::ButtonKind::Secondary, false).on_click(cx.listener(move |this, _, _, cx| {
                let user = leave.clone();
                this.change_git_account(move || api::forge_sign_out(forge, "", &user), cx)
            })))
            .into_any_element()
    }

    fn render_git_accounts(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let mut cards = Vec::new();
        if let Some(error) = &self.git_error {
            cards.push(hint(error.clone(), theme::red_text()));
        }
        for (at, forge) in FORGES.into_iter().enumerate() {
            let mut rows = Vec::new();
            let account = &self.git_accounts[at];
            // the name of the button, and what is said beside it
            let mut offer: Option<(String, SharedString)> = None;
            let sign_in = format!("Sign in with {}", forge.label());
            match account {
                None => rows.push(div().px(px(14.)).py(px(12.)).child(hint("Looking who is signed in…", theme::muted())).into_any_element()),
                Some(Account::NoCli) => {
                    let command = forge.install_hint();
                    let about = format!("Signing in to {} goes through its {} tool, which is not installed. Run this in a terminal first: {command}", forge.label(), forge.cli());
                    rows.push(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(14.))
                            .py(px(10.))
                            .child(hint(about, theme::muted()).flex_1().min_w_0())
                            .child(
                                ui::button(ui::eid("settings-git-copy", at), "Copy command", ui::ButtonKind::Secondary, false)
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(command.into()))),
                            )
                            .child(
                                ui::button(ui::eid("settings-git-check", at), "Check again", ui::ButtonKind::Secondary, false)
                                    .on_click(cx.listener(|this, _, _, cx| this.load_git_accounts(cx))),
                            )
                            .into_any_element(),
                    );
                }
                Some(Account::LoggedOut { why, others }) => {
                    rows.extend(others.iter().enumerate().map(|(ix, user)| self.account_row(forge, ix + 1, user, "Not in use", false, cx)));
                    // the CLIs' "run auth login" is what the button is for
                    let plain = why.contains("auth login") || why.contains("Settings") || why.contains("401");
                    offer = Some((sign_in, if plain { "Not signed in.".into() } else { why.clone().into() }));
                }
                Some(Account::LoggedIn { user, others, .. }) => {
                    rows.push(self.account_row(forge, 0, user, if others.is_empty() { "Signed in" } else { "In use" }, true, cx));
                    rows.extend(others.iter().enumerate().map(|(ix, user)| self.account_row(forge, ix + 1, user, "Not in use", false, cx)));
                    offer = Some(match forge {
                        Forge::GitHub => ("Add account".into(), "Add another account; you choose which one is in use.".into()),
                        _ => ("Switch account".into(), format!("Sign in with another account in place of this one. {} keeps one.", if forge == Forge::GitLab { "glab" } else { "git" }).into()),
                    });
                }
            }
            let view = &self.sign_ins[at];
            if !view.read(cx).is_idle() {
                rows.push(div().px(px(14.)).py(px(12.)).child(view.clone()).into_any_element());
            } else if let Some((label, about)) = offer {
                let kind = if matches!(account, Some(Account::LoggedIn { .. })) { ui::ButtonKind::Secondary } else { ui::ButtonKind::Primary(accent) };
                let view = view.clone();
                rows.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .px(px(14.))
                        .py(px(10.))
                        .child(hint(about, theme::muted()).flex_1().min_w_0())
                        .child(ui::button(ui::eid("settings-git-sign-in", at), label, kind, false).on_click(cx.listener(move |_, _, window, cx| {
                            view.update(cx, |view, cx| view.start(String::new(), window, cx));
                            cx.notify();
                        })))
                        .into_any_element(),
                );
            }
            cards.push(card(forge.label(), &self.query, accent, rows));
        }
        cards.push(hint(
            "These are the accounts of gh, glab and git on this computer: signing in, out or switching here does the same in your terminal. For GitHub Enterprise or a self-hosted GitLab, enter the host under Clone repository.",
            theme::muted(),
        ));
        cards
    }

    fn render_notifications(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        vec![
            card(
                "Alerts",
                vec![
                    self.ui_switch(
                        "settings-notify-in-app",
                        self.settings.notify_in_app,
                        "Cards in the window",
                        "A card slides in at the top right when another worktree finishes or needs input.",
                        |s| s.notify_in_app = !s.notify_in_app,
                        cx,
                    ),
                    self.ui_switch(
                        "settings-notify-native",
                        self.settings.notify_native,
                        "System notifications",
                        "Pops up at the top right of the screen while Tandom is in the background.",
                        |s| s.notify_native = !s.notify_native,
                        cx,
                    ),
                ],
            ),
            card(
                "Sounds",
                vec![
                    self.claude_switch(
                        "settings-claude-sound-done",
                        self.claude.sound_done,
                        "Sound when done",
                        "A chime when Claude finishes a turn.",
                        |s| s.sound_done = !s.sound_done,
                        cx,
                    ),
                    self.claude_switch(
                        "settings-claude-sound-question",
                        self.claude.sound_question,
                        "Sound on a question",
                        "A chime when Claude waits for an answer or a permission.",
                        |s| s.sound_question = !s.sound_question,
                        cx,
                    ),
                ],
            ),
        ]
    }

    /// The AI agents page: which agent new sessions use, a card per agent (its mark, how it
    /// signs in, what a new session starts with) and dev servers. Every agent in
    /// [`Provider::ALL`] gets its card; the instructions and the integrations are subpages.
    fn render_agents(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let view = cx.entity();
        let claude = &self.claude;

        let start_with = {
            let view = view.clone();
            let current = claude.provider;
            picker("settings-provider", current.cli_name().to_string())
                .icon(
                    Icon::empty()
                        .path(provider_mark_path(current))
                        .text_color(provider_mark_colour(current)),
                )
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                    Provider::ALL
                        .into_iter()
                        .fold(menu.check_side(Side::Right), |menu, value| {
                            let icon = Icon::empty()
                                .path(provider_mark_path(value))
                                .text_color(provider_mark_colour(value));
                            menu.item(
                                PopupMenuItem::new(value.cli_name())
                                    .icon(icon)
                                    .checked(current == value)
                                    .on_click(window.listener_for(
                                        &view,
                                        move |this: &mut SettingsDialog, _, _, cx| {
                                            this.change_claude(|s| s.provider = value, cx)
                                        },
                                    )),
                            )
                        })
                })
        };
        let mut cards = vec![card(
            "New sessions",
            &self.query,
            accent,
            vec![self.row("Start with", "The agent a new session talks to. A session can switch with the agent button under its input.", start_with, cx)],
        )
        .child(hint("Each session can still pick its own agent, model, effort and permissions under its input.", theme::muted()))];
        for provider in Provider::ALL {
            cards.push(self.agent_card(provider, accent, cx));
        }
        cards.push(card(
            "Dev servers",
            &self.query,
            accent,
            vec![self.claude_switch(
                "settings-claude-open-dev-servers",
                claude.open_dev_servers,
                "Open in a browser tab",
                "When an agent starts a dev server (npm run dev, php artisan serve, …) its page opens next to your files.",
                |s| s.open_dev_servers = !s.open_dev_servers,
                cx,
            )],
        ));
        cards
    }

    /// One agent's card: its mark and name above, then how it signs in and what a new session
    /// of it starts with.
    fn agent_card(&self, provider: Provider, accent: Hsla, cx: &mut Context<Self>) -> Div {
        let view = cx.entity();
        let defaults = self.claude.defaults_for(provider);
        let models = self
            .agent_models
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, models)| models.clone())
            .unwrap_or_default();
        // driver ids: settings-claude-model, settings-codex-effort, ...
        let id = |what: &str| {
            SharedString::from(format!(
                "settings-{}-{what}",
                provider.name().to_ascii_lowercase()
            ))
        };

        let model = {
            let view = view.clone();
            let current = defaults.default_model.clone();
            // Claude has no stored default when it is on the latest; Codex names its own default
            let label = match (current.as_deref(), provider) {
                (None, Provider::Claude) => "Latest".to_string(),
                _ => logic::model_label(&models, current.as_deref()),
            };
            picker(id("model"), label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                // the on-click that stores `chosen` as this provider's default model
                macro_rules! store {
                    ($chosen:expr) => {{
                        let chosen = $chosen;
                        window.listener_for(&view, move |this: &mut SettingsDialog, _, _, cx| {
                            let chosen = chosen.clone();
                            this.change_claude(|s| s.set_default_model(provider, chosen), cx)
                        })
                    }};
                }
                match provider {
                    // Claude: "Latest" (no stored default) then a concrete version per family
                    Provider::Claude => {
                        let menu = menu
                            .item(PopupMenuItem::new("Latest").checked(current.is_none()).on_click(store!(None)));
                        api::claude_model_families().into_iter().fold(menu, |menu, family| {
                            family.models.into_iter().fold(menu.separator().label(family.label), |menu, version| {
                                let chosen = version.id.clone();
                                menu.item(
                                    PopupMenuItem::new(version.label)
                                        .checked(current == version.id)
                                        .on_click(store!(chosen)),
                                )
                            })
                        })
                    }
                    // Codex: its own flat list, Default included
                    Provider::Codex => models.iter().cloned().fold(menu, |menu, choice| {
                        let chosen = choice.id.clone();
                        menu.item(
                            PopupMenuItem::new(choice.label).checked(current == choice.id).on_click(store!(chosen)),
                        )
                    }),
                }
            })
        };
        let effort =
            {
                let view = view.clone();
                let current = defaults.default_effort.clone();
                picker(id("effort"), logic::effort_label(current.as_deref()))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                        api::efforts_for(provider)
                            .into_iter()
                            .fold(menu, |menu, choice| {
                                let chosen = choice.id.clone();
                                menu.item(
                                    PopupMenuItem::new(choice.label)
                                        .checked(current == choice.id)
                                        .on_click(window.listener_for(
                                            &view,
                                            move |this: &mut SettingsDialog, _, _, cx| {
                                                let chosen = chosen.clone();
                                                this.change_claude(
                                                    |s| s.set_default_effort(provider, chosen),
                                                    cx,
                                                )
                                            },
                                        )),
                                )
                            })
                    })
            };
        let mode = self.claude.permission_mode_for(provider);
        let permissions = {
            let view = view.clone();
            let current = mode.clone();
            picker(id("permissions"), logic::permission_label(&current)).dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |menu, window, _| {
                    api::permission_modes_for(provider)
                        .into_iter()
                        .fold(menu, |menu, choice| {
                            menu.item(
                                PopupMenuItem::new(choice.label)
                                    .checked(current == choice.id)
                                    .on_click(window.listener_for(
                                        &view,
                                        move |this: &mut SettingsDialog, _, _, cx| {
                                            this.change_claude(
                                                |s| {
                                                    s.set_permission_mode(
                                                        provider,
                                                        choice.id.to_string(),
                                                    )
                                                },
                                                cx,
                                            )
                                        },
                                    )),
                            )
                        })
                },
            )
        };
        let hint_text = logic::permission_hint(&mode);
        let colour = if api::is_full_access(&mode) {
            theme::red_text()
        } else {
            theme::muted()
        };
        let permission_note = (!hint_text.is_empty()).then(|| hint(hint_text, colour));

        let mut rows = vec![self.cli_row(provider, cx)];
        if provider == Provider::Claude {
            rows.push(self.claude_sign_in(cx));
        }
        rows.push(self.row("Model", "The model a new session starts on.", model, cx));
        rows.push(self.row("Effort", provider.effort_about(), effort, cx));
        rows.push(self.row_with_note(
            provider.permission_title(),
            provider.permission_about(),
            permission_note,
            permissions,
            cx,
        ));

        let title = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .child(provider_mark(provider, px(14.)))
            .child(
                div()
                    .text_size(theme::font_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_soft())
                    .child(marked(provider.cli_name(), &self.query, accent)),
            )
            .child(
                div()
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child(provider.vendor()),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(title)
            .child(rows_box(rows))
            .child(hint(format!("{} {}", provider.about(), provider.sign_in_hint()), theme::muted()))
    }

    /// Claude Code's sign-in: its own login or an API key.
    fn claude_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let current = self.claude.connection;
        let label = match current {
            ClaudeConnection::Login => "Claude Code login",
            ClaudeConnection::ApiKeyEnv => "API key from environment",
        };
        let connection = picker("settings-claude-connection", label.to_string())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                let choices = [
                    (ClaudeConnection::Login, "Claude Code login"),
                    (ClaudeConnection::ApiKeyEnv, "API key from environment"),
                ];
                choices.into_iter().fold(menu, |menu, (value, label)| {
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(current == value)
                            .on_click(window.listener_for(
                                &view,
                                move |this: &mut SettingsDialog, _, _, cx| {
                                    this.change_claude(|s| s.connection = value, cx)
                                },
                            )),
                    )
                })
            });
        let key_missing = current == ClaudeConnection::ApiKeyEnv && !api::api_key_in_env();
        let key_note = key_missing.then(|| {
            hint(
                "ANTHROPIC_API_KEY isn't set where Tandom was started. Start it with the key set, or sign in with Claude Code instead.",
                theme::amber_text(),
            )
        });
        self.row_with_note(
            "Sign in with",
            "How the Claude Code CLI gets access.",
            key_note,
            connection,
            cx,
        )
    }

    /// Instructions sent along with every session's prompt: "General" (every workspace, every
    /// agent), "This workspace" (only while a workspace is open) and the commit-message prompt.
    fn render_instructions(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);

        let general = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .child(self.label("General", "Told to every session, in every workspace, whichever agent runs it.", cx))
            .child(Textarea::new(&self.general_instructions).text_size(theme::font_size()));

        let workspace_card = match &self.workspace {
            Some((_, name)) => {
                let note: SharedString = format!("Added on top of \"General\", only in {name}.").into();
                let project = div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(marked("This workspace", &self.query, accent))
                            .child(hint(note, theme::muted())),
                    )
                    .child(Textarea::new(&self.project_instructions).text_size(theme::font_size()));
                card("This workspace", vec![project.into_any_element()])
            }
            None => card(
                "This workspace",
                vec![
                    div()
                        .px(px(14.))
                        .py(px(12.))
                        .child(hint("Open a workspace to give it its own instructions.", theme::muted()))
                        .into_any_element(),
                ],
            ),
        };

        let reset = ui::button("settings-reset-commit-prompt", "Reset to default", ui::ButtonKind::Secondary, false)
            .on_click(cx.listener(|this, _, window, cx| this.reset_commit_message_instructions(window, cx)));
        let commit = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(12.))
                    .child(self.label(
                        "Commit messages",
                        "Fully replaces the instructions \"Generate commit message\" sends; not added on top of them.",
                        cx,
                    ))
                    .child(reset),
            )
            .child(Textarea::new(&self.commit_message_instructions).text_size(theme::font_size()));

        vec![card("Every session", vec![general.into_any_element()]), workspace_card, card("Commit messages", vec![commit.into_any_element()])]
    }

    /// MCP servers (sent in every Claude session's `--mcp-config`, and as Codex's `-c
    /// mcp_servers.*` overrides) and Claude Code skills (read and written directly under
    /// `~/.claude/skills`; Codex has no skills equivalent, so that card only affects Claude).
    fn render_integrations(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);

        let mut mcp_rows: Vec<AnyElement> = self
            .mcp_rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let id = row.id;
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                ui::toggle(ui::eid("settings-mcp-on", ix), row.enabled, accent)
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_mcp_row(id, cx))),
                            )
                            .child(div().flex_1().min_w_0().child(Input::new(&row.name).id(ui::eid("settings-mcp-name", ix)).small().text_size(theme::font_size())))
                            .child(div().flex_1().min_w_0().child(Input::new(&row.command).id(ui::eid("settings-mcp-command", ix)).small().text_size(theme::font_size())))
                            .child(
                                ui::icon_button(ui::eid("settings-mcp-remove", ix), assets::ICON_TRASH, false)
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove_mcp_row(id, cx))),
                            ),
                    )
                    .child(Input::new(&row.args).id(ui::eid("settings-mcp-args", ix)).small().text_size(theme::font_size()))
                    .child(Textarea::new(&row.env).text_size(theme::font_size()))
                    .into_any_element()
            })
            .collect();
        mcp_rows.push(
            div()
                .px(px(14.))
                .py(px(10.))
                .child(
                    ui::button("settings-mcp-add", "Add server", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, window, cx| {
                        this.add_mcp_row(McpServerConfig { enabled: true, ..Default::default() }, window, cx)
                    })),
                )
                .into_any_element(),
        );

        let mut skill_rows: Vec<AnyElement> = self
            .skills
            .iter()
            .enumerate()
            .map(|(ix, skill)| {
                let remove_dir = skill.dir.clone();
                let open_dir = skill.dir.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(skill.name.clone()))
                            .child(hint(skill.description.clone(), theme::muted())),
                    )
                    .child(
                        ui::button(ui::eid("settings-skill-open", ix), "Open folder", ui::ButtonKind::Secondary, false)
                            .on_click(move |_, _, cx| cx.reveal_path(&open_dir)),
                    )
                    .child(
                        ui::icon_button(ui::eid("settings-skill-delete", ix), assets::ICON_TRASH, false)
                            .on_click(cx.listener(move |this, _, window, cx| this.delete_skill(remove_dir.clone(), window, cx))),
                    )
                    .into_any_element()
            })
            .collect();
        if self.skills.is_empty() {
            skill_rows.push(div().px(px(14.)).py(px(10.)).child(hint("No skills yet.", theme::muted())).into_any_element());
        }
        if let Some(error) = &self.skills_error {
            skill_rows.push(div().px(px(14.)).py(px(10.)).child(hint(error.clone(), theme::red_text())).into_any_element());
        }
        skill_rows.push(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .py(px(10.))
                .child(div().flex_1().min_w_0().child(Input::new(&self.new_skill_name).id("settings-skill-name").small().h(px(28.)).text_size(theme::font_size())))
                .child(
                    ui::button("settings-skill-create", "Create", ui::ButtonKind::Secondary, false)
                        .on_click(cx.listener(|this, _, window, cx| this.create_skill(window, cx))),
                )
                .into_any_element(),
        );

        vec![card("MCP servers", mcp_rows), card("Skills", skill_rows)]
    }

    #[cfg(not(target_os = "macos"))]
    fn render_extensions(&self) -> Vec<Div> {
        vec![hint("The browser in Tandom is only there on macOS.", theme::muted())]
    }

    #[cfg(target_os = "macos")]
    fn render_extensions(&self) -> Vec<Div> {
        vec![div().child(self.extensions.clone())]
    }

    fn render_updates(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let version = div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(format!("Tandom {}", tandom_core::update::CURRENT))
                    .child(hint("The version you're running.", theme::muted())),
            )
            .child(ui::button("settings-check-now", "Check now", ui::ButtonKind::Secondary, false).on_click(|_, _, cx| crate::updater::check_now(cx)))
            .into_any_element();
        let log_dir = tandom_core::log::dir();
        let diagnostics = vec![
            setting_row(
                "Report a problem",
                "Opens a new issue on GitHub. Paste the diagnostics into it.",
                ui::button("settings-report-problem", "Open GitHub", ui::ButtonKind::Secondary, false)
                    .on_click(|_, _, cx| crate::diagnostics::open_issue(cx)),
            ),
            setting_row(
                "Copy diagnostics",
                "Your version, system, which tools Tandom found, the last crash and the end of the log.",
                ui::button("settings-copy-diagnostics", "Copy", ui::ButtonKind::Secondary, false)
                    .on_click(|_, _, cx| crate::diagnostics::copy(cx)),
            ),
            setting_row(
                "Log",
                tandom_core::log::file().display().to_string(),
                ui::button("settings-open-log", "Show in folder", ui::ButtonKind::Secondary, false)
                    .on_click(move |_, _, cx| cx.reveal_path(&log_dir.join("tandom.log"))),
            ),
        ];
        vec![
            card(
                "Version",
                vec![
                    version,
                    self.ui_switch(
                        "settings-check-updates",
                        self.settings.check_updates,
                        "Check automatically",
                        "Looks on GitHub at launch and every few hours.",
                        |s| s.check_updates = !s.check_updates,
                        cx,
                    ),
                ],
            ),
            card("Diagnostics", diagnostics),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::Page;

    #[test]
    fn search_finds_pages_by_title_and_words() {
        let found = |query: &str| Page::ALL.into_iter().filter(|page| page.matches(query)).collect::<Vec<_>>();
        assert_eq!(found("font"), vec![Page::Appearance]);
        assert_eq!(found("bitwarden"), vec![Page::Extensions]);
        assert_eq!(found("sound"), vec![Page::Notifications]);
        assert_eq!(found("bitbucket"), vec![Page::GitAccounts]);
        assert_eq!(found("projects"), vec![Page::Workspaces]);
        assert_eq!(found("setup command"), vec![Page::Workspaces]);
        assert_eq!(found("repos"), vec![Page::Workspaces]);
        assert_eq!(found("model"), vec![Page::Agents]);
        assert_eq!(found("openai"), vec![Page::Agents]);
        assert_eq!(found("commit message"), vec![Page::Instructions]);
        assert_eq!(found("skill"), vec![Page::Integrations]);
        assert_eq!(found("version"), vec![Page::Agents, Page::Updates]);
        assert!(found("nothing like this").is_empty());
    }
}
