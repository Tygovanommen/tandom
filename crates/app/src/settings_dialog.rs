//! App settings, opened with the gear at the bottom of the rail.
//!
//! A sidebar of pages (with a search field that narrows them down) and the chosen page on the
//! right: a title, a line about what it is for, and its settings in rounded cards, each row with
//! its explanation on the left and its control on the right.
//!
//! The pages: Appearance (theme, font size, reduced motion, where links open), Keyboard shortcuts
//! (`keys_page.rs`), Workspaces (the projects folder, and the
//! open workspace's repos with a button to the Edit workspace dialog), Git accounts (signing in to
//! GitHub, GitLab and Bitbucket),
//! Notifications (cards, desktop notifications, sounds), Extensions (`extensions_page.rs`: a catalog of add-ons for the browser tabs, and Jira, which has a subpage
//! once it is installed: `jira_page.rs`), AI agents (which agent new sessions
//! use, and per agent in `Provider::ALL` a card with its mark: its CLI's version with an Update
//! button, sign-in and what a new session starts with; dev servers) with its subpages below it, shown while one of them or the page itself is open, or with the chevron in its row: Instructions (sent along with
//! every session's prompt, and the commit-message prompt), Helpers (`helpers_page.rs`: the user's own subagents), Skills (`skills_page.rs`), Permissions (`permissions_page.rs`) and Integrations (MCP servers); and About. Every change is applied and saved at once by the shell
//! (`SettingsEvent`), so there is nothing to confirm: Escape or the cross closes the dialog.

use std::path::PathBuf;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{FocusableExt as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ClaudeConnection, ClaudeSettings, ColourTheme, McpServerConfig, Account, Forge, ModelChoice, Provider, Sound, UiSettings, WritingTask};

use crate::access::{self, Explained as _};
use crate::theme::px;
use crate::claude_panel::{logic, provider_mark};
use crate::colour_picker::{ColourPicked, ColourPicker};
use crate::helpers_page::{HelpersPage, HelpersPageEvent};
use crate::permissions_page::{PermissionsPage, PermissionsPageEvent};
use crate::skills_page::{SkillsPage, SkillsPageEvent};
use crate::jira_page::{JiraPage, JiraPageEvent};
use crate::keys_page::{KeysPage, KeysPageEvent};
use crate::sign_in::{SignInEvent, SignInView};
use crate::{assets, collapse, theme, ui};

pub enum SettingsEvent {
    /// A setting changed: apply and save it.
    Ui(UiSettings),
    /// Another projects folder was chosen (it exists): save it and look for workspaces there.
    ProjectsDir(PathBuf),
    /// A Claude setting changed: save it and pass it to every open Claude panel.
    Claude(Box<ClaudeSettings>),
    /// The open workspace's instructions changed: save them (keyed by `root`) and pass them to
    /// every open panel of that workspace.
    ProjectInstructions { root: PathBuf, text: String },
    /// Update was clicked for an agent's CLI: type `command` into a terminal. `version` is the
    /// one installed now, to tell when the update is done.
    UpdateCli { provider: Provider, command: String, version: String },
    /// Uninstall was clicked for an agent's CLI: ask, then type `command` into a terminal.
    /// `program` is the copy it removes.
    UninstallCli { provider: Provider, command: String, program: PathBuf },
    /// "Edit workspace…" was clicked: close Settings and open the Edit workspace dialog of the
    /// open workspace (its repos, their setup commands, the issue tracker link).
    EditWorkspace,
    /// A colour was picked for the open workspace: its name or hex code ([`theme::WorkspaceAccent::named`]).
    WorkspaceColour(String),
    /// Signed in, out or to another git account: ask about pull requests again.
    GitAccounts,
    /// The issues of the open workspace are on this Jira site.
    WorkspaceJira(String),
}

/// The open workspace as the Workspaces page shows it, with the Edit workspace button.
pub struct OpenWorkspace {
    pub name: String,
    /// A plain folder that is a git checkout: it has no repos to manage, only its setup command.
    pub folder: bool,
    /// Its repos' names, in config order.
    pub repos: Vec<String>,
    pub issue_url: Option<String>,
    pub colour: theme::WorkspaceAccent,
}

/// The dialog's size; it shrinks with a small window.
pub fn dialog_width() -> Pixels { px(960.) }
fn dialog_height() -> Pixels { px(660.) }
fn sidebar_width() -> Pixels { px(212.) }

/// A page of the settings, in the order of the sidebar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Appearance,
    /// Every command's keys (`keys_page.rs`).
    Keys,
    Workspaces,
    GitAccounts,
    Notifications,
    /// Add-ons for the in-app browser, and Jira.
    Extensions,
    /// The Jira extension's own page (`jira_page.rs`), in the sidebar once it is installed.
    Jira,
    /// AI agents: which agent new sessions use, a card per agent, and dev servers. Its
    /// subpages follow it.
    Agents,
    Instructions,
    /// The user's own subagents (`helpers_page.rs`).
    Helpers,
    /// The user's own skills (`skills_page.rs`).
    Skills,
    /// What Claude may do without asking (`permissions_page.rs`).
    Permissions,
    Integrations,
    /// Talking instead of typing (`dictation_page.rs`); macOS only.
    Dictation,
    Updates,
}

impl Page {
    const ALL: [Page; 15] = [
        Page::Appearance,
        Page::Workspaces,
        Page::GitAccounts,
        Page::Notifications,
        Page::Keys,
        Page::Extensions,
        Page::Jira,
        Page::Agents,
        Page::Instructions,
        Page::Helpers,
        Page::Skills,
        Page::Permissions,
        Page::Integrations,
        Page::Dictation,
        Page::Updates,
    ];

    /// The page it sits under in the sidebar: listed below it while that one is unfolded.
    fn parent(self) -> Option<Page> {
        match self {
            Page::Instructions | Page::Helpers | Page::Skills | Page::Permissions | Page::Integrations => Some(Page::Agents),
            Page::Jira => Some(Page::Extensions),
            _ => None,
        }
    }

    /// The pages in the sidebar: all, or those that match the (lower-case) search text. Jira is
    /// one of them once it is installed; before that its words find Extensions.
    fn listed(query: &str, jira: bool) -> Vec<Page> {
        let found = |page: Page| query.is_empty() || page.matches(query) || (page == Page::Extensions && !jira && Page::Jira.matches(query));
        Page::ALL.into_iter().filter(|&page| (page != Page::Jira || jira) && (page != Page::Dictation || cfg!(target_os = "macos")) && found(page)).collect()
    }

    /// The rows of the sidebar: every page, with subpages only under an unfolded one. A search
    /// shows what it finds, folded or not, and a found subpage with the page it is under.
    fn rows(query: &str, jira: bool, unfolded: &[Page]) -> Vec<Page> {
        let listed = Page::listed(query, jira);
        if query.is_empty() {
            return listed.into_iter().filter(|page| page.parent().is_none_or(|parent| unfolded.contains(&parent))).collect();
        }
        Page::ALL.into_iter().filter(|page| listed.contains(page) || listed.iter().any(|found| found.parent() == Some(*page))).collect()
    }

    /// Whether it has subpages to fold.
    fn folds(self, jira: bool) -> bool {
        Page::listed("", jira).iter().any(|page| page.parent() == Some(self))
    }

    /// An extension's page has its logo beside its title.
    fn logo(self) -> Option<&'static str> {
        (self == Page::Jira).then_some(assets::LOGO_JIRA)
    }

    fn title(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Keys => "Keyboard shortcuts",
            Page::Workspaces => "Workspaces",
            Page::GitAccounts => "Git accounts",
            Page::Jira => "Jira",
            Page::Notifications => "Notifications",
            Page::Extensions => "Extensions",
            Page::Agents => "AI agents",
            Page::Instructions => "Instructions",
            Page::Helpers => "Helpers",
            Page::Skills => "Skills",
            Page::Permissions => "Permissions",
            Page::Integrations => "Integrations",
            Page::Dictation => "Dictation",
            Page::Updates => "About",
        }
    }

    /// The line under the page's title; empty where the title says enough.
    fn intro(self) -> SharedString {
        match self {
            Page::Appearance => "".into(),
            Page::Keys => "".into(),
            Page::Workspaces => "".into(),
            Page::GitAccounts => "Used to clone, push and show pull requests.".into(),
            Page::Jira => "Pick your issues when you make a worktree.".into(),
            Page::Notifications => "When an agent needs you or finishes while you look at something else.".into(),
            Page::Extensions => "Your issue tracker, and password managers for the built-in browser.".into(),
            Page::Agents => "".into(),
            Page::Instructions => "Sent along with what you type.".into(),
            Page::Helpers => "Agents with one job, that Claude asks for help. Call one yourself with @ in your message.".into(),
            Page::Skills => "Ways of working that Claude follows when they fit. Call one yourself with / at the start of your message.".into(),
            Page::Permissions => "What Claude Code may do without asking, per workspace.".into(),
            Page::Integrations => "Tools every session can use.".into(),
            Page::Dictation => "Talk instead of type, with the microphone button under your prompt.".into(),
            Page::Updates => "".into(),
        }
    }

    /// Its icon in the sidebar; a subpage has none.
    fn icon(self) -> Option<&'static str> {
        match self {
            Page::Appearance => Some("icons/palette.svg"),
            Page::Keys => Some("icons/keyboard.svg"),
            Page::Workspaces => Some(assets::ICON_FOLDER),
            Page::GitAccounts => Some(assets::ICON_GIT),
            Page::Notifications => Some("icons/bell.svg"),
            Page::Extensions => Some(assets::ICON_PUZZLE),
            Page::Agents => Some(assets::ICON_SPARKLES),
            Page::Dictation => Some(assets::ICON_MIC),
            Page::Updates => Some("icons/info.svg"),
            Page::Jira | Page::Instructions | Page::Helpers | Page::Skills | Page::Permissions | Page::Integrations => None,
        }
    }

    /// The driver id of its row in the sidebar: `click id:settings-page-agents`.
    fn id(self) -> &'static str {
        match self {
            Page::Appearance => "settings-page-appearance",
            Page::Keys => "settings-page-keys",
            Page::Workspaces => "settings-page-workspaces",
            Page::GitAccounts => "settings-page-git-accounts",
            Page::Jira => "settings-page-jira",
            Page::Notifications => "settings-page-notifications",
            Page::Extensions => "settings-page-extensions",
            Page::Agents => "settings-page-agents",
            Page::Instructions => "settings-page-instructions",
            Page::Helpers => "settings-page-helpers",
            Page::Skills => "settings-page-skills",
            Page::Permissions => "settings-page-permissions",
            Page::Integrations => "settings-page-integrations",
            Page::Dictation => "settings-page-dictation",
            Page::Updates => "settings-page-updates",
        }
    }

    /// What the search field finds the page by, besides its title: the words on it.
    fn keywords(self) -> &'static [&'static str] {
        match self {
            Page::Appearance => &["Theme", "Dark mode", "Light mode", "Colours", "Midnight", "Black", "Aubergine", "Forest", "Mocha", "Sand", "Sage", "Zoom", "Interface", "size", "bigger", "smaller", "Font size", "Editor", "Reduce motion", "animation", "Motion", "Agentic mode", "Focus", "Links", "Browser", "Default browser"],
            Page::Keys => &["Keys", "Hotkeys", "Keymap", "Key bindings", "Keybindings"],
            Page::Workspaces => &[
                "Projects folder",
                "directory",
                "workspace.json",
                "This workspace",
                "Colour",
                "Color",
                "Finder",
                "Edit workspace",
                "Git",
                "Repos",
                "Repository",
                "Clone",
                "Remote",
                "Setup command",
                "Branch name",
                "Copied files",
                "Ports",
                "Databases",
                "Side by side",
                "Issue tracker",
                "Links for Herd and Valet",
                "symlinks",
                "Reopen workspaces",
                "Startup",
                "Restart",
                "Remember",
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
            Page::Jira => &["Atlassian", "Issues", "Tickets", "JQL", "Sprint", "In progress", "Sign in", "API token"],
            Page::Extensions => &["Browser", "Marketplace", "Add-ons", "plugins"],
            Page::Notifications => &[
                "Cards in the window",
                "Desktop notifications",
                "Sounds",
                "Choose a sound",
                "Your own sounds",
                "Custom sounds",
                "Sound when done",
                "Sound on a question",
                "When it needs you",
                "When it is done",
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
                "Pull requests",
                "Video",
                "Record a demo",
                "Keep the Mac awake",
                "Sleep",
                "Lock screen",
                "Battery",
                "Models for writing",
                "Commit messages",
                "Haiku",
                "Sonnet",
                "Opus",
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
            Page::Helpers => &["Subagents", "Agents", "Team", "Tester", "Reviewer", "Security check", "@"],
            Page::Skills => &["SKILL.md", "Slash commands", "Way of working"],
            Page::Permissions => &["Always allow", "Allowed commands", "Rules", "Ask first"],
            Page::Integrations => &["MCP", "MCP servers", "plugins", "tools"],
            Page::Dictation => &["Microphone", "Voice", "Speech", "Talk", "Whisper", "Languages", "Dutch", "English", "Names and terms", "Clean up", "Headset", "Webcam"],
            Page::Updates => &["Updates", "Check automatically", "Check now", "version", "GitHub", "Diagnostics", "log", "crash", "bug", "Report a problem", "issue", "Licences", "Third-party", "trademarks"],
        }
    }

    /// Whether the (lower-case, non-empty) search text is in its title or its words.
    fn matches(self, query: &str) -> bool {
        let has = |text: &str| text.to_ascii_lowercase().contains(query);
        has(self.title())
            || self.keywords().iter().any(|k| has(k))
            || (self == Page::Keys && crate::keys_page::matches(query))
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

/// The pages whose subpages are shown in the sidebar, kept for the next time the dialog opens.
#[derive(Default)]
struct Unfolded(Vec<Page>);

impl Global for Unfolded {}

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
    /// The agents whose options are unfolded below their row; all are folded when the dialog opens.
    open_agents: Vec<Provider>,
    /// The open workspace, if any: its root and name. `None` when no ticket is open (a plain
    /// folder's "workspace" still counts: it just has no project instructions worth a field of
    /// its own, since finishing or reopening it keeps nothing).
    workspace: Option<(PathBuf, String)>,
    /// The open workspace's repos, for the "This workspace" card; `None` when none is open or
    /// it has nothing to edit (a plain folder that is not a git checkout).
    open_workspace: Option<OpenWorkspace>,
    /// The picker for a colour of the user's own, folded out below the open workspace's colours.
    colour_picker: Option<(Entity<ColourPicker>, Subscription)>,
    general_instructions: Entity<TextareaState>,
    project_instructions: Entity<TextareaState>,
    commit_message_instructions: Entity<TextareaState>,
    mcp_rows: Vec<McpServerRow>,
    next_mcp_row: u64,
    /// Who is signed in on each of [`FORGES`]; `None` while that is asked. Asked when the page is
    /// first shown, as it runs the hosts' CLIs.
    git_accounts: [Option<Account>; 3],
    git_asked: bool,
    /// The asking that runs now; a newer one takes its place.
    git_loading: Option<Task<()>>,
    /// The account button that was pressed, by its id; until the hosts are asked again who is
    /// signed in.
    git_busy: Option<SharedString>,
    git_error: Option<SharedString>,
    /// Why the folder for the user's own sounds could not be made.
    sounds_error: Option<SharedString>,
    #[cfg(target_os = "macos")]
    extensions: Entity<crate::extensions_page::ExtensionsPage>,
    jira: Entity<JiraPage>,
    helpers: Entity<HelpersPage>,
    skills: Entity<SkillsPage>,
    permissions: Entity<PermissionsPage>,
    #[cfg(target_os = "macos")]
    dictation: Entity<crate::dictation_page::DictationPage>,
    keys: Entity<KeysPage>,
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
            text_area("For example which repo owns what.", project_text, window, cx);
        let commit_default = if claude.commit_message_instructions.is_empty() {
            tandom_core::commit_message::SYSTEM_PROMPT.to_string()
        } else {
            claude.commit_message_instructions.clone()
        };
        let commit_message_instructions = text_area("", &commit_default, window, cx);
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
                    this.keys.update(cx, |keys, cx| keys.set_outer(&this.query, cx));
                    // The open page stays if it matches; otherwise the first page that does.
                    let pages = Page::listed(&this.query, this.settings.jira.installed);
                    if !this.query.is_empty() && !pages.contains(&this.page) {
                        if let Some(&page) = pages.first() {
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
        let jira = cx.new(|cx| JiraPage::new(settings.jira.clone(), window, cx));
        subscriptions.push(cx.subscribe(&jira, |this: &mut Self, _, event: &JiraPageEvent, cx| match event {
            JiraPageEvent::Open => this.select(Page::Jira, cx),
            JiraPageEvent::Changed(jira) => this.change(|s| s.jira = jira.clone(), cx),
            JiraPageEvent::WorkspaceSite(site) => {
                if let Some(open) = &mut this.open_workspace {
                    open.issue_url = Some(tandom_core::jira::issue_url(site));
                }
                cx.emit(SettingsEvent::WorkspaceJira(site.clone()));
            }
        }));
        let open = workspace.as_ref().map(|(root, name, _)| (api::AppState::key(root), name.clone()));
        let helpers = cx.new(|cx| HelpersPage::new(claude.helpers.clone(), open.clone(), window, cx));
        subscriptions.push(cx.subscribe(&helpers, |this: &mut Self, _, event: &HelpersPageEvent, cx| match event {
            HelpersPageEvent::Changed(helpers) => this.change_claude(|s| s.helpers = helpers.clone(), cx),
        }));
        let skills = cx.new(|cx| SkillsPage::new(claude.skills_off.clone(), open.clone(), window, cx));
        subscriptions.push(cx.subscribe(&skills, |this: &mut Self, _, event: &SkillsPageEvent, cx| match event {
            SkillsPageEvent::Changed(off) => this.change_claude(|s| s.skills_off = off.clone(), cx),
        }));
        let permissions = cx.new(|cx| PermissionsPage::new(claude.allowed.clone(), open, window, cx));
        subscriptions.push(cx.subscribe(&permissions, |this: &mut Self, _, event: &PermissionsPageEvent, cx| match event {
            PermissionsPageEvent::Changed(allowed) => this.change_claude(|s| s.allowed = allowed.clone(), cx),
        }));
        #[cfg(target_os = "macos")]
        let dictation = cx.new(|cx| crate::dictation_page::DictationPage::new(claude.dictation.clone(), window, cx));
        #[cfg(target_os = "macos")]
        subscriptions.push(cx.subscribe(&dictation, |this: &mut Self, _, event: &crate::dictation_page::DictationPageEvent, cx| match event {
            crate::dictation_page::DictationPageEvent::Changed(now) => this.change_claude(|s| s.dictation = tandom_core::dictation::DictationSettings { clean_up: s.dictation.clean_up, ..now.clone() }, cx),
        }));
        // drawn by this view
        #[cfg(target_os = "macos")]
        subscriptions.push(cx.observe(&dictation, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&helpers, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&skills, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&permissions, |_, _, cx| cx.notify()));
        let keys = cx.new(|cx| KeysPage::new(settings.keys.clone(), window, cx));
        subscriptions.push(cx.subscribe(&keys, |this: &mut Self, _, event: &KeysPageEvent, cx| match event {
            KeysPageEvent::Changed(keys) => this.change(|s| s.keys = keys.clone(), cx),
        }));
        #[cfg(target_os = "macos")]
        let extensions = cx.new(|cx| crate::extensions_page::ExtensionsPage::new(window, cx));
        // both are drawn (partly) by this view
        #[cfg(target_os = "macos")]
        subscriptions.push(cx.observe(&extensions, |_, _, cx| cx.notify()));
        subscriptions.push(cx.observe(&jira, |_, _, cx| cx.notify()));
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
            open_agents: Vec::new(),
            workspace: workspace.map(|(root, name, _)| (root, name)),
            open_workspace: None,
            colour_picker: None,
            general_instructions,
            project_instructions,
            commit_message_instructions,
            mcp_rows: Vec::new(),
            next_mcp_row: 0,
            git_accounts: [None, None, None],
            git_asked: false,
            git_loading: None,
            git_busy: None,
            git_error: None,
            sounds_error: None,
            #[cfg(target_os = "macos")]
            extensions,
            jira,
            helpers,
            skills,
            permissions,
            #[cfg(target_os = "macos")]
            dictation,
            keys,
            sign_ins,
            _subscriptions: subscriptions,
        };
        for server in claude.mcp_servers {
            this.add_mcp_row(server, window, cx);
        }
        this.check_clis(cx);
        if this.page == Page::GitAccounts {
            this.load_git_accounts(cx);
        }
        if this.page == Page::Jira {
            this.jira.update(cx, |jira, cx| jira.shown(cx));
        }
        if this.page == Page::Helpers {
            this.helpers.update(cx, |helpers, cx| helpers.shown(cx));
        }
        if this.page == Page::Skills {
            this.skills.update(cx, |skills, cx| skills.shown(cx));
        }
        this
    }

    /// Looks up each agent's CLI off the UI thread: first the copy on this computer (it answers
    /// at once), then the latest release, which is one request per CLI that can be updated from
    /// here. A copy that comes with another app is not asked about: it updates with that app.
    fn check_clis(&mut self, cx: &mut Context<Self>) {
        // and which models that copy of Claude Code lists
        let options = api::ClaudeOptions { connection: self.claude.connection, ..Default::default() };
        cx.spawn(async move |this, cx| {
            let models = cx
                .background_spawn(async move {
                    api::refresh_models(&options, false);
                    Provider::ALL.into_iter().map(|p| (p, api::models_for(p))).collect()
                })
                .await;
            this.update(cx, |this, cx| {
                this.agent_models = models;
                cx.notify();
            })
            .ok();
        })
        .detach();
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
    fn agent_row(&self, provider: Provider, cx: &mut Context<Self>) -> AnyElement {
        let quiet = |text: SharedString| hint(text, theme::muted()).flex_none().into_any_element();
        let said = |text: SharedString| hint(text, theme::muted()).truncate();
        let Some(cli) = self.clis.iter().find(|cli| cli.provider == provider).and_then(|cli| cli.installed.as_ref().map(|found| (found, &cli.latest)))
        else {
            return self.cli_row_with(provider, ui::loading_small("Looking for it on this computer…"), quiet("".into()), cx);
        };
        let (found, latest) = cli;
        let Some(program) = &found.program else {
            return self.cli_row_with(provider, said(provider.not_found().into()), quiet("".into()), cx);
        };
        // it runs in Claude Code, whose own row has the version and the update
        if provider == Provider::DeepSeek {
            let about = if api::deepseek_ready() { "Runs in Claude Code, with your DeepSeek API key" } else { provider.sign_in_hint() };
            return self.cli_row_with(provider, said(about.into()), quiet("".into()), cx);
        }
        // the home folder as `~`: shorter, and the path is only there to tell two copies apart
        let place = dirs::home_dir()
            .and_then(|home| program.strip_prefix(home).ok().map(|rest| format!("~/{}", rest.display())))
            .unwrap_or_else(|| program.display().to_string());
        let Some(version) = &found.version else {
            return self.cli_row_with(provider, said(format!("It did not say its version. {place}").into()), quiet("".into()), cx);
        };
        let latest_word = match (&found.update, latest) {
            (api::UpdateWay::WithApp(app), _) => format!(", updates with the {app} app"),
            (_, Some(Ok(latest))) if !api::cli_update_available(version, latest) => ", up to date".to_string(),
            _ => String::new(),
        };
        let about: SharedString = format!("{version}{latest_word}, {place}").into();
        let state = match (&found.update, latest) {
            (api::UpdateWay::WithApp(_), _) => quiet("".into()),
            (_, None) => ui::loading_small("Checking…").flex_none().into_any_element(),
            (_, Some(Err(why))) => {
                let why: SharedString = why.clone().into();
                div()
                    .id(SharedString::from(format!("settings-{}-version-unknown", provider.name().to_ascii_lowercase())))
                    .flex_none()
                    .explain(why.clone())
                    .child(hint("Could not check for a newer one", theme::muted()))
                    .into_any_element()
            }
            (_, Some(Ok(latest))) if !api::cli_update_available(version, latest) => quiet("".into()),
            (api::UpdateWay::Command(command), Some(Ok(latest))) => {
                let (command, version) = (command.clone(), version.clone());
                let tip: SharedString = format!("Types \"{command}\" into a terminal tab").into();
                ui::button(
                    SharedString::from(format!("settings-{}-update", provider.name().to_ascii_lowercase())),
                    format!("Update to {latest}"),
                    ui::ButtonKind::Secondary,
                    false,
                )
                .explain(tip.clone())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(SettingsEvent::UpdateCli { provider, command: command.clone(), version: version.clone() })
                }))
                .into_any_element()
            }
            (_, Some(Ok(latest))) => quiet(format!("{latest} is out. Update it the way you installed it").into()),
        };
        self.cli_row_with(provider, said(about), state, cx)
    }

    /// The button that removes an agent's CLI; `None` when it is not here or Tandom does not know
    /// how. DeepSeek has no program of its own: Claude Code's row removes that.
    fn uninstall_button(&self, provider: Provider, cx: &mut Context<Self>) -> Option<AnyElement> {
        let found = self.clis.iter().find(|cli| cli.provider == provider && provider != Provider::DeepSeek)?.installed.as_ref()?;
        let (command, program) = found.uninstall.clone().zip(found.program.clone())?;
        let label = format!("Uninstall {}", provider.cli_name());
        let id = SharedString::from(format!("settings-{}-uninstall", provider.name().to_ascii_lowercase()));
        let button = ui::icon_button(id, assets::ICON_TRASH, false)
            .aria_label(label.clone())
            .explain(label)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(SettingsEvent::UninstallCli { provider, command: command.clone(), program: program.clone() })
            }));
        Some(button.into_any_element())
    }

    /// Whether an agent has options to unfold: one that is not installed has only its row, unless
    /// new sessions start with it.
    fn has_options(&self, provider: Provider) -> bool {
        provider == self.claude.provider
            || !self.clis.iter().any(|cli| cli.provider == provider && cli.installed.as_ref().is_some_and(|found| found.program.is_none()))
    }

    /// Claude Code is set to use an API key that is not there.
    fn key_missing(&self) -> bool {
        self.claude.connection == ClaudeConnection::ApiKeyEnv && !api::api_key_in_env()
    }

    /// An agent of the Agents card: its mark, its version, and whether new sessions use it. A
    /// click on it unfolds its options below it.
    fn cli_row_with(&self, provider: Provider, about: Div, state: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        let starts = self.claude.provider == provider;
        let id = |what: &str| SharedString::from(format!("settings-{}-{what}", provider.name().to_ascii_lowercase()));
        let options = self.has_options(provider);
        // a search shows the options it finds, so there is nothing to fold then
        let found = options && options_match(provider, &self.query);
        let folds = options && !found;
        let open = found || (options && self.open_agents.contains(&provider));
        let row = ui::fade_row(id("options"), gpui_kit::transparent_black())
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            // an agent without options keeps the place of the chevron, so the marks line up
            .child(div().flex_none().size(theme::chevron_size()).when(options, |place| {
                place.child(collapse::chevron(id("options-chevron"), open, theme::muted()))
            }))
            .child(provider_mark(provider, px(20.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(marked(provider.cli_name(), &self.query, accent)))
                    .child(about)
                    // the options say what to do about it
                    .when(provider == Provider::Claude && !open && self.key_missing(), |text| {
                        text.child(hint("ANTHROPIC_API_KEY isn't set", theme::amber_text()))
                    }),
            )
            .child(state)
            .child(if starts {
                hint("Starts new sessions", theme::text_soft()).flex_none().into_any_element()
            } else {
                ui::button(id("start"), "Start new sessions with this", ui::ButtonKind::Secondary, false)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.change_claude(|s| s.provider = provider, cx)
                    }))
                    .into_any_element()
            })
            .children(self.uninstall_button(provider, cx))
            .when(folds, |row| {
                row.aria_label(format!("{} options", provider.cli_name())).aria_expanded(open).cursor_pointer().on_click(cx.listener(
                    move |this, _, _, cx| {
                        if this.open_agents.contains(&provider) {
                            this.open_agents.retain(|p| *p != provider);
                        } else {
                            this.open_agents.push(provider);
                        }
                        cx.notify();
                    },
                ))
            });
        div().child(row).when(open, |agent| agent.child(self.agent_options(provider, cx))).into_any_element()
    }

    /// The open workspace, for the "This workspace" card of the Workspaces page.
    pub fn set_open_workspace(&mut self, open: Option<OpenWorkspace>, cx: &mut Context<Self>) {
        if let Some(open) = &open {
            self.jira.update(cx, |jira, cx| jira.set_workspace(open.name.clone(), open.issue_url.clone(), open.folder, cx));
        }
        self.open_workspace = open;
        cx.notify();
    }

    /// The shell found the workspaces of a new projects folder.
    pub fn set_workspace_count(&mut self, projects_dir: PathBuf, count: usize, cx: &mut Context<Self>) {
        self.projects_dir = projects_dir;
        self.workspace_count = count;
        cx.notify();
    }

    pub fn show_jira(&mut self, cx: &mut Context<Self>) {
        self.select(Page::Jira, cx);
    }

    #[cfg(target_os = "macos")]
    pub fn show_dictation(&mut self, cx: &mut Context<Self>) {
        self.select(Page::Dictation, cx);
    }

    fn select(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            self.scroll = ScrollHandle::new();
            self.keys.update(cx, |keys, cx| keys.stop(cx));
        }
        self.page = page;
        if page == Page::GitAccounts && !self.git_asked {
            self.load_git_accounts(cx);
        }
        if page == Page::Jira {
            self.jira.update(cx, |jira, cx| jira.shown(cx));
        }
        if page == Page::Helpers {
            self.helpers.update(cx, |helpers, cx| helpers.shown(cx));
        }
        if page == Page::Skills {
            self.skills.update(cx, |skills, cx| skills.shown(cx));
        }
        #[cfg(target_os = "macos")]
        self.dictation.update(cx, |dictation, cx| if page == Page::Dictation { dictation.shown(cx) } else { dictation.hidden() });
        // the open page is always in sight
        if let Some(parent) = page.parent() {
            let unfolded = &mut cx.default_global::<Unfolded>().0;
            if !unfolded.contains(&parent) {
                unfolded.push(parent);
            }
        }
        cx.set_global(LastPage(page));
        cx.notify();
    }

    /// Its row in the sidebar was clicked: the page, with the subpages below it. Those of other pages fold.
    fn open_page(&mut self, page: Page, cx: &mut Context<Self>) {
        cx.default_global::<Unfolded>().0 = vec![page.parent().unwrap_or(page)];
        self.select(page, cx);
    }

    /// Shows or hides the subpages of `page`. When the open page is one of them, `page` opens.
    fn toggle_fold(&mut self, page: Page, cx: &mut Context<Self>) {
        let unfolded = &mut cx.default_global::<Unfolded>().0;
        if unfolded.contains(&page) {
            unfolded.retain(|open| *open != page);
            if self.page.parent() == Some(page) {
                self.select(page, cx);
            }
        } else {
            unfolded.push(page);
        }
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
            cx.emit(SettingsEvent::Claude(Box::new(self.claude.clone())));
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
}

// ----- building blocks of a page -----------------------------------------------------------------

/// Whether the (lower-case) search text is in one of an agent's options.
fn options_match(provider: Provider, query: &str) -> bool {
    let sign_in: &[&str] = if provider == Provider::Claude { &["Sign in with", "API key", "login"] } else { &[] };
    !query.is_empty()
        && ["Model", "Effort", provider.permission_title()].iter().chain(sign_in).any(|word| word.to_ascii_lowercase().contains(query))
}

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
pub(crate) fn hint(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div().text_size(theme::font_small()).text_color(colour).child(access::prose(text))
}

/// The button of a choice on a page: the current value and a caret. As high and with the same
/// text as [`ui::button`]; the library's own label is a size bigger.
pub(crate) fn picker(id: impl Into<ElementId>, name: &str, label: String) -> Button {
    Button::new(id)
        .accessibility_label(format!("{name}: {label}"))
        .small()
        .h(px(30.))
        .w(px(180.))
        .bg(theme::input_bg())
        .border_1()
        .border_color(theme::border_input())
        .rounded(theme::radius())
        .child(div().flex_1().min_w_0().truncate().text_size(theme::font_size()).child(label))
        .dropdown_caret(true)
}

/// A row of a card: a title with a line under it on the left, `control` on the right.
pub(crate) fn setting_row(title: &'static str, about: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
    line(title, hint(about, theme::muted()), control)
}

/// [`setting_row`] with any title and line.
pub(crate) fn line(title: impl Into<SharedString>, about: impl IntoElement, control: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .min_h(px(56.))
        .px(px(14.))
        .py(px(8.))
        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(2.)).child(div().truncate().font_weight(FontWeight::MEDIUM).child(title.into())).child(about))
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// A [`card`] whose title is made at run time.
pub(crate) fn titled(title: impl Into<SharedString>, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::text_soft()).child(title.into()))
        .when(!rows.is_empty(), |card| card.child(ui::rows_box(rows)))
}

/// A row of the Git accounts page about a host instead of an account; its buttons come after.
fn host_row(forge: Forge, about: Div) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_h(px(56.))
        .px(px(14.))
        .py(px(8.))
        .child(ui::glyph(forge_icon(forge), px(18.), theme::text_soft()))
        .child(div().flex_1().min_w_0().pl(px(4.)).flex().flex_col().gap(px(2.)).child(div().font_weight(FontWeight::MEDIUM).child(forge.label())).child(about))
}

/// A rounded card holding rows, with a line between the rows and `title` above it.
fn card(title: &'static str, query: &str, accent: Hsla, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(marked(title, query, accent)),
        )
        .child(ui::rows_box(rows))
}

/// A small window in the colours of `theme`; System has its two themes side by side.
fn theme_picture(theme: ColourTheme, on: bool, accent: Hsla) -> Div {
    let half = |theme: ColourTheme| {
        let color = |tone: theme::Tone| theme::hsla(tone.value_in(theme));
        let line = |tone, width: f32| div().h(px(4.)).w(relative(width)).rounded(px(2.)).bg(color(tone));
        div().flex_1().min_w_0().h_full().flex().gap(px(4.)).p(px(6.)).bg(color(theme::GROUND)).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(5.))
                .p(px(7.))
                .rounded(px(4.))
                .bg(color(theme::PANEL))
                .child(line(theme::TEXT, 0.6))
                .child(line(theme::MUTED, 0.85))
                .child(div().h(px(10.)).rounded(px(2.)).bg(color(theme::SELECTED))),
        )
    };
    let halves = match theme {
        ColourTheme::System => vec![half(ColourTheme::Dark).rounded_l(px(5.)), half(ColourTheme::Light).rounded_r(px(5.))],
        theme => vec![half(theme).rounded(px(5.))],
    };
    div()
        .w(px(118.))
        .h(px(62.))
        .p(px(2.))
        .rounded(px(9.))
        .border_2()
        .border_color(if on { accent } else { gpui_kit::transparent_black() })
        .child(div().size_full().flex().rounded(px(6.)).border_1().border_color(theme::border_input()).children(halves))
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
                                    .px(px(28.))
                                    .pb(px(28.))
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
        let jira = self.settings.jira.installed;
        let unfolded = cx.try_global::<Unfolded>().map_or(&[][..], |unfolded| &unfolded.0);
        let pages: Vec<Page> = Page::rows(&self.query, jira, unfolded);
        let open: Vec<bool> = pages.iter().map(|page| unfolded.contains(page)).collect();
        let rows: Vec<AnyElement> = if pages.is_empty() {
            vec![div().px(px(8.)).py(px(6.)).text_size(theme::font_small()).text_color(theme::muted()).child("No setting matches that.").into_any_element()]
        } else {
            pages
                .iter()
                .zip(open)
                .map(|(&page, open)| {
                    // a page that is not listed (Jira before it is installed) shows as its parent
                    let selected = page == self.page || (!pages.contains(&self.page) && self.page.parent() == Some(page));
                    let off = page == Page::Jira && !self.settings.jira.enabled;
                    // a search shows all it finds, so there is nothing to fold then
                    let folds = self.query.is_empty() && page.folds(jira);
                    let row = if selected { ui::fade(page.id(), theme::selected(), theme::selected()) } else { ui::fade_row(page.id(), theme::hover()) };
                    row.tab(page.title(), selected)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(10.))
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(theme::radius())
                        .cursor_pointer()
                        .text_color(if selected { theme::text() } else { theme::text_soft() })
                        .when(selected, |row| row.font_weight(FontWeight::SEMIBOLD))
                        // a subpage lines up with its parent's title
                        .when(page.parent().is_some(), |row| row.pl(px(34.)))
                        .when(off, |row| row.text_color(theme::muted()))
                        .children(page.icon().map(|icon| ui::glyph(icon, px(14.), if selected { theme::text() } else { theme::muted() })))
                        .child(div().flex_1().min_w_0().truncate().child(marked(page.title(), &self.query, accent)))
                        .when(folds, |row| {
                            row.aria_expanded(open).pr(px(5.)).child(
                                ui::fade_row(SharedString::from(format!("{}-fold", page.id())), theme::border_input())
                                    .aria_label(format!("{} {}", if open { "Fold" } else { "Unfold" }, page.title()))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(px(20.))
                                    .rounded(theme::radius_row())
                                    .child(collapse::chevron(SharedString::from(format!("{}-chevron", page.id())), open, theme::muted()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_fold(page, cx);
                                    })),
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| this.open_page(page, cx)))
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
            .child(div().px(px(8.)).pt(px(8.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Settings"))
            .child(
                Input::new(&self.search).bg(theme::input_bg())
                    .id("settings-search").aria_label("Search the settings")
                    .h(px(32.))
                    .px(px(10.))
                    .text_size(theme::font_size())
                    .focus_ring(false)
                    .prefix(ui::glyph(assets::ICON_SEARCH, px(12.), theme::muted())),
            )
            .child(div().id("settings-pages").role(Role::TabList).aria_label("Settings pages").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(2.)).children(rows))
            .child(div().px(px(10.)).text_size(theme::font_small()).text_color(theme::muted()).child(format!("Tandom {}", tandom_core::update::CURRENT)))
    }

    /// The page's title and what it is for, with the cross that closes the dialog.
    fn render_header(&self) -> impl IntoElement {
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap(px(12.))
            .px(px(28.))
            .pt(px(20.))
            .pb(px(20.))
            .children(self.page.logo().map(|logo| img(logo).size(px(44.)).flex_none()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(18.)).line_height(px(24.)).font_weight(FontWeight::SEMIBOLD).child(self.page.title()))
                    .children(Some(self.page.intro()).filter(|text| !text.is_empty()).map(|text| div().pt(px(4.)).text_color(theme::muted()).child(text))),
            )
            .child(
                ui::fade_row("settings-close", theme::border_input()).aria_label("Close settings")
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
            Page::Keys => vec![div().child(self.keys.clone())],
            Page::Workspaces => self.render_workspaces(cx),
            Page::GitAccounts => self.render_git_accounts(cx),
            Page::Notifications => self.render_notifications(cx),
            Page::Jira => vec![div().child(self.jira.clone())],
            Page::Extensions => self.render_extensions(cx),
            Page::Agents => self.render_agents(cx),
            Page::Instructions => self.render_instructions(cx),
            Page::Helpers => {
                let claude = self.claude.writer(WritingTask::Helper);
                self.helpers.update(cx, |helpers, cx| helpers.view(claude, cx))
            }
            Page::Skills => {
                let claude = self.claude.writer(WritingTask::Skill);
                self.skills.update(cx, |skills, cx| skills.view(claude, cx))
            }
            Page::Permissions => self.permissions.update(cx, |permissions, cx| permissions.view(cx)),
            Page::Integrations => self.render_integrations(cx),
            Page::Dictation => self.render_dictation(cx),
            Page::Updates => self.render_updates(cx),
        };
        div().flex().flex_col().gap(px(24.)).children(cards).into_any_element()
    }

    /// The title and the explanation of a setting.
    fn label(&self, title: &'static str, text: &'static str, cx: &App) -> Div {
        let accent = theme::active_accent(cx).color();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().font_weight(FontWeight::MEDIUM).child(marked(title, &self.query, accent)))
            .when(!text.is_empty(), |label| label.child(hint(text, theme::muted())))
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
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            .child(self.label(title, text, cx).children(note.map(|note| note.pt(px(4.)))))
            .child(div().flex_none().child(control))
            .into_any_element()
    }

    /// A row with a switch on the right; a click anywhere on it flips the setting.
    fn switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, flip: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        ui::toggle(id, on)
            .aria_label(title)
            .aria_description(text)
            .gap(px(16.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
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
        let step = |id: &'static str, up: bool, enabled: bool, cx: &mut Context<Self>| {
            let delta = if up { 1. } else { -1. };
            ui::step_button(id, up, enabled).when(enabled, |b| {
                b.on_click(cx.listener(move |this, _, _, cx| {
                    let next = (this.settings.font_size() + delta).clamp(UiSettings::MIN_FONT_SIZE, UiSettings::MAX_FONT_SIZE);
                    this.change(|s| s.editor_font_size = next, cx);
                }))
            })
        };
        let stepper = ui::stepper(
            step("settings-font-minus", false, size > UiSettings::MIN_FONT_SIZE, cx),
            div().id("settings-font-size").test_support().w(px(52.)).text_center().child(format!("{size:.0} px")),
            step("settings-font-plus", true, size < UiSettings::MAX_FONT_SIZE, cx),
        );
        let zoom = self.settings.zoom();
        let zoom_step = |id: &'static str, up: bool, enabled: bool, cx: &mut Context<Self>| {
            ui::step_button(id, up, enabled)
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
            .child(ui::stepper(
                zoom_step("settings-zoom-minus", false, zoom > UiSettings::MIN_ZOOM, cx),
                div().id("settings-zoom").test_support().w(px(52.)).text_center().child(format!("{zoom:.0}%")),
                zoom_step("settings-zoom-plus", true, zoom < UiSettings::MAX_ZOOM, cx),
            ));
        let tiles = ColourTheme::ALL.map(|theme| {
            let on = self.settings.theme == theme;
            ui::clickable(SharedString::from(format!("settings-theme-{}", theme.name().to_ascii_lowercase())))
                .role(Role::RadioButton)
                .aria_label(theme.name())
                .aria_toggled(on.into())
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .child(theme_picture(theme, on, accent))
                .child(
                    div()
                        .text_size(theme::font_small())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if on { theme::text() } else { theme::text_soft() })
                        .child(theme.name()),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.change(|s| s.pick_theme(theme), cx)))
        });
        let themes = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(14.))
            .child(div().flex().flex_wrap().gap_x(px(17.)).gap_y(px(12.)).children(tiles))
            .child(hint("System follows your computer, with the dark and the light theme you picked last.", theme::muted()));
        let mut behaviour = vec![self.ui_switch(
            "settings-default-agentic-mode",
            self.settings.default_agentic_mode,
            "Open worktrees in agentic mode",
            "New worktrees start with the conversation in the middle.",
            |s| s.default_agentic_mode = !s.default_agentic_mode,
            cx,
        )];
        // elsewhere there is no browser of our own: links always open in the system's
        if cfg!(target_os = "macos") {
            behaviour.push(self.ui_switch(
                "settings-links-in-app-browser",
                self.settings.links_in_app_browser,
                "Open links in Tandom's browser",
                "Off: links open in your default browser.",
                |s| s.links_in_app_browser = !s.links_in_app_browser,
                cx,
            ));
        }
        behaviour.push(self.ui_switch(
            "settings-reduce-motion",
            self.settings.reduce_motion,
            "Reduce motion",
            "Menus, cards and colours switch at once, without fades and slides.",
            |s| s.reduce_motion = !s.reduce_motion,
            cx,
        ));
        vec![
            card("Theme", vec![themes.into_any_element()]),
            card(
                "Size",
                vec![
                    self.row("Zoom", "Everything in the window.", zoom_stepper, cx),
                    self.row("Code font size", "The editor, diffs and the terminal.", stepper, cx),
                ],
            ),
            card("Behaviour", behaviour),
        ]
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
        // the folder is typed when the picker or the folder itself fails
        let typing = self.error.is_some();
        let folder = div()
            .flex()
            .flex_col()
            .child(line(
                ui::short_path(&self.projects_dir),
                status,
                div()
                    .flex()
                    .gap(px(12.))
                    .child(
                        ui::ghost_button("settings-reveal-dir", if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in files" })
                            .on_click(cx.listener(|this, _, _, cx| cx.open_with_system(&this.projects_dir))),
                    )
                    .child(ui::button("settings-browse", "Change…", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, window, cx| this.browse(window, cx)))),
            ))
            .when(typing, |folder| {
                folder.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(14.))
                        .pb(px(12.))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.dir_input).bg(theme::input_bg()).id("settings-dir").aria_label("Projects folder").text_size(theme::font_size())))
                        .child(
                            ui::button("settings-apply-dir", "Switch", ui::ButtonKind::Primary(accent), !dir_changed)
                                .when(dir_changed, |b| b.on_click(cx.listener(|this, _, window, cx| this.apply_dir(window, cx)))),
                        ),
                )
            });
        let title: SharedString = match &self.open_workspace {
            Some(open) => format!("This workspace, {}", open.name).into(),
            None => "This workspace".into(),
        };
        let links = self.ui_switch(
            "settings-site-links",
            self.settings.site_links,
            "Links for Herd and Valet",
            "A link to each repo and worktree in this folder, so they get a .test site. Off removes the links.",
            |s| s.site_links = !s.site_links,
            cx,
        );
        let keep = self.ui_switch(
            "settings-keep-workspaces",
            self.settings.keep_workspaces,
            "Reopen workspaces",
            "Start with the workspaces that were open, until you close them yourself. Off starts with only the last one.",
            |s| s.keep_workspaces = !s.keep_workspaces,
            cx,
        );
        vec![card("Projects folder", vec![folder.into_any_element(), links]), card("Startup", vec![keep]), titled(title, self.open_workspace_rows(cx))]
    }

    /// The open workspace's git repos (and issue tracker link) with a button to the Edit
    /// workspace dialog, which is where they are changed: the same one as the workspace menu's.
    fn open_workspace_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(open) = &self.open_workspace else {
            return vec![div()
                .px(px(14.))
                .py(px(12.))
                .child(hint("Open a workspace to edit its repos, its issue tracker and what new worktrees get.", theme::muted()))
                .into_any_element()];
        };
        let edit = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            ui::button(id, label, ui::ButtonKind::Secondary, false).on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::EditWorkspace)))
        };
        if open.folder {
            let about = hint("Their branch name, copied files, setup command, ports and database.", theme::muted());
            return vec![self.colour_row(open.colour, cx), line("New worktrees", about, edit("settings-edit-workspace", "Edit workspace…", cx))];
        }
        let repos = if open.repos.is_empty() { "None yet.".to_string() } else { open.repos.join(", ") };
        let (issue, change) = match &open.issue_url {
            Some(url) => (url.clone(), "Change…"),
            None => ("Not set. Worktrees named after a ticket can link to it.".to_string(), "Add…"),
        };
        vec![
            self.colour_row(open.colour, cx),
            line("Repos", hint(repos, theme::muted()).truncate(), edit("settings-edit-workspace", "Edit workspace…", cx)),
            line("Issue tracker", hint(issue, theme::muted()).truncate(), edit("settings-edit-issue", change, cx)),
        ]
    }

    /// The colours the open workspace can have, a ring around the one it has, and the picker for
    /// one of the user's own below them once it is folded out.
    fn colour_row(&self, current: theme::WorkspaceAccent, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let pick = move |name: &'static str, _: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                this.colour_picker = None;
                this.set_colour(name.to_string(), cx);
            })
        };
        let view = cx.entity();
        let custom = move |window: &mut Window, cx: &mut App| view.update(cx, |this, cx| this.toggle_colour_picker(window, cx));
        let dots = ui::colour_dots("settings-colour", current, pick, custom);
        let row = setting_row("Colour", "Marks the workspace in the rail and on the main button.", dots);
        let picker = self.colour_picker.as_ref().map(|(picker, _)| div().flex().justify_end().px(px(14.)).pb(px(14.)).child(div().w(px(240.)).child(picker.clone())));
        div().child(row).children(picker).into_any_element()
    }

    fn set_colour(&mut self, name: String, cx: &mut Context<Self>) {
        if let Some((open, accent)) = self.open_workspace.as_mut().zip(theme::WorkspaceAccent::named(&name)) {
            open.colour = accent;
        }
        cx.emit(SettingsEvent::WorkspaceColour(name));
        cx.notify();
    }

    fn toggle_colour_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.colour_picker.take().is_some() {
            return;
        }
        let Some(colour) = self.open_workspace.as_ref().map(|open| open.colour.picked()) else {
            return;
        };
        let picker = cx.new(|cx| ColourPicker::new(colour, window, cx));
        let picked = cx.subscribe(&picker, |this, _, ColourPicked(colour), cx| this.set_colour(theme::hex(*colour), cx));
        self.colour_picker = Some((picker, picked));
    }

    // ----- git accounts -------------------------------------------------------------------------

    /// Asks each host's CLI (git for Bitbucket) who is signed in. The answers are shown together:
    /// one by one, each would move the rows below it.
    fn load_git_accounts(&mut self, cx: &mut Context<Self>) {
        self.git_asked = true;
        let asked = FORGES.map(|forge| cx.background_spawn(async move { api::forge_account(forge, "") }));
        self.git_loading = Some(cx.spawn(async move |this, cx| {
            let mut accounts = [None, None, None];
            for (account, asked) in accounts.iter_mut().zip(asked) {
                *account = Some(asked.await);
            }
            this.update(cx, |this, cx| {
                this.git_accounts = accounts;
                this.git_busy = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn git_accounts_changed(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.git_error = result.err().map(SharedString::from);
        self.load_git_accounts(cx);
        cx.emit(SettingsEvent::GitAccounts);
        cx.notify();
    }

    /// Runs a change of the accounts off the UI thread, then looks who is signed in now. `button`
    /// shows it is busy until then.
    fn change_git_account(&mut self, button: SharedString, change: impl FnOnce() -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        self.git_busy = Some(button);
        // what it would find is from before the change
        self.git_loading = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { change() }).await;
            this.update(cx, |this, cx| this.git_accounts_changed(result, cx)).ok();
        })
        .detach();
    }

    /// An account: its name, whether it is the one in use, and what can be done with it.
    fn account_row(&self, forge: Forge, ix: usize, user: &str, about: &'static str, in_use: bool, cx: &mut Context<Self>) -> AnyElement {
        let (switch_to, leave) = (user.to_string(), user.to_string());
        let busy = self.git_busy.is_some();
        let running = |button: &SharedString| self.git_busy.as_ref() == Some(button);
        let name = if user.is_empty() { "Signed in".to_string() } else { user.to_string() };
        let id = |what: &str| SharedString::from(format!("settings-git-{what}-{}-{ix}", forge.label().to_ascii_lowercase()));
        let badge = if forge == Forge::GitHub && !user.is_empty() {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(px(7.))
                .bg(theme::border_input())
                .text_size(theme::font_tiny())
                .font_weight(FontWeight::SEMIBOLD)
                .child(ui::initials(user))
                .into_any_element()
        } else {
            ui::glyph(forge_icon(forge), px(18.), theme::text_soft()).into_any_element()
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            .child(badge)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                    .child(hint(format!("{}, {about}", forge.default_host()), theme::muted()).truncate()),
            )
            .when(!in_use, |row| {
                let button = id("use");
                row.child(if running(&button) {
                    ui::busy_button(button, "Switching…", ui::ButtonKind::Secondary)
                } else {
                    ui::button(button.clone(), "Use", ui::ButtonKind::Secondary, busy).when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            let user = switch_to.clone();
                            this.change_git_account(button.clone(), move || api::forge_switch_account(forge, "", &user), cx)
                        }))
                    })
                })
            })
            .child({
                let button = id("sign-out");
                if running(&button) {
                    ui::busy_button(button, "Signing out…", ui::ButtonKind::Secondary)
                } else {
                    ui::ghost_button(button.clone(), "Sign out").when(busy, |b| b.opacity(0.45).unusable(true)).when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            let user = leave.clone();
                            this.change_git_account(button.clone(), move || api::forge_sign_out(forge, "", &user), cx)
                        }))
                    })
                }
            })
            .into_any_element()
    }

    fn render_git_accounts(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let mut cards = Vec::new();
        if let Some(error) = &self.git_error {
            cards.push(hint(error.clone(), theme::red_text()));
        }
        let mut others_rows = Vec::new();
        let mut add_account = None;
        for (at, forge) in FORGES.into_iter().enumerate() {
            let mut rows = Vec::new();
            let account = &self.git_accounts[at];
            // the name of the button, and what is said beside it
            let mut offer: Option<(&'static str, SharedString)> = None;
            let sign_in = "Sign in";
            match account {
                None => rows.push(host_row(forge, ui::loading_small("Looking who is signed in…")).into_any_element()),
                Some(Account::NoCli) => {
                    let command = forge.install_hint();
                    let about = format!("Needs the {} tool. Run this in a terminal first: {command}", forge.cli());
                    rows.push(
                        host_row(forge, hint(about, theme::muted()))
                            .child(
                                ui::button(ui::eid("settings-git-copy", at), "Copy command", ui::ButtonKind::Secondary, false)
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(command.into()))),
                            )
                            .child(
                                ui::ghost_button(ui::eid("settings-git-check", at), "Check again")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        // back to "Looking who is signed in…"
                                        this.git_accounts[at] = None;
                                        this.load_git_accounts(cx);
                                        cx.notify();
                                    })),
                            )
                            .into_any_element(),
                    );
                }
                Some(Account::LoggedOut { why, others }) => {
                    rows.extend(others.iter().enumerate().map(|(ix, user)| self.account_row(forge, ix + 1, user, "not in use", false, cx)));
                    // the CLIs' "run auth login" is what the button is for
                    let plain = why.contains("auth login") || why.contains("Settings") || why.contains("401");
                    offer = Some((sign_in, if plain { "Not signed in".into() } else { why.clone().into() }));
                }
                Some(Account::LoggedIn { user, others, .. }) => {
                    rows.push(self.account_row(forge, 0, user, if others.is_empty() { "signed in" } else { "in use" }, true, cx));
                    rows.extend(others.iter().enumerate().map(|(ix, user)| self.account_row(forge, ix + 1, user, "not in use", false, cx)));
                    offer = Some(match forge {
                        Forge::GitHub => ("Add GitHub account", SharedString::default()),
                        _ => ("Switch account", format!("Sign in with another account in place of this one. {} keeps one.", if forge == Forge::GitLab { "glab" } else { "git" }).into()),
                    });
                }
            }
            let view = &self.sign_ins[at];
            if !view.read(cx).is_idle() {
                rows.push(div().px(px(14.)).py(px(12.)).child(view.clone()).into_any_element());
            } else if let Some((label, about)) = offer {
                let view = view.clone();
                let start = cx.listener(move |_, _: &ClickEvent, window, cx| {
                    view.update(cx, |view, cx| view.start(String::new(), window, cx));
                    cx.notify();
                });
                let id = ui::eid("settings-git-sign-in", at);
                if forge == Forge::GitHub && matches!(account, Some(Account::LoggedIn { .. })) {
                    add_account = Some(ui::button_with_icon(id, assets::ICON_PLUS, label, ui::ButtonKind::Secondary).on_click(start));
                } else {
                    let row = host_row(forge, hint(about, theme::muted()));
                    rows.push(row.child(ui::button(id, label, ui::ButtonKind::Secondary, false).on_click(start)).into_any_element());
                }
            }
            if forge == Forge::GitHub {
                cards.push(card(forge.label(), &self.query, accent, rows));
            } else {
                others_rows.append(&mut rows);
            }
        }
        cards.push(card("Other hosts", &self.query, accent, others_rows));
        cards.extend(add_account.map(|button| div().flex().child(button)));
        // comes with the accounts, whose rows would push it down
        if self.git_accounts.iter().any(Option::is_some) {
            cards.push(hint(
                "These are the accounts of gh, glab and git on this computer: signing in, out or switching here does the same in your terminal. For GitHub Enterprise or a self-hosted GitLab, enter the host under Clone repository.",
                theme::muted(),
            ));
        }
        cards
    }

    fn render_notifications(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let mut sounds = vec![
            self.sound_row(
                "settings-claude-sound-question",
                Sound::Question,
                self.claude.sound_question,
                "When it needs you",
                "A question, or a command to allow.",
                |s| s.sound_question = !s.sound_question,
                cx,
            ),
            self.sound_row(
                "settings-claude-sound-done",
                Sound::Done,
                self.claude.sound_done,
                "When it is done",
                "",
                |s| s.sound_done = !s.sound_done,
                cx,
            ),
        ];
        if cfg!(target_os = "macos") {
            sounds.push(self.own_sounds_row(cx));
        }
        vec![
            card(
                "Where",
                vec![
                    self.ui_switch(
                        "settings-notify-in-app",
                        self.settings.notify_in_app,
                        "Cards in the window",
                        "While Tandom is in front.",
                        |s| s.notify_in_app = !s.notify_in_app,
                        cx,
                    ),
                    self.ui_switch(
                        "settings-notify-native",
                        self.settings.notify_native,
                        "Desktop notifications",
                        "While you are in another app.",
                        |s| s.notify_native = !s.notify_native,
                        cx,
                    ),
                ],
            ),
            card("Sound", sounds),
        ]
    }

    /// Where the user's own sounds go, with a button that opens that folder.
    fn own_sounds_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = ui::button("settings-sounds-folder", "Open folder", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| {
            this.sounds_error = match api::own_sounds_dir() {
                Ok(dir) => {
                    cx.open_with_system(&dir);
                    None
                }
                Err(error) => Some(format!("The folder could not be made: {error}").into()),
            };
            cx.notify();
        }));
        self.row_with_note(
            "Your own sounds",
            "Put .aiff, .wav or .caf files of up to 30 seconds in this folder. They then appear in the lists above.",
            self.sounds_error.clone().map(|error| hint(error, theme::red_text())),
            open,
            cx,
        )
    }

    /// A sound's switch, with the choice of which sound next to it while it is on. Choosing one
    /// plays it. Where the sound cannot be chosen (Linux) it is a plain switch row.
    #[allow(clippy::too_many_arguments)]
    fn sound_row(
        &self,
        id: &'static str,
        sound: Sound,
        on: bool,
        title: &'static str,
        text: &'static str,
        flip: fn(&mut ClaudeSettings),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !cfg!(target_os = "macos") {
            return self.claude_switch(id, on, title, text, flip, cx);
        }
        let toggle = ui::toggle(id, on)
            .aria_label(title)
            .aria_description(text)
            .on_click(cx.listener(move |this, _, _, cx| this.change_claude(flip, cx)));
        let choice = on.then(|| {
            let view = cx.entity();
            let current = api::sound_in_use(sound, self.claude.sound_name(sound));
            picker(SharedString::from(format!("{id}-name")), &format!("Sound, {title}"), current.clone())
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                    let choices = api::sound_choices().unwrap_or_default();
                    let item = |name: String| {
                        let checked = current == name;
                        PopupMenuItem::new(name.clone()).checked(checked).on_click(window.listener_for(
                            &view,
                            move |this: &mut SettingsDialog, _, _, cx| {
                                this.change_claude(|s| s.set_sound_name(sound, &name), cx);
                                api::play_sound(sound, Some(&name));
                            },
                        ))
                    };
                    let menu = choices.system.into_iter().fold(menu.scrollable(true), |menu, name| menu.item(item(name)));
                    if choices.own.is_empty() {
                        return menu;
                    }
                    let menu = menu.separator().label("Your sounds");
                    choices.own.into_iter().fold(menu, |menu, name| menu.item(item(name)))
                })
        });
        self.row(title, text, div().flex().items_center().gap(px(12.)).children(choice).child(toggle), cx)
    }

    /// The AI agents page: the agents, each with its options folded below its row (how it
    /// signs in, what a new session starts with), then what counts for all of them: dev servers,
    /// videos and sleep. The instructions and the integrations are subpages.
    fn render_agents(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let claude = &self.claude;

        let agents = Provider::ALL.into_iter().map(|provider| self.agent_row(provider, cx)).collect();
        let mut cards = vec![card("Agents", &self.query, accent, agents)];
        cards.push(card(
            "Dev servers",
            &self.query,
            accent,
            vec![self.claude_switch(
                "settings-claude-open-dev-servers",
                claude.open_dev_servers,
                "Open in a browser tab",
                "When an agent starts a dev server, its page opens next to your files.",
                |s| s.open_dev_servers = !s.open_dev_servers,
                cx,
            )],
        ));
        #[cfg(target_os = "macos")]
        cards.push(card(
            "Pull requests",
            &self.query,
            accent,
            vec![self.ui_switch(
                "settings-pull-videos",
                self.settings.pull_videos,
                "Add a video of the change",
                "Agents record a short demo in the browser tab, and a new pull request on GitHub or GitLab gets it. Off, you can still record a page yourself.",
                |s| s.pull_videos = !s.pull_videos,
                cx,
            )],
        ));
        #[cfg(target_os = "macos")]
        cards.push(card(
            "Sleep",
            &self.query,
            accent,
            vec![self.ui_switch(
                "settings-keep-awake",
                self.settings.keep_awake,
                "Keep the Mac awake while an agent works",
                "Also with the screen locked, and on battery. Closing the lid still puts it to sleep.",
                |s| s.keep_awake = !s.keep_awake,
                cx,
            )],
        ));
        // Another agent writes the commit messages with its own model; helpers and skills are always Claude's.
        let commit = match self.claude.provider.runs_claude_code() {
            true => "When you click Write the message in the commit panel.",
            false => "Used when new sessions start with Claude. Your agent now uses its own model.",
        };
        cards.push(card(
            "Models for writing",
            &self.query,
            accent,
            vec![
                self.writing_model("settings-model-commit", WritingTask::CommitMessage, "Commit messages", commit, cx),
                self.writing_model("settings-model-helper", WritingTask::Helper, "New helpers", "When you let Claude write a helper for you.", cx),
                self.writing_model("settings-model-skill", WritingTask::Skill, "New skills", "When you let Claude write a skill for you.", cx),
            ],
        ));
        cards
    }

    #[cfg(not(target_os = "macos"))]
    fn render_dictation(&self, _: &mut Context<Self>) -> Vec<Div> {
        Vec::new()
    }

    #[cfg(target_os = "macos")]
    fn render_dictation(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let mut cards = self.dictation.update(cx, |dictation, cx| dictation.view(accent, cx));
        let on = self.claude.dictation.clean_up;
        let about = "Claude takes out the “uh”s and false starts and fixes misheard words when you stop. It gets the text, not your voice. One click shows what you said.";
        let mut rows = vec![self.claude_switch("settings-dictation-clean-up", on, "Clean up the text", about, |s| s.dictation.clean_up = !s.dictation.clean_up, cx)];
        if on {
            rows.push(self.writing_model("settings-model-dictation", WritingTask::Dictation, "Model", "Haiku is not faster here, and misses more.", cx));
        }
        cards.push(card("When you stop", &self.query, accent, rows));
        let (model, here) = self.dictation.update(cx, |dictation, cx| dictation.model_card(accent, cx));
        cards.insert(if here { cards.len() } else { 0 }, model);
        cards
    }

    /// A row that picks the Claude model for one writing task.
    fn writing_model(&self, id: &'static str, task: WritingTask, title: &'static str, text: &'static str, cx: &mut Context<Self>) -> AnyElement {
        const MODELS: [(&str, &str); 3] = [("haiku", "Haiku"), ("sonnet", "Sonnet"), ("opus", "Opus")];
        let now = self.claude.writer(task).model;
        let label = MODELS.iter().find(|(id, _)| *id == now).map_or_else(|| now.clone(), |(_, label)| label.to_string());
        let view = cx.entity();
        let choice = picker(id, title, label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            MODELS.into_iter().fold(menu, |menu, (id, label)| {
                let label = if id == task.usual_model() { format!("{label} (default)") } else { label.to_string() };
                menu.item(PopupMenuItem::new(label).checked(now == id).on_click(window.listener_for(&view, move |this: &mut SettingsDialog, _, _, cx| {
                    this.change_claude(|s| s.set_writing_model(task, id), cx)
                })))
            })
        });
        self.row(title, text, choice, cx)
    }

    /// The options below an agent's row: how it signs in and what a new session of it starts with.
    fn agent_options(&self, provider: Provider, cx: &mut Context<Self>) -> Div {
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
            // Without a stored default Claude is on the one its CLI recommends, named here; Codex
            // does not say what its own default is
            let named = logic::picker_label(provider, &models, current.as_deref(), None).main;
            let recommended = format!("Default ({})", logic::picker_label(provider, &models, None, None).main);
            let label = if current.is_none() && provider == Provider::Claude { recommended.clone() } else { named };
            picker(id("model"), "Model", label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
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
                    // Claude: its default (nothing stored) then a concrete version per family, the
                    // older ones in a menu of their own
                    Provider::Claude => {
                        let menu = menu.item(
                            PopupMenuItem::new(recommended.clone()).checked(current.is_none()).on_click(store!(None)),
                        );
                        let menu = api::claude_model_families().into_iter().filter(|family| !family.models.is_empty()).fold(
                            menu,
                            |menu, family| {
                                let name = family.label;
                                family.models.into_iter().fold(menu.separator().label(name.clone()), |menu, version| {
                                    let chosen = version.id.clone();
                                    menu.item(
                                        PopupMenuItem::new(format!("{name} {}", version.label))
                                            .checked(current == version.id)
                                            .on_click(store!(chosen)),
                                    )
                                })
                            },
                        );
                        if api::claude_model_families().iter().all(|family| family.older.is_empty()) {
                            return menu;
                        }
                        let (view, current) = (view.clone(), current.clone());
                        menu.separator().submenu("Older models", window, cx, move |menu, window, _| {
                            let families = api::claude_model_families().into_iter().filter(|family| !family.older.is_empty());
                            families.enumerate().fold(menu, |menu, (i, family)| {
                                let name = family.label;
                                let menu = if i == 0 { menu } else { menu.separator() }.label(name.clone());
                                family.older.into_iter().fold(menu, |menu, version| {
                                    let chosen = version.id.clone();
                                    menu.item(
                                        PopupMenuItem::new(format!("{name} {}", version.label))
                                            .checked(current == version.id)
                                            .on_click(window.listener_for(&view, move |this: &mut SettingsDialog, _, _, cx| {
                                                let chosen = chosen.clone();
                                                this.change_claude(|s| s.set_default_model(provider, chosen), cx)
                                            })),
                                    )
                                })
                            })
                        })
                    }
                    // the others: a flat list, Default included
                    _ => models.iter().cloned().fold(menu, |menu, choice| {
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
                picker(id("effort"), "Effort", logic::effort_label(current.as_deref()))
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
            picker(id("permissions"), "Permissions", logic::permission_label(&current)).dropdown_menu_with_anchor(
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

        let mut rows = Vec::new();
        if provider == Provider::Claude {
            rows.push(self.claude_sign_in(cx));
        }
        rows.push(self.row("Model", "", model, cx));
        rows.push(self.row("Effort", "", effort, cx));
        rows.push(self.row_with_note(
            provider.permission_title(),
            "",
            permission_note,
            permissions,
            cx,
        ));

        // lined up with the agent's name: past the chevron and the mark of its row
        div()
            .pl(theme::chevron_size() + px(44.))
            .pb(px(6.))
            .child(hint(format!("New {} sessions start with", provider.cli_name()), theme::muted()).px(px(14.)).pt(px(2.)))
            .children(rows)
    }

    /// Claude Code's sign-in: its own login or an API key.
    fn claude_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let current = self.claude.connection;
        let label = match current {
            ClaudeConnection::Login => "Claude Code login",
            ClaudeConnection::ApiKeyEnv => "API key from environment",
        };
        let connection = picker("settings-claude-connection", "Connection", label.to_string())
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
        let key_note = self.key_missing().then(|| {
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
        // a title with a note beside it, and the text under it
        let part = |title: SharedString, note: &'static str, control: Option<AnyElement>, text: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_h(px(28.))
                        .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(hint(note, theme::muted()).flex_1().min_w_0().truncate())
                        .children(control),
                )
                .child(text)
        };
        let area = |state: &Entity<TextareaState>| Textarea::new(state).bg(theme::input_bg()).text_size(theme::font_size()).into_any_element();
        let workspace = match &self.workspace {
            Some((_, name)) => part(format!("Only {name}").into(), "Added to the text above", None, area(&self.project_instructions)),
            None => part("This workspace".into(), "Open a workspace to give it its own instructions", None, div().into_any_element()),
        };
        let reset = ui::ghost_button("settings-reset-commit-prompt", "Reset to default")
            .on_click(cx.listener(|this, _, window, cx| this.reset_commit_message_instructions(window, cx)))
            .into_any_element();
        vec![
            part("Every workspace".into(), "Whichever agent runs it", None, area(&self.general_instructions)),
            workspace,
            part("Commit messages".into(), "Used by Write the message in the commit panel", Some(reset), area(&self.commit_message_instructions)),
        ]
    }

    /// MCP servers, sent in every Claude session's `--mcp-config`, and as Codex's `-c mcp_servers.*` overrides.
    fn render_integrations(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let mcp_rows: Vec<AnyElement> = self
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
                                ui::toggle(ui::eid("settings-mcp-on", ix), row.enabled).aria_label("Use this server")
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_mcp_row(id, cx))),
                            )
                            .child(div().flex_1().min_w_0().child(Input::new(&row.name).bg(theme::input_bg()).id(ui::eid("settings-mcp-name", ix)).aria_label("Name").small().text_size(theme::font_size())))
                            .child(div().flex_1().min_w_0().child(Input::new(&row.command).bg(theme::input_bg()).id(ui::eid("settings-mcp-command", ix)).aria_label("Command").small().text_size(theme::font_size())))
                            .child(
                                ui::icon_button(ui::eid("settings-mcp-remove", ix), assets::ICON_TRASH, false).aria_label("Remove this server")
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove_mcp_row(id, cx))),
                            ),
                    )
                    .child(Input::new(&row.args).bg(theme::input_bg()).id(ui::eid("settings-mcp-args", ix)).aria_label("Arguments").small().text_size(theme::font_size()))
                    .child(Textarea::new(&row.env).aria_label("Environment variables").bg(theme::input_bg()).text_size(theme::font_size()))
                    .into_any_element()
            })
            .collect();
        let add = ui::button_with_icon("settings-mcp-add", assets::ICON_PLUS, "Add server", ui::ButtonKind::Secondary)
            .on_click(cx.listener(|this, _, window, cx| this.add_mcp_row(McpServerConfig { enabled: true, ..Default::default() }, window, cx)));

        vec![titled("MCP servers", mcp_rows).child(div().flex().child(add))]
    }

    #[cfg(not(target_os = "macos"))]
    fn render_extensions(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let row = self.jira.update(cx, |jira, cx| jira.extension_row(cx));
        let title = if self.settings.jira.installed { "Installed" } else { "Available" };
        vec![titled(title, vec![row]), hint("The extensions for the browser are only there on macOS.", theme::muted())]
    }

    #[cfg(target_os = "macos")]
    fn render_extensions(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let row = self.jira.update(cx, |jira, cx| jira.extension_row(cx));
        let installed = self.settings.jira.installed;
        vec![self.extensions.update(cx, |page, cx| page.view(row, installed, cx))]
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
                    .child(div().font_weight(FontWeight::MEDIUM).child(format!("Tandom {}", tandom_core::update::CURRENT)))
                    .child(hint("The version you're running.", theme::muted())),
            )
            .child(ui::button("settings-check-now", "Check now", ui::ButtonKind::Secondary, false).on_click(|_, _, cx| crate::updater::check_now(cx)))
            .into_any_element();
        let log_dir = tandom_core::log::dir();
        let diagnostics = vec![
            setting_row(
                "Report a problem",
                "Opens a new issue on GitHub. Paste the diagnostics into it.",
                ui::button_with_icon("settings-report-problem", assets::ICON_EXTERNAL, "Open GitHub", ui::ButtonKind::Secondary)
                    .on_click(|_, _, cx| crate::diagnostics::open_issue(cx)),
            ),
            setting_row(
                "Diagnostics",
                "Your version, which tools were found, and the end of the log.",
                ui::button_with_icon("settings-copy-diagnostics", assets::ICON_COPY, "Copy", ui::ButtonKind::Secondary)
                    .on_click(|_, _, cx| crate::diagnostics::copy(cx)),
            ),
            setting_row(
                "Log",
                ui::short_path(&tandom_core::log::file()),
                ui::button("settings-open-log", if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in folder" }, ui::ButtonKind::Secondary, false)
                    .on_click(move |_, _, cx| cx.reveal_path(&log_dir.join("tandom.log"))),
            ),
        ];
        let licences = match tandom_core::update::licences_file() {
            Some(file) => setting_row(
                "Third-party licences",
                "Of the fonts, icons and libraries in Tandom.",
                ui::button("settings-open-licences", "Open", ui::ButtonKind::Secondary, false)
                    .on_click(move |_, _, cx| cx.open_with_system(&file)),
            ),
            None => setting_row("Third-party licences", "They come with the packaged macOS app; this is another build.", div()),
        };
        let trademarks = div()
            .px(px(14.))
            .py(px(10.))
            .child(hint(
                "Tandom is an independent project. It is not affiliated with, endorsed by or sponsored by Anthropic, OpenAI, \
                 JetBrains, GitHub, GitLab, Atlassian, Bitwarden, 1Password or Proton. Their names and logos are \
                 trademarks of their owners, and only show which product is meant.",
                theme::muted(),
            ))
            .into_any_element();
        vec![
            card(
                "Version",
                vec![
                    version,
                    self.ui_switch(
                        "settings-check-updates",
                        self.settings.check_updates,
                        "Check automatically",
                        "On launch, then every hour for Tandom and every few hours for the agents.",
                        |s| s.check_updates = !s.check_updates,
                        cx,
                    ),
                ],
            ),
            card("When something goes wrong", diagnostics),
            card("Legal", vec![licences, trademarks]),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{options_match, Page, Provider};

    #[test]
    fn search_finds_pages_by_title_and_words() {
        let found = |query: &str| Page::listed(query, false);
        assert_eq!(found("font"), vec![Page::Appearance]);
        assert_eq!(found("dark mode"), vec![Page::Appearance]);
        assert_eq!(found("keyboard"), vec![Page::Keys]);
        assert_eq!(found("developer tools"), vec![Page::Keys]);
        assert_eq!(found("bitwarden"), vec![Page::Extensions]);
        assert_eq!(found("sound"), vec![Page::Notifications]);
        assert_eq!(found("bitbucket"), vec![Page::GitAccounts]);
        assert_eq!(found("jira"), vec![Page::Extensions]);
        assert_eq!(Page::listed("jira", true), vec![Page::Jira]);
        assert!(!found("").contains(&Page::Jira) && Page::listed("", true).contains(&Page::Jira));
        assert_eq!(found("projects"), vec![Page::Workspaces]);
        assert_eq!(found("setup command"), vec![Page::Workspaces]);
        assert_eq!(found("repos"), vec![Page::Workspaces, Page::Keys]);
        assert_eq!(found("branch name"), vec![Page::Workspaces]);
        assert_eq!(found("herd"), vec![Page::Workspaces]);
        assert_eq!(found("model"), vec![Page::Agents]);
        assert_eq!(found("openai"), vec![Page::Agents]);
        assert_eq!(found("commit message"), vec![Page::Agents, Page::Instructions]);
        assert_eq!(found("skill"), vec![Page::Skills]);
        assert_eq!(found("always allow"), vec![Page::Permissions]);
        assert_eq!(found("microphone"), if cfg!(target_os = "macos") { vec![Page::Dictation] } else { vec![] });
        assert_eq!(found("subagent"), vec![Page::Helpers]);
        assert_eq!(found("version"), vec![Page::Agents, Page::Updates]);
        assert!(found("nothing like this").is_empty());
    }

    #[test]
    fn search_unfolds_the_agents_with_a_matching_option() {
        assert!(Provider::ALL.into_iter().all(|p| options_match(p, "model") && !options_match(p, "") && !options_match(p, "battery")));
        assert!(options_match(Provider::Codex, "sandbox") && !options_match(Provider::Claude, "sandbox"));
        assert!(options_match(Provider::Claude, "api key") && !options_match(Provider::Codex, "api key"));
    }

    #[test]
    fn subpages_show_when_unfolded_or_found() {
        let rows = Page::rows("", true, &[]);
        assert!(rows.iter().all(|page| page.parent().is_none()) && rows.contains(&Page::Agents));
        let rows = Page::rows("", true, &[Page::Agents]);
        assert!(rows.contains(&Page::Instructions) && rows.contains(&Page::Integrations) && !rows.contains(&Page::Jira));
        // folded, but found, with the page it is under
        assert_eq!(Page::rows("commit message", true, &[]), vec![Page::Agents, Page::Instructions]);
        assert!(Page::Extensions.folds(true) && !Page::Extensions.folds(false));
        // a page without an icon is a subpage
        assert!(Page::ALL.into_iter().all(|page| page.icon().is_none() == page.parent().is_some()));
    }
}
