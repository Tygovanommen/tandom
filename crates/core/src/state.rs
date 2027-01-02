//! The app state file: open tabs, Claude sessions per ticket and the projects folder.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::agent::Provider;
use crate::commit_message::{Writer, WritingTask};
use crate::sound::Sound;
#[cfg(doc)]
use crate::{agent::ClaudeEvent, api::load_folder, model::{Ticket, Workspace}};

/// One Claude conversation of a ticket, as remembered between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionInfo {
    /// Which CLI the conversation runs on. Missing in state files from before Codex: Claude.
    pub provider: Provider,
    /// The CLI's session id; `None` for a conversation in which nothing was sent yet.
    pub id: Option<String>,
    /// What the session tab shows; empty until the UI names it (e.g. after the first prompt).
    pub title: String,
    /// The prompt `title` was cut from, for where there is room to read it; `None` when nothing
    /// was cut, and for sessions saved before this was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_title: Option<String>,
    /// The model chosen for it; `None` is the CLI's default.
    pub model: Option<String>,
    /// Claude section: the model id the CLI last reported for this conversation
    /// ([`ClaudeEvent::SessionStarted`]), so the picker can say "Default Opus 5.6" before the
    /// first reply of a restored session. `None` until the CLI named one.
    pub resolved_model: Option<String>,
    /// The effort chosen for it; `None` is the CLI's default.
    pub effort: Option<String>,
    /// The permission mode chosen for it in the composer; `None` follows the default of its
    /// provider in the settings ([`ClaudeSettings::permission_mode_for`]).
    pub permission_mode: Option<String>,
}

/// What the app remembers between runs. Stored as JSON in the OS config folder. Unknown fields
/// in the file are ignored (and dropped on the next save).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppState {
    /// Where workspaces are looked for.
    pub projects_dir: PathBuf,
    /// Ticket folders (`Ticket::dir`) of the open tabs, in tab order.
    pub open_tabs: Vec<PathBuf>,
    /// Index into `open_tabs`.
    pub active_tab: Option<usize>,
    /// The Claude conversations per ticket folder; the key is [`AppState::key`] of
    /// [`Ticket::dir`]. A state file from before there were several sessions per ticket (the
    /// value was one session id) is read as a list of one.
    #[serde(deserialize_with = "sessions_from_any")]
    pub sessions: BTreeMap<String, Vec<SessionInfo>>,
    /// Index into the ticket's list in `sessions` of the conversation that is shown; same keys.
    /// May be missing or out of range: use [`AppState::active_session_for`].
    #[serde(deserialize_with = "indexes_from_any")]
    pub active_session: BTreeMap<String, usize>,
    /// Settings of the Claude panel.
    #[serde(deserialize_with = "lenient")]
    pub claude: ClaudeSettings,
    /// Instructions added to every session of a workspace, on top of
    /// [`ClaudeSettings::general_instructions`); the key is [`AppState::key`] of
    /// [`Workspace::root`]. Missing: no project instructions for that workspace.
    #[serde(deserialize_with = "lenient")]
    pub project_instructions: BTreeMap<String, String>,
    /// The colour picked for a workspace, by name ("Violet") or as "#rrggbb"; same keys. Missing: the colour of
    /// its place in the list.
    #[serde(deserialize_with = "lenient")]
    pub workspace_colours: BTreeMap<String, String>,
    /// The Files panel is hidden.
    pub files_collapsed: bool,
    /// The Claude panel is hidden.
    pub claude_collapsed: bool,
    /// Agentic mode: the body shows only the active ticket's Claude conversation, centered, with
    /// the files panel, editor and terminal hidden. A global toggle, not per ticket.
    pub agentic_mode: bool,
    /// App settings (the gear at the bottom of the rail).
    #[serde(deserialize_with = "lenient")]
    pub ui: UiSettings,
    /// The workspaces on the rail, as workspace folders ([`Workspace::root`]), the one opened
    /// last first. Empty in a state file from before the rail showed only opened workspaces:
    /// the UI then derives it from `open_tabs`.
    #[serde(deserialize_with = "lenient")]
    pub rail: Vec<PathBuf>,
    /// Folders opened with "Open folder…" ([`load_folder`]), in the order they were opened.
    /// They are listed with the workspaces of the projects folder until taken off that list; closing one keeps it.
    #[serde(deserialize_with = "lenient")]
    pub folders: Vec<PathBuf>,
    /// The terminal panel under the files and the editor is shown.
    #[serde(deserialize_with = "lenient")]
    pub terminal_open: bool,
    /// Height of the terminal panel in pixels; use [`AppState::terminal_height`], which
    /// keeps it in range.
    #[serde(deserialize_with = "lenient")]
    pub terminal_height: f32,
    /// Width of the Files panel in pixels at 100% zoom; use [`AppState::files_width`], which
    /// keeps it in range.
    #[serde(deserialize_with = "lenient")]
    pub files_width: f32,
    /// The part of the window's body the Claude panel takes, as that split keeps its proportions
    /// when the window resizes; use [`AppState::claude_share`]. `None` until it was resized.
    #[serde(deserialize_with = "lenient")]
    pub claude_share: Option<f32>,
    /// Agentic mode: the part the conversation takes next to the editor; use
    /// [`AppState::agentic_share`]. `None` (half each) until it was resized.
    #[serde(deserialize_with = "lenient")]
    pub agentic_share: Option<f32>,
    /// The usage limits the user was warned about as almost reached: per agent, the limit's
    /// [`RateWindow::kind`](crate::agent::RateWindow::kind) and when it starts over (Unix
    /// seconds, 0 when unknown), so that a restart does not warn again.
    #[serde(deserialize_with = "lenient")]
    pub limits_warned: BTreeMap<Provider, BTreeMap<String, u64>>,
}

/// The colours of the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ColourTheme {
    #[default]
    Dark,
    Midnight,
    Black,
    Aubergine,
    Forest,
    Mocha,
    Light,
    Sand,
    Sage,
    /// Light or dark as the system is, also when that changes: [`UiSettings::theme_for`].
    System,
}

impl ColourTheme {
    /// In the order they are shown.
    pub const ALL: [ColourTheme; 10] = {
        use ColourTheme::*;
        [Dark, Midnight, Black, Aubergine, Forest, Mocha, Light, Sand, Sage, System]
    };

    pub fn name(self) -> &'static str {
        match self {
            ColourTheme::Dark => "Dark",
            ColourTheme::Midnight => "Midnight",
            ColourTheme::Black => "Black",
            ColourTheme::Aubergine => "Aubergine",
            ColourTheme::Forest => "Forest",
            ColourTheme::Mocha => "Mocha",
            ColourTheme::Light => "Light",
            ColourTheme::Sand => "Sand",
            ColourTheme::Sage => "Sage",
            ColourTheme::System => "System",
        }
    }

    /// Dark text on a light background.
    pub const fn is_light(self) -> bool {
        matches!(self, ColourTheme::Light | ColourTheme::Sand | ColourTheme::Sage)
    }
}

/// App settings, stored in [`AppState`]. Fields missing from the file get their default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiSettings {
    #[serde(deserialize_with = "lenient")]
    pub theme: ColourTheme,
    /// The dark and the light theme picked last, which [`ColourTheme::System`] switches between.
    #[serde(deserialize_with = "lenient")]
    pub dark_theme: ColourTheme,
    #[serde(deserialize_with = "lenient")]
    pub light_theme: ColourTheme,
    /// Font size of the code editor in pixels ([`UiSettings::MIN_FONT_SIZE`] to
    /// [`UiSettings::MAX_FONT_SIZE`]; use [`UiSettings::font_size`], which clamps).
    pub editor_font_size: f32,
    /// Zoom of the whole interface in percent: text, rows, icons and spacing
    /// ([`UiSettings::MIN_ZOOM`] to [`UiSettings::MAX_ZOOM`]; use [`UiSettings::zoom`], which clamps).
    pub ui_zoom: f32,
    /// Show a card inside the window when Claude finishes or needs the user.
    pub notify_in_app: bool,
    /// Show Tandom's own desktop notification (a small window at the top right of the screen)
    /// when the window is not active. Not one of the operating system, whatever the name says.
    pub notify_native: bool,
    /// Skip the fade and slide animations.
    pub reduce_motion: bool,
    /// Look for a newer release of Tandom at start and every few hours (see [`crate::update`]).
    pub check_updates: bool,
    /// Agentic mode ([`AppState::agentic_mode`]: just the ticket's conversation, centered, with
    /// the files panel, editor and terminal hidden) starts on. Applied only when this setting
    /// itself changes; the title bar's own toggle still freely overrides it after that, and that
    /// stays in effect across restarts.
    pub default_agentic_mode: bool,
    /// Web links clicked in the app (terminals, the Claude panel, Markdown previews, cards) open
    /// in a browser tab of the worktree; off, the system's default browser opens them. macOS
    /// only: elsewhere there is no in-app browser and the system browser always opens them.
    pub links_in_app_browser: bool,
    /// Links to every worktree next to its workspace, for Herd and Valet (see [`crate::links`]).
    /// On when the file does not say: they were always made before. A first start decides by
    /// whether one of the two is there ([`AppState::load`]).
    pub site_links: bool,
    /// Start with the workspaces that were open ([`AppState::rail`]) instead of only the one that
    /// was on screen: a workspace then leaves the rail only when it is closed there.
    pub keep_workspaces: bool,
    /// The Mac does not go to sleep by itself while an agent works, also with the screen locked.
    pub keep_awake: bool,
    /// Agents record a demo of a change that can be seen in the browser tab, and a new pull request
    /// gets it. Off, the user can still record a page and add it to a pull request.
    pub pull_videos: bool,
    /// Settings → Extensions → Jira.
    pub jira: crate::jira::Settings,
    /// Settings → Keyboard shortcuts: the keys of the commands that do not have their default ones,
    /// by the command's id. An empty list: no keys at all.
    #[serde(deserialize_with = "lenient")]
    pub keys: BTreeMap<String, Vec<String>>,
}

impl UiSettings {
    pub const MIN_FONT_SIZE: f32 = 9.0;
    pub const MAX_FONT_SIZE: f32 = 28.0;
    pub const DEFAULT_FONT_SIZE: f32 = 13.0;
    pub const MIN_ZOOM: f32 = 80.0;
    pub const MAX_ZOOM: f32 = 200.0;
    pub const DEFAULT_ZOOM: f32 = 100.0;
    /// The steps of Zoom In and Zoom Out, in percent.
    pub const ZOOM_STEPS: [f32; 10] = [80.0, 90.0, 100.0, 110.0, 125.0, 140.0, 150.0, 165.0, 180.0, 200.0];

    pub fn pick_theme(&mut self, theme: ColourTheme) {
        self.theme = theme;
        match theme {
            ColourTheme::System => {}
            light if light.is_light() => self.light_theme = light,
            dark => self.dark_theme = dark,
        }
    }

    /// The theme to show, never [`ColourTheme::System`]. `light`: the system is.
    pub fn theme_for(&self, light: bool) -> ColourTheme {
        match self.theme {
            ColourTheme::System if light => Some(self.light_theme).filter(|theme| theme.is_light()).unwrap_or(ColourTheme::Light),
            ColourTheme::System => {
                Some(self.dark_theme).filter(|theme| !theme.is_light() && *theme != ColourTheme::System).unwrap_or(ColourTheme::Dark)
            }
            theme => theme,
        }
    }

    /// The editor font size, within the allowed range whatever the file said.
    pub fn font_size(&self) -> f32 {
        if self.editor_font_size.is_finite() {
            self.editor_font_size.clamp(Self::MIN_FONT_SIZE, Self::MAX_FONT_SIZE)
        } else {
            Self::DEFAULT_FONT_SIZE
        }
    }

    /// The interface zoom in percent, within the allowed range whatever the file said.
    pub fn zoom(&self) -> f32 {
        if self.ui_zoom.is_finite() {
            self.ui_zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM)
        } else {
            Self::DEFAULT_ZOOM
        }
    }

    /// The zoom step after the current zoom (`up`) or before it; the same zoom at the ends.
    pub fn zoom_step(&self, up: bool) -> f32 {
        let zoom = self.zoom();
        let next = if up {
            Self::ZOOM_STEPS.iter().copied().find(|&step| step > zoom + 0.01)
        } else {
            Self::ZOOM_STEPS.iter().rev().copied().find(|&step| step < zoom - 0.01)
        };
        next.unwrap_or(zoom)
    }
}

impl Default for UiSettings {
    fn default() -> Self {
        UiSettings {
            theme: ColourTheme::Dark,
            dark_theme: ColourTheme::Dark,
            light_theme: ColourTheme::Light,
            editor_font_size: Self::DEFAULT_FONT_SIZE,
            ui_zoom: Self::DEFAULT_ZOOM,
            notify_in_app: true,
            notify_native: true,
            reduce_motion: false,
            check_updates: true,
            default_agentic_mode: false,
            links_in_app_browser: true,
            site_links: true,
            keep_workspaces: true,
            keep_awake: true,
            pull_videos: true,
            jira: Default::default(),
            keys: BTreeMap::new(),
        }
    }
}

/// How the app talks to Claude, chosen in the Claude panel's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ClaudeConnection {
    /// The Claude Code CLI's own login (the user's Claude subscription).
    #[default]
    Login,
    /// An API key from the `ANTHROPIC_API_KEY` environment variable (pay per use).
    ApiKeyEnv,
}

/// Settings of the Claude panel (the AI agents panel), stored in [`AppState`]. What a new
/// session of an agent starts with is in [`ClaudeSettings::defaults_for`]: Claude's own fields
/// stay at the top level, as before there were more agents (so older state files keep them);
/// every other agent has an entry in `agents`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeSettings {
    /// The agent of new sessions.
    #[serde(deserialize_with = "lenient")]
    pub provider: Provider,
    /// How Claude Code signs in.
    pub connection: ClaudeConnection,
    /// Claude: model for new sessions; `None` = the CLI's default.
    pub default_model: Option<String>,
    /// Claude: effort for new sessions; `None` = the CLI's default.
    pub default_effort: Option<String>,
    /// Claude: passed as `--permission-mode` for every session that has no mode of its own.
    pub permission_mode: String,
    /// The defaults of the other agents. Entries of agents this version does not know are
    /// dropped when the file is read.
    #[serde(deserialize_with = "agents_from_any")]
    pub agents: BTreeMap<Provider, ProviderDefaults>,
    /// Play a sound when an agent finishes a turn.
    pub sound_done: bool,
    /// Play a sound when an agent needs an answer or a permission.
    pub sound_question: bool,
    /// The name of the sound for [`Self::sound_done`]; `None` = the default. macOS only, see
    /// [`crate::sound`].
    #[serde(deserialize_with = "lenient")]
    pub sound_done_name: Option<String>,
    /// The name of the sound for [`Self::sound_question`]; `None` = the default.
    #[serde(deserialize_with = "lenient")]
    pub sound_question_name: Option<String>,
    /// Open a dev server an agent started (`npm run dev`, `php artisan serve`, ...) in a browser
    /// tab; see [`crate::dev_server`].
    pub open_dev_servers: bool,
    /// Appended to the system prompt of every session, every workspace, every agent (Claude:
    /// `--append-system-prompt`; Codex: prepended to the prompt text, which has no separate
    /// system-prompt channel). Empty: nothing is added.
    pub general_instructions: String,
    /// Replaces the commit-message system prompt entirely (see
    /// [`crate::commit_message::SYSTEM_PROMPT`]); empty means "use the built-in default".
    pub commit_message_instructions: String,
    /// MCP servers added from Settings, merged into every session of every agent in addition to
    /// whatever the project or the CLI's own user config already configures.
    pub mcp_servers: Vec<McpServerConfig>,
    /// When the user's own helpers are asked, and where they are off; see [`crate::helpers`].
    #[serde(deserialize_with = "lenient")]
    pub helpers: crate::helpers::HelperSettings,
    /// The user's own skills that are off in a workspace.
    #[serde(deserialize_with = "lenient")]
    pub skills_off: crate::helpers::Off,
    /// What agents may do without asking, per workspace ([`AppState::key`] of its root); see [`crate::rules`].
    #[serde(deserialize_with = "lenient")]
    pub allowed: BTreeMap<String, Vec<String>>,
    /// The Claude model the user picked for a writing task; the others have their [`WritingTask::usual_model`].
    #[serde(deserialize_with = "lenient")]
    pub writing_models: BTreeMap<WritingTask, String>,
    /// Settings → Dictation.
    #[serde(deserialize_with = "lenient")]
    pub dictation: crate::dictation::DictationSettings,
}

/// One MCP server configured from Settings. Passed to Claude via `--mcp-config` (a JSON string in
/// the standard `{"mcpServers": {name: {command, args, env}}}` shape) and to Codex via
/// `-c mcp_servers.<name>.*` overrides (unverified against a real `codex` CLI, see the `codex`
/// module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
}

/// What new sessions of one agent start with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderDefaults {
    /// Model for new sessions; `None` = the CLI's default.
    pub default_model: Option<String>,
    /// Effort for new sessions; `None` = the CLI's default.
    pub default_effort: Option<String>,
    /// The permission mode of every session that has no mode of its own; empty, or a mode the
    /// agent does not have, is its [`Provider::default_permission_mode`].
    pub permission_mode: String,
}

impl ClaudeSettings {
    pub fn writer(&self, task: WritingTask) -> Writer {
        let model = self.writing_models.get(&task).map_or(task.usual_model(), String::as_str);
        Writer { provider: self.provider, connection: self.connection, model: model.to_string() }
    }

    /// Keeps the model for `task`; its usual one is not kept, so that it follows when that changes.
    pub fn set_writing_model(&mut self, task: WritingTask, model: &str) {
        if model == task.usual_model() {
            self.writing_models.remove(&task);
        } else {
            self.writing_models.insert(task, model.to_string());
        }
    }

    /// Keeps `rules` for a workspace, each once.
    pub fn allow(&mut self, workspace: &str, rules: &[String]) {
        let kept = self.allowed.entry(workspace.to_string()).or_default();
        for rule in rules {
            if !kept.contains(rule) {
                kept.push(rule.clone());
            }
        }
    }

    /// The name of the sound the user chose for `sound`; `None` = the default.
    pub fn sound_name(&self, sound: Sound) -> Option<&str> {
        match sound {
            Sound::Done => self.sound_done_name.as_deref(),
            Sound::Question => self.sound_question_name.as_deref(),
        }
    }

    /// Chooses the sound for `sound`. The default is stored as `None`.
    pub fn set_sound_name(&mut self, sound: Sound, name: &str) {
        let name = (name != sound.default_name()).then(|| name.to_string());
        match sound {
            Sound::Done => self.sound_done_name = name,
            Sound::Question => self.sound_question_name = name,
        }
    }

    /// What new sessions of `provider` start with, as stored.
    pub fn defaults_for(&self, provider: Provider) -> ProviderDefaults {
        match provider {
            Provider::Claude => ProviderDefaults {
                default_model: self.default_model.clone(),
                default_effort: self.default_effort.clone(),
                permission_mode: self.permission_mode.clone(),
            },
            other => self.agents.get(&other).cloned().unwrap_or_default(),
        }
    }

    /// Changes what new sessions of `provider` start with.
    pub fn change_defaults(&mut self, provider: Provider, change: impl FnOnce(&mut ProviderDefaults)) {
        let mut defaults = self.defaults_for(provider);
        change(&mut defaults);
        match provider {
            Provider::Claude => {
                self.default_model = defaults.default_model;
                self.default_effort = defaults.default_effort;
                self.permission_mode = defaults.permission_mode;
            }
            other => {
                self.agents.insert(other, defaults);
            }
        }
    }

    /// The model new sessions of `provider` get; `None` = the CLI's default.
    pub fn default_model_for(&self, provider: Provider) -> Option<String> {
        self.defaults_for(provider).default_model
    }

    /// The effort new sessions of `provider` get; `None` = the CLI's default.
    pub fn default_effort_for(&self, provider: Provider) -> Option<String> {
        self.defaults_for(provider).default_effort
    }

    /// The permission mode of `provider`'s sessions that have no mode of their own; the
    /// provider's own default when the stored one is not one of its modes.
    pub fn permission_mode_for(&self, provider: Provider) -> String {
        let stored = self.defaults_for(provider).permission_mode;
        if provider.knows_permission_mode(&stored) {
            stored
        } else {
            provider.default_permission_mode().to_string()
        }
    }

    /// Sets the default model of `provider`.
    pub fn set_default_model(&mut self, provider: Provider, model: Option<String>) {
        self.change_defaults(provider, |d| d.default_model = model);
    }

    /// Sets the default effort of `provider`.
    pub fn set_default_effort(&mut self, provider: Provider, effort: Option<String>) {
        self.change_defaults(provider, |d| d.default_effort = effort);
    }

    /// Sets the default permission mode of `provider`.
    pub fn set_permission_mode(&mut self, provider: Provider, mode: String) {
        self.change_defaults(provider, |d| d.permission_mode = mode);
    }
}

impl Default for ClaudeSettings {
    fn default() -> Self {
        ClaudeSettings {
            provider: Provider::Claude,
            agents: BTreeMap::new(),
            connection: ClaudeConnection::Login,
            default_model: None,
            default_effort: None,
            permission_mode: "acceptEdits".into(),
            sound_done: true,
            sound_question: false,
            sound_done_name: None,
            sound_question_name: None,
            open_dev_servers: true,
            general_instructions: String::new(),
            commit_message_instructions: String::new(),
            mcp_servers: Vec::new(),
            helpers: Default::default(),
            skills_off: Default::default(),
            allowed: BTreeMap::new(),
            writing_models: BTreeMap::new(),
            dictation: Default::default(),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        AppState {
            projects_dir: default_projects_dir(&dirs::home_dir().unwrap_or_default()),
            open_tabs: Vec::new(),
            active_tab: None,
            sessions: BTreeMap::new(),
            active_session: BTreeMap::new(),
            claude: ClaudeSettings::default(),
            project_instructions: BTreeMap::new(),
            workspace_colours: BTreeMap::new(),
            ui: UiSettings::default(),
            rail: Vec::new(),
            folders: Vec::new(),
            files_collapsed: false,
            claude_collapsed: false,
            agentic_mode: false,
            terminal_open: false,
            terminal_height: AppState::DEFAULT_TERMINAL_HEIGHT,
            files_width: AppState::DEFAULT_FILES_WIDTH,
            claude_share: None,
            agentic_share: None,
            limits_warned: BTreeMap::new(),
        }
    }
}

impl AppState {
    pub const DEFAULT_TERMINAL_HEIGHT: f32 = 260.0;
    pub const MIN_TERMINAL_HEIGHT: f32 = 100.0;
    pub const MAX_TERMINAL_HEIGHT: f32 = 2000.0;
    pub const DEFAULT_FILES_WIDTH: f32 = 270.0;
    pub const MIN_FILES_WIDTH: f32 = 100.0;
    pub const MAX_FILES_WIDTH: f32 = 2000.0;

    /// The terminal panel's height, within range whatever the file said (0 or missing gives
    /// the default).
    pub fn terminal_height(&self) -> f32 {
        if self.terminal_height.is_finite() && self.terminal_height > 0.0 {
            self.terminal_height.clamp(Self::MIN_TERMINAL_HEIGHT, Self::MAX_TERMINAL_HEIGHT)
        } else {
            Self::DEFAULT_TERMINAL_HEIGHT
        }
    }

    /// The Files panel's width, within range whatever the file said (0 or missing gives the
    /// default).
    pub fn files_width(&self) -> f32 {
        if self.files_width.is_finite() && self.files_width > 0.0 {
            self.files_width.clamp(Self::MIN_FILES_WIDTH, Self::MAX_FILES_WIDTH)
        } else {
            Self::DEFAULT_FILES_WIDTH
        }
    }

    /// [`Self::claude_share`](field@Self::claude_share), when it is one a split can have.
    pub fn claude_share(&self) -> Option<f32> {
        self.claude_share.filter(|share| *share > 0.0 && *share < 1.0)
    }

    /// [`Self::agentic_share`](field@Self::agentic_share), when it is one a split can have.
    pub fn agentic_share(&self) -> Option<f32> {
        self.agentic_share.filter(|share| *share > 0.0 && *share < 1.0)
    }

    /// `<OS config dir>/tandom/state.json`.
    pub fn file() -> PathBuf {
        default_file()
    }

    /// *blocking*. Moves the settings of before the rename to Tandom (`<OS config
    /// dir>/workspaces-app`) to the folder of [`AppState::file`] when that has none yet. Call
    /// once at startup, before anything reads the state.
    pub fn move_old_folder() {
        move_old_folder()
    }

    /// Loads the state from [`AppState::file`]. A missing, unreadable or invalid file gives the
    /// default; fields missing from the file get their default value. Never fails.
    pub fn load() -> AppState {
        let file = AppState::file();
        let first_start = !file.exists();
        let mut state = load_from(&file);
        if first_start {
            state.ui.site_links = crate::links::has_site_server(&dirs::home_dir().unwrap_or_default());
        }
        state
    }

    /// *blocking*. Only the settings of the saved state, for the theme of the first frame: the rest is
    /// loaded in the background, and the window would be dark until then.
    pub fn saved_ui() -> UiSettings {
        std::fs::read_to_string(AppState::file()).map(|text| ui_in(&text)).unwrap_or_default()
    }

    /// Saves the state to [`AppState::file`], creating the folder when needed. The file is
    /// replaced in one step.
    pub fn save(&self) -> Result<(), String> {
        save_to(self, &AppState::file())
    }

    /// The key of a ticket folder in `sessions` and `active_session`: the path as text.
    pub fn key(ticket_dir: &Path) -> String {
        ticket_dir.to_string_lossy().into_owned()
    }

    /// The remembered conversations of a ticket folder; empty when there are none.
    pub fn sessions_for(&self, ticket_dir: &Path) -> &[SessionInfo] {
        self.sessions.get(&AppState::key(ticket_dir)).map(Vec::as_slice).unwrap_or_default()
    }

    /// The index of the conversation to show for a ticket folder: the stored one when it is in
    /// range, else the first. `None` when the ticket has no conversations.
    pub fn active_session_for(&self, ticket_dir: &Path) -> Option<usize> {
        let count = self.sessions_for(ticket_dir).len();
        let stored = self.active_session.get(&AppState::key(ticket_dir)).copied().unwrap_or(0);
        (count > 0).then_some(if stored < count { stored } else { 0 })
    }

    /// The colour picked for a workspace; `None` when none was.
    pub fn workspace_colour_for(&self, workspace_root: &Path) -> Option<&str> {
        self.workspace_colours.get(&AppState::key(workspace_root)).map(String::as_str)
    }

    /// The instructions added to every session of a workspace; empty when there are none.
    pub fn project_instructions_for(&self, workspace_root: &Path) -> &str {
        self.project_instructions.get(&AppState::key(workspace_root)).map(String::as_str).unwrap_or_default()
    }
}

/// Reads `sessions` in any shape it ever had, and never fails on its contents: per ticket
/// folder a list of sessions (now), or one session id as a string (before there were several
/// sessions per ticket). Entries that are neither are left out.
pub(crate) fn sessions_from_any<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Vec<SessionInfo>>, D::Error> {
    let Value::Object(map) = Value::deserialize(deserializer)? else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (ticket, value) in map {
        let sessions: Vec<SessionInfo> = match value {
            Value::Array(items) => items.iter().filter_map(session_from).collect(),
            Value::Null => Vec::new(),
            one => session_from(&one).into_iter().collect(),
        };
        if !sessions.is_empty() {
            out.insert(ticket, sessions);
        }
    }
    Ok(out)
}

/// One session: an object with `provider`, `id`, `title`, `fullTitle`, `model`, `resolvedModel`, `effort`
/// and `permissionMode` (each optional), or just the id.
fn session_from(value: &Value) -> Option<SessionInfo> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from);
    match value {
        Value::String(_) => text(Some(value)).map(|id| SessionInfo { id: Some(id), ..SessionInfo::default() }),
        Value::Object(fields) => Some(SessionInfo {
            // a provider this version does not know: Claude, as before there was a choice
            provider: fields.get("provider").and_then(|v| Provider::deserialize(v).ok()).unwrap_or_default(),
            id: text(fields.get("id")),
            title: text(fields.get("title")).unwrap_or_default(),
            full_title: text(fields.get("fullTitle")),
            model: text(fields.get("model")),
            resolved_model: text(fields.get("resolvedModel")),
            effort: text(fields.get("effort")),
            permission_mode: text(fields.get("permissionMode")),
        }),
        _ => None,
    }
}

/// Reads the defaults per agent (`claude.agents`): entries of agents this version does not
/// know, and entries that are not an object, are left out; anything that is not a map gives none.
pub(crate) fn agents_from_any<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<Provider, ProviderDefaults>, D::Error> {
    let Value::Object(map) = Value::deserialize(deserializer)? else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .into_iter()
        .filter_map(|(agent, value)| {
            let provider = Provider::deserialize(Value::String(agent)).ok()?;
            Some((provider, serde_json::from_value(value).ok()?))
        })
        .collect())
}

/// Reads `activeSession`; entries that are not a whole number are left out.
pub(crate) fn indexes_from_any<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, usize>, D::Error> {
    let Value::Object(map) = Value::deserialize(deserializer)? else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .into_iter()
        .filter_map(|(ticket, value)| Some((ticket, usize::try_from(value.as_u64()?).ok()?)))
        .collect())
}

/// Reads a newer field in whatever state it is: a value of the wrong shape gives the default
/// instead of failing the whole file (which would drop the open tabs and sessions with it).
pub(crate) fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// The projects folder until another is chosen: PhpStorm's for who has one, else `~/Projects`
/// (it need not exist yet).
fn default_projects_dir(home: &Path) -> PathBuf {
    let phpstorm = home.join("PhpstormProjects");
    if phpstorm.is_dir() { phpstorm } else { home.join("Projects") }
}

/// `<OS config dir>/tandom/state.json`.
pub fn default_file() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("tandom").join("state.json")
}

/// *blocking*. Before the rename to Tandom (v0.4.0 and older) everything lived in
/// `<OS config dir>/workspaces-app`: moves that folder to `<OS config dir>/tandom` when there is
/// no `tandom` folder yet, and drops the old update downloads. Call once at startup, before
/// anything reads the state.
pub fn move_old_folder() {
    if let Some(config) = dirs::config_dir() {
        move_folder(&config.join("workspaces-app"), &config.join("tandom"));
    }
    if let Some(cache) = dirs::cache_dir() {
        let _ = std::fs::remove_dir_all(cache.join("workspaces-app"));
    }
}

/// Renames `old` to `new` when `old` is a folder and `new` does not exist. Gives whether it did.
fn move_folder(old: &Path, new: &Path) -> bool {
    old.is_dir() && !new.exists() && std::fs::rename(old, new).is_ok()
}

fn ui_in(state: &str) -> UiSettings {
    let state: Value = serde_json::from_str(state).unwrap_or_default();
    serde_json::from_value(state["ui"].clone()).unwrap_or_default()
}

/// Loads the state from `path`. A missing, unreadable or invalid file gives the default;
/// fields missing from the file get their default value. A file that is there but can't be used
/// is set aside as `<name>.bad`: the next save would otherwise replace it with the defaults, and
/// with it every remembered conversation and setting.
pub fn load_from(path: &Path) -> AppState {
    let problem = match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(state) => return state,
            Err(_) if text.trim().is_empty() => return AppState::default(),
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AppState::default(),
        Err(e) => e.to_string(),
    };
    if path.is_file() {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".bad");
        let aside = path.with_file_name(name);
        let moved = std::fs::rename(path, &aside).is_ok();
        let kept = if moved { format!("it is kept as {}", aside.display()) } else { "it could not be set aside".into() };
        crate::log::error(&format!("could not read {} ({problem}); {kept}", path.display()));
    }
    AppState::default()
}

/// Saves the state to `path`, creating its folder when needed. The file is replaced in one step,
/// so a crash never leaves it half-written.
pub fn save_to(state: &AppState, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(state).map_err(|e| format!("Could not save the app state: {e}"))?;
    // it can hold the keys of MCP servers and the API key
    crate::files::write_private(path, &(text + "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_writing_task_has_a_model_of_its_own() {
        let mut settings = ClaudeSettings::default();
        settings.set_writing_model(WritingTask::Skill, "opus");
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains(r#""writingModels":{"skill":"opus"}"#), "{json}");
        let mut settings: ClaudeSettings = serde_json::from_str(&json).unwrap();
        let models = |s: &ClaudeSettings| [WritingTask::CommitMessage, WritingTask::Helper, WritingTask::Skill].map(|task| s.writer(task).model);
        assert_eq!(models(&settings), ["haiku", "sonnet", "opus"]);
        settings.set_writing_model(WritingTask::Skill, "sonnet");
        assert!(settings.writing_models.is_empty(), "the usual model is not kept");
    }

    #[test]
    fn chosen_sounds() {
        // a file from before the choice, and one with nonsense in it, give the defaults
        for json in [r#"{"soundDone":true}"#, r#"{"soundDoneName":3}"#] {
            let settings: ClaudeSettings = serde_json::from_str(json).unwrap();
            assert_eq!(settings.sound_name(Sound::Done), None);
        }
        let mut settings = ClaudeSettings::default();
        settings.set_sound_name(Sound::Question, "Tink");
        assert_eq!((settings.sound_name(Sound::Done), settings.sound_name(Sound::Question)), (None, Some("Tink")));
        let read: ClaudeSettings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(read, settings);
        settings.set_sound_name(Sound::Question, "Funk");
        assert_eq!(settings, ClaudeSettings::default());
    }

    #[test]
    fn old_folder_is_moved_once() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("workspaces-app"), dir.path().join("tandom"));
        assert!(!move_folder(&old, &new)); // nothing to move
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("state.json"), "{}").unwrap();
        assert!(move_folder(&old, &new));
        assert_eq!(std::fs::read_to_string(new.join("state.json")).unwrap(), "{}");
        assert!(!old.exists());
        // A tandom folder that is already there is never replaced.
        std::fs::create_dir(&old).unwrap();
        assert!(!move_folder(&old, &new));
        assert!(old.exists() && new.join("state.json").exists());
    }

    #[test]
    fn round_trip_creates_folders() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b/state.json");
        let mut state = AppState {
            projects_dir: "/p".into(),
            open_tabs: vec!["/p/acme/main".into(), "/p/acme/LOGIN-42".into()],
            active_tab: Some(1),
            ..AppState::default()
        };
        state.sessions.insert(
            "/p/acme/main".into(),
            vec![
                SessionInfo {
                    provider: Provider::Claude,
                    id: Some("abc".into()),
                    title: "Fix the login".into(),
                    full_title: Some("Fix the login of the backend".into()),
                    model: Some("opus".into()),
                    resolved_model: Some("claude-opus-5-5".into()),
                    effort: Some("xhigh".into()),
                    permission_mode: Some("bypassPermissions".into()),
                },
                SessionInfo::default(),
                SessionInfo {
                    provider: Provider::Codex,
                    id: Some("01a28593-b11d".into()),
                    model: Some("gpt-6-luna".into()),
                    permission_mode: Some("read-only".into()),
                    ..SessionInfo::default()
                },
            ],
        );
        state.claude.provider = Provider::Codex;
        state.claude.set_default_effort(Provider::Codex, Some("high".into()));
        state.active_session.insert("/p/acme/main".into(), 1);
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"openTabs\"") && text.contains("\"projectsDir\""), "{text}");
        assert!(text.contains("\"activeSession\"") && text.contains("\"title\": \"Fix the login\""), "{text}");
        assert!(text.contains("\"effort\": \"xhigh\"") && text.contains("\"permissionMode\": \"bypassPermissions\""), "{text}");
        assert!(text.contains("\"provider\": \"codex\""), "{text}");

        state.open_tabs.clear();
        state.active_tab = None;
        save_to(&state, &file).unwrap(); // overwrites
        assert_eq!(load_from(&file), state);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn missing_invalid_or_partial_file_never_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        assert_eq!(load_from(&file), AppState::default());
        assert_eq!(load_from(dir.path()), AppState::default()); // a folder
        for bad in ["", "{ nope", "[1,2]", "null", r#"{"openTabs": 5}"#] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(load_from(&file), AppState::default(), "{bad}");
        }
        std::fs::write(&file, [0xff, 0x00, 0xfe]).unwrap();
        assert_eq!(load_from(&file), AppState::default());

        // what could not be read is kept, not replaced by the next save
        std::fs::write(&file, "{ \"projectsDir\": \"/x\", nope").unwrap();
        load_from(&file);
        assert!(!file.exists());
        assert_eq!(std::fs::read_to_string(dir.path().join("state.json.bad")).unwrap(), "{ \"projectsDir\": \"/x\", nope");
        // one setting of the wrong kind does not take the rest along
        std::fs::write(&file, r#"{"claude": 5, "openTabs": ["/x"]}"#).unwrap();
        assert_eq!(load_from(&file).open_tabs.len(), 1);
        use std::os::unix::fs::PermissionsExt as _;
        save_to(&AppState::default(), &file).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

        std::fs::write(&file, r#"{"activeTab": 0, "openTabs": ["/x"], "fromNewerVersion": true}"#).unwrap();
        let state = load_from(&file);
        assert_eq!((state.active_tab, state.open_tabs.len()), (Some(0), 1));
        assert_eq!(state.projects_dir, AppState::default().projects_dir);
    }

    #[test]
    fn old_state_with_one_session_id_per_ticket_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let old = r#"{
            "projectsDir": "/p",
            "openTabs": ["/p/acme/main", "/p/acme/LOGIN-42"],
            "activeTab": 1,
            "sessions": { "/p/acme/main": "abc-123", "/p/acme/LOGIN-42": "def-456" }
        }"#;
        std::fs::write(&file, old).unwrap();
        let state = load_from(&file);
        assert_eq!(state.projects_dir, PathBuf::from("/p"));
        assert_eq!((state.open_tabs.len(), state.active_tab), (2, Some(1)));
        let one = |id: &str| vec![SessionInfo { id: Some(id.into()), ..SessionInfo::default() }];
        assert_eq!(state.sessions.len(), 2);
        assert_eq!(state.sessions["/p/acme/main"], one("abc-123"));
        assert_eq!(state.sessions_for(Path::new("/p/acme/LOGIN-42")), one("def-456"));
        assert!(state.active_session.is_empty());
        assert_eq!(state.active_session_for(Path::new("/p/acme/main")), Some(0));
        assert_eq!(state.active_session_for(Path::new("/p/acme/other")), None);

        // saved in the new shape, and read back the same
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"id\": \"abc-123\""));
    }

    #[test]
    fn the_system_theme_switches_between_the_ones_picked_last() {
        let mut ui = UiSettings::default();
        ui.pick_theme(ColourTheme::System);
        assert_eq!([ui.theme_for(false), ui.theme_for(true)], [ColourTheme::Dark, ColourTheme::Light]);
        for theme in [ColourTheme::Forest, ColourTheme::Sand] {
            ui.pick_theme(theme);
            assert_eq!([ui.theme_for(false), ui.theme_for(true)], [theme; 2]);
        }
        ui.pick_theme(ColourTheme::System);
        assert_eq!([ui.theme_for(false), ui.theme_for(true)], [ColourTheme::Forest, ColourTheme::Sand]);
        // a file someone changed by hand
        (ui.dark_theme, ui.light_theme) = (ColourTheme::System, ColourTheme::Mocha);
        assert_eq!([ui.theme_for(false), ui.theme_for(true)], [ColourTheme::Dark, ColourTheme::Light]);
    }

    #[test]
    fn state_from_before_settings_and_rail_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        // Round 1 wrote exactly these fields.
        let old = r#"{
            "projectsDir": "/p",
            "openTabs": ["/p/acme/main"],
            "activeTab": 0,
            "sessions": { "/p/acme/main": [{"id": "abc", "title": "One", "model": null}] },
            "activeSession": { "/p/acme/main": 0 },
            "claude": { "connection": "login", "defaultModel": null, "permissionMode": "acceptEdits", "soundDone": true, "soundQuestion": false }
        }"#;
        std::fs::write(&file, old).unwrap();
        let state = load_from(&file);
        assert_eq!(state.open_tabs, [PathBuf::from("/p/acme/main")]);
        assert_eq!(state.sessions["/p/acme/main"][0].title, "One");
        // sessions and settings from before effort and per-session permissions
        assert_eq!((state.sessions["/p/acme/main"][0].effort.as_deref(), state.sessions["/p/acme/main"][0].permission_mode.as_deref()), (None, None));
        assert_eq!((state.claude.default_effort.as_deref(), state.claude.permission_mode.as_str()), (None, "acceptEdits"));
        assert_eq!(state.ui, UiSettings::default());
        assert_eq!(
            (state.ui.editor_font_size, state.ui.notify_in_app, state.ui.notify_native, state.ui.reduce_motion),
            (13.0, true, true, false)
        );
        assert!(state.rail.is_empty());
        assert!(state.folders.is_empty());

        // New fields round-trip, partly filled settings get defaults for the rest.
        let mut state = state;
        state.ui = UiSettings {
            theme: ColourTheme::Sand,
            dark_theme: ColourTheme::Forest,
            light_theme: ColourTheme::Sand,
            editor_font_size: 15.0,
            ui_zoom: 125.0,
            notify_in_app: false,
            notify_native: true,
            reduce_motion: true,
            check_updates: false,
            default_agentic_mode: false,
            links_in_app_browser: false,
            site_links: false,
            keep_workspaces: false,
            keep_awake: false,
            pull_videos: false,
            jira: crate::jira::Settings { sites: vec!["acme.atlassian.net".into()], views: [("/p/acme".into(), crate::jira::View { sprint: true, ..Default::default() })].into(), ..Default::default() },
            keys: BTreeMap::from([("save".to_string(), vec!["ctrl-alt-s".to_string()]), ("quit".to_string(), Vec::new())]),
        };
        state.rail = vec!["/p/chat".into(), "/p/acme".into()];
        state.folders = vec!["/elsewhere/notes".into()];
        state.limits_warned = [(Provider::Codex, [("five_hour".to_string(), 1_797_542_400)].into())].into();
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"uiZoom\": 125.0"), "{text}");
        assert_eq!(ui_in(&text), state.ui);
        assert!(text.contains("\"editorFontSize\": 15.0") && text.contains("\"reduceMotion\": true"), "{text}");
        assert!(text.contains("\"rail\"") && text.contains("\"folders\""), "{text}");
        std::fs::write(&file, r#"{"openTabs": ["/x"], "ui": {"editorFontSize": 16}}"#).unwrap();
        let partial = load_from(&file);
        assert_eq!((partial.ui.editor_font_size, partial.ui.notify_in_app, partial.ui.zoom()), (16.0, true, 100.0));

        // A theme this version does not know costs only the theme.
        std::fs::write(&file, r#"{"ui": {"theme": "sepia", "editorFontSize": 16}}"#).unwrap();
        assert_eq!((load_from(&file).ui.theme, load_from(&file).ui.editor_font_size), (ColourTheme::Dark, 16.0));
        for odd in ["{", "{}", r#"{"ui": 3}"#] {
            assert_eq!(ui_in(odd), UiSettings::default());
        }

        // Settings or a rail of the wrong shape do not take the rest of the file down.
        std::fs::write(&file, r#"{"openTabs": ["/x"], "ui": "big", "rail": {"a": 1}, "folders": 3}"#).unwrap();
        let odd = load_from(&file);
        assert_eq!(odd.open_tabs, [PathBuf::from("/x")]);
        assert_eq!(odd.ui, UiSettings::default());
        assert!(odd.rail.is_empty() && odd.folders.is_empty());
        std::fs::write(&file, r#"{"ui": {"editorFontSize": 900}}"#).unwrap();
        assert_eq!(load_from(&file).ui.font_size(), UiSettings::MAX_FONT_SIZE);
        std::fs::write(&file, r#"{"ui": {"editorFontSize": -3}}"#).unwrap();
        assert_eq!(load_from(&file).ui.font_size(), UiSettings::MIN_FONT_SIZE);
        std::fs::write(&file, r#"{"ui": {"uiZoom": 900}}"#).unwrap();
        assert_eq!(load_from(&file).ui.zoom(), UiSettings::MAX_ZOOM);
        std::fs::write(&file, r#"{"ui": {"uiZoom": 10}}"#).unwrap();
        assert_eq!(load_from(&file).ui.zoom(), UiSettings::MIN_ZOOM);
    }

    #[test]
    fn projects_folder_is_phpstorms_only_when_there() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(default_projects_dir(home.path()), home.path().join("Projects"));
        std::fs::create_dir(home.path().join("PhpstormProjects")).unwrap();
        assert_eq!(default_projects_dir(home.path()), home.path().join("PhpstormProjects"));
    }

    #[test]
    fn zoom_steps_stop_at_the_ends() {
        let at = |ui_zoom| UiSettings { ui_zoom, ..UiSettings::default() };
        assert_eq!((at(100.0).zoom_step(true), at(100.0).zoom_step(false)), (110.0, 90.0));
        assert_eq!((at(115.0).zoom_step(true), at(115.0).zoom_step(false)), (125.0, 110.0));
        assert_eq!((at(200.0).zoom_step(true), at(80.0).zoom_step(false)), (200.0, 80.0));
    }

    #[test]
    fn odd_sessions_never_fail_the_load() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let odd = r#"{
            "openTabs": ["/x"],
            "sessions": {
                "/a": ["plain-id", {"id": "s2", "title": " Two ", "model": "", "extra": 1}, 5, null, {"title": "new"}, {}],
                "/b": 7,
                "/c": "",
                "/d": null,
                "/e": [],
                "/f": {"id": 9, "title": ["x"], "model": "sonnet", "effort": 3, "permissionMode": " plan "}
            },
            "activeSession": { "/a": 3, "/f": "x", "/g": -1, "/h": 1.5, "/i": 0 }
        }"#;
        std::fs::write(&file, odd).unwrap();
        let state = load_from(&file);
        assert_eq!(state.open_tabs, [PathBuf::from("/x")]); // the rest of the file is kept
        let info = |id: Option<&str>, title: &str, model: Option<&str>| SessionInfo {
            id: id.map(String::from),
            title: title.into(),
            model: model.map(String::from),
            ..SessionInfo::default()
        };
        assert_eq!(state.sessions.keys().collect::<Vec<_>>(), ["/a", "/f"]);
        assert_eq!(
            state.sessions["/a"],
            [info(Some("plain-id"), "", None), info(Some("s2"), "Two", None), info(None, "new", None), info(None, "", None)]
        );
        assert_eq!(
            state.sessions["/f"],
            [SessionInfo { permission_mode: Some("plan".into()), ..info(None, "", Some("sonnet")) }]
        );
        assert_eq!(state.active_session, BTreeMap::from([("/a".to_string(), 3), ("/i".to_string(), 0)]));
        assert_eq!(state.active_session_for(Path::new("/a")), Some(3));

        for (sessions, active) in [("[]", "[]"), ("\"x\"", "3"), ("null", "null"), ("{}", "{}")] {
            let text = format!(r#"{{"activeTab": 2, "sessions": {sessions}, "activeSession": {active}}}"#);
            std::fs::write(&file, text).unwrap();
            let state = load_from(&file);
            assert_eq!(state.active_tab, Some(2), "{sessions}");
            assert!(state.sessions.is_empty() && state.active_session.is_empty(), "{sessions}");
        }

        // an index that is out of range falls back to the first session
        std::fs::write(&file, r#"{"sessions": {"/a": ["one"]}, "activeSession": {"/a": 4}}"#).unwrap();
        assert_eq!(load_from(&file).active_session_for(Path::new("/a")), Some(0));
    }

    #[test]
    fn save_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        assert!(save_to(&AppState::default(), &blocker.join("state.json")).is_err());
    }

    #[test]
    fn terminal_panel_state_round_trips_and_stays_in_range() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        // A file from before the terminal: closed, default height.
        std::fs::write(&file, r#"{"openTabs": ["/x"], "filesCollapsed": true}"#).unwrap();
        let old = load_from(&file);
        assert!(!old.terminal_open);
        assert_eq!(old.terminal_height(), AppState::DEFAULT_TERMINAL_HEIGHT);
        let state = AppState { terminal_open: true, terminal_height: 333.0, ..old };
        save_to(&state, &file).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"terminalOpen\": true"));
        assert_eq!(load_from(&file), state);
        for (text, height) in [
            (r#"{"terminalHeight": "tall", "terminalOpen": 1, "openTabs": ["/x"]}"#, AppState::DEFAULT_TERMINAL_HEIGHT),
            (r#"{"terminalHeight": 5}"#, AppState::MIN_TERMINAL_HEIGHT),
            (r#"{"terminalHeight": 99999}"#, AppState::MAX_TERMINAL_HEIGHT),
        ] {
            std::fs::write(&file, text).unwrap();
            let state = load_from(&file);
            assert_eq!(state.terminal_height(), height, "{text}");
            assert!(!state.terminal_open, "{text}");
        }
        assert_eq!(load_from(&file).open_tabs.len(), 0);
        std::fs::write(&file, r#"{"terminalHeight": "tall", "openTabs": ["/x"]}"#).unwrap();
        assert_eq!(load_from(&file).open_tabs.len(), 1); // a bad value does not lose the rest
    }

    #[test]
    fn panel_sizes_are_kept_and_bad_ones_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let state = AppState { files_width: 340.0, claude_share: Some(0.4), agentic_share: Some(0.6), ..AppState::default() };
        save_to(&state, &file).unwrap();
        let loaded = load_from(&file);
        assert_eq!((loaded.files_width(), loaded.claude_share(), loaded.agentic_share()), (340.0, Some(0.4), Some(0.6)));

        std::fs::write(&file, r#"{"openTabs": ["/x"]}"#).unwrap();
        let old = load_from(&file);
        assert_eq!((old.files_width(), old.claude_share(), old.agentic_share()), (AppState::DEFAULT_FILES_WIDTH, None, None));

        std::fs::write(&file, r#"{"filesWidth": "wide", "claudeShare": 7, "agenticShare": "half", "openTabs": ["/x"]}"#).unwrap();
        let bad = load_from(&file);
        assert_eq!(bad.open_tabs.len(), 1);
        assert_eq!((bad.files_width(), bad.claude_share(), bad.agentic_share()), (AppState::DEFAULT_FILES_WIDTH, None, None));
    }

    #[test]
    fn a_picked_workspace_colour_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let mut state = AppState::default();
        state.workspace_colours.insert(AppState::key(Path::new("/x/acme")), "Violet".to_string());
        save_to(&state, &file).unwrap();
        let loaded = load_from(&file);
        assert_eq!(loaded.workspace_colour_for(Path::new("/x/acme")), Some("Violet"));
        assert_eq!(loaded.workspace_colour_for(Path::new("/x/other")), None);
    }

    #[test]
    fn default_file_location() {
        assert!(default_file().ends_with("tandom/state.json"));
    }

    #[test]
    fn broken_keys_leave_the_other_settings_alone() {
        let ui: UiSettings = serde_json::from_str(r#"{"uiZoom": 125.0, "keys": {"save": 5}}"#).unwrap();
        assert!(ui.zoom() == 125.0 && ui.keys.is_empty());
    }
}
