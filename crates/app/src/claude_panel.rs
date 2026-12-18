//! The Claude panel: several conversations per ticket, each with its own CLI session (Claude
//! Code or Codex, chosen per session in the model picker), a streamed
//! conversation view, an input with attachments, model (with the effort under it) and permission pickers per
//! session, and history. The Claude settings live in the app's Settings dialog (`settings_dialog.rs`).
//!
//! The shell creates one [`ClaudePanel`] per open ticket and listens to its
//! [`ClaudePanelEvent`]s; see `claude_contract.rs`. Everything that blocks (starting the CLI,
//! reading attachments and history) runs on the background executor.
//!
//! Testing hook: when the environment variable `WS_CLAUDE_CLI` holds a path, that program is run
//! instead of the `claude` on the PATH (`scripts/fake-claude.sh` is a scripted stand-in);
//! `WS_CODEX_CLI` does the same for `codex`.

#[path = "claude_panel/agents.rs"]
mod agents;
#[path = "claude_panel/logic.rs"]
pub(crate) mod logic;
#[path = "claude_panel/motion.rs"]
pub(crate) mod motion;
#[path = "claude_panel/questions.rs"]
mod questions;
#[path = "claude_panel/tokens.rs"]
mod tokens;

#[allow(unused_imports)] // for the shell, which decides about the sound at the end of a turn
pub use logic::sound_for_turn;
#[allow(unused_imports)] // for the shell: `cx.set_global(claude_panel::ReduceMotion(true))`
pub use motion::ReduceMotion;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::base::{SelectableText, Side};
use gpui_kit::component::{
    h_flex,
    input::{self, InputEvent, Textarea, TextareaState},
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    scroll::ScrollableElement as _,
    text::{TextView, TextViewState},
    tooltip::Tooltip,
    v_flex, ActiveTheme as _, Icon, IconName, Selectable, Sizable as _, WindowExt as _,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use tandom_core::api::{
    self, AgentOutcome, ClaudeEvent, ClaudeOptions, ClaudeSession, ClaudeSettings, ModelChoice, PastSession, Provider, RateWindow,
    SessionInfo, TranscriptItem,
};
use tandom_core::{dev_server, weblinks};

use crate::theme::px;
use crate::claude_contract::{AgentTask, ClaudePanelEvent, PanelContext};
use crate::image_view::ImageView;
use crate::{assets, file_icons, theme, ui};
use logic::{ToolKind, ToolLine, NEW_SESSION_TITLE};
use tokens::*;

/// The placeholder of a session's input.
fn input_placeholder(provider: Provider) -> String {
    format!("Ask {}. Paste or drop files and images here", provider.name())
}

/// The paperclip of the Attach button. Drawn as an image, so that the panel needs no entry in
/// the shell's icon assets; the stroke colour is `TEXT_SOFT`.
const PAPERCLIP_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="52" height="52" viewBox="0 0 16 16" fill="none" stroke="#b4b8bf" stroke-width="1.4" stroke-linecap="round"><path d="M13 7.5l-5 5a3 3 0 01-4.2-4.2l5.5-5.5a2 2 0 012.8 2.8L6.7 11a1 1 0 01-1.4-1.4l4.5-4.5"/></svg>"##;

/// The shield of the permissions button (Lucide "shield"), in `TEXT_SOFT`, and with an
/// exclamation mark in `theme::RED_TEXT` for "Full access".
const SHIELD_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="52" height="52" viewBox="0 0 24 24" fill="none" stroke="#b4b8bf" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/></svg>"##;
const SHIELD_WARNING_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="52" height="52" viewBox="0 0 24 24" fill="none" stroke="#f08a80" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/><path d="M12 8v4"/><path d="M12 16h.01"/></svg>"##;

/// What every Claude panel knows about the account and the models, whichever session told it:
/// the latest usage limits and the context window of each model. A global, so that a panel
/// opened later (or another ticket's) shows them before its own first turn.
#[derive(Default)]
struct ClaudeUsage {
    /// The latest of each limit, shortest window first.
    limits: Vec<RateWindow>,
    /// When `limits` was last heard of, in Unix seconds.
    limits_at: u64,
    /// Full model id to how many tokens fit in its context.
    windows: Vec<(String, u64)>,
}

impl Global for ClaudeUsage {}

/// How full a conversation's context was after Claude's latest message.
#[derive(Clone)]
struct ContextFill {
    /// The full id of the model that sent it.
    model: Option<String>,
    tokens: u64,
}

/// One thing shown in a conversation.
enum Item {
    User {
        text: SharedString,
        attachments: Vec<SharedString>,
    },
    /// A text block of the answer, rendered as Markdown. The entity is updated while it streams.
    Assistant(Entity<TextViewState>),
    /// Consecutive tool calls, shown as one group that folds open.
    Tools(ToolGroup),
    Error(SharedString),
    /// A quiet line: "Stopped", "Resumed", denied tools.
    Note(SharedString),
    /// The end of a turn: how long it took and the tokens it cost.
    Summary { took: Duration, input: u64, output: u64 },
    /// The files a turn changed, under its answer: each opens its diff, Commit… the Commit view.
    Changes(Vec<logic::ChangedFile>),
}

/// A run of tool calls with no text in between. Two or more fold behind one header line that
/// says what runs now, how long the run took and what it cost; a click opens it.
struct ToolGroup {
    rows: Vec<ToolRow>,
    started: Instant,
    /// How long the run took, once text or the end of the turn closed it; `None` while open.
    /// `Duration::ZERO` for a run from an earlier session's history: its time is not known.
    took: Option<Duration>,
    /// The tokens of the messages that asked for these calls.
    input: u64,
    output: u64,
    /// The user clicked the header: `Some(open)`. `None` is closed. A call waiting for Allow or
    /// Deny opens it regardless.
    open: Option<bool>,
}

impl ToolGroup {
    fn new(row: ToolRow) -> Self {
        ToolGroup { rows: vec![row], started: Instant::now(), took: None, input: 0, output: 0, open: None }
    }

    fn running(&self) -> bool {
        self.rows.iter().any(|row| row.ok.is_none())
    }

    /// Folded unless the user clicked the header: it does not open and shut by itself as calls
    /// come and go (the header says it runs, and what). A call waiting for Allow or Deny opens it.
    fn is_open(&self) -> bool {
        self.rows.iter().any(|row| row.pending_permission.is_some()) || self.open.unwrap_or(false)
    }

    /// How long it ran, or has been running.
    fn elapsed(&self) -> Duration {
        self.took.unwrap_or_else(|| self.started.elapsed())
    }
}

/// Adds `row` to the run of calls at the end of `items`, or starts a run.
fn push_tool_row(items: &mut Vec<Item>, row: ToolRow) {
    match items.last_mut() {
        Some(Item::Tools(group)) if group.took.is_none() => group.rows.push(row),
        _ => items.push(Item::Tools(ToolGroup::new(row))),
    }
}

/// A live call: one of a subagent goes with the run that holds the call that started it, even
/// when that run closed (text came, or the turn ended while the subagent works on in the
/// background); any other call goes as [`push_tool_row`] puts it.
fn push_call_row(items: &mut Vec<Item>, row: ToolRow) {
    let holder = row.parent.as_deref().and_then(|parent| {
        items.iter_mut().rev().find_map(|item| match item {
            Item::Tools(group) if group.rows.iter().any(|r| r.id.as_deref() == Some(parent)) => Some(group),
            _ => None,
        })
    });
    match holder {
        Some(group) => group.rows.push(row),
        None => push_tool_row(items, row),
    }
}

/// Text came, or the turn ended: the run of calls that was open has taken its time.
fn close_tool_group(items: &mut [Item]) {
    if let Some(Item::Tools(group)) = items.iter_mut().rev().find(|item| matches!(item, Item::Tools(_))) {
        if group.took.is_none() {
            group.took = Some(group.started.elapsed());
        }
    }
}

struct ToolRow {
    /// The CLI's name of the tool ("Bash"), to match it with the tools a turn was denied.
    name: String,
    line: ToolLine,
    /// `None` while it runs.
    ok: Option<bool>,
    /// It did not run because the permissions did not allow it, with nobody ever asked (a hard
    /// rule denied it, or it timed out unanswered). Distinct from `declined`: the user never saw
    /// this one.
    denied: bool,
    /// Claude asked whether it may run this; waiting for the user to click Allow or Deny.
    pending_permission: Option<PendingPermission>,
    /// The user clicked Deny on this call's permission prompt, or skipped its questions.
    declined: bool,
    /// Its questions wait for the user (the session's [`questions::Asking`]).
    asking: bool,
    /// Why it failed, one line, when `ok` is `Some(false)` and the CLI said why (not a permission
    /// denial, shown instead by `denied`/`declined`); `None` otherwise.
    fail_reason: Option<String>,
    /// When the call started; only meaningful while `ok` is `None`.
    started: Instant,
    /// Its result shows what a command printed, so a server it announces counts.
    shows_output: bool,
    /// The CLI's id of the call, which its result names; `None` for Codex and the history.
    id: Option<String>,
    /// The id of the `Agent`/`Task` call whose subagent made this call; `None` for the
    /// conversation's own calls.
    parent: Option<String>,
}

/// A tool call waiting for the user to allow or deny it ([`ClaudeEvent::PermissionRequest`]),
/// kept on its [`ToolRow`] until answered.
struct PendingPermission {
    request_id: String,
    input: serde_json::Value,
}

/// An attachment waiting in the input box.
#[derive(Clone)]
struct Pending {
    name: SharedString,
    attachment: api::Attachment,
    /// The picture, for the chip of an image.
    thumbnail: Option<Arc<Image>>,
    is_dir: bool,
}

/// A prompt sent while a turn ran. It waits above the input and goes out by itself when the
/// turn ends well; until then it can be edited, removed, or sent at once (which stops the turn).
struct Queued {
    /// Stable for the life of the panel; used in element ids.
    id: u64,
    /// What will be sent. The input below only differs from it while it is being edited.
    text: String,
    attachments: Vec<Pending>,
    input: Entity<TextareaState>,
    /// Being edited: it is not sent, and a turn that ends waits for it while it is first.
    editing: bool,
    _input_events: Subscription,
}

/// What the dot on a session tab says about a turn that ended while the tab was not in view.
/// Cleared when the session is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    /// Claude finished: green.
    Done,
    /// Claude cannot go on without the user (denied tool, login): amber.
    Attention,
    /// The turn ended with an error: red.
    Error,
}

/// One conversation: a session tab.
struct Session {
    /// Stable for the life of the panel; used in element ids.
    key: u64,
    info: SessionInfo,
    items: Vec<Item>,
    input: Entity<TextareaState>,
    attachments: Vec<Pending>,
    /// The CLI process of this conversation; started on the first send.
    claude: Option<Arc<ClaudeSession>>,
    /// The settings changed since `claude` was started: start a new process before the next turn.
    stale: bool,
    /// Reads the events of `claude`. Replaced (and so cancelled) with it.
    events: Option<Task<()>>,
    running: bool,
    /// Counts sends; tells a late answer of an earlier start apart.
    turn: u64,
    turn_started: Option<Instant>,
    /// The last turn ended while subagents or background commands it started ran on: the shell
    /// was told to stay quiet. When they have all ended and the turn the CLI then runs on its
    /// own is done, the shell is told the session finished (the sound and the notification).
    /// When the user's turn started.
    quiet_since: Option<Instant>,
    /// The tokens the running turn cost so far (input, output).
    turn_tokens: (u64, u64),
    /// The usage last heard for each message of the running turn, by message id: a later line
    /// of the same message replaces it.
    message_tokens: HashMap<String, (u64, u64)>,
    /// Where in `items` the running turn starts (its user message).
    turn_first_item: usize,
    /// The model the running turn was sent with; `None` is the CLI's default.
    sent_model: Option<String>,
    /// The permission mode the running turn was sent with.
    sent_mode: String,
    /// What the running turn was started with, until the CLI has taken it: put back into the
    /// input when the CLI could not be started.
    unsent: Option<(String, Vec<Pending>)>,
    /// Prompts sent while a turn ran, first sent first.
    queue: Vec<Queued>,
    /// The last turn was stopped or failed: the queue waits until a prompt is sent by hand (or
    /// "Send now" is clicked) and that turn ends well.
    queue_paused: bool,
    /// "Send now" was clicked on a queued prompt: it goes out as soon as the turn has stopped.
    send_next: bool,
    /// The queue's list, which scrolls once it is long.
    queue_scroll: ScrollHandle,
    /// Why Claude cannot go on without the user (the CLI is not logged in); told to the shell
    /// when the turn ends.
    attention: Option<String>,
    used_tools: bool,
    /// The running turn ran a command that starts a dev server: a local address in Claude's
    /// answer is that server.
    server_command: bool,
    /// The dev servers the running turn opened in a browser tab, so each opens once.
    servers_opened: Vec<String>,
    stop_requested: bool,
    /// The dot on the tab for a turn that ended unseen.
    mark: Option<Mark>,
    /// The text block that is being streamed.
    streaming: Option<Entity<TextViewState>>,
    /// How full the context is; `None` until Claude answered in this window.
    context: Option<ContextFill>,
    scroll: ScrollHandle,
    /// Keep the end of the conversation in view.
    follow: bool,
    /// The user used the wheel: work out in the next render whether the end is still in view.
    check_follow: bool,
    /// A session that came from the saved state or the history and whose earlier messages were
    /// not looked up yet.
    needs_transcript: bool,
    /// Its subagents, for the card at the bottom right of the conversation.
    agents: agents::Agents,
    /// Questions Claude waits on, for the card above the input.
    asking: Option<questions::Asking>,
    _input_events: Subscription,
}

pub struct ClaudePanel {
    ctx: PanelContext,
    settings: ClaudeSettings,
    sessions: Vec<Session>,
    active: usize,
    next_key: u64,
    /// The CLI to run instead of the one on the PATH (`WS_CLAUDE_CLI`).
    program: Option<PathBuf>,
    /// The same for Codex (`WS_CODEX_CLI`).
    codex_program: Option<PathBuf>,
    /// Every agent's models (some, like Codex's, read from a file of its CLI): read off the UI
    /// thread when the panel opens and each time the model picker opens.
    agent_models: Vec<(Provider, Vec<ModelChoice>)>,
    history: Vec<PastSession>,
    history_loaded: bool,
    /// The history is being read for the starters of an empty session.
    history_loading: bool,
    history_open: bool,
    /// Whether the pointer is over the panel: the hide button fades in while it is.
    hovered: bool,
    /// The model popover, which also holds the effort.
    model_open: bool,
    /// The provider dropdown is open.
    provider_open: bool,
    permission_open: bool,
    /// The popover with the context and the usage limits.
    usage_open: bool,
    /// The picture of a tool row that was clicked, shown over the panel until closed.
    image_preview: Option<Entity<ImageView>>,
    /// Counts popovers opened, so that each plays its enter animation.
    opened: u64,
    /// A line above the input: why something was not attached.
    notice: Option<SharedString>,
    pasted_images: usize,
    paperclip: Arc<Image>,
    shield: Arc<Image>,
    shield_warning: Arc<Image>,
    tabs_scroll: ScrollHandle,
    /// The session whose tab was last scrolled into view.
    tabs_scrolled_to: Option<u64>,
    /// How wide the row under the input was in the last frame; picks how much the pickers say.
    composer_width: Rc<Cell<Pixels>>,
    /// Agentic mode: the shell gives the panel the whole content area instead of a narrow
    /// sidebar. It drops its own card (background, rounding) so it blends with the app behind it,
    /// and centres the conversation and input in a readable column, like a regular chat screen.
    wide: bool,
    /// The ticket has a git repo (a plain folder may not): only then is there a branch to review.
    has_git: bool,
    /// A task redraws the panel every second while a turn runs, so that its clocks move.
    ticking: bool,
    /// The subagents card was folded down to its header.
    agents_folded: bool,
}

impl EventEmitter<ClaudePanelEvent> for ClaudePanel {}

/// The panel goes when its ticket or workspace is closed. Dropping a CLI session stops its
/// process and waits for it (up to seconds): that happens on a thread of its own, not the UI's.
impl Drop for ClaudePanel {
    fn drop(&mut self) {
        let live: Vec<Arc<ClaudeSession>> = self.sessions.iter_mut().filter_map(|session| session.claude.take()).collect();
        if !live.is_empty() {
            let _ = std::thread::Builder::new().name("claude-shutdown".into()).spawn(move || drop(live));
        }
    }
}

impl ClaudePanel {
    pub fn new(ctx: PanelContext, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panel = ClaudePanel {
            settings: ctx.settings.clone(),
            sessions: Vec::new(),
            active: 0,
            next_key: 0,
            program: std::env::var_os("WS_CLAUDE_CLI").filter(|path| !path.is_empty()).map(PathBuf::from),
            codex_program: std::env::var_os("WS_CODEX_CLI").filter(|path| !path.is_empty()).map(PathBuf::from),
            agent_models: Vec::new(),
            history: Vec::new(),
            history_loaded: false,
            history_loading: false,
            history_open: false,
            hovered: false,
            model_open: false,
            provider_open: false,
            permission_open: false,
            usage_open: false,
            image_preview: None,
            opened: 0,
            notice: None,
            pasted_images: 0,
            paperclip: Arc::new(Image::from_bytes(ImageFormat::Svg, PAPERCLIP_SVG.to_vec())),
            shield: Arc::new(Image::from_bytes(ImageFormat::Svg, SHIELD_SVG.to_vec())),
            shield_warning: Arc::new(Image::from_bytes(ImageFormat::Svg, SHIELD_WARNING_SVG.to_vec())),
            tabs_scroll: ScrollHandle::new(),
            tabs_scrolled_to: None,
            composer_width: Rc::new(Cell::new(px(0.))),
            wide: false,
            has_git: true,
            ticking: false,
            agents_folded: false,
            ctx,
        };
        for info in panel.ctx.sessions.clone() {
            let session = panel.make_session(info, window, cx);
            panel.sessions.push(session);
        }
        if panel.sessions.is_empty() {
            let info = panel.new_info();
            let session = panel.make_session(info, window, cx);
            panel.sessions.push(session);
        }
        panel.active = panel.ctx.active_session.filter(|ix| *ix < panel.sessions.len()).unwrap_or(0);
        panel.load_transcript_of_active(cx);
        panel.refresh_models(cx);
        panel
    }

    /// Reads every agent's model list again, off the UI thread.
    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let models = cx
                .background_spawn(async move {
                    Provider::ALL.into_iter().map(|p| (p, api::models_for(p))).collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                if this.agent_models != models {
                    this.agent_models = models;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The models offered for `provider`; only "Default" until they were read.
    fn models(&self, provider: Provider) -> Vec<ModelChoice> {
        self.agent_models
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, models)| models.clone())
            .unwrap_or_else(|| vec![ModelChoice { id: None, label: "Default".to_string() }])
    }

    /// The provider of the session that is shown.
    fn active_provider(&self) -> Provider {
        self.sessions.get(self.active).map(|session| session.info.provider).unwrap_or(self.settings.provider)
    }

    /// The shell calls this on every other open panel when one panel changed the settings.
    pub fn set_settings(&mut self, settings: ClaudeSettings, cx: &mut Context<Self>) {
        self.apply_settings(settings);
        cx.notify();
    }

    /// The workspace's project instructions changed; new sessions pick them up at once (an
    /// already-running session keeps whatever it was started with).
    pub fn set_project_instructions(&mut self, text: String, cx: &mut Context<Self>) {
        self.ctx.project_instructions = text;
        cx.notify();
    }

    /// The shell calls this every render with whether agentic mode is on, so the panel always
    /// matches regardless of when the mode was toggled or the ticket switched.
    pub fn set_has_git(&mut self, has_git: bool, cx: &mut Context<Self>) {
        if self.has_git != has_git {
            self.has_git = has_git;
            cx.notify();
        }
    }

    pub fn set_wide(&mut self, wide: bool, cx: &mut Context<Self>) {
        if self.wide != wide {
            self.wide = wide;
            cx.notify();
        }
    }

    /// A turn is in progress in one of the sessions.
    pub fn is_running(&self) -> bool {
        self.sessions.iter().any(|session| session.running)
    }

    /// The key of the session whose tab is shown.
    #[allow(dead_code)] // for the shell; claude_demo has no use for it
    pub fn active_session_key(&self) -> Option<u64> {
        self.sessions.get(self.active).map(|session| session.key)
    }

    /// Shows the session with this key (a notification about it was clicked). False when it was
    /// closed since.
    #[allow(dead_code)] // for the shell; claude_demo has no use for it
    pub fn show_session(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return false;
        };
        self.history_open = false;
        self.select(ix, window, cx);
        true
    }

    /// The shown session is in view (the shell shows this panel in the active window): its tab
    /// loses its dot.
    #[allow(dead_code)] // for the shell; claude_demo has no use for it
    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get_mut(self.active).filter(|session| session.mark.is_some()) {
            session.mark = None;
            cx.notify();
        }
    }

    /// Subagents and background commands still running, over every session of this ticket.
    pub fn running_agent_tasks(&self) -> Vec<AgentTask> {
        self.sessions
            .iter()
            .flat_map(|session| -> Vec<AgentTask> {
                let run = |run: &agents::AgentRun| AgentTask { label: run.description.to_string(), started: run.started };
                if session.agents.reported {
                    session.agents.running().map(run).collect()
                } else {
                    let rows = Self::agent_rows(session).map(|row| AgentTask { label: row.line.detail.clone(), started: row.started });
                    rows.chain(session.agents.commands().filter(|c| c.ended.is_none()).map(run)).collect()
                }
            })
            .collect()
    }

    /// The `Agent`/`Task` tool rows of `session` that have no result yet: its subagents, for a
    /// CLI that does not report them as tasks (see the `agents` module).
    fn agent_rows(session: &Session) -> impl Iterator<Item = &ToolRow> {
        session
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Tools(group) => Some(group.rows.iter()),
                _ => None,
            })
            .flatten()
            .filter(|row| row.ok.is_none() && row.line.verb == "Agent")
    }

    /// What the subagents card of `session` lists.
    fn agent_card_rows(session: &Session) -> Vec<agents::CardRow> {
        if session.agents.reported {
            return session.agents.runs.iter().map(agents::CardRow::of).collect();
        }
        Self::agent_rows(session)
            .map(|row| agents::CardRow {
                description: row.line.detail.clone().into(),
                kind: None,
                background: false,
                shell: false,
                activity: None,
                took: row.started.elapsed(),
                tool_uses: 0,
                ended: None,
            })
            .chain(session.agents.commands().map(agents::CardRow::of))
            .collect()
    }

    /// Adds files (or folders) to the input of the session that is shown, as the Attach button
    /// and a drop do. For the shell, e.g. "Add to Claude" on a file in the tree.
    pub fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(key) = self.sessions.get(self.active).map(|session| session.key) else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        self.notice = None;
        cx.spawn(async move |this, cx| {
            // Reading an image is disk work.
            let loaded = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let name = file_name(&path);
                            if path.is_dir() {
                                return (name, Ok((api::Attachment::File(path), true)));
                            }
                            (name, api::attachment_from_path(&path).map(|attachment| (attachment, false)))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                let mut errors = Vec::new();
                for (name, result) in loaded {
                    match result {
                        Ok((attachment, is_dir)) => this.add_attachment(key, name, attachment, is_dir),
                        Err(message) => errors.push(message),
                    }
                }
                if !errors.is_empty() {
                    this.notice = Some(errors.join("  ").into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // -- sessions ------------------------------------------------------------------------------

    fn make_session(&mut self, info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) -> Session {
        let key = self.next_key;
        self.next_key += 1;
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(input_placeholder(info.provider))
                .auto_grow(3, 10)
                .submit_on_enter(true)
        });
        let input_events = cx.subscribe_in(&input, window, move |this, _input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.send(key, window, cx);
            }
        });
        Session {
            key,
            needs_transcript: info.id.is_some(),
            agents: agents::Agents::default(),
            asking: None,
            info,
            items: Vec::new(),
            input,
            attachments: Vec::new(),
            claude: None,
            stale: false,
            events: None,
            running: false,
            turn: 0,
            turn_started: None,
            quiet_since: None,
            turn_tokens: (0, 0),
            message_tokens: HashMap::new(),
            turn_first_item: 0,
            sent_model: None,
            sent_mode: String::new(),
            unsent: None,
            queue: Vec::new(),
            queue_paused: false,
            send_next: false,
            queue_scroll: ScrollHandle::new(),
            attention: None,
            used_tools: false,
            server_command: false,
            servers_opened: Vec::new(),
            stop_requested: false,
            mark: None,
            streaming: None,
            context: None,
            scroll: ScrollHandle::new(),
            follow: true,
            check_follow: false,
            _input_events: input_events,
        }
    }

    /// What a new conversation starts with: the default model and effort of the settings (the
    /// permission mode follows the settings until it is chosen for the session) and, for the
    /// model button, what the CLI's own default was the last time a session of this ticket
    /// heard of it (the session shown first, then any other).
    fn new_info(&self) -> SessionInfo {
        self.new_info_for(self.settings.provider)
    }

    /// [`ClaudePanel::new_info`] for a session of `provider`.
    fn new_info_for(&self, provider: Provider) -> SessionInfo {
        let known = |session: &Session| {
            (session.info.provider == provider).then(|| session.info.resolved_model.clone()).flatten()
        };
        let resolved_model =
            self.sessions.get(self.active).and_then(known).or_else(|| self.sessions.iter().rev().find_map(known));
        SessionInfo {
            provider,
            model: self.settings.default_model_for(provider),
            effort: self.settings.default_effort_for(provider),
            resolved_model,
            ..Default::default()
        }
    }

    fn session_mut(&mut self, key: u64) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|session| session.key == key)
    }

    fn emit_sessions(&self, cx: &mut Context<Self>) {
        cx.emit(ClaudePanelEvent::SessionsChanged {
            sessions: self.sessions.iter().map(|session| session.info.clone()).collect(),
            active: Some(self.active),
        });
    }

    fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.new_info();
        let session = self.make_session(info, window, cx);
        self.sessions.push(session);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.sessions.len() {
            return;
        }
        self.active = ix;
        self.notice = None;
        self.sessions[ix].mark = None;
        self.sessions[ix].input.update(cx, |input, cx| input.focus(window, cx));
        self.load_transcript_of_active(cx);
        self.emit_sessions(cx);
        cx.notify();
    }

    /// Opens a conversation from Claude Code's history as a tab, or shows its tab when it is open.
    fn open_past(&mut self, past: PastSession, window: &mut Window, cx: &mut Context<Self>) {
        self.history_open = false;
        if let Some(ix) = self.sessions.iter().position(|s| s.info.id.as_deref() == Some(past.id.as_str())) {
            self.select(ix, window, cx);
            return;
        }
        let title = logic::title_from_prompt(&past.title, None);
        let info = SessionInfo { id: Some(past.id), title, ..self.new_info_for(past.provider) };
        let session = self.make_session(info, window, cx);
        self.sessions.push(session);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn request_close(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter().find(|session| session.key == key) else {
            return;
        };
        let queued = session.queue.len();
        if !session.running && queued == 0 {
            self.close(key, window, cx);
            return;
        }
        let title = tab_title(&session.info);
        let name = session.info.provider.name();
        let prompts = if queued == 1 { "1 queued prompt".to_string() } else { format!("{queued} queued prompts") };
        let (description, ok) = match (session.running, queued) {
            (true, 0) => (format!("{name} is still working in \"{title}\". Closing the session stops it."), "Stop and close"),
            (true, _) => (
                format!("{name} is still working in \"{title}\". Closing the session stops it and drops the {prompts}."),
                "Stop and close",
            ),
            (false, _) => (format!("\"{title}\" has {prompts} that were not sent. Closing the session drops them."), "Close"),
        };
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title("Close this session?")
                .description(description.clone())
                .ok_text(ok)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| this.close(key, window, cx)).ok();
                    true
                })
        });
    }

    fn close(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        let closed = self.sessions.remove(ix);
        // Stopping a process can take a moment: not on the UI thread.
        cx.background_spawn(async move { drop(closed.claude) }).detach();
        if self.sessions.is_empty() {
            let mut info = self.new_info();
            if info.provider == closed.info.provider {
                info.resolved_model = closed.info.resolved_model.clone();
            }
            let session = self.make_session(info, window, cx);
            self.sessions.push(session);
        }
        let next = if ix < self.active || self.active >= self.sessions.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.select(next.min(self.sessions.len() - 1), window, cx);
    }

    /// Shows the picture of a clicked tool row over the panel, in the same viewer as a picture's
    /// tab, with the keys going to it.
    fn show_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ImageView::new(path, window, cx).compact());
        view.read(cx).focus_handle().focus(window, cx);
        self.image_preview = Some(view);
        self.opened += 1;
        cx.notify();
    }

    fn close_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_preview.take().is_some() {
            if let Some(session) = self.sessions.get(self.active) {
                session.input.update(cx, |input, cx| input.focus(window, cx));
            }
            cx.notify();
        }
    }

    /// The picture a tool row was clicked for, over the panel: its name and close above the
    /// viewer (zoom, move, open in the system's app). Escape closes it too.
    fn render_image_preview(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let view = self.image_preview.clone()?;
        let path = view.read(cx).path().to_path_buf();
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        let header = h_flex()
            .flex_none()
            .gap_1()
            .px(px(10.))
            .pt(px(6.))
            .child(div().flex_1().min_w_0().truncate().font_family(cx.theme().mono_font_family.clone()).child(name))
            .child(
                ghost("claude-image-close", control_size(), false, window, cx)
                    .child(Icon::new(IconName::Close).small())
                    .tooltip(tip("Close (Esc)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_image(window, cx);
                    })),
            );
        let surface = v_flex()
            .id("claude-image-preview")
            .test_support()
            .absolute()
            .inset_0()
            .gap(px(4.))
            .bg(theme::panel())
            // The conversation underneath gets no clicks while this is shown.
            .occlude()
            .child(header)
            .child(div().flex_1().min_h_0().child(view));
        Some(ui::fade_in(SharedString::from(format!("claude-image-in-{}", self.opened)), div().absolute().inset_0().child(surface)))
    }

    /// Shows what was said earlier in a restored session, when Claude Code's history has it.
    fn load_transcript_of_active(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get_mut(self.active) else {
            return;
        };
        let Some(id) = session.info.id.clone().filter(|_| session.needs_transcript) else {
            return;
        };
        session.needs_transcript = false;
        let key = session.key;
        let provider = session.info.provider;
        let cwd = self.ctx.ticket_dir.clone();
        cx.spawn(async move |this, cx| {
            let transcript = cx.background_spawn(async move { api::load_past_transcript(provider, &cwd, &id) }).await;
            this.update(cx, |this, cx| {
                let roots = this.roots();
                let Some(session) = this.session_mut(key) else {
                    return;
                };
                let note = if transcript.is_empty() {
                    "Resumed session. Earlier messages are not shown.".to_string()
                } else {
                    format!("Resumed session. Earlier messages come from {}'s history.", provider.cli_name())
                };
                let mut earlier = Vec::new();
                for item in transcript {
                    match item {
                        TranscriptItem::User(text) => {
                            earlier.push(Item::User { text: text.into(), attachments: Vec::new() })
                        }
                        TranscriptItem::Assistant(text) => {
                            earlier.push(Item::Assistant(cx.new(|cx| TextViewState::markdown(&weblinks::linkify_markdown(&text), cx))))
                        }
                        TranscriptItem::Tool { name, summary, ok } => {
                            let line = logic::tool_line(&name, &summary, &roots);
                            let row = ToolRow {
                                name,
                                line,
                                ok: Some(ok),
                                denied: false,
                                pending_permission: None,
                                declined: false,
                                asking: false,
                                fail_reason: None,
                                started: Instant::now(),
                                shows_output: false,
                                id: None,
                                parent: None,
                            };
                            push_tool_row(&mut earlier, row);
                        }
                    }
                }
                // a run from the history took a time that is not known
                for item in &mut earlier {
                    if let Item::Tools(group) = item {
                        group.took = Some(Duration::ZERO);
                    }
                }
                earlier.push(Item::Note(note.into()));
                // anything said since the session was opened stays after the earlier messages
                earlier.append(&mut session.items);
                session.items = earlier;
                session.follow = true;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The folders tool paths are shown relative to: each repo with its name, then the ticket.
    fn roots(&self) -> Vec<(PathBuf, String)> {
        let mut roots: Vec<(PathBuf, String)> = self
            .ctx
            .add_dirs
            .iter()
            .enumerate()
            .map(|(ix, dir)| {
                (dir.clone(), self.ctx.repo_names.get(ix).cloned().unwrap_or_else(|| file_name(dir).to_string()))
            })
            .collect();
        roots.push((self.ctx.ticket_dir.clone(), String::new()));
        roots
    }

    // -- sending -------------------------------------------------------------------------------

    fn options_for(&self, info: &SessionInfo) -> ClaudeOptions {
        let parts: Vec<&str> =
            [self.settings.general_instructions.trim(), self.ctx.project_instructions.trim()].into_iter().filter(|s| !s.is_empty()).collect();
        ClaudeOptions {
            provider: info.provider,
            model: info.model.clone(),
            effort: info.effort.clone(),
            resume: info.id.clone(),
            add_dirs: self.ctx.add_dirs.clone(),
            permission_mode: Some(self.mode_of(info).to_string()),
            connection: self.settings.connection,
            program: match info.provider {
                Provider::Claude => self.program.clone(),
                Provider::Codex => self.codex_program.clone(),
            },
            system_prompt_addition: (!parts.is_empty()).then(|| parts.join("\n\n")),
            mcp_servers: self.settings.mcp_servers.iter().filter(|s| s.enabled).cloned().collect(),
        }
    }

    /// The permission mode `info`'s session runs with.
    fn mode_of(&self, info: &SessionInfo) -> String {
        logic::session_permission_mode(info.provider, info.permission_mode.as_deref(), &self.settings)
    }

    /// Sends what is in the input of session `key`; while a turn runs it is queued instead.
    fn send(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        let text = self.sessions[ix].input.read(cx).value().trim().to_string();
        if text.is_empty() && self.sessions[ix].attachments.is_empty() {
            return;
        }
        self.notice = None;
        let session = &mut self.sessions[ix];
        session.input.update(cx, |input, cx| input.set_value("", window, cx));
        let pending = std::mem::take(&mut session.attachments);
        if session.running {
            self.enqueue(key, text, pending, window, cx);
        } else {
            self.dispatch(key, text, pending, window, cx);
        }
    }

    // -- the queue -----------------------------------------------------------------------------

    /// Puts a prompt in the queue of session `key`, sent when the running turn ends.
    fn enqueue(&mut self, key: u64, text: String, attachments: Vec<Pending>, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_key;
        self.next_key += 1;
        let input = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true).default_value(text.clone())
        });
        let input_events = cx.subscribe_in(&input, window, move |this, _input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.save_queued(key, id, window, cx);
            }
        });
        let Some(session) = self.session_mut(key) else {
            return;
        };
        session.follow = true;
        session.queue.push(Queued { id, text, attachments, input, editing: false, _input_events: input_events });
        cx.notify();
    }

    /// Opens queued prompt `id` for editing, in place.
    fn edit_queued(&mut self, key: u64, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let Some(ix) = session.queue.iter().position(|queued| queued.id == id) else {
            return;
        };
        session.queue_scroll.scroll_to_item(ix);
        let queued = &mut session.queue[ix];
        queued.editing = true;
        let text = queued.text.clone();
        let end = text.len();
        queued.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
            // typing goes on at the end
            input.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    /// Takes the edit of queued prompt `id`; emptied (and without attachments), it is removed.
    /// A turn that ended while it was edited sends it now.
    fn save_queued(&mut self, key: u64, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let Some(ix) = session.queue.iter().position(|queued| queued.id == id) else {
            return;
        };
        let queued = &mut session.queue[ix];
        let text = queued.input.read(cx).value().trim().to_string();
        if text.is_empty() && queued.attachments.is_empty() {
            session.queue.remove(ix);
        } else {
            queued.text = text;
            queued.editing = false;
        }
        let input = session.input.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.send_from_queue(key, window, cx);
        cx.notify();
    }

    /// Drops the edit of queued prompt `id`.
    fn cancel_queued_edit(&mut self, key: u64, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let main = session.input.clone();
        let Some(queued) = session.queue.iter_mut().find(|queued| queued.id == id) else {
            return;
        };
        queued.editing = false;
        main.update(cx, |input, cx| input.focus(window, cx));
        self.send_from_queue(key, window, cx);
        cx.notify();
    }

    fn remove_queued(&mut self, key: u64, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        session.queue.retain(|queued| queued.id != id);
        if session.queue.is_empty() {
            session.queue_paused = false;
            session.send_next = false;
        }
        // the one that was first may have been holding the queue up while edited
        self.send_from_queue(key, window, cx);
        cx.notify();
    }

    /// Sends queued prompt `id` now: it moves to the front, and a running turn is stopped so
    /// that it goes out as soon as the CLI has ended it.
    fn send_queued_now(&mut self, key: u64, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let Some(ix) = session.queue.iter().position(|queued| queued.id == id) else {
            return;
        };
        let mut queued = session.queue.remove(ix);
        if queued.editing {
            let text = queued.input.read(cx).value().trim().to_string();
            if text.is_empty() && queued.attachments.is_empty() {
                cx.notify();
                return;
            }
            queued.text = text;
            queued.editing = false;
        }
        session.queue.insert(0, queued);
        session.queue_paused = false;
        if session.running {
            session.send_next = true;
            self.stop(key, cx);
        } else {
            self.send_from_queue(key, window, cx);
        }
        cx.notify();
    }

    /// Sends the first queued prompt of session `key`, if no turn runs, the queue is not paused
    /// and that prompt is not being edited.
    fn send_from_queue(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let ready = session.queue.first().is_some_and(|queued| !queued.editing);
        if session.running || session.queue_paused || !ready {
            return;
        }
        let queued = session.queue.remove(0);
        self.dispatch(key, queued.text, queued.attachments, window, cx);
    }

    /// Starts a turn of session `key` with `text` and `pending`.
    fn dispatch(&mut self, key: u64, text: String, pending: Vec<Pending>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        let options = self.options_for(&self.sessions[ix].info);
        let mode = self.mode_of(&self.sessions[ix].info).to_string();
        let session = &mut self.sessions[ix];
        // a prompt sent by hand (or "Send now") lets a paused queue go on after it
        session.queue_paused = false;
        session.send_next = false;
        let names: Vec<SharedString> = pending.iter().map(|p| p.name.clone()).collect();
        let attachments: Vec<api::Attachment> = pending.iter().map(|p| p.attachment.clone()).collect();

        let mut titled = false;
        if session.info.title.is_empty() {
            session.info.title = logic::title_from_prompt(&text, names.first().map(|name| name.as_ref()));
            titled = true;
        }
        session.turn_first_item = session.items.len();
        session.items.push(Item::User { text: text.clone().into(), attachments: names });
        session.running = true;
        session.turn += 1;
        session.turn_started = Some(Instant::now());
        session.quiet_since = None;
        session.turn_tokens = (0, 0);
        session.message_tokens.clear();
        session.sent_model = session.info.model.clone();
        session.sent_mode = mode;
        session.unsent = Some((text.clone(), pending));
        session.attention = None;
        session.used_tools = false;
        session.server_command = false;
        session.servers_opened.clear();
        session.stop_requested = false;
        session.streaming = None;
        session.follow = true;
        session.needs_transcript = false;

        // A live process whose options still hold: send at once.
        let live = session.claude.clone().filter(|claude| !session.stale && !claude.has_exited());
        if let Some(claude) = live {
            match claude.send(&text, &attachments) {
                Ok(()) => session.unsent = None,
                Err(message) => self.not_sent(key, message, window, cx),
            }
        } else {
            self.start_and_send(key, options, text, attachments, window, cx);
        }
        if titled {
            // the tab got wider: keep it in view
            self.tabs_scrolled_to = None;
            self.emit_sessions(cx);
        }
        cx.notify();
    }

    /// Starts the CLI for session `key` (resuming its conversation when it has an id) and sends
    /// the prompt, off the UI thread.
    fn start_and_send(
        &mut self,
        key: u64,
        options: ClaudeOptions,
        prompt: String,
        attachments: Vec<api::Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.ctx.ticket_dir.clone();
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let old = session.claude.take();
        if old.is_some() {
            // the new process starts without the old one's subagents
            session.agents.process_gone();
        }
        session.stale = false;
        let turn = session.turn;
        let (tx, rx) = async_channel::unbounded::<ClaudeEvent>();
        session.events = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = this.update_in(cx, |this, window, cx| this.on_claude_event(key, event, window, cx));
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.spawn_in(window, async move |this, cx| {
            let started = cx
                .background_spawn(async move {
                    drop(old);
                    let claude = ClaudeSession::start(&cwd, &options, move |event| {
                        let _ = tx.send_blocking(event);
                    })?;
                    claude.send(&prompt, &attachments)?;
                    Ok::<_, String>(claude)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let Some(session) = this.session_mut(key) else {
                    return; // closed meanwhile; dropping `started` stops the process
                };
                match started {
                    Ok(claude) => {
                        if session.turn == turn {
                            session.unsent = None;
                            if session.stop_requested {
                                claude.stop();
                            }
                        }
                        session.claude = Some(Arc::new(claude));
                    }
                    Err(message) => {
                        if session.turn == turn {
                            this.not_sent(key, message, window, cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The CLI could not be started, or did not take the prompt: the turn is over before it
    /// began. The prompt and its attachments go back into the input (unless something else was
    /// typed there meanwhile, then the message stays in the conversation), so nothing is lost.
    fn not_sent(&mut self, key: u64, message: String, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let input_is_empty = session.input.read(cx).value().trim().is_empty() && session.attachments.is_empty();
        if let Some((text, pending)) = session.unsent.take().filter(|_| input_is_empty) {
            session.input.update(cx, |input, cx| input.set_value(text, window, cx));
            session.attachments = pending;
            if matches!(session.items.last(), Some(Item::User { .. }))
                && session.items.len() == session.turn_first_item + 1
            {
                session.items.pop();
            }
        }
        if logic::login_needed(&message) {
            session.attention = Some(logic::login_reason(session.info.provider).to_string());
        }
        session.items.push(Item::Error(message.into()));
        let end = end_turn(session, &settings, false, &[]);
        self.emit_turn_end(end, cx);
        cx.notify();
    }

    fn emit_turn_end(&mut self, end: TurnEnd, cx: &mut Context<Self>) {
        if end.files_touched {
            cx.emit(ClaudePanelEvent::FilesTouched);
        }
        cx.emit(end.finished);
    }

    fn stop(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if !session.running {
            return;
        }
        session.stop_requested = true;
        if let Some(claude) = &session.claude {
            claude.stop();
        }
        cx.notify();
    }

    /// Answers a tool's permission prompt ([`PendingPermission`]): `allow` lets it run, else
    /// Claude is told the user did not allow it. Does nothing if the row was already answered or
    /// is gone.
    fn respond_permission(&mut self, key: u64, request_id: String, allow: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let row = session.items.iter_mut().rev().find_map(|item| match item {
            Item::Tools(group) => group
                .rows
                .iter_mut()
                .find(|row| row.pending_permission.as_ref().is_some_and(|p| p.request_id == request_id)),
            _ => None,
        });
        let Some(row) = row else {
            return;
        };
        let Some(pending) = row.pending_permission.take() else {
            return;
        };
        if !allow {
            row.declined = true;
        }
        if let Some(claude) = &session.claude {
            claude.respond_permission(&request_id, allow, &pending.input);
        }
        cx.notify();
    }

    fn on_claude_event(&mut self, key: u64, event: ClaudeEvent, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.roots();
        let settings = self.settings.clone();
        let shown = self.sessions.get(self.active).is_some_and(|session| session.key == key);
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let mut sessions_changed = false;
        let mut ended: Option<TurnEnd> = None;
        // A dev server Claude started, to open in a browser tab.
        let mut server: Option<String> = None;
        // Web pages a command opened through Tandom's `open`, for browser tabs.
        let mut opened: Vec<String> = Vec::new();
        match event {
            ClaudeEvent::SessionStarted { session_id, model } => {
                if session.info.id.as_deref() != Some(session_id.as_str()) {
                    session.info.id = Some(session_id);
                    sessions_changed = true;
                }
                // What "Default" stands for: only a turn sent without a chosen model tells.
                if model.is_some() && session.sent_model.is_none() && session.info.resolved_model != model {
                    session.info.resolved_model = model;
                    sessions_changed = true;
                }
            }
            // The replace rule: deltas build up one block, the complete text replaces it.
            ClaudeEvent::TextDelta(text) => {
                let block = match &session.streaming {
                    Some(block) => block.clone(),
                    None => {
                        close_tool_group(&mut session.items);
                        let block = cx.new(|cx| TextViewState::markdown("", cx));
                        session.items.push(Item::Assistant(block.clone()));
                        session.streaming = Some(block.clone());
                        block
                    }
                };
                block.update(cx, |state, cx| state.push_str(&text, cx));
            }
            ClaudeEvent::Text(text) => {
                if session.server_command {
                    server = dev_server::local_url(&text);
                }
                // the deltas showed the text as it came; the complete text also links the
                // addresses GFM leaves as text (`localhost:5173`, an address in backticks)
                let text = weblinks::linkify_markdown(&text);
                match session.streaming.take() {
                    Some(block) => block.update(cx, |state, cx| state.set_text(&text, cx)),
                    None => {
                        close_tool_group(&mut session.items);
                        session.items.push(Item::Assistant(cx.new(|cx| TextViewState::markdown(&text, cx))));
                    }
                }
            }
            ClaudeEvent::ToolUse { name, summary, id, parent } => {
                session.streaming = None;
                session.used_tools = true;
                if name == "Bash" && dev_server::starts_server(&summary) {
                    session.server_command = true;
                }
                let shows_output = dev_server::shows_command_output(&name, &summary);
                let line = logic::tool_line(&name, &summary, &roots);
                let row = ToolRow {
                    name,
                    line,
                    ok: None,
                    denied: false,
                    pending_permission: None,
                    declined: false,
                    asking: false,
                    fail_reason: None,
                    started: Instant::now(),
                    shows_output,
                    id,
                    parent,
                };
                push_call_row(&mut session.items, row);
            }
            ClaudeEvent::PermissionRequest { request_id, tool_name, summary, input } => {
                session.streaming = None;
                // the row of the call that asked, if its ToolUse already arrived (the expected
                // order); else a safety net so the ask is not silently lost
                let open = session.items.iter_mut().rev().find_map(|item| match item {
                    Item::Tools(group) => group.rows.iter_mut().rev().find(|row| row.ok.is_none()),
                    _ => None,
                });
                match open {
                    Some(row) => row.pending_permission = Some(PendingPermission { request_id, input }),
                    None => {
                        let shows_output = dev_server::shows_command_output(&tool_name, &summary);
                        let line = logic::tool_line(&tool_name, &summary, &roots);
                        let row = ToolRow {
                            name: tool_name,
                            line,
                            ok: None,
                            denied: false,
                            pending_permission: Some(PendingPermission { request_id, input }),
                            declined: false,
                            asking: false,
                            fail_reason: None,
                            started: Instant::now(),
                            shows_output,
                            id: None,
                            parent: None,
                        };
                        push_tool_row(&mut session.items, row);
                    }
                }
                // Claude cannot go on without the user: say so at once, not only at turn's end.
                session.mark = Some(Mark::Attention);
            }
            ClaudeEvent::Questions { request_id, questions, input } => {
                session.streaming = None;
                // the AskUserQuestion row, if its ToolUse already arrived (the expected order)
                let open = session.items.iter_mut().rev().find_map(|item| match item {
                    Item::Tools(group) => group.rows.iter_mut().rev().find(|row| row.ok.is_none() && row.name == "AskUserQuestion"),
                    _ => None,
                });
                match open {
                    Some(row) => row.asking = true,
                    None => {
                        let line = logic::tool_line("AskUserQuestion", &questions[0].question, &roots);
                        let row = ToolRow {
                            name: "AskUserQuestion".into(),
                            line,
                            ok: None,
                            denied: false,
                            pending_permission: None,
                            declined: false,
                            asking: true,
                            fail_reason: None,
                            started: Instant::now(),
                            shows_output: false,
                            id: None,
                            parent: None,
                        };
                        push_tool_row(&mut session.items, row);
                    }
                }
                let asking = questions::Asking::new(key, request_id, questions, input, window, cx);
                // take the keys at once, unless the user is in the middle of typing a message
                if shown && session.input.read(cx).value().is_empty() {
                    asking.focus(window, cx);
                }
                session.asking = Some(asking);
                session.mark = Some(Mark::Attention);
            }
            ClaudeEvent::ToolResult { ok, server_url, reason, id } => {
                // for the call it names; else (Codex, or a call whose ToolUse never came) the
                // latest one without an id that has no result yet
                let named = id.as_deref().is_some_and(|id| {
                    session.items.iter().any(|item| matches!(item, Item::Tools(group) if group.rows.iter().any(|row| row.ok.is_none() && row.id.as_deref() == Some(id))))
                });
                let open = session.items.iter_mut().rev().find_map(|item| match item {
                    Item::Tools(group) => group.rows.iter_mut().rev().find(|row| {
                        row.ok.is_none() && if named { row.id == id } else { row.id.is_none() || id.is_none() }
                    }),
                    _ => None,
                });
                if let Some(row) = open {
                    row.ok = Some(ok);
                    row.pending_permission = None;
                    // the CLI gave up on the questions (or they were answered): the card goes
                    if std::mem::take(&mut row.asking) {
                        session.asking = None;
                    }
                    row.fail_reason = reason;
                    if row.shows_output {
                        server = server_url;
                    }
                }
            }
            ClaudeEvent::Error(message) => {
                session.streaming = None;
                if logic::login_needed(&message) {
                    session.attention = Some(logic::login_reason(session.info.provider).to_string());
                }
                session.items.push(Item::Error(message.into()));
                // No Done follows when the process died: unlock here, the next send starts a
                // new process that resumes the conversation.
                let died = session.claude.as_ref().is_some_and(|claude| claude.has_exited());
                if died {
                    session.agents.process_gone();
                    let dead = session.claude.take();
                    cx.background_spawn(async move { drop(dead) }).detach();
                    if session.running {
                        ended = Some(end_turn(session, &settings, false, &[]));
                    } else {
                        // the calls of the background subagents that died with it
                        finish_open_tools(session);
                        ended = end_quiet(session, false);
                    }
                }
            }
            ClaudeEvent::Done { ok, denied_tools, .. } => {
                session.streaming = None;
                session.agents.turn_ended(ok);
                if session.running {
                    ended = Some(end_turn(session, &settings, ok, &denied_tools));
                } else {
                    // a turn the CLI ran on its own, after a background task ended
                    finish_open_tools(session);
                    ended = end_quiet(session, ok);
                }
            }
            ClaudeEvent::Usage { message_id, input, output } => {
                // a later line of the same message counts instead of the earlier one
                let before = match message_id {
                    Some(id) => session.message_tokens.insert(id, (input, output)).unwrap_or((0, 0)),
                    None => (0, 0),
                };
                let (more_in, more_out) = (input.saturating_sub(before.0), output.saturating_sub(before.1));
                session.turn_tokens.0 += more_in;
                session.turn_tokens.1 += more_out;
                // the message that asked for the calls of the open run
                if let Some(Item::Tools(group)) = session.items.last_mut() {
                    if group.took.is_none() {
                        group.input += more_in;
                        group.output += more_out;
                    }
                }
            }
            ClaudeEvent::ContextUsed { model, tokens } => {
                session.context = Some(ContextFill { model, tokens });
            }
            ClaudeEvent::ContextWindow { model, tokens } => {
                let usage = cx.default_global::<ClaudeUsage>();
                match usage.windows.iter_mut().find(|(id, _)| *id == model) {
                    Some(known) => known.1 = tokens,
                    None => usage.windows.push((model, tokens)),
                }
            }
            ClaudeEvent::AgentStarted { task_id, description, kind, background, tool_use_id } => {
                session.agents.started(task_id, description, kind, background, tool_use_id);
            }
            ClaudeEvent::CommandStarted { task_id, description } => {
                session.agents.command_started(task_id, description);
            }
            ClaudeEvent::AgentProgress { task_id, activity, tool_uses, tokens } => {
                session.agents.progress(&task_id, activity, tool_uses, tokens);
            }
            ClaudeEvent::AgentEnded { task_id, outcome } => {
                if let Some(call) = session.agents.ended(&task_id, outcome) {
                    finish_agent_tools(session, &call, outcome == AgentOutcome::Completed);
                }
            }
            ClaudeEvent::OpenUrl(url) => opened.push(url),
            ClaudeEvent::RateLimits(windows) => {
                let usage = cx.default_global::<ClaudeUsage>();
                // a later event may name fewer windows: keep the others
                for window in windows {
                    match usage.limits.iter_mut().find(|known| known.kind == window.kind) {
                        Some(known) => *known = window,
                        None => usage.limits.push(window),
                    }
                }
                let rank = |kind: &str| match kind {
                    "five_hour" => 0,
                    "seven_day" => 1,
                    _ => 2,
                };
                usage.limits.sort_by_key(|w| rank(&w.kind));
                usage.limits_at = now_unix();
            }
        }
        if let Some(url) = server {
            self.open_server(key, url, cx);
        }
        for url in opened {
            cx.emit(ClaudePanelEvent::OpenLink(url));
        }
        if sessions_changed {
            self.emit_sessions(cx);
        }
        if let Some(end) = ended {
            self.emit_turn_end(end, cx);
            self.send_from_queue(key, window, cx);
        }
        cx.notify();
    }

    // -- attachments ---------------------------------------------------------------------------

    fn add_attachment(&mut self, key: u64, name: SharedString, attachment: api::Attachment, is_dir: bool) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if session.attachments.iter().any(|pending| pending.attachment == attachment) {
            return;
        }
        let thumbnail = match &attachment {
            api::Attachment::Image { media_type, data, .. } => {
                image_format(media_type).map(|format| Arc::new(Image::from_bytes(format, data.clone())))
            }
            api::Attachment::File(_) => None,
        };
        session.attachments.push(Pending { name, attachment, thumbnail, is_dir });
    }

    fn remove_attachment(&mut self, key: u64, ix: usize, cx: &mut Context<Self>) {
        if let Some(session) = self.session_mut(key) {
            if ix < session.attachments.len() {
                session.attachments.remove(ix);
            }
        }
        cx.notify();
    }

    fn pick_files(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            let outcome = picked.await;
            this.update(cx, |this, cx| match outcome {
                Ok(Ok(Some(paths))) => this.attach_paths(paths, cx),
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(error)) => {
                    this.notice = Some(format!("The file picker could not be opened: {error}").into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Takes images and files out of a paste. Returns false when the clipboard is plain text,
    /// which the input then inserts itself.
    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let Some(key) = self.sessions.get(self.active).map(|session| session.key) else {
            return false;
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut took = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    took = true;
                    let media_type = image.format.mime_type();
                    if image_format(media_type).is_none() {
                        self.notice = Some(
                            format!("Images of type {media_type} can not be attached (use PNG, JPEG, GIF or WebP).")
                                .into(),
                        );
                        continue;
                    }
                    self.pasted_images += 1;
                    let extension = media_type.rsplit('/').next().unwrap_or("png");
                    let name: SharedString = format!("pasted-{}.{extension}", self.pasted_images).into();
                    let attachment = api::Attachment::Image {
                        media_type: media_type.to_string(),
                        data: image.bytes.clone(),
                        name: name.to_string(),
                    };
                    self.add_attachment(key, name, attachment, false);
                }
                ClipboardEntry::ExternalPaths(external) => paths.extend(external.paths().iter().cloned()),
                ClipboardEntry::String(_) => {}
            }
        }
        if paths.is_empty() && !took {
            // Text that is nothing but paths of existing files: attach those files.
            if let Some(found) = item.text().and_then(|text| logic::pasted_paths(&text, |path| path.exists())) {
                paths = found;
            }
        }
        if !paths.is_empty() {
            took = true;
            self.attach_paths(paths, cx);
        }
        if took {
            cx.notify();
        }
        took
    }

    // -- settings ------------------------------------------------------------------------------

    fn apply_settings(&mut self, settings: ClaudeSettings) {
        let reconnect = settings.connection != self.settings.connection;
        self.settings = settings;
        for session in &mut self.sessions {
            if reconnect {
                // A running turn finishes with what it was started with.
                session.stale = session.claude.is_some();
            }
            if let Some(claude) = &session.claude {
                // Sessions without a mode of their own follow the settings; the CLI restarts
                // with --resume on the next send when that changed the mode.
                let mode = logic::session_permission_mode(
                    session.info.provider,
                    session.info.permission_mode.as_deref(),
                    &self.settings,
                );
                claude.set_permission_mode(Some(mode.to_string()));
            }
        }
    }

    /// Asks the shell to show the dev server at `url` in a browser tab, once per turn and server,
    /// when the settings allow it.
    fn open_server(&mut self, key: u64, url: String, cx: &mut Context<Self>) {
        if !self.settings.open_dev_servers {
            return;
        }
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if !session.running || session.servers_opened.iter().any(|opened| dev_server::same_server(opened, &url)) {
            return;
        }
        session.servers_opened.push(url.clone());
        cx.emit(ClaudePanelEvent::OpenServer(url));
    }

    /// A choice in the provider or model dropdown for session `key`: a model or effort of the
    /// session's own provider is set on it. Another provider switches a session nothing was said
    /// in yet (with that provider's defaults); a conversation stays with its provider, so for one
    /// that has begun a new session is opened, and what was typed (and attached) moves along.
    fn choose(&mut self, key: u64, provider: Provider, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        if self.sessions[ix].info.provider == provider {
            match pick {
                Pick::Model(model) => self.set_session_model(key, model, cx),
                Pick::Effort(effort) => self.set_session_effort(key, effort, cx),
                Pick::Defaults => {}
            }
            return;
        }
        let fresh = {
            let session = &self.sessions[ix];
            session.info.id.is_none() && !session.running && session.items.is_empty() && session.claude.is_none()
        };
        let mut info = self.new_info_for(provider);
        match pick {
            Pick::Model(model) => info.model = model,
            Pick::Effort(effort) => info.effort = effort,
            Pick::Defaults => {}
        }
        if fresh {
            let info = SessionInfo { title: self.sessions[ix].info.title.clone(), ..info };
            let session = &mut self.sessions[ix];
            session.info = info;
            session.stale = false;
            session.input.update(cx, |input, cx| input.set_placeholder(input_placeholder(provider), window, cx));
            self.emit_sessions(cx);
            cx.notify();
            return;
        }
        let draft = self.sessions[ix].input.read(cx).value().to_string();
        let attachments = std::mem::take(&mut self.sessions[ix].attachments);
        if !draft.is_empty() {
            self.sessions[ix].input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let mut session = self.make_session(info, window, cx);
        session.attachments = attachments;
        if !draft.is_empty() {
            session.input.update(cx, |input, cx| input.set_value(draft, window, cx));
        }
        self.sessions.push(session);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn set_session_model(&mut self, key: u64, model: Option<String>, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if session.info.model == model {
            return;
        }
        session.info.model = model.clone();
        if let Some(claude) = &session.claude {
            // takes effect on the next send made while no turn runs
            claude.set_model(model);
        }
        self.emit_sessions(cx);
        cx.notify();
    }

    fn set_session_effort(&mut self, key: u64, effort: Option<String>, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if session.info.effort == effort {
            return;
        }
        session.info.effort = effort.clone();
        if let Some(claude) = &session.claude {
            // takes effect on the next send made while no turn runs
            claude.set_effort(effort);
        }
        self.emit_sessions(cx);
        cx.notify();
    }

    /// Chooses the permission mode of one session. Choosing what the settings say clears the
    /// session's own choice, so that it follows the settings again.
    fn set_session_permission_mode(&mut self, key: u64, mode: String, cx: &mut Context<Self>) {
        let Some(provider) =
            self.sessions.iter().find(|session| session.key == key).map(|session| session.info.provider)
        else {
            return;
        };
        let own = (mode != self.settings.permission_mode_for(provider)).then_some(mode.clone());
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if session.info.permission_mode == own {
            return;
        }
        session.info.permission_mode = own;
        if let Some(claude) = &session.claude {
            // takes effect on the next send made while no turn runs
            claude.set_permission_mode(Some(mode));
        }
        self.emit_sessions(cx);
        cx.notify();
    }

    /// Opens or closes one of the pickers under the input; opening one closes the others.
    /// Folds a run of tool calls open or closed.
    fn toggle_tool_group(&mut self, key: u64, ix: usize, cx: &mut Context<Self>) {
        if let Some(Item::Tools(group)) = self.session_mut(key).and_then(|session| session.items.get_mut(ix)) {
            group.open = Some(!group.is_open());
            cx.notify();
        }
    }

    /// While a turn runs anywhere in the panel, redraws it every second: the clocks of the
    /// running turn and of its open run of calls move, which no animation asks frames for.
    fn keep_ticking(&mut self, cx: &mut Context<Self>) {
        if self.ticking || !self.needs_ticks() {
            return;
        }
        self.ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let go_on = this
                .update(cx, |this, cx| {
                    // finished subagents leave the card after a while
                    for session in &mut this.sessions {
                        session.agents.prune();
                    }
                    let running = this.needs_ticks();
                    if running {
                        cx.notify();
                    } else {
                        this.ticking = false;
                    }
                    running
                })
                .unwrap_or(false);
            if !go_on {
                break;
            }
        })
        .detach();
    }

    /// A turn runs, or a subagent (perhaps one in the background, after its turn ended) is
    /// listed in a card: something has a clock that moves.
    fn needs_ticks(&self) -> bool {
        self.sessions.iter().any(|session| session.running || !session.agents.runs.is_empty())
    }

    fn open_picker(&mut self, picker: Picker, open: bool, cx: &mut Context<Self>) {
        // A close may arrive after another picker opened (the click that opens one is the
        // click outside the other): it only closes its own.
        if open {
            self.permission_open = false;
            self.usage_open = false;
        }
        match picker {
            Picker::Permissions => self.permission_open = open,
            Picker::Usage => self.usage_open = open,
        }
        self.opened += u64::from(open);
        cx.notify();
    }

    fn open_history(&mut self, open: bool, cx: &mut Context<Self>) {
        self.history_open = open;
        self.opened += u64::from(open);
        if open {
            let cwd = self.ctx.ticket_dir.clone();
            cx.spawn(async move |this, cx| {
                let found = cx.background_spawn(async move { api::list_past_sessions(&cwd) }).await;
                this.update(cx, |this, cx| {
                    this.history = found;
                    this.history_loaded = true;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }
}

/// The popover pickers under the input. Provider, model and effort are chosen in a popup menu
/// of their own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Permissions,
    Usage,
}

/// A choice in the provider or model dropdown.
#[derive(Clone)]
enum Pick {
    Model(Option<String>),
    Effort(Option<String>),
    /// Only the provider: its defaults from the settings.
    Defaults,
}

/// What the shell is told when a turn ends.
struct TurnEnd {
    files_touched: bool,
    /// `ClaudePanelEvent::TurnFinished`.
    finished: ClaudePanelEvent,
}

/// Ends the running turn of `session`: unlocks it, closes its tool rows, adds the notes about a
/// stop and about denied tools, puts the dot on its tab and says what to tell the shell (which
/// plays the sound: it knows whether the session is in view). `ok` is what the CLI said about the turn; `denied_tools` the tools it was refused.
fn end_turn(session: &mut Session, settings: &ClaudeSettings, ok: bool, denied_tools: &[String]) -> TurnEnd {
    session.running = false;
    session.streaming = None;
    session.unsent = None;
    finish_open_tools(session);
    let stopped = std::mem::take(&mut session.stop_requested);
    // The queue goes on after a turn that ended well, or after a stop for "Send now"; else it
    // waits, so that prompts meant to follow up on this turn are not sent after a failure.
    session.queue_paused = !std::mem::take(&mut session.send_next) && (stopped || !ok);
    if stopped {
        session.items.push(Item::Note("Stopped.".into()));
    }
    let mut attention = session.attention.take();
    if !denied_tools.is_empty() {
        // The rows of this turn that failed because they were not allowed say so — except the
        // ones the user already answered interactively (declined): those already explain
        // themselves, and skipping them keeps the generic note below for only the calls that
        // were refused with nobody ever asked.
        let mut unexplained: Vec<String> = Vec::new();
        for item in session.items.iter_mut().skip(session.turn_first_item) {
            if let Item::Tools(group) = item {
                for row in group.rows.iter_mut().filter(|row| row.ok == Some(false) && denied_tools.contains(&row.name)) {
                    if row.declined {
                        continue;
                    }
                    row.denied = true;
                    if !unexplained.contains(&row.name) {
                        unexplained.push(row.name.clone());
                    }
                }
            }
        }
        if !unexplained.is_empty() {
            // the mode the turn was sent with
            let provider = session.info.provider;
            let mode = if session.sent_mode.is_empty() {
                logic::session_permission_mode(provider, session.info.permission_mode.as_deref(), settings).to_string()
            } else {
                session.sent_mode.clone()
            };
            let mode = logic::permission_label(&mode);
            let reason = logic::denied_reason(provider, &unexplained);
            session.items.push(Item::Note(
                format!(
                    "{reason}, and nothing answered before the turn ended. To allow it next time, open the permissions button under the input, or change the default in Settings (the gear, bottom left)."
                )
                .into(),
            ));
            attention.get_or_insert(format!("{reason} (permissions: {mode})"));
        }
    }
    let started = session.turn_started.take();
    let took = started.map(|at| at.elapsed()).unwrap_or_default();
    // background subagents and commands of this turn that run on (the foreground ones ended)
    let tasks_running = !stopped && session.agents.running().next().is_some();
    session.quiet_since = if tasks_running { started.or_else(|| Some(Instant::now())) } else { None };
    let (input, output) = std::mem::take(&mut session.turn_tokens);
    session.message_tokens.clear();
    let changed = logic::changed_files(
        session
            .items
            .iter()
            .skip(session.turn_first_item)
            .filter_map(|item| match item {
                Item::Tools(group) => Some(group.rows.iter().filter(|row| row.ok == Some(true)).map(|row| &row.line)),
                _ => None,
            })
            .flatten(),
    );
    if !changed.is_empty() {
        session.items.push(Item::Changes(changed));
    }
    session.items.push(Item::Summary { took, input, output });
    session.mark = match () {
        _ if attention.is_some() => Some(Mark::Attention),
        _ if stopped => None,
        // not done yet: the dot comes when the background tasks have ended
        _ if ok && tasks_running => None,
        _ if ok => Some(Mark::Done),
        _ => Some(Mark::Error),
    };
    TurnEnd {
        files_touched: session.used_tools,
        finished: ClaudePanelEvent::TurnFinished {
            session: session.key,
            provider: session.info.provider,
            session_title: tab_title(&session.info).to_string(),
            ok: ok && !stopped,
            stopped,
            seconds: logic::turn_seconds(took),
            attention,
            tasks_running,
        },
    }
}

/// A turn the CLI ran on its own ended (or the process died) while the session was idle. When
/// the user's last turn ended with background tasks running and none runs any more, the whole
/// session is done now: tell the shell, as for a turn that ended.
fn end_quiet(session: &mut Session, ok: bool) -> Option<TurnEnd> {
    if session.agents.running().next().is_some() {
        return None;
    }
    let since = session.quiet_since.take()?;
    let attention = session.attention.take();
    session.mark = match () {
        _ if attention.is_some() => Some(Mark::Attention),
        _ if ok => Some(Mark::Done),
        _ => Some(Mark::Error),
    };
    Some(TurnEnd {
        files_touched: true,
        finished: ClaudePanelEvent::TurnFinished {
            session: session.key,
            provider: session.info.provider,
            session_title: tab_title(&session.info).to_string(),
            ok,
            stopped: false,
            seconds: logic::turn_seconds(since.elapsed()),
            attention,
            tasks_running: false,
        },
    })
}

/// A turn that ended leaves no tool row spinning: a call without a result did not finish.
/// Except the calls of a subagent that runs on in the background: their results come later,
/// and [`finish_agent_tools`] closes what is left of them when it ends.
fn finish_open_tools(session: &mut Session) {
    close_tool_group(&mut session.items);
    // a reply to the questions would reach nobody either
    session.asking = None;
    let live: Vec<String> = session.agents.running().filter(|run| run.background).filter_map(|run| run.tool_use_id.clone()).collect();
    for item in &mut session.items {
        if let Item::Tools(group) = item {
            for row in group.rows.iter_mut().filter(|row| row.ok.is_none()) {
                if row.parent.as_ref().is_some_and(|parent| live.contains(parent)) {
                    continue;
                }
                row.ok = Some(false);
                // The turn is over; a reply would reach nobody.
                row.pending_permission = None;
                row.asking = false;
            }
        }
    }
}

/// The subagent started by call `call` ended: its calls that are still open get `ok`. The CLI
/// does not always print a background subagent's last lines after the turn is over, so a
/// subagent that completed is taken to have finished them.
fn finish_agent_tools(session: &mut Session, call: &str, ok: bool) {
    for item in &mut session.items {
        if let Item::Tools(group) = item {
            for row in group.rows.iter_mut().filter(|row| row.ok.is_none() && row.parent.as_deref() == Some(call)) {
                row.ok = Some(ok);
                row.pending_permission = None;
            }
        }
    }
}

fn file_name(path: &Path) -> SharedString {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
        .into()
}

fn tab_title(info: &SessionInfo) -> SharedString {
    if info.title.trim().is_empty() {
        NEW_SESSION_TITLE.into()
    } else {
        info.title.clone().into()
    }
}

fn image_format(media_type: &str) -> Option<ImageFormat> {
    match media_type {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

/// How wide the conversation and input get in agentic (wide) mode: narrower than the content
/// area so lines stay readable, like a regular chat app rather than a stretched sidebar.
fn wide_column() -> Pixels { px(760.) }

/// Centres `content` in a column up to [`wide_column()`] wide, for agentic mode. `grow` makes the
/// wrapper take the remaining height (the conversation); otherwise it sizes to its content (the
/// input).
fn centered_column(content: impl IntoElement, grow: bool) -> AnyElement {
    let row = h_flex().w_full().justify_center();
    let row = if grow { row.flex_1().min_h_0().h_full() } else { row.flex_none() };
    let column = v_flex().w_full().max_w(wide_column()).child(content);
    let column = if grow { column.h_full() } else { column };
    row.child(column).into_any_element()
}

impl Render for ClaudePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = hex(self.ctx.accent);
        self.keep_ticking(cx);
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
        let empty = self.sessions.get(self.active).is_some_and(|session| session.items.is_empty() && !session.running);
        let input = self.render_input(accent, window, cx);
        let (conversation, input) = if self.wide && empty {
            // Agentic mode with nothing said yet: the input sits in the middle, between the
            // welcome and the starters, as a chat app's new conversation.
            (centered_column(self.render_empty(Some(input), cx), true), None)
        } else {
            let conversation = self.render_conversation(accent, window, cx);
            if self.wide {
                (centered_column(conversation, true), Some(centered_column(input, false)))
            } else {
                (conversation, Some(input))
            }
        };
        v_flex()
            .id("claude-panel")
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .size_full()
            .min_w_0()
            // Its own background, so it must round like the island it sits in (the island's
            // `overflow_hidden` clips to a rectangle, not to the rounded corners). In wide mode
            // there is no island: the panel fills the content area and blends into it instead.
            .when(self.wide, |panel| panel.bg(theme::ground()))
            .when(!self.wide, |panel| panel.bg(theme::panel()).rounded(theme::radius_panel()).overflow_hidden())
            .text_color(theme::text())
            .text_size(ui_size())
            .font_family(cx.theme().font_family.clone())
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.attach_paths(paths.paths().to_vec(), cx);
            }))
            // Escape closes a shown picture before the input or anything else sees it.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.image_preview.is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_image(window, cx);
                }
            }))
            .relative()
            .child(self.render_header(window, cx))
            .child(self.render_tabs(accent, window, cx))
            .child(conversation)
            .children(input)
            .children(self.render_image_preview(window, cx))
    }
}

/// An element of ours as the trigger of a library popover, which asks for a `Selectable`. The
/// element already shows whether its popover is open: the panel knows that itself.
struct Trigger(AnyElement);

impl Selectable for Trigger {
    fn selected(self, _: bool) -> Self {
        self
    }

    fn is_selected(&self) -> bool {
        false
    }
}

impl IntoElement for Trigger {
    type Element = AnyElement;

    fn into_element(self) -> AnyElement {
        self.0
    }
}

/// A button without a surface of its own: the hover colour eases in. `open` holds it lit while
/// its popover is open.
fn ghost(id: &'static str, height: Pixels, open: bool, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let hover = hex(HOVER);
    let (rest, hover, pressed) = if open {
        (theme::raised(), theme::raised(), theme::raised())
    } else {
        (motion::clear(hover), hover, hex(PRESSED))
    };
    let button = h_flex().id(id).flex_none().h(height).px_2().gap(px(5.)).rounded(px(6.)).cursor_pointer();
    motion::interactive(button, id, rest, hover, pressed, window, cx)
}

/// A row or small button on a raised surface (a popover, a chip): hovers to `CONTROL_BG`.
fn on_raised(element: Stateful<Div>, key: &str, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let hover = hex(CONTROL_BG);
    motion::interactive(element, key, motion::clear(hover), hover, hex(CONTROL_PRESSED), window, cx)
}

fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// The surface of one of the panel's popovers, fading and rising in.
fn popover_surface(name: &'static str, opened: u64, content: impl IntoElement, cx: &App) -> AnyElement {
    let surface = v_flex()
        .p(px(6.))
        .rounded(px(8.))
        .bg(theme::raised())
        .border_1()
        .border_color(hex(POPOVER_BORDER))
        .text_size(ui_size())
        .child(content);
    motion::enter_popover(surface, (name, opened as usize), popover_rise(), cx)
}

impl ClaudePanel {
    /// The provider's name, and the hide button on the right. As in PhpStorm, that button only
    /// shows while the pointer is over the panel; it keeps its place when hidden, so nothing
    /// moves when it appears (History lives in the tab strip for the same reason).
    fn render_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reveal = motion::reveal("claude-hide-reveal", self.hovered, window, cx);
        let hide_button = ghost("claude-hide", row_size(), false, window, cx)
            .w(row_size())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_PANEL_RIGHT_CLOSE, theme::icon_size(), theme::muted()))
            .tooltip(tip("Hide"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ClaudePanelEvent::Hide)))
            .test_support();
        let hide_button = motion::revealed(hide_button, reveal);
        h_flex()
            .h(px(36.))
            .flex_none()
            .gap_1()
            .pl_3()
            .pr(px(6.))
            .child(
                h_flex()
                    .flex_1()
                    .gap(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(provider_mark(self.active_provider(), px(14.)))
                    .child(self.active_provider().name()),
            )
            .child(hide_button)
    }

    /// The clock right of "+" in the tab strip: earlier sessions in this ticket, in a popover.
    fn render_history_button(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = ghost("claude-history", row_size(), self.history_open, window, cx)
            .w(row_size())
            .px_0()
            .justify_center()
            .child(ui::glyph(assets::ICON_HISTORY, theme::icon_size(), hex(TEXT_SOFT)))
            .when(!self.history_open, |button| button.tooltip(tip("History")))
            .test_support()
            .into_any_element();
        let history = self.history_open.then(|| {
            let content = self.render_history(window, cx);
            popover_surface("claude-history-surface", self.opened, content, cx)
        });
        Popover::new("claude-history-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .open(self.history_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| this.open_history(*open, cx)))
            .trigger(Trigger(button))
            .children(history)
    }

    fn render_history(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_unix();
        let mut rows = Vec::with_capacity(self.history.len());
        for (ix, past) in self.history.iter().enumerate() {
            let open = self.sessions.iter().any(|s| s.info.id.as_deref() == Some(past.id.as_str()));
            let chosen = past.clone();
            let row =
                h_flex().id(("claude-history-row", ix)).h(px(30.)).px_2().gap_3().rounded(px(5.)).cursor_pointer();
            rows.push(
                on_raised(row, &format!("claude-history-row-{ix}"), window, cx)
                    .child(div().flex_1().min_w_0().truncate().child(SharedString::from(past.title.clone())))
                    .child(provider_mark(past.provider, px(12.)))
                    .child(div().flex_none().text_size(small_size()).text_color(theme::muted()).child(if open {
                        "open".to_string()
                    } else {
                        logic::ago(now, past.modified_unix)
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_past(chosen.clone(), window, cx)))
                    .test_support()
                    .into_any_element(),
            );
        }
        let empty = if !self.history_loaded {
            Some("Looking for earlier sessions…")
        } else if self.history.is_empty() {
            Some("No earlier sessions of Claude Code or Codex in this ticket folder.")
        } else {
            None
        };
        v_flex()
            .w(px(360.))
            .child(popover_title("Earlier sessions in this ticket"))
            .when_some(empty, |list, text| list.child(div().px_2().py_1().text_color(theme::muted()).child(text)))
            .child(v_flex().id("claude-history-list").max_h(px(320.)).overflow_y_scroll().children(rows))
    }

    fn render_tabs(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let history = self.render_history_button(window, cx);
        let active = self.active;
        // which provider a tab talks to is only worth saying when the ticket has both
        let mixed = self.sessions.iter().any(|session| session.info.provider != self.sessions[0].info.provider);
        let mut tabs = Vec::with_capacity(self.sessions.len());
        for (ix, session) in self.sessions.iter().enumerate() {
            let key = session.key;
            let selected = ix == active;
            let group = SharedString::from(format!("claude-tab-{key}"));
            let raised = theme::raised();
            let (rest, hover, pressed) =
                if selected { (raised, raised, raised) } else { (motion::clear(hex(HOVER)), hex(HOVER), hex(PRESSED)) };
            let tab = h_flex()
                .id(SharedString::from(format!("claude-tab-{key}")))
                .group(group.clone())
                .flex_none()
                .h(row_size())
                .max_w(session_tab_max())
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(4.))
                .rounded(px(6.))
                .overflow_hidden()
                .cursor_pointer()
                .when(!selected, |tab| tab.text_color(hex(TEXT_SOFT)));
            let close = h_flex()
                .id(("claude-tab-close", key as usize))
                .flex_none()
                .size(px(16.))
                .justify_center()
                .rounded(px(4.))
                .text_color(theme::muted())
                .hover(|style| style.text_color(theme::text()))
                .when(!selected, |close| close.invisible().group_hover(group, |style| style.visible()));
            let close = on_raised(close, &format!("claude-tab-close-{key}"), window, cx)
                .child(Icon::new(IconName::Close).xsmall())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.request_close(key, window, cx);
                }))
                .test_support();
            // The status dot, as on PhpStorm's tool window tabs: blue and pulsing while Claude
            // works, then green (done), amber (needs you) or red (error) until the tab is seen.
            let dot = div().flex_none().size(px(7.)).rounded_full();
            let dot = if session.running {
                Some(
                    motion::pulse(dot.bg(hex(STATUS_RUNNING)), ("claude-tab-dot", key as usize), 0., cx)
                        .into_any_element(),
                )
            } else {
                session.mark.map(|mark| {
                    let name = session.info.provider.name();
                    let (colour, tip_text) = match mark {
                        Mark::Done => (STATUS_DONE, format!("{name} finished")),
                        Mark::Attention => (STATUS_ATTENTION, format!("{name} needs you")),
                        Mark::Error => (STATUS_ERROR, format!("{name} stopped with an error")),
                    };
                    dot.id(("claude-tab-mark", key as usize)).bg(hex(colour)).tooltip(tip(tip_text)).into_any_element()
                })
            };
            tabs.push(
                motion::interactive(tab, &format!("claude-tab-{key}"), rest, hover, pressed, window, cx)
                    .children(dot)
                    .when(mixed, |tab| tab.child(provider_mark(session.info.provider, px(11.))))
                    .child(div().min_w_0().truncate().child(tab_title(&session.info)))
                    .child(close)
                    .on_click(cx.listener(move |this, _, window, cx| this.select(ix, window, cx)))
                    .test_support()
                    .into_any_element(),
            );
        }

        // The active tab is scrolled into view once each time another session is shown (or its
        // tab got wider). `scroll_to_item` waits until the strip has laid the tab out, so it
        // also works for a tab that is new in this frame; the user can scroll it away after.
        let handle = self.tabs_scroll.clone();
        let active_key = self.sessions.get(active).map(|session| session.key);
        if self.tabs_scrolled_to != active_key {
            handle.scroll_to_item(active);
            self.tabs_scrolled_to = active_key;
        }

        // The underline of the active tab is drawn over the tab strip, so that it can slide from
        // one tab to the next. Where the tabs are is known from the last frame; the check below
        // asks for one more frame when that has changed (a new tab, a new title, scrolling).
        let strip = handle.bounds();
        let used = handle.bounds_for_item(active);
        let scrolled = handle.offset().x;
        let underline = used.map(|tab| {
            // The tab's bounds are those of the layout, without the scroll offset: eased as they
            // are, the underline keeps up with scrolling.
            let left = motion::ease_length("claude-tab-underline", "x", tab.left() - strip.left(), window, cx);
            let width = motion::ease_length("claude-tab-underline", "w", tab.size.width, window, cx);
            div()
                .absolute()
                .left(left + scrolled)
                .top(tab.bottom() - strip.top() - px(2.))
                .w(width)
                .h(px(2.))
                .rounded(px(1.))
                .bg(accent)
        });
        let check = {
            let handle = handle.clone();
            canvas(
                move |_, window, _| {
                    let moved = match (handle.bounds_for_item(active), used) {
                        (Some(now), Some(used)) => {
                            (now.left() - used.left()).abs() > px(0.5)
                                || (now.size.width - used.size.width).abs() > px(0.5)
                                || (now.bottom() - used.bottom()).abs() > px(0.5)
                        }
                        (None, None) => false,
                        _ => true,
                    };
                    // `scroll_to_item` is applied while the strip is laid out, after this render
                    if moved || (handle.offset().x - scrolled).abs() > px(0.5) {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        };

        // More tabs than fit: a fade and a chevron at the side(s) with hidden tabs. The wheel
        // (vertical too) and the trackpad scroll the strip as well.
        let max = handle.max_offset().x;
        let more_left = scrolled < px(-0.5);
        let more_right = max > px(0.5) && scrolled > -max + px(0.5);
        let edge = |left: bool, window: &mut Window, cx: &mut Context<Self>| {
            let id = if left { "claude-tabs-left" } else { "claude-tabs-right" };
            let panel = theme::panel();
            let (from, to) = if left { (panel, panel.opacity(0.)) } else { (panel.opacity(0.), panel) };
            let button = ghost(id, px(20.), false, window, cx)
                .w(px(18.))
                .px_0()
                .justify_center()
                .bg(panel)
                .text_color(hex(TEXT_SOFT))
                .child(Icon::new(if left { IconName::ChevronLeft } else { IconName::ChevronRight }).xsmall())
                .tooltip(tip(if left { "Earlier tabs" } else { "More tabs" }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.scroll_tabs_by(if left { tab_scroll_step() } else { -tab_scroll_step() }, cx)
                }))
                .test_support();
            h_flex()
                .absolute()
                .top_0()
                .bottom_0()
                .when(left, |edge| edge.left_0().justify_start())
                .when(!left, |edge| edge.right_0().justify_end())
                .w(px(40.))
                .bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)))
                .child(button)
        };
        let left_edge = more_left.then(|| edge(true, window, cx));
        let right_edge = more_right.then(|| edge(false, window, cx));

        h_flex()
            .h(px(34.))
            .flex_none()
            .w_full()
            .min_w_0()
            .px(px(6.))
            .gap(px(2.))
            .border_b_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .id("claude-tabs")
                            .size_full()
                            .gap(px(2.))
                            .overflow_x_scroll()
                            .track_scroll(&self.tabs_scroll)
                            .on_scroll({
                                let handle = self.tabs_scroll.clone();
                                let view = cx.entity_id();
                                move |event: &ScrollEvent, window, cx| {
                                    let delta = event.delta.pixel_delta(window.line_height());
                                    let fix = logic::tab_strip_scroll_fix(delta.x.into(), delta.y.into());
                                    if fix != 0. {
                                        // clamped by the strip when it is laid out
                                        let offset = handle.offset();
                                        handle.set_offset(point(offset.x + theme::raw_px(fix), offset.y));
                                        cx.notify(view);
                                    }
                                }
                            })
                            .children(tabs)
                            .test_support(),
                    )
                    .children(underline)
                    .children(left_edge)
                    .children(right_edge)
                    .child(check),
            )
            .child(
                ghost("claude-new-session", row_size(), false, window, cx)
                    .w(row_size())
                    .px_0()
                    .justify_center()
                    .text_color(hex(TEXT_SOFT))
                    .child(Icon::new(IconName::Plus).small())
                    .tooltip(tip("New session"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx)))
                    .test_support(),
            )
            .child(history)
    }

    /// An invisible element that keeps [`ClaudePanel::composer_width`] up to date: the row under
    /// the input is measured after layout, and the panel renders again when that changed what
    /// the pickers can show.
    fn measure_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.composer_width.clone();
        let view = cx.entity_id();
        canvas(
            move |bounds, _, cx| {
                let tier = |w: Pixels| (w == px(0.) || w >= composer_roomy(), w < composer_narrow());
                let before = width.replace(bounds.size.width);
                if tier(before) != tier(bounds.size.width) {
                    cx.notify(view);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// Scrolls the session tabs sideways by `by` (positive shows tabs further left).
    fn scroll_tabs_by(&mut self, by: Pixels, cx: &mut Context<Self>) {
        let handle = &self.tabs_scroll;
        let max = handle.max_offset().x;
        let x = (handle.offset().x + by).clamp(-max, px(0.));
        handle.set_offset(point(x, handle.offset().y));
        cx.notify();
    }

    /// A session with nothing said yet: who answers and what it can reach, then a few prompts to
    /// start from and the latest earlier session of this ticket to resume. `input`, in agentic
    /// mode, goes between the two.
    fn render_empty(&mut self, input: Option<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = self.sessions.get(self.active) else {
            return div().flex_1().into_any_element();
        };
        let key = session.key;
        let provider = session.info.provider;
        let name = provider.name();
        if !self.history_loaded && !self.history_loading {
            self.history_loading = true;
            let cwd = self.ctx.ticket_dir.clone();
            cx.spawn(async move |this, cx| {
                let found = cx.background_spawn(async move { api::list_past_sessions(&cwd) }).await;
                this.update(cx, |this, cx| {
                    this.history = found;
                    this.history_loaded = true;
                    this.history_loading = false;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let repos = logic::repo_list(&self.ctx.repo_names);
        // What it may do on its own right now, so nobody is surprised by edits it makes
        // without asking (the default) or by Full access.
        let mode = self.mode_of(&session.info);
        let permission = api::permission_modes_for(provider).into_iter().find(|choice| choice.id == mode).map(|choice| {
            let full = api::is_full_access(&mode);
            div()
                .mt(px(2.))
                .text_size(small_size())
                .text_color(if full { theme::red_text() } else { theme::muted() })
                .child(format!("Permissions: {}. {}. Change it with the shield under the input.", choice.label, choice.hint))
        });
        let hero = v_flex()
            .items_center()
            .gap(px(6.))
            .text_center()
            .child(provider_mark(provider, px(22.)))
            .child(div().mt(px(4.)).font_weight(FontWeight::SEMIBOLD).child(format!("Ask {name} about this ticket")))
            .child(div().text_size(small_size()).text_color(theme::muted()).child(format!(
                "It works in the ticket folder and can read and edit {repos}. Switch between Claude and Codex with the button under the input."
            )))
            .children(permission);

        let explain: SharedString = if self.ctx.repo_names.len() > 1 {
            format!("Explain how {repos} fit together: how they talk to each other and where the main parts live.").into()
        } else {
            "Explain how this code is organised and where the main parts live.".into()
        };
        let mut starters: Vec<AnyElement> = Vec::new();
        let row = |id: SharedString, icon: &'static str, label: SharedString, hint: Option<String>| {
            h_flex()
                .id(id)
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|row| row.bg(hex(HOVER)))
                .child(ui::glyph(icon, px(14.), theme::muted()))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .children(hint.map(|hint| div().flex_none().text_size(small_size()).text_color(theme::muted()).child(hint)))
        };
        let prompts: [(&'static str, &'static str, SharedString); 3] = [
            (
                assets::ICON_SEARCH,
                "Review the changes on this branch",
                "Review the changes on this ticket's branch in every repo and point out anything risky.".into(),
            ),
            (assets::ICON_CHECK, "Run the tests and fix what fails", "Run the tests of every repo in this ticket and fix what fails.".into()),
            (assets::ICON_FOLDER, "Explain how the code fits together", explain),
        ];
        // Outside git there is no branch to review. The ids stay put so tests keep finding them.
        for (ix, (icon, label, prompt)) in prompts.into_iter().enumerate().filter(|(ix, _)| self.has_git || *ix != 0) {
            starters.push(
                row(SharedString::from(format!("claude-starter-{ix}")), icon, label.into(), None)
                    .on_click(cx.listener(move |this, _, window, cx| this.use_starter(key, prompt.clone(), window, cx)))
                    .test_support()
                    .into_any_element(),
            );
        }
        let latest = self
            .history
            .iter()
            .find(|past| !self.sessions.iter().any(|open| open.info.id.as_deref() == Some(past.id.as_str())))
            .cloned();
        if let Some(past) = latest {
            let label = format!("Resume \u{201c}{}\u{201d}", past.title);
            let hint = logic::ago(now_unix(), past.modified_unix);
            starters.push(
                row("claude-starter-resume".into(), assets::ICON_HISTORY, label.into(), Some(hint))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_past(past.clone(), window, cx)))
                    .test_support()
                    .into_any_element(),
            );
        }
        let starters = v_flex()
            .gap(px(4.))
            // in line with the input above it, which keeps its own side margins
            .when(input.is_some(), |starters| starters.mx_2())
            .child(div().px(px(8.)).text_size(small_size()).text_color(theme::muted()).child("Start with"))
            .child(v_flex().p(px(4.)).border_1().border_color(theme::border()).rounded(px(6.)).children(starters));

        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .px_4()
            .child(v_flex().w_full().max_w(px(560.)).gap(px(18.)).child(hero).children(input).child(starters))
            .into_any_element()
    }

    /// A starter of an empty session was clicked: its prompt goes into the input, to edit or send.
    fn use_starter(&mut self, key: u64, prompt: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let end = prompt.len();
        session.input.update(cx, |input, cx| {
            input.set_value(prompt, window, cx);
            input.focus(window, cx);
            input.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    fn render_conversation(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let Some(session) = self.sessions.get_mut(self.active) else {
            return div().flex_1().into_any_element();
        };
        if session.check_follow {
            session.check_follow = false;
            let at_end = session.scroll.offset().y <= -(session.scroll.max_offset().y) + px(24.);
            session.follow = at_end;
        }
        if session.follow {
            session.scroll.scroll_to_bottom();
        }
        let key = session.key;
        let name = session.info.provider.name();
        if session.items.is_empty() && !session.running {
            return self.render_empty(None, cx);
        }
        let panel = cx.entity().downgrade();
        let mut items = Vec::with_capacity(session.items.len());
        for (ix, item) in session.items.iter().enumerate() {
            items.push(render_item(key, ix, item, &mono, accent, &panel, window, cx));
        }
        let running = session.running.then(|| {
            let label =
                if session.stop_requested { "Stopping…".to_string() } else { format!("{name} is working…") };
            // how long it has run and what it cost so far
            let took = session.turn_started.map(|at| logic::clock(at.elapsed()));
            let tokens = logic::tokens_line(session.turn_tokens.0, session.turn_tokens.1);
            let stats = [took, tokens].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            let dots = (0..3usize).map(|ix| {
                let dot = div().flex_none().size(px(5.)).rounded_full().bg(accent);
                motion::pulse(dot, ("claude-working-dot", ix), ix as f32 * 0.16, cx)
            });
            h_flex()
                .gap_2()
                .text_color(theme::muted())
                .text_size(small_size())
                .child(h_flex().gap(px(3.)).children(dots.collect::<Vec<_>>()))
                .child(label)
                .when(!stats.is_empty(), |line| line.child(div().text_color(theme::muted()).font_family(mono.clone()).child(stats)))
        });
        let card_rows = Self::agent_card_rows(session);
        let card_room = (!card_rows.is_empty()).then(|| agents::card_height(card_rows.len(), self.agents_folded));
        let view = cx.entity().downgrade();
        let scroll = session.scroll.clone();
        let chat = div()
            .id(("claude-chat", key as usize))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&session.scroll)
            .on_scroll(move |_, _, cx| {
                // Whether the end is still in view is known once the scroll was applied.
                view.update(cx, |this, cx| {
                    if let Some(session) = this.session_mut(key) {
                        session.check_follow = true;
                    }
                    cx.notify();
                })
                .ok();
            })
            .child(v_flex().p_3().pr(px(16.)).gap(px(10.)).children(items).children(running).when_some(card_room, |list, room| {
                // the end of the conversation can scroll out from under the card
                list.child(div().flex_none().h(room))
            }));
        let card = self.render_agents_card(key, card_rows, accent, &mono, cx);
        div().flex_1().min_h_0().relative().child(chat).vertical_scrollbar(&scroll).children(card).into_any_element()
    }

    fn render_input(&mut self, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let questions = self.render_questions(accent, window, cx);
        let Some(session) = self.sessions.get(self.active) else {
            return div().into_any_element();
        };
        let key = session.key;
        let mut chips = Vec::with_capacity(session.attachments.len());
        for (ix, pending) in session.attachments.iter().enumerate() {
            let picture = match &pending.thumbnail {
                Some(image) => img(image.clone())
                    .size(px(18.))
                    .rounded(px(3.))
                    .object_fit(ObjectFit::Cover)
                    .flex_none()
                    .into_any_element(),
                None if pending.is_dir => {
                    Icon::new(IconName::Folder).small().text_color(theme::muted()).into_any_element()
                }
                None => ui::file_icon(file_icons::for_file(&pending.name)).into_any_element(),
            };
            let remove = h_flex()
                .id(("claude-chip-remove", ix))
                .flex_none()
                .size(px(16.))
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(theme::muted())
                .hover(|style| style.text_color(theme::text()));
            let remove = on_raised(remove, &format!("claude-chip-remove-{key}-{ix}"), window, cx)
                .child(Icon::new(IconName::Close).xsmall())
                .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(key, ix, cx)))
                .test_support();
            let chip = h_flex()
                .h(control_size())
                .max_w(px(220.))
                .pl(if pending.thumbnail.is_some() { px(3.) } else { px(6.) })
                .pr(px(4.))
                .gap(px(6.))
                .rounded(px(5.))
                .bg(theme::raised())
                .child(picture)
                .child(div().min_w_0().truncate().child(pending.name.clone()))
                .child(remove);
            // keyed by name: removing one chip does not replay the others
            chips.push(motion::enter(
                chip,
                SharedString::from(format!("claude-chip-{key}-{}", pending.name)),
                item_rise(),
                cx,
            ));
        }

        // How much the pickers say depends on how wide this row was in the last frame.
        let width = self.composer_width.get();
        let roomy = width == px(0.) || width >= composer_roomy();
        let narrow = !roomy && width < composer_narrow();

        // -- model, and under the models the effort
        let provider = session.info.provider;
        let current = session.info.model.clone();
        let resolved = session.info.resolved_model.clone();
        let effort = session.info.effort.clone();
        let label = logic::picker_label(provider, &self.models(provider), current.as_deref(), resolved.as_deref());
        let model_tip =
            format!("{}: {}\n{}", provider.name(), label.hint, logic::effort_hint(provider, effort.as_deref()));
        // a session that has begun stays with its provider: another one opens a new session
        let begun = session.info.id.is_some() || session.running || !session.items.is_empty();
        let view = cx.entity();

        // the provider: its mark (and name, when there is room)
        let provider_tip = if begun {
            format!("{} session. Another provider opens a new session", provider.cli_name())
        } else {
            format!("{} session. Choose another provider to switch it", provider.cli_name())
        };
        let provider_button = shrinking(ghost("claude-provider", control_size(), self.provider_open, window, cx))
            .child(provider_mark(provider, px(13.)))
            .when(roomy, |button| button.child(picker_text(provider.name())))
            .child(Icon::new(IconName::ChevronDown).xsmall().flex_none())
            .when(!self.provider_open, |button| button.tooltip(tip(provider_tip)))
            .test_support();
        let provider_menu = ui::MenuTrigger(provider_button)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let view = view.clone();
                move |menu, window, _| {
                    let menu = menu.min_w(px(180.)).check_side(Side::Right);
                    let menu = if begun { menu.label("Another one opens a new session") } else { menu };
                    Provider::ALL.into_iter().fold(menu, |menu, choice| {
                        let icon =
                            Icon::empty().path(provider_mark_path(choice)).text_color(provider_mark_colour(choice));
                        menu.item(
                            PopupMenuItem::new(choice.cli_name()).icon(icon).checked(choice == provider).on_click(
                                window.listener_for(&view, move |this: &mut ClaudePanel, _, window, cx| {
                                    this.choose(key, choice, Pick::Defaults, window, cx)
                                }),
                            ),
                        )
                    })
                }
            })
            .on_open_change({
                let view = view.downgrade();
                move |open: &bool, _, cx| {
                    let open = *open;
                    view.update(cx, |this, cx| {
                        this.provider_open = open;
                        cx.notify();
                    })
                    .ok();
                }
            });

        // the model and effort of that provider
        let model_button = shrinking(ghost("claude-model", control_size(), self.model_open, window, cx))
            .child(picker_text(label.main))
            .when(roomy, |button| {
                button.children(label.detail.map(|detail| picker_text(detail).text_color(theme::muted())))
            })
            // a chosen effort shows next to the model; the CLI's default says nothing
            .when(effort.is_some(), |button| {
                button
                    .child(Icon::new(effort_icon(effort.as_deref())).small().flex_none().text_color(theme::muted()))
                    .when(!narrow, |button| {
                        button.child(picker_text(logic::effort_short(effort.as_deref())).text_color(theme::muted()))
                    })
            })
            .child(Icon::new(IconName::ChevronDown).xsmall().flex_none())
            .when(!self.model_open, |button| button.tooltip(tip(model_tip)))
            .test_support();
        let models = self.models(provider);
        let model = ui::MenuTrigger(model_button)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, {
                let view = view.clone();
                move |menu, window, _| {
                    let pick = |pick: Pick| {
                        window.listener_for(&view, move |this: &mut ClaudePanel, _, window, cx| {
                            this.choose(key, provider, pick.clone(), window, cx)
                        })
                    };
                    let menu = models.iter().fold(menu.min_w(px(190.)).label("Model"), |menu, choice| {
                        // the Default row says what it stands for, when that is known
                        let known =
                            choice.id.is_none().then(|| resolved.as_deref().map(logic::friendly_model)).flatten();
                        let text = match known {
                            Some(known) => format!("{} ({known})", choice.label),
                            None => choice.label.clone(),
                        };
                        menu.item(
                            PopupMenuItem::new(text)
                                .checked(choice.id == current)
                                .on_click(pick(Pick::Model(choice.id.clone()))),
                        )
                    });
                    api::efforts_for(provider).into_iter().fold(menu.separator().label("Effort"), |menu, choice| {
                        menu.item(
                            PopupMenuItem::new(choice.label)
                                .checked(choice.id == effort)
                                .on_click(pick(Pick::Effort(choice.id.clone()))),
                        )
                    })
                }
            })
            .on_open_change({
                let view = view.downgrade();
                move |open: &bool, _, cx| {
                    let open = *open;
                    view.update(cx, |this, cx| {
                        this.model_open = open;
                        if open {
                            this.refresh_models(cx);
                        }
                        cx.notify();
                    })
                    .ok();
                }
            });

        // -- permissions
        let mode = self.mode_of(&session.info).to_string();
        let full_access = api::is_full_access(&mode);
        let mode_tip = if full_access {
            format!("Full access: {}. Click to change", logic::permission_hint(&mode).to_lowercase())
        } else {
            format!("Permissions for this session: {}", logic::permission_label(&mode))
        };
        let shield = if full_access { self.shield_warning.clone() } else { self.shield.clone() };
        let permission_button = shrinking(ghost("claude-permissions", control_size(), self.permission_open, window, cx))
            .when(full_access, |button| button.text_color(theme::red_text()))
            .child(img(shield).size(px(13.)).flex_none())
            .when(!narrow, |button| {
                button
                    .child(picker_text(logic::permission_short(&mode)))
                    .child(Icon::new(IconName::ChevronDown).xsmall().flex_none())
            })
            .when(!self.permission_open, |button| button.tooltip(tip(mode_tip)))
            .test_support()
            .into_any_element();
        let permission_menu = self.permission_open.then(|| {
            let default_mode = self.settings.permission_mode_for(provider).to_string();
            let mut rows = Vec::new();
            for (ix, choice) in api::permission_modes_for(provider).into_iter().enumerate() {
                let warn = api::is_full_access(choice.id);
                let label = if choice.id == default_mode {
                    format!("{} (default)", choice.label)
                } else {
                    choice.label.to_string()
                };
                rows.push(
                    choice_row(format!("claude-permissions-choice-{ix}"), choice.id == mode, window, cx)
                        .h_auto()
                        .py(px(5.))
                        .items_start()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().when(warn, |text| text.text_color(theme::red_text())).child(label))
                                .child(div().text_size(small_size()).text_color(theme::muted()).child(choice.hint)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.permission_open = false;
                            this.set_session_permission_mode(key, choice.id.to_string(), cx);
                        }))
                        .test_support()
                        .into_any_element(),
                );
            }
            let content = v_flex().w(px(260.)).child(popover_title("Permissions for this session")).children(rows);
            popover_surface("claude-permissions-surface", self.opened, content, cx)
        });
        let permissions = picker_popover(
            Picker::Permissions,
            Anchor::BottomRight,
            self.permission_open,
            permission_button,
            permission_menu,
            cx,
        );

        // -- context and usage limits
        let usage = self.render_usage(session, roomy, narrow, window, cx);

        let queue = self.render_queue(session, accent, window, cx);
        // while a turn runs, Enter (or this) puts the prompt in the queue
        let has_draft =
            !session.input.read(cx).value().trim().is_empty() || !session.attachments.is_empty();
        let queue_button = (session.running && has_draft).then(|| {
            ghost("claude-queue", control_size(), false, window, cx)
                .child("Queue")
                .tooltip(tip(format!("Send when {} finishes (Enter)", provider.name())))
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
                .test_support()
        });
        let action = if session.running {
            let stop = h_flex()
                .id("claude-stop")
                .h(control_size())
                .px_3()
                .gap(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(theme::text())
                .font_weight(FontWeight::SEMIBOLD);
            motion::interactive(
                stop,
                "claude-stop",
                hex(CONTROL_BG),
                hex(CONTROL_PRESSED),
                hex(POPOVER_BORDER),
                window,
                cx,
            )
            .child(div().size(px(8.)).rounded(px(2.)).bg(hex(ERROR_TEXT)))
            .child("Stop")
            .on_click(cx.listener(move |this, _, _, cx| this.stop(key, cx)))
            .test_support()
            .into_any_element()
        } else {
            let send = h_flex()
                .id("claude-send")
                .h(control_size())
                .px_3()
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(hex(ON_ACCENT))
                .font_weight(FontWeight::SEMIBOLD);
            let lit = |by: f32| Hsla { l: (accent.l + by).clamp(0., 1.), ..accent };
            motion::interactive(send, "claude-send", accent, lit(0.06), lit(-0.05), window, cx)
                .child("Send")
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
                .test_support()
                .into_any_element()
        };
        let attach = ghost("claude-attach", control_size(), false, window, cx)
            .w(control_size())
            .px_0()
            .justify_center()
            .child(img(self.paperclip.clone()).size(px(13.)).flex_none())
            .tooltip(tip("Attach files or images"))
            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx)))
            .test_support();
        let paste_view = cx.entity().downgrade();

        let card = v_flex()
            .flex_none()
            // Up in an empty input edits the last queued prompt, as in the CLI
            .capture_action(cx.listener(move |this, _: &input::MoveUp, window, cx| {
                let Some(session) = this.session_mut(key) else {
                    return;
                };
                let empty = session.input.read(cx).value().is_empty() && session.attachments.is_empty();
                let last = session.queue.last().filter(|queued| !queued.editing).map(|queued| queued.id);
                if let (true, Some(id)) = (empty, last) {
                    cx.stop_propagation();
                    this.edit_queued(key, id, window, cx);
                }
            }))
            .mx_2()
            .mb_2()
            .border_1()
            // While a turn runs the border takes the workspace accent (and breathes, below).
            .border_color(if session.running { accent } else { hex(INPUT_BORDER) })
            .rounded(px(8.))
            .bg(hex(INPUT_BG))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent))
            .when_some(self.notice.clone(), |input, notice| {
                input.child(div().px(px(10.)).pt_2().text_size(small_size()).text_color(hex(AMBER_TEXT)).child(notice))
            })
            // Attach sits above the input, left of the files it attached
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .px(px(6.))
                    .pt(px(6.))
                    .text_size(small_size())
                    .text_color(hex(TEXT_SOFT))
                    .child(attach)
                    .children(chips),
            )
            .child(
                Textarea::new(&session.input).appearance(false).bordered(false).on_paste(move |item, _, cx| {
                    paste_view.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false)
                }),
            )
            .child(
                h_flex()
                    .relative()
                    .min_w_0()
                    .gap(px(2.))
                    .px(px(6.))
                    .py(px(6.))
                    .text_size(small_size())
                    .text_color(hex(TEXT_SOFT))
                    .child(provider_menu)
                    .child(model)
                    .child(permissions)
                    .child(div().flex_1().min_w(px(4.)))
                    .children(usage)
                    .children(queue_button)
                    .child(action)
                    .child(self.measure_composer(cx)),
            );
        let card = if session.running && !motion::reduced(cx) {
            card.with_animation(
                ("claude-composer-ring", key as usize),
                Animation::new(RING_TIME).repeat().with_max_fps(30.),
                move |card, t| {
                    let wave = 0.5 - 0.5 * (t * std::f32::consts::TAU).cos();
                    card.border_color(accent.opacity(0.4 + 0.6 * wave))
                },
            )
            .into_any_element()
        } else {
            card.into_any_element()
        };
        match (queue, questions) {
            (None, None) => card,
            (queue, questions) => v_flex().flex_none().children(queue).children(questions).child(card).into_any_element(),
        }
    }

    /// The prompts waiting for the running turn, above the input: each can be edited in place,
    /// sent now (stopping the turn) or removed.
    fn render_queue(&self, session: &Session, accent: Hsla, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if session.queue.is_empty() {
            return None;
        }
        let key = session.key;
        let name = session.info.provider.name();
        let waiting = session.queue.first().is_some_and(|queued| queued.editing) && !session.running;
        let title = if session.running {
            format!("Queued, sent when {name} finishes")
        } else if session.queue_paused {
            "On hold: the last turn was stopped or failed. Send now to go on".to_string()
        } else if waiting {
            "Queued, sent once you are done editing".to_string()
        } else {
            "Queued".to_string()
        };
        let text_button = |id: String, label: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            let button = h_flex()
                .id(SharedString::from(id.clone()))
                .flex_none()
                .h(px(20.))
                .px(px(6.))
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(hex(TEXT_SOFT))
                .hover(|style| style.text_color(theme::text()));
            on_raised(button, &id, window, cx).child(label)
        };
        let mut rows = Vec::with_capacity(session.queue.len());
        for queued in &session.queue {
            let id = queued.id;
            let files = (!queued.attachments.is_empty()).then(|| {
                let names: Vec<&str> = queued.attachments.iter().map(|pending| pending.name.as_ref()).collect();
                div()
                    .text_size(small_size())
                    .text_color(theme::muted())
                    .truncate()
                    .child(format!("+ {}", names.join(", ")))
            });
            let row = if queued.editing {
                let save = text_button(format!("claude-queued-save-{id}"), "Save", window, cx)
                    .tooltip(tip("Save the edit (Enter)"))
                    .on_click(cx.listener(move |this, _, window, cx| this.save_queued(key, id, window, cx)));
                let cancel = text_button(format!("claude-queued-cancel-{id}"), "Cancel", window, cx)
                    .tooltip(tip("Drop the edit (Escape)"))
                    .on_click(cx.listener(move |this, _, window, cx| this.cancel_queued_edit(key, id, window, cx)));
                v_flex()
                    .id(SharedString::from(format!("claude-queued-{id}")))
                    .gap(px(2.))
                    .px(px(4.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(accent)
                    .bg(hex(INPUT_BG))
                    .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                        cx.stop_propagation();
                        this.cancel_queued_edit(key, id, window, cx);
                    }))
                    .child(Textarea::new(&queued.input).appearance(false).bordered(false))
                    .children(files)
                    .child(h_flex().justify_end().gap(px(2.)).text_size(small_size()).child(cancel).child(save))
            } else {
                let text = div()
                    .id(SharedString::from(format!("claude-queued-text-{id}")))
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .child(div().line_clamp(2).child(queued.text.clone()))
                    .children(files)
                    .tooltip(tip("Click to edit"))
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_queued(key, id, window, cx)));
                let edit = text_button(format!("claude-queued-edit-{id}"), "Edit", window, cx)
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_queued(key, id, window, cx)))
                    .test_support();
                let now_tip = if session.running {
                    format!("Stop {name} and send this now")
                } else {
                    "Send this now".to_string()
                };
                let now = text_button(format!("claude-queued-now-{id}"), "Send now", window, cx)
                    .tooltip(tip(now_tip))
                    .on_click(cx.listener(move |this, _, window, cx| this.send_queued_now(key, id, window, cx)))
                    .test_support();
                let remove = h_flex()
                    .id(SharedString::from(format!("claude-queued-remove-{id}")))
                    .flex_none()
                    .size(px(20.))
                    .justify_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(theme::muted())
                    .hover(|style| style.text_color(theme::text()));
                let remove = on_raised(remove, &format!("claude-queued-remove-{id}"), window, cx)
                    .child(Icon::new(IconName::Close).xsmall())
                    .tooltip(tip("Remove from the queue"))
                    .on_click(cx.listener(move |this, _, window, cx| this.remove_queued(key, id, window, cx)))
                    .test_support();
                h_flex()
                    .id(SharedString::from(format!("claude-queued-{id}")))
                    .items_start()
                    .gap(px(6.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(theme::raised())
                    .child(text)
                    .child(h_flex().flex_none().gap(px(2.)).text_size(small_size()).child(edit).child(now).child(remove))
            };
            rows.push(motion::enter(row, SharedString::from(format!("claude-queued-{key}-{id}")), item_rise(), cx));
        }
        Some(
            v_flex()
                .flex_none()
                .mx_2()
                .mb(px(6.))
                .gap(px(4.))
                .child(
                    div()
                        .px(px(2.))
                        .text_size(small_size())
                        .text_color(if session.queue_paused && !session.running { hex(AMBER_TEXT) } else { theme::muted() })
                        .child(title),
                )
                .child(
                    v_flex()
                        .id(SharedString::from(format!("claude-queue-{key}")))
                        .max_h(px(220.))
                        .gap(px(4.))
                        .overflow_y_scroll()
                        .track_scroll(&session.queue_scroll)
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}

impl ClaudePanel {
    /// The button left of Send that shows how full the context is and the most used usage
    /// limit, with a popover that has all of them. `None` while neither is known.
    fn render_usage(
        &self,
        session: &Session,
        roomy: bool,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // these are Claude's numbers; Codex reports neither
        if session.info.provider != Provider::Claude {
            return None;
        }
        let (limits, limits_at, windows) = match cx.try_global::<ClaudeUsage>() {
            Some(usage) => (usage.limits.clone(), usage.limits_at, usage.windows.clone()),
            None => (Vec::new(), 0, Vec::new()),
        };
        let context = session.context.clone();
        if context.is_none() && limits.is_empty() {
            return None;
        }
        let context_window = context.as_ref().and_then(|c| logic::context_window(c.model.as_deref(), &windows));
        let context_fraction = context.as_ref().and_then(|c| logic::fraction(c.tokens, context_window));
        // the limit closest to running out
        let worst = limits
            .iter()
            .filter_map(|w| w.utilization.map(|u| (w, u)))
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let now = now_unix();

        // -- the button
        let mut button = shrinking(ghost("claude-usage", control_size(), self.usage_open, window, cx)).gap(px(5.));
        if let Some(context) = &context {
            let text = match context_fraction {
                Some(f) => logic::percent(f),
                None => logic::compact_tokens(context.tokens),
            };
            button = button.children(context_fraction.map(|f| meter(f, px(22.)).flex_none())).child(
                picker_text(text)
                    .when_some(context_fraction, |text, f| text.text_color(level_color(f, hex(TEXT_SOFT)))),
            );
        }
        if let Some((window, used)) = worst {
            // without room the limit only shows once it is close
            let show = roomy || context.is_none() || (!narrow && logic::level(used) != logic::Level::Normal);
            if show {
                button = button
                    .when(context.is_some(), |button| button.child(div().text_color(theme::muted()).child("·")))
                    .child(
                        picker_text(format!("{} {}", logic::limit_short(&window.kind), logic::percent(used)))
                            .text_color(level_color(used, theme::muted())),
                    );
            }
        }
        let mut tip_lines = Vec::new();
        if let Some(context) = &context {
            tip_lines.push(context_line(context, context_window, context_fraction));
        }
        for window in &limits {
            if let Some(used) = window.utilization {
                tip_lines.push(format!("{}: {} used", logic::limit_label(&window.kind), logic::percent(used)));
            }
        }
        let button = button
            .when(!self.usage_open, |button| button.tooltip(tip(tip_lines.join("\n"))))
            .test_support()
            .into_any_element();

        // -- the popover
        let menu = self.usage_open.then(|| {
            let mut content = v_flex().w(px(260.)).pb_1();
            if let Some(context) = &context {
                content = content.child(popover_title("Context")).child(
                    v_flex().px_2().gap(px(6.)).children(context_fraction.map(|f| meter(f, relative(1.)))).child(
                        div().text_size(small_size()).text_color(theme::muted()).child(context_line(
                            context,
                            context_window,
                            context_fraction,
                        )),
                    ),
                );
            }
            if !limits.is_empty() {
                if context.is_some() {
                    content = content.child(div().mx_2().my(px(8.)).h(px(1.)).bg(hex(POPOVER_BORDER)));
                }
                content = content.child(popover_title("Usage limits"));
                for window in &limits {
                    let used = window.utilization;
                    let detail = window.resets_at.map(|at| logic::resets_in(now, at));
                    content = content.child(
                        v_flex()
                            .px_2()
                            .pb(px(8.))
                            .gap(px(4.))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().child(logic::limit_label(&window.kind)))
                                    .children(used.map(|u| {
                                        div().text_color(level_color(u, hex(TEXT_SOFT))).child(logic::percent(u))
                                    })),
                            )
                            .children(used.map(|u| meter(u, relative(1.))))
                            .children(detail.map(|d| div().text_size(small_size()).text_color(theme::muted()).child(d))),
                    );
                }
                content = content.child(
                    div()
                        .px_2()
                        .text_size(small_size())
                        .text_color(theme::muted())
                        .child(format!("Updated {}", logic::ago(now, limits_at))),
                );
            }
            popover_surface("claude-usage-surface", self.opened, content, cx)
        });
        Some(picker_popover(Picker::Usage, Anchor::BottomRight, self.usage_open, button, menu, cx).into_any_element())
    }
}

/// "22.6k of 1M tokens (2%)", or "22.6k tokens" while the model's window is not known.
fn context_line(context: &ContextFill, window: Option<u64>, fraction: Option<f64>) -> String {
    match (window, fraction) {
        (Some(window), Some(fraction)) => format!(
            "{} of {} tokens ({})",
            logic::compact_tokens(context.tokens),
            logic::compact_tokens(window),
            logic::percent(fraction)
        ),
        _ => format!("{} tokens", logic::compact_tokens(context.tokens)),
    }
}

/// A thin bar filled to `fraction`: grey, amber when it gets full, red when it is nearly full.
/// Not in the accent colour, which may itself be amber.
fn meter(fraction: f64, width: impl Into<Length>) -> Div {
    let fill = level_color(fraction, hex(TEXT_SOFT));
    div()
        .w(width.into())
        .h(px(4.))
        .rounded_full()
        .bg(hex(CONTROL_BG))
        .overflow_hidden()
        .child(div().h_full().rounded_full().bg(fill).w(relative(fraction.clamp(0., 1.) as f32)))
}

/// `normal`, or amber / red once a fraction gets worrying.
fn level_color(fraction: f64, normal: Hsla) -> Hsla {
    match logic::level(fraction) {
        logic::Level::Normal => normal,
        logic::Level::Warning => hex(AMBER_TEXT),
        logic::Level::Critical => hex(ERROR_TEXT),
    }
}

/// A picker under the input as a popover above its button.
fn picker_popover(
    picker: Picker,
    anchor: Anchor,
    open: bool,
    button: AnyElement,
    menu: Option<AnyElement>,
    cx: &mut Context<ClaudePanel>,
) -> Popover {
    let id = match picker {
        Picker::Permissions => "claude-permissions-popover",
        Picker::Usage => "claude-usage-popover",
    };
    Popover::new(id)
        .anchor(anchor)
        .appearance(false)
        .open(open)
        // the button may get narrower than its text when the panel is narrow
        .trigger_style(StyleRefinement::default().min_w_0().flex_shrink(1.))
        .on_open_change(cx.listener(move |this, open: &bool, _, cx| this.open_picker(picker, *open, cx)))
        .trigger(Trigger(button))
        .children(menu)
}

/// Claude's orange, for its mark.
const CLAUDE_MARK: u32 = 0xd97757;

/// The asset path of a provider's mark.
pub(crate) fn provider_mark_path(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => assets::ICON_CLAUDE,
        Provider::Codex => assets::ICON_OPENAI,
    }
}

/// The colour a provider's mark is drawn in.
pub(crate) fn provider_mark_colour(provider: Provider) -> Hsla {
    match provider {
        Provider::Claude => hex(CLAUDE_MARK),
        Provider::Codex => theme::text(),
    }
}

/// A provider's mark (Claude's, OpenAI's) at `size`.
pub(crate) fn provider_mark(provider: Provider, size: Pixels) -> Svg {
    ui::glyph(provider_mark_path(provider), size, provider_mark_colour(provider))
}

/// A picker button that may shrink: its texts truncate.
fn shrinking(button: Stateful<Div>) -> Stateful<Div> {
    button.flex_shrink(1.).min_w_0().overflow_hidden()
}

/// A text on a picker button; cut with "…" when the button is too narrow.
fn picker_text(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
}

/// One choice in a picker's popover: a check mark when it is the current one, then whatever
/// the caller adds.
fn choice_row(id: String, chosen: bool, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let row = h_flex()
        .id(SharedString::from(id.clone()))
        .h(px(28.))
        .pl(px(6.))
        .pr_3()
        .gap(px(6.))
        .rounded(px(5.))
        .cursor_pointer();
    on_raised(row, &id, window, cx).child(
        h_flex()
            .flex_none()
            .size(px(16.))
            .justify_center()
            .when(chosen, |mark| mark.child(Icon::new(IconName::Check).xsmall())),
    )
}

/// The icon of an effort level: a battery that fills up with the level.
fn effort_icon(effort: Option<&str>) -> IconName {
    match effort {
        Some("low") => IconName::BatteryLow,
        Some("medium") => IconName::BatteryMedium,
        Some("high") | Some("xhigh") => IconName::BatteryFull,
        Some("max") => IconName::BatteryCharging,
        _ => IconName::Battery,
    }
}

fn popover_title(text: &'static str) -> impl IntoElement {
    div().px_2().pt_1().pb(px(6.)).text_size(small_size()).text_color(hex(TEXT_SOFT)).child(text)
}

/// The last part of a path as the tool row shows it ("routes/api.php" gives "api.php").
fn last_part(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[allow(clippy::too_many_arguments)]
fn render_item(
    key: u64,
    ix: usize,
    item: &Item,
    mono: &SharedString,
    accent: Hsla,
    panel: &WeakEntity<ClaudePanel>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let item_id = |part: &str| SharedString::from(format!("claude-item-{key}-{ix}{part}"));
    let element = match item {
        Item::User { text, attachments } => v_flex()
            .max_w(relative(0.86))
            .self_end()
            .px(px(10.))
            .py(px(7.))
            .gap_1()
            .rounded(px(8.))
            .bg(theme::raised())
            // selectable with the mouse and copyable, like the answers
            .when(!text.is_empty(), |bubble| bubble.child(SelectableText::new(item_id("-text"), text.clone())))
            .when(!attachments.is_empty(), |bubble| {
                bubble.child(
                    h_flex()
                        .flex_wrap()
                        .gap_x_2()
                        .gap_y_1()
                        .text_size(small_size())
                        .text_color(hex(TEXT_SOFT))
                        .font_family(mono.clone())
                        .children(attachments.iter().map(|name| {
                            h_flex().gap(px(5.)).child(ui::file_icon(file_icons::for_file(name))).child(name.clone())
                        })),
                )
            })
            .into_any_element(),
        Item::Assistant(block) => {
            let panel = panel.clone();
            div()
                .w_full()
                .min_w_0()
                .child(TextView::new(block).selectable(true).stream_fade(!motion::reduced(cx)).on_link_click(
                    move |url, event, _, cx| {
                        // as the text view does without a handler: left or middle click, or the keyboard
                        let opens = match event {
                            ClickEvent::Mouse(click) => {
                                matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
                            }
                            _ => true,
                        };
                        if !opens {
                            return;
                        }
                        let web = url.starts_with("http://") || url.starts_with("https://");
                        if web {
                            let url = url.to_string();
                            panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenLink(url))).ok();
                            return;
                        }
                        // a link to a file of the ticket (`src/a.rs`, `src/a.rs:12`, `file:///..`)
                        let file = panel.read_with(cx, |this, _| logic::link_file(url, &this.roots())).ok().flatten();
                        match file {
                            Some((path, line)) => {
                                panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenFile { path, line })).ok();
                            }
                            None => cx.open_url(url),
                        }
                    },
                ))
                .into_any_element()
        }
        Item::Tools(group) => {
            let rows = &group.rows;
            // one call shows as it is; a run of them folds behind a header
            let folds = rows.len() > 1;
            let open = !folds || group.is_open();
            let header = folds.then(|| tool_group_header(key, ix, group, mono, accent, panel, window, cx));
            // While a run goes on open by itself (a call waits for Allow or Deny, not opened by a
            // click) only its latest calls show: a long run, as a subagent's, then keeps its
            // height instead of pushing the conversation down with every call. Folded, the rows
            // stay at that tail, so a run that folds once it is answered only shrinks.
            let tail = rows.len().saturating_sub(LIVE_TOOL_ROWS);
            let live = folds && group.running() && group.open.is_none();
            let (shown, hidden) = match () {
                _ if !open => (0, tail),
                _ if live => (rows.len() - tail, tail),
                _ => (rows.len(), 0),
            };
            let fold_key = format!("claude-group-{key}-{ix}");
            let height = motion::ease_fold(&fold_key, "height", tool_row_height() * shown as f32, window, cx);
            let offset = motion::ease_fold(&fold_key, "offset", tool_row_height() * hidden as f32, window, cx);
            // Only the call that runs now is lit (a subagent's own call, not the Agent call
            // waiting on it); the light moves along with it.
            let lit_row = rows.iter().rposition(|row| row.ok.is_none() && row.pending_permission.is_none() && !row.asking);
            let mut lines = Vec::new();
            // rows are drawn while open or still folding shut
            if open || height > px(0.5) {
                for (row_ix, row) in rows.iter().enumerate() {
                    let lit = if lit_row == Some(row_ix) { hex(HOVER) } else { motion::clear(hex(HOVER)) };
                    let lit = motion::ease_colour(&format!("claude-tool-{key}-{ix}-{row_ix}"), "lit", lit, window, cx);
                    lines.push((row_ix, row, lit));
                }
            }
            let lines = lines.into_iter().map(|(row_ix, row, lit)| {
                    let failed = row.ok == Some(false);
                    let verb_colour = match row.line.kind {
                        _ if row.pending_permission.is_some() || row.asking || row.declined => hex(AMBER_TEXT),
                        _ if row.denied => hex(AMBER_TEXT),
                        _ if failed => hex(ERROR_TEXT),
                        ToolKind::Edit => hex(AMBER_TEXT),
                        ToolKind::Create => hex(GREEN_TEXT),
                        ToolKind::Other => hex(TEXT_SOFT),
                    };
                    let trailing = if let Some(pending) = &row.pending_permission {
                        let request_id = pending.request_id.clone();
                        let deny_id = request_id.clone();
                        let allow_panel = panel.clone();
                        let deny_panel = panel.clone();
                        Some(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .child(ui::small_button(SharedString::from(format!("claude-tool-deny-{key}-{ix}-{row_ix}")), "Deny").on_click(
                                    move |_, _, cx| {
                                        let request_id = deny_id.clone();
                                        deny_panel
                                            .update(cx, |this, cx| this.respond_permission(key, request_id, false, cx))
                                            .ok();
                                    },
                                ))
                                .child(
                                    ui::small_button(SharedString::from(format!("claude-tool-allow-{key}-{ix}-{row_ix}")), "Allow")
                                        .on_click(move |_, _, cx| {
                                            let request_id = request_id.clone();
                                            allow_panel
                                                .update(cx, |this, cx| this.respond_permission(key, request_id, true, cx))
                                                .ok();
                                        }),
                                )
                                .into_any_element(),
                        )
                    } else if row.declined {
                        let said = if row.name == "AskUserQuestion" { "skipped" } else { "declined" };
                        Some(div().flex_none().text_color(hex(AMBER_TEXT)).child(said).into_any_element())
                    } else if row.denied {
                        Some(div().flex_none().text_color(hex(AMBER_TEXT)).child("denied").into_any_element())
                    } else if failed {
                        Some(match row.fail_reason.clone() {
                            Some(reason) => div()
                                .id(SharedString::from(format!("claude-tool-failed-{key}-{ix}-{row_ix}")))
                                .flex_none()
                                .text_color(hex(ERROR_TEXT))
                                .child("failed")
                                .tooltip(tip(reason))
                                .into_any_element(),
                            None => div().flex_none().text_color(hex(ERROR_TEXT)).child("failed").into_any_element(),
                        })
                    } else if row.ok.is_none() {
                        let dot = div().flex_none().size(px(6.)).rounded_full().bg(accent);
                        Some(motion::pulse(
                            dot,
                            SharedString::from(format!("claude-tool-dot-{key}-{ix}-{row_ix}")),
                            0.,
                            cx,
                        ))
                    } else if !row.line.repo.is_empty() {
                        Some(
                            div()
                                .flex_none()
                                .text_color(theme::muted())
                                .child(SharedString::from(row.line.repo.clone()))
                                .into_any_element(),
                        )
                    } else {
                        None
                    };
                    let line = h_flex()
                        .id(SharedString::from(format!("claude-tool-{key}-{ix}-{row_ix}")))
                        .gap_2()
                        .px(px(10.))
                        .h(tool_row_height())
                        .when(row_ix > 0 || folds, |el| el.border_t_1().border_color(theme::border()))
                        // the call that runs now is lit, so the eye finds it in a long list
                        .bg(lit)
                        .child(
                            div()
                                .flex_none()
                                .w(px(46.))
                                .truncate()
                                .text_color(verb_colour)
                                .child(SharedString::from(row.line.verb.clone())),
                        )
                        .when(row.line.is_file, |el| {
                            el.child(ui::file_icon(file_icons::for_file(last_part(&row.line.detail))))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .when(failed, |el| el.text_color(theme::muted()))
                                .child(SharedString::from(row.line.detail.clone())),
                        )
                        .children(trailing)
                        // A picture Claude read or made: a click shows it.
                        .when_some(row.line.image().filter(|_| !failed).map(Path::to_path_buf), |el, path| {
                            let panel = panel.clone();
                            el.cursor_pointer()
                                .hover(|el| el.bg(hex(HOVER)))
                                .on_click(move |_, window, cx| {
                                    let path = path.clone();
                                    panel.update(cx, |this, cx| this.show_image(path, window, cx)).ok();
                                })
                        })
                        // Any other file it read or changed: a click opens it in the editor.
                        .when_some(row.line.file().filter(|_| !failed).map(Path::to_path_buf), |el, path| {
                            let panel = panel.clone();
                            el.cursor_pointer()
                                .hover(|el| el.bg(hex(HOVER)))
                                .tooltip(tip(format!("Open {}", path.display())))
                                .on_click(move |_, _, cx| {
                                    let path = path.clone();
                                    panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::OpenFile { path, line: None })).ok();
                                })
                        });
                    motion::enter(
                        line,
                        SharedString::from(format!("claude-tool-in-{key}-{ix}-{row_ix}")),
                        item_rise(),
                        cx,
                    )
                });
            let lines: Vec<AnyElement> = lines.collect();
            return v_flex()
                .border_1()
                .border_color(theme::border())
                .rounded(px(6.))
                // the lit row of the running call keeps to the rounded corners
                .overflow_hidden()
                .text_size(small_size())
                .children(header)
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .h(height)
                        .overflow_hidden()
                        .when(!lines.is_empty(), |window| {
                            window.child(v_flex().absolute().left_0().right_0().top(-offset).children(lines))
                        }),
                )
                .into_any_element();
        }
        Item::Changes(files) => {
            // The Commit view's rows: the name coloured by how it changed, its folder small and
            // muted, the repo and the change on the right. A click shows the file's diff.
            let rows = files.iter().enumerate().map(|(row_ix, file)| {
                let (dir, name) = match file.detail.rsplit_once('/') {
                    Some((dir, name)) => (dir.to_string(), name.to_string()),
                    None => (String::new(), file.detail.clone()),
                };
                let colour = match file.change {
                    logic::Change::Modified => hex(AMBER_TEXT),
                    logic::Change::New => hex(GREEN_TEXT),
                    logic::Change::Deleted => hex(ERROR_TEXT),
                };
                let side = if file.repo.is_empty() {
                    file.change.word().to_string()
                } else {
                    format!("{} · {}", file.repo, file.change.word())
                };
                let path = file.path.clone();
                let panel = panel.clone();
                h_flex()
                    .id(SharedString::from(format!("claude-change-{key}-{ix}-{row_ix}")))
                    .h(px(26.))
                    .px(px(6.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|row| row.bg(hex(HOVER)))
                    .child(ui::file_icon(file_icons::for_file(&name)))
                    .child(div().flex_none().max_w(relative(0.6)).truncate().text_color(colour).child(name))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir))
                    .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child(side))
                    .tooltip(tip(format!("Show the changes of {}", file.detail)))
                    .on_click(move |_, _, cx| {
                        let path = path.clone();
                        panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::ShowChange(path))).ok();
                    })
                    .test_support()
            });
            let commit_panel = panel.clone();
            let lit = Hsla { l: (accent.l + 0.06).clamp(0., 1.), ..accent };
            let commit = h_flex()
                .id(SharedString::from(format!("claude-changes-commit-{key}-{ix}")))
                .flex_none()
                .h(control_size())
                .px(px(10.))
                .rounded(px(5.))
                .cursor_pointer()
                .bg(accent)
                .hover(|button| button.bg(lit))
                .text_color(hex(ON_ACCENT))
                .font_weight(FontWeight::SEMIBOLD)
                .child("Commit…")
                .on_click(move |_, _, cx| {
                    commit_panel.update(cx, |_, cx| cx.emit(ClaudePanelEvent::ShowCommit)).ok();
                })
                .test_support();
            v_flex()
                .border_1()
                .border_color(theme::border())
                .rounded(px(6.))
                .child(
                    h_flex()
                        .h(px(34.))
                        .pl(px(10.))
                        .pr(px(5.))
                        .gap_2()
                        .border_b_1()
                        .border_color(theme::border())
                        .child(ui::glyph(assets::ICON_CHECK, px(14.), hex(GREEN_TEXT)))
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(logic::changes_title(files)))
                        .child(commit),
                )
                .child(v_flex().p(px(4.)).text_size(small_size()).children(rows))
                .into_any_element()
        }
        Item::Summary { took, input, output } => {
            let mut line = format!("This reply took {}", logic::clock(*took));
            if let Some(tokens) = logic::tokens_line(*input, *output) {
                line.push_str(" · ");
                line.push_str(&tokens);
            }
            h_flex()
                .w_full()
                .justify_center()
                .child(
                    div()
                        .px(px(10.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme::border())
                        .text_size(small_size())
                        .text_color(theme::muted())
                        .child(line),
                )
                .into_any_element()
        }
        Item::Error(message) => h_flex()
            .items_start()
            .gap_2()
            .px(px(10.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(hex(ERROR_BORDER))
            .bg(hex(ERROR_BG))
            .text_color(hex(ERROR_TEXT))
            .child(Icon::new(IconName::CircleX).small().flex_none().mt(px(1.)))
            .child(div().flex_1().min_w_0().child(message.clone()))
            .into_any_element(),
        Item::Note(text) => {
            div().text_size(small_size()).text_color(theme::muted()).child(text.clone()).into_any_element()
        }
    };
    // Each message fades in once, when it first appears. The rows of a tool list do that
    // themselves (above), so that a call added to a list comes in on its own.
    motion::enter(div().w_full().flex().flex_col().child(element), item_id(""), item_rise(), cx)
}

/// The header of a run of tool calls: a chevron, what runs now (or how many calls ran and how
/// many failed), and on the right how long the run took and the tokens it cost. A click folds
/// it open or closed.
#[allow(clippy::too_many_arguments)]
fn tool_group_header(
    key: u64,
    ix: usize,
    group: &ToolGroup,
    mono: &SharedString,
    accent: Hsla,
    panel: &WeakEntity<ClaudePanel>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let open = group.is_open();
    let turn = motion::ease_fold(&format!("claude-group-{key}-{ix}"), "chevron", if open { 1f32 } else { 0. }, window, cx);
    let running = group.running();
    let count = group.rows.len();
    let failed = group.rows.iter().filter(|row| row.ok == Some(false)).count();
    let asking = group.rows.iter().any(|row| row.pending_permission.is_some() || row.asking);
    let mut status = h_flex().flex_1().min_w_0().gap_2();
    if running {
        let dot = div().flex_none().size(px(6.)).rounded_full().bg(if asking { hex(AMBER_TEXT) } else { accent });
        status = status.child(motion::pulse(dot, SharedString::from(format!("claude-group-dot-{key}-{ix}")), 0., cx));
        let label = if asking { "Waiting for you" } else { "Running" };
        status = status.child(
            div().flex_none().text_color(if asking { hex(AMBER_TEXT) } else { hex(TEXT_SOFT) }).child(label),
        );
        // The call that asks, else the first that still runs: the Agent call while its
        // subagent works, so the header holds still and its rows show the subagent's calls.
        let current = group
            .rows
            .iter()
            .find(|row| row.pending_permission.is_some() || row.asking)
            .or_else(|| group.rows.iter().find(|row| row.ok.is_none()));
        if let Some(row) = current {
            status = status
                .child(div().flex_none().text_color(theme::muted()).child(SharedString::from(row.line.verb.clone())))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .text_color(theme::muted())
                        .child(SharedString::from(row.line.detail.clone())),
                );
        }
    } else {
        status = status.child(div().flex_none().text_color(hex(TEXT_SOFT)).child(format!("{count} tool calls")));
        if failed > 0 {
            status = status.child(div().flex_none().text_color(hex(ERROR_TEXT)).child(format!("{failed} failed")));
        }
    }
    let took = group.elapsed();
    let stats = [
        (!took.is_zero()).then(|| logic::clock(took)),
        logic::tokens_line(group.input, group.output),
        running.then(|| format!("{count} calls")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let panel = panel.clone();
    h_flex()
        .id(SharedString::from(format!("claude-group-{key}-{ix}")))
        .gap_2()
        .px(px(10.))
        .h(px(28.))
        .cursor_pointer()
        .rounded(px(6.))
        .hover(|el| el.bg(hex(HOVER)))
        .child(
            Icon::new(IconName::ChevronRight)
                .xsmall()
                .rotate(radians(turn * std::f32::consts::FRAC_PI_2))
                .flex_none()
                .text_color(theme::muted()),
        )
        .child(status)
        .when(!stats.is_empty(), |el| {
            el.child(div().flex_none().font_family(mono.clone()).text_color(theme::muted()).child(stats))
        })
        .on_click(move |_, _, cx| {
            panel.update(cx, |this, cx| this.toggle_tool_group(key, ix, cx)).ok();
        })
        .into_any_element()
}
