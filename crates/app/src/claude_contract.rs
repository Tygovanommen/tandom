//! The contract between the shell (which owns tabs and saved state) and the Claude panel.
//!
//! The shell creates one `ClaudePanel` entity per open ticket:
//! `cx.new(|cx| ClaudePanel::new(PanelContext { .. }, window, cx))`, renders it in the right column,
//! and subscribes to its `ClaudePanelEvent`s (`impl EventEmitter<ClaudePanelEvent> for ClaudePanel`).
//! The panel never reads or writes the app state file itself.
//!
//! `ClaudePanel` must also offer:
//! - `pub fn set_settings(&mut self, settings: ClaudeSettings, cx: &mut Context<Self>)`
//!   (the shell calls it on every open panel when the settings change in the Settings dialog)
//! - `pub fn set_project_instructions(&mut self, text: String, cx: &mut Context<Self>)` (the
//!   shell calls it on every open panel of a workspace when that workspace's instructions change
//!   in the Settings dialog)
//! - `pub fn cli_updated(&mut self, provider: Provider) -> bool` (the shell calls it on every
//!   open panel once an update of that agent's CLI is done; its sessions then start the new
//!   program before their next turn)
//! - `pub fn is_running(&self) -> bool` (a turn is in progress; the shell may show it on the tab)
//! - `pub fn agent_tasks(&self) -> Vec<AgentTask>` (subagents and background commands in
//!   progress, and those that ended a moment ago or failed, for the shell's background tasks list)
//! - `pub fn show_task(&mut self, key: u64, task_id: &str, cx)` (one of that list was clicked:
//!   opens its details in the session's card)
//! - `pub fn active_session_key(&self) -> Option<u64>` (the session whose tab is shown)
//! - `pub fn show_session(&mut self, key: u64, window, cx)` (a notification was clicked)
//! - `pub fn mark_seen(&mut self, cx)` (the shown session is in view: clear its tab's dot)
//! - `pub fn attach_paths(&mut self, paths, cx)` and `pub fn attach_captures(&mut self, captures,
//!   window, cx)` ("Add to Claude" elsewhere in the app: files of the tree, and what the browser
//!   or the terminal shows, as [`Capture`]s). Both only fill the input; the user sends.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tandom_core::api::{AgentOutcome, ClaudeSettings, Provider, SessionInfo};

/// A subagent (`Task`/`Agent` tool call) or background command (`Bash` with
/// `run_in_background`) of a panel: one that runs, ended a moment ago, or failed.
#[derive(Debug, Clone)]
pub struct AgentTask {
    /// The key of the session it is in.
    pub session: u64,
    /// The CLI's id of it, for `show_task`; `None` when the CLI does not report its tasks.
    pub task_id: Option<String>,
    /// Its own description, as given to the tool.
    pub label: String,
    /// What it is, what it does now and how it ended ("finished · background command").
    pub detail: String,
    pub started: Instant,
    /// How long it has run, or ran.
    pub took: Duration,
    /// `None` while it runs.
    pub ended: Option<AgentOutcome>,
}

/// Something another part of the app captured for the Claude input: "Add to Claude" in a
/// browser tab (a screenshot of the page, and its address, console and failed requests) and in
/// the terminal (the selection, or the latest output). It becomes an attachment of the prompt
/// being written, so the user can add more and say what to do with it before sending.
#[derive(Debug, Clone)]
pub enum Capture {
    /// A picture, sent inside the message. `media_type` is `image/png` or `image/jpeg`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only the browser panel takes one
    Image { name: String, media_type: String, data: Vec<u8> },
    /// Text, written to a file the agent reads. `name` is what the attachment is called and how
    /// its file ends ("Terminal backend.log", "Page localhost-5173.md").
    Text { name: String, text: String },
}

/// What a panel needs to know about its ticket.
#[derive(Debug, Clone)]
pub struct PanelContext {
    /// What the ticket is called.
    pub ticket_name: String,
    /// The ticket folder: the CLI's working directory.
    pub ticket_dir: PathBuf,
    /// Every repo checkout of the ticket (passed as `--add-dir`), including attached main clones.
    pub add_dirs: Vec<PathBuf>,
    /// Repo names in the same order as `add_dirs`, for labels ("backend", "frontend").
    pub repo_names: Vec<String>,
    /// The workspace accent colour.
    pub accent: crate::theme::Tone,
    /// Saved sessions of this ticket and which one is shown.
    pub sessions: Vec<SessionInfo>,
    pub active_session: Option<usize>,
    pub settings: ClaudeSettings,
    /// Instructions added to every session of this ticket's workspace, on top of
    /// [`ClaudeSettings::general_instructions`]; empty when the workspace has none (or this is a
    /// plain folder, which has no workspace of its own).
    pub project_instructions: String,
    /// [`tandom_core::api::AppState::key`] of the workspace's root: which helpers are off is kept under it.
    pub workspace_key: String,
    /// This is Chats (`shell/chats.rs`): questions without a project.
    pub chat: bool,
    /// Where the user's projects are; only Chats looks there.
    pub projects_dir: PathBuf,
}

/// What the panel tells the shell.
#[derive(Debug, Clone)]
pub enum ClaudePanelEvent {
    /// The session list, a title, a session id or the active session changed: save it.
    SessionsChanged {
        sessions: Vec<SessionInfo>,
        active: Option<usize>,
    },
    /// "Always allow" was clicked: keep these rules for the workspace ([`tandom_core::rules`]).
    AlwaysAllow { workspace: String, rules: Vec<String> },
    /// Another microphone was chosen for dictating; `None` is the one the Mac uses. Saved with the settings.
    #[cfg(target_os = "macos")]
    Microphone(Option<String>),
    /// Settings, at Dictation.
    #[cfg(target_os = "macos")]
    DictationSettings,
    /// Claude finished a turn that used tools: files and git state may have changed, refresh them.
    FilesTouched,
    /// A turn ended (answer complete, error, or stopped by the user). The shell uses it for the
    /// sound, the notification card, the dot on the workspace badge and the desktop notification.
    /// `session` is the key of the session (see [`ClaudePanel::active_session_key`]); `seconds`
    /// is how long the turn took; `stopped` is true when the user pressed Stop. `attention` says
    /// why Claude cannot continue without the user (a tool was denied for lack of permission, or
    /// the CLI needs a login), in one short line. `provider` is the session's (Claude or Codex),
    /// for the texts that name it. `tasks_running`: subagents or background commands of the turn
    /// run on, and Claude goes on by itself when they end, or the next queued prompt is sent at
    /// once; the shell stays quiet and another `TurnFinished` follows once all of it is done.
    ///
    /// [`ClaudePanel::active_session_key`]: crate::claude_panel::ClaudePanel::active_session_key
    TurnFinished {
        session: u64,
        session_title: String,
        provider: Provider,
        ok: bool,
        stopped: bool,
        seconds: u64,
        attention: Option<String>,
        tasks_running: bool,
    },
    /// A tool call is waiting, mid-turn, for the user to allow or deny it (the card above the
    /// input asks). The shell notifies as it does for a turn that needs the user — the sticky
    /// card and the desktop notification — so it is noticed when the session is not in view.
    /// `session` is the session's key; `summary` is the one-line action ("Run npm install",
    /// "Edit src/foo.rs"); `provider` names the agent in the texts.
    NeedsPermission {
        session: u64,
        session_title: String,
        provider: Provider,
        summary: String,
    },
    /// Claude asks the user something, mid-turn, and waits for the answer (the questions card
    /// above the input). The shell notifies as for [`Self::NeedsPermission`]; `question` is the
    /// first question.
    AsksQuestion {
        session: u64,
        session_title: String,
        provider: Provider,
        question: String,
    },
    /// Claude started a dev server (its output or Claude's answer named its local address):
    /// show it in a browser tab of the ticket, unless one already shows that server.
    OpenServer(String),
    /// A web link in Claude's answer was clicked, or a command Claude ran opened a web page
    /// (`open https://..`, see `tandom_core::browser_shim`): open it in a new browser tab.
    OpenLink(String),
    /// The hide button in the panel's header: collapse the panel (the title bar reopens it).
    Hide,
    /// Chats: larger, or small again.
    Enlarge,
    /// A file in the Changes card under an answer was clicked: show its local changes (the
    /// full path of a file Claude changed in one of the ticket's repos).
    ShowChange(PathBuf),
    /// Files are about to be put back (Undo in the Changes card): save what is typed in the
    /// editor tabs first. `FilesTouched` follows when it is done.
    SaveFiles,
    /// Commit… in the Changes card: show the Commit view.
    ShowCommit,
    /// A file name was clicked (a tool row, or a link to a file in Claude's answer): open the
    /// file (full path) in an editor tab, with the cursor on `line` (1-based) when given.
    OpenFile { path: PathBuf, line: Option<usize> },
    /// Install or Sign in was clicked beside an agent in the agent picker: run `command` in a
    /// terminal tab called `title`.
    RunInTerminal { title: String, command: String },
}
